//! What the tree of a project file gives to the instances of one service. A
//! snapshot of the project has it as a file of its own, such as
//! `renium.project.jsonc/Lighting`, so each service syncs with its values.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::{Map, Value};

use super::projection::{
    is_metadata_sidecar, makes_an_instance, matching_sync_rule, normalize_property_map,
    project_tree_requires_stage,
};
use super::syncback::is_nested_project_path;
use super::write_back::{short, spelled};
use super::{
    LoadedProject, ProjectNode, absolute_path, convert_rojo_game, engine_container_class,
    jsonc_holding, load_project_schema, mapped_sources, parse_jsonc_value, read_saved, schema_of,
    try_load_project,
};
use crate::system::files::{atomic_write_file, ends_with_ignore_ascii_case, make_folder, reach};
use crate::system::listing::is_private;

const GIVEN: [&str; 5] = ["$attributes", "$className", "$id", "$properties", "$tags"];

/// The project file and the service of `path`, where it names such a part.
pub(crate) fn project_part(path: &Path) -> Option<(&Path, &str)> {
    let file = path.parent()?;
    is_nested_project_path(file).then_some((file, path.file_name()?.to_str()?))
}

/// Whether the project's tree gives values, or a file did at the last sync,
/// so that its services sync with their parts of the project file.
pub(crate) fn syncs_parts(loaded: &LoadedProject) -> bool {
    project_tree_requires_stage(loaded) || remembers_files(&loaded.root)
}

/// The services the tree of the project gives values.
pub(crate) fn services_given_values(loaded: &LoadedProject) -> Vec<String> {
    let tree = loaded.project.tree.iter();
    tree.filter(|(_, node)| part_bytes(Some(node)).is_ok_and(|part| part != b"{}"))
        .map(|(service, _)| service.clone())
        .collect()
}

/// The project without the values its tree gives, where its services sync with
/// these as parts of their own.
pub(crate) fn without_values(loaded: &LoadedProject) -> Result<Option<Value>> {
    if !syncs_parts(loaded) {
        return Ok(None);
    }
    let mut project = serde_json::to_value(&loaded.project)?;
    leave_values(&mut project);
    Ok(Some(project))
}

fn leave_values(project: &mut Value) {
    fn leave(node: &mut Value) {
        let Some(node) = node.as_object_mut() else {
            return;
        };
        for name in ["$attributes", "$properties", "$tags"] {
            node.remove(name);
        }
        let below = node.iter_mut().filter(|(name, _)| !name.starts_with('$'));
        below.for_each(|(_, node)| leave(node));
    }
    let tree = project.get_mut("tree").and_then(Value::as_object_mut);
    (tree.into_iter().flat_map(Map::values_mut)).for_each(leave);
}

/// What tells the project in `file` apart from another one: all it says but
/// the values, which sync like the rest of the game.
pub(crate) fn identity_of(file: &Path) -> std::io::Result<Vec<u8>> {
    let (text, project) = read_saved(file)?;
    let Ok(mut project) = project else {
        return Ok(text);
    };
    leave_values(&mut project);
    Ok(project.to_string().into_bytes())
}

/// The copies of the files that described instances at the last sync.
pub(crate) fn remembered_files(root: &Path) -> PathBuf {
    root.join(".renium").join("reconcile").join("files")
}

/// Those of the projects in folders. Apart, as `remembered_files` make a project one
/// that syncs with its parts.
pub(crate) fn remembered_projects(root: &Path) -> PathBuf {
    root.join(".renium").join("reconcile").join("projects")
}

fn some_services(root: &Path) -> PathBuf {
    root.join(".renium").join("some-services")
}

/// Notes that the copy of a project at `root` has only `services` of it.
pub(crate) fn note_some_services(root: &Path, services: &[String]) -> Result<()> {
    write_note(&some_services(root), &services.join("+"))
}

/// The services that the copy of a project at `root` has, where these are not
/// all.
pub(super) fn noted_services(root: &Path) -> Option<String> {
    fs::read_to_string(some_services(root)).ok()
}

fn told_services(root: &Path) -> PathBuf {
    root.join(".renium").join("told-services")
}

/// Notes which services of a project only its copy tells of (`noted_as_told`).
pub(super) fn note_told_services(root: &Path, services: &[String]) -> Result<()> {
    write_note(&told_services(root), &services.join("\n"))
}

/// The services that only a copy tells of in the project whose files, or some
/// of them, are at `root`; none where they are the project's own.
pub(super) fn noted_as_told(root: &Path) -> Option<Vec<String>> {
    let noted = fs::read_to_string(told_services(root)).ok()?;
    Some(noted.lines().map(str::to_string).collect())
}

fn write_note(note: &Path, text: &str) -> Result<()> {
    make_folder(note.parent().context("The note has no folder")?)?;
    fs::write(note, text).with_context(|| format!("Failed to write {}", note.display()))
}

fn own_file(root: &Path) -> PathBuf {
    root.join(".renium").join("project-file")
}

/// Notes that a copy of a project goes by `file`: a library that the project
/// maps can lie beside it as the folder's default.project.json.
pub(crate) fn note_project_file(file: &Path) -> Result<()> {
    let root = file.parent().context("The project file has no folder")?;
    let name = file.file_name().and_then(|name| name.to_str());
    write_note(
        &own_file(root),
        name.context("The project file has no name")?,
    )
}

pub(super) fn noted_project_file(root: &Path) -> Option<PathBuf> {
    let name = fs::read_to_string(own_file(root)).ok()?;
    Some(root.join(name)).filter(|file| file.is_file())
}

pub(super) fn has_some_services(root: &Path) -> bool {
    some_services(root).is_file()
}

pub(super) fn remembers_files(root: &Path) -> bool {
    remembered_files(root).is_dir()
}

/// Reads the parts of a project file, which it parses once.
#[derive(Default)]
pub(crate) struct ProjectParts {
    file: PathBuf,
    tree: BTreeMap<String, ProjectNode>,
}

impl ProjectParts {
    /// The bytes of the part at `path` under `root`, or nothing where `path`
    /// is a file.
    pub(crate) fn read(&mut self, root: &Path, path: &Path) -> Result<Option<Vec<u8>>> {
        let Some((file, service)) = project_part(path) else {
            return Ok(None);
        };
        let file = root.join(file);
        if self.file != file {
            self.tree = match file.is_file() {
                true => load_project_schema(&file, convert_rojo_game)?.tree,
                false => BTreeMap::new(),
            };
            self.file = file;
        }
        Ok(Some(part_bytes(self.tree.get(service))?))
    }
}

/// The bytes of the part of `service` where the project file at `path` holds
/// `text`.
pub(crate) fn part_of_text(path: &Path, text: &str, service: &str) -> Result<Vec<u8>> {
    let project = schema_of(path, parse_jsonc_value(text)?, convert_rojo_game)?;
    part_bytes(project.tree.get(service))
}

/// The last sync knows a part by its bytes, so a number is written one way,
/// whichever side it is from.
pub(super) fn part_bytes(node: Option<&ProjectNode>) -> Result<Vec<u8>> {
    let node = node.map(serde_json::to_value).transpose()?;
    let part = node.as_ref().map_or_else(empty, given_or_empty);
    Ok(serde_json::to_vec(&short(&part))?)
}

/// What `node` and those below it give, as a part says it.
pub(super) fn given_or_empty(node: &Value) -> Value {
    given(node).unwrap_or_else(empty)
}

fn empty() -> Value {
    Value::Object(Map::new())
}

/// What `node` and those below it give, without what they map.
fn given(node: &Value) -> Option<Value> {
    let given = (node.as_object()?.iter())
        .filter_map(|(name, value)| {
            let given = match name.as_str() {
                name if GIVEN.contains(&name) => {
                    let holds = value.as_object().is_none_or(|values| !values.is_empty());
                    holds.then(|| value.clone())
                }
                name if name.starts_with('$') => None,
                _ => given(value),
            };
            Some((name.clone(), given?))
        })
        .collect::<Map<_, _>>();
    (!given.is_empty()).then_some(Value::Object(given))
}

/// `node` giving what `part` does. A node that only gave values goes with
/// the last of them.
fn node_giving(node: Option<&Value>, part: Option<&Value>) -> Option<Value> {
    let nothing = Map::new();
    let members = |value: Option<&Value>| -> Map<String, Value> {
        value.and_then(Value::as_object).unwrap_or(&nothing).clone()
    };
    let part = members(part);
    let mut held = members(node);
    let gave = node.and_then(given).is_some();
    for name in GIVEN {
        if held.get(name).is_some_and(|value| *value != empty()) {
            held.remove(name);
        }
    }
    for name in held.keys().cloned().collect::<Vec<_>>() {
        if name.starts_with('$') || !held[&name].is_object() {
            continue;
        }
        match node_giving(held.get(&name), part.get(&name)) {
            Some(child) => held.insert(name, child),
            None => held.remove(&name),
        };
    }
    for (name, value) in part {
        if name.starts_with('$') || !held.contains_key(&name) {
            held.insert(name, value);
        }
    }
    (!held.is_empty() || !gave).then_some(Value::Object(held))
}

/// Gives the nodes of `node` the classes that they had in `was` where they
/// have none now and something is still mapped below them.
fn keep_classes(was: &Value, node: &mut Value) {
    let Some(node) = node.as_object_mut() else {
        return;
    };
    let mut holds = false;
    for (name, below) in node.iter_mut().filter(|(name, _)| !name.starts_with('$')) {
        keep_classes(&was[name], below);
        holds = true;
    }
    if holds
        && !node.contains_key("$path")
        && !node.contains_key("$className")
        && let Some(class) = was.get("$className")
    {
        node.insert("$className".to_string(), class.clone());
    }
}

/// Gives the values of `part`, which are in the form of the stores, as the
/// Rojo project has them that `raw` is from: those it says already stay as
/// they are written, and the others take a form that Rojo reads.
fn written_for_rojo(raw: Option<&Value>, part: &mut Value, target: &str) -> Result<()> {
    let nothing = Map::new();
    let raw = raw.and_then(Value::as_object).unwrap_or(&nothing);
    let Some(part) = part.as_object_mut() else {
        return Ok(());
    };
    let implied = engine_container_class(target).or((!target.contains('.')).then_some(target));
    let named = |node: &Map<String, Value>| {
        let class = node.get("$className").and_then(Value::as_str);
        class.map(str::to_string)
    };
    let class = named(part).or(named(raw)).or(implied.map(str::to_string));
    if !raw.contains_key("$className") && named(part).as_deref() == implied {
        part.remove("$className");
    }
    let class = class.as_deref().unwrap_or("Instance");
    let values = |node: &Map<String, Value>, key: &str| -> Map<String, Value> {
        let values = node.get(key).and_then(Value::as_object);
        values.cloned().unwrap_or_default()
    };
    let said = values(raw, "$properties");
    let among_properties = said.get("Attributes").and_then(Value::as_object);
    let mut own_attributes = values(raw, "$attributes");
    own_attributes.extend(among_properties.cloned().unwrap_or_default());
    for (key, class, said) in [
        ("$properties", Some(class), &said),
        ("$attributes", None, &own_attributes),
    ] {
        let Some(given) = part.get_mut(key).and_then(Value::as_object_mut) else {
            continue;
        };
        for (name, value) in given.iter_mut() {
            let now =
                normalize_property_map(class, &Map::from_iter([(name.clone(), value.clone())]))?;
            let was = said.get(name);
            let stays = was.filter(|was| {
                let was = Map::from_iter([(name.clone(), (*was).clone())]);
                normalize_property_map(class, &was).is_ok_and(|was| was == now)
            });
            if let Some(written) = stays.cloned().or_else(|| spelled(class, name, was, &now)) {
                *value = written;
            }
        }
    }
    if let Some(among) = among_properties {
        let mut attributes = values(part, "$attributes");
        let mut back = Map::new();
        for name in among.keys() {
            back.extend(attributes.remove(name).map(|value| (name.clone(), value)));
        }
        let mut properties = values(part, "$properties");
        for (values, key, below) in [
            (back, "Attributes", true),
            (attributes, "$attributes", false),
        ] {
            let node = if below { &mut properties } else { &mut *part };
            node.remove(key);
            if !values.is_empty() {
                node.insert(key.to_string(), Value::Object(values));
            }
        }
        part.insert("$properties".to_string(), Value::Object(properties));
    }
    for (name, node) in part.iter_mut().filter(|(name, _)| !name.starts_with('$')) {
        written_for_rojo(raw.get(name), node, &format!("{target}.{name}"))?;
    }
    Ok(())
}

/// `tree` with the node of `service` giving what `part` does.
pub(super) fn tree_with_part(
    tree: &mut BTreeMap<String, ProjectNode>,
    service: &str,
    part: Option<&[u8]>,
) -> Result<()> {
    let node = (tree.get(service)).map(serde_json::to_value).transpose()?;
    let part = part.map(serde_json::from_slice).transpose()?;
    match node_giving(node.as_ref(), part.as_ref()).filter(|node| *node != empty()) {
        Some(node) => tree.insert(service.to_string(), serde_json::from_value(node)?),
        None => tree.remove(service),
    };
    Ok(())
}

/// What the project file at `path` with `text` holds once it gives `parts`,
/// its layout and comments kept. With `keeps_classes`, a node keeps its class
/// while something is mapped below it: Rojo takes none without one.
pub(crate) fn text_with_parts(
    path: &Path,
    text: &str,
    parts: &[(&str, Option<Value>)],
    keeps_classes: bool,
) -> Result<String> {
    let mut project = parse_jsonc_value(text)?;
    let of_rojo = project.get("schemaVersion").is_none();
    let tree = (project.as_object_mut())
        .with_context(|| format!("{} is no JSON object", path.display()))?
        .entry("tree")
        .or_insert_with(empty)
        .as_object_mut()
        .with_context(|| format!("The tree of {} is no JSON object", path.display()))?;
    for (service, part) in parts {
        let mut part = part.clone();
        if let Some(part) = part.as_mut().filter(|_| of_rojo) {
            written_for_rojo(tree.get(*service), part, service)?;
        }
        match node_giving(tree.get(*service), part.as_ref()) {
            Some(mut node) if tree.contains_key(*service) || node != empty() => {
                if let Some(was) = tree.get(*service).filter(|_| keeps_classes) {
                    keep_classes(was, &mut node);
                }
                tree.insert((*service).to_string(), node);
            }
            _ => {
                tree.remove(*service);
            }
        }
    }
    if tree.is_empty() && !text.contains("\"tree\"") {
        return Ok(text.to_string());
    }
    jsonc_holding(text, &project)
}

/// Brings the project files under `root` to `parts`.
pub(crate) fn write_project_parts<'a>(
    root: &Path,
    parts: impl IntoIterator<Item = (&'a Path, Option<&'a [u8]>)>,
) -> Result<Vec<PathBuf>> {
    let mut files = BTreeMap::<&Path, Vec<(&str, Option<Value>)>>::new();
    for (path, bytes) in parts {
        let (file, service) = project_part(path).context("Not a part of a project file")?;
        let part = bytes.map(serde_json::from_slice).transpose()?;
        files.entry(file).or_default().push((service, part));
    }
    for (file, parts) in &files {
        let path = root.join(file);
        let text = fs::read_to_string(&path)
            .with_context(|| format!("Failed to read {}", path.display()))?;
        let written = text_with_parts(&path, &text, parts, false)?;
        if written != text && is_private(root) {
            reach(&path, |at| fs::write(at, &written))?;
        } else if written != text {
            atomic_write_file(&path, written.as_bytes())?;
        }
    }
    Ok(files.into_keys().map(Path::to_path_buf).collect())
}

/// Whether `path` is a file of values in JSON, which both sides can change
/// apart: a metadata file, a model, a project file or a part of one.
pub(crate) fn is_described_json(path: &Path) -> bool {
    let name = path.file_name().and_then(|name| name.to_str());
    only_gives_values(path)
        || name.is_some_and(|name| {
            [".model.json", ".model.jsonc", ".model.renium.jsonc"]
                .iter()
                .any(|suffix| ends_with_ignore_ascii_case(name, suffix))
        })
}

/// Whether the file at `path` gives instances values and makes none by its
/// name.
pub(crate) fn only_gives_values(path: &Path) -> bool {
    is_metadata_sidecar(path) || is_nested_project_path(path) || project_part(path).is_some()
}

/// Tells the files of a project that make or describe instances without
/// being a script or a store.
pub(crate) struct DescribedFiles {
    project: Option<(LoadedProject, Vec<PathBuf>)>,
}

impl DescribedFiles {
    pub(crate) fn of(root: &Path) -> Result<Self> {
        let project = try_load_project(None, Some(root))?.filter(|loaded| loaded.root == root);
        Ok(Self::of_project(project))
    }

    /// Those of the project that `path` is in.
    pub(crate) fn around(path: &Path) -> Result<Self> {
        Ok(Self::of_project(try_load_project(None, Some(path))?))
    }

    /// Whether the project maps `folder` or something in it by itself.
    pub(crate) fn maps_from(&self, folder: &Path) -> bool {
        let sources = self.project.iter().flat_map(|(_, sources)| sources);
        let folder = absolute_path(folder);
        sources
            .into_iter()
            .any(|source| source.starts_with(&folder))
    }

    /// The files as many as `levels` below `folder`, but for what the project
    /// maps from there.
    pub(crate) fn within(&self, folder: &Path, levels: usize) -> Vec<PathBuf> {
        let mapped = |path: &Path| {
            let sources = self.project.as_ref().map(|(_, sources)| sources);
            sources.is_some_and(|sources| sources.contains(&absolute_path(path)))
        };
        let entries = walkdir::WalkDir::new(folder).min_depth(1).max_depth(levels);
        let entries = entries
            .into_iter()
            .filter_entry(|entry| !mapped(entry.path()));
        let files = entries.flatten().map(walkdir::DirEntry::into_path);
        files
            .filter(|path| {
                path.is_file()
                    && !crate::system::listing::is_apple_double(path)
                    && !crate::automation::tools::has_script_extension(path)
                    && self.holds(path)
            })
            .collect()
    }

    pub(super) fn of_project(project: Option<LoadedProject>) -> Self {
        let project = project.map(|loaded| {
            let sources = mapped_sources(&loaded);
            (loaded, sources)
        });
        Self { project }
    }

    pub(crate) fn holds(&self, path: &Path) -> bool {
        if project_part(path).is_some() {
            return true;
        }
        let Some((loaded, sources)) = &self.project else {
            return false;
        };
        if is_metadata_sidecar(path) {
            return true;
        }
        if loaded.project.sync_rules.is_empty() {
            return false;
        }
        let path = absolute_path(&loaded.root.join(path));
        let below = sources
            .iter()
            .find_map(|source| path.strip_prefix(source).ok());
        below
            .filter(|below| !below.as_os_str().is_empty())
            .and_then(|below| matching_sync_rule(loaded, below, &path).ok()?)
            .is_some_and(makes_an_instance)
    }
}
