use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result, bail};
use rbx_dom_weak::types::{CFrame as RbxCFrame, Matrix3 as RbxMatrix3, Vector3 as RbxVector3};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use walkdir::WalkDir;

use crate::automation::reconcile::remove_path;
use crate::bytecode::edit::{
    BytecodeCloneRefMap, CloneRefMapInput, build_clone_ref_map, collect_settings_subtree_preorder,
    fresh_id_start, instance_path_parts_key, next_editor_settings_id_fast, path_at,
    plan_editor_source_file_removals, ref_old_index, remap_internal_clone_refs_in_record,
};
use crate::bytecode::references::PlacedStores;
use crate::editor::document::editor_child_by_stem;
use crate::editor::paths::{
    EditorPathOrdinals, EditorPathSegments, build_editor_instance_path_parts,
    build_editor_instance_paths, build_editor_source_paths_by_index, infer_source_script,
};
use crate::editor::sync::is_lua_source_class;
use crate::project::config;
use crate::project::experience::rbx_for;
use crate::rbx::decode::rbx_reflection_class_is_a;
use crate::rbx::encode::settings_root_indices;
use crate::rbx::model::canonicalize_settings_reference_documents;
use crate::roblox::services::container_class;
use crate::settings::EXTERNAL_SOURCE_MARKER;
use crate::settings::bytecode::{
    SETTINGS_BINARY_VERSION, SETTINGS_REFERENCE_SELECTOR_KEYS, SettingsBytecode,
    SettingsBytecodeInstance, encode_settings_bytecode, reindex_store_reference_indices,
};
use crate::settings::instance::{self as instance_api, AddInstanceSpec};
use crate::settings::tree::{editor_service_root_index, settings_children_by_parent};
use crate::snapshot::refs::remap_store_reference_ids;
use crate::system::files::{
    absolutize_under, canonical_path, ensure_existing_ancestor_inside, exact_path_key, fnv1a_hex,
    is_service_settings_file_name, path_extension_is, path_key, service_settings_path,
    set_path_readonly, strip_extended_prefix, validate_filesystem_instance_name, write_utf8_file,
};
use crate::system::listing::Listing;
use crate::system::tools::run_git_checked;

pub(crate) const RENIUM_STORE_EXTENSION: &str = "renium";
pub(crate) const RENIUM_DIR_GITIGNORE: &str = "# Renium local state. Configuration and link.lock.json remain tracked.\n/*\n!/.gitignore\n!/config.json\n!/link.lock.json\n!/uploads.json\n";

mod commands;
mod pull;
mod shared;
mod wally;
#[cfg(test)]
use commands::pack_subtree_to_bytecode;
pub(crate) use commands::{
    link_add, link_apply, link_break, link_delete_package, link_move_target, link_pack, link_status,
};
use commands::{resolve_editor_instance_by_path_ordinals, target_path};
pub(crate) use pull::{PullLinkRestore, StudioOverrides};
pub(crate) use shared::{
    behind_shared_note, propagate_shared_links_from, shared_link_sources_touched,
};
pub(crate) use wally::{WallyMissing, sync_wally_packages, sync_wally_packages_result};

const LINK_MANIFEST_VERSION: u32 = 1;
const LINK_GIT_CACHE_REF: &str = "refs/renium/cache";

#[cfg(test)]
mod tests;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LinkManifest {
    version: u32,

    #[serde(skip_serializing_if = "Option::is_none")]
    cache_dir: Option<String>,
    links: Vec<LinkEntry>,
    broken: Vec<LinkTargetRef>,
}

impl Default for LinkManifest {
    fn default() -> Self {
        Self {
            version: LINK_MANIFEST_VERSION,
            cache_dir: None,
            links: Vec::new(),
            broken: Vec::new(),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LinkEntry {
    id: String,
    #[serde(default = "default_true")]
    read_only: bool,
    source: LinkSource,
    targets: Vec<LinkTargetRef>,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum LinkSource {
    Local {
        path: String,
    },
    Git {
        url: String,
        #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
        git_ref: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        subpath: Option<String>,
    },
    Wally {
        package: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        version: Option<String>,
    },
}

impl LinkSource {
    fn kind(&self) -> &'static str {
        match self {
            LinkSource::Local { .. } => "local",
            LinkSource::Git { .. } => "git",
            LinkSource::Wally { .. } => "wally",
        }
    }

    fn summary(&self) -> String {
        match self {
            LinkSource::Local { path } => format!("local:{path}"),
            LinkSource::Git {
                url,
                git_ref,
                subpath,
            } => {
                let mut out = format!("git:{url}");
                if let Some(git_ref) = git_ref {
                    out.push('#');
                    out.push_str(git_ref);
                }
                if let Some(subpath) = subpath {
                    out.push_str("//");
                    out.push_str(subpath);
                }
                out
            }
            LinkSource::Wally { package, version } => version.as_ref().map_or_else(
                || format!("wally:{package}"),
                |version| format!("wally:{package}@{version}"),
            ),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct LinkTargetRef {
    service: String,
    path: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ords: Vec<usize>,
}

#[derive(Serialize, Deserialize)]
struct LinkLock {
    version: u32,
    entries: BTreeMap<String, LinkLockEntry>,
}

impl Default for LinkLock {
    fn default() -> Self {
        Self {
            version: LINK_MANIFEST_VERSION,
            entries: BTreeMap::new(),
        }
    }
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct LinkLockEntry {
    #[serde(skip_serializing_if = "Option::is_none")]
    resolved_ref: Option<String>,
    files: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    targets: BTreeMap<String, LinkTargetLockEntry>,
}

#[derive(Serialize, Deserialize, Default)]
struct LinkTargetLockEntry {
    #[serde(rename = "settingsId", skip_serializing_if = "Option::is_none")]
    settings_id: Option<String>,
    files: BTreeMap<String, String>,
}

struct LinkFilePair {
    mirror: PathBuf,
    canonical: PathBuf,
}

struct ResolvedLinkTarget {
    link_id: String,
    read_only: bool,
    source_is_local: bool,
    resolved_ref: Option<String>,
    service: String,
    target_segments: Vec<String>,
    target_ordinals: Vec<usize>,
    broken: bool,
    resolved: bool,
    unresolved_reason: Option<String>,

    files: Vec<LinkFilePair>,

    package_source: Option<PathBuf>,

    source_path: Option<PathBuf>,

    storage: Option<LinkTargetStorage>,
}

struct LinkTargetStorage {
    target_path: PathBuf,
    source_root: PathBuf,
    settings_file: Option<PathBuf>,
    settings_output_file: Option<PathBuf>,
    consumed_segments: usize,
    owner: String,
    naming: config::ProjectScriptNaming,
    source_is_file: bool,
    filesystem_target: bool,
}

struct LinkSourceMeta {
    is_package: bool,
    root_class: Option<String>,
    root_name: Option<String>,
    instances: usize,
    updated_unix_ms: Option<u128>,
}

fn file_modified_unix_ms(path: &Path) -> Option<u128> {
    let modified = fs::metadata(path).ok()?.modified().ok()?;
    Some(modified.duration_since(UNIX_EPOCH).ok()?.as_millis())
}

fn read_link_source_meta(source_path: &Path) -> LinkSourceMeta {
    let updated_unix_ms = file_modified_unix_ms(source_path);
    if is_package_path(source_path)
        && let Ok(package) = SettingsBytecode::read_file(source_path)
    {
        let root = package
            .instances
            .iter()
            .find(|instance| instance.parent_index.is_none());
        return LinkSourceMeta {
            is_package: true,
            root_class: root.map(|instance| instance.class_name.clone()),
            root_name: root.map(|instance| instance.name.clone()),
            instances: package.instances.len(),
            updated_unix_ms,
        };
    }
    if source_path.is_file() {
        let root_class = source_path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| infer_source_script(name, &config::ProjectScriptNaming::default()))
            .map(|(class, _, _)| class.to_string());
        return LinkSourceMeta {
            is_package: false,
            root_class,
            root_name: None,
            instances: 1,
            updated_unix_ms,
        };
    }
    LinkSourceMeta {
        is_package: false,
        root_class: Some("Folder".to_string()),
        root_name: None,
        instances: 0,
        updated_unix_ms,
    }
}

fn is_package_path(path: &Path) -> bool {
    path_extension_is(path, &[RENIUM_STORE_EXTENSION])
}

struct LinkResolveOptions {
    only_link: Option<String>,
    offline: bool,
    fetch: bool,
    read_only: bool,
    allow_missing_store: bool,
    git_path: String,
    wally_path: String,
    cache_dir: PathBuf,
}

impl Default for LinkResolveOptions {
    fn default() -> Self {
        Self {
            only_link: None,
            offline: true,
            fetch: false,
            read_only: true,
            allow_missing_store: false,
            git_path: "git".to_string(),
            wally_path: "wally".to_string(),
            cache_dir: PathBuf::from(".renium").join("link-cache"),
        }
    }
}

fn link_manifest_path(project_root: &Path, manifest: &Path) -> PathBuf {
    absolutize_under(project_root, manifest)
}

fn link_lock_path(project_root: &Path) -> PathBuf {
    project_root.join(".renium").join("link.lock.json")
}

fn link_cache_dir(project_root: &Path, manifest: &LinkManifest) -> PathBuf {
    match manifest.cache_dir.as_deref() {
        Some(dir) if !dir.trim().is_empty() => {
            absolutize_under(project_root, Path::new(dir.trim()))
        }
        _ => project_root.join(".renium").join("link-cache"),
    }
}

fn resolve_link_cache_dir(
    project_root: &Path,
    manifest: &LinkManifest,
    override_dir: Option<&Path>,
) -> Result<PathBuf> {
    if let Some(dir) = override_dir
        && !dir.as_os_str().is_empty()
    {
        return Ok(absolutize_under(project_root, dir));
    }
    let dir = link_cache_dir(project_root, manifest);
    config::ensure_reachable(project_root, &dir, "The cacheDir of the links")?;
    Ok(dir)
}

fn read_link_manifest(path: &Path) -> Result<LinkManifest> {
    if !path.exists() {
        return Ok(LinkManifest::default());
    }
    let raw = fs::read_to_string(path)
        .with_context(|| format!("Failed to read link manifest {}", path.display()))?;
    check_merged(path, &raw)?;
    parse_link_manifest(&raw).with_context(|| format!("Invalid link manifest {}", path.display()))
}

/// A merge of a file of links or places as Renium writes that file.
pub(super) fn link_file_text(name: &str, merged: &Value) -> Result<String> {
    let text = merged.to_string();
    Ok(match Path::new(name).file_name().and_then(OsStr::to_str) {
        Some("renium-link.json") => serialize_link_manifest(&parse_link_manifest(&text)?)?,
        Some("link.lock.json") => {
            String::from_utf8(serialize_link_lock(&serde_json::from_str(&text)?)?)?
        }
        _ => serde_json::to_string_pretty(merged)?,
    })
}

/// Refuses a file that Git left a conflict in.
fn check_merged(path: &Path, raw: &str) -> Result<()> {
    if raw.lines().any(|line| line.starts_with("<<<<<<< ")) {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        bail!(
            "{name} holds a merge conflict; `rbx vcm --staged {name}` merges the links of both sides, `--prefer ours|theirs` decides one that both changed, then `git add {name}`"
        );
    }
    Ok(())
}

fn parse_link_manifest(raw: &str) -> Result<LinkManifest> {
    let raw = raw.trim_start_matches('\u{feff}');
    if raw.trim().is_empty() {
        bail!("Link manifest is empty");
    }
    let manifest: LinkManifest = serde_json::from_str(raw)?;
    validate_link_manifest(&manifest)?;
    Ok(manifest)
}

/// The link manifest and the local link sources inside the project (package
/// files, mirrored files and folders): what another copy of the project needs
/// for its links to resolve. Global and out-of-project sources stay out. The
/// manifest path is listed even before the file exists, so its creation is
/// noticed.
pub(crate) fn project_link_inputs(project_root: &Path) -> Vec<PathBuf> {
    let manifest_path = link_manifest_path(project_root, Path::new("renium-link.json"));
    let mut paths = vec![manifest_path.clone()];
    if !manifest_path.is_file() {
        return paths;
    }
    let Ok(manifest) = read_link_manifest(&manifest_path) else {
        return paths;
    };
    for link in &manifest.links {
        let LinkSource::Local { path } = &link.source else {
            continue;
        };
        let relative = Path::new(path);
        if is_global_link_path(path)
            || relative.is_absolute()
            || relative
                .components()
                .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
        {
            continue;
        }
        paths.push(project_root.join(relative));
    }
    paths
}

/// Local links whose source is named by a path that leaves the project.
pub(crate) fn links_leaving_project(project_root: &Path) -> Result<Vec<(String, String)>> {
    let manifest = read_link_manifest(&link_manifest_path(
        project_root,
        Path::new("renium-link.json"),
    ))?;
    Ok(manifest
        .links
        .into_iter()
        .filter_map(|link| match link.source {
            LinkSource::Local { path }
                if Path::new(&path).components().next() == Some(Component::ParentDir) =>
            {
                Some((link.id, path))
            }
            _ => None,
        })
        .collect())
}

pub(crate) fn local_project_package_paths(project_root: &Path) -> Result<Vec<PathBuf>> {
    let manifest = read_link_manifest(&link_manifest_path(
        project_root,
        Path::new("renium-link.json"),
    ))?;
    let mut paths = Vec::new();
    for link in &manifest.links {
        let LinkSource::Local { path } = &link.source else {
            continue;
        };
        if is_global_link_path(path)
            || shared::experience_package_path(project_root, path).is_some()
        {
            continue;
        }
        let package_path = resolve_local_link_path(project_root, path);
        if !package_path.is_file() || !is_package_path(&package_path) {
            continue;
        }
        ensure_existing_ancestor_inside(project_root, &package_path, "link package source")?;
        paths.push(package_path);
    }
    paths.sort_by_key(|path| exact_path_key(path));
    paths.dedup_by(|left, right| exact_path_key(left) == exact_path_key(right));
    Ok(paths)
}

fn validate_link_manifest(manifest: &LinkManifest) -> Result<()> {
    if manifest.version != LINK_MANIFEST_VERSION {
        bail!(
            "Unsupported Renium link manifest version {}; expected {}",
            manifest.version,
            LINK_MANIFEST_VERSION
        );
    }
    let mut ids = HashSet::new();
    let mut targets = HashSet::new();
    let mut broken_targets = HashSet::new();
    for target in &manifest.broken {
        validate_link_target_ref(target).context("invalid broken renium-link target")?;
        broken_targets.insert(link_target_ref_key(target));
    }
    let mut active_targets: Vec<(&str, &LinkTargetRef, Vec<String>, Vec<usize>)> = Vec::new();
    for link in &manifest.links {
        if link.id.trim().is_empty() {
            bail!("renium-link id cannot be empty");
        }
        if !ids.insert(link.id.clone()) {
            bail!(
                "duplicate renium-link id {:?}; link ids must be unique",
                link.id
            );
        }
        validate_link_source(&link.source).with_context(|| format!("invalid link {}", link.id))?;
        for target in &link.targets {
            validate_link_target_ref(target)
                .with_context(|| format!("invalid target for link {}", link.id))?;
            let key = link_target_ref_key(target);
            if !targets.insert(key.clone()) {
                bail!("duplicate renium-link target {key:?}");
            }
            if broken_targets.contains(&key) {
                continue;
            }
            let segments = link_target_segments(target);
            let ordinals = link_target_ordinals(target);
            for (existing_link, existing_target, existing_segments, existing_ordinals) in
                &active_targets
            {
                if existing_target.service != target.service {
                    continue;
                }
                if selector_starts_with(&segments, &ordinals, existing_segments, existing_ordinals)
                    || selector_starts_with(
                        existing_segments,
                        existing_ordinals,
                        &segments,
                        &ordinals,
                    )
                {
                    bail!(
                        "renium-link targets {}.{} ({}) and {}.{} ({}) overlap",
                        existing_target.service,
                        existing_segments.join("."),
                        existing_link,
                        target.service,
                        segments.join("."),
                        link.id
                    );
                }
            }
            active_targets.push((link.id.as_str(), target, segments, ordinals));
        }
    }
    Ok(())
}

/// Git takes a value that begins with a dash for one of its options.
fn validate_link_source(source: &LinkSource) -> Result<()> {
    if let LinkSource::Git { url, git_ref, .. } = source {
        for value in git_ref.iter().chain([url]) {
            if value.trim_start().starts_with('-') {
                bail!("{value:?} is no Git address or ref");
            }
        }
    }
    Ok(())
}

fn serialize_link_manifest(manifest: &LinkManifest) -> Result<String> {
    validate_link_manifest(manifest)?;
    Ok(serde_json::to_string_pretty(manifest)? + "\n")
}

fn serialize_link_lock(lock: &LinkLock) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(lock)?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn write_link_manifest(path: &Path, manifest: &LinkManifest) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create {}", parent.display()))?;
    }
    let content = serialize_link_manifest(manifest)?;
    write_utf8_file(path, &content)
}

fn read_link_lock(project_root: &Path) -> Result<LinkLock> {
    let path = link_lock_path(project_root);
    if !path.exists() {
        return Ok(LinkLock::default());
    }
    let raw = fs::read_to_string(&path)
        .with_context(|| format!("Failed to read Renium link lock {}", path.display()))?;
    check_merged(&path, &raw)?;
    let mut lock: LinkLock = serde_json::from_str(&raw)
        .with_context(|| format!("Invalid Renium link lock {}", path.display()))?;
    if lock.version != 0 && lock.version != LINK_MANIFEST_VERSION {
        bail!(
            "Unsupported Renium link lock version {} in {}; expected {}",
            lock.version,
            path.display(),
            LINK_MANIFEST_VERSION
        );
    }
    lock.version = LINK_MANIFEST_VERSION;
    Ok(lock)
}

fn link_target_segments(target: &LinkTargetRef) -> Vec<String> {
    if target.path.first().map(String::as_str) == Some(target.service.as_str()) {
        target.path[1..].to_vec()
    } else {
        target.path.clone()
    }
}

fn validate_link_target_ref(target: &LinkTargetRef) -> Result<Vec<String>> {
    validate_filesystem_instance_name(&target.service, "link target service")?;
    let segments = link_target_segments(target);
    if segments.is_empty() {
        bail!(
            "link target for service {} must include at least one path segment under the service",
            target.service
        );
    }
    for segment in &segments {
        if segment.is_empty() {
            bail!("link target path segment cannot be empty");
        }
    }
    if !target.ords.is_empty() {
        let includes_service =
            target.path.first().map(String::as_str) == Some(target.service.as_str());
        let expected = if includes_service {
            [target.path.len(), segments.len()]
        } else {
            [segments.len(), segments.len()]
        };
        if !expected.contains(&target.ords.len()) {
            bail!("link target ords must match the target path length");
        }
        if target.ords.contains(&0) {
            bail!("link target ords must contain positive integers");
        }
        if includes_service
            && target.ords.len() == target.path.len()
            && target.ords.first() != Some(&1)
        {
            bail!("link target service ordinal must be 1");
        }
    }
    Ok(segments)
}

fn validate_filesystem_link_target_ref(target: &LinkTargetRef) -> Result<Vec<String>> {
    let segments = validate_link_target_ref(target)?;
    for segment in &segments {
        validate_filesystem_instance_name(segment, "link target path segment")?;
    }
    Ok(segments)
}

fn link_target_ordinals(target: &LinkTargetRef) -> Vec<usize> {
    let segments = link_target_segments(target);
    if target.ords.is_empty() {
        return vec![1; segments.len()];
    }
    if target.path.first().map(String::as_str) == Some(target.service.as_str())
        && target.ords.len() == target.path.len()
    {
        return target.ords[1..].to_vec();
    }
    target.ords.clone()
}

pub(crate) fn selector_starts_with(
    path_segments: &[String],
    path_ordinals: &[usize],
    prefix_segments: &[String],
    prefix_ordinals: &[usize],
) -> bool {
    path_segments.starts_with(prefix_segments)
        && prefix_ordinals
            .iter()
            .enumerate()
            .all(|(index, ordinal)| path_ordinals.get(index).copied().unwrap_or(1) == *ordinal)
}

fn link_target_key(service: &str, segments: &[String], ordinals: &[usize]) -> String {
    if validate_filesystem_instance_name(service, "service").is_err()
        || segments
            .iter()
            .any(|segment| validate_filesystem_instance_name(segment, "segment").is_err())
    {
        let encoded = serde_json::to_string(&(service, segments, ordinals))
            .expect("link target selectors always serialize");
        return format!("\u{2}{encoded}");
    }
    format!(
        "{service}\u{1}{}\u{1}{}",
        segments.join("/"),
        ordinals
            .iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join(",")
    )
}

fn package_lock_key(
    prefix: &str,
    service: &str,
    segments: &[String],
    ordinals: &[usize],
) -> String {
    format!("{prefix}:{}", link_target_key(service, segments, ordinals))
}

fn link_target_ref_key(target: &LinkTargetRef) -> String {
    link_target_key(
        &target.service,
        &link_target_segments(target),
        &link_target_ordinals(target),
    )
}

fn mark_manifest_target_broken(manifest: &mut LinkManifest, target: &ResolvedLinkTarget) -> bool {
    let broken_target = LinkTargetRef {
        service: target.service.clone(),
        path: target.target_segments.clone(),
        ords: target.target_ordinals.clone(),
    };
    let key = link_target_ref_key(&broken_target);
    if manifest
        .broken
        .iter()
        .any(|existing| link_target_ref_key(existing) == key)
    {
        return false;
    }
    manifest.broken.push(broken_target);
    true
}

fn link_mirror_lock_key(src_root: &Path, mirror: &Path) -> String {
    mirror
        .strip_prefix(src_root)
        .unwrap_or(mirror)
        .to_string_lossy()
        .replace('\\', "/")
}

fn write_mirror_file(path: &Path, content: &str) -> Result<bool> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create {}", parent.display()))?;
    }
    let existing = fs::read_to_string(path).ok();
    if existing.as_deref() == Some(content) {
        return Ok(false);
    }
    set_path_readonly(path, false)?;
    fs::write(path, content).with_context(|| format!("Failed to write {}", path.display()))?;
    Ok(true)
}

/// Whether `dir` is a clone as Git makes it. One that came with the project
/// could hold commands that Git runs, or lead to another repository.
fn is_plain_clone(dir: &Path) -> bool {
    let inside = dir.join(".git");
    if dir.is_symlink() || inside.is_symlink() || inside.join("commondir").exists() {
        return false;
    }
    let Ok(config) = fs::read_to_string(inside.join("config")) else {
        return false;
    };
    let mut section = "";
    let mut lines = config
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    lines.all(|line| {
        if let Some(name) = line.strip_prefix('[') {
            section = name.split([' ', ']']).next().unwrap_or_default();
            return line.ends_with(']') && line.matches(']').count() == 1;
        }
        let key = line
            .split('=')
            .next()
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        let known: &[&str] = match section {
            "core" => &[
                "bare",
                "filemode",
                "ignorecase",
                "logallrefupdates",
                "longpaths",
                "precomposeunicode",
                "repositoryformatversion",
                "symlinks",
            ],
            "extensions" => &["objectformat", "refstorage"],
            "remote" => &["fetch", "url"],
            "branch" => &["merge", "rebase", "remote"],
            "lfs" => &["access", "repositoryformatversion"],
            _ => &[],
        };
        known.contains(&key.as_str()) && !line.ends_with('\\')
    })
}

fn ensure_git_source(
    project_root: &Path,
    cache_root: &Path,
    url: &str,
    git_ref: Option<&str>,
    git_path: &str,
    offline: bool,
    read_only: bool,
) -> Result<(PathBuf, Option<String>)> {
    let key = fnv1a_hex(format!("{url}\u{1}{}", git_ref.unwrap_or("")).as_bytes());
    let dir = cache_root.join(key);
    let git = |args: &[&str], cwd: &Path| -> Result<String> {
        let args = ["-c", "core.hooksPath=/dev/null"].iter().chain(args);
        let owned = args.map(ToString::to_string).collect::<Vec<_>>();
        run_git_checked(git_path, &owned, cwd)
    };

    let fetched = |args: &[&str], cwd: &Path| {
        git(args, cwd).map_err(|error| {
            let error = format!("{error:#}");
            let mut lines = error.lines().map(str::trim);
            let told = lines.clone().find_map(|line| line.strip_prefix("fatal: "));
            let told = told.or_else(|| lines.rfind(|line| !line.is_empty()));
            let told = told.unwrap_or_default().trim_end_matches('.');
            anyhow::anyhow!("{url} could not be fetched: {told}")
        })
    };

    let is_there = dir.symlink_metadata().is_ok();
    let is_foreign = is_there && !is_plain_clone(&dir) && config::distrust(project_root).is_some();
    if is_foreign || !dir.join(".git").exists() {
        if offline || read_only {
            bail!(
                "git source {url} is not cached yet; run `rbx lk` online once before --offline or --check"
            );
        }
        fs::create_dir_all(cache_root)
            .with_context(|| format!("Failed to create {}", cache_root.display()))?;
        if is_foreign {
            remove_path(&dir)?;
        }
        let dir_str = dir.to_string_lossy().into_owned();
        fetched(
            &["-c", "core.longpaths=true", "clone", url, &dir_str],
            cache_root,
        )?;
    }

    let dir_str = dir.to_string_lossy().into_owned();
    if !read_only {
        git(&["-C", &dir_str, "config", "core.longpaths", "true"], &dir)?;
    }
    if let Some(git_ref) = git_ref {
        let cache_commit = format!("{LINK_GIT_CACHE_REF}^{{commit}}");
        let cached_commit = || {
            git(
                &["-C", &dir_str, "rev-parse", "--verify", &cache_commit],
                &dir,
            )
            .or_else(|_| git(&["-C", &dir_str, "rev-parse", "--verify", "HEAD"], &dir))
        };
        if read_only {
            let head = git(&["-C", &dir_str, "rev-parse", "HEAD"], &dir)?;
            let requested = cached_commit()?;
            if head != requested {
                bail!(
                    "Cached git source {url} is at {head}, not its recorded {git_ref} commit ({requested}); run link-apply without --check to update it"
                );
            }
        } else {
            let requested = if offline {
                cached_commit()?
            } else {
                fetched(
                    &[
                        "-C", &dir_str, "fetch", "origin", git_ref, "--tags", "--force",
                    ],
                    &dir,
                )?;
                git(
                    &[
                        "-C",
                        &dir_str,
                        "rev-parse",
                        "--verify",
                        "FETCH_HEAD^{commit}",
                    ],
                    &dir,
                )?
            };
            if !offline {
                git(
                    &["-C", &dir_str, "update-ref", LINK_GIT_CACHE_REF, &requested],
                    &dir,
                )?;
            }
            git(
                &[
                    "-C", &dir_str, "checkout", "--detach", "--force", &requested,
                ],
                &dir,
            )?;
            git(&["-C", &dir_str, "reset", "--hard", &requested], &dir)?;
        }
    } else if !offline && !read_only {
        fetched(
            &[
                "-C", &dir_str, "fetch", "--all", "--tags", "--force", "--prune",
            ],
            &dir,
        )?;
        let requested = git(
            &[
                "-C",
                &dir_str,
                "rev-parse",
                "--verify",
                "@{upstream}^{commit}",
            ],
            &dir,
        )
        .or_else(|_| {
            git(
                &[
                    "-C",
                    &dir_str,
                    "rev-parse",
                    "--verify",
                    "refs/remotes/origin/HEAD^{commit}",
                ],
                &dir,
            )
        })?;
        git(
            &[
                "-C", &dir_str, "checkout", "--detach", "--force", &requested,
            ],
            &dir,
        )?;
        git(&["-C", &dir_str, "reset", "--hard", &requested], &dir)?;
    }

    let head = git(&["-C", &dir_str, "rev-parse", "HEAD"], &dir)?;
    Ok((dir, Some(head)))
}

fn resolve_wally_source(
    project_root: &Path,
    package: &str,
    version_requirement: Option<&str>,
    wally_path: &str,
    offline: bool,
) -> Result<(PathBuf, Option<String>)> {
    let packages_dir = project_root.join("Packages");
    let index_dir = packages_dir.join("_Index");
    if !index_dir.exists() && !offline {
        wally::install_packages(wally_path, project_root)?;
    }
    if !index_dir.exists() {
        bail!(
            "Wally package index not found at {}. Run `wally install` (with a wally.toml dependency on {package}) first.",
            index_dir.display()
        );
    }
    let wanted = package.replace('/', "_").to_ascii_lowercase();
    let leaf = package
        .rsplit('/')
        .next()
        .unwrap_or(package)
        .to_ascii_lowercase();
    let requirement = version_requirement
        .map(semver::VersionReq::parse)
        .transpose()
        .with_context(|| {
            format!(
                "Invalid Wally version requirement for {package}: {}",
                version_requirement.unwrap_or_default()
            )
        })?;
    let mut best: Option<(PathBuf, semver::Version)> = None;
    let wanted_prefix = format!("{wanted}@");
    for entry in fs::read_dir(&index_dir)
        .with_context(|| format!("Failed to read {}", index_dir.display()))?
    {
        let entry = entry?;
        let dir_name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if !dir_name.starts_with(&wanted_prefix) {
            continue;
        }
        let Some(raw_version) = dir_name.strip_prefix(&wanted_prefix) else {
            continue;
        };
        let Ok(version) = semver::Version::parse(raw_version) else {
            continue;
        };
        if requirement
            .as_ref()
            .is_some_and(|requirement| !requirement.matches(&version))
        {
            continue;
        }
        let inner = entry.path().join(&leaf);
        let chosen = if inner.is_dir() { inner } else { entry.path() };
        if best.as_ref().is_none_or(|(_, current)| version > *current) {
            best = Some((chosen, version));
        }
    }
    match best {
        Some((dir, version)) => Ok((dir, Some(version.to_string()))),
        None => bail!(
            "No installed Wally package {package} satisfies {} under {}. Check wally.toml and run `wally install`.",
            version_requirement.unwrap_or("the requested version"),
            index_dir.display()
        ),
    }
}

const GLOBAL_LINK_PREFIX: &str = "~global/";

fn renium_global_packages_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("RENIUM_GLOBAL_PACKAGES_DIR") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_default();
    PathBuf::from(home)
        .join("Documents")
        .join("Renium")
        .join("Packages")
}

fn resolve_local_link_path(project_root: &Path, raw: &str) -> PathBuf {
    let normalized = raw.replace('\\', "/");
    if let Some(rest) = normalized.strip_prefix(GLOBAL_LINK_PREFIX) {
        return renium_global_packages_dir().join(rest);
    }
    absolutize_under(project_root, Path::new(raw))
}

fn is_global_link_path(raw: &str) -> bool {
    raw.replace('\\', "/").starts_with(GLOBAL_LINK_PREFIX)
}

fn resolve_link_source(
    project_root: &Path,
    source: &LinkSource,
    options: &LinkResolveOptions,
) -> Result<(PathBuf, bool, Option<String>)> {
    match source {
        LinkSource::Local { path } => {
            let resolved = resolve_local_link_path(project_root, path);
            if !resolved.exists() {
                bail!("local link source not found: {}", resolved.display());
            }
            if !is_global_link_path(path) || path.contains("..") {
                let what = format!("Link source {path}");
                config::ensure_reachable(project_root, &resolved, &what)?;
            }
            let is_dir = resolved.is_dir();
            Ok((resolved, is_dir, None))
        }
        LinkSource::Git {
            url,
            git_ref,
            subpath,
        } => {
            let cache_root = options.cache_dir.clone();
            let (dir, head) = ensure_git_source(
                project_root,
                &cache_root,
                url,
                git_ref.as_deref(),
                &options.git_path,
                options.offline || !options.fetch,
                options.read_only,
            )?;
            let root = match subpath {
                Some(subpath) => {
                    canonical_existing_descendant(&dir, &dir.join(subpath), "git link subpath")?
                }
                None => dir,
            };
            let is_dir = root.is_dir();
            Ok((root, is_dir, head))
        }
        LinkSource::Wally { package, version } => {
            let (dir, resolved_version) = resolve_wally_source(
                project_root,
                package,
                version.as_deref(),
                &options.wally_path,
                options.offline || !options.fetch,
            )?;
            let resolved_ref = resolved_version.map(|value| format!("{package}@{value}"));
            let is_dir = dir.is_dir();
            Ok((dir, is_dir, resolved_ref))
        }
    }
}

fn canonical_existing_descendant(root: &Path, candidate: &Path, label: &str) -> Result<PathBuf> {
    let root =
        canonical_path(root).with_context(|| format!("Failed to resolve {}", root.display()))?;
    let candidate = canonical_path(candidate)
        .with_context(|| format!("{label} not found: {}", candidate.display()))?;
    if candidate != root && !candidate.starts_with(&root) {
        bail!(
            "{label} must stay inside {}: {}",
            root.display(),
            candidate.display()
        );
    }
    Ok(candidate)
}

fn resolve_link_target_storage(
    project_root: &Path,
    src_root: &Path,
    target: &LinkTargetRef,
    enforce_projection_ownership: bool,
    allow_missing_store: bool,
) -> Result<LinkTargetStorage> {
    let segments = validate_link_target_ref(target)?;
    let mut staged_segments = vec![target.service.clone()];
    staged_segments.extend(segments.clone());
    let filesystem_target = validate_filesystem_link_target_ref(target).is_ok();
    let loaded = config::try_load_project(None, Some(project_root))?.filter(|loaded| {
        canonical_path(&loaded.root).is_ok_and(|root| root == project_root)
            && path_key(&loaded.root.join(&loaded.project.source_root)) == path_key(src_root)
    });
    let (target_path, source_root, owner, consumed_segments, naming) = if let Some(loaded) =
        loaded.as_ref()
    {
        if enforce_projection_ownership {
            let stage = config::stage_one_service(loaded, &target.service)?;
            if stage.target_is_transformed(&staged_segments) {
                bail!(
                    "Link target {} is generated by a sync rule; edit its source file instead",
                    staged_segments.join(".")
                );
            }
            if config::staged_target_is_declarative(loaded, &stage, &staged_segments, true)? {
                bail!(
                    "Link target {} is declared by project configuration and cannot be replaced by a package",
                    staged_segments.join(".")
                );
            }
        }
        let resolved = config::resolve_project_write_segments(loaded, &staged_segments)?;
        let target_path = if filesystem_target {
            resolved.path
        } else {
            resolved.source_root.clone()
        };
        if resolved.owner == "adapter" {
            bail!(
                "Link target {} is adapter-owned and cannot be edited by package links",
                staged_segments.join(".")
            );
        }
        (
            target_path,
            resolved.source_root,
            resolved.owner.to_string(),
            resolved.consumed_segments,
            resolved.naming,
        )
    } else {
        let source_root = src_root.join(&target.service);
        (
            if filesystem_target {
                source_root.join(segments.iter().collect::<PathBuf>())
            } else {
                source_root.clone()
            },
            source_root,
            "sourceRoot".to_string(),
            1,
            link_project_naming(project_root)?,
        )
    };
    let source_is_file = source_root.is_file()
        || source_root
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|extension| {
                matches!(
                    extension.to_ascii_lowercase().as_str(),
                    "lua" | "luau" | "renium" | "rbxm" | "rbxmx" | "json" | "jsonc"
                )
            });
    if source_is_file
        && !(target_path == source_root
            && source_root
                .extension()
                .and_then(OsStr::to_str)
                .is_some_and(|extension| {
                    matches!(extension.to_ascii_lowercase().as_str(), "lua" | "luau")
                }))
    {
        bail!(
            "Link target {} is owned by file {} and has no writable settings store",
            staged_segments.join("."),
            source_root.display()
        );
    }
    let settings_file = (!source_is_file)
        .then(|| service_settings_path(&source_root))
        .filter(|path| allow_missing_store || path.is_file());
    let settings_output_file = if source_is_file {
        None
    } else {
        Some(service_settings_path(&source_root))
    };
    if !source_is_file && settings_file.is_none() {
        bail!(
            "Link target service {} has no Renium bytecode settings file for owner {} at {}. Pull from Studio once before applying links.",
            target.service,
            owner,
            service_settings_path(&source_root).display()
        );
    }
    Ok(LinkTargetStorage {
        target_path,
        source_root,
        settings_file,
        settings_output_file,
        consumed_segments,
        owner,
        naming,
        source_is_file,
        filesystem_target,
    })
}

fn link_target_document_selector(
    target: &ResolvedLinkTarget,
    document: &SettingsBytecode,
) -> Result<(String, Vec<String>, Vec<usize>)> {
    let storage = target
        .storage
        .as_ref()
        .context("Resolved link target has no ownership information")?;
    link_target_document_selector_parts(
        &target.service,
        &target.target_segments,
        &target.target_ordinals,
        storage,
        document,
    )
}

fn link_target_from_settings_id(
    target: &ResolvedLinkTarget,
    document: &SettingsBytecode,
    settings_id: &str,
) -> Option<LinkTargetRef> {
    let storage = target.storage.as_ref()?;
    let root = document
        .instances
        .iter()
        .find(|instance| instance.parent_index.is_none())?
        .name
        .clone();
    let index = document
        .instances
        .iter()
        .position(|instance| instance.settings_id == settings_id)?;
    let paths = build_editor_instance_paths(document, &root);
    let actual = paths.get(index)?.as_ref()?;

    let mut previous_path = vec![target.service.clone()];
    previous_path.extend(target.target_segments.iter().cloned());
    let mut previous_ordinals = vec![1];
    previous_ordinals.extend(target.target_ordinals.iter().copied());
    let prefix_len = storage.consumed_segments.checked_sub(1)?;
    if prefix_len > previous_path.len() || prefix_len > previous_ordinals.len() {
        return None;
    }

    let mut path = previous_path[..prefix_len].to_vec();
    path.extend(actual.path_segments.iter().cloned());
    if path.first().map(String::as_str) != Some(target.service.as_str()) {
        return None;
    }
    let mut ords = previous_ordinals[..prefix_len].to_vec();
    ords.extend(actual.path_ordinals.iter().copied());
    if ords.iter().all(|ordinal| *ordinal == 1) {
        ords.clear();
    }
    Some(LinkTargetRef {
        service: target.service.clone(),
        path,
        ords,
    })
}

fn link_target_document_selector_parts(
    service: &str,
    target_segments: &[String],
    target_ordinals: &[usize],
    storage: &LinkTargetStorage,
    document: &SettingsBytecode,
) -> Result<(String, Vec<String>, Vec<usize>)> {
    let root = document
        .instances
        .iter()
        .find(|instance| instance.parent_index.is_none())
        .map(|instance| instance.name.clone())
        .context("Link target settings store has no root instance")?;
    let mut global = vec![service.to_string()];
    global.extend(target_segments.iter().cloned());
    let mut global_ordinals = vec![1];
    global_ordinals.extend(target_ordinals.iter().copied());
    if storage.consumed_segments > global.len() {
        bail!(
            "Link ownership consumed more path segments than target {}",
            global.join(".")
        );
    }
    Ok((
        root,
        global[storage.consumed_segments..].to_vec(),
        global_ordinals[storage.consumed_segments..].to_vec(),
    ))
}

fn link_target_file_pairs_at(
    target: &LinkTargetRef,
    source_root: &Path,
    source_is_dir: bool,
    naming: &config::ProjectScriptNaming,
    target_path: &Path,
    containment_root: &Path,
    target_is_file: bool,
) -> Result<Vec<LinkFilePair>> {
    validate_filesystem_link_target_ref(target)?;
    ensure_existing_ancestor_inside(containment_root, target_path, "link target")?;
    if target_is_file {
        if source_is_dir {
            bail!(
                "A directory link source cannot replace direct file owner {}",
                target_path.display()
            );
        }
        let file_name = source_root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        infer_source_script(&file_name, naming).ok_or_else(|| {
            anyhow::anyhow!("link source is not a Lua script: {}", source_root.display())
        })?;
        return Ok(vec![LinkFilePair {
            mirror: target_path.to_path_buf(),
            canonical: source_root.to_path_buf(),
        }]);
    }
    if !source_is_dir {
        let file_name = source_root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (class_name, _, run_context) =
            infer_source_script(&file_name, naming).ok_or_else(|| {
                anyhow::anyhow!("link source is not a Lua script: {}", source_root.display())
            })?;
        let (_, leaf_suffix) = link_script_file_names(naming, class_name, run_context, &file_name)
            .ok_or_else(|| anyhow::anyhow!("unsupported script class {class_name}"))?;
        let leaf = target_path
            .file_name()
            .map(|name| name.to_string_lossy())
            .filter(|name| !name.is_empty())
            .context("Link target has no file name")?;
        let mirror = target_path.with_file_name(format!("{leaf}{leaf_suffix}"));
        ensure_existing_ancestor_inside(containment_root, &mirror, "link target file")?;
        return Ok(vec![LinkFilePair {
            mirror,
            canonical: source_root.to_path_buf(),
        }]);
    }

    let mut pairs = Vec::new();
    collect_link_files(
        source_root,
        target_path,
        naming,
        &HashSet::new(),
        &mut pairs,
    )?;
    let mut mirror_sources = HashMap::<String, &Path>::new();
    for pair in &pairs {
        ensure_existing_ancestor_inside(containment_root, &pair.mirror, "link target file")?;
        if let Some(previous) = mirror_sources.insert(path_key(&pair.mirror), &pair.canonical) {
            bail!(
                "Link source files {} and {} both map to {}",
                previous.display(),
                pair.canonical.display(),
                pair.mirror.display()
            );
        }
    }
    if pairs.is_empty() {
        bail!(
            "Link source directory contains no scripts recognized by this project's script naming: {}",
            source_root.display()
        );
    }
    Ok(pairs)
}

/// The scripts of a folder and where each goes below `target`. A folder inside
/// it with its own default.project.json is the instance that project describes.
fn collect_link_files(
    source: &Path,
    target: &Path,
    naming: &config::ProjectScriptNaming,
    mapped_elsewhere: &HashSet<String>,
    pairs: &mut Vec<LinkFilePair>,
) -> Result<()> {
    let mut entries = WalkDir::new(source).into_iter();
    while let Some(entry) = entries.next() {
        let entry =
            entry.with_context(|| format!("Failed to read link source {}", source.display()))?;
        let path = entry.path();
        let beside = path
            .strip_prefix(source)
            .ok()
            .and_then(Path::parent)
            .map_or_else(|| target.to_path_buf(), |parent| target.join(parent));
        if entry.depth() > 0 && mapped_elsewhere.contains(&path_key(path)) {
            if entry.file_type().is_dir() {
                entries.skip_current_dir();
            }
            continue;
        }
        if entry.file_type().is_dir() {
            if let Some(project) = config::default_project_in(path).filter(|_| entry.depth() > 0) {
                entries.skip_current_dir();
                let project = config::load_nested_project(&project)?;
                let folder = beside.join(config::nested_project_name(&project));
                let sources = config::project_target_source_mappings(&project, true)?;
                let mapped = sources.iter().map(|part| path_key(&part.source)).collect();
                for part in sources.iter().filter(|part| part.source.exists()) {
                    let target = folder.join(part.target.iter().collect::<PathBuf>());
                    collect_link_files(&part.source, &target, naming, &mapped, pairs)?;
                }
            }
            continue;
        }
        let file_name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let Some((class_name, leaf_name, run_context)) = infer_source_script(&file_name, naming)
        else {
            continue;
        };
        let Some((init_name, leaf_suffix)) =
            link_script_file_names(naming, class_name, run_context, &file_name)
        else {
            continue;
        };
        let renium_name = leaf_name
            .filter(|_| entry.depth() > 0)
            .map_or(init_name, |leaf_name| format!("{leaf_name}{leaf_suffix}"));
        pairs.push(LinkFilePair {
            mirror: beside.join(renium_name),
            canonical: path.to_path_buf(),
        });
    }
    Ok(())
}

fn link_script_file_names(
    naming: &config::ProjectScriptNaming,
    class_name: &str,
    run_context: Option<&str>,
    source_file_name: &str,
) -> Option<(String, String)> {
    let suffix = match class_name {
        "Script" if run_context.is_some_and(|value| value.eq_ignore_ascii_case("Client")) => {
            &naming.client_run_context_suffix
        }
        "Script" if run_context.is_some_and(|value| value.eq_ignore_ascii_case("Plugin")) => {
            &naming.plugin_suffix
        }
        "Script" => &naming.server_suffix,
        "LocalScript" => &naming.client_suffix,
        "ModuleScript" => &naming.module_suffix,
        _ => return None,
    };
    let extension = match naming.extension {
        config::ScriptExtensionPolicy::Lua => "lua",
        config::ScriptExtensionPolicy::Luau => "luau",
        config::ScriptExtensionPolicy::Preserve => source_file_name
            .rsplit_once('.')
            .map(|(_, extension)| extension)
            .filter(|extension| matches!(extension.to_ascii_lowercase().as_str(), "lua" | "luau"))
            .unwrap_or("luau"),
    };
    Some((
        format!("init{suffix}.{extension}"),
        format!("{suffix}.{extension}"),
    ))
}

/// The files a script or folder source has at a target.
fn mirror_files(
    project_root: &Path,
    target: &LinkTargetRef,
    storage: &LinkTargetStorage,
    source: &Path,
    source_is_dir: bool,
) -> Result<Vec<LinkFilePair>> {
    let containment_root = if storage.source_root.is_file() {
        storage.source_root.parent().unwrap_or(project_root)
    } else {
        &storage.source_root
    };
    link_target_file_pairs_at(
        target,
        source,
        source_is_dir,
        &storage.naming,
        &storage.target_path,
        containment_root,
        storage.source_is_file,
    )
}

fn resolve_link_targets(
    project_root: &Path,
    src_root: &Path,
    manifest: &LinkManifest,
    options: &LinkResolveOptions,
) -> Vec<ResolvedLinkTarget> {
    let broken: HashSet<String> = manifest.broken.iter().map(link_target_ref_key).collect();
    let mut resolved = Vec::new();
    for link in &manifest.links {
        if let Some(only) = &options.only_link
            && &link.id != only
        {
            continue;
        }
        let source = resolve_link_source(project_root, &link.source, options);
        for target in &link.targets {
            let key = link_target_ref_key(target);
            let segments = link_target_segments(target);
            let is_broken = broken.contains(&key);
            let mut entry = ResolvedLinkTarget {
                link_id: link.id.clone(),
                read_only: link.read_only,
                source_is_local: matches!(link.source, LinkSource::Local { .. }),
                resolved_ref: None,
                service: target.service.clone(),
                target_segments: segments,
                target_ordinals: link_target_ordinals(target),
                broken: is_broken,
                resolved: false,
                unresolved_reason: None,
                files: Vec::new(),
                package_source: None,
                source_path: None,
                storage: None,
            };
            let storage = match resolve_link_target_storage(
                project_root,
                src_root,
                target,
                !options.read_only,
                options.allow_missing_store,
            ) {
                Ok(storage) => storage,
                Err(error) => {
                    entry.unresolved_reason = Some(error.to_string());
                    resolved.push(entry);
                    continue;
                }
            };
            match &source {
                Ok((source_root, is_dir, resolved_ref)) => {
                    entry.resolved_ref.clone_from(resolved_ref);
                    entry.source_path = Some(source_root.clone());
                    if !is_dir && is_package_path(source_root) {
                        if storage.settings_file.is_some() {
                            entry.resolved = true;
                            entry.package_source = Some(source_root.clone());
                        } else {
                            entry.unresolved_reason = Some(format!(
                                "Package link target {}.{} has no writable bytecode settings store",
                                target.service,
                                link_target_segments(target).join(".")
                            ));
                        }
                    } else {
                        if link_target_ordinals(target)
                            .iter()
                            .any(|ordinal| *ordinal != 1)
                        {
                            entry.unresolved_reason = Some(format!(
                                "File and directory link target {}.{} cannot select duplicate sibling ordinals",
                                target.service,
                                link_target_segments(target).join(".")
                            ));
                        } else {
                            match mirror_files(project_root, target, &storage, source_root, *is_dir)
                            {
                                Ok(files) => {
                                    entry.resolved = true;
                                    entry.files = files;
                                }
                                Err(error) => entry.unresolved_reason = Some(error.to_string()),
                            }
                        }
                    }
                }
                Err(error) => entry.unresolved_reason = Some(error.to_string()),
            }
            entry.storage = Some(storage);
            resolved.push(entry);
        }
    }
    resolved
}

fn ensure_editor_container_path(
    document: &mut SettingsBytecode,
    service: &str,
    segments_after_service: &[String],
) -> Result<usize> {
    let root_index = editor_service_root_index(document, service).unwrap_or_else(|| {
        document.instances.push(SettingsBytecodeInstance::new(
            "editor:0".to_string(),
            service.to_string(),
            service.into(),
            None,
        ));
        document.instances.len() - 1
    });
    let mut current = root_index;
    for component in segments_after_service {
        if let Some(child) = editor_child_by_stem(document, current, component) {
            current = child;
            continue;
        }
        let class = container_class(&document.instances[current].class_name, component);
        let added = instance_api::add_instance(
            document,
            AddInstanceSpec::new(None, component.clone(), class.to_string(), Some(current)),
        )?;
        current = added.index;
    }
    Ok(current)
}

#[derive(Default)]
struct PackageIdentityMatches {
    by_package_index: HashMap<usize, String>,
    by_existing_index: HashMap<usize, String>,
}

pub(super) fn subtree_relative_indices(
    document: &SettingsBytecode,
    root: usize,
) -> HashMap<String, usize> {
    fn visit(
        document: &SettingsBytecode,
        children: &[Vec<usize>],
        index: usize,
        segments: &mut Vec<String>,
        ordinals: &mut Vec<usize>,
        output: &mut HashMap<String, usize>,
    ) {
        output.insert(instance_path_parts_key(segments, ordinals), index);
        let mut name_counts = HashMap::<String, usize>::new();
        for child in &children[index] {
            let name = document.instances[*child].name.clone();
            let ordinal = name_counts.entry(name.clone()).or_default();
            *ordinal += 1;
            segments.push(name);
            ordinals.push(*ordinal);
            visit(document, children, *child, segments, ordinals, output);
            segments.pop();
            ordinals.pop();
        }
    }

    let children = settings_children_by_parent(document);
    let mut output = HashMap::new();
    visit(
        document,
        &children,
        root,
        &mut Vec::new(),
        &mut Vec::new(),
        &mut output,
    );
    output
}

fn package_identity_matches(
    document: &SettingsBytecode,
    existing_root: usize,
    package: &SettingsBytecode,
    package_root: usize,
    preserve_root: bool,
) -> PackageIdentityMatches {
    let existing = subtree_relative_indices(document, existing_root);
    let incoming = subtree_relative_indices(package, package_root);
    let mut by_package_index = HashMap::new();
    let mut by_existing_index = HashMap::new();
    for (key, package_index) in incoming {
        let Some(existing_index) = existing.get(&key).copied() else {
            continue;
        };
        if key != instance_path_parts_key(&[], &[])
            && document.instances[existing_index].class_name
                != package.instances[package_index].class_name
        {
            continue;
        }
        if key == instance_path_parts_key(&[], &[])
            && !preserve_root
            && document.instances[existing_index].class_name
                != package.instances[package_index].class_name
        {
            continue;
        }
        let settings_id = document.instances[existing_index].settings_id.clone();
        by_package_index.insert(package_index, settings_id.clone());
        by_existing_index.insert(existing_index, settings_id);
    }
    PackageIdentityMatches {
        by_package_index,
        by_existing_index,
    }
}

fn prepare_external_package_references(
    document: &mut SettingsBytecode,
    removed: &HashSet<usize>,
    preserved: &HashMap<usize, String>,
    label: &str,
) -> Result<()> {
    fn normalize_ref(
        object: &mut Map<String, Value>,
        refs: &BytecodeCloneRefMap,
        removed: &HashSet<usize>,
        preserved: &HashMap<usize, String>,
        label: &str,
    ) -> Result<()> {
        let Some(index) = ref_old_index(object, refs) else {
            return Ok(());
        };
        if !removed.contains(&index) {
            return Ok(());
        }
        let settings_id = preserved.get(&index).with_context(|| {
            format!(
                "{label} replacement would remove externally referenced instance {}",
                refs.old_index_by_settings_id
                    .iter()
                    .find_map(|(settings_id, candidate)| {
                        (*candidate == index).then_some(settings_id.as_str())
                    })
                    .unwrap_or("unknown")
            )
        })?;
        for selector in SETTINGS_REFERENCE_SELECTOR_KEYS {
            object.remove(selector);
        }
        object.insert("settingsId".to_string(), Value::String(settings_id.clone()));
        Ok(())
    }

    fn visit(
        value: &mut Value,
        refs: &BytecodeCloneRefMap,
        removed: &HashSet<usize>,
        preserved: &HashMap<usize, String>,
        label: &str,
    ) -> Result<()> {
        match value {
            Value::Array(values) => {
                for value in values {
                    visit(value, refs, removed, preserved, label)?;
                }
            }
            Value::Object(object) => {
                if object.get("_type").and_then(Value::as_str) == Some("Ref") {
                    normalize_ref(object, refs, removed, preserved, label)?;
                    return Ok(());
                }
                if let Some(Value::Object(reference)) = object.get_mut("Ref") {
                    normalize_ref(reference, refs, removed, preserved, label)?;
                }
                for (key, value) in object.iter_mut() {
                    if key != "Ref" {
                        visit(value, refs, removed, preserved, label)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    let all_indices = (0..document.instances.len()).collect::<Vec<_>>();
    let identity = all_indices
        .iter()
        .copied()
        .map(|index| (index, index))
        .collect::<HashMap<_, _>>();
    let service = document_service_name(document)
        .unwrap_or_default()
        .to_string();
    let (segments, ordinals) = build_editor_instance_path_parts(document, &service);
    let mut refs = build_clone_ref_map(
        document,
        CloneRefMapInput {
            source_subtree: &all_indices,
            old_to_new_index: &identity,
            path_before: &path_at(&segments, &ordinals),
        },
    );
    // A reference whose path leads into another service names an instance
    // of that store, also when its id is the id of a replaced instance.
    refs.store_service = Some(service);
    for (index, instance) in document.instances.iter_mut().enumerate() {
        if removed.contains(&index) {
            continue;
        }
        for value in instance.properties.values_mut() {
            visit(value, &refs, removed, preserved, label)?;
        }
        for value in instance.attributes.values_mut() {
            visit(value, &refs, removed, preserved, label)?;
        }
    }
    Ok(())
}

fn prepare_package_replacement(
    document: &mut SettingsBytecode,
    subtree: &[usize],
    preserved: &HashMap<usize, String>,
    external_references: &HashSet<String>,
    label: &str,
) -> Result<()> {
    let preserved_ids = preserved
        .values()
        .map(String::as_str)
        .collect::<HashSet<_>>();
    if let Some(removed) = subtree.iter().copied().find(|index| {
        let settings_id = document.instances[*index].settings_id.as_str();
        !preserved_ids.contains(settings_id) && external_references.contains(settings_id)
    }) {
        return Err(ExternallyReferencedRemoval {
            label: label.to_string(),
            path: settings_instance_path(document, removed),
            id: document.instances[removed].settings_id.clone(),
        }
        .into());
    }
    prepare_external_package_references(
        document,
        &subtree.iter().copied().collect(),
        preserved,
        label,
    )
}

/// A package or Wally replacement that would drop an instance another store
/// still references; the apply names the link, the instance and the referrers.
#[derive(Debug)]
pub(crate) struct ExternallyReferencedRemoval {
    pub(crate) label: String,
    pub(crate) path: String,
    pub(crate) id: String,
}

impl std::fmt::Display for ExternallyReferencedRemoval {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} replacement would remove {} ({}), which another store still references",
            self.label, self.path, self.id
        )
    }
}

impl std::error::Error for ExternallyReferencedRemoval {}

/// The dotted path of an instance inside its service store.
pub(crate) fn settings_instance_path(document: &SettingsBytecode, index: usize) -> String {
    let mut names = Vec::new();
    let mut next = Some(index);
    while let Some(current) = next {
        let instance = &document.instances[current];
        names.push(instance.name.as_str());
        next = instance.parent_index;
    }
    names.reverse();
    names.join(".")
}

/// Instances in the other stores that reference `id`, as `store: path`.
pub(crate) fn external_reference_sources(
    documents: &HashMap<PathBuf, SettingsBytecode>,
    excluded: &Path,
    id: &str,
) -> Vec<String> {
    let excluded = exact_path_key(excluded);
    let excluded_service = loaded_store_service(documents, &excluded);
    let mut sources = Vec::new();
    for (path, document) in documents {
        if exact_path_key(path) == excluded {
            continue;
        }
        let service = document_service_name(document);
        let defined_locally = document
            .instances
            .iter()
            .any(|instance| instance.settings_id == id);
        for (index, instance) in document.instances.iter().enumerate() {
            let mut targets = Vec::new();
            for value in instance
                .properties
                .values()
                .chain(instance.attributes.values())
            {
                collect_reference_targets(value, &mut targets);
            }
            if targets.iter().any(|(target, target_service)| {
                target == id
                    && reference_leaves_store(defined_locally, service, target_service)
                    && reference_may_enter(target_service, excluded_service.as_deref())
            }) {
                sources.push(format!(
                    "{}: {}",
                    path.file_name().map_or_else(
                        || path.display().to_string(),
                        |name| name.to_string_lossy().into_owned()
                    ),
                    settings_instance_path(document, index)
                ));
            }
        }
    }
    sources.sort();
    sources
}

fn parse_ref_path(reference: &Map<String, Value>) -> Option<(Vec<String>, Option<Vec<usize>>)> {
    let segs = reference
        .get("pathSegments")?
        .as_array()?
        .iter()
        .map(|v| v.as_str().map(str::to_string))
        .collect::<Option<Vec<_>>>()?;
    let ords = reference
        .get("pathOrdinals")
        .and_then(Value::as_array)
        .and_then(|a| a.iter().map(|v| v.as_u64().map(|n| n as usize)).collect());
    Some((segs, ords))
}

pub(crate) fn describe_external_reference_refusal_in_project(
    error: anyhow::Error,
    src_root: &Path,
    documents: &HashMap<PathBuf, SettingsBytecode>,
    settings_file: &Path,
    link_target: &str,
) -> anyhow::Error {
    let Some(removal) = error.downcast_ref::<ExternallyReferencedRemoval>() else {
        return error;
    };
    let mut referrers = external_reference_sources(documents, settings_file, &removal.id);
    if referrers.is_empty()
        && let Some(target_doc) = documents.get(settings_file)
        && let Some(svc) = document_service_name(target_doc)
    {
        let excluded_key = exact_path_key(settings_file);
        let scan_doc = |path: &Path, doc: &SettingsBytecode, out: &mut Vec<String>| {
            let name = path.file_name().and_then(OsStr::to_str).unwrap_or_default();
            for (index, inst) in doc.instances.iter().enumerate() {
                let mut hit = false;
                for val in inst.properties.values().chain(inst.attributes.values()) {
                    crate::settings::bytecode::for_each_reference(val, &mut |r| {
                        hit |= parse_ref_path(r).is_some_and(|(s, o)| {
                            resolve_external_ref_indices(target_doc, svc, &s, o.as_deref())
                                .iter()
                                .any(|&i| target_doc.instances[i].settings_id == removal.id)
                        });
                    });
                }
                if hit {
                    out.push(format!("{name}: {}", settings_instance_path(doc, index)));
                }
            }
        };
        for (path, doc) in documents {
            if exact_path_key(path) != excluded_key {
                scan_doc(path, doc, &mut referrers);
            }
        }
        if referrers.is_empty()
            && let Ok(all_files) = collect_project_settings_files(src_root, std::iter::empty())
        {
            for path in all_files {
                let key = exact_path_key(&path);
                if key == excluded_key || documents.keys().any(|p| exact_path_key(p) == key) {
                    continue;
                }
                if let Ok(doc) = SettingsBytecode::read_file(&path) {
                    let mut pair = HashMap::from([
                        (path.clone(), doc),
                        (settings_file.to_path_buf(), target_doc.clone()),
                    ]);
                    let _ = canonicalize_loaded_settings_documents(&mut pair);
                    let found = external_reference_sources(&pair, settings_file, &removal.id);
                    if !found.is_empty() {
                        referrers.extend(found);
                    } else if let Some(d) = pair.get(&path) {
                        scan_doc(&path, d, &mut referrers);
                    }
                }
            }
        }
        referrers.sort();
        referrers.dedup();
    }
    let listed = if referrers.is_empty() {
        "a store that is not loaded".to_string()
    } else {
        referrers.join(", ")
    };
    anyhow::anyhow!(
        "Link {link_target}: applying the package would remove {} ({}), which is still referenced by {listed}. Move those references off the linked copy, or unlink it, then pull again",
        removal.path,
        removal.id
    )
}

/// The service a reference names explicitly, if any: a `Ref` whose
/// `pathSegments` start with a service points there even when the referring
/// store defines the same id itself.
fn reference_service(reference: &Map<String, Value>) -> Option<String> {
    reference
        .get("pathSegments")
        .and_then(Value::as_array)
        .and_then(|segments| segments.first())
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn collect_reference_targets(value: &Value, output: &mut Vec<(String, Option<String>)>) {
    match value {
        Value::Array(values) => {
            for value in values {
                collect_reference_targets(value, output);
            }
        }
        Value::Object(object) => {
            if object.get("_type").and_then(Value::as_str) == Some("Ref") {
                for selector in ["settingsId", "instanceId"] {
                    if let Some(value) = object.get(selector).and_then(Value::as_str) {
                        output.push((value.to_string(), reference_service(object)));
                    }
                }
                return;
            }
            if let Some(Value::Object(reference)) = object.get("Ref") {
                for selector in ["settingsId", "instanceId"] {
                    if let Some(value) = reference.get(selector).and_then(Value::as_str) {
                        output.push((value.to_string(), reference_service(reference)));
                    }
                }
            }
            for (key, value) in object {
                if key != "Ref" {
                    collect_reference_targets(value, output);
                }
            }
        }
        _ => {}
    }
}

fn document_service_name(document: &SettingsBytecode) -> Option<&str> {
    document
        .instances
        .iter()
        .find(|instance| instance.parent_index.is_none())
        .map(|instance| instance.name.as_str())
}

/// A reference stays inside its store when the store defines the id and the
/// reference names no other service; observation ids repeat across stores.
fn reference_leaves_store(
    defined_locally: bool,
    service: Option<&str>,
    target_service: &Option<String>,
) -> bool {
    !defined_locally
        || target_service
            .as_deref()
            .is_some_and(|target| service != Some(target))
}

/// The service of the store at `path` among the loaded stores.
fn loaded_store_service(
    documents: &HashMap<PathBuf, SettingsBytecode>,
    path: &str,
) -> Option<String> {
    let mut stores = documents.iter();
    let (file, document) = stores.find(|(candidate, _)| exact_path_key(candidate) == path)?;
    let above = crate::project::storage::names_above(file)
        .into_iter()
        .next();
    above.or_else(|| document_service_name(document).map(str::to_string))
}

/// Whether a reference that leaves its store can lead into the store of
/// `service`: it names that service, or none. A path into a third service
/// names an instance there, whatever id it carries.
fn reference_may_enter(target_service: &Option<String>, service: Option<&str>) -> bool {
    match (target_service.as_deref(), service) {
        (Some(target), Some(service)) => target == service,
        _ => true,
    }
}

fn referenced_settings_ids(document: &SettingsBytecode) -> HashSet<String> {
    fn collect(value: &Value, output: &mut HashSet<String>) {
        match value {
            Value::Array(values) => {
                for value in values {
                    collect(value, output);
                }
            }
            Value::Object(object) => {
                if object.get("_type").and_then(Value::as_str) == Some("Ref") {
                    for selector in ["settingsId", "instanceId"] {
                        if let Some(value) = object.get(selector).and_then(Value::as_str) {
                            output.insert(value.to_string());
                        }
                    }
                    return;
                }
                if let Some(Value::Object(reference)) = object.get("Ref") {
                    for selector in ["settingsId", "instanceId"] {
                        if let Some(value) = reference.get(selector).and_then(Value::as_str) {
                            output.insert(value.to_string());
                        }
                    }
                }
                for (key, value) in object {
                    if key != "Ref" {
                        collect(value, output);
                    }
                }
            }
            _ => {}
        }
    }

    let mut output = HashSet::new();
    for instance in &document.instances {
        for value in instance.properties.values() {
            collect(value, &mut output);
        }
        for value in instance.attributes.values() {
            collect(value, &mut output);
        }
    }
    output
}

/// Settings IDs that other stores reference and do not define themselves:
/// observation IDs such as `reconcile:24` repeat across stores, so a Ref that
/// resolves inside its own store is not a reference into this one, and
/// neither is one whose path leads into a third service.
fn referenced_settings_ids_outside(
    documents: &HashMap<PathBuf, SettingsBytecode>,
    excluded: &Path,
) -> HashSet<String> {
    let excluded = exact_path_key(excluded);
    let excluded_service = loaded_store_service(documents, &excluded);
    let excluded_service = excluded_service.as_deref();
    documents
        .iter()
        .filter(|(path, _)| exact_path_key(path) != excluded)
        .flat_map(|(_, document)| {
            let local = document
                .instances
                .iter()
                .map(|instance| instance.settings_id.clone())
                .collect::<HashSet<_>>();
            let service = document_service_name(document).map(str::to_string);
            let mut targets = Vec::new();
            for instance in &document.instances {
                for value in instance
                    .properties
                    .values()
                    .chain(instance.attributes.values())
                {
                    collect_reference_targets(value, &mut targets);
                }
            }
            targets
                .into_iter()
                .filter(move |(id, target_service)| {
                    reference_leaves_store(local.contains(id), service.as_deref(), target_service)
                        && reference_may_enter(target_service, excluded_service)
                })
                .map(|(id, _)| id)
        })
        .collect()
}

fn resolve_external_ref_indices(
    target_doc: &SettingsBytecode,
    service: &str,
    segments: &[String],
    ordinals: Option<&[usize]>,
) -> Vec<usize> {
    if segments.first().map(String::as_str) != Some(service) {
        return Vec::new();
    }
    if let Some(ords) = ordinals.filter(|ords| !ords.is_empty()) {
        let exact =
            crate::editor::paths::document_instance_path_matches(target_doc, segments, ords);
        if !exact.is_empty() {
            return exact.into_iter().map(|(index, _)| index).collect();
        }
    }
    crate::editor::paths::document_instance_path_matches(target_doc, segments, &[])
        .into_iter()
        .map(|(index, _)| index)
        .collect()
}

fn referenced_settings_ids_outside_files(
    src_root: &Path,
    documents: &HashMap<PathBuf, SettingsBytecode>,
    excluded: &Path,
    excluded_doc: &SettingsBytecode,
) -> Result<(HashSet<String>, BTreeSet<PathBuf>)> {
    let excluded_key = exact_path_key(excluded);
    let own_name = document_service_name(excluded_doc);
    let above = crate::project::storage::names_above(excluded);
    let excluded_service = above.first().map(String::as_str).or(own_name);
    let (mut output, mut stale_ref_stores) = (HashSet::new(), BTreeSet::new());
    let record_item = |path: &Path,
                       ids: &[String],
                       segs: Option<&[String]>,
                       ords: Option<&[usize]>,
                       out: &mut HashSet<String>,
                       stale: &mut BTreeSet<PathBuf>| {
        out.extend(ids.iter().cloned());
        let segs = segs.and_then(|segs| segs.strip_prefix(&above[..]));
        let ords = ords.map(|ords| ords.get(above.len()..).unwrap_or_default());
        if let (Some(svc), Some(segs)) = (own_name, segs) {
            let indices = resolve_external_ref_indices(excluded_doc, svc, segs, ords);
            let mut matched_id = false;
            for &i in &indices {
                let tid = &excluded_doc.instances[i].settings_id;
                out.insert(tid.clone());
                matched_id |= ids.iter().any(|id| id == tid);
            }
            if !indices.is_empty() && !matched_id {
                stale.insert(path.to_path_buf());
            }
        }
    };
    let record_doc = |path: &Path,
                      doc: &SettingsBytecode,
                      out: &mut HashSet<String>,
                      stale: &mut BTreeSet<PathBuf>| {
        let local: HashSet<&str> = doc
            .instances
            .iter()
            .map(|i| i.settings_id.as_str())
            .collect();
        let service = document_service_name(doc);
        for inst in &doc.instances {
            for val in inst.properties.values().chain(inst.attributes.values()) {
                crate::settings::bytecode::for_each_reference(val, &mut |r| {
                    let parsed = parse_ref_path(r);
                    let target_svc = parsed.as_ref().and_then(|(s, _)| s.first()).cloned();
                    if !reference_may_enter(&target_svc, excluded_service) {
                        return;
                    }
                    let ids: Vec<String> = ["settingsId", "instanceId"]
                        .into_iter()
                        .filter_map(|sel| r.get(sel).and_then(Value::as_str))
                        .filter(|id| {
                            reference_leaves_store(local.contains(id), service, &target_svc)
                        })
                        .map(str::to_string)
                        .collect();
                    let (s, o) = parsed
                        .as_ref()
                        .map_or((None, None), |(s, o)| (Some(s.as_slice()), o.as_deref()));
                    record_item(path, &ids, s, o, out, stale);
                });
            }
        }
    };
    for (path, doc) in documents {
        if exact_path_key(path) != excluded_key {
            record_doc(path, doc, &mut output, &mut stale_ref_stores);
        }
    }
    let loaded: HashSet<String> = documents.keys().map(|p| exact_path_key(p)).collect();
    for path in collect_project_settings_files(src_root, std::iter::empty())? {
        let key = exact_path_key(&path);
        if key == excluded_key || loaded.contains(&key) || !path.is_file() {
            continue;
        }
        let bytes =
            fs::read(&path).with_context(|| format!("Failed to read {}", path.display()))?;
        if crate::settings::bytecode::blocks::reads_in_blocks(&bytes) {
            let (_, refs) = crate::settings::bytecode::blocks::external_reference_targets(
                &bytes,
                excluded_service,
            )?;
            for item in refs {
                record_item(
                    &path,
                    &item.ids,
                    item.path_segments.as_deref(),
                    item.path_ordinals.as_deref(),
                    &mut output,
                    &mut stale_ref_stores,
                );
            }
        } else {
            let doc = crate::settings::bytecode::decode_settings_bytecode(&bytes)
                .with_context(|| format!("Failed to read {}", path.display()))?;
            record_doc(&path, &doc, &mut output, &mut stale_ref_stores);
        }
    }
    Ok((output, stale_ref_stores))
}

fn collect_project_settings_files(
    src_root: &Path,
    extras: impl IntoIterator<Item = PathBuf>,
) -> Result<Vec<PathBuf>> {
    let mut files = extras.into_iter().collect::<Vec<_>>();
    files.extend(crate::project::structural::store_paths(src_root)?.into_values());
    if src_root.is_dir() {
        let listing = Listing::of(src_root);
        let is_store = |file: &&PathBuf| {
            let name = file.file_name().and_then(OsStr::to_str);
            name.is_some_and(is_service_settings_file_name)
        };
        files.extend(
            listing
                .all_under(src_root)?
                .iter()
                .filter(is_store)
                .cloned(),
        );
    }
    files.sort_by_key(|path| exact_path_key(path));
    files.dedup_by(|left, right| exact_path_key(left) == exact_path_key(right));
    Ok(files)
}

/// Gives the references between the loaded stores the ids and paths of their
/// targets, and returns the stores that changed.
pub(crate) fn canonicalize_loaded_settings_documents(
    documents: &mut HashMap<PathBuf, SettingsBytecode>,
) -> Result<BTreeSet<PathBuf>> {
    let mut paths_by_service = BTreeMap::new();
    let mut by_service = BTreeMap::new();
    let mut placed = PlacedStores::default();
    for (path, document) in documents.drain() {
        let root = (document.instances.iter())
            .find(|instance| instance.parent_index.is_none())
            .with_context(|| format!("Settings store has no root: {}", path.display()))?;
        let mut names = crate::project::storage::names_above(&path);
        if !names.is_empty() {
            placed = PlacedStores::beside(&path);
        }
        names.push(root.name.clone());
        let service = names.join("/");
        if let Some(previous) = paths_by_service.insert(service.clone(), path.clone()) {
            bail!(
                "Multiple settings stores claim service {service}: {} and {}",
                previous.display(),
                path.display()
            );
        }
        by_service.insert(service, document);
    }
    let changed = canonicalize_settings_reference_documents(&mut by_service, &placed);
    let mut changed_paths = BTreeSet::new();
    for (service, document) in by_service {
        let path = paths_by_service
            .remove(&service)
            .context("Canonical settings store path disappeared")?;
        if changed.contains(&service) {
            changed_paths.insert(path.clone());
        }
        documents.insert(path, document);
    }
    Ok(changed_paths)
}

fn load_settings_documents(
    settings_files: &[PathBuf],
) -> Result<(
    HashMap<PathBuf, SettingsBytecode>,
    HashMap<PathBuf, PathBuf>,
)> {
    let mut documents = HashMap::with_capacity(settings_files.len());
    let mut outputs = HashMap::with_capacity(settings_files.len());
    for path in settings_files {
        documents.insert(
            path.clone(),
            SettingsBytecode::read_file(path)
                .with_context(|| format!("Failed to read {}", path.display()))?,
        );
        outputs.insert(path.clone(), path.clone());
    }
    canonicalize_loaded_settings_documents(&mut documents)?;
    Ok((documents, outputs))
}

fn ensure_settings_document(
    documents: &mut HashMap<PathBuf, SettingsBytecode>,
    outputs: &mut HashMap<PathBuf, PathBuf>,
    storage: &LinkTargetStorage,
    service: &str,
) {
    let Some(settings_file) = storage.settings_file.as_ref() else {
        return;
    };
    if documents.contains_key(settings_file) {
        return;
    }
    documents.insert(
        settings_file.clone(),
        SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![SettingsBytecodeInstance::new(
                "editor:0".to_string(),
                service.to_string(),
                service.to_string(),
                None,
            )],
        },
    );
    outputs.insert(
        settings_file.clone(),
        storage
            .settings_output_file
            .clone()
            .unwrap_or_else(|| settings_file.clone()),
    );
}

fn stage_settings_document_writes(
    documents: &HashMap<PathBuf, SettingsBytecode>,
    outputs: &HashMap<PathBuf, PathBuf>,
    writes: &mut BTreeMap<PathBuf, Vec<u8>>,
    removals: &mut Vec<PathBuf>,
) -> Result<()> {
    let mut settings_files = documents.keys().collect::<Vec<_>>();
    settings_files.sort_unstable();
    for settings_file in settings_files {
        let output_file = &outputs[settings_file];
        writes.insert(
            output_file.clone(),
            encode_settings_bytecode(&documents[settings_file])?,
        );
        if exact_path_key(output_file) != exact_path_key(settings_file) {
            removals.push(settings_file.clone());
        }
    }
    Ok(())
}

fn apply_preserved_subtree_identity(
    document: &mut SettingsBytecode,
    root: usize,
    preserved: &HashMap<String, String>,
) -> Result<()> {
    let by_key = subtree_relative_indices(document, root);
    let subtree = by_key.values().copied().collect::<HashSet<_>>();
    let desired = preserved.values().cloned().collect::<HashSet<_>>();
    let mut used = document
        .instances
        .iter()
        .enumerate()
        .filter_map(|(index, instance)| {
            (!subtree.contains(&index)).then_some(instance.settings_id.clone())
        })
        .collect::<HashSet<_>>();
    let mut remapped = HashMap::new();
    let mut seed = document.instances.len();
    let mut entries = by_key.into_iter().collect::<Vec<_>>();
    entries.sort_by_key(|(_, index)| *index);
    for (key, index) in entries {
        let old = document.instances[index].settings_id.clone();
        let next = if let Some(settings_id) = preserved.get(&key) {
            if used.contains(settings_id) {
                bail!("Preserved package settings id {settings_id} is already in use");
            }
            settings_id.clone()
        } else if !used.contains(&old) && !desired.contains(&old) {
            old.clone()
        } else {
            next_editor_settings_id_fast(&mut used, &mut seed)
        };
        used.insert(next.clone());
        if old != next {
            remapped.insert(old, next.clone());
            document.instances[index].settings_id = next;
        }
    }
    // The ids are those of this store's instances; a reference into another
    // service keeps the id its target has in that service's store.
    let service = document_service_name(document)
        .unwrap_or_default()
        .to_string();
    if !remapped.is_empty() {
        for instance in &mut document.instances {
            remap_store_reference_ids(&mut instance.properties, &remapped, &service);
            remap_store_reference_ids(&mut instance.attributes, &remapped, &service);
        }
    }
    let indices = document
        .instances
        .iter()
        .enumerate()
        .map(|(index, instance)| (instance.settings_id.clone(), index))
        .collect::<HashMap<_, _>>();
    for instance in &mut document.instances {
        reindex_store_reference_indices(&mut instance.properties, &indices, &service);
        reindex_store_reference_indices(&mut instance.attributes, &indices, &service);
    }
    Ok(())
}

const COPY_IDENTITY_PROPERTIES: [&str; 3] = ["UniqueId", "HistoryId", "ScriptGuid"];

fn capture_copy_identity_properties(
    document: &SettingsBytecode,
    identity: &PackageIdentityMatches,
) -> HashMap<String, Vec<(&'static str, Value)>> {
    let matched_ids: HashSet<&str> = identity
        .by_package_index
        .values()
        .map(String::as_str)
        .collect();
    let mut saved = HashMap::new();
    for instance in &document.instances {
        if !matched_ids.contains(instance.settings_id.as_str()) {
            continue;
        }
        let entries = COPY_IDENTITY_PROPERTIES
            .iter()
            .filter_map(|&key| {
                instance
                    .properties
                    .get(key)
                    .map(|value| (key, value.clone()))
            })
            .collect::<Vec<_>>();
        if !entries.is_empty() {
            saved.insert(instance.settings_id.clone(), entries);
        }
    }
    saved
}

fn apply_copy_identity_properties(
    properties: &mut Map<String, Value>,
    saved: Option<&Vec<(&'static str, Value)>>,
) {
    for key in COPY_IDENTITY_PROPERTIES {
        properties.remove(key);
    }
    if let Some(entries) = saved {
        for (key, value) in entries {
            properties.insert((*key).to_string(), value.clone());
        }
    }
}

fn materialize_package_root(
    document: &mut SettingsBytecode,
    service_dir: &Path,
    service: &str,
    package: &SettingsBytecode,
) -> Result<MaterializedPackage> {
    let roots = settings_root_indices(package);
    if roots.len() != 1 {
        bail!("link package must contain exactly one root instance");
    }
    let document_roots = settings_root_indices(document);
    if document_roots.len() != 1 {
        bail!("link target settings store must contain exactly one root instance");
    }
    let document_root = document_roots[0];
    let package_root = roots[0];
    let source_paths_before = build_editor_source_paths_by_index(document, service, service_dir);
    let removed = (0..document.instances.len()).collect::<Vec<_>>();
    let planned_removals =
        plan_editor_source_file_removals(service_dir, &source_paths_before, &removed)?;
    let root_name = document.instances[document_root].name.clone();
    let identity = package_identity_matches(document, document_root, package, package_root, true);
    let copy_identities = capture_copy_identity_properties(document, &identity);
    let package_indices = (0..package.instances.len()).collect::<Vec<_>>();
    let (package_path_segments, package_path_ordinals) =
        build_editor_instance_path_parts(package, "");
    let mut existing_ids = HashSet::new();
    let mut seed = fresh_id_start(document.instances.len());
    let mut new_index_by_pkg = HashMap::new();
    let mut new_settings_ids = Vec::with_capacity(package.instances.len());
    let mut instances = Vec::with_capacity(package.instances.len());
    for (package_index, instance) in package.instances.iter().enumerate() {
        let is_root = package_index == package_root;
        let parent_index = if is_root {
            None
        } else {
            let package_parent = instance
                .parent_index
                .context("link package contains another root instance")?;
            Some(
                *new_index_by_pkg
                    .get(&package_parent)
                    .context("link package is not in preorder (child precedes parent)")?,
            )
        };
        let settings_id = if let Some(settings_id) = identity
            .by_package_index
            .get(&package_index)
            .filter(|settings_id| !existing_ids.contains(*settings_id))
            .cloned()
        {
            existing_ids.insert(settings_id.clone());
            settings_id
        } else {
            next_editor_settings_id_fast(&mut existing_ids, &mut seed)
        };
        let new_index = instances.len();
        let mut properties = instance.properties.clone();
        apply_copy_identity_properties(&mut properties, copy_identities.get(&settings_id));
        instances.push(SettingsBytecodeInstance {
            settings_id: settings_id.clone(),
            name: if is_root {
                root_name.clone()
            } else {
                instance.name.clone()
            },
            class_name: instance.class_name.clone(),
            parent_index,
            properties,
            attributes: instance.attributes.clone(),
        });
        new_index_by_pkg.insert(package_index, new_index);
        new_settings_ids.push(settings_id);
    }
    let refs = build_clone_ref_map(
        package,
        CloneRefMapInput {
            source_subtree: &package_indices,
            old_to_new_index: &new_index_by_pkg,
            path_before: &path_at(&package_path_segments, &package_path_ordinals),
        },
    );
    for instance in &mut instances {
        remap_internal_clone_refs_in_record(&mut instance.properties, &refs);
        remap_internal_clone_refs_in_record(&mut instance.attributes, &refs);
    }
    document.instances = instances;
    let all = (0..document.instances.len()).collect::<Vec<_>>();
    pin_reference_indices_to_ids(document, &all);
    Ok(MaterializedPackage {
        removals: planned_removals,
        settings_ids: new_settings_ids,
        displaced: Vec::new(),
    })
}

#[derive(Clone, Copy)]
struct PackageMaterialization<'a> {
    service_dir: &'a Path,
    service: &'a str,
    target_segments: &'a [String],
    target_ordinals: &'a [usize],
    package_path: &'a Path,
    filesystem_target: bool,
    external_references: &'a HashSet<String>,
    /// Files under the target that no instance owns are moved here instead of
    /// refusing the apply; only shared links set it, because their source wins.
    displace_into: Option<&'a Path>,
}

struct MaterializedPackage {
    removals: Vec<PathBuf>,
    settings_ids: Vec<String>,
    displaced: Vec<(PathBuf, PathBuf)>,
}

fn materialize_package_target(
    document: &mut SettingsBytecode,
    request: PackageMaterialization<'_>,
) -> Result<MaterializedPackage> {
    let PackageMaterialization {
        service_dir,
        service,
        target_segments,
        target_ordinals,
        package_path,
        filesystem_target,
        external_references,
        displace_into,
    } = request;
    let package = SettingsBytecode::read_file(package_path)?;
    if package.instances.is_empty() {
        bail!("link package is empty: {}", package_path.display());
    }
    let package_roots = settings_root_indices(&package);
    if package_roots.len() != 1 {
        bail!("link package must contain exactly one root instance");
    }
    let package_root = package_roots[0];
    if target_segments.is_empty() {
        return materialize_package_root(document, service_dir, service, &package);
    }
    let (leaf, parent_segments) = target_segments
        .split_last()
        .context("link target is missing its leaf")?;
    let leaf = leaf.clone();
    let parent_ordinals = &target_ordinals[..target_ordinals.len().saturating_sub(1)];
    let parent_index = if parent_segments.is_empty() {
        editor_service_root_index(document, service)
            .with_context(|| format!("Link target service {service} was not found"))?
    } else if let Some(parent) = resolve_editor_instance_by_path_ordinals(
        document,
        service,
        parent_segments,
        parent_ordinals,
    ) {
        parent
    } else if parent_ordinals.iter().all(|ordinal| *ordinal == 1) {
        ensure_editor_container_path(document, service, parent_segments)?
    } else {
        bail!("Link target parent with duplicate-name ordinals was not found");
    };
    let leaf_ordinal = target_ordinals.last().copied().unwrap_or(1);
    let package_indices = (0..package.instances.len()).collect::<Vec<_>>();
    let (package_path_segments, package_path_ordinals) =
        build_editor_instance_path_parts(&package, "");

    let mut planned_removals = Vec::new();
    let mut identity = PackageIdentityMatches::default();
    let mut copy_identities = HashMap::new();
    let mut placement = None;
    let same_name_children = document
        .instances
        .iter()
        .enumerate()
        .filter(|(_, instance)| {
            instance.parent_index == Some(parent_index) && instance.name == leaf
        })
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    if leaf_ordinal > same_name_children.len() + 1 {
        bail!("Link target ordinal {leaf_ordinal} does not exist and cannot be created");
    }
    let existing = same_name_children.get(leaf_ordinal - 1).copied();
    let insertion_anchor = existing.and_then(|existing| {
        document
            .instances
            .iter()
            .enumerate()
            .filter(|(_, instance)| instance.parent_index == Some(parent_index))
            .skip_while(|(index, _)| *index != existing)
            .nth(1)
            .map(|(_, instance)| instance.settings_id.clone())
    });
    if let Some(existing) = existing {
        placement = model_placement_delta(document, existing, &package, package_root)?;
        let source_paths_before =
            build_editor_source_paths_by_index(document, service, service_dir);
        let children = settings_children_by_parent(document);
        let mut subtree = Vec::new();
        collect_settings_subtree_preorder(&children, existing, &mut subtree);
        identity = package_identity_matches(document, existing, &package, package_root, false);
        copy_identities = capture_copy_identity_properties(document, &identity);
        prepare_package_replacement(
            document,
            &subtree,
            &identity.by_existing_index,
            external_references,
            "Package",
        )?;
        let removed = instance_api::remove_instances_at_indices(document, &[existing], true)?;
        planned_removals.extend(plan_editor_source_file_removals(
            service_dir,
            &source_paths_before,
            &removed,
        )?);
    }

    let mut leaf_dir = service_dir.to_path_buf();
    for segment in parent_segments {
        leaf_dir.push(segment);
    }
    leaf_dir.push(&leaf);
    let mut displaced = Vec::new();
    if filesystem_target && leaf_ordinal == 1 && leaf_dir.exists() {
        ensure_existing_ancestor_inside(service_dir, &leaf_dir, "package target directory")?;
        if fs::symlink_metadata(&leaf_dir)?.file_type().is_symlink() {
            bail!(
                "Refusing to replace package target through directory symlink {}",
                leaf_dir.display()
            );
        }
        let unowned = unowned_target_files(&leaf_dir, &planned_removals)?;
        match (unowned.first(), displace_into) {
            (Some(file), None) => bail!(
                "Package target contains an unowned file that Renium will not delete: {}",
                file.display()
            ),
            (_, Some(destination)) => {
                for file in unowned {
                    let relative = file.strip_prefix(&leaf_dir).unwrap_or(&file).to_path_buf();
                    displaced.push((file, destination.join(relative)));
                }
            }
            (None, None) => {}
        }
    }

    let parent_index = resolve_editor_instance_by_path_ordinals(
        document,
        service,
        parent_segments,
        parent_ordinals,
    )
    .with_context(|| {
        format!(
            "Link target parent {} was not found",
            parent_segments.join(".")
        )
    })?;

    let mut existing_ids: HashSet<String> = document
        .instances
        .iter()
        .map(|instance| instance.settings_id.clone())
        .collect();
    let mut seed = fresh_id_start(document.instances.len());
    let mut new_index_by_pkg: HashMap<usize, usize> = HashMap::new();
    let mut new_settings_ids = Vec::new();

    for (pkg_index, instance) in package.instances.iter().enumerate() {
        let is_root = instance.parent_index.is_none();
        let parent_in_doc = match instance.parent_index {
            None => Some(parent_index),
            Some(pkg_parent) => Some(*new_index_by_pkg.get(&pkg_parent).ok_or_else(|| {
                anyhow::anyhow!("link package is not in preorder (child precedes parent)")
            })?),
        };
        let name = if is_root {
            leaf.clone()
        } else {
            instance.name.clone()
        };
        let settings_id = if let Some(settings_id) = identity
            .by_package_index
            .get(&pkg_index)
            .filter(|settings_id| !existing_ids.contains(*settings_id))
            .cloned()
        {
            existing_ids.insert(settings_id.clone());
            settings_id
        } else {
            next_editor_settings_id_fast(&mut existing_ids, &mut seed)
        };
        let new_index = document.instances.len();
        let mut properties = instance.properties.clone();
        apply_copy_identity_properties(&mut properties, copy_identities.get(&settings_id));
        document.instances.push(SettingsBytecodeInstance {
            settings_id: settings_id.clone(),
            name,
            class_name: instance.class_name.clone(),
            parent_index: parent_in_doc,
            properties,
            attributes: instance.attributes.clone(),
        });
        new_index_by_pkg.insert(pkg_index, new_index);
        new_settings_ids.push(settings_id);
    }

    let refs = build_clone_ref_map(
        &package,
        CloneRefMapInput {
            source_subtree: &package_indices,
            old_to_new_index: &new_index_by_pkg,
            path_before: &path_at(&package_path_segments, &package_path_ordinals),
        },
    );
    for doc_index in new_index_by_pkg.values() {
        let instance = &mut document.instances[*doc_index];
        remap_internal_clone_refs_in_record(&mut instance.properties, &refs);
        remap_internal_clone_refs_in_record(&mut instance.attributes, &refs);
    }
    let inserted = new_index_by_pkg.values().copied().collect::<Vec<_>>();
    pin_reference_indices_to_ids(document, &inserted);
    if let Some(placement) = placement {
        let indexes = new_index_by_pkg.values().copied().collect::<Vec<_>>();
        transform_linked_model(document, &indexes, placement, false)?;
    }

    if let Some(anchor) = insertion_anchor {
        let inserted = new_settings_ids.iter().cloned().collect::<HashSet<_>>();
        let parent_ids = document
            .instances
            .iter()
            .map(|instance| {
                (
                    instance.settings_id.clone(),
                    instance.parent_index.and_then(|index| {
                        document
                            .instances
                            .get(index)
                            .map(|parent| parent.settings_id.clone())
                    }),
                )
            })
            .collect::<HashMap<_, _>>();
        let mut block = Vec::new();
        let mut remaining = Vec::new();
        for instance in std::mem::take(&mut document.instances) {
            let parent_id = parent_ids.get(&instance.settings_id).cloned().flatten();
            let entry = (instance, parent_id);
            if inserted.contains(&entry.0.settings_id) {
                block.push(entry);
            } else {
                remaining.push(entry);
            }
        }
        let position = remaining
            .iter()
            .position(|(instance, _)| instance.settings_id == anchor)
            .unwrap_or(remaining.len());
        remaining.splice(position..position, block);
        let indices = remaining
            .iter()
            .enumerate()
            .map(|(index, (instance, _))| (instance.settings_id.clone(), index))
            .collect::<HashMap<_, _>>();
        // The indices are those of this store's instances; a reference into
        // another service has none, also when its id is one of the store's.
        let store_service = remaining
            .iter()
            .find(|(_, parent_id)| parent_id.is_none())
            .map(|(instance, _)| instance.name.clone())
            .unwrap_or_default();
        for (mut instance, parent_id) in remaining {
            instance.parent_index = parent_id.and_then(|id| indices.get(&id).copied());
            reindex_store_reference_indices(&mut instance.properties, &indices, &store_service);
            reindex_store_reference_indices(&mut instance.attributes, &indices, &store_service);
            document.instances.push(instance);
        }
    }

    Ok(MaterializedPackage {
        removals: planned_removals,
        settings_ids: new_settings_ids,
        displaced,
    })
}

/// Package-internal references come out of the clone remap as bare
/// `instanceIndex` values. A later reorder of the document rewrites indices
/// from settings ids and drops index-only references, so give each one its
/// target's settings id while the indices are still current.
fn pin_reference_indices_to_ids(document: &mut SettingsBytecode, indexes: &[usize]) {
    let ids = document
        .instances
        .iter()
        .map(|instance| instance.settings_id.clone())
        .collect::<Vec<_>>();
    for index in indexes {
        let Some(instance) = document.instances.get_mut(*index) else {
            continue;
        };
        for record in [&mut instance.properties, &mut instance.attributes] {
            crate::settings::bytecode::visit_reference_objects_mut(record, |object| {
                let has_text_id = ["settingsId", "instanceId"]
                    .into_iter()
                    .any(|key| object.get(key).and_then(Value::as_str).is_some());
                if has_text_id {
                    return;
                }
                if let Some(id) = object
                    .get("instanceIndex")
                    .and_then(crate::settings::bytecode::settings_reference_index)
                    .and_then(|index| ids.get(index))
                {
                    object.insert("settingsId".to_string(), Value::String(id.clone()));
                    object.remove("instanceIndex");
                }
            });
        }
    }
}

fn unowned_target_files(target_dir: &Path, owned: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let owned = owned
        .iter()
        .map(|path| exact_path_key(path))
        .collect::<HashSet<_>>();
    let mut unowned = Vec::new();
    for entry in WalkDir::new(target_dir).follow_links(false).min_depth(1) {
        let entry = entry.with_context(|| {
            format!("Failed to inspect package target {}", target_dir.display())
        })?;
        if entry.file_type().is_symlink() {
            bail!(
                "Refusing to replace package target containing symlink {}",
                entry.path().display()
            );
        }
        if entry.file_type().is_file() && !owned.contains(&exact_path_key(entry.path())) {
            unowned.push(entry.into_path());
        }
    }
    Ok(unowned)
}

fn target_subtree(
    document: &SettingsBytecode,
    service: &str,
    target_segments: &[String],
    target_ordinals: &[usize],
) -> Option<Vec<usize>> {
    let root = resolve_editor_instance_by_path_ordinals(
        document,
        service,
        target_segments,
        target_ordinals,
    )?;
    let mut subtree = Vec::new();
    collect_settings_subtree_preorder(&settings_children_by_parent(document), root, &mut subtree);
    Some(subtree)
}

/// Files on disk are a script's source when they exist, so read-only checks
/// compare the target with its script files read back into the store.
/// A copy of the document holding only what a link target comparison reads:
/// the chain from the service root to the target, the same-named siblings on
/// that chain (so ordinals still resolve), and the target's whole subtree.
/// Comparisons used to clone whole stores, which cost gigabytes on large
/// places.
fn prune_to_target(
    document: &SettingsBytecode,
    service: &str,
    target_segments: &[String],
    target_ordinals: &[usize],
) -> Option<SettingsBytecode> {
    let root = resolve_editor_instance_by_path_ordinals(
        document,
        service,
        target_segments,
        target_ordinals,
    )?;
    let children = settings_children_by_parent(document);
    let mut chain = Vec::new();
    let mut current = Some(root);
    while let Some(index) = current {
        chain.push(index);
        current = document.instances[index].parent_index;
    }
    chain.reverse();
    let mut keep = HashSet::new();
    for (depth, index) in chain.iter().enumerate() {
        keep.insert(*index);
        if let Some(next) = chain.get(depth + 1) {
            let name = &document.instances[*next].name;
            for sibling in &children[*index] {
                if document.instances[*sibling].name == *name {
                    keep.insert(*sibling);
                }
            }
        }
    }
    let mut subtree = Vec::new();
    collect_settings_subtree_preorder(&children, root, &mut subtree);
    keep.extend(subtree);
    let mut new_index = HashMap::with_capacity(keep.len());
    let mut instances = Vec::with_capacity(keep.len());
    for (index, instance) in document.instances.iter().enumerate() {
        if !keep.contains(&index) {
            continue;
        }
        new_index.insert(index, instances.len());
        let mut instance = instance.clone();
        instance.parent_index = instance
            .parent_index
            .and_then(|parent| new_index.get(&parent).copied());
        instances.push(instance);
    }
    Some(SettingsBytecode {
        version: document.version,
        instances,
    })
}

fn inline_target_sources(
    document: &SettingsBytecode,
    service: &str,
    service_dir: &Path,
    target_segments: &[String],
    target_ordinals: &[usize],
) -> Result<SettingsBytecode> {
    let read = |path: &Path| {
        let found = path.is_file().then(|| fs::read_to_string(path));
        (found.transpose()).with_context(|| format!("Failed to read {}", path.display()))
    };
    let target = (service, service_dir, target_segments, target_ordinals);
    inline_target_sources_read_by(document, target, &read)
}

fn inline_target_sources_read_by(
    document: &SettingsBytecode,
    (service, service_dir, target_segments, target_ordinals): (&str, &Path, &[String], &[usize]),
    read: &dyn Fn(&Path) -> Result<Option<String>>,
) -> Result<SettingsBytecode> {
    let Some(mut normalized) = prune_to_target(document, service, target_segments, target_ordinals)
    else {
        return Ok(SettingsBytecode {
            version: document.version,
            instances: Vec::new(),
        });
    };
    let document = &normalized.clone();
    let Some(subtree) = target_subtree(document, service, target_segments, target_ordinals) else {
        return Ok(normalized);
    };
    let source_paths = build_editor_source_paths_by_index(document, service, service_dir);
    for index in subtree {
        let Some(Some(source_path)) = source_paths.get(index) else {
            continue;
        };
        let Some(source) = read(source_path)? else {
            continue;
        };
        normalized.instances[index]
            .properties
            .insert("Source".to_string(), Value::String(source));
    }
    Ok(normalized)
}

fn stray_target_files(
    document: &SettingsBytecode,
    service: &str,
    service_dir: &Path,
    target_segments: &[String],
    target_ordinals: &[usize],
) -> Result<Vec<PathBuf>> {
    let target_dir = target_segments
        .iter()
        .fold(service_dir.to_path_buf(), |path, segment| {
            path.join(segment)
        });
    if target_ordinals.iter().any(|ordinal| *ordinal != 1) || !target_dir.is_dir() {
        return Ok(Vec::new());
    }
    let Some(subtree) = target_subtree(document, service, target_segments, target_ordinals) else {
        return Ok(Vec::new());
    };
    let source_paths = build_editor_source_paths_by_index(document, service, service_dir);
    let owned = subtree
        .into_iter()
        .filter_map(|index| source_paths.get(index).cloned().flatten())
        .collect::<Vec<_>>();
    unowned_target_files(&target_dir, &owned)
}

fn target_has_inline_scripts(
    document: &SettingsBytecode,
    service: &str,
    target_segments: &[String],
    target_ordinals: &[usize],
) -> bool {
    target_subtree(document, service, target_segments, target_ordinals)
        .into_iter()
        .flatten()
        .filter_map(|index| document.instances.get(index))
        .any(|instance| {
            is_lua_source_class(&instance.class_name)
                && instance.properties.get("Source").and_then(Value::as_str)
                    != Some(EXTERNAL_SOURCE_MARKER)
        })
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct LinkCFrame {
    pub(crate) position: [f64; 3],
    pub(crate) rotation: [[f64; 3]; 3],
}

impl From<&RbxCFrame> for LinkCFrame {
    fn from(place: &RbxCFrame) -> Self {
        let row = |row: &RbxVector3| [row.x, row.y, row.z].map(f64::from);
        let turn = &place.orientation;
        Self {
            position: row(&place.position),
            rotation: [row(&turn.x), row(&turn.y), row(&turn.z)],
        }
    }
}

impl From<LinkCFrame> for RbxCFrame {
    fn from(place: LinkCFrame) -> Self {
        let row = |[x, y, z]: [f64; 3]| RbxVector3::new(x as f32, y as f32, z as f32);
        let [x, y, z] = place.rotation.map(row);
        Self::new(row(place.position), RbxMatrix3::new(x, y, z))
    }
}

impl LinkCFrame {
    pub(crate) const IDENTITY: Self = Self {
        position: [0.0; 3],
        rotation: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
    };

    pub(crate) fn from_json(value: &Value) -> Option<Self> {
        let components = value
            .as_array()
            .or_else(|| value.as_object()?.get("components")?.as_array())?;
        if components.len() != 12 {
            return None;
        }
        let numbers = components
            .iter()
            .map(Value::as_f64)
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            position: [numbers[0], numbers[1], numbers[2]],
            rotation: orthonormalized([
                [numbers[3], numbers[4], numbers[5]],
                [numbers[6], numbers[7], numbers[8]],
                [numbers[9], numbers[10], numbers[11]],
            ]),
        })
    }

    /// Turned so that its X axis (`axis` 0) or its Y axis (1) points along
    /// `direction`; the other one of the two stays as near as it can. None for
    /// no direction, or a Y axis along the X axis.
    pub(crate) fn with_axis(self, axis: usize, direction: [f64; 3]) -> Option<Self> {
        let length = direction.iter().map(|part| part * part).sum::<f64>().sqrt();
        if length < 1e-6 {
            return None;
        }
        let column = |index: usize| [0, 1, 2].map(|row: usize| self.rotation[row][index]);
        let direction = direction.map(|part| part / length);
        let other = column(1 - axis);
        let along = (0..3).map(|row| direction[row] * other[row]).sum::<f64>();
        let (right, up) = match (axis, along.abs() > 1.0 - 1e-6) {
            (0, true) => (direction, column(0).map(|part| -part * along.signum())),
            (0, false) => (direction, other),
            (_, true) => return None,
            (_, false) => (other, direction),
        };
        let rotation = [0, 1, 2].map(|row: usize| [right[row], up[row], 0.0]);
        Some(Self {
            rotation: orthonormalized(rotation),
            ..self
        })
    }

    pub(crate) fn inverse(self) -> Self {
        let rotation = [
            [
                self.rotation[0][0],
                self.rotation[1][0],
                self.rotation[2][0],
            ],
            [
                self.rotation[0][1],
                self.rotation[1][1],
                self.rotation[2][1],
            ],
            [
                self.rotation[0][2],
                self.rotation[1][2],
                self.rotation[2][2],
            ],
        ];
        let rotated = multiply_vector(rotation, self.position);
        Self {
            position: [-rotated[0], -rotated[1], -rotated[2]],
            rotation,
        }
    }

    pub(crate) fn then(self, other: Self) -> Self {
        let rotated = multiply_vector(self.rotation, other.position);
        Self {
            position: [
                rotated[0] + self.position[0],
                rotated[1] + self.position[1],
                rotated[2] + self.position[2],
            ],
            rotation: multiply_rotation(self.rotation, other.rotation),
        }
    }

    /// Whether each number of the two is within `reach` of the other's.
    pub(crate) fn is_near(self, other: Self, reach: f64) -> bool {
        let numbers = |of: Self| {
            of.position
                .into_iter()
                .chain(of.rotation.into_iter().flatten())
        };
        (numbers(self).zip(numbers(other))).all(|(own, other)| (own - other).abs() < reach)
    }

    pub(crate) fn to_json(self, quantize: bool) -> Value {
        let normalize = |value: f64| {
            let value = match value.abs() < 1e-9 {
                true => 0.0,
                false => f64::from(value as f32),
            };
            if quantize {
                (value * 10_000.0).round() / 10_000.0
            } else {
                value
            }
        };
        json!({
            "_type": "CFrame",
            "components": [
                normalize(self.position[0]),
                normalize(self.position[1]),
                normalize(self.position[2]),
                normalize(self.rotation[0][0]),
                normalize(self.rotation[0][1]),
                normalize(self.rotation[0][2]),
                normalize(self.rotation[1][0]),
                normalize(self.rotation[1][1]),
                normalize(self.rotation[1][2]),
                normalize(self.rotation[2][0]),
                normalize(self.rotation[2][1]),
                normalize(self.rotation[2][2]),
            ],
        })
    }
}

/// Saved rotations drift from orthonormal by float32 noise, and a transform
/// built from them by transposition spreads that drift to every part it
/// moves, growing with each propagation. Rebuilds the matrix from its right
/// vector so moved models are placed by proper rotations.
pub(crate) fn orthonormalized(rotation: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let column = |index: usize| [rotation[0][index], rotation[1][index], rotation[2][index]];
    let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let normalized = |a: [f64; 3]| {
        let length = dot(a, a).sqrt();
        (length > 1e-12).then(|| [a[0] / length, a[1] / length, a[2] / length])
    };
    let Some(right) = normalized(column(0)) else {
        return rotation;
    };
    let up = column(1);
    let along = dot(up, right);
    let Some(up) = normalized([
        up[0] - along * right[0],
        up[1] - along * right[1],
        up[2] - along * right[2],
    ]) else {
        return rotation;
    };
    let back = [
        right[1] * up[2] - right[2] * up[1],
        right[2] * up[0] - right[0] * up[2],
        right[0] * up[1] - right[1] * up[0],
    ];
    if dot(back, column(2)) < 0.0 {
        return rotation;
    }
    [
        [right[0], up[0], back[0]],
        [right[1], up[1], back[1]],
        [right[2], up[2], back[2]],
    ]
}

fn multiply_vector(rotation: [[f64; 3]; 3], vector: [f64; 3]) -> [f64; 3] {
    [
        rotation[0][0] * vector[0] + rotation[0][1] * vector[1] + rotation[0][2] * vector[2],
        rotation[1][0] * vector[0] + rotation[1][1] * vector[1] + rotation[1][2] * vector[2],
        rotation[2][0] * vector[0] + rotation[2][1] * vector[1] + rotation[2][2] * vector[2],
    ]
}

fn multiply_rotation(left: [[f64; 3]; 3], right: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let mut output = [[0.0; 3]; 3];
    for row in 0..3 {
        for column in 0..3 {
            output[row][column] = (0..3)
                .map(|index| left[row][index] * right[index][column])
                .sum();
        }
    }
    output
}

pub(crate) fn linked_model_property(class_name: &str) -> Result<Option<&'static str>> {
    let database =
        rbx_reflection_database::get().context("Roblox reflection database is unavailable")?;
    Ok(
        if rbx_reflection_class_is_a(database, class_name, "BasePart") {
            Some("CFrame")
        } else if rbx_reflection_class_is_a(database, class_name, "Model") {
            Some("WorldPivot")
        } else {
            None
        },
    )
}

pub(crate) fn instance_link_cframe(
    instance: &SettingsBytecodeInstance,
) -> Result<Option<LinkCFrame>> {
    let Some(property) = linked_model_property(&instance.class_name)? else {
        return Ok(None);
    };
    Ok(stored_place(instance, property).and_then(LinkCFrame::from_json))
}

/// The place an instance holds; a Model that came from a model file holds it
/// under the name of the file.
fn stored_place<'a>(instance: &'a SettingsBytecodeInstance, property: &str) -> Option<&'a Value> {
    let properties = &instance.properties;
    (properties.get(property)).or_else(|| {
        properties
            .get("WorldPivotData")
            .filter(|_| property == "WorldPivot")
    })
}

/// Gives an instance the place `place`, under one name.
pub(crate) fn set_stored_place(
    instance: &mut SettingsBytecodeInstance,
    property: &str,
    place: Value,
) {
    if property == "WorldPivot" {
        instance.properties.remove("WorldPivotData");
    }
    instance.properties.insert(property.to_string(), place);
}

fn model_placement_delta(
    document: &SettingsBytecode,
    existing_root: usize,
    package: &SettingsBytecode,
    package_root: usize,
) -> Result<Option<LinkCFrame>> {
    Ok(
        placement_anchors(document, existing_root, package, package_root)?
            .map(|(existing, source)| existing.then(source.inverse())),
    )
}

/// The pair of CFrames that place the same model part in the target and in
/// the package: the roots' pivots, or the first shared descendant with one.
fn placement_anchors(
    document: &SettingsBytecode,
    existing_root: usize,
    package: &SettingsBytecode,
    package_root: usize,
) -> Result<Option<(LinkCFrame, LinkCFrame)>> {
    let database =
        rbx_reflection_database::get().context("Roblox reflection database is unavailable")?;
    if !rbx_reflection_class_is_a(
        database,
        &document.instances[existing_root].class_name,
        "Model",
    ) || !rbx_reflection_class_is_a(
        database,
        &package.instances[package_root].class_name,
        "Model",
    ) {
        return Ok(None);
    }

    let direct = instance_link_cframe(&document.instances[existing_root])?
        .zip(instance_link_cframe(&package.instances[package_root])?);
    let anchors = if direct.is_some() {
        direct
    } else {
        let existing = subtree_relative_indices(document, existing_root);
        let incoming = subtree_relative_indices(package, package_root);
        let mut keys = incoming.keys().collect::<Vec<_>>();
        keys.sort_unstable();
        keys.into_iter().find_map(|key| {
            let package_index = incoming[key];
            let existing_index = *existing.get(key)?;
            instance_link_cframe(&document.instances[existing_index])
                .ok()
                .flatten()
                .zip(
                    instance_link_cframe(&package.instances[package_index])
                        .ok()
                        .flatten(),
                )
        })
    };
    Ok(anchors)
}

/// Moves the parts and the pivots at `indexes`, and returns those moved.
pub(crate) fn transform_linked_model(
    document: &mut SettingsBytecode,
    indexes: &[usize],
    transform: LinkCFrame,
    quantize: bool,
) -> Result<Vec<usize>> {
    let mut moved = Vec::new();
    for index in indexes {
        let Some(instance) = document.instances.get_mut(*index) else {
            continue;
        };
        let Some(property) = linked_model_property(&instance.class_name)? else {
            continue;
        };
        // A part without a stored CFrame stands at the origin.
        let current = match stored_place(instance, property) {
            Some(stored) => LinkCFrame::from_json(stored),
            None => (property == "CFrame").then_some(LinkCFrame::IDENTITY),
        };
        let Some(current) = current else {
            continue;
        };
        set_stored_place(
            instance,
            property,
            transform.then(current).to_json(quantize),
        );
        moved.push(*index);
    }
    Ok(moved)
}

fn package_target_matches(
    document: &SettingsBytecode,
    service: &str,
    target_segments: &[String],
    target_ordinals: &[usize],
    package: &SettingsBytecode,
    package_fingerprint: &str,
) -> Result<bool> {
    let Some(pruned) = prune_to_target(document, service, target_segments, target_ordinals) else {
        return Ok(false);
    };
    let document = &pruned;
    if package_target_fingerprint(document, service, target_segments, target_ordinals)?.as_deref()
        == Some(package_fingerprint)
    {
        return Ok(true);
    }
    let normalized =
        placement_normalized_pair(document, service, target_segments, target_ordinals, package)?;
    let (document, package) = match &normalized {
        Some((target, package)) => (target, package),
        None => (document, package),
    };
    let target_text = target_fingerprint_text(document, service, target_segments, target_ordinals)?;
    let package_text = package_fingerprint_text(package)?;
    Ok(fingerprint_texts_match(
        target_text.as_deref(),
        &package_text,
    ))
}

/// Comparison of two fingerprint texts where CFrame values may differ by
/// float noise: a model placed elsewhere comes back through rigid transforms
/// built from float32 rotations at world coordinates of thousands of studs,
/// which moves parts by a few millimetres.
fn fingerprint_texts_match(target: Option<&str>, package: &str) -> bool {
    let Some(target) = target else {
        return false;
    };
    let target_lines = target.lines().collect::<Vec<_>>();
    let mut exact: HashMap<&str, usize> = HashMap::new();
    let mut package_count = 0usize;
    for line in package.lines() {
        package_count += 1;
        *exact.entry(line).or_default() += 1;
    }
    if target_lines.len() != package_count {
        return false;
    }
    let mut leftovers = Vec::new();
    for line in &target_lines {
        match exact.get_mut(line) {
            Some(count) if *count > 0 => *count -= 1,
            _ => leftovers.push(*line),
        }
    }
    if leftovers.is_empty() {
        return true;
    }
    let mut remaining: HashMap<&str, Vec<&str>> = HashMap::new();
    for (line, count) in exact {
        if count > 0 {
            remaining
                .entry(fingerprint_line_head(line))
                .or_default()
                .extend(std::iter::repeat_n(line, count));
        }
    }
    leftovers.iter().all(|line| {
        let Some(candidates) = remaining.get_mut(fingerprint_line_head(line)) else {
            return false;
        };
        let Some(position) = candidates
            .iter()
            .position(|candidate| fingerprint_lines_match(line, candidate))
        else {
            return false;
        };
        candidates.swap_remove(position);
        true
    })
}

fn fingerprint_line_head(line: &str) -> &str {
    line.split(";properties=").next().unwrap_or(line)
}

fn fingerprint_lines_match(left: &str, right: &str) -> bool {
    let Some((left_head, left_props, left_attrs)) = split_fingerprint_line(left) else {
        return false;
    };
    let Some((right_head, right_props, right_attrs)) = split_fingerprint_line(right) else {
        return false;
    };
    left_head == right_head
        && json_values_close(&left_props, &right_props)
        && json_values_close(&left_attrs, &right_attrs)
}

fn split_fingerprint_line(line: &str) -> Option<(&str, Value, Value)> {
    let (head, rest) = line.split_once(";properties=")?;
    let (properties, attributes) = rest.rsplit_once(";attributes=")?;
    Some((
        head,
        serde_json::from_str(properties).ok()?,
        serde_json::from_str(attributes).ok()?,
    ))
}

fn json_values_close(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Object(left), Value::Object(right)) => {
            if left.get("_type") == Some(&Value::String("CFrame".to_string()))
                && right.get("_type") == Some(&Value::String("CFrame".to_string()))
                && let (Some(Value::Array(a)), Some(Value::Array(b))) =
                    (left.get("components"), right.get("components"))
                && a.len() == 12
                && b.len() == 12
            {
                return a.iter().zip(b).enumerate().all(|(index, (x, y))| {
                    match (x.as_f64(), y.as_f64()) {
                        (Some(x), Some(y)) => (x - y).abs() <= if index < 3 { 0.02 } else { 0.001 },
                        _ => x == y,
                    }
                });
            }
            left.len() == right.len()
                && left.iter().all(|(key, value)| {
                    right
                        .get(key)
                        .is_some_and(|other| json_values_close(value, other))
                })
        }
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right)
                    .all(|(value, other)| json_values_close(value, other))
        }
        _ => left == right,
    }
}

/// A linked model may sit elsewhere in the consumer place. Moves the target
/// back onto the package's placement and quantizes both sides so they can be
/// compared; None when the target is missing or is not a placed model.
fn placement_normalized_pair(
    document: &SettingsBytecode,
    service: &str,
    target_segments: &[String],
    target_ordinals: &[usize],
    package: &SettingsBytecode,
) -> Result<Option<(SettingsBytecode, SettingsBytecode)>> {
    let Some(existing_root) = resolve_editor_instance_by_path_ordinals(
        document,
        service,
        target_segments,
        target_ordinals,
    ) else {
        return Ok(None);
    };
    let package_roots = settings_root_indices(package);
    if package_roots.len() != 1 {
        return Ok(None);
    }
    let Some((existing_anchor, package_anchor)) =
        placement_anchors(document, existing_root, package, package_roots[0])?
    else {
        return Ok(None);
    };
    let mut normalized_target = document.clone();
    let children = settings_children_by_parent(&normalized_target);
    let mut target_subtree = Vec::new();
    collect_settings_subtree_preorder(&children, existing_root, &mut target_subtree);
    transform_linked_model(
        &mut normalized_target,
        &target_subtree,
        existing_anchor.inverse(),
        true,
    )?;
    let mut normalized_package = package.clone();
    let package_indexes = (0..normalized_package.instances.len()).collect::<Vec<_>>();
    transform_linked_model(
        &mut normalized_package,
        &package_indexes,
        package_anchor.inverse(),
        true,
    )?;
    Ok(Some((normalized_target, normalized_package)))
}

/// Instances inside the fingerprinted subtree, named by their path below the
/// subtree root with sibling ordinals, so a reference keeps the same text when
/// Studio hands children back in another order.
struct PackageFingerprintRefs {
    lookup: BytecodeCloneRefMap,
    path_by_index: HashMap<usize, String>,
    ordinal_by_index: HashMap<usize, usize>,
    /// The fingerprint shape before `FINGERPRINT_VERSION`, kept so a lock
    /// written by an earlier build can still say whether its target changed.
    legacy: bool,
}

fn package_fingerprint_refs(
    document: &SettingsBytecode,
    subtree: &[usize],
    legacy: bool,
) -> PackageFingerprintRefs {
    let all_indices = (0..document.instances.len()).collect::<Vec<_>>();
    let identity = all_indices
        .iter()
        .copied()
        .map(|index| (index, index))
        .collect::<HashMap<_, _>>();
    let (path_segments, path_ordinals) = build_editor_instance_path_parts(document, "");
    PackageFingerprintRefs {
        lookup: build_clone_ref_map(
            document,
            CloneRefMapInput {
                source_subtree: &all_indices,
                old_to_new_index: &identity,
                path_before: &path_at(&path_segments, &path_ordinals),
            },
        ),
        path_by_index: relative_fingerprint_paths(subtree, &path_segments, &path_ordinals),
        ordinal_by_index: subtree
            .iter()
            .copied()
            .enumerate()
            .map(|(ordinal, index)| (index, ordinal))
            .collect(),
        legacy,
    }
}

fn relative_fingerprint_paths(
    subtree: &[usize],
    path_segments: &EditorPathSegments,
    path_ordinals: &EditorPathOrdinals,
) -> HashMap<usize, String> {
    let root_depth = subtree
        .first()
        .and_then(|root| path_segments.get(*root))
        .and_then(Option::as_ref)
        .map_or(0, Vec::len);
    subtree
        .iter()
        .copied()
        .enumerate()
        .map(|(ordinal, index)| {
            let segments = path_segments.get(index).and_then(Option::as_ref);
            let ordinals = path_ordinals.get(index).and_then(Option::as_ref);
            let path = match (segments, ordinals) {
                (Some(segments), Some(ordinals))
                    if segments.len() >= root_depth && ordinals.len() == segments.len() =>
                {
                    serde_json::to_string(&(&segments[root_depth..], &ordinals[root_depth..]))
                        .unwrap_or_else(|_| format!("#{ordinal}"))
                }
                _ => format!("#{ordinal}"),
            };
            (index, path)
        })
        .collect()
}

fn push_package_fingerprint_json(
    value: &Value,
    refs: &PackageFingerprintRefs,
    out: &mut String,
) -> Result<()> {
    let held = crate::settings::held::resolve(value);
    let value: &Value = &held;
    match value {
        Value::Object(map) => push_package_fingerprint_map(map, refs, out)?,
        Value::Array(items) => {
            out.push('[');
            for (position, item) in items.iter().enumerate() {
                if position > 0 {
                    out.push(',');
                }
                push_package_fingerprint_json(item, refs, out)?;
            }
            out.push(']');
        }
        _ => out.push_str(&serde_json::to_string(value)?),
    }
    Ok(())
}

fn push_package_fingerprint_map(
    map: &Map<String, Value>,
    refs: &PackageFingerprintRefs,
    out: &mut String,
) -> Result<()> {
    if map.get("_type").and_then(Value::as_str) == Some("Ref")
        && let Some(index) = ref_old_index(map, &refs.lookup)
        && refs.push_reference(index, out)?
    {
        return Ok(());
    }
    out.push('{');
    let mut keys = map.keys().collect::<Vec<_>>();
    keys.sort_unstable();
    for (position, key) in keys.into_iter().enumerate() {
        if position > 0 {
            out.push(',');
        }
        out.push_str(&serde_json::to_string(key)?);
        out.push(':');
        let child = &map[key];
        if key == "Ref"
            && let Value::Object(reference) = child
            && let Some(index) = ref_old_index(reference, &refs.lookup)
            && refs.push_reference(index, out)?
        {
            continue;
        }
        push_package_fingerprint_json(child, refs, out)?;
    }
    out.push('}');
    Ok(())
}

fn push_instance_subtree_fingerprint(
    document: &SettingsBytecode,
    children_by_parent: &[Vec<usize>],
    root_index: usize,
    root_marker: &str,
    refs: &PackageFingerprintRefs,
    out: &mut String,
) -> Result<()> {
    let mut relative_path = Vec::new();
    let mut stack = vec![(root_index, 0usize)];
    while let Some((index, parent_depth)) = stack.pop() {
        let Some(instance) = document.instances.get(index) else {
            continue;
        };
        relative_path.truncate(parent_depth);
        relative_path.push(if index == root_index && parent_depth == 0 {
            root_marker.to_string()
        } else {
            instance.name.clone()
        });
        out.push_str("path=");
        out.push_str(&serde_json::to_string(&relative_path)?);
        out.push_str(";class=");
        out.push_str(&serde_json::to_string(&instance.class_name)?);
        out.push_str(";properties=");
        let properties = if refs.legacy {
            legacy_fingerprint_relevant(&instance.properties)
        } else {
            fingerprint_relevant(&instance.class_name, &instance.properties)
        };
        push_package_fingerprint_map(&properties, refs, out)?;
        out.push_str(";attributes=");
        if refs.legacy {
            push_package_fingerprint_map(&instance.attributes, refs, out)?;
        } else {
            push_package_fingerprint_map(&fingerprint_attributes(&instance.attributes), refs, out)?;
        }
        out.push('\n');

        if let Some(children) = children_by_parent.get(index) {
            for child_index in children.iter().rev().copied() {
                stack.push((child_index, relative_path.len()));
            }
        }
    }
    Ok(())
}

/// An empty BinaryString is what the engine writes for an unset blob
/// (SerializedOverrides on a Model); stores drop it on one side and keep it
/// on the other, so it never counts as a difference. Engine identities
/// (UniqueId, HistoryId, ScriptGuid), fields Studio recomputes after a load
/// (migration flags, cached mesh bounds, collision hulls, aero data) and values
/// at the class default belong to each copy; Studio hands script sources back
/// with LF line endings and tags in collection order whatever the package used.
fn fingerprint_ignored(class_name: &str, key: &str, value: &Value) -> bool {
    if crate::settings::equivalence::reconciliation_property_is_metadata(key, value)
        || crate::settings::equivalence::reconciliation_property_is_derived(key)
        || matches!(
            key,
            "ScriptGuid" | crate::rbx::encode::COLLISION_HULL_PROPERTY | "AeroMeshData"
        )
    {
        return true;
    }
    if value.get("_type") == Some(&Value::String("BinaryString".to_string()))
        && value.get("base64").and_then(Value::as_str) == Some("")
    {
        return true;
    }
    if value
        .as_object()
        .is_some_and(|object| object.len() == 1 && object.get("_type") == Some(&json!("Ref")))
    {
        return true;
    }
    cached_reflection_default(class_name, key).is_some_and(|default| {
        crate::settings::equivalence::reconciliation_values_equal(value, &default, false)
            || json_values_close(value, &default)
    })
}

impl PackageFingerprintRefs {
    fn push_reference(&self, index: usize, out: &mut String) -> Result<bool> {
        if self.legacy {
            let Some(ordinal) = self.ordinal_by_index.get(&index) else {
                return Ok(false);
            };
            out.push_str("{\"_type\":\"Ref\",\"packageOrdinal\":");
            out.push_str(&ordinal.to_string());
        } else {
            let Some(path) = self.path_by_index.get(&index) else {
                return Ok(false);
            };
            out.push_str("{\"_type\":\"Ref\",\"packagePath\":");
            out.push_str(&serde_json::to_string(path)?);
        }
        out.push('}');
        Ok(true)
    }
}

fn legacy_fingerprint_relevant(properties: &Map<String, Value>) -> Map<String, Value> {
    properties
        .iter()
        .filter(|(_, value)| {
            !(value.get("_type") == Some(&Value::String("BinaryString".to_string()))
                && value.get("base64").and_then(Value::as_str) == Some(""))
        })
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

fn cached_reflection_default(class_name: &str, key: &str) -> Option<Value> {
    thread_local! {
        static DEFAULTS: std::cell::RefCell<HashMap<(String, String), Option<Value>>> =
            std::cell::RefCell::new(HashMap::new());
    }
    DEFAULTS.with(|defaults| {
        defaults
            .borrow_mut()
            .entry((class_name.to_string(), key.to_string()))
            .or_insert_with(|| {
                let database = rbx_reflection_database::get().ok()?;
                crate::settings::equivalence::reflection_default_settings_value(
                    database, class_name, key,
                )
            })
            .clone()
    })
}

fn fingerprint_value(key: &str, value: &Value) -> Value {
    match value {
        Value::String(source) if key == "Source" && source.contains('\r') => {
            Value::String(source.replace("\r\n", "\n"))
        }
        Value::Array(tags) if key == "Tags" && tags.iter().all(Value::is_string) => {
            let mut tags = tags.clone();
            tags.sort_unstable_by(|left, right| left.as_str().cmp(&right.as_str()));
            tags.dedup();
            Value::Array(tags)
        }
        Value::Object(object)
            if matches!(
                object.get("_type").and_then(Value::as_str),
                Some("Int32" | "Int64" | "Float32" | "Float64")
            ) && object.len() == 2
                && object.get("value").is_some_and(Value::is_number) =>
        {
            object["value"].clone()
        }
        _ => value.clone(),
    }
}

fn fingerprint_relevant(class_name: &str, properties: &Map<String, Value>) -> Map<String, Value> {
    properties
        .iter()
        .map(|(key, value)| (key.clone(), fingerprint_value(key, value)))
        .filter(|(key, value)| !fingerprint_ignored(class_name, key, value))
        .collect()
}

fn fingerprint_attributes(attributes: &Map<String, Value>) -> Map<String, Value> {
    attributes
        .iter()
        .filter(|(key, _)| !crate::settings::equivalence::is_engine_managed_attribute(key))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// Fingerprints carry a format version so a lock written by an older build
/// is not read as an edited target after an upgrade.
const FINGERPRINT_VERSION: &str = "2:";

pub(super) fn fingerprint_is_current(fingerprint: &str) -> bool {
    fingerprint.starts_with(FINGERPRINT_VERSION)
}

fn package_document_fingerprint(package: &SettingsBytecode) -> Result<String> {
    Ok(format!(
        "{FINGERPRINT_VERSION}{}",
        fnv1a_hex(package_fingerprint_text(package)?.as_bytes())
    ))
}

fn package_fingerprint_text(package: &SettingsBytecode) -> Result<String> {
    let children_by_parent = settings_children_by_parent(package);
    let mut out = String::new();
    let roots = package
        .instances
        .iter()
        .enumerate()
        .filter_map(|(index, instance)| instance.parent_index.is_none().then_some(index))
        .collect::<Vec<_>>();
    let mut subtree = Vec::new();
    for root_index in &roots {
        collect_settings_subtree_preorder(&children_by_parent, *root_index, &mut subtree);
    }
    let refs = package_fingerprint_refs(package, &subtree, false);
    for (ordinal, root_index) in roots.into_iter().enumerate() {
        push_instance_subtree_fingerprint(
            package,
            &children_by_parent,
            root_index,
            &format!("#root{ordinal}"),
            &refs,
            &mut out,
        )?;
    }
    Ok(out)
}

/// Names the first instance whose fingerprint line differs between a link
/// target and its package: the relative path, the class, and the differing
/// stretch of the two property blobs.
pub(crate) fn package_target_difference(
    document: &SettingsBytecode,
    service: &str,
    target_segments: &[String],
    target_ordinals: &[usize],
    package: &SettingsBytecode,
) -> Result<Option<String>> {
    let Some(pruned) = prune_to_target(document, service, target_segments, target_ordinals) else {
        return Ok(Some("target is missing".to_string()));
    };
    let document = &pruned;
    let normalized =
        placement_normalized_pair(document, service, target_segments, target_ordinals, package)?;
    let (document, package) = match &normalized {
        Some((target, package)) => (target, package),
        None => (document, package),
    };
    let Some(target) =
        target_fingerprint_text(document, service, target_segments, target_ordinals)?
    else {
        return Ok(Some("target is missing".to_string()));
    };
    let package_text = package_fingerprint_text(package)?;
    if fingerprint_texts_match(Some(&target), &package_text) {
        return Ok(None);
    }
    let target_lines = target.lines().collect::<Vec<_>>();
    let package_lines = package_text.lines().collect::<Vec<_>>();
    if target_lines.len() != package_lines.len() {
        return Ok(Some(format!(
            "target has {} instances, package {}",
            target_lines.len(),
            package_lines.len()
        )));
    }
    let package_set = package_lines.iter().copied().collect::<HashSet<_>>();
    let target_set = target_lines.iter().copied().collect::<HashSet<_>>();
    let mut package_by_head: HashMap<&str, Vec<&str>> = HashMap::new();
    for line in &package_lines {
        if !target_set.contains(line) {
            package_by_head
                .entry(fingerprint_line_head(line))
                .or_default()
                .push(line);
        }
    }
    let unmatched = target_lines
        .iter()
        .filter(|line| {
            !package_set.contains(*line)
                && !package_by_head
                    .get(fingerprint_line_head(line))
                    .is_some_and(|candidates| {
                        candidates
                            .iter()
                            .any(|candidate| fingerprint_lines_match(line, candidate))
                    })
        })
        .copied()
        .collect::<Vec<_>>();
    if let Some(line) = unmatched.first() {
        return Ok(Some(format!(
            "{} of {} instances differ; first: {}",
            unmatched.len(),
            target_lines.len(),
            describe_fingerprint_difference(line, &package_lines, "target", "package")
        )));
    }
    if let Some(line) = package_lines
        .iter()
        .find(|line| !target_set.contains(*line))
    {
        return Ok(Some(describe_fingerprint_difference(
            line,
            &target_lines,
            "package",
            "target",
        )));
    }
    Ok(None)
}

fn describe_fingerprint_difference(
    line: &str,
    others: &[&str],
    side: &str,
    other_side: &str,
) -> String {
    let prefix = line.split(";properties=").next().unwrap_or(line);
    let Some(other) = others.iter().find(|candidate| {
        candidate.starts_with(prefix) && candidate[prefix.len()..].starts_with(';')
    }) else {
        return format!("{side} only: {prefix}");
    };
    let (Some((_, props, attrs)), Some((_, other_props, other_attrs))) =
        (split_fingerprint_line(line), split_fingerprint_line(other))
    else {
        return format!("{prefix}: {side} and {other_side} differ");
    };
    let mut parts = Vec::new();
    for (label, left, right) in [
        ("property", &props, &other_props),
        ("attribute", &attrs, &other_attrs),
    ] {
        let (Value::Object(left), Value::Object(right)) = (left, right) else {
            continue;
        };
        let mut keys = left.keys().chain(right.keys()).collect::<Vec<_>>();
        keys.sort_unstable();
        keys.dedup();
        for key in keys {
            let (a, b) = (left.get(key), right.get(key));
            if a != b {
                let show = |value: Option<&Value>| {
                    value.map_or("absent".to_string(), |value| {
                        let text = value.to_string();
                        text.chars().take(160).collect()
                    })
                };
                parts.push(format!(
                    "{label} {key}: {side} {} vs {other_side} {}",
                    show(a),
                    show(b)
                ));
            }
            if parts.len() >= 3 {
                break;
            }
        }
    }
    if parts.is_empty() {
        return format!("{prefix}: {side} and {other_side} differ");
    }
    format!("{prefix}: {}", parts.join("; "))
}

fn target_fingerprint_text(
    document: &SettingsBytecode,
    service: &str,
    target_segments: &[String],
    target_ordinals: &[usize],
) -> Result<Option<String>> {
    target_fingerprint_text_with(document, service, target_segments, target_ordinals, false)
}

/// The fingerprint an earlier build stored in the link lock, without the
/// version prefix, so an upgraded `lk` can still tell an edited target apart.
pub(super) fn legacy_package_target_fingerprint(
    document: &SettingsBytecode,
    service: &str,
    target_segments: &[String],
    target_ordinals: &[usize],
) -> Result<Option<String>> {
    Ok(
        target_fingerprint_text_with(document, service, target_segments, target_ordinals, true)?
            .map(|text| fnv1a_hex(text.as_bytes())),
    )
}

fn target_fingerprint_text_with(
    document: &SettingsBytecode,
    service: &str,
    target_segments: &[String],
    target_ordinals: &[usize],
    legacy: bool,
) -> Result<Option<String>> {
    let Some(root_index) = resolve_editor_instance_by_path_ordinals(
        document,
        service,
        target_segments,
        target_ordinals,
    ) else {
        return Ok(None);
    };
    let children_by_parent = settings_children_by_parent(document);
    let mut subtree = Vec::new();
    collect_settings_subtree_preorder(&children_by_parent, root_index, &mut subtree);
    let refs = package_fingerprint_refs(document, &subtree, legacy);
    let mut out = String::new();
    push_instance_subtree_fingerprint(
        document,
        &children_by_parent,
        root_index,
        "#root0",
        &refs,
        &mut out,
    )?;
    Ok(Some(out))
}

fn package_target_fingerprint(
    document: &SettingsBytecode,
    service: &str,
    target_segments: &[String],
    target_ordinals: &[usize],
) -> Result<Option<String>> {
    Ok(
        target_fingerprint_text(document, service, target_segments, target_ordinals)?
            .map(|text| format!("{FINGERPRINT_VERSION}{}", fnv1a_hex(text.as_bytes()))),
    )
}

fn package_target_settings_ids(
    document: &SettingsBytecode,
    service: &str,
    target_segments: &[String],
    target_ordinals: &[usize],
) -> Vec<String> {
    let Some(root_index) = resolve_editor_instance_by_path_ordinals(
        document,
        service,
        target_segments,
        target_ordinals,
    ) else {
        return Vec::new();
    };
    let children_by_parent = settings_children_by_parent(document);
    let mut subtree = Vec::new();
    collect_settings_subtree_preorder(&children_by_parent, root_index, &mut subtree);
    subtree
        .into_iter()
        .filter_map(|index| document.instances.get(index))
        .map(|instance| instance.settings_id.clone())
        .collect()
}

#[derive(Default)]
pub(crate) struct LinkEnforcement {
    mirror_to_canonical: HashMap<String, (PathBuf, bool)>,
    canonical_to_mirrors: HashMap<String, Vec<PathBuf>>,
    pub(crate) read_only_packages: Vec<ReadOnlyPackageEnforcement>,
    pub(crate) file_values: crate::project::config::FileValues,
    active: bool,
}

#[cfg(test)]
thread_local! {
    /// Read-only package files decoded on this thread by `build_link_enforcement`.
    pub(crate) static READ_ONLY_PACKAGE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) struct ReadOnlyPackageEnforcement {
    pub(crate) link_id: String,
    pub(crate) service: String,
    pub(crate) target_segments: Vec<String>,
    pub(crate) target_ordinals: Vec<usize>,
    pub(crate) expected_fingerprint: String,
    pub(crate) package: Option<std::sync::Arc<SettingsBytecode>>,
}

/// Whether a read-only link target in the files still matches its package:
/// the same comparison `lk --check` makes (sources inlined, the target
/// pruned to the package's shape, placement normalized for placed models),
/// so a push guard and a status never disagree. The caller canonicalizes its
/// documents once before checking targets, keeps the package snapshot that
/// produced the expected fingerprint, and reads the scripts of what it pushes.
/// Without a package, compare fingerprints.
pub(crate) fn read_only_target_current(
    document: &SettingsBytecode,
    target: &ReadOnlyPackageEnforcement,
    service_dir: &Path,
    read: &dyn Fn(&Path) -> Result<Option<String>>,
) -> Result<bool> {
    let (service, target_segments) = (target.service.as_str(), &target.target_segments[..]);
    let (target_ordinals, expected_fingerprint) = (
        &target.target_ordinals[..],
        target.expected_fingerprint.as_str(),
    );
    let at = (service, service_dir, target_segments, target_ordinals);
    let inlined = inline_target_sources_read_by(document, at, read)?;
    if let Some(package) = target.package.as_deref() {
        return package_target_matches(
            &inlined,
            service,
            target_segments,
            target_ordinals,
            package,
            expected_fingerprint,
        );
    }
    let current = package_target_fingerprint(&inlined, service, target_segments, target_ordinals)?;
    Ok(current.as_deref() == Some(expected_fingerprint))
}

impl ReadOnlyPackageEnforcement {
    fn edit_refusal(&self) -> anyhow::Error {
        anyhow::anyhow!(
            "Cannot edit read-only link \"{}\" at {}.{}. Use --override-packages to replace it intentionally.",
            self.link_id,
            self.service,
            self.target_segments.join(".")
        )
    }
}

/// A path and its ordinals below the service, whether or not they start
/// with the service itself.
fn service_relative_path<'a>(
    service: &str,
    path_segments: &'a [String],
    path_ordinals: &'a [usize],
) -> (&'a [String], &'a [usize]) {
    let service_prefixed = path_segments.first().map(String::as_str) == Some(service);
    let relative = if service_prefixed {
        &path_segments[1..]
    } else {
        path_segments
    };
    let ordinal_offset =
        usize::from(service_prefixed && path_ordinals.len() == path_segments.len());
    (
        relative,
        &path_ordinals[ordinal_offset.min(path_ordinals.len())..],
    )
}

impl LinkEnforcement {
    pub(crate) fn is_active(&self) -> bool {
        self.active
    }

    pub(crate) fn has_read_only_packages(&self) -> bool {
        !self.read_only_packages.is_empty()
    }

    pub(crate) fn touches_services(&self, services: &[String]) -> bool {
        self.read_only_packages
            .iter()
            .any(|target| services.iter().any(|service| service == &target.service))
    }

    pub(crate) fn has_read_only_mirrors(&self) -> bool {
        self.mirror_to_canonical
            .values()
            .any(|(_, read_only)| *read_only)
    }

    pub(crate) fn read_only_package_for_path(
        &self,
        service: &str,
        path_segments: &[String],
        path_ordinals: &[usize],
    ) -> Option<&ReadOnlyPackageEnforcement> {
        let (relative, ordinals) = service_relative_path(service, path_segments, path_ordinals);
        self.read_only_packages.iter().find(|target| {
            target.service == service
                && selector_starts_with(
                    relative,
                    ordinals,
                    &target.target_segments,
                    &target.target_ordinals,
                )
        })
    }

    pub(crate) fn reject_read_only_package_path(
        &self,
        service: &str,
        path_segments: &[String],
        path_ordinals: &[usize],
    ) -> Result<()> {
        match self.read_only_package_for_path(service, path_segments, path_ordinals) {
            Some(target) => Err(target.edit_refusal()),
            None => Ok(()),
        }
    }

    /// Refuses removing, renaming or moving the instance at the path when it
    /// is at or inside a read-only package, or holds one: the package's path
    /// would no longer lead to it.
    pub(crate) fn reject_read_only_package_subtree(
        &self,
        service: &str,
        path_segments: &[String],
        path_ordinals: &[usize],
    ) -> Result<()> {
        self.reject_read_only_package_path(service, path_segments, path_ordinals)?;
        let (relative, ordinals) = service_relative_path(service, path_segments, path_ordinals);
        let held = self.read_only_packages.iter().find(|target| {
            target.service == service
                && selector_starts_with(
                    &target.target_segments,
                    &target.target_ordinals,
                    relative,
                    ordinals,
                )
        });
        match held {
            Some(target) => Err(target.edit_refusal()),
            None => Ok(()),
        }
    }

    /// Whether `path` is the root of a read-only package whose package holds
    /// no PackageLink at its root (`lkp --share` strips it): unlinking the
    /// Roblox package there brings the copy back to its package.
    pub(crate) fn unlink_matches_package(
        &self,
        service: &str,
        path_segments: &[String],
        path_ordinals: &[usize],
    ) -> bool {
        let Some(target) = self.read_only_package_for_path(service, path_segments, path_ordinals)
        else {
            return false;
        };
        let depth = path_segments.len()
            - usize::from(path_segments.first().map(String::as_str) == Some(service));
        depth == target.target_segments.len()
            && target.package.as_deref().is_some_and(|package| {
                settings_root_indices(package).first().is_some_and(|root| {
                    !package.instances.iter().any(|instance| {
                        instance.parent_index == Some(*root) && instance.class_name == "PackageLink"
                    })
                })
            })
    }
}

/// What the read-only links of a project say of a push, which is where their
/// copies are, and what the packages among them hold, which a pull puts back
/// into the files. The text of a linked script file reaches the project's own
/// files with `lk` and is compared there.
pub(crate) fn read_only_link_inputs(
    project_root: &Path,
    src_root: &Path,
    cache_override: Option<&Path>,
    override_packages: bool,
) -> Result<(Value, Value)> {
    let manifest_path = link_manifest_path(project_root, Path::new("renium-link.json"));
    let Ok(manifest_bytes) = fs::read(&manifest_path) else {
        return Ok((Value::Null, Value::Null));
    };
    let manifest_hash = Value::from(crate::system::files::sha256_hex(&manifest_bytes));
    if override_packages {
        return Ok((manifest_hash, Value::Null));
    }
    let manifest = read_link_manifest(&manifest_path)?;
    let broken: HashSet<String> = manifest.broken.iter().map(link_target_ref_key).collect();
    let has_read_only = manifest.links.iter().any(|link| {
        link.read_only
            && link
                .targets
                .iter()
                .any(|target| !broken.contains(&link_target_ref_key(target)))
    });
    if !has_read_only {
        return Ok((Value::Null, Value::Null));
    }
    let src_root = absolutize_under(project_root, src_root);
    let options = LinkResolveOptions {
        cache_dir: resolve_link_cache_dir(project_root, &manifest, cache_override)?,
        ..LinkResolveOptions::default()
    };
    let mut packages = BTreeMap::<String, Option<String>>::new();
    let lock = link_lock_path(project_root);
    for target in resolve_link_targets(project_root, &src_root, &manifest, &options) {
        if target.broken || !target.read_only {
            continue;
        }
        // The lock tells what a link has whose source cannot be reached.
        for path in (target.package_source.iter()).chain((!target.resolved).then_some(&lock)) {
            packages.entry(link_path_key(path)).or_insert_with(|| {
                fs::read(path)
                    .ok()
                    .map(|bytes| crate::system::files::sha256_hex(&bytes))
            });
        }
    }
    Ok((manifest_hash, json!(packages)))
}

/// The enforcement of the read-only packages alone, which are all that a store
/// has to know of: their scripts have no files, and edits of them are refused.
/// A link to script files whose source is missing stops nothing here.
pub(crate) fn build_package_enforcement(
    project_root: &Path,
    src_root: &Path,
) -> Result<LinkEnforcement> {
    enforcement_of(project_root, src_root, None, |link| {
        link.read_only
            && match &link.source {
                LinkSource::Local { path } => is_package_path(Path::new(path)),
                _ => true,
            }
    })
}

pub(crate) fn build_loaded_package_enforcement(
    loaded: &config::LoadedProject,
    override_packages: bool,
) -> Result<LinkEnforcement> {
    if override_packages {
        return Ok(LinkEnforcement::default());
    }
    build_package_enforcement(&loaded.root, &loaded.project.source_root)
}

/// The path of each instance a script file stands for, from its service on.
pub(crate) fn instances_of_script(
    loaded: &config::LoadedProject,
    file: &Path,
) -> Result<Vec<PathBuf>> {
    let naming = config::project_script_naming(&loaded.project);
    let staged = config::project_source_to_staged_relatives(loaded, file)?.into_iter();
    let instances = staged.map(|staged| {
        let name = staged.file_name().and_then(OsStr::to_str);
        match name.and_then(|name| infer_source_script(name, &naming)) {
            Some((_, Some(stem), _)) => staged.with_file_name(stem),
            _ => staged,
        }
    });
    Ok(instances.collect())
}

/// Refuses an edit of a script file that the last `rbx lk` wrote as the
/// read-only copy of a link. The lock names those files, so it holds whether
/// or not the sources of the links can be read now.
pub(crate) fn refuse_read_only_copy(loaded: &config::LoadedProject, file: &Path) -> Result<()> {
    let project_root = loaded.root.as_path();
    let manifest_path = link_manifest_path(project_root, Path::new("renium-link.json"));
    if !manifest_path.exists() {
        return Ok(());
    }
    let manifest = read_link_manifest(&manifest_path)?;
    let lock = read_link_lock(project_root)?;
    let broken: HashSet<String> = manifest.broken.iter().map(link_target_ref_key).collect();
    let shown = link_mirror_lock_key(project_root, file);
    let instances = instances_of_script(loaded, file)?;
    let within = |target: &LinkTargetRef| {
        let mut path = PathBuf::from(&target.service);
        path.extend(link_target_segments(target));
        instances.iter().any(|instance| instance.starts_with(&path))
    };
    for link in manifest.links.iter().filter(|link| link.read_only) {
        let Some(entry) = lock.entries.get(&link.id) else {
            continue;
        };
        let copied = link.targets.iter().any(|target| {
            let key = link_target_ref_key(target);
            let written = |entry: &LinkTargetLockEntry| {
                let mut files = entry.files.keys();
                files.any(|file| path_key(Path::new(file)) == path_key(Path::new(&shown)))
            };
            let package = format!("package:{key}");
            !broken.contains(&key)
                && (entry.targets.get(&key).is_some_and(written)
                    || entry.files.contains_key(&package) && within(target))
        });
        if !copied {
            continue;
        }
        let rbx = rbx_for(project_root);
        let own = format!(
            "`{rbx} lkb --link {}` makes its copies yours to edit",
            link.id
        );
        let LinkSource::Local { path } = &link.source else {
            bail!(
                "{shown} is a read-only copy from {}, and `rbx lk` puts that text back; {own}",
                link.source.summary()
            );
        };
        let source = resolve_local_link_path(project_root, path);
        if is_package_path(&source) {
            bail!(
                "{shown} is part of a read-only copy of the package {path}, and `rbx lk` puts that text back; edit it where the package is packed from, or {own}"
            );
        }
        let below = file
            .ancestors()
            .filter_map(|above| file.strip_prefix(above).ok())
            .filter(|below| !below.as_os_str().is_empty() && source.join(below).is_file())
            .last();
        let source = below.map_or(source.clone(), |below| source.join(below));
        let source = link_mirror_lock_key(project_root, &source);
        if !project_root.join(&source).exists() {
            bail!(
                "{shown} is a read-only copy of {source}, which is missing; put that file back, or {own}"
            );
        }
        bail!(
            "{shown} is a read-only copy of {source}, and `rbx lk` puts that text back; edit that file, then `{rbx} lk` updates its copies"
        );
    }
    Ok(())
}

fn link_path_key(path: &Path) -> String {
    path_key(&strip_extended_prefix(path.to_path_buf()))
}

pub(crate) fn build_link_enforcement(
    project_root: &Path,
    src_root: &Path,
    cache_override: Option<&Path>,
) -> Result<LinkEnforcement> {
    enforcement_of(project_root, src_root, cache_override, |_| true)
}

/// What is said of a link that cannot be reached: `copies` stay as they are,
/// and all else goes on.
fn unreachable_link(project_root: &Path, id: &str, copies: &[String], reason: &str) -> String {
    let named = &copies[..copies.len().min(3)];
    let more = match copies.len() - named.len() {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    format!(
        "[renium] Link {id} cannot be reached ({reason}), so {}{more} stays as it is; put its source back, or `{} lkb --link {id}` takes the link off",
        named.join(", "),
        rbx_for(project_root)
    )
}

fn enforcement_of(
    project_root: &Path,
    src_root: &Path,
    cache_override: Option<&Path>,
    counts: impl Fn(&LinkEntry) -> bool,
) -> Result<LinkEnforcement> {
    let manifest_path = link_manifest_path(project_root, Path::new("renium-link.json"));
    if !manifest_path.exists() {
        return Ok(LinkEnforcement::default());
    }
    let mut manifest = read_link_manifest(&manifest_path)?;
    manifest.links.retain(counts);
    if manifest.links.is_empty() {
        return Ok(LinkEnforcement::default());
    }
    let src_root = absolutize_under(project_root, src_root);
    let options = LinkResolveOptions {
        cache_dir: resolve_link_cache_dir(project_root, &manifest, cache_override)?,
        ..LinkResolveOptions::default()
    };
    let targets = resolve_link_targets(project_root, &src_root, &manifest, &options);
    let mut enforcement = LinkEnforcement {
        active: true,
        ..LinkEnforcement::default()
    };
    let mut packages = HashMap::<PathBuf, (std::sync::Arc<SettingsBytecode>, String)>::new();
    let lost = |target: &ResolvedLinkTarget| !target.broken && !target.resolved;
    let lock = match targets.iter().any(lost) {
        true => read_link_lock(project_root)?,
        false => LinkLock::default(),
    };
    let mut unreachable = BTreeMap::<String, (String, Vec<String>)>::new();
    for target in targets {
        if target.broken || !target.resolved && !target.read_only {
            continue;
        }
        if !target.resolved {
            let id = &target.link_id;
            let at = target_path(&target.service, &target.target_segments);
            let reason = target
                .unresolved_reason
                .unwrap_or_else(|| "target resolution failed".into());
            let key = link_target_key(
                &target.service,
                &target.target_segments,
                &target.target_ordinals,
            );
            let locked = lock.entries.get(id);
            let applied = locked.and_then(|lock| lock.files.get(&format!("package-target:{key}")));
            let script_files = locked
                .and_then(|lock| lock.targets.get(&key))
                .is_some_and(|copy| !copy.files.is_empty());
            if let Some(fingerprint) = applied {
                enforcement
                    .read_only_packages
                    .push(ReadOnlyPackageEnforcement {
                        link_id: id.clone(),
                        service: target.service,
                        target_segments: target.target_segments,
                        target_ordinals: target.target_ordinals,
                        expected_fingerprint: fingerprint.clone(),
                        package: None,
                    });
            } else if !script_files {
                // Nothing tells whether the scripts there have files.
                bail!(
                    "Could not enforce active Renium link {id} at {at}: {reason}. Put its source back, or `{} lkb --link {id}` takes the link off",
                    rbx_for(project_root)
                );
            }
            let copies = unreachable
                .entry(target.link_id)
                .or_insert((reason, Vec::new()));
            copies.1.push(at);
            continue;
        }
        if target.read_only
            && let Some(package_path) = &target.package_source
        {
            let (package, fingerprint) = match packages.entry(package_path.clone()) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    #[cfg(test)]
                    READ_ONLY_PACKAGE_READS.with(|reads| reads.set(reads.get() + 1));
                    let package = SettingsBytecode::read_file(package_path).with_context(|| {
                        format!(
                            "Failed to read read-only link package {}",
                            package_path.display()
                        )
                    })?;
                    let fingerprint = package_document_fingerprint(&package)?;
                    entry.insert((std::sync::Arc::new(package), fingerprint))
                }
            };
            enforcement
                .read_only_packages
                .push(ReadOnlyPackageEnforcement {
                    link_id: target.link_id.clone(),
                    service: target.service.clone(),
                    target_segments: target.target_segments.clone(),
                    target_ordinals: target.target_ordinals.clone(),
                    expected_fingerprint: fingerprint.clone(),
                    package: Some(std::sync::Arc::clone(package)),
                });
        }
        for pair in &target.files {
            let mirror_key = link_path_key(&pair.mirror);
            enforcement
                .mirror_to_canonical
                .insert(mirror_key, (pair.canonical.clone(), target.read_only));
            if target.source_is_local {
                enforcement
                    .canonical_to_mirrors
                    .entry(link_path_key(&pair.canonical))
                    .or_default()
                    .push(pair.mirror.clone());
            }
        }
    }
    for (id, (reason, copies)) in &unreachable {
        crate::daemon::tell(&unreachable_link(project_root, id, copies, reason));
    }
    Ok(enforcement)
}

pub(crate) fn apply_link_enforcement_to_changed_paths(
    project_root: &Path,
    enforcement: &LinkEnforcement,
    changed_paths: Vec<PathBuf>,
) -> Result<Vec<PathBuf>> {
    if !enforcement.is_active() {
        return Ok(changed_paths);
    }
    let mut seen = HashSet::new();
    let mut out: Vec<PathBuf> = Vec::new();
    let push = |path: PathBuf, out: &mut Vec<PathBuf>, seen: &mut HashSet<String>| {
        let key = link_path_key(&path);
        if seen.insert(key) {
            out.push(path);
        }
    };

    for path in changed_paths {
        let absolute = absolutize_under(project_root, &path);
        let key = link_path_key(&absolute);

        if let Some((canonical, read_only)) = enforcement.mirror_to_canonical.get(&key)
            && *read_only
        {
            let content = fs::read_to_string(canonical).with_context(|| {
                format!(
                    "Failed to restore protected Renium link mirror {} from {}",
                    absolute.display(),
                    canonical.display()
                )
            })?;
            write_mirror_file(&absolute, &content)?;
            set_path_readonly(&absolute, true)?;
        }

        if let Some(mirrors) = enforcement.canonical_to_mirrors.get(&key) {
            let content = fs::read_to_string(&absolute).with_context(|| {
                format!(
                    "Failed to read canonical Renium link source {}",
                    absolute.display()
                )
            })?;
            for mirror in mirrors {
                write_mirror_file(mirror, &content)?;
                let read_only = enforcement
                    .mirror_to_canonical
                    .get(&link_path_key(mirror))
                    .is_none_or(|(_, read_only)| *read_only);
                if read_only {
                    set_path_readonly(mirror, true)?;
                }
                push(mirror.clone(), &mut out, &mut seen);
            }
        }

        push(path, &mut out, &mut seen);
    }
    Ok(out)
}

fn link_project_naming(project_root: &Path) -> Result<config::ProjectScriptNaming> {
    Ok(config::try_load_project(None, Some(project_root))?
        .filter(|loaded| loaded.root == project_root)
        .map(|loaded| config::project_script_naming(&loaded.project))
        .unwrap_or_default())
}

fn link_slug(value: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "link".to_string()
    } else {
        out
    }
}
