use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use walkdir::WalkDir;

use crate::app::output::print_json_output;
use crate::bytecode::edit::{
    collect_settings_subtree_preorder, instance_path_parts_key, prune_removed_source_dirs,
};
use crate::bytecode::{acquire_settings_file_locks, apply_file_mutations};
use crate::cli::SyncWallyPackagesArgs;
use crate::editor::document::ensure_editor_source_target_in_bytecode;
use crate::editor::paths::{
    build_editor_instance_paths, infer_editor_source_path_spec_in_service, infer_source_script,
};
use crate::editor::sync::is_lua_source_class;
use crate::project::config;
use crate::project::layout::apply_configured_project_layout;
use crate::settings::bytecode::{
    SettingsBytecode, decode_settings_bytecode, encode_settings_bytecode,
};
use crate::settings::instance as instance_api;
use crate::settings::tree::{editor_service_root_index, settings_children_by_parent};
use crate::system::files::{
    absolutize_under, ensure_existing_ancestor_inside, fnv1a_hex, is_service_settings_file_name,
    path_key, read_file_if_present, resolve_existing_project_root, service_settings_path,
    validate_filesystem_instance_name,
};
use crate::system::tools::{fetched_program, run_checked_external_tool};

use super::{
    LinkFilePair, LinkLock, LinkTargetRef, LinkTargetStorage, RENIUM_DIR_GITIGNORE,
    apply_preserved_subtree_identity, collect_project_settings_files, ensure_editor_container_path,
    ensure_settings_document, link_lock_path, link_manifest_path, link_project_naming,
    link_target_document_selector_parts, link_target_file_pairs_at, link_target_ordinals,
    link_target_ref_key, link_target_segments, load_settings_documents, package_target_fingerprint,
    prepare_package_replacement, read_link_lock, read_link_manifest,
    referenced_settings_ids_outside, resolve_editor_instance_by_path_ordinals,
    resolve_link_target_storage, selector_starts_with, serialize_link_lock,
    stage_settings_document_writes, subtree_relative_indices,
};

struct WallyRealm {
    realm: &'static str,
    packages_dir: PathBuf,
    service: String,
    target_name: String,
    required: bool,
    /// The project maps the packages folder itself, so nothing is imported.
    mapped: bool,
}

/// Where the packages of a realm go and the options that say so.
struct WallyRealmDefaults<'a> {
    realm: &'static str,
    packages_dir: &'a Path,
    service: Option<&'a str>,
    default_service: &'static str,
    name: Option<&'a str>,
    default_name: &'static str,
}

fn wally_realm_target(realm: &WallyRealm) -> LinkTargetRef {
    LinkTargetRef {
        service: realm.service.clone(),
        path: vec![realm.service.clone(), realm.target_name.clone()],
        ords: Vec::new(),
    }
}

fn wally_realm_lock_key(realm: &WallyRealm, storage: &LinkTargetStorage) -> String {
    format!(
        "wally:{}:{}/{}@{}:{}",
        realm.realm,
        realm.service,
        realm.target_name,
        storage.owner,
        path_key(&storage.source_root)
    )
}

/// The target of the last sync of a realm.
fn recorded_wally_target<'a>(lock: &'a LinkLock, realm: &str) -> Option<(&'a str, &'a str)> {
    lock.entries.keys().find_map(|key| {
        key.strip_prefix("wally:")?
            .strip_prefix(realm)?
            .strip_prefix(':')?
            .split_once('@')?
            .0
            .split_once('/')
    })
}

fn lock_has_wally_realm(lock: &LinkLock, realm: &WallyRealm) -> bool {
    let prefix = format!(
        "wally:{}:{}/{}@",
        realm.realm, realm.service, realm.target_name
    );
    lock.entries.keys().any(|key| key.starts_with(&prefix))
}

fn build_wally_realms(
    project_root: &Path,
    args: &SyncWallyPackagesArgs,
    lock: &LinkLock,
) -> Result<Vec<WallyRealm>> {
    let wanted: HashSet<String> = args
        .realms
        .iter()
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty())
        .collect();
    if let Some(realm) = wanted
        .iter()
        .find(|realm| !matches!(realm.as_str(), "shared" | "server" | "dev"))
    {
        bail!("Unknown Wally realm '{realm}'; expected shared, server, or dev");
    }
    let loaded = config::try_load_project(None, Some(project_root))?;
    let defaults = [
        WallyRealmDefaults {
            realm: "shared",
            packages_dir: &args.packages_dir,
            service: args.target_service.as_deref(),
            default_service: "ReplicatedStorage",
            name: args.target_name.as_deref(),
            default_name: "Packages",
        },
        WallyRealmDefaults {
            realm: "server",
            packages_dir: &args.server_packages_dir,
            service: args.server_target_service.as_deref(),
            default_service: "ServerStorage",
            name: args.server_target_name.as_deref(),
            default_name: "ServerPackages",
        },
        WallyRealmDefaults {
            realm: "dev",
            packages_dir: &args.dev_packages_dir,
            service: args.dev_target_service.as_deref(),
            default_service: "ReplicatedStorage",
            name: args.dev_target_name.as_deref(),
            default_name: "DevPackages",
        },
    ];
    let mut realms = Vec::new();
    for defaults in defaults {
        let realm = defaults.realm;
        if !wanted.contains(realm) {
            continue;
        }
        let packages_dir = absolutize_under(project_root, defaults.packages_dir);
        let mapped = match &loaded {
            Some(loaded) if defaults.service.is_none() && defaults.name.is_none() => {
                config::project_source_to_staged_relatives(loaded, &packages_dir)?.pop()
            }
            _ => None,
        };
        let mapped = mapped
            .map(|path| path.to_string_lossy().replace(['\\', '/'], "."))
            .as_deref()
            .and_then(|path| path.split_once('.'))
            .map(|(service, name)| (service.to_string(), name.to_string()));
        let (recorded_service, recorded_name) = recorded_wally_target(lock, realm)
            .unwrap_or((defaults.default_service, defaults.default_name));
        let is_mapped = mapped.is_some();
        let (service, target_name) = match mapped {
            Some(target) => target,
            None => (
                validate_wally_target_name(
                    defaults.service.unwrap_or(recorded_service),
                    "target service",
                )?,
                validate_wally_target_name(defaults.name.unwrap_or(recorded_name), "target name")?,
            ),
        };
        realms.push(WallyRealm {
            realm,
            packages_dir,
            service,
            target_name,
            required: realm == "shared",
            mapped: is_mapped,
        });
    }
    Ok(realms)
}

/// What stands in a packages folder that Wally did not put there.
fn entries_beside_packages(
    folder: &Path,
    naming: &config::ProjectScriptNaming,
) -> Result<Vec<String>> {
    let mut own = Vec::new();
    if !folder.is_dir() {
        return Ok(own);
    }
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let file_name = entry.file_name().to_string_lossy().into_owned();
        if file_name == "_Index"
            || file_name.starts_with('.')
            || is_service_settings_file_name(&file_name)
        {
            continue;
        }
        let script = infer_source_script(&file_name, naming);
        if script.is_some() && fs::read_to_string(entry.path())?.contains("_Index[") {
            continue;
        }
        own.push(script.and_then(|(_, name, _)| name).unwrap_or(file_name));
    }
    own.sort();
    Ok(own)
}

/// Stops an import that would replace instances Wally did not put there.
fn refuse_to_replace_own_instances(
    document: &SettingsBytecode,
    realm: &WallyRealm,
    storage: &LinkTargetStorage,
) -> Result<()> {
    let mut own = entries_beside_packages(&storage.target_path, &storage.naming)?;
    let target = wally_realm_target(realm);
    let (service, segments, ordinals) = link_target_document_selector_parts(
        &target.service,
        &link_target_segments(&target),
        &link_target_ordinals(&target),
        storage,
        document,
    )?;
    if let Some(index) =
        resolve_editor_instance_by_path_ordinals(document, &service, &segments, &ordinals)
    {
        own.extend(
            settings_children_by_parent(document)[index]
                .iter()
                .map(|child| &document.instances[*child])
                .filter(|child| child.name != "_Index" && !is_lua_source_class(&child.class_name))
                .map(|child| child.name.clone()),
        );
    }
    own.sort();
    own.dedup();
    if own.is_empty() {
        return Ok(());
    }
    let option = match realm.realm {
        "shared" => "--target-name",
        "server" => "--server-target-name",
        _ => "--dev-target-name",
    };
    bail!(
        "{0}.{1} holds instances Wally did not put there: {2}. Import the packages under another name with `rbx wally {option} Wally{1}`, or move these elsewhere first",
        realm.service,
        realm.target_name,
        shown_names(&own),
    )
}

fn shown_names(names: &[String]) -> String {
    const SHOWN: usize = 10;
    let more = names.len().saturating_sub(SHOWN);
    let shown = names[..names.len() - more].join(", ");
    if more == 0 {
        shown
    } else {
        format!("{shown} and {more} more")
    }
}

/// `wally install` empties a packages folder before it fills it.
fn refuse_to_empty_mapped_folder(
    realm: &WallyRealm,
    naming: &config::ProjectScriptNaming,
) -> Result<()> {
    let own = entries_beside_packages(&realm.packages_dir, naming)?;
    if own.is_empty() {
        return Ok(());
    }
    bail!(
        "{} holds files Wally did not put there: {}. `wally install` empties that folder, so move them out of it first, or take the folder as it is with `rbx wally --skip-install` or `rbx build --wally never`",
        realm.packages_dir.display(),
        shown_names(&own),
    )
}

fn validate_wally_target_overlaps(project_root: &Path, realms: &[WallyRealm]) -> Result<()> {
    let mut targets = Vec::<(String, LinkTargetRef)>::new();
    for realm in realms {
        targets.push((
            format!("Wally {} realm", realm.realm),
            wally_realm_target(realm),
        ));
    }
    let manifest = read_link_manifest(&link_manifest_path(
        project_root,
        Path::new("renium-link.json"),
    ))?;
    let broken = manifest
        .broken
        .iter()
        .map(link_target_ref_key)
        .collect::<HashSet<_>>();
    for link in manifest.links {
        for target in link.targets {
            if !broken.contains(&link_target_ref_key(&target)) {
                targets.push((format!("link {}", link.id), target));
            }
        }
    }
    for index in 0..targets.len() {
        let (left_label, left) = &targets[index];
        let left_segments = link_target_segments(left);
        let left_ordinals = link_target_ordinals(left);
        for (right_label, right) in &targets[index + 1..] {
            if left.service != right.service {
                continue;
            }
            let right_segments = link_target_segments(right);
            let right_ordinals = link_target_ordinals(right);
            if selector_starts_with(
                &left_segments,
                &left_ordinals,
                &right_segments,
                &right_ordinals,
            ) || selector_starts_with(
                &right_segments,
                &right_ordinals,
                &left_segments,
                &left_ordinals,
            ) {
                bail!(
                    "{left_label} target {}.{} overlaps {right_label} target {}.{}",
                    left.service,
                    left_segments.join("."),
                    right.service,
                    right_segments.join(".")
                );
            }
        }
    }
    Ok(())
}

fn wally_inputs_hash(project_root: &Path, manifest: &Path) -> Result<String> {
    let manifest = fs::read(manifest)
        .with_context(|| format!("Failed to read Wally manifest {}", manifest.display()))?;
    let lock_path = project_root.join("wally.lock");
    let lock = read_file_if_present(&lock_path)
        .with_context(|| format!("Failed to read Wally lockfile {}", lock_path.display()))?
        .unwrap_or_default();
    let mut content = Vec::with_capacity(manifest.len() + lock.len() + 16);
    content.extend_from_slice(&(manifest.len() as u64).to_le_bytes());
    content.extend_from_slice(&manifest);
    content.extend_from_slice(&(lock.len() as u64).to_le_bytes());
    content.extend_from_slice(&lock);
    Ok(fnv1a_hex(&content))
}

struct WallyRealmOutcome {
    service: String,
    removed_target: Value,
    removed_settings_ids: Vec<String>,
    settings_ids: Vec<String>,
    source_writes: Vec<Value>,
    changed_paths: Vec<String>,
    writes: BTreeMap<PathBuf, Vec<u8>>,
    removals: Vec<PathBuf>,
}

/// The scripts of the packages and where each goes. A manifest without
/// packages leaves the folder empty.
fn package_files(
    realm: &WallyRealm,
    target: &LinkTargetRef,
    storage: &LinkTargetStorage,
) -> Result<Vec<LinkFilePair>> {
    if (realm.packages_dir.read_dir()).map_or(true, |mut entries| entries.next().is_none()) {
        return Ok(Vec::new());
    }
    link_target_file_pairs_at(
        target,
        &realm.packages_dir,
        true,
        &storage.naming,
        &storage.target_path,
        &storage.source_root,
        storage.source_is_file,
    )
}

fn import_wally_realm(
    document: &mut SettingsBytecode,
    realm: &WallyRealm,
    storage: &LinkTargetStorage,
    remove_only: bool,
    external_references: &HashSet<String>,
) -> Result<WallyRealmOutcome> {
    refuse_to_replace_own_instances(document, realm, storage)?;
    let target = wally_realm_target(realm);
    let segments = link_target_segments(&target);
    let (service, target_segments, target_ordinals) = link_target_document_selector_parts(
        &target.service,
        &segments,
        &link_target_ordinals(&target),
        storage,
        document,
    )?;
    let service_dir = storage.source_root.clone();
    let target_name = realm.target_name.clone();
    let pairs = package_files(realm, &target, storage)?;
    let target_prefix = std::iter::once(service.clone())
        .chain(target_segments.iter().cloned())
        .collect::<Vec<_>>();
    let root_key = instance_path_parts_key(&[], &[]);
    let mut expected_classes = HashMap::from([(root_key, "Folder".to_string())]);
    let mut explicit_sources = HashMap::<String, PathBuf>::new();
    for pair in &pairs {
        let Some(spec) =
            infer_editor_source_path_spec_in_service(&service_dir, &service, &pair.mirror)
        else {
            continue;
        };
        if !spec.path_segments.starts_with(&target_prefix) {
            bail!(
                "Wally source {} maps outside {}.{}",
                pair.mirror.display(),
                service,
                target_segments.join(".")
            );
        }
        let relative = &spec.path_segments[target_prefix.len()..];
        for end in 1..=relative.len() {
            let segments = relative[..end].to_vec();
            let key = instance_path_parts_key(&segments, &vec![1; segments.len()]);
            if end < relative.len() {
                expected_classes
                    .entry(key)
                    .or_insert_with(|| "Folder".to_string());
                continue;
            }
            if let Some(existing_source) = explicit_sources.get(&key)
                && expected_classes.get(&key) != Some(&spec.class_name)
            {
                let path = target_prefix
                    .iter()
                    .chain(relative.iter())
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(".");
                bail!(
                    "Wally sources {} and {} map {path} to incompatible classes {} and {}",
                    existing_source.display(),
                    pair.canonical.display(),
                    expected_classes[&key],
                    spec.class_name,
                );
            }
            expected_classes.insert(key.clone(), spec.class_name.clone());
            explicit_sources.insert(key, pair.canonical.clone());
        }
    }

    let mut removed_target = Value::Null;
    let mut removed_settings_ids = Vec::new();
    let mut preserved = HashMap::new();
    if let Some(existing_index) = resolve_editor_instance_by_path_ordinals(
        document,
        &service,
        &target_segments,
        &target_ordinals,
    ) {
        let existing = document.instances[existing_index].clone();
        if existing.class_name != "Folder" {
            bail!(
                "Refusing to replace {service}.{target_name} because the existing instance is a {}, not a Folder.",
                existing.class_name
            );
        }
        let children_by_parent = settings_children_by_parent(document);
        let mut subtree = Vec::new();
        collect_settings_subtree_preorder(&children_by_parent, existing_index, &mut subtree);
        let existing_by_key = subtree_relative_indices(document, existing_index);
        let mut preserved_by_index = HashMap::new();
        for (key, class_name) in &expected_classes {
            let Some(index) = existing_by_key.get(key).copied() else {
                continue;
            };
            if document.instances[index].class_name != *class_name {
                continue;
            }
            let settings_id = document.instances[index].settings_id.clone();
            preserved.insert(key.clone(), settings_id.clone());
            preserved_by_index.insert(index, settings_id);
        }
        prepare_package_replacement(
            document,
            &subtree,
            &preserved_by_index,
            external_references,
            "Wally",
        )?;
        let removed_indexes = if target_segments.is_empty() {
            subtree.iter().copied().skip(1).collect::<Vec<_>>()
        } else {
            let paths_by_index = build_editor_instance_paths(document, &service);
            if let Some(path_info) = paths_by_index
                .get(existing_index)
                .and_then(std::clone::Clone::clone)
            {
                removed_target = json!({
                    "settingsId": existing.settings_id,
                    "className": existing.class_name,
                    "pathSegments": path_info.path_segments,
                    "pathOrdinals": path_info.path_ordinals,
                });
            }
            subtree.clone()
        };
        removed_settings_ids = removed_indexes
            .iter()
            .filter_map(|index| document.instances.get(*index))
            .map(|instance| instance.settings_id.clone())
            .collect();
        if target_segments.is_empty() {
            let direct_children = children_by_parent[existing_index].clone();
            for child in direct_children.into_iter().rev() {
                instance_api::remove_instances_at_indices(document, &[child], true)?;
            }
        } else {
            instance_api::remove_instances_at_indices(document, &[existing_index], true)?;
        }
    }

    let package_source_dir = storage.target_path.clone();
    let mut removals = Vec::new();
    if package_source_dir.is_dir() {
        ensure_existing_ancestor_inside(
            &service_dir,
            &package_source_dir,
            "Wally package source directory",
        )?;
        for entry in WalkDir::new(&package_source_dir).follow_links(false) {
            let entry = entry?;
            if entry.file_type().is_file() || entry.file_type().is_symlink() {
                removals.push(entry.path().to_path_buf());
            }
        }
    } else if fs::symlink_metadata(&package_source_dir).is_ok() {
        bail!(
            "Refusing to replace Wally package source path because it is not a directory: {}",
            package_source_dir.display()
        );
    }

    if remove_only {
        return Ok(WallyRealmOutcome {
            service: realm.service.clone(),
            removed_target,
            removed_settings_ids,
            settings_ids: Vec::new(),
            source_writes: Vec::new(),
            changed_paths: removals
                .iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect(),
            writes: BTreeMap::new(),
            removals,
        });
    }

    let mut settings_ids = Vec::new();
    let mut ensured_targets = Vec::new();
    let mut source_writes = Vec::new();
    let mut changed_paths = Vec::new();
    let mut writes = BTreeMap::new();
    let mut seen = HashSet::new();
    if pairs.is_empty() && !target_segments.is_empty() {
        ensure_editor_container_path(document, &service, &target_segments)?;
    }
    for pair in &pairs {
        let content = fs::read(&pair.canonical)
            .with_context(|| format!("Failed to read {}", pair.canonical.display()))?;
        writes.insert(pair.mirror.clone(), content);
        let Some(spec) =
            infer_editor_source_path_spec_in_service(&service_dir, &service, &pair.mirror)
        else {
            continue;
        };
        let ensured = ensure_editor_source_target_in_bytecode(document, &spec)?;
        ensured_targets.push((
            ensured.target.path_segments.clone(),
            ensured.target.path_ordinals.clone(),
        ));
        let mirror_str = pair.mirror.to_string_lossy().into_owned();
        if seen.insert(path_key(&pair.mirror)) {
            changed_paths.push(mirror_str.clone());
        }
        source_writes.push(json!({ "path": mirror_str }));
    }
    let rebuilt_root = if target_segments.is_empty() {
        editor_service_root_index(document, &service)
    } else {
        resolve_editor_instance_by_path_ordinals(
            document,
            &service,
            &target_segments,
            &target_ordinals,
        )
    }
    .with_context(|| format!("Wally target {service}.{target_name} was not rebuilt"))?;
    apply_preserved_subtree_identity(document, rebuilt_root, &preserved)?;
    for (segments, ordinals) in ensured_targets {
        let offset = usize::from(segments.first().is_some_and(|value| value == &service));
        if let Some(index) = resolve_editor_instance_by_path_ordinals(
            document,
            &service,
            &segments[offset..],
            &ordinals[offset.min(ordinals.len())..],
        ) {
            settings_ids.push(document.instances[index].settings_id.clone());
        }
    }

    Ok(WallyRealmOutcome {
        service: realm.service.clone(),
        removed_target,
        removed_settings_ids,
        settings_ids,
        source_writes,
        changed_paths,
        writes,
        removals,
    })
}

fn wally_realm_is_fresh(
    document: &SettingsBytecode,
    realm: &WallyRealm,
    storage: &LinkTargetStorage,
) -> Result<bool> {
    if !realm.packages_dir.is_dir() {
        return Ok(false);
    }
    let target = wally_realm_target(realm);
    let segments = link_target_segments(&target);
    let (service, target_segments, target_ordinals) = link_target_document_selector_parts(
        &target.service,
        &segments,
        &link_target_ordinals(&target),
        storage,
        document,
    )?;
    let pairs = package_files(realm, &target, storage)?;
    let target_dir = storage.target_path.clone();
    let mut expected_files = BTreeMap::new();
    for pair in pairs {
        expected_files.insert(
            path_key(&pair.mirror),
            fs::read(&pair.canonical)
                .with_context(|| format!("Failed to read {}", pair.canonical.display()))?,
        );
    }
    let mut actual_files = BTreeMap::new();
    let packages = (target_dir.is_dir()).then(|| WalkDir::new(&target_dir).follow_links(false));
    for entry in packages.into_iter().flatten() {
        let entry = entry?;
        if entry.file_type().is_symlink() {
            return Ok(false);
        }
        if entry.file_type().is_file() {
            if storage
                .settings_file
                .as_ref()
                .is_some_and(|settings| path_key(settings) == path_key(entry.path()))
            {
                continue;
            }
            actual_files.insert(
                path_key(entry.path()),
                fs::read(entry.path())
                    .with_context(|| format!("Failed to read {}", entry.path().display()))?,
            );
        }
    }
    if actual_files != expected_files {
        return Ok(false);
    }

    let current_fingerprint =
        package_target_fingerprint(document, &service, &target_segments, &target_ordinals)?;
    let mut expected_document = document.clone();
    import_wally_realm(
        &mut expected_document,
        realm,
        storage,
        false,
        &HashSet::new(),
    )?;
    let expected_document =
        decode_settings_bytecode(&encode_settings_bytecode(&expected_document)?)?;
    let expected_fingerprint = package_target_fingerprint(
        &expected_document,
        &service,
        &target_segments,
        &target_ordinals,
    )?;
    Ok(current_fingerprint.is_some() && current_fingerprint == expected_fingerprint)
}

fn resolve_wally_realm_storages(
    project_root: &Path,
    src_root: &Path,
    realms: &[WallyRealm],
    lock: &LinkLock,
) -> Result<HashMap<&'static str, LinkTargetStorage>> {
    let mut storages = HashMap::new();
    for realm in realms {
        match resolve_link_target_storage(
            project_root,
            src_root,
            &wally_realm_target(realm),
            true,
            true,
        ) {
            Ok(storage) => {
                storages.insert(realm.realm, storage);
            }
            Err(_)
                if !realm.required
                    && !realm.packages_dir.is_dir()
                    && !lock_has_wally_realm(lock, realm) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(storages)
}

fn initial_wally_realm_freshness(
    force: bool,
    realms: &[WallyRealm],
    storages: &HashMap<&'static str, LinkTargetStorage>,
    documents: &HashMap<PathBuf, SettingsBytecode>,
    lock: &LinkLock,
    input_hash: &str,
) -> Result<(bool, HashMap<String, bool>)> {
    if force {
        return Ok((false, HashMap::new()));
    }
    let mut freshness = HashMap::new();
    for realm in realms {
        let Some(storage) = storages.get(realm.realm) else {
            continue;
        };
        let lock_key = wally_realm_lock_key(realm, storage);
        let settings_file = match (realm.packages_dir.is_dir(), storage.settings_file.as_ref()) {
            (true, Some(settings_file)) => settings_file,
            _ if realm.required || lock.entries.contains_key(&lock_key) => {
                freshness.insert(lock_key, false);
                return Ok((false, freshness));
            }
            _ => continue,
        };
        let previous_hash = lock
            .entries
            .get(&lock_key)
            .and_then(|entry| entry.resolved_ref.as_deref());
        let fresh = previous_hash == Some(input_hash)
            && wally_realm_is_fresh(
                documents
                    .get(settings_file)
                    .context("Wally settings store was not loaded")?,
                realm,
                storage,
            )?;
        freshness.insert(lock_key, fresh);
        if !fresh {
            return Ok((false, freshness));
        }
    }
    Ok((true, freshness))
}

fn mapped_realm_lock_key(realm: &WallyRealm) -> String {
    format!(
        "wally:{}:{}/{}@mapped",
        realm.realm, realm.service, realm.target_name
    )
}

fn record_wally_realm(lock: &mut LinkLock, realm: &WallyRealm, key: String, inputs: &str) {
    let prefix = format!("wally:{}:", realm.realm);
    lock.entries
        .retain(|other, _| *other == key || !other.starts_with(&prefix));
    lock.entries.entry(key).or_default().resolved_ref = Some(inputs.to_string());
}

/// Wally has to install packages and there is no command by its name.
#[derive(Debug)]
pub(crate) struct WallyMissing;

impl std::fmt::Display for WallyMissing {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Wally is not installed and could not be downloaded, and the packages wally.toml asks for are not current. Add it with Aftman or to PATH, or take the packages that are there with `rbx wally --skip-install` or `rbx build --wally never`")
    }
}

impl std::error::Error for WallyMissing {}

fn run_wally_install(
    skip_install: bool,
    all_realms_fresh: bool,
    wally_path: &str,
    project_root: &Path,
) -> Result<Value> {
    if skip_install {
        return Ok(json!({
            "skipped": true,
            "command": wally_path,
            "args": ["install"],
        }));
    }
    if all_realms_fresh {
        return Ok(json!({
            "skipped": true,
            "reason": "current",
            "command": wally_path,
            "args": ["install"],
        }));
    }
    install_packages(wally_path, project_root)
}

pub(super) fn install_packages(wally_path: &str, project_root: &Path) -> Result<Value> {
    let install =
        |wally: &str| run_checked_external_tool("wally install", wally, &["install"], project_root);
    let is_missing = |error: &anyhow::Error| {
        let cause = error.downcast_ref::<std::io::Error>();
        cause.is_some_and(|cause| cause.kind() == std::io::ErrorKind::NotFound)
    };
    let installed = install(wally_path).or_else(|error| match is_missing(&error) {
        true if wally_path == WALLY => {
            let program = fetched_wally().map_err(|_| WallyMissing)?;
            install(&program.to_string_lossy())
        }
        true => Err(WallyMissing.into()),
        false => Err(error),
    });
    installed.map_err(|error| match error.is::<WallyMissing>() {
        true => error,
        false => anyhow::anyhow!(
            "{error:#}\n`rbx wally --skip-install` and `rbx build --wally never` take the packages that are there"
        ),
    })
}

/// The command by which Wally is run where none is named.
pub(crate) const WALLY: &str = "wally";

/// Wally itself, for a machine that has none, as a new one of a CI.
fn fetched_wally() -> Result<PathBuf> {
    let (build, digest) = match std::env::consts::OS {
        "windows" => (
            "win64",
            "3c758cc15d67b96e71d6b53eed5510502a470ee12d9083954d98ded5f0b3cbf9",
        ),
        "macos" => (
            "macos",
            "fe32f4efcf13bbc7ed3e0772e337571de87b0bf0bbe0162dd66502698ab6205b",
        ),
        _ => (
            "linux",
            "97aac6fe084b6594d8c37875f19920a19e13b085184b33f988c66cc01973470d",
        ),
    };
    let url = format!(
        "https://github.com/UpliftGames/wally/releases/download/v0.3.2/wally-v0.3.2-{build}.zip"
    );
    fetched_program(WALLY, "0.3.2", &url, digest)
}

fn commit_wally_changes(
    project_root: &Path,
    src_root: &Path,
    documents: &HashMap<PathBuf, SettingsBytecode>,
    settings_outputs: &HashMap<PathBuf, PathBuf>,
    lock: &LinkLock,
    writes: &mut BTreeMap<PathBuf, Vec<u8>>,
    removals: &mut Vec<PathBuf>,
) -> Result<()> {
    stage_settings_document_writes(documents, settings_outputs, writes, removals)?;
    let gitignore = project_root.join(".renium").join(".gitignore");
    if !gitignore.exists() {
        writes.insert(gitignore, RENIUM_DIR_GITIGNORE.as_bytes().to_vec());
    }
    writes.insert(link_lock_path(project_root), serialize_link_lock(lock)?);
    removals.retain(|path| !writes.keys().any(|write| path_key(write) == path_key(path)));
    removals.sort_by_key(|path| path_key(path));
    removals.dedup_by(|left, right| path_key(left) == path_key(right));
    apply_file_mutations(writes, removals)?;
    prune_removed_source_dirs(src_root, removals);
    Ok(())
}

pub(crate) fn sync_wally_packages(args: SyncWallyPackagesArgs) -> Result<()> {
    let pretty = args.pretty;
    let result = sync_wally_packages_result(args)?;
    print_json_output(&result, pretty)
}

struct WallySyncReport {
    project_root: PathBuf,
    manifest: PathBuf,
    realm_results: Vec<Value>,
    changed_paths: Vec<String>,
    target_settings_ids: Vec<String>,
    removed_targets: Vec<Value>,
    applied: usize,
    skipped: usize,
    wally_result: Value,
}

impl WallySyncReport {
    fn into_value(self, details: bool) -> Result<Value> {
        let primary_fields = self
            .realm_results
            .iter()
            .find(|value| value.get("skipped").and_then(Value::as_bool) == Some(false))
            .or_else(|| self.realm_results.first())
            .map(|primary| {
                ["service", "targetName", "settingsFile"]
                    .into_iter()
                    .filter_map(|key| {
                        primary
                            .get(key)
                            .filter(|value| !value.is_null())
                            .map(|value| (key.to_string(), value.clone()))
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let compact_realms = self
            .realm_results
            .iter()
            .map(|realm| {
                let mut compact = json!({
                    "realm": realm.get("realm"),
                    "service": realm.get("service"),
                    "targetName": realm.get("targetName"),
                    "skipped": realm.get("skipped"),
                });
                for key in ["removed", "mapped"] {
                    if let Some(value) = realm.get(key) {
                        compact[key] = value.clone();
                    }
                }
                compact
            })
            .collect::<Vec<_>>();
        let mut result = json!({
            "ok": true,
            "projectRoot": self.project_root,
            "manifest": self.manifest,
            "appliedRealms": self.applied,
            "skippedRealms": self.skipped,
            "processedPathCount": self.changed_paths.len(),
            "importedInstanceCount": self.target_settings_ids.len(),
            "removedTargetCount": self.removed_targets.len(),
            "realms": compact_realms,
            "wallyInstall": self.wally_result,
        });
        if !details {
            return Ok(result);
        }
        let object = result
            .as_object_mut()
            .context("Wally result was not an object")?;
        object.extend(primary_fields);
        object.insert("changedPaths".to_string(), json!(self.changed_paths));
        object.insert(
            "targetSettingsIds".to_string(),
            json!(self.target_settings_ids),
        );
        object.insert("removedTargets".to_string(), json!(self.removed_targets));
        object.insert("realms".to_string(), json!(self.realm_results));
        Ok(result)
    }
}

/// Stops a sync before the install when a folder or instance it would replace
/// holds something Wally did not put there.
fn refuse_to_lose_own_instances<'a>(
    emptied: impl Iterator<Item = &'a WallyRealm>,
    realms: &[WallyRealm],
    storages: &HashMap<&'static str, LinkTargetStorage>,
    documents: &HashMap<PathBuf, SettingsBytecode>,
    naming: &config::ProjectScriptNaming,
) -> Result<()> {
    for realm in emptied {
        refuse_to_empty_mapped_folder(realm, naming)?;
    }
    for realm in realms
        .iter()
        .filter(|realm| realm.required || realm.packages_dir.is_dir())
    {
        if let Some(storage) = storages.get(realm.realm)
            && let Some(document) = storage
                .settings_file
                .as_ref()
                .and_then(|file| documents.get(file))
        {
            refuse_to_replace_own_instances(document, realm, storage)?;
        }
    }
    Ok(())
}

pub(crate) fn sync_wally_packages_result(mut args: SyncWallyPackagesArgs) -> Result<Value> {
    apply_configured_project_layout(&mut args.project.project_root, &mut args.project.src_root)?;
    let project_root = resolve_existing_project_root(&args.project.project_root)?;
    let src_root = absolutize_under(&project_root, &args.project.src_root);
    let manifest = absolutize_under(&project_root, &args.manifest);
    if !manifest.exists() {
        bail!(
            "No Wally manifest found at {}. Create wally.toml first, then run this command again.",
            manifest.display()
        );
    }

    let initial_lock = read_link_lock(&project_root)?;
    let realms = build_wally_realms(&project_root, &args, &initial_lock)?;
    if realms.is_empty() {
        bail!("No Wally realms selected. Use --realms shared,server,dev.");
    }
    validate_wally_target_overlaps(&project_root, &realms)?;
    let (mapped, realms): (Vec<_>, Vec<_>) = realms.into_iter().partition(|realm| realm.mapped);
    let realm_storages =
        resolve_wally_realm_storages(&project_root, &src_root, &realms, &initial_lock)?;
    let settings_files = collect_project_settings_files(
        &src_root,
        realm_storages
            .values()
            .filter_map(|storage| storage.settings_file.clone()),
    )?;
    let guards = acquire_settings_file_locks(settings_files.iter().map(PathBuf::as_path))?;
    let existing_settings_files = settings_files
        .iter()
        .filter(|path| path.is_file())
        .cloned()
        .collect::<Vec<_>>();
    let (mut documents, mut settings_outputs) = load_settings_documents(&existing_settings_files)?;
    for realm in &realms {
        if let Some(storage) = realm_storages.get(realm.realm) {
            ensure_settings_document(
                &mut documents,
                &mut settings_outputs,
                storage,
                &realm.service,
            );
        }
    }

    let naming = link_project_naming(&project_root)?;
    let emptied = mapped.iter().filter(|_| !args.skip_install);
    refuse_to_lose_own_instances(emptied, &realms, &realm_storages, &documents, &naming)?;

    let initial_lock_hash = wally_inputs_hash(&project_root, &manifest)?;
    let (all_realms_fresh, initial_realm_fresh) = initial_wally_realm_freshness(
        args.force,
        &realms,
        &realm_storages,
        &documents,
        &initial_lock,
        &initial_lock_hash,
    )?;
    let mapped_is_fresh = |realm: &WallyRealm, hash: &str| {
        !args.force
            && realm.packages_dir.is_dir()
            && initial_lock
                .entries
                .get(&mapped_realm_lock_key(realm))
                .is_some_and(|entry| entry.resolved_ref.as_deref() == Some(hash))
    };
    let wally_result = run_wally_install(
        args.skip_install,
        all_realms_fresh
            && mapped
                .iter()
                .all(|realm| mapped_is_fresh(realm, &initial_lock_hash)),
        &args.wally_path,
        &project_root,
    )?;

    let lock_hash = wally_inputs_hash(&project_root, &manifest)?;
    let mut lock = read_link_lock(&project_root)?;

    let mut realm_results: Vec<Value> = Vec::new();
    let mut changed_paths: Vec<String> = Vec::new();
    let mut changed_seen: HashSet<String> = HashSet::new();
    let mut target_settings_ids: Vec<String> = Vec::new();
    let mut settings_seen: HashSet<String> = HashSet::new();
    let mut removed_targets: Vec<Value> = Vec::new();
    let mut transaction_writes = BTreeMap::new();
    let mut transaction_removals = Vec::new();
    let mut applied = 0usize;
    let mut skipped = 0usize;

    for realm in &mapped {
        let fresh = mapped_is_fresh(realm, &lock_hash);
        if fresh {
            skipped += 1;
        } else {
            applied += 1;
            record_wally_realm(&mut lock, realm, mapped_realm_lock_key(realm), &lock_hash);
        }
        realm_results.push(json!({
            "realm": realm.realm,
            "service": realm.service,
            "targetName": realm.target_name,
            "mapped": realm.packages_dir,
            "skipped": fresh,
        }));
    }
    for realm in &realms {
        let storage = realm_storages.get(realm.realm);
        let lock_key = storage.map_or_else(
            || {
                format!(
                    "wally:{}:{}/{}",
                    realm.realm, realm.service, realm.target_name
                )
            },
            |storage| wally_realm_lock_key(realm, storage),
        );
        if !realm.packages_dir.is_dir() {
            if !realm.required {
                if !lock.entries.contains_key(&lock_key) {
                    continue;
                }
                if let Some(storage) = storage
                    && let Some(settings_file) = storage.settings_file.as_ref()
                {
                    let external_references =
                        referenced_settings_ids_outside(&documents, settings_file);
                    let document = documents
                        .get_mut(settings_file)
                        .context("Wally owner settings store was not loaded")?;
                    let outcome =
                        import_wally_realm(document, realm, storage, true, &external_references)?;
                    for path in &outcome.changed_paths {
                        if changed_seen.insert(path_key(Path::new(path))) {
                            changed_paths.push(path.clone());
                        }
                    }
                    if !outcome.removed_target.is_null() {
                        removed_targets.push(outcome.removed_target.clone());
                    }
                    transaction_removals.extend(outcome.removals);
                    realm_results.push(json!({
                        "realm": realm.realm,
                        "service": outcome.service,
                        "targetName": realm.target_name,
                        "settingsFile": settings_file,
                        "settingsIds": [],
                        "sourceWrites": [],
                        "removedSettingsIds": outcome.removed_settings_ids,
                        "removedTarget": outcome.removed_target,
                        "skipped": false,
                        "removed": true,
                    }));
                } else {
                    let target_dir = storage.map_or_else(
                        || src_root.join(&realm.service).join(&realm.target_name),
                        |storage| storage.target_path.clone(),
                    );
                    if target_dir.is_dir() {
                        for entry in WalkDir::new(&target_dir).follow_links(false) {
                            let entry = entry?;
                            if entry.file_type().is_file() || entry.file_type().is_symlink() {
                                transaction_removals.push(entry.path().to_path_buf());
                            }
                        }
                    }
                    realm_results.push(json!({
                        "realm": realm.realm,
                        "service": realm.service,
                        "targetName": realm.target_name,
                        "settingsFile": Value::Null,
                        "settingsIds": [],
                        "sourceWrites": [],
                        "removedSettingsIds": [],
                        "removedTarget": Value::Null,
                        "skipped": false,
                        "removed": true,
                    }));
                }
                lock.entries.remove(&lock_key);
                applied += 1;
                continue;
            }
            if args.skip_install {
                bail!(
                    "Wally packages directory was not found at {}. Run without --skip-install so `wally install` can create it.",
                    realm.packages_dir.display()
                );
            }
            fs::create_dir_all(&realm.packages_dir)
                .with_context(|| format!("Failed to create {}", realm.packages_dir.display()))?;
        }
        let storage = storage.context("Wally realm has no writable project owner")?;
        let Some(settings_file) = storage.settings_file.as_ref() else {
            if realm.required {
                bail!(
                    "No Renium bytecode settings file found at {}. Pull from Studio once before syncing Wally packages.",
                    service_settings_path(&storage.source_root).display()
                );
            }
            continue;
        };

        let previous_hash = lock
            .entries
            .get(&lock_key)
            .and_then(|entry| entry.resolved_ref.clone());
        let realm_is_fresh = if args.force || previous_hash.as_deref() != Some(lock_hash.as_str()) {
            false
        } else if initial_lock_hash == lock_hash
            && initial_realm_fresh.get(&lock_key).copied() == Some(true)
        {
            true
        } else {
            wally_realm_is_fresh(
                documents
                    .get(settings_file)
                    .context("Wally settings store was not loaded")?,
                realm,
                storage,
            )?
        };
        if realm_is_fresh {
            skipped += 1;
            realm_results.push(json!({
                "realm": realm.realm,
                "service": realm.service,
                "targetName": realm.target_name,
                "skipped": true,
            }));
            continue;
        }

        let external_references = referenced_settings_ids_outside(&documents, settings_file);
        let document = documents
            .get_mut(settings_file)
            .context("Wally owner settings store was not loaded")?;
        let outcome = import_wally_realm(document, realm, storage, false, &external_references)?;

        applied += 1;
        for path in &outcome.changed_paths {
            if changed_seen.insert(path_key(Path::new(path))) {
                changed_paths.push(path.clone());
            }
        }
        for id in &outcome.settings_ids {
            let qualified = format!("{}/{id}", realm.service);
            if settings_seen.insert(qualified.clone()) {
                target_settings_ids.push(qualified);
            }
        }
        if !outcome.removed_target.is_null() {
            removed_targets.push(outcome.removed_target.clone());
        }
        transaction_writes.extend(outcome.writes);
        transaction_removals.extend(outcome.removals);
        record_wally_realm(&mut lock, realm, lock_key, &lock_hash);
        realm_results.push(json!({
            "realm": realm.realm,
            "service": outcome.service,
            "targetName": realm.target_name,
            "settingsFile": settings_file,
            "settingsIds": outcome.settings_ids,
            "sourceWrites": outcome.source_writes,
            "removedSettingsIds": outcome.removed_settings_ids,
            "removedTarget": outcome.removed_target,
            "skipped": false,
        }));
    }

    if applied > 0 {
        documents.retain(|file, document| file.is_file() || document.instances.len() > 1);
        commit_wally_changes(
            &project_root,
            &src_root,
            &documents,
            &settings_outputs,
            &lock,
            &mut transaction_writes,
            &mut transaction_removals,
        )?;
    }
    drop(guards);

    WallySyncReport {
        project_root,
        manifest,
        realm_results,
        changed_paths,
        target_settings_ids,
        removed_targets,
        applied,
        skipped,
        wally_result,
    }
    .into_value(args.details)
}

fn validate_wally_target_name(raw: &str, label: &str) -> Result<String> {
    let value = raw.trim();
    if value.is_empty() {
        bail!("Wally {label} cannot be empty");
    }
    validate_filesystem_instance_name(value, &format!("Wally {label}"))?;
    Ok(value.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::support::{settings_document, settings_instance, temp_dir};

    #[test]
    fn wally_freshness_checks_external_sources_and_authored_store_changes() {
        let root = temp_dir("wally-freshness");
        let src = root.join("src");
        let service_dir = src.join("ReplicatedStorage");
        fs::create_dir_all(&service_dir).unwrap();
        let mut document = settings_document(vec![
            settings_instance("root", "ReplicatedStorage", "ReplicatedStorage", None),
            settings_instance("unrelated", "Other", "Folder", Some(0)),
        ]);
        document
            .write_file(&service_settings_path(&service_dir))
            .unwrap();
        let realm = WallyRealm {
            realm: "shared",
            packages_dir: root.join("Packages"),
            service: "ReplicatedStorage".into(),
            target_name: "Packages".into(),
            required: true,
            mapped: false,
        };
        fs::create_dir_all(&realm.packages_dir).unwrap();
        let linked = r#"return require(script.Parent._Index["a_lib@1.0.0"]["lib"])"#;
        fs::write(realm.packages_dir.join("Lib.luau"), linked).unwrap();
        let storage =
            resolve_link_target_storage(&root, &src, &wally_realm_target(&realm), true, true)
                .unwrap();
        let outcome =
            import_wally_realm(&mut document, &realm, &storage, false, &HashSet::new()).unwrap();
        apply_file_mutations(&outcome.writes, &outcome.removals).unwrap();
        document = decode_settings_bytecode(&encode_settings_bytecode(&document).unwrap()).unwrap();
        assert!(wally_realm_is_fresh(&document, &realm, &storage).unwrap());
        let mirror = service_dir.join("Packages/Lib.luau");
        fs::write(&mirror, "return 2").unwrap();
        assert!(!wally_realm_is_fresh(&document, &realm, &storage).unwrap());
        fs::write(&mirror, linked).unwrap();
        document
            .instances
            .iter_mut()
            .find(|instance| instance.name == "Lib")
            .unwrap()
            .attributes
            .insert("Authored".into(), json!(false));
        assert!(!wally_realm_is_fresh(&document, &realm, &storage).unwrap());
        let install = run_wally_install(false, false, "no-such-wally", &root);
        assert!(install.unwrap_err().is::<WallyMissing>());

        let package = realm.packages_dir.join("_Index/a_lib@1.0.0/lib");
        fs::create_dir_all(package.join("src")).unwrap();
        fs::write(
            package.join("default.project.json"),
            r#"{"name": "lib", "tree": {"$path": "src"}}"#,
        )
        .unwrap();
        fs::write(package.join("src/init.lua"), "return 3").unwrap();
        fs::write(package.join("runTests.server.lua"), "").unwrap();
        fs::write(&mirror, linked.replace("1.0.0", "0.9.0")).unwrap();
        fs::write(service_dir.join("Packages/Own.luau"), "return 4").unwrap();
        let import = |document: &mut SettingsBytecode| {
            import_wally_realm(document, &realm, &storage, false, &HashSet::new())
        };
        let refused = import(&mut document.clone()).err().unwrap().to_string();
        assert!(
            refused.starts_with(
                "ReplicatedStorage.Packages holds instances Wally did not put there: Own. Import the packages under another name with `rbx wally --target-name WallyPackages`"
            ),
            "{refused}"
        );
        fs::remove_file(service_dir.join("Packages/Own.luau")).unwrap();
        let without_packages = WallyRealm {
            packages_dir: temp_dir("wally-no-packages"),
            service: realm.service.clone(),
            target_name: realm.target_name.clone(),
            ..realm
        };
        fs::create_dir_all(&without_packages.packages_dir).unwrap();
        let outcome = import_wally_realm(
            &mut document.clone(),
            &without_packages,
            &storage,
            false,
            &HashSet::new(),
        );
        assert!(outcome.unwrap().writes.is_empty());
        let mut document = document.clone();
        assert!(!wally_realm_is_fresh(&document, &without_packages, &storage).unwrap());
        fs::remove_dir_all(without_packages.packages_dir).unwrap();
        let outcome = import(&mut document).unwrap();
        let writes = outcome.writes.into_keys().collect::<Vec<_>>();
        assert_eq!(
            writes,
            [
                service_dir.join("Packages/Lib.luau"),
                service_dir.join("Packages/_Index/a_lib@1.0.0/lib/init.lua"),
            ]
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_wally_target_is_the_one_named_mapped_or_synced_last() {
        let root = temp_dir("wally-target");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("renium.project.jsonc"),
            r#"{"schemaVersion":1,"tree":{"ServerScriptService":{"Server":{"Packages":{"$path":"ServerPackages"}}}}}"#,
        )
        .unwrap();
        let mut lock = LinkLock::default();
        lock.entries
            .entry("wally:shared:ReplicatedStorage/WallyPackages@sourceRoot:x".into())
            .or_default();
        let targets = |options: &[&str]| {
            let line = [&["rbx", "wally"], options].concat();
            let Ok(crate::cli::Cli {
                command: crate::cli::Commands::SyncWallyPackages(args),
                ..
            }) = <crate::cli::Cli as clap::Parser>::try_parse_from(line)
            else {
                panic!("{options:?} is not a wally command");
            };
            build_wally_realms(&root, &args, &lock)
                .unwrap()
                .into_iter()
                .map(|realm| format!("{}.{} {}", realm.service, realm.target_name, realm.mapped))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            targets(&[]),
            [
                "ReplicatedStorage.WallyPackages false",
                "ServerScriptService.Server.Packages true",
                "ReplicatedStorage.DevPackages false",
            ]
        );
        assert_eq!(
            targets(&["--target-name", "Libs", "--server-target-name", "Libs"]),
            [
                "ReplicatedStorage.Libs false",
                "ServerStorage.Libs false",
                "ReplicatedStorage.DevPackages false",
            ]
        );
        fs::remove_dir_all(root).unwrap();
    }
}
