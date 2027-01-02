use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use serde_json::{Map, Value, json};
use walkdir::WalkDir;

use crate::app::output::print_json_output;
use crate::bytecode::edit::{collect_settings_subtree_preorder, prune_removed_source_dirs};
use crate::bytecode::{acquire_settings_file_locks, apply_file_mutations};
use crate::cli::SyncWallyPackagesArgs;
use crate::editor::paths::{build_editor_instance_paths, infer_source_script};
use crate::editor::sync::is_lua_source_class;
use crate::project::config;
use crate::project::layout::apply_configured_project_layout;
use crate::rbx::encode::settings_root_indices;
use crate::settings::bytecode::{
    SettingsBytecode, decode_settings_bytecode, encode_settings_bytecode,
};
use crate::settings::instance as instance_api;
use crate::settings::tree::settings_children_by_parent;
use crate::system::files::{
    absolutize_under, atomic_write_file, ensure_existing_ancestor_inside, fnv1a_hex,
    is_service_settings_file_name, path_key, read_file_if_present, resolve_existing_project_root,
    service_settings_path, validate_filesystem_instance_name,
};
use crate::system::tools::{fetched_program, run_checked_external_tool};

use super::{
    LinkLock, LinkTargetRef, LinkTargetStorage, PackageMaterialization, RENIUM_DIR_GITIGNORE,
    collect_project_settings_files, ensure_settings_document, link_lock_path, link_manifest_path,
    link_project_naming, link_script_file_names, link_target_document_selector_parts,
    link_target_ordinals, link_target_ref_key, link_target_segments, load_settings_documents,
    materialize_package_target, package_document_fingerprint, package_target_fingerprint,
    prepare_package_replacement, read_link_lock, read_link_manifest,
    referenced_settings_ids_outside, resolve_editor_instance_by_path_ordinals,
    resolve_link_target_storage, selector_starts_with, serialize_link_lock,
    stage_settings_document_writes,
};

struct WallyRealm {
    realm: &'static str,
    packages_dir: PathBuf,
    service: String,
    target_name: String,
    required: bool,
    /// The project maps the packages folder itself, so nothing is imported.
    mapped: bool,
    /// The target of the last sync, whose packages go elsewhere now.
    left: bool,
}

impl WallyRealm {
    fn is_installed(&self) -> bool {
        !self.left && self.packages_dir.is_dir()
    }

    /// Which of the storages is its own.
    fn key(&self) -> (&'static str, bool) {
        (self.realm, self.left)
    }

    fn target_label(&self) -> String {
        format!("{}.{}", self.service, self.target_name)
    }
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

/// The target of the last sync of a realm, and whether it was imported there.
fn recorded_wally_target<'a>(lock: &'a LinkLock, realm: &str) -> Option<(&'a str, &'a str, bool)> {
    lock.entries.keys().find_map(|key| {
        let (target, owner) = key
            .strip_prefix("wally:")?
            .strip_prefix(realm)?
            .strip_prefix(':')?
            .split_once('@')?;
        let (service, name) = target.split_once('/')?;
        Some((service, name, owner != "mapped"))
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
        let recorded = recorded_wally_target(lock, realm);
        let (recorded_service, recorded_name, _) =
            recorded.unwrap_or((defaults.default_service, defaults.default_name, false));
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
        if let Some((old_service, old_name, true)) = recorded
            && (old_service, old_name) != (&*service, &*target_name)
        {
            realms.push(WallyRealm {
                realm,
                packages_dir: packages_dir.clone(),
                service: old_service.to_string(),
                target_name: old_name.to_string(),
                required: false,
                mapped: false,
                left: true,
            });
        }
        realms.push(WallyRealm {
            realm,
            packages_dir,
            service,
            target_name,
            required: realm == "shared",
            mapped: is_mapped,
            left: false,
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
    changed_paths: Vec<String>,
    writes: BTreeMap<PathBuf, Vec<u8>>,
    removals: Vec<PathBuf>,
    packages_before: BTreeSet<String>,
    packages_now: BTreeSet<String>,
}

/// The packages of a realm as Rojo makes instances of their folder, so with
/// the data modules, models and properties beside the scripts.
struct RealmPackages {
    instances: SettingsBytecode,
    scripts: BTreeMap<PathBuf, Vec<u8>>,
    /// The digest of the folder they were read from.
    digest: Option<String>,
}

/// The scripts that have children, by their names from the root's children on. A
/// pull and a push give only these a folder of their own.
fn scripts_with_children(document: &SettingsBytecode) -> HashSet<PathBuf> {
    let children = settings_children_by_parent(document);
    let mut parents = HashSet::new();
    let mut rows = settings_root_indices(document)
        .into_iter()
        .map(|root| (root, PathBuf::new()))
        .collect::<Vec<_>>();
    while let Some((row, path)) = rows.pop() {
        for child in &children[row] {
            rows.push((*child, path.join(&document.instances[*child].name)));
        }
        if !children[row].is_empty() && is_lua_source_class(&document.instances[row].class_name) {
            parents.insert(path);
        }
    }
    parents
}

fn read_packages(
    project_root: &Path,
    realm: &WallyRealm,
    storage: &LinkTargetStorage,
) -> Result<RealmPackages> {
    let (service, name) = (&realm.service, &realm.target_name);
    let packages = &realm.packages_dir;
    let (folder, digest) = std::thread::scope(|scope| {
        let digest = scope.spawn(|| digest_of_folder(packages, None));
        let folder = config::read_folder(project_root, packages, service, name);
        (folder, digest.join())
    });
    let (folder, digest) = (
        folder?,
        digest.map_err(|_| anyhow::anyhow!("Reading {} failed", packages.display()))??,
    );
    let mut instances = decode_settings_bytecode(&encode_settings_bytecode(&folder.instances)?)?;
    // Only Studio makes a PackageLink, so a push with one would be refused.
    let links = (0..instances.instances.len())
        .filter(|index| instances.instances[*index].class_name == "PackageLink")
        .collect::<Vec<_>>();
    if !links.is_empty() {
        instance_api::remove_instances_at_indices(&mut instances, &links, true)?;
    }
    let parents = scripts_with_children(&instances);
    // Two scripts of one name keep the forms they have, or one would be lost.
    let mut at = HashMap::<_, usize>::new();
    for script in &folder.scripts {
        *at.entry(script.instance()).or_default() += 1;
    }
    let scripts = folder.scripts.par_iter().map(|script| {
        let file_name = script.place.file_name().unwrap_or_default();
        let (init_name, suffix) = link_script_file_names(
            &storage.naming,
            script.class_name,
            script.run_context.as_deref(),
            &file_name.to_string_lossy(),
        )
        .with_context(|| format!("Unsupported script {}", script.place.display()))?;
        let own = script.instance();
        let in_folder = match own.file_name() {
            Some(_) if !storage.naming.keeps_folders && at[&own] == 1 => parents.contains(&own),
            _ => script.leaf_name.is_none(),
        };
        let place = match own.file_name() {
            Some(name) if !in_folder => {
                own.with_file_name(format!("{}{suffix}", name.to_string_lossy()))
            }
            _ => own.join(init_name),
        };
        let mirror = storage.target_path.join(place);
        let content = fs::read(&script.file)
            .with_context(|| format!("Failed to read {}", script.place.display()))?;
        Ok((mirror, content))
    });
    Ok(RealmPackages {
        scripts: scripts.collect::<Result<_>>()?,
        instances,
        digest,
    })
}

/// Puts `packages` in the place of what the realm's target holds, or removes
/// the target where there are none.
fn import_wally_realm(
    document: &mut SettingsBytecode,
    realm: &WallyRealm,
    storage: &LinkTargetStorage,
    packages: Option<RealmPackages>,
    external_references: &HashSet<String>,
) -> Result<WallyRealmOutcome> {
    refuse_to_replace_own_instances(document, realm, storage)?;
    let target = wally_realm_target(realm);
    let (service, target_segments, target_ordinals) = link_target_document_selector_parts(
        &target.service,
        &link_target_segments(&target),
        &link_target_ordinals(&target),
        storage,
        document,
    )?;
    let mut removed_target = Value::Null;
    let mut before = Vec::new();
    let mut packages_before = BTreeSet::new();
    if let Some(existing_index) = resolve_editor_instance_by_path_ordinals(
        document,
        &service,
        &target_segments,
        &target_ordinals,
    ) {
        let existing = &document.instances[existing_index];
        if existing.class_name != "Folder" {
            bail!(
                "Refusing to replace {service}.{} because the existing instance is a {}, not a Folder.",
                realm.target_name,
                existing.class_name
            );
        }
        let children_by_parent = settings_children_by_parent(document);
        collect_settings_subtree_preorder(&children_by_parent, existing_index, &mut before);
        packages_before = packages_in(document, existing_index);
        if target_segments.is_empty() {
            before.remove(0);
        } else {
            let paths = build_editor_instance_paths(document, &service);
            let path = paths.get(existing_index).and_then(Option::as_ref);
            removed_target = path.map_or(Value::Null, |path| {
                json!({
                    "settingsId": existing.settings_id,
                    "className": existing.class_name,
                    "pathSegments": path.path_segments,
                    "pathOrdinals": path.path_ordinals,
                })
            });
        }
    }
    let removed_settings_ids = before
        .iter()
        .map(|index| document.instances[*index].settings_id.clone())
        .collect();

    let package_source_dir = &storage.target_path;
    let mut removals = Vec::new();
    if package_source_dir.is_dir() {
        ensure_existing_ancestor_inside(
            &storage.source_root,
            package_source_dir,
            "Wally package source directory",
        )?;
        for entry in WalkDir::new(package_source_dir).follow_links(false) {
            let entry = entry?;
            if entry.file_type().is_file() || entry.file_type().is_symlink() {
                removals.push(entry.path().to_path_buf());
            }
        }
    } else if fs::symlink_metadata(package_source_dir).is_ok() {
        bail!(
            "Refusing to replace Wally package source path because it is not a directory: {}",
            package_source_dir.display()
        );
    }

    let Some(packages) = packages else {
        prepare_package_replacement(
            document,
            &before,
            &HashMap::new(),
            external_references,
            "Wally",
        )?;
        instance_api::remove_instances_at_indices(document, &before, true)?;
        return Ok(WallyRealmOutcome {
            service: realm.service.clone(),
            removed_target,
            removed_settings_ids,
            settings_ids: Vec::new(),
            changed_paths: file_names(removals.iter()),
            writes: BTreeMap::new(),
            removals,
            packages_before,
            packages_now: BTreeSet::new(),
        });
    };
    let materialized = materialize_package_target(
        document,
        PackageMaterialization {
            service_dir: &storage.source_root,
            service: &service,
            target_segments: &target_segments,
            target_ordinals: &target_ordinals,
            package: &packages.instances,
            label: "Wally",
            filesystem_target: false,
            plans_removals: false,
            external_references,
            displace_into: None,
        },
    )?;
    Ok(WallyRealmOutcome {
        service: realm.service.clone(),
        removed_target,
        removed_settings_ids,
        settings_ids: materialized.settings_ids,
        changed_paths: file_names(packages.scripts.keys()),
        writes: packages.scripts,
        removals,
        packages_before,
        packages_now: packages_in(&packages.instances, 0),
    })
}

/// The packages below the instance Wally filled, as `scope_name@version`.
fn packages_in(document: &SettingsBytecode, root: usize) -> BTreeSet<String> {
    let children = settings_children_by_parent(document);
    let named = |index: &&usize| document.instances[**index].name == "_Index";
    let index = children[root].iter().find(named);
    let packages = index.into_iter().flat_map(|index| &children[*index]);
    packages
        .map(|package| document.instances[*package].name.clone())
        .collect()
}

/// The packages in a folder Wally filled, as `scope_name@version`.
fn packages_on_disk(folder: &Path) -> BTreeSet<String> {
    let entries = fs::read_dir(folder.join("_Index"));
    let names = entries.into_iter().flatten().flatten();
    names
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect()
}

/// Which packages came, changed their version or went.
#[derive(Default)]
struct PackageChanges {
    before: BTreeSet<String>,
    now: BTreeSet<String>,
}

impl PackageChanges {
    fn told(&self, details: bool) -> Map<String, Value> {
        let split = |package: &String| {
            let (name, version) = package.split_once('@').unwrap_or((package, ""));
            (name.replacen('_', "/", 1), version.to_string())
        };
        let mut gone = self
            .before
            .difference(&self.now)
            .map(split)
            .collect::<Vec<_>>();
        let (mut added, mut updated) = (Vec::new(), Vec::new());
        for (name, version) in self.now.difference(&self.before).map(split) {
            match gone.iter().position(|(old, _)| *old == name) {
                Some(old) => updated.push(format!("{name} {} -> {version}", gone.remove(old).1)),
                None => added.push(format!("{name} {version}")),
            }
        }
        let removed = gone
            .into_iter()
            .map(|(name, version)| format!("{name} {version}"))
            .collect();
        [("added", added), ("updated", updated), ("removed", removed)]
            .into_iter()
            .filter(|(_, packages): &(_, Vec<String>)| !packages.is_empty())
            .map(|(kind, packages)| {
                let shown = match details {
                    true => json!(packages),
                    false => json!(shown_names(&packages)),
                };
                (kind.to_string(), shown)
            })
            .collect()
    }
}

fn file_names<'a>(paths: impl Iterator<Item = &'a PathBuf>) -> Vec<String> {
    paths
        .map(|path| path.to_string_lossy().into_owned())
        .collect()
}

/// Whether the project holds `packages` as they are.
fn wally_realm_is_fresh(
    document: &SettingsBytecode,
    realm: &WallyRealm,
    storage: &LinkTargetStorage,
    packages: &RealmPackages,
) -> Result<bool> {
    let mut held = 0;
    let settings = storage.settings_file.as_deref().map(path_key);
    let folder = &storage.target_path;
    for entry in (folder.is_dir().then(|| WalkDir::new(folder)).into_iter()).flatten() {
        let entry = entry?;
        if entry.file_type().is_dir() || settings.as_ref() == Some(&path_key(entry.path())) {
            continue;
        }
        let expected = packages.scripts.get(entry.path());
        if entry.file_type().is_symlink() || expected != Some(&fs::read(entry.path())?) {
            return Ok(false);
        }
        held += 1;
    }
    if held != packages.scripts.len() {
        return Ok(false);
    }
    let target = wally_realm_target(realm);
    let (service, segments, ordinals) = link_target_document_selector_parts(
        &target.service,
        &link_target_segments(&target),
        &link_target_ordinals(&target),
        storage,
        document,
    )?;
    let current = package_target_fingerprint(document, &service, &segments, &ordinals)?;
    Ok(current == Some(package_document_fingerprint(&packages.instances)?))
}

/// What an import read and what it left in the project, by which the next run
/// knows both again without making the instances anew.
type RealmState = BTreeMap<String, String>;

/// The digest of files, each with the one of its content.
fn digest_of(mut files: Vec<(String, String)>) -> String {
    files.sort_unstable_by(|left, right| left.0.cmp(&right.0));
    let lines = files
        .iter()
        .map(|(path, digest)| format!("{path}\0{digest}\n"));
    let lines = lines.collect::<String>();
    fnv1a_hex(lines.as_bytes())
}

fn relative_text(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// The digest of the files in a folder; none where one is a link.
fn digest_of_folder(folder: &Path, passed: Option<&Path>) -> Result<Option<String>> {
    let passed = passed.map(path_key);
    let mut files = Vec::new();
    for entry in (folder.is_dir().then(|| WalkDir::new(folder)).into_iter()).flatten() {
        let entry = entry?;
        if entry.file_type().is_symlink() {
            return Ok(None);
        }
        if entry.file_type().is_file() && passed.as_ref() != Some(&path_key(entry.path())) {
            files.push(entry.into_path());
        }
    }
    let read = files.into_par_iter().map(|file| {
        let bytes =
            fs::read(&file).with_context(|| format!("Failed to read {}", file.display()))?;
        Ok((relative_text(file.strip_prefix(folder)?), fnv1a_hex(&bytes)))
    });
    Ok(Some(digest_of(read.collect::<Result<_>>()?)))
}

fn realm_state(
    storage: &LinkTargetStorage,
    (packages, scripts, instances): (Option<String>, Option<String>, Option<String>),
) -> Result<RealmState> {
    let (Some(packages), Some(scripts), Some(instances)) = (packages, scripts, instances) else {
        return Ok(RealmState::new());
    };
    // Another version may read more of a package.
    let reader = format!(
        "{} {}",
        env!("CARGO_PKG_VERSION"),
        serde_json::to_string(&storage.naming)?
    );
    Ok(RealmState::from([
        ("reader".to_string(), fnv1a_hex(reader.as_bytes())),
        ("packages".to_string(), packages),
        ("scripts".to_string(), scripts),
        ("instances".to_string(), instances),
    ]))
}

/// The state that importing `packages` leads to.
fn state_after(storage: &LinkTargetStorage, packages: &RealmPackages) -> Result<RealmState> {
    let scripts = packages.scripts.par_iter().map(|(path, bytes)| {
        let below = path.strip_prefix(&storage.target_path)?;
        Ok((relative_text(below), fnv1a_hex(bytes)))
    });
    let scripts = digest_of(scripts.collect::<Result<_>>()?);
    let instances = package_document_fingerprint(&packages.instances)?;
    realm_state(
        storage,
        (packages.digest.clone(), Some(scripts), Some(instances)),
    )
}

fn state_now(
    document: &SettingsBytecode,
    realm: &WallyRealm,
    storage: &LinkTargetStorage,
) -> Result<RealmState> {
    let target = wally_realm_target(realm);
    let (service, segments, ordinals) = link_target_document_selector_parts(
        &target.service,
        &link_target_segments(&target),
        &link_target_ordinals(&target),
        storage,
        document,
    )?;
    let instances = package_target_fingerprint(document, &service, &segments, &ordinals)?;
    let scripts = digest_of_folder(&storage.target_path, storage.settings_file.as_deref())?;
    let packages = digest_of_folder(&realm.packages_dir, None)?;
    realm_state(storage, (packages, scripts, instances))
}

fn resolve_wally_realm_storages(
    project_root: &Path,
    src_root: &Path,
    realms: &[WallyRealm],
    lock: &LinkLock,
) -> Result<HashMap<(&'static str, bool), LinkTargetStorage>> {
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
                storages.insert(realm.key(), storage);
            }
            Err(_)
                if !realm.required
                    && !realm.is_installed()
                    && !lock_has_wally_realm(lock, realm) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(storages)
}

/// Which realms hold what their packages make, all of them or by their keys in
/// the lock, and the states of those that the lock did not know by it.
#[derive(Default)]
struct RealmFreshness {
    all: bool,
    realms: HashMap<String, bool>,
    learned: HashMap<String, RealmState>,
}

impl RealmFreshness {
    /// Has the lock know what it did not, where no import writes it.
    fn keep_learned(self, mut lock: LinkLock, project_root: &Path) -> Result<()> {
        if self.learned.is_empty() {
            return Ok(());
        }
        for (key, state) in self.learned {
            lock.entries.entry(key).or_default().files = state;
        }
        atomic_write_file(&link_lock_path(project_root), &serialize_link_lock(&lock)?)
    }
}

fn initial_wally_realm_freshness(
    project_root: &Path,
    force: bool,
    realms: &[WallyRealm],
    storages: &HashMap<(&'static str, bool), LinkTargetStorage>,
    documents: &HashMap<PathBuf, SettingsBytecode>,
    lock: &LinkLock,
    input_hash: &str,
) -> Result<RealmFreshness> {
    let mut freshness = RealmFreshness::default();
    if force {
        return Ok(freshness);
    }
    for realm in realms {
        let Some(storage) = storages.get(&realm.key()) else {
            continue;
        };
        let lock_key = wally_realm_lock_key(realm, storage);
        let settings_file = match (realm.is_installed(), storage.settings_file.as_ref()) {
            (true, Some(settings_file)) => settings_file,
            _ if realm.required || lock.entries.contains_key(&lock_key) => {
                freshness.realms.insert(lock_key, false);
                return Ok(freshness);
            }
            _ => continue,
        };
        let document = documents
            .get(settings_file)
            .context("Wally settings store was not loaded")?;
        let previous = lock.entries.get(&lock_key);
        let previous = previous.filter(|entry| entry.resolved_ref.as_deref() == Some(input_hash));
        let fresh = match previous {
            None => false,
            Some(entry) => {
                let state = state_now(document, realm, storage)?;
                let is_known = !state.is_empty() && entry.files == state;
                let fresh = is_known
                    || wally_realm_is_fresh(
                        document,
                        realm,
                        storage,
                        &read_packages(project_root, realm, storage)?,
                    )?;
                if fresh && !is_known && !state.is_empty() {
                    freshness.learned.insert(lock_key.clone(), state);
                }
                fresh
            }
        };
        freshness.realms.insert(lock_key, fresh);
        if !fresh {
            return Ok(freshness);
        }
    }
    freshness.all = true;
    Ok(freshness)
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
    args: &SyncWallyPackagesArgs,
    all_realms_fresh: bool,
    project_root: &Path,
) -> Result<Value> {
    let wally_path = &args.wally_path;
    if args.skip_install {
        return Ok(json!({
            "skipped": true,
            "command": wally_path,
            "args": ["install"],
        }));
    }
    if let Some(names) = &args.update {
        let held = unlock_versions(project_root, names)?;
        let installed = install_packages(wally_path, project_root);
        if let (Err(_), Some(versions)) = (&installed, held) {
            atomic_write_file(&project_root.join("wally.lock"), &versions)?;
        }
        return installed;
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
    let run =
        |wally: &str| run_checked_external_tool("wally install", wally, &["install"], project_root);
    // All projects share one package index, and Wally fails while another
    // install has it.
    let started = Instant::now();
    let install = |wally: &str| {
        loop {
            match run(wally) {
                Err(error)
                    if started.elapsed() < Duration::from_secs(20)
                        && format!("{error:#}").contains("index is locked") =>
                {
                    std::thread::sleep(Duration::from_millis(300));
                }
                result => return result,
            }
        }
    };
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

/// Has the next install take the newest versions that wally.toml allows of the
/// packages with these names, or of all. Returns wally.lock as it was.
fn unlock_versions(project_root: &Path, names: &[String]) -> Result<Option<Vec<u8>>> {
    let path = project_root.join("wally.lock");
    let Some(held) = read_file_if_present(&path)? else {
        return Ok(None);
    };
    if names.is_empty() {
        fs::remove_file(&path)?;
        return Ok(Some(held));
    }
    let mut lock: toml::Table = std::str::from_utf8(&held)?
        .parse()
        .with_context(|| format!("Invalid {}", path.display()))?;
    let packages = lock.get_mut("package").and_then(toml::Value::as_array_mut);
    let mut unlocked = HashSet::new();
    if let Some(packages) = packages {
        packages.retain(|package| {
            let name = package.get("name").and_then(toml::Value::as_str);
            let named = name.and_then(|name| {
                names.iter().find(|wanted| {
                    let short = name.rsplit('/').next();
                    wanted.eq_ignore_ascii_case(name)
                        || short.is_some_and(|short| wanted.eq_ignore_ascii_case(short))
                })
            });
            unlocked.extend(named);
            named.is_none()
        });
    }
    if let Some(unknown) = names.iter().find(|name| !unlocked.contains(name)) {
        bail!(
            "The project has no package {unknown}. Name it as in wally.lock, such as sleitnick/signal, or name none to update all"
        );
    }
    atomic_write_file(&path, toml::to_string(&lock)?.as_bytes())?;
    Ok(Some(held))
}

/// Packages of one realm find those of another by the place wally.toml names.
fn misplaced_packages(
    manifest: &Path,
    realms: &[WallyRealm],
    scripts: &BTreeMap<PathBuf, Vec<u8>>,
) -> Result<Option<String>> {
    let manifest: toml::Table = match fs::read_to_string(manifest)?.parse() {
        Ok(manifest) => manifest,
        Err(_) => return Ok(None),
    };
    for realm in realms.iter().filter(|realm| realm.is_installed()) {
        let key = format!("{}-packages", realm.realm);
        let named = manifest.get("place").and_then(|place| place.get(&key));
        let target = format!("game.{}", realm.target_label());
        let Some(named) = named
            .and_then(toml::Value::as_str)
            .filter(|named| *named != target)
        else {
            continue;
        };
        let asks = format!("{named}._Index");
        let is_asked = |script: &Vec<u8>| String::from_utf8_lossy(script).contains(&asks);
        if scripts.values().any(is_asked) {
            return Ok(Some(format!(
                "Some packages look for others in {named}, and these are in {target}. Write `{key} = \"{target}\"` under [place] in wally.toml and run `rbx wally` again"
            )));
        }
    }
    Ok(None)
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
    let written = writes.keys().map(|path| path_key(path));
    let written = written.collect::<HashSet<_>>();
    removals.retain(|path| !written.contains(&path_key(path)));
    removals.sort_by_cached_key(|path| path_key(path));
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
    packages: PackageChanges,
    warning: Option<String>,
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
        let is_removed = |realm: &&Value| realm.get("removed").is_some();
        let removed = self.realm_results.iter().filter(is_removed).count();
        let mut result = json!({
            "ok": true,
            "projectRoot": self.project_root,
            "manifest": self.manifest,
            "appliedRealms": self.applied,
            "skippedRealms": self.skipped,
            "processedPathCount": self.changed_paths.len(),
            "importedInstanceCount": self.target_settings_ids.len(),
            "removedTargetCount": removed,
            "realms": compact_realms,
            "wallyInstall": self.wally_result,
        });
        let object = result
            .as_object_mut()
            .context("Wally result was not an object")?;
        object.extend(self.packages.told(details));
        if let Some(warning) = self.warning {
            object.insert("warning".to_string(), json!(warning));
        }
        if !details {
            return Ok(result);
        }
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
    storages: &HashMap<(&'static str, bool), LinkTargetStorage>,
    documents: &HashMap<PathBuf, SettingsBytecode>,
    naming: &config::ProjectScriptNaming,
) -> Result<()> {
    for realm in emptied {
        refuse_to_empty_mapped_folder(realm, naming)?;
    }
    for realm in realms
        .iter()
        .filter(|realm| realm.required || realm.is_installed())
    {
        if let Some(storage) = storages.get(&realm.key())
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
        if let Some(storage) = realm_storages.get(&realm.key()) {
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
    let initially = initial_wally_realm_freshness(
        &project_root,
        args.force,
        &realms,
        &realm_storages,
        &documents,
        &initial_lock,
        &initial_lock_hash,
    )?;
    let mapped_is_fresh = |realm: &WallyRealm, hash: &str| {
        !args.force
            && realm.is_installed()
            && initial_lock
                .entries
                .get(&mapped_realm_lock_key(realm))
                .is_some_and(|entry| entry.resolved_ref.as_deref() == Some(hash))
    };
    let on_disk = |realm: &WallyRealm| packages_on_disk(&realm.packages_dir);
    let mut packages = PackageChanges {
        before: mapped.iter().flat_map(on_disk).collect(),
        now: BTreeSet::new(),
    };
    let all_fresh = initially.all
        && mapped
            .iter()
            .all(|realm| mapped_is_fresh(realm, &initial_lock_hash));
    let wally_result = run_wally_install(&args, all_fresh, &project_root)?;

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
    let mut warning = None;

    for realm in &mapped {
        packages.now.extend(on_disk(realm));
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
        let storage = realm_storages.get(&realm.key());
        let lock_key = storage.map_or_else(
            || {
                format!(
                    "wally:{}:{}/{}",
                    realm.realm, realm.service, realm.target_name
                )
            },
            |storage| wally_realm_lock_key(realm, storage),
        );
        if !realm.is_installed() {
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
                    if realm.left
                        && refuse_to_replace_own_instances(document, realm, storage).is_err()
                    {
                        warning = Some(format!(
                            "The packages of the last sync stay in {}, because it holds instances of your own too",
                            realm.target_label()
                        ));
                        lock.entries.remove(&lock_key);
                        applied += 1;
                        continue;
                    }
                    let outcome =
                        import_wally_realm(document, realm, storage, None, &external_references)?;
                    packages.before.extend(outcome.packages_before);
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
        let may_be_fresh = !args.force && previous_hash.as_deref() == Some(lock_hash.as_str());
        let was_fresh = may_be_fresh
            && initial_lock_hash == lock_hash
            && initially.realms.get(&lock_key) == Some(&true);
        let read = match was_fresh {
            true => None,
            false => {
                let packages = read_packages(&project_root, realm, storage)?;
                let document = documents
                    .get(settings_file)
                    .context("Wally settings store was not loaded")?;
                let fresh =
                    may_be_fresh && wally_realm_is_fresh(document, realm, storage, &packages)?;
                Some(packages).filter(|_| !fresh)
            }
        };
        let Some(read) = read else {
            skipped += 1;
            realm_results.push(json!({
                "realm": realm.realm,
                "service": realm.service,
                "targetName": realm.target_name,
                "skipped": true,
            }));
            continue;
        };

        let state = state_after(storage, &read)?;
        let external_references = referenced_settings_ids_outside(&documents, settings_file);
        let document = documents
            .get_mut(settings_file)
            .context("Wally owner settings store was not loaded")?;
        let outcome =
            import_wally_realm(document, realm, storage, Some(read), &external_references)?;
        packages.before.extend(outcome.packages_before);
        packages.now.extend(outcome.packages_now);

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
        record_wally_realm(&mut lock, realm, lock_key.clone(), &lock_hash);
        lock.entries.entry(lock_key).or_default().files = state;
        realm_results.push(json!({
            "realm": realm.realm,
            "service": outcome.service,
            "targetName": realm.target_name,
            "settingsFile": settings_file,
            "settingsIds": outcome.settings_ids,
            "removedSettingsIds": outcome.removed_settings_ids,
            "removedTarget": outcome.removed_target,
            "skipped": false,
        }));
    }

    let placed = misplaced_packages(&manifest, &realms, &transaction_writes)?;
    let warning = placed.or(warning);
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
    } else {
        initially.keep_learned(lock, &project_root)?;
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
        packages,
        warning,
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
            left: false,
        };
        fs::create_dir_all(&realm.packages_dir).unwrap();
        let linked = r#"return require(script.Parent._Index["a_lib@1.0.0"]["lib"])"#;
        fs::write(realm.packages_dir.join("Lib.luau"), linked).unwrap();
        let storage =
            resolve_link_target_storage(&root, &src, &wally_realm_target(&realm), true, true)
                .unwrap();
        let packages = |realm: &WallyRealm| read_packages(&root, realm, &storage).unwrap();
        let outcome = import_wally_realm(
            &mut document,
            &realm,
            &storage,
            Some(packages(&realm)),
            &HashSet::new(),
        )
        .unwrap();
        let is_fresh = |document: &SettingsBytecode, realm: &WallyRealm| {
            wally_realm_is_fresh(document, realm, &storage, &packages(realm)).unwrap()
        };
        let state = state_after(&storage, &packages(&realm)).unwrap();
        let is_known = |document: &SettingsBytecode| {
            !state.is_empty() && state_now(document, &realm, &storage).unwrap() == state
        };
        apply_file_mutations(&outcome.writes, &outcome.removals).unwrap();
        document = decode_settings_bytecode(&encode_settings_bytecode(&document).unwrap()).unwrap();
        assert!(is_fresh(&document, &realm) && is_known(&document));
        let mirror = service_dir.join("Packages/Lib.luau");
        fs::write(&mirror, "return 2").unwrap();
        assert!(!is_fresh(&document, &realm) && !is_known(&document));
        fs::write(&mirror, linked).unwrap();
        let data = realm.packages_dir.join("Data.json");
        fs::write(&data, "{}").unwrap();
        assert!(!is_known(&document));
        fs::remove_file(&data).unwrap();
        assert!(is_known(&document));
        document
            .instances
            .iter_mut()
            .find(|instance| instance.name == "Lib")
            .unwrap()
            .attributes
            .insert("Authored".into(), json!(false));
        assert!(!is_fresh(&document, &realm) && !is_known(&document));
        let install = install_packages("no-such-wally", &root);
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
            let packages = read_packages(&root, &realm, &storage)?;
            import_wally_realm(document, &realm, &storage, Some(packages), &HashSet::new())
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
            Some(packages(&without_packages)),
            &HashSet::new(),
        );
        assert!(outcome.unwrap().writes.is_empty());
        let mut document = document.clone();
        assert!(!is_fresh(&document, &without_packages));
        fs::remove_dir_all(without_packages.packages_dir).unwrap();
        let outcome = import(&mut document).unwrap();
        let writes = outcome.writes.into_keys().collect::<Vec<_>>();
        assert_eq!(
            writes,
            [
                service_dir.join("Packages/Lib.luau"),
                service_dir.join("Packages/_Index/a_lib@1.0.0/lib.lua"),
            ]
        );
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
                .map(|realm| match realm.left {
                    true => format!("leaves {}", realm.target_label()),
                    false => format!("{} {}", realm.target_label(), realm.mapped),
                })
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
                "leaves ReplicatedStorage.WallyPackages",
                "ReplicatedStorage.Libs false",
                "ServerStorage.Libs false",
                "ReplicatedStorage.DevPackages false",
            ]
        );
    }

    #[test]
    fn an_answer_names_the_packages_that_changed() {
        let names = |names: &[&str]| names.iter().map(ToString::to_string).collect();
        let changes = PackageChanges {
            before: names(&[
                "a_lib@1.0.0",
                "a_my_lib@1.0.0",
                "b_gone@2.0.0",
                "c_two@1.0.0",
            ]),
            now: names(&[
                "a_lib@1.1.0",
                "a_my_lib@1.0.0",
                "c_two@1.0.0",
                "c_two@2.0.0",
            ]),
        };
        assert_eq!(
            Value::Object(changes.told(false)),
            json!({
                "added": "c/two 2.0.0",
                "updated": "a/lib 1.0.0 -> 1.1.0",
                "removed": "b/gone 2.0.0",
            })
        );
        assert_eq!(changes.told(true)["added"], json!(["c/two 2.0.0"]));
    }

    /// What `rbx wally` tells where `sh install` runs in the place of
    /// `wally install`.
    #[cfg(unix)]
    fn sync_with_sh(root: &Path, more: &[&str]) -> Value {
        use clap::Parser as _;
        let root = root.to_str().unwrap();
        let typed = ["rbx", "wally", "--wally-path", "sh", "--project-root", root];
        let crate::cli::Commands::SyncWallyPackages(args) =
            crate::cli::Cli::try_parse_from([&typed, more].concat())
                .unwrap()
                .command
        else {
            panic!("that is not a wally command");
        };
        sync_wally_packages_result(args).unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn packages_are_taken_again_only_when_they_changed_or_on_request() {
        let root = crate::tests::support::project_dir("wally-again");
        let service_dir = root.join("src/ReplicatedStorage");
        fs::create_dir_all(&service_dir).unwrap();
        let service = settings_instance("root", "ReplicatedStorage", "ReplicatedStorage", None);
        settings_document(vec![service])
            .write_file(&service_settings_path(&service_dir))
            .unwrap();
        fs::write(root.join("wally.toml"), "[package]\nname = \"a/b\"\n").unwrap();
        let package = "Packages/_Index/a_lib@1.0.0/lib";
        let link = r#"return require(script.Parent._Index["a_lib@1.0.0"]["lib"])"#;
        let install = format!(
            "mkdir -p {package}\necho 'return 1' > {package}/init.lua\necho '{link}' > Packages/Lib.lua\n"
        );
        fs::write(root.join("install"), install).unwrap();
        let taken = |more: &[&str]| {
            let told = sync_with_sh(&root, more);
            ["appliedRealms", "skippedRealms"].map(|count| told[count].as_u64().unwrap())
        };
        assert_eq!(taken(&[]), [1, 0]);
        assert_eq!(taken(&[]), [0, 1]);
        assert_eq!(taken(&["--force"]), [1, 0]);
    }

    #[cfg(unix)]
    #[test]
    fn a_mapped_packages_folder_is_filled_once_for_what_wally_asks() {
        let root = temp_dir("wally-mapped");
        let save = |name: &str, text: &str| fs::write(root.join(name), text).unwrap();
        save(
            "renium.project.jsonc",
            r#"{"schemaVersion":1,"tree":{"ReplicatedStorage":{"Packages":{"$path":"Packages"}}}}"#,
        );
        save("wally.toml", "[package]\nname = \"a/b\"\n");
        let install = |version: &str| {
            let text = format!(
                "echo x >> runs\nrm -rf Packages\nmkdir -p Packages/_Index/a_lib@{version}\n"
            );
            save("install", &text);
        };
        let sync = |more: &[&str]| {
            let told = sync_with_sh(&root, more);
            let runs = fs::read_to_string(root.join("runs")).unwrap();
            (told, runs.lines().count())
        };
        install("1.0.0");
        let (told, runs) = sync(&[]);
        assert_eq!((&told["added"], runs), (&json!("a/lib 1.0.0"), 1));
        assert_eq!(sync(&[]).1, 1);
        save("wally.toml", "[package]\nname = \"a/c\"\n");
        install("1.1.0");
        let (told, runs) = sync(&[]);
        let updated = &told["updated"];
        assert_eq!((updated, runs), (&json!("a/lib 1.0.0 -> 1.1.0"), 2));
        assert_eq!(sync(&["--force"]).1, 3);
    }

    /// Wally fails while another install holds the index all projects share.
    #[cfg(unix)]
    #[test]
    fn an_install_waits_for_another_one_that_holds_the_index() {
        let root = temp_dir("wally-index");
        let run = |fails: &str| {
            let text = format!(
                "echo x >> runs\n[ $(wc -l < runs) -gt 2 ] || {{ echo '{fails}' >&2; exit 1; }}\n"
            );
            // `sh install` runs this in the place of `wally install`.
            fs::write(root.join("install"), text).unwrap();
            let _ = fs::remove_file(root.join("runs"));
            let told = install_packages("sh", &root);
            let runs = fs::read_to_string(root.join("runs")).unwrap();
            (told.map(drop), runs.lines().count())
        };
        let (told, runs) = run("the package index is locked; class=Os (2); code=Locked (-14)");
        told.unwrap();
        assert_eq!(runs, 3);
        let (told, runs) = run("no such package");
        let told = told.unwrap_err().to_string();
        assert!(told.contains("no such package"), "{told}");
        assert_eq!(runs, 1);
    }

    #[test]
    fn an_update_frees_the_packages_named_or_all() {
        let root = temp_dir("wally-update");
        let lock = root.join("wally.lock");
        let held = "[[package]]\nname = \"a/lib\"\nversion = \"1.0.0\"\ndependencies = []\n\n[[package]]\nname = \"b/other\"\nversion = \"1.0.0\"\ndependencies = []\n";
        assert!(unlock_versions(&root, &[]).unwrap().is_none());
        fs::write(&lock, held).unwrap();
        let unknown = unlock_versions(&root, &["nope".into()]).unwrap_err();
        assert!(unknown.to_string().contains("no package nope"), "{unknown}");
        assert_eq!(fs::read_to_string(&lock).unwrap(), held);
        let before = unlock_versions(&root, &["Lib".into()]).unwrap();
        assert_eq!(before.unwrap(), held.as_bytes());
        let left = fs::read_to_string(&lock).unwrap();
        assert!(
            left.contains("b/other") && !left.contains("a/lib"),
            "{left}"
        );
        unlock_versions(&root, &[]).unwrap();
        assert!(!lock.exists());
    }
}
