use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

use crate::app::output::print_json_output;
use crate::bytecode::edit::{
    BytecodeCloneRefMap, CloneRefMapInput, build_clone_ref_map, collect_settings_subtree_preorder,
    path_at, plan_editor_source_file_removals, prune_empty_source_dirs, prune_removed_source_dirs,
    strict_ref_old_index,
};
use crate::bytecode::target::check_service;
use crate::bytecode::{
    acquire_settings_file_lock, acquire_settings_file_locks, apply_file_mutations,
    apply_file_mutations_with_permissions, parse_path_and_ordinals,
};
use crate::cli::{
    LinkAddArgs, LinkApplyArgs, LinkBreakArgs, LinkDeletePackageArgs, LinkMoveTargetArgs,
    LinkPackArgs, LinkStatusArgs, ProjectSourceArgs,
};
use crate::editor::document::{editor_child_by_stem, ensure_editor_source_target_in_bytecode};
use crate::editor::paths::{
    build_editor_instance_path_parts, build_editor_source_paths_by_index,
    infer_editor_source_path_spec_in_service,
};
use crate::editor::sync::is_lua_source_class;
use crate::project::experience::{no_place_chosen, project_path, rbx_for};
use crate::project::layout::apply_configured_project_layout;
use crate::rbx::encode::{bytecode_export_script_source, settings_root_indices};
use crate::settings::EXTERNAL_SOURCE_MARKER;
use crate::settings::bytecode::{
    SETTINGS_BINARY_VERSION, SETTINGS_REFERENCE_SELECTOR_KEYS, SettingsBytecode,
    SettingsBytecodeInstance, encode_settings_bytecode,
};
use crate::settings::instance as instance_api;
use crate::settings::tree::{editor_service_root_index, settings_children_by_parent};
use crate::system::files::{
    absolutize_under, canonical_path, ensure_existing_ancestor_inside, exact_path_key, fnv1a_hex,
    path_key, resolve_link_project_root, validate_filesystem_instance_name,
};
use crate::system::path_map::PathMap;

use super::{
    GLOBAL_LINK_PREFIX, LinkEntry, LinkLock, LinkLockEntry, LinkManifest, LinkResolveOptions,
    LinkSource, LinkSourceMeta, LinkTargetRef, LinkTargetStorage, PackageMaterialization,
    RENIUM_DIR_GITIGNORE, RENIUM_STORE_EXTENSION, ResolvedLinkTarget,
    collect_project_settings_files, describe_external_reference_refusal_in_project,
    ensure_settings_document, inline_target_sources, is_global_link_path, is_package_path,
    link_lock_path, link_manifest_path, link_mirror_lock_key, link_slug,
    link_target_document_selector, link_target_document_selector_parts,
    link_target_from_settings_id, link_target_key, link_target_ordinals, link_target_ref_key,
    link_target_segments, mark_manifest_target_broken, materialize_package_target,
    package_document_fingerprint, package_lock_key, package_target_difference,
    package_target_fingerprint, package_target_matches, package_target_settings_ids,
    read_link_lock, read_link_manifest, read_link_source_meta,
    referenced_settings_ids_outside_files, renium_global_packages_dir, resolve_link_cache_dir,
    resolve_link_target_storage, resolve_link_targets, resolve_local_link_path,
    selector_starts_with, serialize_link_lock, serialize_link_manifest,
    stage_settings_document_writes, stray_target_files, subtree_relative_indices,
    validate_link_target_ref,
};
use super::{pull, shared};

pub(super) fn load_link_project(
    project: &mut ProjectSourceArgs,
    manifest: &Path,
) -> Result<(PathBuf, PathBuf, PathBuf, LinkManifest)> {
    apply_configured_project_layout(&mut project.project_root, &mut project.src_root)?;
    let project_root = resolve_link_project_root(&project.project_root)?;
    let src_root = absolutize_under(&project_root, &project.src_root);
    let manifest_path = link_manifest_path(&project_root, manifest);
    let manifest = read_link_manifest(&manifest_path)?;
    Ok((project_root, src_root, manifest_path, manifest))
}

fn migrate_link_target_lock(
    entry: &mut LinkLockEntry,
    old_service: &str,
    old_segments: &[String],
    old_ordinals: &[usize],
    new_service: &str,
    new_segments: &[String],
    new_ordinals: &[usize],
) -> bool {
    let mut changed = false;
    for prefix in ["package", "package-target"] {
        let old_key = package_lock_key(prefix, old_service, old_segments, old_ordinals);
        let new_key = package_lock_key(prefix, new_service, new_segments, new_ordinals);
        if let Some(value) = entry.files.remove(&old_key) {
            entry.files.insert(new_key, value);
            changed = true;
        }
    }
    let old_key = link_target_key(old_service, old_segments, old_ordinals);
    let new_key = link_target_key(new_service, new_segments, new_ordinals);
    if let Some(target) = entry.targets.remove(&old_key) {
        entry.targets.insert(new_key, target);
        changed = true;
    }
    changed
}

/// Where a target is when the id its lock holds stands on an instance other
/// than the one at the manifest path.
enum LockedId {
    /// The manifest path names the target; the id is on some other instance.
    Stays,
    /// The id's instance is the target under a new name or parent, with its
    /// storage when that was resolved.
    Moved(Option<Box<LinkTargetStorage>>),
    /// Something stands at both places and neither holds the package.
    Unclear,
}

/// Whether the instance a selector names holds the package's content or the
/// content the last apply left there.
fn target_holds_package(
    document: &SettingsBytecode,
    selector: &(String, Vec<String>, Vec<usize>),
    service_dir: &Path,
    (package, baseline): (&SettingsBytecode, Option<&str>),
) -> Result<bool> {
    let (fingerprint, matches_package, _) = compare_package_target(
        document,
        selector,
        service_dir,
        (package, &package_document_fingerprint(package)?),
        false,
    )?;
    Ok(matches_package
        || match baseline {
            None => false,
            Some(baseline) if super::fingerprint_is_current(baseline) => {
                fingerprint.as_deref() == Some(baseline)
            }
            Some(baseline) => {
                legacy_target_fingerprint(document, selector, service_dir)?.as_deref()
                    == Some(baseline)
            }
        })
}

/// Decides whether a locked id that stands away from the manifest path is the
/// target under a new name or parent. An id can come to stand on another
/// instance (a store rebuilt from a place file was numbered anew, a removed
/// instance's id is given out again), and following it there would write the
/// package over that instance. The id's instance must be of the package's
/// root class and stand clear of every other target (`taken`). With nothing
/// at the manifest path it must also have a child of the package's root, by
/// name and class, when that root has children. While something still stands
/// at the manifest path, the target is whichever of the two holds the
/// package, the id's instance when both do; a target the caller named to
/// force (`pinned`) is the one at its path.
fn locked_id_target(
    (project_root, src_root): (&Path, &Path),
    target: &ResolvedLinkTarget,
    document: &SettingsBytecode,
    (settings_id, moved): (&str, &LinkTargetRef),
    (taken, pinned): (bool, bool),
    baseline: Option<&str>,
) -> Result<LockedId> {
    let package_path = target
        .package_source
        .as_ref()
        .context("Package link target has no package source")?;
    let package = SettingsBytecode::read_file(package_path)?;
    let root_class = settings_root_indices(&package)
        .first()
        .map(|index| package.instances[*index].class_name.as_str());
    let Some(index) = document
        .instances
        .iter()
        .position(|instance| instance.settings_id == settings_id)
        .filter(|index| Some(document.instances[*index].class_name.as_str()) == root_class)
        .filter(|_| !taken)
    else {
        return Ok(LockedId::Stays);
    };
    let at_path = link_target_document_selector(target, document)?;
    if resolve_editor_instance_by_path_ordinals(document, &at_path.0, &at_path.1, &at_path.2)
        .is_none()
    {
        let children = |document: &SettingsBytecode, parent: usize| {
            let children = document.instances.iter();
            children
                .filter(|instance| instance.parent_index == Some(parent))
                .map(|instance| (instance.name.clone(), instance.class_name.clone()))
                .collect::<HashSet<_>>()
        };
        let packaged = children(&package, settings_root_indices(&package)[0]);
        return Ok(
            if packaged.is_empty() || !packaged.is_disjoint(&children(document, index)) {
                LockedId::Moved(None)
            } else {
                LockedId::Stays
            },
        );
    }
    if pinned {
        return Ok(LockedId::Stays);
    }
    let storage = target
        .storage
        .as_ref()
        .context("Resolved link target has no ownership information")?;
    let path_holds = target_holds_package(
        document,
        &at_path,
        &storage.source_root,
        (&package, baseline),
    )?;
    let storage = match resolve_link_target_storage(project_root, src_root, moved, true, true) {
        Ok(storage) => storage,
        Err(_) if path_holds => return Ok(LockedId::Stays),
        Err(error) => return Err(error),
    };
    let at_id = link_target_document_selector_parts(
        &target.service,
        &link_target_segments(moved),
        &link_target_ordinals(moved),
        &storage,
        document,
    )?;
    let id_holds =
        target_holds_package(document, &at_id, &storage.source_root, (&package, baseline))?;
    Ok(match (id_holds, path_holds) {
        (true, _) => LockedId::Moved(Some(Box::new(storage))),
        (false, true) => LockedId::Stays,
        (false, false) => LockedId::Unclear,
    })
}

/// The bytes and the instances of each store that only scripts are linked into.
type MirrorStructures = HashMap<PathBuf, (Vec<u8>, SettingsBytecode)>;

fn reconcile_target_names(
    project_root: &Path,
    src_root: &Path,
    targets: &mut [ResolvedLinkTarget],
    (documents, structures): (&HashMap<PathBuf, SettingsBytecode>, &MirrorStructures),
    manifest: &mut LinkManifest,
    (lock, named): (&mut super::LinkLock, &dyn Fn(&ResolvedLinkTarget) -> bool),
) -> Result<bool> {
    let mut changed = false;
    for target in targets {
        // A detached target stays detached wherever its instance goes.
        if !target.resolved || target.broken {
            continue;
        }
        let Some(storage) = target.storage.as_ref() else {
            continue;
        };
        let Some(settings_file) = storage.settings_file.as_ref() else {
            continue;
        };
        let old_segments = target.target_segments.clone();
        let old_ordinals = target.target_ordinals.clone();
        let old_key = link_target_key(&target.service, &old_segments, &old_ordinals);
        let Some(entry) = lock.entries.get(&target.link_id) else {
            continue;
        };
        let Some(settings_id) = entry
            .targets
            .get(&old_key)
            .and_then(|target| target.settings_id.as_deref())
        else {
            continue;
        };
        let document = (documents.get(settings_file))
            .or_else(|| structures.get(settings_file).map(|(_, document)| document));
        let Some(document) = document else {
            continue;
        };
        let Some(actual) = link_target_from_settings_id(target, document, settings_id) else {
            continue;
        };
        let new_segments = link_target_segments(&actual);
        let new_ordinals = link_target_ordinals(&actual);
        if old_segments == new_segments && old_ordinals == new_ordinals {
            continue;
        }
        let baseline = entry.files.get(&package_lock_key(
            "package-target",
            &target.service,
            &old_segments,
            &old_ordinals,
        ));
        let detached = manifest
            .broken
            .iter()
            .map(link_target_ref_key)
            .collect::<HashSet<_>>();
        let taken = manifest
            .links
            .iter()
            .flat_map(|link| &link.targets)
            .filter(|other| other.service == target.service)
            .map(|other| (link_target_ref_key(other), other))
            .filter(|(key, _)| *key != old_key && !detached.contains(key))
            .any(|(_, other)| {
                let (segments, ordinals) =
                    (link_target_segments(other), link_target_ordinals(other));
                selector_starts_with(&new_segments, &new_ordinals, &segments, &ordinals)
                    || selector_starts_with(&segments, &ordinals, &new_segments, &new_ordinals)
            });
        if target.package_source.is_none() {
            let held = &entry.targets[&old_key].files;
            let moved = (settings_id, &actual);
            let found = match taken {
                true => None,
                false => {
                    moved_mirror_files((project_root, src_root), target, document, moved, held)?
                }
            };
            let Some((storage, files)) = found else {
                continue;
            };
            let entry = lock.entries.get_mut(&target.link_id);
            if let Some(locked) = entry.and_then(|entry| entry.targets.get_mut(&old_key)) {
                for (old, new) in target.files.iter().zip(&files) {
                    let [old, new] =
                        [old, new].map(|file| link_mirror_lock_key(project_root, &file.mirror));
                    if let Some(held) = locked.files.remove(&old) {
                        locked.files.insert(new, held);
                    }
                }
            }
            target.files = files;
            follow_target(target, actual, storage, manifest, lock)?;
            changed = true;
            continue;
        }
        let new_storage = match locked_id_target(
            (project_root, src_root),
            target,
            document,
            (settings_id, &actual),
            (taken, named(target)),
            baseline.map(String::as_str),
        )? {
            LockedId::Stays => continue,
            LockedId::Unclear => {
                target.resolved = false;
                let place = |segments: &[String], ordinals: &[usize]| {
                    let ordinals = link_target_output_ordinals(ordinals.to_vec());
                    let mut place = format!("{}.{}", target.service, segments.join("."));
                    if !ordinals.is_empty() {
                        place.push_str(&format!(" (ords {ordinals:?})"));
                    }
                    place
                };
                target.unresolved_reason = Some(format!(
                    "the lock's id for target {} is on {} and neither holds the package; `rbx lk --force-target` with the target's selector writes the package at its path, `rbx lkm` moves the target",
                    place(&old_segments, &old_ordinals),
                    place(&new_segments, &new_ordinals)
                ));
                continue;
            }
            LockedId::Moved(storage) => storage,
        };
        let new_storage = match new_storage {
            Some(storage) => *storage,
            None => resolve_link_target_storage(project_root, src_root, &actual, true, true)?,
        };
        follow_target(target, actual, new_storage, manifest, lock)?;
        changed = true;
    }
    Ok(changed)
}

/// Writes that `target` stands at `actual` now to the manifest and the lock.
fn follow_target(
    target: &mut ResolvedLinkTarget,
    actual: LinkTargetRef,
    storage: LinkTargetStorage,
    manifest: &mut LinkManifest,
    lock: &mut super::LinkLock,
) -> Result<()> {
    let new_segments = link_target_segments(&actual);
    let new_ordinals = link_target_ordinals(&actual);
    let new_key = link_target_ref_key(&actual);
    let old_key = link_target_key(
        &target.service,
        &target.target_segments,
        &target.target_ordinals,
    );
    let link = (manifest.links.iter_mut()).find(|link| link.id == target.link_id);
    let targets = link.into_iter().flat_map(|link| &mut link.targets);
    let mut targets = targets.filter(|candidate| link_target_ref_key(candidate) == old_key);
    *(targets.next()).context("Renium link target disappeared while updating its name")? = actual;
    manifest.broken.retain(|candidate| {
        let key = link_target_ref_key(candidate);
        key != old_key && key != new_key
    });
    if let Some(entry) = lock.entries.get_mut(&target.link_id) {
        migrate_link_target_lock(
            entry,
            &target.service,
            &target.target_segments,
            &target.target_ordinals,
            &target.service,
            &new_segments,
            &new_ordinals,
        );
    }
    target.target_segments = new_segments;
    target.target_ordinals = new_ordinals;
    target.storage = Some(storage);
    Ok(())
}

/// Whether the instance with the locked id is the copy of a script or folder
/// source under a new name or parent: nothing stands at the manifest path, and
/// a file there still holds the text the link gave it. An id Renium made stays
/// with its instance, so a copy that was edited since counts too.
fn moved_mirror_files(
    (project_root, src_root): (&Path, &Path),
    target: &ResolvedLinkTarget,
    document: &SettingsBytecode,
    (settings_id, moved): (&str, &LinkTargetRef),
    held: &BTreeMap<String, String>,
) -> Result<Option<(LinkTargetStorage, Vec<super::LinkFilePair>)>> {
    let (service, segments, ordinals) = link_target_document_selector(target, document)?;
    let at_path =
        resolve_editor_instance_by_path_ordinals(document, &service, &segments, &ordinals);
    let is_twin = link_target_ordinals(moved).iter().any(|at| *at != 1);
    let Some(source) = target
        .source_path
        .as_ref()
        .filter(|_| at_path.is_none() && !is_twin)
    else {
        return Ok(None);
    };
    let storage = resolve_link_target_storage(project_root, src_root, moved, true, true)?;
    let files = super::mirror_files(project_root, moved, &storage, source, source.is_dir())?;
    let holds = |(old, new): (&super::LinkFilePair, &super::LinkFilePair)| {
        let held = held.get(&link_mirror_lock_key(project_root, &old.mirror));
        let text = fs::read(&new.mirror).ok();
        text.zip(held)
            .is_some_and(|(text, held)| *held == fnv1a_hex(&text))
    };
    let is_there = files.iter().any(|file| file.mirror.exists());
    let is_copy = is_there
        && (settings_id.starts_with("editor:") || target.files.iter().zip(&files).any(holds));
    Ok(is_copy.then_some((storage, files)))
}

/// The path of the instance that a target's path meets under another letter
/// case. The files of both would share one folder.
fn case_twin(
    document: &SettingsBytecode,
    (service, segments, ordinals): &(String, Vec<String>, Vec<usize>),
) -> Option<String> {
    let mut parent = editor_service_root_index(document, service)?;
    for depth in 0..segments.len() {
        let exact = resolve_editor_instance_by_path_ordinals(
            document,
            service,
            &segments[..=depth],
            ordinals,
        );
        let Some(exact) = exact else {
            let twin = document.instances.iter().find(|instance| {
                instance.parent_index == Some(parent)
                    && instance.name != segments[depth]
                    && instance.name.eq_ignore_ascii_case(&segments[depth])
            })?;
            let above = std::iter::once(service).chain(&segments[..depth]);
            let path = above.chain([&twin.name]).map(String::as_str);
            return Some(path.collect::<Vec<_>>().join("."));
        };
        parent = exact;
    }
    None
}

fn case_twin_refusal(target: &str, twin: &str) -> String {
    format!(
        "{target} differs from {twin} only in letter case, so their files would share one folder; write it as {twin} or take another name"
    )
}

/// Refuses a target `rbx lk` could not put a copy at.
fn check_new_target(project_root: &Path, src_root: &Path, target: &LinkTargetRef) -> Result<()> {
    let storage = resolve_link_target_storage(project_root, src_root, target, false, true)?;
    let Some(store) = storage.settings_file.as_ref().filter(|file| file.is_file()) else {
        return Ok(());
    };
    let document = SettingsBytecode::read_structure_file(store)?;
    let selector = link_target_document_selector_parts(
        &target.service,
        &link_target_segments(target),
        &link_target_ordinals(target),
        &storage,
        &document,
    )?;
    match case_twin(&document, &selector) {
        Some(twin) => bail!(case_twin_refusal(
            &target_path(&target.service, &link_target_segments(target)),
            &twin
        )),
        None => Ok(()),
    }
}

pub(super) fn target_path(service: &str, segments: &[String]) -> String {
    let segments = segments.iter().map(String::as_str);
    std::iter::once(service)
        .chain(segments)
        .collect::<Vec<_>>()
        .join(".")
}

/// The command that puts a detached or deleted copy back under its link.
fn relink_command(project_root: &Path, target: &ResolvedLinkTarget) -> String {
    let names = std::iter::once(&target.service).chain(&target.target_segments);
    let plain = |name: &String| {
        name.chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-'))
    };
    let single = target.target_ordinals.iter().all(|ordinal| *ordinal == 1);
    let path = if single && names.clone().all(plain) {
        target_path(&target.service, &target.target_segments)
    } else {
        format!("'{}'", json!(names.collect::<Vec<_>>()))
    };
    let ordinals = if single {
        String::new()
    } else {
        format!(" --ords '{}'", json!(target.target_ordinals))
    };
    format!(
        "{} lka --id {} --path {path}{ordinals}",
        rbx_for(project_root),
        target.link_id
    )
}

/// Drops what the lock holds of a target, so that `rbx lk` puts its copy there
/// as for a new one.
fn forget_target(lock: &mut LinkLock, target: &LinkTargetRef) {
    let (segments, ordinals) = (link_target_segments(target), link_target_ordinals(target));
    for entry in lock.entries.values_mut() {
        entry
            .targets
            .remove(&link_target_key(&target.service, &segments, &ordinals));
        for kind in ["package", "package-target"] {
            let key = package_lock_key(kind, &target.service, &segments, &ordinals);
            entry.files.remove(&key);
        }
    }
}

pub(super) fn parse_link_target(
    service: Option<&str>,
    path: &str,
    ordinals: &str,
) -> Result<LinkTargetRef> {
    let (path, ords) = parse_path_and_ordinals(path, ordinals)?;
    let service = match service {
        Some(service) => service,
        None => {
            let first = path.first().context("The link target path is empty")?;
            check_service(first)?;
            first
        }
    };
    let target = LinkTargetRef {
        service: service.to_string(),
        path,
        ords,
    };
    validate_link_target_ref(&target)?;
    Ok(target)
}

pub(super) fn link_target_output_ordinals(ordinals: Vec<usize>) -> Vec<usize> {
    if ordinals.iter().all(|ordinal| *ordinal == 1) {
        Vec::new()
    } else {
        ordinals
    }
}

#[derive(Default)]
pub(super) struct LinkApplyChanges {
    changed_paths: Vec<String>,
    changed_seen: HashSet<String>,
    target_settings_ids: Vec<String>,
    settings_seen: HashSet<String>,
    link_results: Vec<Value>,
    warnings: Vec<String>,
    processed_targets: usize,
    differences: usize,
    manifest_changed: bool,
    pub(super) transaction_writes: BTreeMap<PathBuf, Vec<u8>>,
    transaction_removals: Vec<PathBuf>,
    transaction_prune_dirs: Vec<(PathBuf, PathBuf)>,
    mirror_permissions: BTreeMap<PathBuf, bool>,
    replaced_files: Vec<String>,
}

impl LinkApplyChanges {
    fn displace_files(
        &mut self,
        project_root: &Path,
        source_root: &Path,
        displaced: Vec<(PathBuf, PathBuf)>,
    ) -> Result<()> {
        for (file, destination) in displaced {
            let bytes =
                fs::read(&file).with_context(|| format!("Failed to read {}", file.display()))?;
            self.transaction_writes.insert(destination, bytes);
            self.replaced_files.push(
                file.strip_prefix(project_root)
                    .unwrap_or(&file)
                    .to_string_lossy()
                    .replace('\\', "/"),
            );
            self.remove_package_path(source_root, file);
        }
        Ok(())
    }

    fn warn_replaced_edits(&mut self, project_root: &Path, link: &str, copy: &str) {
        self.warnings.push(format!(
            "{link}: {copy} held changes that did not come from the link, and the link's text replaced them; `{} rev --sync latest` brings them back",
            rbx_for(project_root)
        ));
    }

    fn mark_path(&mut self, path: &Path) {
        if self.changed_seen.insert(path_key(path)) {
            self.changed_paths.push(path.to_string_lossy().into_owned());
        }
    }

    /// Ids are per store, so the service travels with them.
    fn mark_settings_ids(&mut self, service: &str, ids: &[String]) {
        for id in ids {
            let qualified = format!("{service}/{id}");
            if self.settings_seen.insert(qualified.clone()) {
                self.target_settings_ids.push(qualified);
            }
        }
    }

    fn remove_package_path(&mut self, source_root: &Path, path: PathBuf) {
        if let Some(parent) = path.parent() {
            self.transaction_prune_dirs
                .push((source_root.to_path_buf(), parent.to_path_buf()));
        }
        self.mark_path(&path);
        self.transaction_removals.push(path);
    }

    fn mark_deleted_target(
        &mut self,
        project_root: &Path,
        manifest: &mut LinkManifest,
        target: &ResolvedLinkTarget,
        check: bool,
        package: bool,
    ) {
        if !check {
            self.manifest_changed |= mark_manifest_target_broken(manifest, target);
        }
        self.differences += 1;
        self.processed_targets += 1;
        self.warnings.push(format!(
            "{}: {} was deleted, so its link is off; `{}`, then `{} lk` puts it back",
            target.link_id,
            target_path(&target.service, &target.target_segments),
            relink_command(project_root, target),
            rbx_for(project_root)
        ));
        let mut result = json!({
            "id": target.link_id,
            "service": target.service,
            "path": target.target_segments,
            "readOnly": target.read_only,
            "resolvedRef": target.resolved_ref,
            "skipped": true,
            "broken": true,
            "deletedTarget": true,
        });
        if package {
            result["package"] = Value::Bool(true);
        }
        self.link_results.push(result);
    }
}

fn legacy_target_fingerprint(
    document: &SettingsBytecode,
    (service, segments, ordinals): &(String, Vec<String>, Vec<usize>),
    service_dir: &Path,
) -> Result<Option<String>> {
    if resolve_editor_instance_by_path_ordinals(document, service, segments, ordinals).is_none() {
        return Ok(None);
    }
    let inlined = inline_target_sources(document, service, service_dir, segments, ordinals)?;
    super::legacy_package_target_fingerprint(&inlined, service, segments, ordinals)
}

/// Compares a target with its package. With `stray_files` a file under the
/// target's folder that no instance of the target owns (a script added to a
/// read-only copy) is a difference too.
fn compare_package_target(
    document: &SettingsBytecode,
    (service, segments, ordinals): &(String, Vec<String>, Vec<usize>),
    service_dir: &Path,
    (package, package_fingerprint): (&SettingsBytecode, &str),
    stray_files: bool,
) -> Result<(Option<String>, bool, Option<String>)> {
    if resolve_editor_instance_by_path_ordinals(document, service, segments, ordinals).is_none() {
        return Ok((None, false, None));
    }
    let inlined = inline_target_sources(document, service, service_dir, segments, ordinals)?;
    let stray = if stray_files {
        stray_target_files(document, service, service_dir, segments, ordinals)?
    } else {
        Vec::new()
    };
    let matches = package_target_matches(
        &inlined,
        service,
        segments,
        ordinals,
        package,
        package_fingerprint,
    )? && stray.is_empty();
    let detail = if matches {
        None
    } else if let Some(path) = stray.first() {
        Some(format!("stray file {}", path.display()))
    } else {
        package_target_difference(&inlined, service, segments, ordinals, package)?
    };
    Ok((
        package_target_fingerprint(&inlined, service, segments, ordinals)?,
        matches,
        detail,
    ))
}

/// Writes the restored target's scripts to their files. A record that
/// carries no Source (a pull keeps its scripts' text aside) takes the text
/// of the package record at the same path; without one, an existing file
/// is kept and no file is created, so a restore can never truncate a script.
pub(super) fn externalize_target_scripts(
    document: &mut SettingsBytecode,
    (service, segments, ordinals): &(String, Vec<String>, Vec<usize>),
    service_dir: &Path,
    package: Option<&SettingsBytecode>,
    read_only: bool,
    changes: &mut LinkApplyChanges,
) -> Result<bool> {
    let Some(root) =
        resolve_editor_instance_by_path_ordinals(document, service, segments, ordinals)
    else {
        return Ok(false);
    };
    let mut subtree = Vec::new();
    collect_settings_subtree_preorder(&settings_children_by_parent(document), root, &mut subtree);
    let source_paths = build_editor_source_paths_by_index(document, service, service_dir);
    let package_sources = package
        .and_then(|package| {
            settings_root_indices(package)
                .first()
                .copied()
                .map(|root| (package, root))
        })
        .map(|(package, package_root)| {
            let keys = subtree_relative_indices(package, package_root);
            let by_target = subtree_relative_indices(document, root)
                .into_iter()
                .map(|(key, index)| (index, key))
                .collect::<HashMap<_, _>>();
            (package, keys, by_target)
        });
    let mut externalized = false;
    for index in subtree {
        let (Some(Some(path)), Some(instance)) =
            (source_paths.get(index), document.instances.get_mut(index))
        else {
            continue;
        };
        if !is_lua_source_class(&instance.class_name) {
            continue;
        }
        let source = match instance.properties.get("Source") {
            Some(Value::String(source)) if source == EXTERNAL_SOURCE_MARKER => continue,
            Some(Value::String(source)) => Some(source.clone()),
            _ => package_sources
                .as_ref()
                .and_then(|(package, keys, by_target)| {
                    let key = by_target.get(&index)?;
                    let record = &package.instances[*keys.get(key)?];
                    match record.properties.get("Source") {
                        Some(Value::String(source)) if source != EXTERNAL_SOURCE_MARKER => {
                            Some(source.clone())
                        }
                        _ => None,
                    }
                }),
        };
        ensure_existing_ancestor_inside(service_dir, path, "linked script file")?;
        let Some(source) = source else {
            // A package that carries no source for this script says nothing
            // about its text: keep the consumer's file rather than truncating
            // it, and leave the record alone when there is no file either.
            if fs::metadata(path).is_ok_and(|metadata| metadata.len() > 0) {
                instance.properties.insert(
                    "Source".to_string(),
                    Value::String(EXTERNAL_SOURCE_MARKER.to_string()),
                );
                changes.mirror_permissions.insert(path.clone(), read_only);
                externalized = true;
            }
            continue;
        };
        instance.properties.insert(
            "Source".to_string(),
            Value::String(EXTERNAL_SOURCE_MARKER.to_string()),
        );
        changes.mark_settings_ids(service, std::slice::from_ref(&instance.settings_id));
        changes.mark_path(path);
        changes.mirror_permissions.insert(path.clone(), read_only);
        changes
            .transaction_writes
            .insert(path.clone(), source.into_bytes());
        externalized = true;
    }
    Ok(externalized)
}

struct LinkApplyState<'a> {
    src_root: &'a Path,
    other_documents: &'a mut HashMap<PathBuf, SettingsBytecode>,
    mirror_structures: &'a mut HashMap<PathBuf, (Vec<u8>, SettingsBytecode)>,
    settings_outputs: &'a mut HashMap<PathBuf, PathBuf>,
    dirty_settings: &'a mut HashSet<String>,
}

struct PackageLinkApply<'a, 'b> {
    args: &'a LinkApplyArgs,
    restoring: Option<&'a pull::PullRestorePolicy>,
    project_root: &'a Path,
    target: &'a ResolvedLinkTarget,
    target_forced: bool,
    storage: &'a LinkTargetStorage,
    settings_file: &'a Path,
    document_selector: &'a (String, Vec<String>, Vec<usize>),
    state: &'a mut LinkApplyState<'b>,
    document: &'a mut SettingsBytecode,
    lock_entry: &'a mut LinkLockEntry,
    manifest: &'a mut LinkManifest,
    changes: &'a mut LinkApplyChanges,
}

fn canonicalize_stale_ref_stores(
    settings_file: &Path,
    document: &mut SettingsBytecode,
    stale_ref_stores: &BTreeSet<PathBuf>,
    state: &mut LinkApplyState<'_>,
    changes: &mut LinkApplyChanges,
) -> Result<()> {
    let empty = SettingsBytecode {
        version: document.version,
        instances: Vec::new(),
    };
    let mut subset = HashMap::with_capacity(stale_ref_stores.len() + 1);
    subset.insert(
        settings_file.to_path_buf(),
        std::mem::replace(document, empty),
    );
    for path in stale_ref_stores {
        let loaded = if let Some(doc) = state.other_documents.remove(path) {
            doc
        } else if let Some((raw, _)) = state.mirror_structures.remove(path) {
            crate::settings::bytecode::decode_settings_bytecode(&raw)
                .with_context(|| format!("Failed to read {}", path.display()))?
        } else {
            SettingsBytecode::read_file(path)
                .with_context(|| format!("Failed to read {}", path.display()))?
        };
        state
            .settings_outputs
            .entry(path.clone())
            .or_insert_with(|| path.clone());
        subset.insert(path.clone(), loaded);
    }
    let changed = super::canonicalize_loaded_settings_documents(&mut subset)?;
    if let Some(updated_target) = subset.remove(settings_file) {
        *document = updated_target;
    }
    for (path, updated) in subset {
        if changed.contains(&path) {
            state.dirty_settings.insert(exact_path_key(&path));
            changes.mark_path(&path);
        }
        state.other_documents.insert(path, updated);
    }
    Ok(())
}

impl PackageLinkApply<'_, '_> {
    fn apply(self) -> Result<bool> {
        let Self {
            args,
            restoring,
            project_root,
            target,
            target_forced,
            storage,
            settings_file,
            document_selector,
            state,
            document,
            lock_entry,
            manifest,
            changes,
        } = self;
        let mut document_changed = false;
        let package_path = target
            .package_source
            .as_ref()
            .context("Package link target has no package source")?;
        let (document_service, document_segments, document_ordinals) = document_selector;
        let lock_key = package_lock_key(
            "package",
            &target.service,
            &target.target_segments,
            &target.target_ordinals,
        );
        let target_fingerprint_key = package_lock_key(
            "package-target",
            &target.service,
            &target.target_segments,
            &target.target_ordinals,
        );
        let package_doc = SettingsBytecode::read_file(package_path)?;
        let package_fingerprint = package_document_fingerprint(&package_doc)?;
        let package_hash = fs::read(package_path).map(|bytes| fnv1a_hex(&bytes)).ok();
        let shared_replaced_dir = if let Some(policy) = restoring {
            policy
                .displaced_directory(target)
                .map(|path| project_root.join(path))
        } else {
            (args.shared_consumer
                && shared::experience_package_path(project_root, &package_path.to_string_lossy())
                    .is_some())
            .then(|| {
                project_root
                    .join(".renium")
                    .join("link-replaced")
                    .join(&target.link_id)
            })
        };
        let replaced_before = changes.replaced_files.len();
        let target_exists = resolve_editor_instance_by_path_ordinals(
            document,
            document_service,
            document_segments,
            document_ordinals,
        )
        .is_some();
        let (target_fingerprint, target_matches_package, drift_detail) = compare_package_target(
            document,
            document_selector,
            &storage.source_root,
            (&package_doc, &package_fingerprint),
            target.read_only || shared_replaced_dir.is_some(),
        )?;
        if !target_exists && lock_entry.files.contains_key(&lock_key) && !target_forced {
            changes.mark_deleted_target(project_root, manifest, target, args.check, true);
            // The id named the deleted instance; one given out again later is another instance's.
            if !args.check
                && let Some(locked) = lock_entry.targets.get_mut(&link_target_key(
                    &target.service,
                    &target.target_segments,
                    &target.target_ordinals,
                ))
            {
                locked.settings_id = None;
            }
            return Ok(false);
        }
        let previous_package_hash = lock_entry.files.get(&lock_key).cloned();
        let previous_target_fingerprint = lock_entry.files.get(&target_fingerprint_key).cloned();
        let has_three_way_baseline =
            previous_package_hash.is_some() && previous_target_fingerprint.is_some();
        let package_changed_from_baseline = previous_package_hash
            .as_ref()
            .zip(package_hash.as_ref())
            .is_some_and(|(previous, current)| previous != current);
        let target_changed_from_baseline = match previous_target_fingerprint.as_deref() {
            None => false,
            Some(previous) if super::fingerprint_is_current(previous) => {
                target_fingerprint.as_deref() != Some(previous)
            }
            Some(previous) => {
                legacy_target_fingerprint(document, document_selector, &storage.source_root)?
                    .as_deref()
                    != Some(previous)
            }
        };
        let unchanged = target_exists
            && target_matches_package
            && package_hash.is_some()
            && lock_entry.files.get(&lock_key) == package_hash.as_ref();
        let package_conflict = !target.read_only
            && has_three_way_baseline
            && package_changed_from_baseline
            && target_changed_from_baseline
            && !target_matches_package;
        let preserved_target_edits = !target.read_only
            && target_exists
            && !target_matches_package
            && (!has_three_way_baseline
                || target_changed_from_baseline && !package_changed_from_baseline
                || package_conflict);

        if args.check {
            if !unchanged {
                changes.differences += 1;
            }
        } else if !unchanged && (!preserved_target_edits || target_forced) {
            if !target_matches_package {
                if restoring.is_none()
                    && target_exists
                    && (target_changed_from_baseline || !has_three_way_baseline)
                {
                    changes.warn_replaced_edits(
                        project_root,
                        &target.link_id,
                        &target_path(&target.service, &target.target_segments),
                    );
                }
                let (mut external_references, stale_ref_stores) =
                    referenced_settings_ids_outside_files(
                        state.src_root,
                        state.other_documents,
                        settings_file,
                        document,
                    )?;
                if let Some(policy) = restoring {
                    external_references.extend(policy.outside_references()?.iter().cloned());
                }
                if restoring.is_none() && !stale_ref_stores.is_empty() {
                    canonicalize_stale_ref_stores(
                        settings_file,
                        document,
                        &stale_ref_stores,
                        state,
                        changes,
                    )?;
                }
                let package = SettingsBytecode::read_file(package_path)?;
                let materialized = materialize_package_target(
                    document,
                    PackageMaterialization {
                        service_dir: &storage.source_root,
                        service: document_service,
                        target_segments: document_segments,
                        target_ordinals: document_ordinals,
                        package: &package,
                        label: "Package",
                        filesystem_target: storage.filesystem_target,
                        plans_removals: true,
                        external_references: &external_references,
                        displace_into: shared_replaced_dir.as_deref(),
                    },
                )?;
                document_changed = true;
                for path in materialized.removals {
                    changes.remove_package_path(&storage.source_root, path);
                }
                changes.displace_files(
                    project_root,
                    &storage.source_root,
                    materialized.displaced,
                )?;
                changes.mark_settings_ids(document_service, &materialized.settings_ids);
                changes.mark_path(settings_file);
                changes.differences += 1;
            }
            if let Some(hash) = package_hash {
                lock_entry.files.insert(lock_key, hash);
            }
            lock_entry
                .files
                .insert(target_fingerprint_key, package_fingerprint);
        } else if target_forced {
            let settings_ids = package_target_settings_ids(
                document,
                document_service,
                document_segments,
                document_ordinals,
            );
            changes.mark_settings_ids(document_service, &settings_ids);
            if !settings_ids.is_empty() {
                changes.mark_path(settings_file);
            }
        } else if !preserved_target_edits
            && lock_entry.files.get(&target_fingerprint_key) != Some(&package_fingerprint)
        {
            lock_entry
                .files
                .insert(target_fingerprint_key, package_fingerprint);
        } else if preserved_target_edits {
            changes.differences += 1;
            if package_conflict {
                changes.warnings.push(format!(
                    "{}: both the package and writable target {}.{} changed since the last apply",
                    target.link_id,
                    target.service,
                    target.target_segments.join(".")
                ));
            }
        }
        let is_kept_as_the_package =
            shared_replaced_dir.is_some() || restoring.is_some() || target.read_only;
        if !args.check
            && externalize_target_scripts(
                document,
                document_selector,
                &storage.source_root,
                (is_kept_as_the_package.then(|| SettingsBytecode::read_file(package_path)))
                    .and_then(Result::ok)
                    .as_ref(),
                is_kept_as_the_package,
                changes,
            )?
        {
            document_changed = true;
            changes.mark_path(settings_file);
        }
        changes.processed_targets += 1;
        let settings_ids = package_target_settings_ids(
            document,
            document_service,
            document_segments,
            document_ordinals,
        );
        let root_settings_id = settings_ids.first().cloned();
        lock_entry
            .targets
            .entry(link_target_key(
                &target.service,
                &target.target_segments,
                &target.target_ordinals,
            ))
            .or_default()
            .settings_id
            .clone_from(&root_settings_id);
        let mut result = json!({
            "id": target.link_id,
            "service": target.service,
            "path": target.target_segments,
            "rootSettingsId": root_settings_id,
            "readOnly": target.read_only,
            "resolvedRef": target.resolved_ref,
            "settingsIds": settings_ids,
            "package": true,
            "skipped": unchanged || preserved_target_edits,
            "forced": target_forced && (unchanged || preserved_target_edits),
            "targetDrift": target_exists && !target_matches_package,
            "drift": drift_detail,
            "preservedEdits": preserved_target_edits,
            "conflict": package_conflict,
        });
        if restoring.is_some() && !target_matches_package {
            result["pullRestore"] = json!({
                "link": target.link_id,
                "path": std::iter::once(target.service.as_str())
                    .chain(target.target_segments.iter().map(String::as_str))
                    .collect::<Vec<_>>().join("."),
                "ords": target.target_ordinals,
                "restored": true,
                "state": "updated",
                "replaced": changes.replaced_files.len() - replaced_before,
                "targetExists": target_exists,
                "difference": drift_detail,
            });
        }
        changes.link_results.push(result);
        Ok(document_changed)
    }
}

struct MirrorLinkApply<'a> {
    args: &'a LinkApplyArgs,
    project_root: &'a Path,
    target: &'a ResolvedLinkTarget,
    target_forced: bool,
    storage: &'a LinkTargetStorage,
    document_selector: Option<&'a (String, Vec<String>, Vec<usize>)>,
    settings_file: Option<&'a Path>,
    documents: &'a mut HashMap<PathBuf, SettingsBytecode>,
    mirror_structures: &'a mut HashMap<PathBuf, (Vec<u8>, SettingsBytecode)>,
    dirty_settings: &'a mut HashSet<String>,
    lock_entry: &'a mut LinkLockEntry,
    manifest: &'a mut LinkManifest,
    changes: &'a mut LinkApplyChanges,
}

fn mirror_structure_matches_spec(
    raw_bytes: &[u8],
    structure: &SettingsBytecode,
    spec: &crate::editor::types::EditorSourcePathSpec,
) -> Result<Option<String>> {
    let index = crate::editor::document::EditorDocumentIndex::new(structure);
    let Some(target_index) = index.source_target(structure, spec) else {
        return Ok(None);
    };
    let instance = &structure.instances[target_index];
    if instance.class_name != spec.class_name {
        return Ok(None);
    }
    let rows =
        crate::settings::bytecode::blocks::BlockStore::open(raw_bytes)?.rows(&[target_index])?;
    let rc_val = rows
        .first()
        .and_then(|(_, v)| v.properties.get("RunContext"));
    let rc_name = rc_val.and_then(|v| {
        v.as_str()
            .or_else(|| v.as_object()?.get("name").and_then(Value::as_str))
    });
    let ok = if instance.class_name == "Script" {
        spec.run_context
            .as_deref()
            .is_none_or(|exp| rc_name.is_some_and(|act| act.eq_ignore_ascii_case(exp)))
    } else {
        rc_val.is_none()
    };
    Ok(ok.then(|| instance.settings_id.clone()))
}

impl MirrorLinkApply<'_> {
    fn apply(self) -> Result<()> {
        let Self {
            args,
            project_root,
            target,
            target_forced,
            storage,
            document_selector,
            settings_file,
            documents,
            mirror_structures,
            dirty_settings,
            lock_entry,
            manifest,
            changes,
        } = self;
        let mut settings_ids = Vec::new();
        let mut source_writes = Vec::new();
        let mut preserved_edits = Vec::new();
        let target_lock_key = link_target_key(
            &target.service,
            &target.target_segments,
            &target.target_ordinals,
        );
        let target_lock = lock_entry.targets.entry(target_lock_key).or_default();
        let locked_mirror_keys = target
            .files
            .iter()
            .map(|pair| link_mirror_lock_key(project_root, &pair.mirror))
            .collect::<Vec<_>>();
        let target_was_previously_applied = locked_mirror_keys
            .iter()
            .any(|key| target_lock.files.contains_key(key));
        let target_exists = if let Some((service, segments, ordinals)) = document_selector
            && let Some(settings_file) = settings_file
            && let Some(document) = documents
                .get(settings_file)
                .or_else(|| mirror_structures.get(settings_file).map(|(_, doc)| doc))
        {
            resolve_editor_instance_by_path_ordinals(document, service, segments, ordinals)
                .is_some()
        } else {
            target.files.iter().any(|pair| pair.mirror.exists())
        };
        let missing_locked_mirror = target
            .files
            .iter()
            .zip(&locked_mirror_keys)
            .any(|(pair, key)| target_lock.files.contains_key(key) && !pair.mirror.exists());
        if target_was_previously_applied
            && (!target_exists || missing_locked_mirror)
            && !target_forced
        {
            changes.mark_deleted_target(project_root, manifest, target, args.check, false);
            return Ok(());
        }
        for (pair, lock_key) in target.files.iter().zip(&locked_mirror_keys) {
            let content = fs::read_to_string(&pair.canonical).with_context(|| {
                format!("Failed to read link source {}", pair.canonical.display())
            })?;
            let mirror_current = fs::read_to_string(&pair.mirror).ok();
            let mirror_changed = mirror_current.as_deref() != Some(content.as_str());
            let locally_edited = mirror_changed
                && !target_forced
                && !target.read_only
                && mirror_current.as_ref().is_some_and(|current| {
                    target_lock
                        .files
                        .get(lock_key)
                        .is_some_and(|synced| *synced != fnv1a_hex(current.as_bytes()))
                });
            if !args.check && !locally_edited && mirror_changed {
                if mirror_current.as_ref().is_some_and(|current| {
                    target_lock.files.get(lock_key) != Some(&fnv1a_hex(current.as_bytes()))
                }) {
                    changes.warn_replaced_edits(project_root, &target.link_id, lock_key);
                }
                changes
                    .transaction_writes
                    .insert(pair.mirror.clone(), content.as_bytes().to_vec());
            }
            if mirror_changed {
                changes.differences += 1;
            }
            if locally_edited {
                preserved_edits.push(pair.mirror.to_string_lossy().into_owned());
            }
            let mut structure_changed = false;
            let mut target_settings_id = None;
            if let Some((service, _, _)) = document_selector
                && let Some(settings_file) = settings_file
                && let Some(spec) = infer_editor_source_path_spec_in_service(
                    &storage.source_root,
                    service,
                    &pair.mirror,
                )
            {
                let matched_in_structure = if !documents.contains_key(settings_file)
                    && let Some((raw_bytes, structure)) = mirror_structures.get(settings_file)
                {
                    mirror_structure_matches_spec(raw_bytes, structure, &spec)?
                } else {
                    None
                };
                if let Some(id) = matched_in_structure {
                    settings_ids.push(id.clone());
                    target_settings_id = Some(id);
                } else {
                    if !documents.contains_key(settings_file)
                        && let Some((raw_bytes, _)) = mirror_structures.remove(settings_file)
                    {
                        documents.insert(
                            settings_file.to_path_buf(),
                            crate::settings::bytecode::decode_settings_bytecode(&raw_bytes)
                                .with_context(|| {
                                    format!("Failed to read {}", settings_file.display())
                                })?,
                        );
                    }
                    if let Some(document) = documents.get_mut(settings_file) {
                        let ensured = ensure_editor_source_target_in_bytecode(document, &spec)?;
                        structure_changed = ensured.changed;
                        if let Some(id) = ensured.target.settings_id {
                            settings_ids.push(id.clone());
                            target_settings_id = Some(id);
                        }
                        if structure_changed {
                            dirty_settings.insert(exact_path_key(settings_file));
                            changes.mark_path(settings_file);
                        }
                    }
                }
            }
            let target_changed = structure_changed || mirror_changed && !locally_edited;
            if target_changed {
                if let Some(id) = target_settings_id {
                    changes.mark_settings_ids(&target.service, &[id]);
                }
                changes.mark_path(&pair.mirror);
                source_writes.push(json!({
                    "path": pair.mirror.to_string_lossy(),
                }));
            }
            if !locally_edited {
                target_lock
                    .files
                    .insert(lock_key.clone(), fnv1a_hex(content.as_bytes()));
            }
            if !args.check {
                changes
                    .mirror_permissions
                    .insert(pair.mirror.clone(), target.read_only);
            }
        }
        let current_mirror_keys = locked_mirror_keys.into_iter().collect::<HashSet<_>>();
        let stale_keys = target_lock
            .files
            .keys()
            .filter(|key| !current_mirror_keys.contains(*key))
            .cloned()
            .collect::<Vec<_>>();
        for key in stale_keys {
            let mirror = project_root.join(key.replace('/', std::path::MAIN_SEPARATOR_STR));
            let locally_edited = !target_forced
                && !target.read_only
                && fs::read_to_string(&mirror).ok().is_some_and(|current| {
                    target_lock
                        .files
                        .get(&key)
                        .is_some_and(|synced| *synced != fnv1a_hex(current.as_bytes()))
                });
            if args.check {
                if mirror.exists() {
                    changes.differences += 1;
                }
                continue;
            }
            if locally_edited {
                preserved_edits.push(mirror.to_string_lossy().into_owned());
            } else if mirror.exists() {
                changes.transaction_removals.push(mirror.clone());
                changes.differences += 1;
                changes.mark_path(&mirror);
            }
            target_lock.files.remove(&key);
        }
        changes.processed_targets += 1;
        let root_settings_id = document_selector.zip(settings_file).and_then(
            |((service, segments, ordinals), settings_file)| {
                let document = documents
                    .get(settings_file)
                    .or_else(|| mirror_structures.get(settings_file).map(|(_, doc)| doc))?;
                let index = resolve_editor_instance_by_path_ordinals(
                    document, service, segments, ordinals,
                )?;
                Some(document.instances[index].settings_id.clone())
            },
        );
        target_lock.settings_id.clone_from(&root_settings_id);
        changes.link_results.push(json!({
            "id": target.link_id,
            "service": target.service,
            "path": target.target_segments,
            "rootSettingsId": root_settings_id,
            "readOnly": target.read_only,
            "resolvedRef": target.resolved_ref,
            "settingsIds": settings_ids,
            "sourceWrites": source_writes,
            "preservedEdits": preserved_edits,
        }));
        Ok(())
    }
}

fn load_place_or_experience(
    args: &mut ProjectSourceArgs,
    manifest: &Path,
    experience: bool,
) -> Result<Option<(PathBuf, PathBuf, PathBuf, LinkManifest)>> {
    if experience {
        return Ok(None);
    }
    let found = load_link_project(args, manifest).map(Some);
    match shared::shares_links(&args.project_root)? {
        true => no_place_chosen(found),
        false => found,
    }
}

pub(crate) fn link_apply(mut args: LinkApplyArgs) -> Result<()> {
    let Some((project_root, src_root, manifest_path, manifest)) =
        load_place_or_experience(&mut args.project, &args.manifest, args.experience)?
    else {
        let result = shared::experience_shared_links(
            &args.project.project_root,
            args.link.as_deref(),
            args.check,
        )?;
        print_json_output(&result, args.pretty)?;
        if result.get("ok") != Some(&Value::Bool(true)) {
            bail!("Some shared links could not be applied; see shared[].error and errors");
        }
        return Ok(());
    };
    let shared = shared::apply_place_shared_links(&project_root, args.link.as_deref(), args.check)?;
    args.shared_consumer |= shared.is_some();
    let (mut result, warning_count) =
        apply_project_links(&args, &project_root, &src_root, &manifest_path, manifest)?;
    if let Some(shared) = shared {
        result["shared"] = shared;
    }
    print_json_output(&result, args.pretty)?;
    if args.strict && warning_count > 0 {
        bail!("link-apply finished with {warning_count} warning(s) and --strict is set");
    }
    Ok(())
}

pub(super) fn apply_project_links(
    args: &LinkApplyArgs,
    project_root: &Path,
    src_root: &Path,
    manifest_path: &Path,
    manifest: LinkManifest,
) -> Result<(Value, usize)> {
    apply_project_links_inner(args, project_root, src_root, manifest_path, manifest, None)
        .map(|(result, warnings, _)| (result, warnings))
}

struct LoadedLinkDocuments {
    documents: HashMap<PathBuf, SettingsBytecode>,
    mirror_structures: HashMap<PathBuf, (Vec<u8>, SettingsBytecode)>,
    settings_outputs: HashMap<PathBuf, PathBuf>,
    dirty_settings: HashSet<String>,
    canonicalized_paths: Vec<PathBuf>,
}

fn load_link_settings_documents(
    targets: &[ResolvedLinkTarget],
    target_settings_files: &[PathBuf],
    package_settings_keys: &HashSet<String>,
) -> Result<LoadedLinkDocuments> {
    let mut documents = HashMap::<PathBuf, SettingsBytecode>::new();
    let mut mirror_structures = HashMap::<PathBuf, (Vec<u8>, SettingsBytecode)>::new();
    let mut settings_outputs = HashMap::<PathBuf, PathBuf>::new();
    let mut dirty_settings = HashSet::<String>::new();
    for path in target_settings_files {
        if !path.is_file() {
            continue;
        }
        settings_outputs.insert(path.clone(), path.clone());
        let read_err = || format!("Failed to read {}", path.display());
        if package_settings_keys.contains(&exact_path_key(path)) {
            documents.insert(
                path.clone(),
                SettingsBytecode::read_file(path).with_context(read_err)?,
            );
        } else {
            let bytes = fs::read(path).with_context(read_err)?;
            if crate::settings::bytecode::blocks::reads_in_blocks(&bytes) {
                let structure = crate::settings::bytecode::blocks::BlockStore::open(&bytes)
                    .and_then(|store| store.structure())
                    .with_context(read_err)?;
                mirror_structures.insert(path.clone(), (bytes, structure));
            } else {
                let doc = crate::settings::bytecode::decode_settings_bytecode(&bytes)
                    .with_context(read_err)?;
                documents.insert(path.clone(), doc);
            }
        }
    }
    let mut canonicalized_paths = Vec::new();
    if !package_settings_keys.is_empty() && !documents.is_empty() {
        let changed = super::canonicalize_loaded_settings_documents(&mut documents)?;
        dirty_settings.extend(changed.iter().map(|path| exact_path_key(path)));
        canonicalized_paths.extend(changed);
    }
    for target in targets
        .iter()
        .filter(|target| target.resolved && !target.broken)
    {
        let Some(storage) = target.storage.as_ref() else {
            continue;
        };
        if let Some(settings_file) = storage.settings_file.as_ref()
            && !documents.contains_key(settings_file)
            && !mirror_structures.contains_key(settings_file)
        {
            dirty_settings.insert(exact_path_key(settings_file));
            ensure_settings_document(
                &mut documents,
                &mut settings_outputs,
                storage,
                &target.service,
            );
        } else if let Some(settings_file) = storage.settings_file.as_ref() {
            settings_outputs.insert(
                settings_file.clone(),
                storage
                    .settings_output_file
                    .clone()
                    .unwrap_or_else(|| settings_file.clone()),
            );
        }
    }
    Ok(LoadedLinkDocuments {
        documents,
        mirror_structures,
        settings_outputs,
        dirty_settings,
        canonicalized_paths,
    })
}

fn drop_documents(documents: HashMap<PathBuf, SettingsBytecode>) {
    let documents = documents.into_values();
    documents.for_each(crate::settings::equivalence::drop_settings_document);
}

pub(super) fn apply_project_links_inner(
    args: &LinkApplyArgs,
    project_root: &Path,
    src_root: &Path,
    manifest_path: &Path,
    mut manifest: LinkManifest,
    restoring: Option<&pull::PullRestorePolicy>,
) -> Result<(Value, usize, pull::StudioOverrides)> {
    let project_root = project_root.to_path_buf();
    let src_root = src_root.to_path_buf();
    let manifest_path = manifest_path.to_path_buf();
    let options = LinkResolveOptions {
        only_link: args.link.clone(),
        offline: args.offline || args.check,
        fetch: !args.offline && !args.check,
        read_only: args.check,
        allow_missing_store: true,
        git_path: args.git_path.clone(),
        wally_path: args.wally_path.clone(),
        cache_dir: resolve_link_cache_dir(&project_root, &manifest, args.cache_dir.as_deref())?,
    };
    if let Some(id) = &args.link
        && !manifest.links.iter().any(|link| link.id == *id)
    {
        return Err(no_such_link(&manifest, id));
    }
    let mut targets = resolve_link_targets(&project_root, &src_root, &manifest, &options);
    if !args.check && restoring.is_none() {
        // A copy whose file was moved by hand keeps its instance.
        let gone = |target: &&ResolvedLinkTarget| {
            !target.broken && target.files.iter().any(|file| !file.mirror.exists())
        };
        let stores = targets.iter().filter(gone);
        let mut stores =
            stores.filter_map(|target| target.storage.as_ref()?.settings_file.as_ref());
        if let Some(store) = stores.find(|store| store.is_file()) {
            crate::automation::reconcile::locked_in_line(store, || Ok(()))?;
        }
    }
    let mut target_settings_files: Vec<PathBuf> = targets
        .iter()
        .filter(|target| target.resolved && !target.broken)
        .filter_map(|target| target.storage.as_ref()?.settings_file.clone())
        .collect();
    target_settings_files.sort_by_key(|path| exact_path_key(path));
    target_settings_files.dedup_by(|left, right| exact_path_key(left) == exact_path_key(right));
    let settings_guards = acquire_settings_file_locks(
        target_settings_files
            .iter()
            .filter(|path| path.is_file() || !args.check)
            .map(PathBuf::as_path),
    )?;
    let package_settings_keys: HashSet<String> = targets
        .iter()
        .filter(|target| target.resolved && !target.broken && target.package_source.is_some())
        .filter_map(|target| target.storage.as_ref()?.settings_file.as_ref())
        .map(|path| exact_path_key(path))
        .collect();
    let LoadedLinkDocuments {
        mut documents,
        mut mirror_structures,
        mut settings_outputs,
        mut dirty_settings,
        canonicalized_paths,
    } = load_link_settings_documents(&targets, &target_settings_files, &package_settings_keys)?;
    let forced_targets: Vec<LinkTargetRef> = args
        .force_target
        .iter()
        .map(|raw| {
            let target: LinkTargetRef =
                serde_json::from_str(raw).context("Failed to parse --force-target selector")?;
            validate_link_target_ref(&target)?;
            Ok(target)
        })
        .collect::<Result<_>>()?;
    let named = |target: &ResolvedLinkTarget| {
        forced_targets.iter().any(|forced| {
            forced.service == target.service
                && link_target_segments(forced) == target.target_segments
                && link_target_ordinals(forced) == target.target_ordinals
        })
    };
    let forced = |target: &ResolvedLinkTarget| args.force_targets || named(target);
    let mut lock = read_link_lock(&project_root)?;
    let manifest_changed = restoring.is_none()
        && reconcile_target_names(
            &project_root,
            &src_root,
            &mut targets,
            (&documents, &mirror_structures),
            &mut manifest,
            (&mut lock, &named),
        )?;
    let mut changes = LinkApplyChanges {
        manifest_changed,
        ..Default::default()
    };
    for path in canonicalized_paths {
        changes.mark_path(&path);
    }

    for target in &targets {
        if target.broken {
            continue;
        }
        let target_forced = forced(target);
        if !target.resolved {
            if target.storage.is_none() {
                bail!(
                    "{}: {}",
                    target.link_id,
                    target.unresolved_reason.clone().unwrap_or_default()
                );
            }
            changes.warnings.push(format!(
                "{}: {}{}",
                target.link_id,
                target.unresolved_reason.clone().unwrap_or_default(),
                match target.source_is_local {
                    true => "",
                    false => "; its copy stays as it is",
                }
            ));
            continue;
        }
        let storage = target
            .storage
            .as_ref()
            .context("Resolved link target has no ownership information")?;
        if let Some(settings_file) = storage.settings_file.as_ref()
            && !documents.contains_key(settings_file)
            && !mirror_structures.contains_key(settings_file)
        {
            documents.insert(
                settings_file.clone(),
                SettingsBytecode::read_file(settings_file).with_context(|| {
                    format!(
                        "Failed to read {} link owner settings at {}",
                        storage.owner,
                        settings_file.display()
                    )
                })?,
            );
        }
        if let Some(settings_file) = storage.settings_file.as_ref() {
            settings_outputs.insert(
                settings_file.clone(),
                storage
                    .settings_output_file
                    .clone()
                    .unwrap_or_else(|| settings_file.clone()),
            );
        }
        let document_key = storage.settings_file.as_ref();
        let document_selector = if let Some(settings_file) = document_key
            && let Some(document) = documents
                .get(settings_file)
                .or_else(|| mirror_structures.get(settings_file).map(|(_, doc)| doc))
        {
            Some(link_target_document_selector(target, document)?)
        } else {
            None
        };
        let selector = document_selector.as_ref().filter(|_| restoring.is_none());
        let twin = selector.zip(document_key);
        let twin = twin.and_then(|(selector, settings_file)| {
            let document = documents
                .get(settings_file)
                .or_else(|| mirror_structures.get(settings_file).map(|(_, doc)| doc))?;
            case_twin(document, selector)
        });
        if let Some(twin) = twin {
            let path = target_path(&target.service, &target.target_segments);
            changes.warnings.push(format!(
                "{}: not applied: {}",
                target.link_id,
                case_twin_refusal(&path, &twin)
            ));
            changes.differences += 1;
            continue;
        }
        let lock_entry = lock.entries.entry(target.link_id.clone()).or_default();
        if restoring.is_none() {
            lock_entry.resolved_ref.clone_from(&target.resolved_ref);
        }

        if target.package_source.is_some() {
            let settings_file = document_key
                .context("Package link target has no writable bytecode settings store")?;
            let document_selector = document_selector
                .as_ref()
                .context("Package link target has no bytecode selector")?;
            let mut document = documents
                .remove(settings_file)
                .context("Package link target settings were not loaded")?;
            let mut state = LinkApplyState {
                src_root: &src_root,
                other_documents: &mut documents,
                mirror_structures: &mut mirror_structures,
                settings_outputs: &mut settings_outputs,
                dirty_settings: &mut dirty_settings,
            };
            let applied = PackageLinkApply {
                args,
                restoring,
                project_root: &project_root,
                target,
                target_forced,
                storage,
                settings_file,
                document_selector,
                state: &mut state,
                document: &mut document,
                lock_entry,
                manifest: &mut manifest,
                changes: &mut changes,
            }
            .apply();
            documents.insert(settings_file.clone(), document);
            match applied {
                Ok(changed) => {
                    if changed {
                        dirty_settings.insert(exact_path_key(settings_file));
                    }
                }
                Err(error) => {
                    return Err(describe_external_reference_refusal_in_project(
                        error,
                        &src_root,
                        &documents,
                        settings_file,
                        &target.link_id,
                    ));
                }
            }
            continue;
        }

        MirrorLinkApply {
            args,
            project_root: &project_root,
            target,
            target_forced,
            storage,
            document_selector: document_selector.as_ref(),
            settings_file: document_key.map(PathBuf::as_path),
            documents: &mut documents,
            mirror_structures: &mut mirror_structures,
            dirty_settings: &mut dirty_settings,
            lock_entry,
            manifest: &mut manifest,
            changes: &mut changes,
        }
        .apply()?;
    }

    let mut studio_overrides = PathMap::new();
    if args.check {
        drop_documents(documents);
    } else {
        let (written, read) = documents.into_iter().partition(|(path, _)| {
            exact_path_key(&settings_outputs[path]) != exact_path_key(path)
                || dirty_settings.contains(&exact_path_key(path))
        });
        documents = written;
        drop_documents(read);
        stage_settings_document_writes(
            &documents,
            &settings_outputs,
            &mut changes.transaction_writes,
            &mut changes.transaction_removals,
        )?;
        changes
            .transaction_writes
            .insert(link_lock_path(&project_root), serialize_link_lock(&lock)?);
        if changes.manifest_changed {
            changes.transaction_writes.insert(
                manifest_path.clone(),
                serialize_link_manifest(&manifest)?.into_bytes(),
            );
        }
        let gitignore = project_root.join(".renium").join(".gitignore");
        if !gitignore.exists() {
            changes
                .transaction_writes
                .insert(gitignore, RENIUM_DIR_GITIGNORE.as_bytes().to_vec());
        }
        let written = changes
            .transaction_writes
            .keys()
            .map(|path| exact_path_key(path))
            .collect::<HashSet<_>>();
        changes
            .transaction_removals
            .retain(|path| !written.contains(&exact_path_key(path)));
        changes
            .transaction_removals
            .sort_by_key(|path| exact_path_key(path));
        changes
            .transaction_removals
            .dedup_by(|left, right| exact_path_key(left) == exact_path_key(right));
        if restoring.is_some() {
            studio_overrides = pull::capture_restore_baseline(
                &project_root,
                &changes.transaction_writes,
                &changes.transaction_removals,
            )?;
        }
        apply_file_mutations_with_permissions(
            &changes.transaction_writes,
            &changes.transaction_removals,
            &changes.mirror_permissions,
        )?;
        changes
            .transaction_prune_dirs
            .sort_by_key(|(_, directory)| std::cmp::Reverse(directory.components().count()));
        changes.transaction_prune_dirs.dedup_by(|left, right| {
            exact_path_key(&left.0) == exact_path_key(&right.0)
                && exact_path_key(&left.1) == exact_path_key(&right.1)
        });
        drop_documents(documents);
        for (root, directory) in changes.transaction_prune_dirs.drain(..) {
            let _ = prune_empty_source_dirs(&root, &directory);
        }
        if restoring.is_some() {
            studio_overrides = pull::changed_restore_baseline(&project_root, studio_overrides)?;
        }
        drop(settings_guards);
    }

    let strict_failure = args.strict && !changes.warnings.is_empty();
    let warning_count = changes.warnings.len();
    let mut result = json!({
        "ok": !strict_failure,
        "check": args.check,
        "manifest": manifest_path,
        "processedTargets": changes.processed_targets,
        "differenceCount": changes.differences,
        "changedPaths": changes.changed_paths,
        "changedSettingsIds": changes.target_settings_ids,
        "links": changes.link_results,
        "replacedFiles": changes.replaced_files,
        "warnings": changes.warnings,
    });
    crate::app::output::drop_empty(
        &mut result,
        &["warnings", "links", "changedSettingsIds", "replacedFiles"],
    );
    if crate::app::output::compact_text_output() {
        // The per-link id list repeats `changedSettingsIds`; `-I` takes that one.
        let links = result
            .get_mut("links")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten();
        for map in links.filter_map(Value::as_object_mut) {
            map.remove("settingsIds");
            map.retain(|_, value| !value.is_null() && *value != json!(false));
        }
    }
    Ok((result, warning_count, studio_overrides))
}

fn no_such_link(manifest: &LinkManifest, id: &str) -> anyhow::Error {
    let ids = manifest.links.iter().map(|link| link.id.as_str());
    let ids = ids.collect::<Vec<_>>().join(", ");
    if ids.is_empty() {
        return anyhow::anyhow!("No link is called {id}; this project has no links");
    }
    anyhow::anyhow!("No link is called {id}; this project has {ids}")
}

pub(crate) fn link_break(mut args: LinkBreakArgs) -> Result<()> {
    let (project_root, src_root, manifest_path, mut manifest) =
        load_link_project(&mut args.project, &args.manifest)?;

    let known_target_keys: HashSet<String> = manifest
        .links
        .iter()
        .flat_map(|link| link.targets.iter())
        .map(link_target_ref_key)
        .collect();

    let mut to_break: Vec<LinkTargetRef> = Vec::new();
    if let Some(link_id) = &args.link {
        let link = manifest
            .links
            .iter()
            .find(|link| &link.id == link_id)
            .ok_or_else(|| no_such_link(&manifest, link_id))?;
        to_break.extend(link.targets.iter().cloned());
    } else if let Some(path) = &args.path_segments_json {
        let target = parse_link_target(args.service.as_deref(), path, &args.path_ordinals_json)?;
        validate_link_target_ref(&target)?;
        if !known_target_keys.contains(&link_target_ref_key(&target)) {
            bail!(
                "{} is not a renium-link target; nothing to break.",
                target_path(&target.service, &link_target_segments(&target))
            );
        }
        to_break.push(target);
    } else {
        bail!(
            "Say which: --link ID for every target of a link, or --path SERVICE.PATH for one target"
        );
    }

    let mut broken_keys: HashSet<String> = HashSet::new();
    let mut broken_out: Vec<Value> = Vec::new();
    for target in &to_break {
        validate_link_target_ref(target)?;
        let key = link_target_ref_key(target);
        broken_keys.insert(key);
        broken_out.push(json!({
            "service": target.service,
            "path": link_target_segments(target),
            "ords": link_target_output_ordinals(link_target_ordinals(target)),
        }));
    }

    let options = LinkResolveOptions {
        cache_dir: resolve_link_cache_dir(&project_root, &manifest, args.cache_dir.as_deref())?,
        ..LinkResolveOptions::default()
    };
    let resolved = resolve_link_targets(&project_root, &src_root, &manifest, &options);
    let mut mirrors_to_unlock = Vec::new();
    let mut package_target_keys = HashSet::new();
    let mut package_settings_files = Vec::new();
    for target in &resolved {
        let key = link_target_key(
            &target.service,
            &target.target_segments,
            &target.target_ordinals,
        );
        if !broken_keys.contains(&key) {
            continue;
        }
        for pair in &target.files {
            mirrors_to_unlock.push(pair.mirror.clone());
        }
        if target.package_source.is_some() {
            package_target_keys.insert(key);
            if let Some(settings_file) = target
                .storage
                .as_ref()
                .and_then(|storage| storage.settings_file.clone())
            {
                package_settings_files.push(settings_file);
            }
        }
    }

    let package_targets = to_break
        .iter()
        .filter(|target| package_target_keys.contains(&link_target_ref_key(target)))
        .cloned()
        .collect::<Vec<_>>();
    let settings_files = if package_targets.is_empty() {
        Vec::new()
    } else {
        collect_project_settings_files(&src_root, package_settings_files)?
    };
    let _settings_guards =
        acquire_settings_file_locks(settings_files.iter().map(PathBuf::as_path))?;
    let mut documents = HashMap::new();
    let mut settings_outputs = HashMap::new();
    let mut writes = BTreeMap::new();
    let mut removals = Vec::new();
    let mut externalized_source_paths = Vec::new();
    if !package_targets.is_empty() {
        for target in &package_targets {
            let (_, paths) = plan_unlink_link_target_instance(
                &project_root,
                &src_root,
                target,
                &mut documents,
                &mut settings_outputs,
                &mut writes,
            )?;
            externalized_source_paths.extend(paths);
        }
        stage_settings_document_writes(&documents, &settings_outputs, &mut writes, &mut removals)?;
    }

    if args.remove {
        manifest
            .broken
            .retain(|target| !broken_keys.contains(&link_target_ref_key(target)));
        for link in &mut manifest.links {
            link.targets
                .retain(|target| !broken_keys.contains(&link_target_ref_key(target)));
        }
        manifest.links.retain(|link| !link.targets.is_empty());
    } else {
        let existing: HashSet<String> = manifest.broken.iter().map(link_target_ref_key).collect();
        for target in &to_break {
            let key = link_target_ref_key(target);
            if !existing.contains(&key) {
                manifest.broken.push(target.clone());
            }
        }
    }

    let mut mirror_permissions = mirrors_to_unlock
        .into_iter()
        .filter(|path| path.exists())
        .map(|path| (path, false))
        .collect::<BTreeMap<_, _>>();
    mirror_permissions.extend(
        externalized_source_paths
            .iter()
            .map(|path| (PathBuf::from(path), false)),
    );
    let remove_manifest = args.remove && manifest.links.is_empty() && manifest.broken.is_empty();
    if remove_manifest {
        removals.push(manifest_path.clone());
    } else {
        writes.insert(
            manifest_path.clone(),
            serialize_link_manifest(&manifest)?.into_bytes(),
        );
    }
    let mut lock_removed = None;
    if args.remove {
        let active_links = manifest
            .links
            .iter()
            .map(|link| link.id.as_str())
            .collect::<HashSet<_>>();
        let mut lock = read_link_lock(&project_root)?;
        lock.entries
            .retain(|link_id, _| active_links.contains(link_id.as_str()));
        for target in &to_break {
            forget_target(&mut lock, target);
        }
        let lock_path = link_lock_path(&project_root);
        let removed = lock.entries.is_empty();
        lock_removed = Some(removed);
        if removed {
            removals.push(lock_path);
        } else {
            writes.insert(lock_path, serialize_link_lock(&lock)?);
        }
    }
    apply_file_mutations_with_permissions(&writes, &removals, &mirror_permissions)?;
    let mut result = json!({
        "ok": true,
        "manifest": manifest_path,
        "manifestRemoved": remove_manifest,
        "targetsRetained": true,
        "unlockedFiles": mirror_permissions.len(),
        "externalizedSourcePaths": externalized_source_paths,
    });
    if let Some(removed) = lock_removed {
        result["lockRemoved"] = json!(removed);
    }
    result[if args.remove { "removed" } else { "broken" }] = Value::Array(broken_out);
    print_json_output(&result, args.pretty)
}

fn link_target_source_instance_count(target: &ResolvedLinkTarget) -> usize {
    let Some(storage) = target.storage.as_ref() else {
        return 0;
    };
    let mut target_path = Vec::with_capacity(target.target_segments.len() + 1);
    target_path.push(target.service.clone());
    target_path.extend(target.target_segments.iter().cloned());
    let mut instances = HashSet::new();
    for pair in &target.files {
        let Some(spec) = infer_editor_source_path_spec_in_service(
            &storage.source_root,
            &target.service,
            &pair.mirror,
        ) else {
            continue;
        };
        if !spec.path_segments.starts_with(&target_path) {
            continue;
        }
        for depth in target_path.len()..=spec.path_segments.len() {
            instances.insert(spec.path_segments[..depth].to_vec());
        }
    }
    instances.len()
}

pub(crate) fn link_status(mut args: LinkStatusArgs) -> Result<()> {
    let Some((project_root, src_root, manifest_path, manifest)) =
        load_place_or_experience(&mut args.project, &args.manifest, args.experience)?
    else {
        let mut result = shared::experience_shared_links(&args.project.project_root, None, true)?;
        crate::app::output::strip_empty(&mut result);
        compact_link_status_text(&mut result);
        return print_json_output(&result, args.pretty);
    };
    let mut result =
        project_link_status(&args, &project_root, &src_root, &manifest_path, &manifest);
    crate::app::output::strip_empty(&mut result);
    if crate::app::output::compact_text_output() && result["ok"] == json!(true) {
        result = json!({ "ok": true, "links": link_lines(&project_root, &result) });
    }
    if let Some(shared) = shared::shared_link_status(&project_root)? {
        result["shared"] = shared;
        crate::app::output::strip_empty(&mut result);
    }
    compact_link_status_text(&mut result);
    print_json_output(&result, args.pretty)
}

/// A line for each link: its source and its targets, with what is not as it
/// should be about each.
pub(super) fn link_lines(project_root: &Path, status: &Value) -> Vec<String> {
    let rows = |key: &str| status[key].as_array().into_iter().flatten();
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    let lines = rows("links").map(|link| {
        let targets = rows("targets").filter(|target| target["linkId"] == link["id"]);
        let targets = targets.map(|target| {
            let names = target["path"].as_array().into_iter().flatten();
            let path = names.enumerate().map(|(at, name)| {
                let name = text(name);
                match target["ords"][at].as_u64().filter(|ordinal| *ordinal > 1) {
                    Some(ordinal) => format!("{name}[{ordinal}]"),
                    None => name,
                }
            });
            let path = std::iter::once(text(&target["service"])).chain(path);
            let path = path.collect::<Vec<_>>().join(".");
            let is = |key: &str| target[key] == json!(true);
            let files = target["mirrors"].as_array().into_iter().flatten();
            let files = files.filter(|file| file["drift"] == json!(true));
            let files = files.map(|file| {
                let file = PathBuf::from(text(&file["path"]));
                exact_path_key(file.strip_prefix(project_root).unwrap_or(&file))
            });
            let files = files.collect::<Vec<_>>();
            let state = match () {
                () if target["reason"].is_string() => text(&target["reason"]),
                () if is("missing") => "missing".to_string(),
                () if !files.is_empty() => format!("differs in {}", files.join(", ")),
                () if target["difference"].is_string() => {
                    let difference = text(&target["difference"]);
                    let difference = difference.chars().take(160).collect::<String>();
                    format!("differs: {difference}")
                }
                () if is("drift") => "differs".to_string(),
                () => return path,
            };
            format!("{path} ({state})")
        });
        let targets = targets.collect::<Vec<_>>();
        let targets = match targets.is_empty() {
            true => "no targets".to_string(),
            false => targets.join(", "),
        };
        let access = match link["readOnly"] == json!(true) {
            true => "read-only",
            false => "writable",
        };
        let (id, source) = (text(&link["id"]), text(&link["source"]));
        format!("{id} from {source} ({access}): {targets}")
    });
    lines.collect()
}

/// Text mode prints each shared link as one line: target, source place and the
/// consuming places grouped by state. Json mode keeps the per-place maps.
fn compact_link_status_text(result: &mut Value) {
    if !crate::app::output::compact_text_output() {
        return;
    }
    fn visit(value: &mut Value) {
        match value {
            Value::Array(items) => {
                for item in items {
                    if let Some(line) = shared_link_line(item) {
                        *item = Value::String(line);
                    } else {
                        visit(item);
                    }
                }
            }
            Value::Object(map) => {
                for item in map.values_mut() {
                    visit(item);
                }
            }
            _ => {}
        }
    }
    visit(result);
}

fn shared_link_line(entry: &Value) -> Option<String> {
    let map = entry.as_object()?;
    let id = map.get("id")?.as_str()?;
    let src = map.get("src")?.as_str()?;
    let mut line = id.to_string();
    if let Some(service) = map.get("service").and_then(Value::as_str) {
        line.push(' ');
        line.push_str(service);
        let segments = map
            .get("path")
            .and_then(Value::as_array)
            .map(|path| {
                path.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(".")
            })
            .unwrap_or_default();
        if !segments.is_empty() {
            line.push('.');
            line.push_str(&segments);
        }
    }
    line.push_str(" from ");
    line.push_str(src);
    if map.get("stale") == Some(&Value::Bool(true)) {
        line.push_str(" STALE");
    }
    if let Some(package) = map.get("package").and_then(Value::as_str) {
        line.push_str(" package ");
        line.push_str(package);
    }
    let mut by_state = std::collections::BTreeMap::<&str, Vec<&str>>::new();
    for (alias, state) in map
        .get("places")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        by_state
            .entry(state.as_str().unwrap_or("?"))
            .or_default()
            .push(alias);
    }
    if !by_state.is_empty() {
        line.push(':');
        for (state, aliases) in &by_state {
            if *state == "ok" {
                line.push_str(&format!(" ok {}", aliases.len()));
            } else {
                line.push_str(&format!(" {state} {}", aliases.join(",")));
            }
        }
    }
    let mut details = Vec::new();
    for detail in map
        .get("drift")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(_, detail)| detail)
    {
        let text = match detail {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        let text = text.chars().take(160).collect::<String>();
        if !details.contains(&text) {
            details.push(text);
        }
    }
    for detail in details {
        line.push_str("; drift: ");
        line.push_str(&detail);
    }
    for (alias, error) in map
        .get("errors")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        line.push_str(&format!(
            "; {alias}: {}",
            error.as_str().unwrap_or_default()
        ));
    }
    if let Some(error) = map.get("error").and_then(Value::as_str) {
        line.push_str("; error: ");
        line.push_str(error);
    }
    Some(line)
}

fn project_link_status(
    args: &LinkStatusArgs,
    project_root: &Path,
    src_root: &Path,
    manifest_path: &Path,
    manifest: &LinkManifest,
) -> Value {
    let cache_dir = match resolve_link_cache_dir(project_root, manifest, args.cache_dir.as_deref())
    {
        Ok(dir) => dir,
        Err(error) => return json!({"ok": false, "error": format!("{error:#}")}),
    };
    let options = LinkResolveOptions {
        cache_dir,
        ..LinkResolveOptions::default()
    };
    let resolved = resolve_link_targets(project_root, src_root, manifest, &options);

    let mut meta_by_link: HashMap<String, LinkSourceMeta> = HashMap::new();
    let mut source_instances_by_link: HashMap<String, usize> = HashMap::new();
    let mut source_path_by_link: HashMap<String, PathBuf> = HashMap::new();
    let mut packages = HashMap::<PathBuf, Option<(SettingsBytecode, String)>>::new();
    let mut settings_documents = HashMap::new();
    for target in &resolved {
        if target.package_source.is_some()
            && target.resolved
            && let Some(path) = target
                .storage
                .as_ref()
                .and_then(|storage| storage.settings_file.as_ref())
            && !settings_documents.contains_key(path)
            && let Ok(document) = SettingsBytecode::read_file(path)
        {
            settings_documents.insert(path.clone(), document);
        }
    }
    if !settings_documents.is_empty()
        && let Err(error) = super::canonicalize_loaded_settings_documents(&mut settings_documents)
    {
        return json!({"ok": false, "error": error.to_string()});
    }
    let mut file_contents = HashMap::<PathBuf, Option<String>>::new();
    for target in &resolved {
        let source_instances = link_target_source_instance_count(target);
        source_instances_by_link
            .entry(target.link_id.clone())
            .and_modify(|count| *count = (*count).max(source_instances))
            .or_insert(source_instances);
        if let Some(source_path) = &target.source_path {
            meta_by_link
                .entry(target.link_id.clone())
                .or_insert_with(|| read_link_source_meta(source_path));
            source_path_by_link
                .entry(target.link_id.clone())
                .or_insert_with(|| source_path.clone());
        }
    }

    let mut targets_out: Vec<Value> = Vec::new();
    let mut drifted = 0usize;
    let mut broken = 0usize;
    let mut active_target_count_by_link: HashMap<String, usize> = HashMap::new();
    for target in &resolved {
        let (mut drift, mut difference) = (false, None);
        let mut missing = false;
        let mut mirrors: Vec<Value> = Vec::new();
        if let Some(package_path) = &target.package_source
            && target.resolved
        {
            let package = packages
                .entry(package_path.clone())
                .or_insert_with(|| {
                    SettingsBytecode::read_file(package_path)
                        .and_then(|package| {
                            let fingerprint = package_document_fingerprint(&package)?;
                            Ok((package, fingerprint))
                        })
                        .ok()
                })
                .as_ref();
            let mut package_root_found = false;
            if let Some(storage) = target.storage.as_ref()
                && let Some(settings_file) = storage.settings_file.as_ref()
                && let Some(doc) = settings_documents.get(settings_file)
                && let Ok((document_service, document_segments, document_ordinals)) =
                    link_target_document_selector(target, doc)
                && let Some(root_index) = resolve_editor_instance_by_path_ordinals(
                    doc,
                    &document_service,
                    &document_segments,
                    &document_ordinals,
                )
            {
                package_root_found = true;
                let paths = build_editor_source_paths_by_index(
                    doc,
                    &document_service,
                    &storage.source_root,
                );
                let children_by_parent = settings_children_by_parent(doc);
                let mut subtree = Vec::new();
                collect_settings_subtree_preorder(&children_by_parent, root_index, &mut subtree);
                for index in &subtree {
                    if let Some(Some(source_path)) = paths.get(*index) {
                        mirrors.push(json!({
                            "path": source_path.to_string_lossy(),
                            "drift": false,
                            "exists": source_path.exists(),
                        }));
                    }
                }
                let compared = package.map(|(package, fingerprint)| {
                    compare_package_target(
                        doc,
                        &(
                            document_service.clone(),
                            document_segments.clone(),
                            document_ordinals.clone(),
                        ),
                        &storage.source_root,
                        (package, fingerprint),
                        target.read_only
                            || shared::experience_package_path(
                                project_root,
                                &package_path.to_string_lossy(),
                            )
                            .is_some(),
                    )
                });
                match compared {
                    Some(Ok((_, true, _))) => {}
                    Some(Ok((.., found))) => (drift, difference) = (true, found),
                    _ => drift = true,
                }
            }
            if !target.broken && !package_root_found {
                missing = true;
                drift = true;
            }
        }
        for pair in &target.files {
            for path in [&pair.mirror, &pair.canonical] {
                file_contents
                    .entry(path.clone())
                    .or_insert_with(|| fs::read_to_string(path).ok());
            }
            let mirror = file_contents.get(&pair.mirror).and_then(Option::as_ref);
            let mut file_drift = false;
            let exists = mirror.is_some();
            if target.resolved && !target.broken {
                if mirror.is_none() {
                    missing = true;
                    drift = true;
                    file_drift = true;
                } else {
                    let canonical = file_contents.get(&pair.canonical).and_then(Option::as_ref);
                    if mirror != canonical {
                        drift = true;
                        file_drift = true;
                    }
                }
            }
            mirrors.push(json!({
                "path": pair.mirror.to_string_lossy(),
                "canonical": pair.canonical.to_string_lossy(),
                "drift": file_drift,
                "exists": exists,
            }));
        }
        if target.broken {
            broken += 1;
        }
        if drift {
            drifted += 1;
        }
        if target.resolved && !target.broken && !missing {
            *active_target_count_by_link
                .entry(target.link_id.clone())
                .or_default() += 1;
        }
        let meta = meta_by_link.get(&target.link_id);
        targets_out.push(json!({
            "linkId": target.link_id,
            "service": target.service,
            "path": target.target_segments,
            "ords": link_target_output_ordinals(target.target_ordinals.clone()),
            "pathKey": link_target_key(
                &target.service,
                &target.target_segments,
                &target.target_ordinals,
            ),
            "readOnly": target.read_only && !target.broken,
            "broken": target.broken,
            "resolved": target.resolved,
            "resolvedRef": target.resolved_ref,
            "drift": drift,
            "difference": difference,
            "missing": missing,
            "files": target.files.len(),
            "mirrors": mirrors,
            "reason": match &target.unresolved_reason {
                None if target.broken => {
                    Some(format!("detached; `{}` links it again", relink_command(project_root, target)))
                }
                reason => reason.clone(),
            },
            "isPackage": meta.is_some_and(|meta| meta.is_package),
            "rootClass": meta.and_then(|meta| meta.root_class.clone()),
            "rootName": meta.and_then(|meta| meta.root_name.clone()),
            "sourceInstances": if meta.is_some_and(|meta| meta.is_package) {
                meta.map_or(0, |meta| meta.instances)
            } else {
                link_target_source_instance_count(target)
            },
            "updatedUnixMs": meta.and_then(|meta| meta.updated_unix_ms).map(|value| value as u64),
        }));
    }

    let links_out: Vec<Value> = manifest
        .links
        .iter()
        .map(|link| {
            let meta = meta_by_link.get(&link.id);
            json!({
                "id": link.id,
                "readOnly": link.read_only,
                "sourceKind": link.source.kind(),
                "source": link.source.summary(),
                "sourcePath": source_path_by_link.get(&link.id).map(|path| path.to_string_lossy().into_owned()),
                "targetCount": link.targets.len(),
                "activeTargetCount": active_target_count_by_link.get(&link.id).copied().unwrap_or(0),
                "isPackage": meta.is_some_and(|meta| meta.is_package),
                "rootClass": meta.and_then(|meta| meta.root_class.clone()),
                "rootName": meta.and_then(|meta| meta.root_name.clone()),
                "instances": if meta.is_some_and(|meta| meta.is_package) {
                    meta.map_or(0, |meta| meta.instances)
                } else {
                    source_instances_by_link.get(&link.id).copied().unwrap_or(0)
                },
                "updatedUnixMs": meta.and_then(|meta| meta.updated_unix_ms).map(|value| value as u64),
            })
        })
        .collect();

    drop_documents(settings_documents);
    json!({
        "ok": true,
        "manifest": manifest_path,
        "manifestExists": manifest_path.exists(),
        "lockExists": link_lock_path(project_root).exists(),
        "linkCount": manifest.links.len(),
        "brokenTargets": broken,
        "driftedTargets": drifted,
        "links": links_out,
        "targets": targets_out,
    })
}

pub(crate) fn link_add(mut args: LinkAddArgs) -> Result<()> {
    let (project_root, src_root, manifest_path, mut manifest) =
        load_link_project(&mut args.project, &args.manifest)?;

    let target = parse_link_target(
        args.target.service.as_deref(),
        &args.target.path_segments_json,
        &args.target.path_ordinals_json,
    )?;
    let path = &target.path;
    let target_key = link_target_ref_key(&target);
    let target_out = json!({
        "service": &target.service,
        "path": link_target_segments(&target),
        "ords": link_target_output_ordinals(link_target_ordinals(&target)),
    });
    let id = args
        .id
        .unwrap_or_else(|| link_slug(path.last().map_or("link", String::as_str)));
    validate_filesystem_instance_name(&id, "link id")?;
    if let Some(existing_link) = manifest.links.iter().find(|link| {
        link.id != id
            && link
                .targets
                .iter()
                .any(|existing| link_target_ref_key(existing) == target_key)
    }) {
        bail!(
            "{}.{} is already a renium-link target owned by link {}.",
            target.service,
            link_target_segments(&target).join("."),
            existing_link.id
        );
    }

    check_new_target(&project_root, &src_root, &target)?;
    let was_broken = manifest
        .broken
        .iter()
        .any(|broken_target| link_target_ref_key(broken_target) == target_key);
    let mut lock = read_link_lock(&project_root)?;
    if was_broken {
        forget_target(&mut lock, &target);
    }
    let source_value = args.source.map(|source| {
        if args.source_type.eq_ignore_ascii_case("local") {
            // A path into the library of this computer means nothing on another.
            let library = canonical_path(&renium_global_packages_dir()).ok();
            let file = canonical_path(Path::new(&source)).ok();
            let within = library
                .zip(file)
                .and_then(|(library, file)| Some(exact_path_key(file.strip_prefix(library).ok()?)));
            match within {
                Some(name) => format!("{GLOBAL_LINK_PREFIX}{name}"),
                None => project_path(&project_root, &source),
            }
        } else {
            source
        }
    });
    if let Some(link) = manifest.links.iter_mut().find(|link| link.id == id) {
        let (LinkSource::Local { path: own }
        | LinkSource::Git { url: own, .. }
        | LinkSource::Wally { package: own, .. }) = &link.source;
        if let Some(given) = source_value.filter(|given| given != own) {
            bail!(
                "Link {id} copies {own}, not {given}; leave --source out to add a target to it, or give --id another name"
            );
        }
        if !link
            .targets
            .iter()
            .any(|existing| link_target_ref_key(existing) == target_key)
        {
            link.targets.push(target);
        }
    } else {
        let source_value = source_value.ok_or_else(|| {
            anyhow::anyhow!(
                "--source is required when creating a new link (id {id} does not exist yet)"
            )
        })?;
        let source = match args.source_type.to_ascii_lowercase().as_str() {
            "local" => {
                if !resolve_local_link_path(&project_root, &source_value).exists() {
                    bail!(
                        "{source_value} does not exist in the project; --source takes a script file, a folder or a .renium package there"
                    );
                }
                LinkSource::Local { path: source_value }
            }
            "git" => LinkSource::Git {
                url: source_value,
                git_ref: args.source_ref,
                subpath: args.source_subpath,
            },
            "wally" => LinkSource::Wally {
                package: source_value,
                version: args.source_ref,
            },
            other => bail!("Unknown --source-type {other}. Use local, git, or wally."),
        };
        manifest.links.push(LinkEntry {
            id: id.clone(),
            read_only: !args.target.writable,
            source,
            targets: vec![target],
        });
    }
    manifest
        .broken
        .retain(|broken_target| link_target_ref_key(broken_target) != target_key);
    let target_count = manifest
        .links
        .iter()
        .find(|link| link.id == id)
        .map_or(0, |link| link.targets.len());

    let mut writes = BTreeMap::from([(
        manifest_path.clone(),
        serialize_link_manifest(&manifest)?.into_bytes(),
    )]);
    if was_broken {
        writes.insert(link_lock_path(&project_root), serialize_link_lock(&lock)?);
    }
    apply_file_mutations(&writes, &[])?;
    print_json_output(
        &json!({
            "ok": true,
            "id": id,
            "manifest": manifest_path,
            "linkCount": manifest.links.len(),
            "targetCount": target_count,
            "target": target_out,
            "next": format!("{} lk", rbx_for(&project_root)),
        }),
        args.pretty,
    )
}

pub(crate) fn link_move_target(mut args: LinkMoveTargetArgs) -> Result<()> {
    let (project_root, src_root, manifest_path, mut manifest) =
        load_link_project(&mut args.project, &args.manifest)?;

    let old_target = parse_link_target(
        args.old_service.as_deref(),
        &args.old_path_segments_json,
        &args.old_path_ordinals_json,
    )?;
    let new_target = parse_link_target(
        args.new_service.as_deref(),
        &args.new_path_segments_json,
        &args.new_path_ordinals_json,
    )?;
    let old_key = link_target_ref_key(&old_target);
    let new_key = link_target_ref_key(&new_target);
    if old_key != new_key
        && let Some(existing_link) = manifest.links.iter().find(|link| {
            link.targets
                .iter()
                .any(|target| link_target_ref_key(target) == new_key)
        })
    {
        bail!(
            "{}.{} is already a renium-link target owned by link {}.",
            new_target.service,
            link_target_segments(&new_target).join("."),
            existing_link.id
        );
    }

    check_new_target(&project_root, &src_root, &new_target)?;
    let mut moved_link_ids = Vec::new();
    for link in &mut manifest.links {
        for target in &mut link.targets {
            if link_target_ref_key(target) == old_key {
                *target = new_target.clone();
                moved_link_ids.push(link.id.clone());
            }
        }
    }
    if moved_link_ids.is_empty() {
        bail!(
            "{}.{} is not a renium-link target; nothing to move.",
            old_target.service,
            link_target_segments(&old_target).join(".")
        );
    }
    manifest.broken.retain(|target| {
        let key = link_target_ref_key(target);
        key != old_key && key != new_key
    });
    let old_segments = link_target_segments(&old_target);
    let new_segments = link_target_segments(&new_target);
    let mut lock = read_link_lock(&project_root)?;
    let mut lock_changed = false;
    let holds = |target: &LinkTargetRef| {
        let (mut documents, mut outputs) = Default::default();
        let (root, src) = (&project_root, &src_root);
        prepare_link_target_document(root, src, target, &mut documents, &mut outputs)
            .map(|found| found.is_some())
    };
    for link_id in &moved_link_ids {
        if let Some(entry) = lock.entries.get_mut(link_id) {
            let locked = ["package", "package-target"]
                .map(|prefix| format!("{prefix}:{old_key}"))
                .map(|key| entry.files.contains_key(&key).then_some(key));
            if locked[0].is_some() && !holds(&new_target)? {
                // `lk` writes a script anew, and takes the old file away. What
                // was written into a package's copy since would be lost by that.
                if holds(&old_target)? {
                    let place = |target: &LinkTargetRef| {
                        format!(
                            "{}.{}",
                            target.service,
                            link_target_segments(target).join(".")
                        )
                    };
                    let link = manifest.links.iter().find(|link| link.id == *link_id);
                    let is_read_only = link.is_some_and(|link| link.read_only);
                    bail!(
                        "The copy of {link_id} still stands at {}. Move it with `{} mv{}` and the next `lk` follows it there; nothing changed.",
                        place(&old_target),
                        rbx_for(&project_root),
                        if is_read_only {
                            " --override-packages"
                        } else {
                            ""
                        }
                    );
                }
                // With these `lk` would take it for a copy that somebody deleted.
                for key in locked.iter().flatten() {
                    lock_changed |= entry.files.remove(key).is_some();
                }
            }
            lock_changed |= migrate_link_target_lock(
                entry,
                &old_target.service,
                &old_segments,
                &link_target_ordinals(&old_target),
                &new_target.service,
                &new_segments,
                &link_target_ordinals(&new_target),
            );
            // The path counts from here on: `lk` would follow the id back to
            // an instance that still stands at the old one.
            if let Some(target) = entry.targets.get_mut(&new_key) {
                lock_changed |= target.settings_id.take().is_some();
            }
        }
    }
    let mut writes = BTreeMap::from([(
        manifest_path.clone(),
        serialize_link_manifest(&manifest)?.into_bytes(),
    )]);
    if lock_changed {
        writes.insert(link_lock_path(&project_root), serialize_link_lock(&lock)?);
    }
    apply_file_mutations(&writes, &[])?;

    print_json_output(
        &json!({
            "ok": true,
            "manifest": manifest_path,
            "links": moved_link_ids,
            "old": { "service": old_target.service, "path": link_target_segments(&old_target) },
            "new": { "service": new_target.service, "path": link_target_segments(&new_target) },
        }),
        args.pretty,
    )
}

pub(super) fn resolve_editor_instance_by_path_ordinals(
    document: &SettingsBytecode,
    service: &str,
    segments_after_service: &[String],
    ordinals_after_service: &[usize],
) -> Option<usize> {
    let mut current = editor_service_root_index(document, service)?;
    for (index, segment) in segments_after_service.iter().enumerate() {
        let ordinal = ordinals_after_service.get(index).copied().unwrap_or(1);
        if ordinals_after_service.is_empty() {
            current = editor_child_by_stem(document, current, segment)?;
        } else {
            let ordinal_index = ordinal.checked_sub(1)?;
            current = document
                .instances
                .iter()
                .enumerate()
                .filter(|(_, instance)| {
                    instance.parent_index == Some(current) && instance.name == *segment
                })
                .nth(ordinal_index)
                .map(|(index, _)| index)?;
        }
    }
    Some(current)
}

fn remap_package_ref_object(
    object: &mut Map<String, Value>,
    full_refs: &BytecodeCloneRefMap,
    package_refs: &BytecodeCloneRefMap,
    document: &SettingsBytecode,
    location: &str,
) -> Result<()> {
    let old_index = strict_ref_old_index(object, full_refs)
        .with_context(|| format!("Invalid instance reference at {location}"))?;
    let Some(old_index) = old_index else {
        return Ok(());
    };
    let Some(new_index) = package_refs.new_index_by_old.get(&old_index).copied() else {
        let target = &document.instances[old_index];
        bail!(
            "Cannot pack {location}: it references external instance {} ({}, {})",
            target.name,
            target.class_name,
            target.settings_id
        );
    };
    for selector in SETTINGS_REFERENCE_SELECTOR_KEYS {
        object.remove(selector);
    }
    object.insert("instanceIndex".to_string(), json!((new_index + 1) as u64));
    Ok(())
}

fn remap_package_reference_value(
    value: &mut Value,
    full_refs: &BytecodeCloneRefMap,
    package_refs: &BytecodeCloneRefMap,
    document: &SettingsBytecode,
    location: &str,
) -> Result<()> {
    match value {
        Value::Array(items) => {
            for (index, item) in items.iter_mut().enumerate() {
                remap_package_reference_value(
                    item,
                    full_refs,
                    package_refs,
                    document,
                    &format!("{location}[{}]", index + 1),
                )?;
            }
        }
        Value::Object(object) => {
            if object.get("_type").and_then(Value::as_str) == Some("Ref") {
                remap_package_ref_object(object, full_refs, package_refs, document, location)?;
                return Ok(());
            }
            if let Some(reference) = object.get_mut("Ref").and_then(Value::as_object_mut) {
                remap_package_ref_object(
                    reference,
                    full_refs,
                    package_refs,
                    document,
                    &format!("{location}.Ref"),
                )?;
            }
            for (key, nested) in object.iter_mut() {
                if key == "Ref" {
                    continue;
                }
                remap_package_reference_value(
                    nested,
                    full_refs,
                    package_refs,
                    document,
                    &format!("{location}.{key}"),
                )?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn pack_subtree_to_bytecode(
    document: &SettingsBytecode,
    root_index: usize,
    source_paths: &[Option<PathBuf>],
    excluded_roots: &[usize],
) -> Result<(SettingsBytecode, HashMap<usize, String>)> {
    let children_by_parent = settings_children_by_parent(document);
    let service = document
        .instances
        .iter()
        .find(|instance| instance.parent_index.is_none())
        .map_or("", |instance| instance.name.as_str());
    let (source_path_segments, source_path_ordinals) =
        build_editor_instance_path_parts(document, service);
    let mut subtree = Vec::new();
    collect_settings_subtree_preorder(&children_by_parent, root_index, &mut subtree);
    if !excluded_roots.is_empty() {
        let mut excluded = Vec::new();
        for root in excluded_roots {
            collect_settings_subtree_preorder(&children_by_parent, *root, &mut excluded);
        }
        let excluded = excluded.into_iter().collect::<HashSet<_>>();
        subtree.retain(|index| !excluded.contains(index));
    }
    let mut package = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: Vec::new(),
    };
    let mut source_by_index = HashMap::new();
    for old in &subtree {
        let instance = &document.instances[*old];
        if is_lua_source_class(&instance.class_name) {
            let source = bytecode_export_script_source(
                instance,
                source_paths.get(*old).and_then(Option::as_deref),
            )?;
            source_by_index.insert(*old, source);
        }
    }
    let mut new_by_old: HashMap<usize, usize> = HashMap::new();
    for old in &subtree {
        let instance = &document.instances[*old];
        let parent = if *old == root_index {
            None
        } else {
            instance
                .parent_index
                .and_then(|parent| new_by_old.get(&parent).copied())
        };
        let mut properties = instance.properties.clone();
        if let Some(source) = source_by_index.get(old) {
            properties.insert("Source".to_string(), Value::String(source.clone()));
        }
        let new_index = package.instances.len();
        package.instances.push(SettingsBytecodeInstance {
            settings_id: format!("pkg:{new_index}"),
            name: instance.name.clone(),
            class_name: instance.class_name.clone(),
            parent_index: parent,
            properties,
            attributes: instance.attributes.clone(),
        });
        new_by_old.insert(*old, new_index);
    }
    let package_refs = build_clone_ref_map(
        document,
        CloneRefMapInput {
            source_subtree: &subtree,
            old_to_new_index: &new_by_old,
            path_before: &path_at(&source_path_segments, &source_path_ordinals),
        },
    );
    let all_indexes = (0..document.instances.len()).collect::<Vec<_>>();
    let identity_indexes = all_indexes
        .iter()
        .copied()
        .map(|index| (index, index))
        .collect::<HashMap<_, _>>();
    let full_refs = build_clone_ref_map(
        document,
        CloneRefMapInput {
            source_subtree: &all_indexes,
            old_to_new_index: &identity_indexes,
            path_before: &path_at(&source_path_segments, &source_path_ordinals),
        },
    );
    for (index, instance) in package.instances.iter_mut().enumerate() {
        let source = &document.instances[subtree[index]];
        for (name, value) in &mut instance.properties {
            remap_package_reference_value(
                value,
                &full_refs,
                &package_refs,
                document,
                &format!("{} ({}) property {name}", source.name, source.class_name),
            )?;
        }
        for (name, value) in &mut instance.attributes {
            remap_package_reference_value(
                value,
                &full_refs,
                &package_refs,
                document,
                &format!("{} ({}) attribute {name}", source.name, source.class_name),
            )?;
        }
    }
    Ok((package, source_by_index))
}

pub(crate) fn link_pack(mut args: LinkPackArgs) -> Result<()> {
    if args.share {
        return shared::share_link_pack(args);
    }
    let (project_root, src_root, manifest_path, mut manifest) =
        load_link_project(&mut args.project, &args.manifest)?;

    let target = parse_link_target(
        args.target.service.as_deref(),
        &args.target.path_segments_json,
        &args.target.path_ordinals_json,
    )?;
    let service = target.service.clone();
    let segments_after_service = link_target_segments(&target);
    let target_ordinals = link_target_ordinals(&target);
    if let Some(id) = &args.id {
        validate_filesystem_instance_name(id, "link id")?;
    }

    for link in &manifest.links {
        for existing in &link.targets {
            if existing.service != service {
                continue;
            }
            let existing_segments = link_target_segments(existing);
            let existing_ordinals = link_target_ordinals(existing);
            if existing_segments == segments_after_service && existing_ordinals == target_ordinals {
                continue;
            }
            let inside_existing = segments_after_service.len() > existing_segments.len()
                && selector_starts_with(
                    &segments_after_service,
                    &target_ordinals,
                    &existing_segments,
                    &existing_ordinals,
                );
            if inside_existing {
                bail!(
                    "{}.{} is inside the existing link \"{}\" ({}). Break that link first, or pack its root instead.",
                    service,
                    segments_after_service.join("."),
                    link.id,
                    existing_segments.join(".")
                );
            }
            let contains_existing = existing_segments.len() > segments_after_service.len()
                && selector_starts_with(
                    &existing_segments,
                    &existing_ordinals,
                    &segments_after_service,
                    &target_ordinals,
                );
            if contains_existing {
                bail!(
                    "{}.{} contains the existing link \"{}\" ({}). Break that link first.",
                    service,
                    segments_after_service.join("."),
                    link.id,
                    existing_segments.join(".")
                );
            }
        }
    }

    let storage = resolve_link_target_storage(&project_root, &src_root, &target, true, false)?;
    let settings_file = storage
        .settings_file
        .as_ref()
        .context("The selected link target has no writable bytecode settings store")?;
    let settings_output_file = storage
        .settings_output_file
        .as_ref()
        .context("The selected link target has no settings output path")?;
    let _settings_guard = acquire_settings_file_lock(settings_file)?;
    let mut document = SettingsBytecode::read_file(settings_file)?;
    let (document_service, document_segments, document_ordinals) =
        link_target_document_selector_parts(
            &target.service,
            &segments_after_service,
            &target_ordinals,
            &storage,
            &document,
        )?;
    let root_index = resolve_editor_instance_by_path_ordinals(
        &document,
        &document_service,
        &document_segments,
        &document_ordinals,
    )
    .ok_or_else(|| anyhow::anyhow!("Instance not found: {}", target.path.join(".")))?;

    let leaf_name = document.instances[root_index].name.clone();
    let service_dir = storage.source_root.clone();
    let source_paths =
        build_editor_source_paths_by_index(&document, &document_service, &service_dir);
    let children_by_parent = settings_children_by_parent(&document);
    let mut subtree = Vec::new();
    collect_settings_subtree_preorder(&children_by_parent, root_index, &mut subtree);
    let (package, source_by_index) =
        pack_subtree_to_bytecode(&document, root_index, &source_paths, &[])?;

    let target_key = link_target_ref_key(&target);
    let existing_target_link_id = manifest
        .links
        .iter()
        .find(|link| {
            link.targets
                .iter()
                .any(|existing| link_target_ref_key(existing) == target_key)
        })
        .map(|link| link.id.clone());

    let explicit_id = args.id.is_some();
    let id = if let Some(explicit) = args.id {
        explicit
    } else {
        let base = link_slug(&leaf_name);
        let mut candidate = base.clone();
        let mut suffix = 2;
        loop {
            match manifest.links.iter().find(|link| link.id == candidate) {
                None => break,
                Some(link)
                    if link
                        .targets
                        .iter()
                        .any(|existing| link_target_ref_key(existing) == target_key) =>
                {
                    break;
                }
                Some(_) => {
                    candidate = format!("{base}-{suffix}");
                    suffix += 1;
                }
            }
        }
        candidate
    };
    validate_filesystem_instance_name(&id, "link id")?;
    if let Some(owner_id) = existing_target_link_id.as_deref()
        && owner_id != id
    {
        bail!(
            "{}.{} is already a renium-link target owned by link {}.",
            target.service,
            link_target_segments(&target).join("."),
            owner_id
        );
    }
    let existing_link = manifest.links.iter().find(|link| link.id == id);
    if explicit_id
        && let Some(link) = existing_link
        && !link
            .targets
            .iter()
            .any(|existing| link_target_ref_key(existing) == target_key)
    {
        bail!(
            "Link {id} does not target {}.{}; refusing to overwrite its package from an unrelated instance.",
            target.service,
            link_target_segments(&target).join(".")
        );
    }
    let (package_file, source_rel) = if let Some(link) = existing_link {
        match &link.source {
            LinkSource::Local { path }
                if shared::experience_package_path(&project_root, path).is_some() =>
            {
                bail!(
                    "Link {id} follows a package shared from another place of the experience; edit that place and run `rbx lk`"
                )
            }
            LinkSource::Local { path } if is_package_path(Path::new(path)) => {
                let package_file = resolve_local_link_path(&project_root, path);
                (package_file, path.replace('\\', "/"))
            }
            _ => bail!("Link {id} is not a local bytecode package and cannot be resaved."),
        }
    } else if let Some(link_folder) = &args.link_folder {
        let link_folder_abs = absolutize_under(&project_root, link_folder);
        let package_file = link_folder_abs.join(format!("{id}.{RENIUM_STORE_EXTENSION}"));
        let source_rel = link_folder
            .join(format!("{id}.{RENIUM_STORE_EXTENSION}"))
            .to_string_lossy()
            .replace('\\', "/");
        (package_file, source_rel)
    } else {
        let global_dir = renium_global_packages_dir();
        (
            global_dir.join(format!("{id}.{RENIUM_STORE_EXTENSION}")),
            format!("{GLOBAL_LINK_PREFIX}{id}.{RENIUM_STORE_EXTENSION}"),
        )
    };
    let package_bytes = encode_settings_bytecode(&package)?;
    let mut lock = read_link_lock(&project_root)?;
    let default_ordinals = vec![1; segments_after_service.len()];
    let default_target_exists = manifest
        .links
        .iter()
        .find(|link| link.id == id)
        .is_some_and(|link| {
            link.targets.iter().any(|existing| {
                existing.service == service
                    && link_target_segments(existing) == segments_after_service
                    && link_target_ordinals(existing) == default_ordinals
            })
        });
    let lock_entry = lock.entries.entry(id.clone()).or_default();
    lock_entry
        .targets
        .entry(link_target_key(
            &service,
            &segments_after_service,
            &target_ordinals,
        ))
        .or_default()
        .settings_id = Some(document.instances[root_index].settings_id.clone());
    let files = &mut lock_entry.files;
    if target_ordinals != default_ordinals && !default_target_exists {
        files.remove(&package_lock_key(
            "package",
            &service,
            &segments_after_service,
            &default_ordinals,
        ));
        files.remove(&package_lock_key(
            "package-target",
            &service,
            &segments_after_service,
            &default_ordinals,
        ));
    }
    files.insert(
        package_lock_key(
            "package",
            &service,
            &segments_after_service,
            &target_ordinals,
        ),
        fnv1a_hex(&package_bytes),
    );
    files.insert(
        package_lock_key(
            "package-target",
            &service,
            &segments_after_service,
            &target_ordinals,
        ),
        package_document_fingerprint(&package)?,
    );

    if let Some(link) = manifest.links.iter_mut().find(|link| link.id == id) {
        if !link
            .targets
            .iter()
            .any(|existing| link_target_ref_key(existing) == target_key)
        {
            link.targets.push(target);
        }
    } else {
        manifest.links.push(LinkEntry {
            id: id.clone(),
            read_only: !args.target.writable,
            source: LinkSource::Local {
                path: source_rel.clone(),
            },
            targets: vec![target],
        });
    }
    manifest
        .broken
        .retain(|broken_target| link_target_ref_key(broken_target) != target_key);
    let read_only = manifest
        .links
        .iter()
        .find(|link| link.id == id)
        .map_or(!args.target.writable, |link| link.read_only);
    let mut transaction_writes = BTreeMap::new();
    let mut mirror_permissions = BTreeMap::new();
    let mut embedded_source_paths = Vec::new();
    let mut document_changed = false;
    for &index in &subtree {
        let (Some(Some(path)), Some(instance)) =
            (source_paths.get(index), document.instances.get_mut(index))
        else {
            continue;
        };
        if !is_lua_source_class(&instance.class_name) {
            continue;
        }
        ensure_existing_ancestor_inside(&service_dir, path, "packed script file")?;
        if source_by_index.contains_key(&index) {
            embedded_source_paths.push(path.to_string_lossy().into_owned());
        }
        if instance.properties.get("Source").and_then(Value::as_str) != Some(EXTERNAL_SOURCE_MARKER)
            && let Some(source) = source_by_index.get(&index).cloned().or_else(|| {
                instance
                    .properties
                    .get("Source")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
        {
            instance.properties.insert(
                "Source".to_string(),
                Value::String(EXTERNAL_SOURCE_MARKER.to_string()),
            );
            transaction_writes.insert(path.clone(), source.into_bytes());
            document_changed = true;
        }
        if read_only && (path.is_file() || transaction_writes.contains_key(path)) {
            mirror_permissions.insert(path.clone(), true);
        }
    }
    let mut source_removals = Vec::new();
    transaction_writes.insert(package_file.clone(), package_bytes);
    transaction_writes.insert(link_lock_path(&project_root), serialize_link_lock(&lock)?);
    transaction_writes.insert(
        manifest_path.clone(),
        serialize_link_manifest(&manifest)?.into_bytes(),
    );
    if document_changed || exact_path_key(settings_output_file) != exact_path_key(settings_file) {
        transaction_writes.insert(
            settings_output_file.clone(),
            encode_settings_bytecode(&document)?,
        );
        if exact_path_key(settings_output_file) != exact_path_key(settings_file) {
            source_removals.push(settings_file.clone());
        }
    }
    let gitignore = project_root.join(".renium").join(".gitignore");
    if !gitignore.exists() {
        transaction_writes.insert(gitignore, RENIUM_DIR_GITIGNORE.as_bytes().to_vec());
    }
    apply_file_mutations_with_permissions(
        &transaction_writes,
        &source_removals,
        &mirror_permissions,
    )?;

    let embedded = match crate::app::output::compact_text_output() {
        true => json!(embedded_source_paths.len()),
        false => json!(embedded_source_paths),
    };
    print_json_output(
        &json!({
            "ok": true,
            "id": id,
            "manifest": manifest_path,
            "package": package_file,
            "source": source_rel,
            "instances": package.instances.len(),
            "service": service,
            "path": segments_after_service,
            "embeddedSourceFiles": embedded,
        }),
        args.pretty,
    )
}

enum LinkDeletePackageAction {
    DeleteUnused,
    DeleteUses,
    UnlinkUses,
}

fn parse_link_delete_package_action(raw: &str) -> Result<LinkDeletePackageAction> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "delete-unused" | "unused" | "refuse" => Ok(LinkDeletePackageAction::DeleteUnused),
        "delete-uses" | "delete-usage" | "delete-targets" | "delete-all" => {
            Ok(LinkDeletePackageAction::DeleteUses)
        }
        "unlink-uses" | "unlink" | "desync" | "keep-uses" => {
            Ok(LinkDeletePackageAction::UnlinkUses)
        }
        other => {
            bail!("Invalid --action {other:?}. Use delete-unused, delete-uses, or unlink-uses.")
        }
    }
}

fn active_link_targets(manifest: &LinkManifest, link: &LinkEntry) -> Vec<LinkTargetRef> {
    let broken = manifest
        .broken
        .iter()
        .map(link_target_ref_key)
        .collect::<HashSet<_>>();
    link.targets
        .iter()
        .filter(|target| !broken.contains(&link_target_ref_key(target)))
        .cloned()
        .collect()
}

fn plan_externalize_editor_source_files_for_indexes(
    document: &mut SettingsBytecode,
    service_dir: &Path,
    source_paths_by_index: &[Option<PathBuf>],
    indexes: &[usize],
    writes: &mut BTreeMap<PathBuf, Vec<u8>>,
) -> Result<Vec<String>> {
    let mut written_paths = Vec::new();
    for index in indexes {
        let Some(instance) = document.instances.get_mut(*index) else {
            continue;
        };
        if !is_lua_source_class(&instance.class_name) {
            continue;
        }
        let Some(Some(source_path)) = source_paths_by_index.get(*index) else {
            continue;
        };
        ensure_existing_ancestor_inside(service_dir, source_path, "unlinked source file")?;
        let source = bytecode_export_script_source(instance, Some(source_path))?;
        writes.insert(source_path.clone(), source.into_bytes());
        instance.properties.insert(
            "Source".to_string(),
            Value::String(EXTERNAL_SOURCE_MARKER.to_string()),
        );
        written_paths.push(source_path.to_string_lossy().into_owned());
    }
    Ok(written_paths)
}

struct PreparedLinkTarget {
    storage: LinkTargetStorage,
    settings_file: PathBuf,
    document_service: String,
    index: usize,
}

fn prepare_link_target_document(
    project_root: &Path,
    src_root: &Path,
    target: &LinkTargetRef,
    documents: &mut HashMap<PathBuf, SettingsBytecode>,
    settings_outputs: &mut HashMap<PathBuf, PathBuf>,
) -> Result<Option<PreparedLinkTarget>> {
    validate_link_target_ref(target)?;
    let segments = link_target_segments(target);
    let storage = resolve_link_target_storage(project_root, src_root, target, true, false)?;
    let Some(settings_file) = storage.settings_file.clone() else {
        return Ok(None);
    };
    if !documents.contains_key(&settings_file) {
        documents.insert(
            settings_file.clone(),
            SettingsBytecode::read_file(&settings_file)?,
        );
    }
    settings_outputs
        .entry(settings_file.clone())
        .or_insert_with(|| {
            storage
                .settings_output_file
                .clone()
                .unwrap_or_else(|| settings_file.clone())
        });
    let document = documents
        .get(&settings_file)
        .context("Link target settings were not loaded")?;
    let (document_service, document_segments, document_ordinals) =
        link_target_document_selector_parts(
            &target.service,
            &segments,
            &link_target_ordinals(target),
            &storage,
            document,
        )?;
    let Some(index) = resolve_editor_instance_by_path_ordinals(
        document,
        &document_service,
        &document_segments,
        &document_ordinals,
    ) else {
        return Ok(None);
    };
    Ok(Some(PreparedLinkTarget {
        storage,
        settings_file,
        document_service,
        index,
    }))
}

fn plan_delete_link_target_instance(
    project_root: &Path,
    src_root: &Path,
    target: &LinkTargetRef,
    documents: &mut HashMap<PathBuf, SettingsBytecode>,
    settings_outputs: &mut HashMap<PathBuf, PathBuf>,
    removals: &mut Vec<PathBuf>,
) -> Result<(bool, Vec<String>)> {
    let Some(prepared) =
        prepare_link_target_document(project_root, src_root, target, documents, settings_outputs)?
    else {
        return Ok((false, Vec::new()));
    };
    let document = documents
        .get_mut(&prepared.settings_file)
        .context("Link target settings were not loaded")?;
    let source_paths_before = build_editor_source_paths_by_index(
        document,
        &prepared.document_service,
        &prepared.storage.source_root,
    );
    let removed = instance_api::remove_instances_at_indices(document, &[prepared.index], true)?;
    let source_removals = plan_editor_source_file_removals(
        &prepared.storage.source_root,
        &source_paths_before,
        &removed,
    )?;
    let removed_source_paths = source_removals
        .iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    removals.extend(source_removals);
    Ok((true, removed_source_paths))
}

fn plan_unlink_link_target_instance(
    project_root: &Path,
    src_root: &Path,
    target: &LinkTargetRef,
    documents: &mut HashMap<PathBuf, SettingsBytecode>,
    settings_outputs: &mut HashMap<PathBuf, PathBuf>,
    writes: &mut BTreeMap<PathBuf, Vec<u8>>,
) -> Result<(bool, Vec<String>)> {
    let Some(prepared) =
        prepare_link_target_document(project_root, src_root, target, documents, settings_outputs)?
    else {
        return Ok((false, Vec::new()));
    };
    let document = documents
        .get_mut(&prepared.settings_file)
        .context("Link target settings were not loaded")?;
    let children_by_parent = settings_children_by_parent(document);
    let mut subtree = Vec::new();
    collect_settings_subtree_preorder(&children_by_parent, prepared.index, &mut subtree);
    let source_paths = build_editor_source_paths_by_index(
        document,
        &prepared.document_service,
        &prepared.storage.source_root,
    );
    let written_source_paths = plan_externalize_editor_source_files_for_indexes(
        document,
        &prepared.storage.source_root,
        &source_paths,
        &subtree,
        writes,
    )?;
    Ok((true, written_source_paths))
}

fn local_package_source_path(project_root: &Path, link: &LinkEntry) -> Result<Option<PathBuf>> {
    let LinkSource::Local { path } = &link.source else {
        bail!("Link {} is not a local package source.", link.id);
    };
    let package_path = resolve_local_link_path(project_root, path);
    if !is_package_path(&package_path) {
        bail!(
            "Link {0} copies {path}, which is a script file or a folder and stays; `{1} lkb --link {0} --remove` takes the link off",
            link.id,
            rbx_for(project_root)
        );
    }
    if shared::experience_package_path(project_root, path).is_some() {
        return Ok(None);
    }
    if is_global_link_path(path) {
        ensure_existing_ancestor_inside(
            &renium_global_packages_dir(),
            &package_path,
            "link package source",
        )?;
    } else {
        ensure_existing_ancestor_inside(project_root, &package_path, "link package source")?;
    }
    Ok(Some(package_path))
}

pub(crate) fn link_delete_package(mut args: LinkDeletePackageArgs) -> Result<()> {
    let (project_root, src_root, manifest_path, mut manifest) =
        load_link_project(&mut args.project, &args.manifest)?;
    let action = parse_link_delete_package_action(&args.action)?;
    let link_index = manifest
        .links
        .iter()
        .position(|link| link.id == args.id)
        .ok_or_else(|| anyhow::anyhow!("No link package with id {}.", args.id))?;
    let (package_path, active_targets) = {
        let link = &manifest.links[link_index];
        (
            local_package_source_path(&project_root, link)?,
            active_link_targets(&manifest, link),
        )
    };
    if !active_targets.is_empty() && matches!(&action, LinkDeletePackageAction::DeleteUnused) {
        bail!(
            "Package {} has {} active use(s). Choose delete-uses or unlink-uses.",
            args.id,
            active_targets.len()
        );
    }
    let mut target_settings_files = Vec::new();
    for target in &active_targets {
        if let Some(settings_file) =
            resolve_link_target_storage(&project_root, &src_root, target, true, false)?
                .settings_file
        {
            target_settings_files.push(settings_file);
        }
    }
    let settings_files = collect_project_settings_files(&src_root, target_settings_files)?;
    let _settings_guards =
        acquire_settings_file_locks(settings_files.iter().map(PathBuf::as_path))?;
    let link = manifest.links.remove(link_index);

    let mut touched_services = HashSet::new();
    let mut documents = HashMap::<PathBuf, SettingsBytecode>::new();
    let mut settings_outputs = HashMap::<PathBuf, PathBuf>::new();
    let mut transaction_writes = BTreeMap::<PathBuf, Vec<u8>>::new();
    let mut transaction_removals = Vec::<PathBuf>::new();
    let mut removed_source_paths = Vec::new();
    let mut externalized_source_paths = Vec::new();
    let mut deleted_targets = Vec::new();
    let mut unlinked_targets = Vec::new();
    let mut missing_targets = Vec::new();

    match action {
        LinkDeletePackageAction::DeleteUnused => {}
        LinkDeletePackageAction::DeleteUses => {
            for target in &active_targets {
                let (deleted, paths) = plan_delete_link_target_instance(
                    &project_root,
                    &src_root,
                    target,
                    &mut documents,
                    &mut settings_outputs,
                    &mut transaction_removals,
                )?;
                touched_services.insert(target.service.clone());
                removed_source_paths.extend(paths);
                let out =
                    json!({ "service": target.service, "path": link_target_segments(target) });
                if deleted {
                    deleted_targets.push(out);
                } else {
                    missing_targets.push(out);
                }
            }
        }
        LinkDeletePackageAction::UnlinkUses => {
            for target in &active_targets {
                let (unlinked, paths) = plan_unlink_link_target_instance(
                    &project_root,
                    &src_root,
                    target,
                    &mut documents,
                    &mut settings_outputs,
                    &mut transaction_writes,
                )?;
                touched_services.insert(target.service.clone());
                externalized_source_paths.extend(paths);
                let out =
                    json!({ "service": target.service, "path": link_target_segments(target) });
                if unlinked {
                    unlinked_targets.push(out);
                } else {
                    missing_targets.push(out);
                }
            }
        }
    }

    let target_keys = link
        .targets
        .iter()
        .map(link_target_ref_key)
        .collect::<HashSet<_>>();
    manifest
        .broken
        .retain(|target| !target_keys.contains(&link_target_ref_key(target)));
    let mut lock = read_link_lock(&project_root)?;
    lock.entries.remove(&link.id);
    stage_settings_document_writes(
        &documents,
        &settings_outputs,
        &mut transaction_writes,
        &mut transaction_removals,
    )?;
    let manifest_removed = manifest.links.is_empty() && manifest.broken.is_empty();
    if manifest_removed {
        transaction_removals.push(manifest_path.clone());
    } else {
        transaction_writes.insert(
            manifest_path.clone(),
            serialize_link_manifest(&manifest)?.into_bytes(),
        );
    }
    let lock_path = link_lock_path(&project_root);
    let lock_removed = lock.entries.is_empty();
    if lock_removed {
        transaction_removals.push(lock_path);
    } else {
        transaction_writes.insert(lock_path, serialize_link_lock(&lock)?);
    }
    let deleted_package_path = package_path.filter(|path| path.is_file());
    let deleted_package_output = deleted_package_path.as_ref().map(|path| {
        path.to_string_lossy()
            .replace('/', std::path::MAIN_SEPARATOR_STR)
    });
    if let Some(package_path) = deleted_package_path {
        transaction_removals.push(package_path);
    }
    transaction_removals.retain(|path| {
        !transaction_writes
            .keys()
            .any(|write| exact_path_key(write) == exact_path_key(path))
    });
    transaction_removals.sort_by_key(|path| exact_path_key(path));
    transaction_removals.dedup_by(|left, right| exact_path_key(left) == exact_path_key(right));
    apply_file_mutations(&transaction_writes, &transaction_removals)?;
    prune_removed_source_dirs(&src_root, &transaction_removals);
    let mut changed_paths = documents
        .keys()
        .map(|path| path.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    changed_paths.extend(externalized_source_paths.iter().cloned());
    changed_paths.extend(removed_source_paths.iter().cloned());

    print_json_output(
        &json!({
            "ok": true,
            "id": link.id,
            "manifest": manifest_path,
            "manifestRemoved": manifest_removed,
            "lockRemoved": lock_removed,
            "deletedPackage": deleted_package_output,
            "activeUses": active_targets.len(),
            "deletedTargets": deleted_targets,
            "unlinkedTargets": unlinked_targets,
            "missingTargets": missing_targets,
            "removedSourcePaths": removed_source_paths,
            "externalizedSourcePaths": externalized_source_paths,
            "changedPaths": changed_paths,
            "services": touched_services.into_iter().collect::<Vec<_>>(),
        }),
        args.pretty,
    )
}
