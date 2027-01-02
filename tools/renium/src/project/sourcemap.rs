use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsStr;
use std::hash::{BuildHasher, Hash, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use globset::Glob;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::value::{RawValue, to_raw_value};
use serde_json::{Map, Value};

use crate::app::output::log_global;
use crate::app::timing::quiet_timings;
use crate::automation::tools::has_script_extension;
use crate::cli::args::GenerateSourcemapArgs;
use crate::cli::rojo::{RojoSourcemapArgs, project_name};
use crate::editor::paths::{
    SOURCE_PATH_CONTEXT_PROPERTY, existing_script_path, infer_source_script,
    packed_link_enforcement, run_context_name, source_context,
};
use crate::editor::twins::{Disk, Named, Sibling, name_children};
use crate::project::config;
use crate::roblox::services::{container_class, explorer_service_order};
use crate::settings::bytecode::blocks::{BlockStore, is_block_store};
use crate::settings::bytecode::{SettingsBytecode, SettingsBytecodeInstance};
use crate::settings::tree::{editor_service_root_index, settings_children_by_parent};
use crate::snapshot::types::{ServiceState, SnapshotInstance};
use crate::system::contents;
use crate::system::files::{
    absolutize_for_daemon, atomic_write_file, path_key, reach, read_file_if_present,
    read_json_file, service_settings_path, strip_extended_prefix, write_json_file,
    write_staged_json_streaming, write_utf8_file,
};
use crate::system::listing::{ListedFiles, ListedOnce, Listing};
use crate::system::watch::FileWatcher;
use crate::system::{LockRecover, project_access};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SourcemapNode {
    pub(crate) name: String,
    pub(crate) class_name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) file_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) children: Vec<SourcemapNode>,
}

/// `path` without the steps a project's own `$path` takes to the same folder
/// or out of it, as `./src` does.
fn without_steps(path: PathBuf) -> PathBuf {
    let text = path.as_os_str().as_encoded_bytes();
    if !(text.windows(2)).any(|pair| matches!(pair, b"./" | b".\\")) {
        return path;
    }
    let mut way = PathBuf::new();
    for part in path.components() {
        let is_step_out = part == std::path::Component::ParentDir;
        if !(is_step_out && way.file_name().is_some() && way.pop()) {
            way.push(part);
        }
    }
    way
}

pub(crate) fn path_to_sourcemap_relative(project_root: &Path, path: &Path) -> String {
    let root = strip_extended_prefix(project_root.to_path_buf());
    let path = without_steps(strip_extended_prefix(path.to_path_buf()));
    if let Ok(stripped) = path.strip_prefix(&root) {
        return stripped.to_string_lossy().replace('\\', "/");
    }
    if cfg!(windows) {
        let root_key = path_key(&root);
        let full_key = path_key(&path);
        if let Some(rest) = full_key.strip_prefix(&root_key) {
            let tail = rest.trim_start_matches('/');
            let text = path.to_string_lossy().replace('\\', "/");
            if text.len() >= tail.len() && text.is_char_boundary(text.len() - tail.len()) {
                return text[text.len() - tail.len()..].to_string();
            }
        }
    }
    path.to_string_lossy().replace('\\', "/")
}

fn sourcemap_root_name(project_root: &Path) -> String {
    project_root
        .file_name()
        .and_then(|value| value.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("game")
        .to_string()
}

fn make_sourcemap_root(project_root: &Path) -> SourcemapNode {
    SourcemapNode {
        name: sourcemap_root_name(project_root),
        class_name: "DataModel".to_string(),
        file_paths: Vec::new(),
        children: Vec::new(),
    }
}

pub(crate) fn sourcemap_root_is_current(project_root: &Path, root: &SourcemapNode) -> bool {
    let expected = make_sourcemap_root(project_root);
    let mut canonical = root.clone();
    sort_sourcemap_root_children(&mut canonical);
    root.name == expected.name
        && root.class_name == expected.class_name
        && root.file_paths == expected.file_paths
        && root.children == canonical.children
}

fn sort_sourcemap_root_children(root: &mut SourcemapNode) {
    (root.children).sort_by(|a, b| in_explorer_order(&a.name, &b.name));
}

fn in_explorer_order(a: &str, b: &str) -> std::cmp::Ordering {
    let place = |name: &str| explorer_service_order(name).unwrap_or(usize::MAX);
    place(a).cmp(&place(b)).then_with(|| a.cmp(b))
}

fn write_sourcemap_root(project_root: &Path, mut root: SourcemapNode) -> Result<()> {
    sort_sourcemap_root_children(&mut root);
    let output_file = project_root.join("sourcemap.json");
    write_json_file(&output_file, &root, true).context("Failed to serialize sourcemap")?;
    if !quiet_timings() {
        println!("[renium] wrote {}", output_file.display());
    }
    Ok(())
}

pub(crate) fn load_existing_sourcemap_root(project_root: &Path) -> Result<Option<SourcemapNode>> {
    let sourcemap_path = project_root.join("sourcemap.json");
    if !sourcemap_path.is_file() {
        return Ok(None);
    }

    let root: SourcemapNode = read_json_file(&sourcemap_path)
        .with_context(|| format!("Invalid JSON in {}", sourcemap_path.display()))?;
    Ok(Some(root))
}

/// Whether the sourcemap.json of a project that Rojo reads too is one that
/// `rojo sourcemap` made of another project file beside it, for a build step
/// or an editor that goes by that one, or one that begins with a library. It
/// names the file it is made of.
pub(crate) fn is_left_to_rojo(loaded: &config::LoadedProject) -> bool {
    if !loaded.shares_with_rojo() {
        return false;
    }
    let mut start = Vec::new();
    let read = std::fs::File::open(loaded.root.join("sourcemap.json"))
        .and_then(|file| file.take(4_096).read_to_end(&mut start));
    if read.is_err() {
        return false;
    }
    let start = String::from_utf8_lossy(&start);
    // A library's own map begins with the library, Renium's with the game.
    let first = start.split("\"children\"").next().unwrap_or_default();
    if loaded.project.build_target.is_some()
        && first.contains("\"className\"")
        && !first.contains("\"DataModel\"")
    {
        return true;
    }
    let own = path_key(&loaded.tree_file());
    let mut made_of = root_files(&start)
        .into_iter()
        .map(|file| loaded.root.join(file))
        .filter(|file| config::is_rojo_project(file) && file.is_file())
        .peekable();
    made_of.peek().is_some() && made_of.all(|file| path_key(&file) != own)
}

/// The files that the root of a sourcemap names, by how its text begins.
fn root_files(start: &str) -> Vec<String> {
    let root = start.split("\"children\"").next().unwrap_or_default();
    let files = root.split_once("\"filePaths\"").map(|(_, files)| files);
    files
        .and_then(|files| Some(&files[files.find('[')?..=files.find(']')?]))
        .and_then(|files| serde_json::from_str(files).ok())
        .unwrap_or_default()
}

pub(crate) fn finalize_project_sourcemap_temp(
    project_root: &Path,
    service_nodes: &HashMap<String, SourcemapNode>,
    durable: bool,
) -> Result<()> {
    let mut root = make_sourcemap_root(project_root);
    root.children = service_nodes.values().cloned().collect();
    sort_sourcemap_root_children(&mut root);
    let output_file = project_root.join("sourcemap.json");
    if durable {
        write_json_file(&output_file, &root, true).context("Failed to serialize sourcemap")?;
    } else {
        write_staged_json_streaming(&output_file, &root)
            .context("Failed to serialize staged sourcemap")?;
    }
    if !quiet_timings() {
        println!("[renium] wrote {}", output_file.display());
    }
    Ok(())
}

struct SourcemapBuildNode {
    name: String,
    class_name: String,
    file_paths: Vec<String>,
    children: BTreeMap<String, SourcemapBuildNode>,
}

impl SourcemapBuildNode {
    fn new(name: impl Into<String>, class_name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            class_name: class_name.into(),
            file_paths: Vec::new(),
            children: BTreeMap::new(),
        }
    }

    fn child_mut(&mut self, name: &str, class_name: &str) -> &mut SourcemapBuildNode {
        let entry = self
            .children
            .entry(name.to_string())
            .or_insert_with(|| SourcemapBuildNode::new(name.to_string(), class_name.to_string()));
        if class_name != "Folder" {
            entry.class_name = class_name.to_string();
        }
        entry
    }

    fn push_file_path(&mut self, file_path: String) {
        if !self
            .file_paths
            .iter()
            .any(|existing| existing == &file_path)
        {
            self.file_paths.push(file_path);
        }
    }

    fn into_sourcemap(self) -> SourcemapNode {
        SourcemapNode {
            name: self.name,
            class_name: self.class_name,
            file_paths: self.file_paths,
            children: self
                .children
                .into_values()
                .map(SourcemapBuildNode::into_sourcemap)
                .collect(),
        }
    }
}

trait SourcemapInstance {
    fn name(&self) -> &str;
    fn class_name(&self) -> &str;
    fn properties(&self) -> &Map<String, Value>;
    fn settings_id(&self) -> Option<&str>;
}

impl SourcemapInstance for SettingsBytecodeInstance {
    fn name(&self) -> &str {
        &self.name
    }

    fn class_name(&self) -> &str {
        &self.class_name
    }

    fn properties(&self) -> &Map<String, Value> {
        &self.properties
    }

    fn settings_id(&self) -> Option<&str> {
        Some(&self.settings_id)
    }
}

impl SourcemapInstance for SnapshotInstance {
    fn name(&self) -> &str {
        &self.name
    }

    fn class_name(&self) -> &str {
        self.class_name.as_str()
    }

    fn properties(&self) -> &Map<String, Value> {
        &self.properties
    }

    fn settings_id(&self) -> Option<&str> {
        self.transported_settings_id.as_deref()
    }
}

/// For each instance, whether it or an instance below it is a script: only
/// those have files, so only their parents need the names files are written
/// under.
fn scripts_at_or_below<I: SourcemapInstance>(
    instances: &[I],
    children_by_parent: &[Vec<usize>],
    root: usize,
) -> Vec<bool> {
    let mut order = Vec::with_capacity(instances.len());
    let mut seen = vec![false; instances.len()];
    let mut stack = vec![root];
    while let Some(index) = stack.pop() {
        if index >= instances.len() || std::mem::replace(&mut seen[index], true) {
            continue;
        }
        order.push(index);
        if let Some(children) = children_by_parent.get(index) {
            stack.extend(children.iter().copied());
        }
    }
    let mut below = vec![false; instances.len()];
    for &index in order.iter().rev() {
        below[index] = crate::editor::sync::is_lua_source_class(instances[index].class_name())
            || children_by_parent
                .get(index)
                .is_some_and(|children| children.iter().any(|&child| below[child]));
    }
    below
}

/// The nodes of instances none of which is a script or holds one: no file
/// stands for any of them.
fn build_plain_sourcemap_children<I: SourcemapInstance + Sync>(
    instances: &[I],
    children_by_parent: &[Vec<usize>],
    child_indices: &[usize],
) -> Vec<SourcemapNode> {
    let build = |&index: &usize| {
        let instance = &instances[index];
        SourcemapNode {
            name: instance.name().to_string(),
            class_name: instance.class_name().to_string(),
            file_paths: Vec::new(),
            children: build_plain_sourcemap_children(
                instances,
                children_by_parent,
                children_by_parent.get(index).map_or(&[][..], Vec::as_slice),
            ),
        }
    };
    if child_indices.len() >= 512 && rayon::current_num_threads() > 1 {
        child_indices.par_iter().map(build).collect()
    } else {
        child_indices.iter().map(build).collect()
    }
}

/// Where the scripts of a service are.
struct MappedScripts<'a> {
    is_file: &'a (dyn Fn(&Path) -> bool + Sync),
    of_rows: config::lent::ScriptsOfRows,
}

impl<'a> MappedScripts<'a> {
    fn of(service_dir: &Path, is_file: &'a (dyn Fn(&Path) -> bool + Sync)) -> Self {
        Self {
            is_file,
            of_rows: config::lent::scripts_of_rows(service_dir),
        }
    }
}

fn build_full_sourcemap_children<I: SourcemapInstance + Sync>(
    instances: &[I],
    children_by_parent: &[Vec<usize>],
    child_indices: &[usize],
    project_root: &Path,
    parent_dir: &Path,
    scripts_below: &[bool],
    files: &MappedScripts,
) -> Vec<SourcemapNode> {
    if !child_indices.iter().any(|&index| scripts_below[index]) {
        return build_plain_sourcemap_children(instances, children_by_parent, child_indices);
    }
    let names = child_indices.iter().map(|&index| {
        let instance = &instances[index];
        (instance.name(), instance.class_name())
    });
    let sibling = |at: usize| {
        let below = children_by_parent.get(child_indices[at]);
        let below = below.map_or(&[][..], Vec::as_slice);
        let instance = &instances[child_indices[at]];
        let context = instance.properties().get(SOURCE_PATH_CONTEXT_PROPERTY);
        Sibling {
            class: instance.class_name(),
            context: context
                .and_then(run_context_name)
                .map(|name| source_context(Some(name))),
            has_children: !below.is_empty(),
            holds_scripts: below.iter().any(|&index| scripts_below[index]),
        }
    };
    let disk = Disk {
        is_file: files.is_file,
        is_dir: &|path| path.is_dir(),
    };
    let naming = || config::cached_script_naming(parent_dir);
    let named = name_children(parent_dir, names, naming, sibling, disk);
    let named_children = child_indices.iter().zip(named).collect::<Vec<_>>();
    let build = |(index, named): &(&usize, Named)| {
        let fs_stem = &named.stem;
        let instance = &instances[**index];
        let child_indices = children_by_parent
            .get(**index)
            .map_or(&[][..], Vec::as_slice);
        if !scripts_below[**index] {
            return SourcemapNode {
                name: instance.name().to_string(),
                class_name: instance.class_name().to_string(),
                file_paths: Vec::new(),
                children: build_plain_sourcemap_children(
                    instances,
                    children_by_parent,
                    child_indices,
                ),
            };
        }
        let by_row = (instance.settings_id()).and_then(|row| files.of_rows.get(row).cloned());
        let source_path = by_row.or_else(|| {
            if let Some(file) = &named.file {
                return Some(parent_dir.join(file)).filter(|path| (files.is_file)(path));
            }
            existing_script_path(
                parent_dir,
                fs_stem,
                !child_indices.is_empty(),
                instance.class_name(),
                instance.properties(),
                files.is_file,
            )
        });
        SourcemapNode {
            name: instance.name().to_string(),
            class_name: instance.class_name().to_string(),
            file_paths: source_path
                .as_deref()
                .map(|path| vec![path_to_sourcemap_relative(project_root, path)])
                .unwrap_or_default(),
            children: build_full_sourcemap_children(
                instances,
                children_by_parent,
                child_indices,
                project_root,
                &parent_dir.join(fs_stem),
                scripts_below,
                files,
            ),
        }
    };
    let is_much = instances.len() >= 128 && named_children.len() >= 8;
    if is_much && rayon::current_num_threads() > 1 {
        named_children.par_iter().map(build).collect()
    } else {
        named_children.iter().map(build).collect()
    }
}

fn build_full_service_sourcemap<I: SourcemapInstance + Sync>(
    instances: &[I],
    children_by_parent: &[Vec<usize>],
    service_root_index: usize,
    project_root: &Path,
    service_dir: &Path,
    files: &MappedScripts,
) -> SourcemapNode {
    let root = &instances[service_root_index];
    let child_indices = children_by_parent
        .get(service_root_index)
        .map_or(&[][..], Vec::as_slice);
    SourcemapNode {
        name: root.name().to_string(),
        class_name: root.class_name().to_string(),
        file_paths: Vec::new(),
        children: build_full_sourcemap_children(
            instances,
            children_by_parent,
            child_indices,
            project_root,
            service_dir,
            &scripts_at_or_below(instances, children_by_parent, service_root_index),
            files,
        ),
    }
}

pub(crate) fn build_service_sourcemap_from_state(
    state: &ServiceState,
    project_root: &Path,
    service_dir: &Path,
) -> SourcemapNode {
    build_full_service_sourcemap(
        &state.instances,
        &state.children_by_index,
        state.service_root_index,
        project_root,
        service_dir,
        &MappedScripts::of(service_dir, &|path| path.is_file()),
    )
}

pub(crate) fn build_service_sourcemap_from_state_with_files(
    state: &ServiceState,
    project_root: &Path,
    service_dir: &Path,
    known_files: &std::collections::HashSet<PathBuf>,
) -> SourcemapNode {
    build_full_service_sourcemap(
        &state.instances,
        &state.children_by_index,
        state.service_root_index,
        project_root,
        service_dir,
        &MappedScripts::of(service_dir, &|path| {
            path.strip_prefix(project_root)
                .is_ok_and(|path| known_files.contains(path))
        }),
    )
}

/// Stages the project's sourcemap, or the one staged already, with the nodes
/// of `stores`, which hold other instances than it names; `false` where the
/// project has none.
pub(crate) fn stage_restructured_stores(
    stores: &[(&Path, &SettingsBytecode)],
    project_root: &Path,
    staged_root: &Path,
) -> Result<bool> {
    let loaded = config::try_load_project(None, Some(project_root))?;
    if loaded.as_ref().is_some_and(is_left_to_rojo) {
        return Ok(false);
    }
    let staged = staged_root.join("sourcemap.json");
    let held = match read_file_if_present(&staged)? {
        Some(held) => held,
        None => match read_file_if_present(&project_root.join("sourcemap.json"))? {
            Some(held) => held,
            None => return Ok(false),
        },
    };
    let unread = || format!("Invalid JSON in {}", staged.display());
    let held = held.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&held);
    let held: HeldSourcemap<'_> = serde_json::from_slice(held).with_context(unread)?;
    let mut children = (held.children.into_iter())
        .map(|node| {
            Ok((
                service_named(node).with_context(unread)?,
                Cow::Borrowed(node),
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut mapped = super::storage::mapped_stores(project_root);
    mapped.sort_by_key(|(target, _)| target.len());
    let mut stores = (stores.iter())
        .map(|(store, document)| Some((super::storage::store_target(store)?, *store, *document)))
        .collect::<Option<Vec<_>>>()
        .context("A store has no name")?;
    stores.sort_by_key(|(target, ..)| target.len());
    for (target, store, document) in stores {
        let (service, below) = (&target[0], &target[1..]);
        let name = target.last().unwrap_or(service);
        let folder = super::storage::source_directory(&project_root.join(store));
        let mut node =
            build_service_sourcemap_from_settings(document, name, project_root, &folder)?;
        let at = children.iter().position(|(held, _)| held == service);
        let inner = (mapped.iter().map(|(inner, _)| inner))
            .filter(|inner| inner.len() > target.len() && inner.starts_with(&target))
            .collect::<Vec<_>>();
        if let Some(at) = at.filter(|_| !below.is_empty() || !inner.is_empty()) {
            let mut held: SourcemapNode =
                serde_json::from_str(children[at].1.get()).with_context(unread)?;
            for inner in inner {
                if let Some(stood) = take_node(&mut held, &inner[1..]) {
                    put_node(&mut node, &inner[target.len()..], stood);
                }
            }
            if !below.is_empty() {
                let stands = below.iter().try_fold(&mut held, |node, name| {
                    node.children.iter_mut().find(|child| child.name == *name)
                });
                stands.with_context(unread)?.children = node.children;
                node = held;
            }
        }
        children.retain(|(held, _)| held != service);
        children.push((service.clone(), Cow::Owned(to_raw_value(&node)?)));
    }
    children.sort_by(|(a, _), (b, _)| in_explorer_order(a, b));
    let root = HeldSourcemap {
        children: children.iter().map(|(_, node)| &**node).collect(),
        ..held
    };
    write_staged_json_streaming(&staged, &root).context("Failed to serialize staged sourcemap")?;
    Ok(true)
}

/// Takes the node that `names` lead to out of `from`, with its place among the
/// others there.
fn take_node(from: &mut SourcemapNode, names: &[String]) -> Option<(usize, SourcemapNode)> {
    let (name, above) = names.split_last()?;
    let parent = above.iter().try_fold(from, |node, name| {
        node.children.iter_mut().find(|child| child.name == *name)
    })?;
    let at = parent
        .children
        .iter()
        .position(|child| child.name == *name)?;
    Some((at, parent.children.remove(at)))
}

/// Puts one that `take_node` took where `names` lead to in `into`.
fn put_node(into: &mut SourcemapNode, names: &[String], (at, node): (usize, SourcemapNode)) {
    let above = names.split_last().map_or(&[][..], |(_, above)| above);
    let parent = above.iter().fold(into, |node, name| {
        sourcemap_child_mut(&mut node.children, name, "Folder")
    });
    let at = at.min(parent.children.len());
    parent.children.insert(at, node);
}

/// A sourcemap whose services stand as they are written.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HeldSourcemap<'a> {
    name: String,
    class_name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    file_paths: Vec<String>,
    #[serde(borrow, default, skip_serializing_if = "Vec::is_empty")]
    children: Vec<&'a RawValue>,
}

/// The name of a service as a sourcemap writes it, which starts with it.
fn service_named(node: &RawValue) -> Result<String> {
    #[derive(Deserialize)]
    struct Named {
        name: String,
    }
    let text = node.get();
    if let Some(name) = text.strip_prefix(r#"{"name":"#)
        && let Some(Ok(name)) = serde_json::Deserializer::from_str(name)
            .into_iter::<String>()
            .next()
    {
        return Ok(name);
    }
    Ok(serde_json::from_str::<Named>(text)?.name)
}

fn build_service_sourcemap_from_settings(
    document: &SettingsBytecode,
    service: &str,
    project_root: &Path,
    service_dir: &Path,
) -> Result<SourcemapNode> {
    let root_index = editor_service_root_index(document, service)
        .with_context(|| format!("{service} settings have no service root"))?;
    let children_by_parent = settings_children_by_parent(document);
    let listed = ListedFiles::of(&Listing::of(service_dir), service_dir);
    Ok(build_full_service_sourcemap(
        &document.instances,
        &children_by_parent,
        root_index,
        project_root,
        service_dir,
        &MappedScripts::of(service_dir, &|path| listed.has(path)),
    ))
}

fn insert_script_path_into_service_tree(
    service_root: &mut SourcemapBuildNode,
    service_path: &Path,
    file_path: &Path,
    project_root: &Path,
) -> Result<()> {
    let relative_path = file_path.strip_prefix(service_path).with_context(|| {
        format!(
            "Failed to resolve {} relative to {}",
            file_path.display(),
            service_path.display()
        )
    })?;
    let mut components: Vec<String> = relative_path
        .iter()
        .map(|component| component.to_string_lossy().into_owned())
        .collect();
    if components.is_empty() {
        return Ok(());
    }

    let file_name = components.pop().unwrap_or_default();
    let sourcemap_path = path_to_sourcemap_relative(project_root, file_path);
    let naming = config::cached_script_naming(file_path.parent().unwrap_or(project_root));

    if let Some((class_name, None, _)) = infer_source_script(&file_name, &naming) {
        if components.is_empty() {
            return Ok(());
        }

        let node_name = components.pop().unwrap_or_default();
        let mut current = service_root;
        for component in &components {
            let class = container_class(&current.class_name, component);
            current = current.child_mut(component, class);
        }
        let target = current.child_mut(&node_name, class_name);
        target.push_file_path(sourcemap_path);
        return Ok(());
    }

    let Some((class_name, Some(instance_name), _)) = infer_source_script(&file_name, &naming)
    else {
        return Ok(());
    };

    let mut current = service_root;
    for component in &components {
        let class = container_class(&current.class_name, component);
        current = current.child_mut(component, class);
    }
    let target = current.child_mut(&instance_name, class_name);
    target.push_file_path(sourcemap_path);
    Ok(())
}

fn build_service_sourcemap_node_from_paths(
    service_name: &str,
    service_path: &Path,
    project_root: &Path,
) -> Result<Option<SourcemapNode>> {
    let mut root = SourcemapBuildNode::new(service_name.to_string(), service_name.to_string());

    for file in Listing::of(service_path).all_under(service_path)? {
        insert_script_path_into_service_tree(&mut root, service_path, file, project_root)?;
    }

    if root.file_paths.is_empty() && root.children.is_empty() {
        return Ok(None);
    }

    Ok(Some(root.into_sourcemap()))
}

pub(crate) fn generate_project_sourcemap(project_root: &Path) -> Result<()> {
    generate_project_sourcemap_at(project_root, &project_root.join("src"))
}

pub(crate) fn generate_project_sourcemap_at(project_root: &Path, source: &Path) -> Result<()> {
    let loaded = config::try_load_project(None, Some(project_root))?
        .filter(|loaded| loaded.root == project_root);
    if loaded.as_ref().is_some_and(is_left_to_rojo) {
        return Ok(());
    }
    let root = if loaded.is_some() {
        build_project_sourcemap_with_loaded(project_root, loaded.as_ref())?
    } else {
        build_project_sourcemap_from_source(project_root, source, None)?
    };
    write_sourcemap_root(project_root, root)
}

pub(crate) fn generate_project_sourcemap_for_projection(
    loaded: &config::LoadedProject,
    projection: &config::ProjectionStage,
) -> Result<()> {
    let root = build_project_sourcemap_from_source(
        &loaded.root,
        projection.root(),
        projection.is_temporary().then_some((loaded, projection)),
    )?;
    write_sourcemap_root(&loaded.root, root)
}

pub(crate) fn build_project_sourcemap_with_loaded(
    project_root: &Path,
    loaded: Option<&config::LoadedProject>,
) -> Result<SourcemapNode> {
    let projection = loaded.map(config::stage_to_build).transpose()?;
    let src_root = projection.as_ref().map_or_else(
        || project_root.join("src"),
        |projection| projection.root().to_path_buf(),
    );
    // A Rojo project may have nothing but its tree, and that nothing.
    if loaded.is_some_and(config::LoadedProject::shares_with_rojo) && !src_root.is_dir() {
        return Ok(place_node(project_root));
    }
    let projected = loaded
        .zip(projection.as_ref())
        .filter(|(_, projection)| projection.is_temporary());
    build_project_sourcemap_from_source(project_root, &src_root, projected)
}

fn place_node(project_root: &Path) -> SourcemapNode {
    let name = project_root
        .file_name()
        .and_then(|value| value.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("game");
    SourcemapNode {
        name: name.to_string(),
        class_name: "DataModel".to_string(),
        file_paths: Vec::new(),
        children: Vec::new(),
    }
}

fn build_project_sourcemap_from_source(
    project_root: &Path,
    src_root: &Path,
    projected: Option<(&config::LoadedProject, &config::ProjectionStage)>,
) -> Result<SourcemapNode> {
    if !src_root.is_dir()
        && !super::storage::instances_root(src_root).is_some_and(|path| path.is_dir())
    {
        bail!(
            "Cannot generate sourcemap: missing source directory {}",
            src_root.display()
        );
    }

    let mut root = place_node(project_root);
    let service_entries = match projected {
        Some((_, projection)) => projection.service_folders()?,
        None => super::storage::service_directories(src_root)?,
    };

    let built_children = service_entries
        .par_iter()
        .enumerate()
        .map(|(index, entry)| -> Result<Option<(usize, SourcemapNode)>> {
            let service_name = entry
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let service_path = entry.clone();
            let sourcemap_base = match projected {
                Some(_) => entry.parent().unwrap_or(src_root),
                None => project_root,
            };
            let settings_path = service_settings_path(&service_path);
            let node = if settings_path.is_file() {
                let (document, _) = crate::bytecode::read_whole_store(&settings_path)?;
                Some(build_service_sourcemap_from_settings(
                    &document,
                    &service_name,
                    sourcemap_base,
                    &service_path,
                )?)
            } else {
                build_service_sourcemap_node_from_paths(
                    &service_name,
                    &service_path,
                    sourcemap_base,
                )?
            };
            Ok(node.map(|node| (index, node)))
        })
        .collect::<Result<Vec<_>>>()?;

    let mut built_children: Vec<_> = built_children.into_iter().flatten().collect();
    built_children.sort_by_key(|(index, _)| *index);
    for (_, node) in built_children {
        root.children.push(node);
    }
    if let Some((loaded, projection)) = projected {
        inject_projected_transform_sourcemap_nodes(&mut root, loaded, projection);
        let sources = &mut config::StagedSources::of(loaded)?;
        let from = (loaded, projection, false);
        rewrite_projected_sourcemap_paths(&mut root, from, sources, &mut vec![])?;
    }

    Ok(root)
}

fn sourcemap_child_mut<'a>(
    children: &'a mut Vec<SourcemapNode>,
    name: &str,
    class_name: &str,
) -> &'a mut SourcemapNode {
    let index = children
        .iter()
        .position(|child| child.name == name)
        .unwrap_or_else(|| {
            children.push(SourcemapNode {
                name: name.to_string(),
                class_name: class_name.to_string(),
                file_paths: Vec::new(),
                children: Vec::new(),
            });
            children.len() - 1
        });
    let child = &mut children[index];
    if class_name != "Folder" {
        child.class_name = class_name.to_string();
    }
    child
}

fn inject_projected_transform_sourcemap_nodes(
    root: &mut SourcemapNode,
    loaded: &config::LoadedProject,
    projection: &config::ProjectionStage,
) {
    for (target, source, class_name) in projection.transformed_scripts() {
        let Some((service, descendants)) = target.split_first() else {
            continue;
        };
        let mut current = sourcemap_child_mut(&mut root.children, service, service);
        for (index, segment) in descendants.iter().enumerate() {
            let class = if index + 1 == descendants.len() {
                class_name
            } else {
                container_class(&current.class_name, segment)
            };
            current = sourcemap_child_mut(&mut current.children, segment, class);
        }
        current.file_paths = vec![path_to_sourcemap_relative(&loaded.root, source)];
    }
}

fn rewrite_projected_sourcemap_paths(
    node: &mut SourcemapNode,
    (loaded, projection, in_a_file): (&config::LoadedProject, &config::ProjectionStage, bool),
    sources: &mut config::StagedSources<'_>,
    target: &mut Vec<String>,
) -> Result<()> {
    let transformed = projection.transformed_source_for_target(target);
    let in_a_file = in_a_file || transformed.is_some() || sources.is_a_file(target);
    if let Some(source) = transformed {
        if !node.file_paths.is_empty() {
            node.file_paths = vec![path_to_sourcemap_relative(&loaded.root, source)];
        }
    } else {
        let mut files = Vec::with_capacity(node.file_paths.len());
        for file_path in &node.file_paths {
            let staged = Path::new(file_path);
            let source = match projection.file_that_gave(staged) {
                Some(file) => file.to_path_buf(),
                None => sources.source_of(staged)?,
            };
            // A script inside a model file has no file of its own.
            if !in_a_file || source.is_file() {
                files.push(path_to_sourcemap_relative(&loaded.root, &source));
            }
        }
        node.file_paths = files;
    }
    for child in &mut node.children {
        target.push(child.name.clone());
        rewrite_projected_sourcemap_paths(child, (loaded, projection, in_a_file), sources, target)?;
        target.pop();
    }
    Ok(())
}

pub(crate) fn generate_sourcemap_command(
    args: GenerateSourcemapArgs,
    global_project: Option<&Path>,
) -> Result<()> {
    if args.cached && args.watch {
        bail!("--cached cannot be combined with --watch");
    }
    let explicit_project = args
        .project
        .as_deref()
        .or(global_project)
        .map(Path::to_path_buf);
    let config::LoadedProject {
        path: project_file,
        root: project_root,
        ..
    } = config::load_project(explicit_project.as_deref(), Some(&args.project_root))?;
    let matchers = args
        .filters
        .iter()
        .map(|pattern| {
            Glob::new(pattern)
                .with_context(|| format!("Invalid sourcemap filter '{pattern}'"))
                .map(|glob| glob.compile_matcher())
        })
        .collect::<Result<Vec<_>>>()?;
    let output = (!args.stdout).then(|| {
        args.output
            .clone()
            .unwrap_or_else(|| project_root.join("sourcemap.json"))
    });
    let write = |loaded: &config::LoadedProject| {
        let started = Instant::now();
        let mut root = if args.cached {
            load_existing_sourcemap_root(&project_root)?.with_context(|| {
                format!(
                    "No cached sourcemap exists at {}",
                    project_root.join("sourcemap.json").display()
                )
            })?
        } else {
            build_project_sourcemap_with_loaded(&project_root, Some(loaded))?
        };
        let watched = args.watch.then(|| mapped_files(&root, &project_root));
        let scripts = watched.unwrap_or_default();
        if !matchers.is_empty() {
            filter_sourcemap_nodes(&mut root, &matchers);
        }
        if args.absolute_paths {
            make_sourcemap_paths_absolute(&mut root, &project_root);
        }
        let text = serde_json::to_string_pretty(&root)? + "\n";
        match &output {
            None => print!("{text}"),
            Some(output)
                if args.watch
                    && std::fs::read(output).is_ok_and(|there| there == text.as_bytes()) => {}
            Some(output) => {
                write_utf8_file(output, &text)?;
                println!("[renium] wrote {}", output.display());
            }
        }
        Ok(Mapped {
            scripts: Arc::new(scripts),
            worked: started.elapsed(),
            left: None,
        })
    };
    if !args.watch {
        return write(&config::load_project(Some(&project_file), None)?).map(drop);
    }
    let quiet = Duration::from_millis(args.interval_ms.clamp(25, 1_000));
    follow_project_files(&project_file, None, quiet, write)
}

/// Writes the sourcemap as `rojo sourcemap` does: under the project's name,
/// with the project file at its root, and scripts alone unless asked.
pub(crate) fn rojo_sourcemap_command(
    args: RojoSourcemapArgs,
    project: Option<&Path>,
) -> Result<()> {
    let project_file = config::load_project(project, None)?.path;
    let write = |loaded: &config::LoadedProject| {
        let started = Instant::now();
        let built = build_project_sourcemap_with_loaded(&loaded.root, Some(loaded))?;
        let scripts = args.watch.then(|| mapped_files(&built, &loaded.root));
        let mut root = as_rojo_has_it(built, loaded)?;
        if !args.include_non_scripts {
            keep_scripts(&mut root);
        }
        rewrite_paths(&mut root, &|path| match args.absolute {
            true => absolutize_for_daemon(&loaded.root.join(path))
                .to_string_lossy()
                .replace('\\', "/"),
            false => way_from(&loaded.root, Path::new(path)),
        });
        let text = serde_json::to_string(&root)?;
        match &args.output {
            None => println!("{text}"),
            Some(output) => {
                write_utf8_file(output, &text)?;
                println!("Created sourcemap at {}", output.display());
            }
        }
        Ok(Mapped {
            scripts: Arc::new(scripts.unwrap_or_default()),
            worked: started.elapsed(),
            left: None,
        })
    };
    if !args.watch {
        return write(&config::load_project(Some(&project_file), None)?).map(drop);
    }
    follow_project_files(&project_file, None, Duration::from_millis(50), write)
}

fn as_rojo_has_it(
    mut root: SourcemapNode,
    loaded: &config::LoadedProject,
) -> Result<SourcemapNode> {
    if let Some(target) = &loaded.project.build_target {
        for name in target.segments() {
            let at = root.children.iter().position(|child| child.name == name);
            let at = at.with_context(|| format!("The project holds no {name}"))?;
            root = root.children.swap_remove(at);
        }
    }
    root.name = project_name(loaded);
    let file = path_to_sourcemap_relative(&loaded.root, &loaded.tree_file());
    if !root.file_paths.contains(&file) {
        root.file_paths.push(file);
    }
    Ok(root)
}

/// Leaves out what is no script and holds none.
fn keep_scripts(node: &mut SourcemapNode) {
    node.children.retain_mut(|child| {
        keep_scripts(child);
        !child.children.is_empty() || crate::editor::sync::is_lua_source_class(&child.class_name)
    });
}

/// How `path` is reached from the folder `root`.
fn way_from(root: &Path, path: &Path) -> String {
    if !path.is_absolute() {
        return path.to_string_lossy().into_owned();
    }
    let shared = (root.components().zip(path.components()))
        .take_while(|(a, b)| a == b)
        .count();
    let way = match shared {
        0 => path.to_path_buf(),
        _ => (root.components().skip(shared).map(|_| Path::new("..")))
            .chain(
                path.components()
                    .skip(shared)
                    .map(|part| Path::new(part.as_os_str())),
            )
            .collect(),
    };
    way.to_string_lossy().replace('\\', "/")
}

fn rewrite_paths(node: &mut SourcemapNode, to: &impl Fn(&str) -> String) {
    for path in &mut node.file_paths {
        *path = to(path);
    }
    for child in &mut node.children {
        rewrite_paths(child, to);
    }
}

fn filter_sourcemap_nodes(node: &mut SourcemapNode, matchers: &[globset::GlobMatcher]) -> bool {
    node.children
        .retain_mut(|child| filter_sourcemap_nodes(child, matchers));
    !node.children.is_empty()
        || node
            .file_paths
            .iter()
            .any(|path| matchers.iter().any(|matcher| matcher.is_match(path)))
        || matchers.iter().any(|matcher| matcher.is_match(&node.name))
}

fn make_sourcemap_paths_absolute(node: &mut SourcemapNode, project_root: &Path) {
    for path in &mut node.file_paths {
        let current = Path::new(path);
        if !current.is_absolute() {
            *path = project_root
                .join(current)
                .to_string_lossy()
                .replace('\\', "/");
        }
    }
    for child in &mut node.children {
        make_sourcemap_paths_absolute(child, project_root);
    }
}

/// Every script file the sourcemap `root` names.
fn mapped_files(root: &SourcemapNode, project_root: &Path) -> BTreeSet<PathBuf> {
    let mut files = BTreeSet::new();
    let mut nodes = vec![root];
    while let Some(node) = nodes.pop() {
        let paths = node.file_paths.iter().map(|path| project_root.join(path));
        files.extend(paths.map(|path| absolutize_for_daemon(&path)));
        nodes.extend(&node.children);
    }
    files
}

/// Whether a change at `path` can be one of the tree: a script that stands
/// where the sourcemap has it holds another text at most.
fn moves_a_script(scripts: &BTreeSet<PathBuf>, path: &Path) -> bool {
    if path.extension() == Some(OsStr::new("renium-tmp")) {
        return false;
    }
    let mapped =
        (scripts.range(path.to_path_buf()..).next()).is_some_and(|at| at.starts_with(path));
    let script = path.is_dir() || has_script_extension(path) && path.is_file();
    !(mapped && script)
}

/// What the sourcemap of a project is made of, as it last was.
#[derive(Default)]
struct MadeOf {
    /// The tree of each store and the rows of its Scripts, whose RunContexts
    /// name their files.
    stores: HashMap<PathBuf, ([u8; 16], Vec<usize>)>,
}

impl MadeOf {
    /// A number for the trees of the stores, the files beside them and the
    /// project's own: while it stands, so does the sourcemap. `None` where
    /// more than that tells it.
    fn now(&mut self, loaded: &config::LoadedProject) -> Result<Option<u64>> {
        let _listed = ListedOnce::begin();
        if config::project_requires_temporary_stage(loaded)? {
            return Ok(None);
        }
        let stage = config::stage_project(loaded)?;
        let source = stage.root();
        if packed_link_enforcement(source)?.is_some() {
            return Ok(None);
        }
        let mut number = ahash::RandomState::with_seeds(0, 0, 0, 0).build_hasher();
        for path in config::project_config_paths(loaded)? {
            read_file_if_present(&path)?.hash(&mut number);
            path.hash(&mut number);
        }
        Listing::of(source).all_under(source)?.hash(&mut number);
        for service in super::storage::service_directories(source)? {
            service.hash(&mut number);
            let path = service_settings_path(&service);
            if !path.is_file() {
                continue;
            }
            let bytes = reach(&path, contents::read)?;
            if !is_block_store(&bytes) {
                return Ok(None);
            }
            let store = BlockStore::open(&**bytes)?;
            let known = self.stores.entry(path).or_default();
            if known.0 != store.tree() {
                let instances = store.structure()?.instances;
                let scripts = (instances.iter().enumerate())
                    .filter(|(_, instance)| instance.class_name == "Script")
                    .map(|(row, _)| row);
                *known = (store.tree(), scripts.collect());
            }
            known.0.hash(&mut number);
            for context in store.property_of(&known.1, SOURCE_PATH_CONTEXT_PROPERTY)? {
                context.map(|context| context.to_string()).hash(&mut number);
            }
        }
        Ok(Some(number.finish()))
    }
}

struct Mapped {
    /// The script files the sourcemap names.
    scripts: Arc<BTreeSet<PathBuf>>,
    worked: Duration,
    /// The sourcemap that is kept as it was last written.
    left: Option<(SystemTime, u64)>,
}

/// When `file` was written, and its length: two writes a moment apart can have
/// the same time.
fn written_at(file: &Path) -> Option<(SystemTime, u64)> {
    let file = file.metadata().ok()?;
    Some((file.modified().ok()?, file.len()))
}

/// Has `map` make the sourcemap of a project now and whenever the files it is
/// made of stood still for `quiet` after a change, or another wrote `kept`,
/// and rests ten times as long as that took.
fn follow_project_files(
    project_file: &Path,
    kept: Option<&Path>,
    quiet: Duration,
    mut map: impl FnMut(&config::LoadedProject) -> Result<Mapped>,
) -> Result<()> {
    let full = |paths: Vec<PathBuf>| -> BTreeSet<PathBuf> {
        paths
            .iter()
            .map(|path| absolutize_for_daemon(path))
            .collect()
    };
    let kept = kept.map(absolutize_for_daemon);
    let mut watcher = FileWatcher::new(4_096)?;
    let mut inputs = None;
    loop {
        let mapped = config::load_project(Some(project_file), None).and_then(|loaded| {
            let directories = full(config::project_source_roots(&loaded)?);
            let mut files = full(config::project_config_paths(&loaded)?);
            files.extend(kept.clone());
            watcher.set_inputs(&files, &directories)?;
            Ok((map(&loaded)?, files, directories))
        });
        match mapped {
            Ok(mapped) => inputs = Some(mapped),
            Err(error) if inputs.is_none() => return Err(error),
            Err(_) if !project_file.exists() => return Ok(()),
            Err(error) => eprintln!("[renium] the sourcemap stays as it is: {error:#}"),
        }
        let Some((mapped, files, directories)) = &inputs else {
            continue;
        };
        std::thread::sleep(mapped.worked * 10);
        let relevant = |path: &PathBuf| {
            let path = absolutize_for_daemon(path);
            let own = kept.as_ref() == Some(&path) && written_at(&path) == mapped.left;
            let mut parts = path.components().map(|part| part.as_os_str().to_str());
            !own && !parts.any(|part| matches!(part, Some(".renium" | ".git")))
                && (files.contains(&path)
                    || directories.iter().any(|root| path.starts_with(root))
                        && moves_a_script(&mapped.scripts, &path))
        };
        loop {
            let mut changed = vec![watcher.receiver().recv().context("Watcher stopped")?];
            while let Ok(event) = watcher.receiver().recv_timeout(quiet) {
                changed.push(event);
            }
            let mut changed = changed.iter().flatten().flat_map(|event| &event.paths);
            if watcher.take_overflowed() || changed.any(relevant) {
                break;
            }
        }
    }
}

/// The sourcemap that the files of the project make, its text, and whether
/// `file` holds it: the text is what stands there then.
fn as_the_files_make(
    loaded: &config::LoadedProject,
    root: &Path,
    file: &Path,
) -> Result<(SourcemapNode, Vec<u8>, bool)> {
    let mut built = build_project_sourcemap_with_loaded(root, Some(loaded))?;
    sort_sourcemap_root_children(&mut built);
    let mut text = serde_json::to_vec(&built)?;
    text.push(b'\n');
    let held = read_file_if_present(file)?.unwrap_or_default();
    let is_held = held == text
        || !held.starts_with(br#"{"name":"#)
            && serde_json::from_slice::<SourcemapNode>(&held).is_ok_and(|held| held == built);
    let text = if is_held { held } else { text };
    Ok((built, text, is_held))
}

/// Has the sourcemap.json of the project at `root` hold what its files make,
/// for a command that has the project, unless it is of another project. Gives
/// its text, or nothing where no project file stands there.
pub(crate) fn follow_the_files(root: &Path) -> Result<Option<Vec<u8>>> {
    let _span = crate::app::profile::span("sourcemap made from the files");
    let loaded = config::try_load_project(None, Some(root))?;
    let Some(loaded) = loaded.filter(|loaded| loaded.root == root) else {
        return Ok(None);
    };
    let file = root.join("sourcemap.json");
    if is_left_to_rojo(&loaded) {
        return read_file_if_present(&file);
    }
    let (_, text, is_held) = as_the_files_make(&loaded, root, &file)?;
    if !is_held {
        atomic_write_file(&file, &text)?;
    }
    Ok(Some(text))
}

/// Keeps the sourcemap.json of a project the daemon works for as the files
/// are, where there is one: a command or an editor that changes them without
/// Studio, a Git checkout and a push write none. `as_made` takes what it holds
/// each time that is what the files make.
pub(crate) fn keep_project_sourcemap(
    project: PathBuf,
    root: PathBuf,
    as_made: impl Fn(&Path, &[u8]) + Send + 'static,
) {
    static KEPT: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());
    if !KEPT.lock_recover().insert(root.clone()) {
        return;
    }
    // On a thread of its own alone: the commands have the shared pool.
    let pool = rayon::ThreadPoolBuilder::new().num_threads(1).build();
    let keep = move || {
        crate::system::give_way();
        let file = root.join("sourcemap.json");
        let quiet = Duration::from_millis(250);
        let (mut made_of, mut last) = (MadeOf::default(), None);
        let kept = follow_project_files(&project, Some(&file), quiet, |loaded| {
            loop {
                // A command that has the project may be about to change it.
                drop(project_access::acquire(&root, || Ok(()))?);
                let started = Instant::now();
                let mut left = written_at(&file);
                if left.is_none() || is_left_to_rojo(loaded) {
                    return Ok(Mapped {
                        scripts: Arc::default(),
                        worked: Duration::ZERO,
                        left,
                    });
                }
                let made = made_of.now(loaded).ok().flatten();
                if let Some((of, as_left, scripts)) = &last
                    && made.as_ref() == Some(of)
                    && *as_left == left
                {
                    return Ok(Mapped {
                        scripts: Arc::clone(scripts),
                        worked: started.elapsed(),
                        left,
                    });
                }
                let (built, text, is_held) = as_the_files_make(loaded, &root, &file)?;
                if !is_held {
                    let Some(_project) = project_access::try_acquire(&root)? else {
                        continue;
                    };
                    // A command wrote a newer one while this was built.
                    if written_at(&file) != left {
                        continue;
                    }
                    atomic_write_file(&file, &text)?;
                    left = written_at(&file);
                }
                as_made(&root, &text);
                let scripts = Arc::new(mapped_files(&built, &root));
                drop((built, text));
                last = made.map(|made| (made, left, Arc::clone(&scripts)));
                crate::daemon::memory::collect_thread_heap();
                return Ok(Mapped {
                    scripts,
                    worked: started.elapsed(),
                    left,
                });
            }
        });
        if let Err(error) = kept {
            log_global(
                3,
                format_args!("[renium] {} is not kept: {error:#}", file.display()),
            );
        }
        KEPT.lock_recover().remove(&root);
    };
    if let Ok(pool) = pool {
        pool.spawn(keep);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::paths::named_script_path;
    use crate::settings::bytecode::SETTINGS_BINARY_VERSION;
    use crate::system::files::{OnDrop, unique_child_stem};
    use crate::tests::support::{SimRng, run_seeds, temp_dir};
    use serde_json::json;
    use std::io::Write;

    fn project_script_path(
        parent_dir: &Path,
        fs_stem: &str,
        has_children: bool,
        class_name: &str,
        properties: &serde_json::Map<String, serde_json::Value>,
        is_file: &dyn Fn(&Path) -> bool,
    ) -> Option<PathBuf> {
        if !crate::editor::sync::is_lua_source_class(class_name) {
            return None;
        }
        named_script_path(
            &crate::project::config::cached_script_naming(parent_dir),
            parent_dir,
            fs_stem,
            has_children,
            class_name,
            properties,
            is_file,
            false,
        )
    }

    /// The sourcemap of a service as every instance gives it: a file name and
    /// a file lookup for each, whether or not a script stands at or below it.
    fn every_instance(
        instances: &[SettingsBytecodeInstance],
        children_by_parent: &[Vec<usize>],
        child_indices: &[usize],
        project_root: &Path,
        parent_dir: &Path,
    ) -> Vec<SourcemapNode> {
        let mut used_stem_keys = ahash::AHashSet::new();
        let mut next_suffix_by_base = ahash::AHashMap::new();
        child_indices
            .iter()
            .map(|&index| {
                let instance = &instances[index];
                let fs_stem = unique_child_stem(
                    &instance.name,
                    &instance.class_name,
                    &mut used_stem_keys,
                    &mut next_suffix_by_base,
                );
                let children = children_by_parent.get(index).map_or(&[][..], Vec::as_slice);
                let source_path = project_script_path(
                    parent_dir,
                    &fs_stem,
                    !children.is_empty(),
                    &instance.class_name,
                    &instance.properties,
                    &|path| path.is_file(),
                )
                .filter(|path| path.is_file());
                SourcemapNode {
                    name: instance.name.clone(),
                    class_name: instance.class_name.clone(),
                    file_paths: source_path
                        .as_deref()
                        .map(|path| vec![path_to_sourcemap_relative(project_root, path)])
                        .unwrap_or_default(),
                    children: every_instance(
                        instances,
                        children_by_parent,
                        children,
                        project_root,
                        &parent_dir.join(&fs_stem),
                    ),
                }
            })
            .collect()
    }

    #[test]
    fn the_sourcemap_of_a_project_the_daemon_works_for_follows_its_files() {
        let root = crate::system::files::canonical_path(&temp_dir("sourcemap-kept")).unwrap();
        let project = root.join(config::PROJECT_FILE_NAME);
        std::fs::write(&project, r#"{"schemaVersion":1}"#).unwrap();
        let service = root.join("src/ServerStorage");
        std::fs::create_dir_all(&service).unwrap();
        std::fs::write(service.join("Old.luau"), "return 1").unwrap();
        std::fs::write(root.join("sourcemap.json"), "{}").unwrap();
        let (wrote, written) = std::sync::mpsc::channel();
        let as_made = move |_: &Path, made: &[u8]| drop(wrote.send(made.to_vec()));
        keep_project_sourcemap(project, root.clone(), as_made);
        let names = || {
            // It rests ten times as long as the last one took, on a busy
            // machine many seconds.
            let made = written.recv_timeout(Duration::from_secs(180)).unwrap();
            assert_eq!(made, std::fs::read(root.join("sourcemap.json")).unwrap());
            let map = load_existing_sourcemap_root(&root).unwrap().unwrap();
            let scripts = &map.children[0].children;
            (scripts.iter().map(|script| script.name.clone())).collect::<Vec<_>>()
        };
        assert_eq!(names(), ["Old"]);
        std::fs::rename(service.join("Old.luau"), service.join("New.luau")).unwrap();
        assert_eq!(names(), ["New"]);
        let (map, other) = (root.join("sourcemap.json"), root.with_extension("json"));
        let last = map.metadata().unwrap().modified().unwrap();
        let mut made = std::fs::File::create(&other).unwrap();
        made.write_all(b"{}").unwrap();
        made.set_modified(last).unwrap();
        drop(made);
        std::fs::rename(other, map).unwrap();
        assert_eq!(names(), ["New"]);

        let scripts = BTreeSet::from([service.join("New.luau"), service.join("Gone.luau")]);
        for (path, moved) in [
            ("New.luau", false),
            ("", false),
            ("New.luau.1-2.renium-tmp", false),
            ("Gone.luau", true),
            ("Other.luau", true),
            ("../../instances/ServerStorage.renium", true),
        ] {
            let path = absolutize_for_daemon(&service.join(path));
            assert_eq!(moves_a_script(&scripts, &path), moved, "{}", path.display());
        }
        std::fs::remove_dir_all(&root).unwrap();
        written.recv_timeout(Duration::from_secs(20)).unwrap_err();
    }

    /// What is written for each new map, and where git and Renium keep their
    /// own, changes nothing in it.
    #[test]
    fn a_watched_project_is_mapped_again_for_its_own_files_alone() {
        for writes in [true, false] {
            let root = crate::system::files::canonical_path(&temp_dir("sourcemap-own")).unwrap();
            let project = root.join(config::PROJECT_FILE_NAME);
            std::fs::write(&project, r#"{"schemaVersion":1}"#).unwrap();
            let service = root.join("src/ServerStorage");
            std::fs::create_dir_all(&service).unwrap();
            std::fs::write(service.join("Old.luau"), "return 1").unwrap();
            let map = writes.then(|| root.join("sourcemap.json"));
            let (made, maps) = std::sync::mpsc::channel();
            let (followed, scripts) = (project.clone(), BTreeSet::from([service.join("Old.luau")]));
            let follows = std::thread::spawn(move || {
                let quiet = Duration::from_millis(50);
                follow_project_files(&followed, map.as_deref(), quiet, |_| {
                    if let Some(map) = &map {
                        std::fs::write(map, "{}")?;
                    }
                    made.send(())?;
                    Ok(Mapped {
                        scripts: Arc::new(scripts.clone()),
                        worked: Duration::ZERO,
                        left: map.as_deref().and_then(written_at),
                    })
                })
            });
            let long = Duration::from_secs(60);
            let rests = || {
                let began = Instant::now();
                maps.recv_timeout(long).unwrap();
                while maps.recv_timeout(Duration::from_secs(1)).is_ok() {
                    assert!(began.elapsed() < long, "it is mapped for its own map");
                }
            };
            rests();
            for own in [".git", ".renium"] {
                let own = service.join(own);
                std::fs::create_dir(&own).unwrap();
                std::fs::write(own.join("Kept.luau"), "return 1").unwrap();
                assert!(maps.recv_timeout(Duration::from_secs(1)).is_err());
            }
            std::fs::remove_file(service.join("Old.luau")).unwrap();
            rests();
            std::fs::remove_file(&project).unwrap();
            follows.join().unwrap().unwrap();
            std::fs::remove_dir_all(&root).unwrap();
        }
    }

    /// Only an instance with a script at or below it is given a file name
    /// and looked up on disk. The sourcemap is the one every instance gives.
    #[test]
    fn a_sourcemap_names_files_only_where_scripts_stand() {
        run_seeds(120, |seed, _| {
            let mut rng = SimRng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
            let project_root = temp_dir(&format!("sourcemap-scripts-{seed}"));
            let service_dir = project_root.join("src").join("Workspace");
            let mut instances = vec![SettingsBytecodeInstance::new(
                "root".into(),
                "Workspace".into(),
                "Workspace".into(),
                None,
            )];
            for index in 0..6 + rng.below(40) {
                let class = [
                    "Folder",
                    "Part",
                    "Model",
                    "Script",
                    "LocalScript",
                    "ModuleScript",
                ][rng.below(6)];
                let name = ["A", "B", "Twin", "Main", "a", "A.server", "B.client"][rng.below(7)];
                let parent = rng.below(instances.len());
                let mut instance = SettingsBytecodeInstance::new(
                    format!("id-{index}"),
                    name.into(),
                    class.into(),
                    Some(parent),
                );
                if class == "Script" && rng.below(3) == 0 {
                    instance
                        .properties
                        .insert("RunContext".into(), serde_json::json!("Client"));
                }
                instances.push(instance);
            }
            let document = SettingsBytecode {
                version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
                instances,
            };
            let children_by_parent = settings_children_by_parent(&document);
            let expected = |project_root: &Path| {
                every_instance(
                    &document.instances,
                    &children_by_parent,
                    &children_by_parent[0],
                    project_root,
                    &service_dir,
                )
            };
            // The files of some scripts exist, where the names say they stand.
            fn script_paths(
                instances: &[SettingsBytecodeInstance],
                children_by_parent: &[Vec<usize>],
                child_indices: &[usize],
                parent_dir: &Path,
                out: &mut Vec<PathBuf>,
            ) {
                let mut used = ahash::AHashSet::new();
                let mut next = ahash::AHashMap::new();
                for &index in child_indices {
                    let instance = &instances[index];
                    let stem = unique_child_stem(
                        &instance.name,
                        &instance.class_name,
                        &mut used,
                        &mut next,
                    );
                    let children = children_by_parent.get(index).map_or(&[][..], Vec::as_slice);
                    if let Some(path) = project_script_path(
                        parent_dir,
                        &stem,
                        !children.is_empty(),
                        &instance.class_name,
                        &instance.properties,
                        &|path| path.is_file(),
                    ) {
                        out.push(path);
                    }
                    script_paths(
                        instances,
                        children_by_parent,
                        children,
                        &parent_dir.join(&stem),
                        out,
                    );
                }
            }
            let mut paths = Vec::new();
            script_paths(
                &document.instances,
                &children_by_parent,
                &children_by_parent[0],
                &service_dir,
                &mut paths,
            );
            if paths.iter().collect::<BTreeSet<_>>().len() != paths.len() {
                return Err(format!("two scripts share a file: {paths:?}"));
            }
            for path in paths {
                if rng.below(3) != 0 {
                    std::fs::create_dir_all(path.parent().unwrap())
                        .map_err(|error| error.to_string())?;
                    std::fs::write(&path, "return 1\n").map_err(|error| error.to_string())?;
                }
            }
            let built = build_full_service_sourcemap(
                &document.instances,
                &children_by_parent,
                0,
                &project_root,
                &service_dir,
                &MappedScripts::of(&service_dir, &|path| path.is_file()),
            );
            let expected = expected(&project_root);
            let _ = std::fs::remove_dir_all(&project_root);
            if built.children != expected {
                return Err(format!(
                    "built\n{}\nand every instance gives\n{}",
                    serde_json::to_string(&built.children).unwrap(),
                    serde_json::to_string(&expected).unwrap()
                ));
            }
            Ok(())
        });
    }

    /// Stores staged beside a sourcemap give the nodes a map built anew has,
    /// also where the project maps a folder of the service to a store of its
    /// own.
    #[test]
    fn restructured_stores_take_their_places_in_the_sourcemap() -> Result<()> {
        let root = temp_dir("sourcemap-of-mapped-stores");
        let _cleanup = OnDrop::new(|| {
            crate::project::storage::forget(&root);
            let _ = std::fs::remove_dir_all(&root);
        });
        let project = json!({"schemaVersion": 1, "tree": {"ReplicatedStorage": {
            "Shared": {"$path": "code/shared"},
            "Kit": {"$className": "Folder", "Deep": {"$path": "code/deep"}},
        }}});
        std::fs::write(root.join("renium.project.jsonc"), project.to_string())?;
        std::fs::create_dir_all(root.join("src/ReplicatedStorage"))?;
        let row = |top: &str, name: &str, class: &str, parent| {
            let id = format!("{top}-{name}");
            SettingsBytecodeInstance::new(id, name.into(), class.into(), parent)
        };
        let store = |top: &str, class: &str, scripts: &[&str]| {
            let script = |name: &&str| row(top, name, "ModuleScript", Some(1));
            let scripts = scripts.iter().map(script);
            let folder = row(top, "In", "Folder", Some(0));
            let mut instances = vec![row(top, top, class, None), folder];
            instances.extend(scripts);
            SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances,
            }
        };
        let stores = [
            (
                "instances/ReplicatedStorage.renium",
                "src/ReplicatedStorage",
            ),
            ("instances/ReplicatedStorage/Shared.renium", "code/shared"),
            ("instances/ReplicatedStorage/Kit/Deep.renium", "code/deep"),
        ];
        let documents = |scripts: [&[&str]; 3]| {
            let [own, shared, deep] = scripts;
            let mut own = store("ReplicatedStorage", "ReplicatedStorage", own);
            own.instances
                .push(row("ReplicatedStorage", "Kit", "Folder", Some(0)));
            let shared = store("Shared", "Folder", shared);
            [own, shared, store("Deep", "Folder", deep)]
        };
        let write = |documents: &[SettingsBytecode; 3]| -> Result<()> {
            for ((path, folder), document) in stores.iter().zip(documents) {
                std::fs::create_dir_all(root.join(path).parent().unwrap())?;
                document.write_file(&root.join(path))?;
                let _ = std::fs::remove_dir_all(root.join(folder).join("In"));
                std::fs::create_dir_all(root.join(folder).join("In"))?;
                for script in document.instances.iter().skip(2) {
                    if script.class_name == "ModuleScript" {
                        let file = format!("{folder}/In/{}.luau", script.name);
                        std::fs::write(root.join(file), "return 1\n")?;
                    }
                }
            }
            Ok(())
        };
        fn sorted(node: &mut SourcemapNode) {
            node.children.sort_by(|a, b| a.name.cmp(&b.name));
            node.children.iter_mut().for_each(sorted);
        }
        let built = || -> Result<SourcemapNode> {
            let loaded = config::load_project(Some(&root), None)?;
            let mut map = build_project_sourcemap_with_loaded(&root, Some(&loaded))?;
            sorted(&mut map);
            Ok(map)
        };
        write(&documents([&["A"], &["B"], &["C"]]))?;
        write_sourcemap_root(&root, built()?)?;
        let staged = temp_dir("staged-sourcemap");
        for (at, scripts) in [
            [&["A", "A2"][..], &["B"], &["C"]],
            [&["A", "A2"], &["B", "B2"], &["C"]],
            [&["A", "A2"], &["B", "B2"], &["C", "C2"]],
        ]
        .into_iter()
        .enumerate()
        {
            let documents = documents(scripts);
            write(&documents)?;
            let changed = [(Path::new(stores[at].0), &documents[at])];
            assert!(stage_restructured_stores(&changed, &root, &staged)?);
            let mut map = load_existing_sourcemap_root(&staged)?.context("nothing is staged")?;
            sorted(&mut map);
            assert!(map == built()?, "{}", serde_json::to_string(&map)?);
        }
        let all = documents([&["A"], &["B"], &["C2"]]);
        let changed = stores.iter().zip(&all);
        let changed = changed.map(|((path, _), document)| (Path::new(path), document));
        assert!(stage_restructured_stores(
            &changed.collect::<Vec<_>>(),
            &root,
            &staged
        )?);
        let mut map = load_existing_sourcemap_root(&staged)?.context("nothing is staged")?;
        sorted(&mut map);
        write(&all)?;
        assert!(map == built()?, "{}", serde_json::to_string(&map)?);
        let _ = std::fs::remove_dir_all(&staged);
        Ok(())
    }

    #[test]
    fn a_library_with_a_project_of_its_own_stays_when_a_file_beside_it_changes() -> Result<()> {
        let root = temp_dir("sourcemap-library");
        let _clean = OnDrop::new(|| {
            let _ = std::fs::remove_dir_all(&root);
        });
        let put = |path: &str, text: &str| {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap())?;
            std::fs::write(path, text)
        };
        put(
            "default.project.json",
            r#"{"name":"Game","tree":{"$className":"DataModel","ReplicatedStorage":{"$path":"src","Packages":{"$path":"Packages"}}}}"#,
        )?;
        put(
            "Packages/_Index/a_lib@1.0.0/lib/default.project.json",
            r#"{"name":"lib","tree":{"$path":"src"}}"#,
        )?;
        put("Packages/_Index/a_lib@1.0.0/lib/src/init.lua", "return {}")?;
        put("src/init.meta.json", r#"{"ignoreUnknownInstances":true}"#)?;
        put("src/One.luau", "return 1")?;
        let mapped = || -> Result<String> {
            let loaded = config::load_project(Some(&root.join("default.project.json")), None)?;
            let map = build_project_sourcemap_with_loaded(&root, Some(&loaded))?;
            Ok(serde_json::to_string(&map)?)
        };
        for added in ["One", "Two", "Three"] {
            put(&format!("src/{added}.luau"), "return 2")?;
            let map = mapped()?;
            assert!(map.contains(added), "{map}");
            let library = r#"{"name":"lib","className":"ModuleScript","filePaths":["Packages/_Index/a_lib@1.0.0/lib/src/init.lua"]"#;
            assert!(map.contains(library), "{map}");
        }
        Ok(())
    }

    #[test]
    fn a_script_inside_a_model_file_names_no_file_of_its_own() -> Result<()> {
        let root = temp_dir("sourcemap-model");
        let _clean = OnDrop::new(|| {
            let _ = std::fs::remove_dir_all(&root);
        });
        let inner = rbx_dom_weak::InstanceBuilder::new("ModuleScript").with_name("Inner");
        let model = rbx_dom_weak::InstanceBuilder::new("ModuleScript").with_child(inner);
        let dom = rbx_dom_weak::WeakDom::new(model);
        let mut bytes = Vec::new();
        rbx_binary::to_writer(&mut bytes, &dom, &[dom.root_ref()])?;
        std::fs::create_dir_all(root.join("src"))?;
        std::fs::write(root.join("Old.rbxm"), &bytes)?;
        std::fs::write(root.join("src/New.rbxm"), &bytes)?;
        std::fs::write(
            root.join("default.project.json"),
            r#"{"name":"Game","tree":{"$className":"DataModel","ReplicatedStorage":{"$path":"src","Old":{"$path":"Old.rbxm"}}}}"#,
        )?;
        let loaded = config::load_project(Some(&root.join("default.project.json")), None)?;
        let map = build_project_sourcemap_with_loaded(&root, Some(&loaded))?;
        let map = serde_json::to_string(&map)?;
        let inner = r#"{"name":"Inner","className":"ModuleScript"}"#;
        assert_eq!(map.matches(inner).count(), 2, "{map}");
        assert!(map.contains(r#""filePaths":["Old.rbxm"]"#), "{map}");
        Ok(())
    }

    #[test]
    fn a_path_outside_of_the_project_is_reached_from_its_folder() {
        let root = std::env::temp_dir().join("team/game");
        let shared = std::env::temp_dir().join("team/shared/init.luau");
        assert_eq!(way_from(&root, &shared), "../shared/init.luau");
        assert_eq!(way_from(&root, Path::new("src/A.luau")), "src/A.luau");
    }

    #[test]
    fn a_sourcemap_in_another_order_is_written_anew() {
        let root = temp_dir("sourcemap-order");
        let node = |name: &str| SourcemapNode {
            name: name.into(),
            class_name: name.into(),
            file_paths: Vec::new(),
            children: Vec::new(),
        };
        let mut map = make_sourcemap_root(&root);
        for (names, current) in [
            (["Workspace", "ReplicatedStorage"], true),
            (["ReplicatedStorage", "Workspace"], false),
        ] {
            map.children = names.map(node).to_vec();
            assert_eq!(sourcemap_root_is_current(&root, &map), current, "{names:?}");
        }
        write_sourcemap_root(&root, map).unwrap();
        let write = |service: &str, class: &str| {
            let writer = crate::snapshot::import::SourcemapWriter::start(root.clone(), false, None);
            let mut sent = node(service);
            sent.class_name = class.into();
            let message =
                crate::snapshot::import::SourcemapWriterMessage::Service(service.into(), sent);
            writer.sender().send(message).unwrap();
            writer.request_finish();
            writer.join().unwrap();
        };
        write("Lighting", "Lighting");
        write("Workspace", "Changed");
        let path = root.join("sourcemap.json");
        let written = || std::fs::metadata(&path).unwrap().modified().unwrap();
        let file = std::fs::File::options().append(true).open(&path).unwrap();
        file.set_modified(std::time::UNIX_EPOCH).unwrap();
        drop(file);
        write("Workspace", "Changed");
        assert_eq!(written(), std::time::UNIX_EPOCH);
        let map = load_existing_sourcemap_root(&root).unwrap().unwrap();
        let held = map.children.iter().map(|node| node.class_name.as_str());
        assert_eq!(
            held.collect::<Vec<_>>(),
            ["Changed", "Lighting", "ReplicatedStorage"]
        );
    }
}
