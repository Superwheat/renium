use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ahash::{AHashMap, AHashSet};
use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use serde_json::{Map, Value, json};

use crate::editor::document::{
    EditorDocumentIndex, change_class, ensure_editor_source_target_with_index,
};
use crate::editor::sync::is_lua_source_class;
use crate::editor::twins::{self, Asked, Children, Sibling, child_files};
use crate::editor::types::{EditorInstancePath, EditorSourcePathSpec, EditorSourceTarget};
use crate::project::config;
use crate::project::package_links::LinkEnforcement;
use crate::settings::EXTERNAL_SOURCE_MARKER;
use crate::settings::bytecode::{SettingsBytecode, SettingsBytecodeInstance};
use crate::settings::equivalence::is_as_new;
use crate::settings::tree::{
    assign_editor_instance_paths, editor_child_stems, editor_service_root_index,
    settings_children_by_parent,
};
use crate::system::files::{
    check_utf8_name, ends_with_ignore_ascii_case, normalized_child_stem_key, path_key,
    sanitize_name, strip_extended_prefix,
};
use crate::system::listing::{ListedFiles, Listing};

pub(crate) const SOURCE_PATH_CONTEXT_PROPERTY: &str = "RunContext";

/// The fewest paths a worker builds at once.
const PATHS_PER_TASK: usize = 256;

#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) enum SourceContext {
    Client,
    Plugin,
    #[default]
    Other,
}

pub(crate) fn source_context(name: Option<&str>) -> SourceContext {
    match name {
        Some(name) if name.eq_ignore_ascii_case("Client") => SourceContext::Client,
        Some(name) if name.eq_ignore_ascii_case("Plugin") => SourceContext::Plugin,
        _ => SourceContext::Other,
    }
}

/// Only these facts affect a source file's suffix. The original value is still
/// decoded separately for export; this projection never becomes a saved field.
pub(crate) fn source_path_context_fact(value: &Value) -> Option<Value> {
    match source_context(run_context_name(value)) {
        SourceContext::Client => Some(json!("Client")),
        SourceContext::Plugin => Some(json!("Plugin")),
        SourceContext::Other => None,
    }
}

pub(crate) fn script_file_names(class_name: &str) -> Option<(&'static str, &'static str)> {
    script_file_names_for_run_context(class_name, None)
}

/// The file names a script takes in the project: `init{suffix}.{ext}` inside
/// a directory, or `{stem}{suffix}.{ext}` as a leaf file.
pub(crate) struct ProjectScriptFileNames {
    pub(crate) source_file_name: String,
    pub(crate) leaf_suffix: String,
    /// The script lives in a directory (`stem/init...`): it has children, or
    /// the project already keeps it in that form.
    pub(crate) directory: bool,
}

impl ProjectScriptFileNames {
    fn new(suffix: &str, extension: &str, directory: bool) -> Self {
        Self {
            source_file_name: format!("init{suffix}.{extension}"),
            leaf_suffix: format!("{suffix}.{extension}"),
            directory,
        }
    }

    /// The file, from the folder that the script is in.
    pub(crate) fn place(self, stem: &str) -> PathBuf {
        match self.directory {
            true => Path::new(stem).join(self.source_file_name),
            false => PathBuf::from(format!("{stem}{}", self.leaf_suffix)),
        }
    }
}

fn project_script_suffix<'a>(
    naming: &'a config::ProjectScriptNaming,
    class_name: &str,
    properties: &Map<String, Value>,
) -> Option<&'a str> {
    let run_context = properties.get(SOURCE_PATH_CONTEXT_PROPERTY);
    let run_context = source_context(run_context.and_then(run_context_name));
    script_suffix(naming, class_name, run_context)
}

pub(crate) fn script_suffix<'a>(
    naming: &'a config::ProjectScriptNaming,
    class_name: &str,
    run_context: SourceContext,
) -> Option<&'a str> {
    if class_name == "Script" && run_context == SourceContext::Client {
        Some(&naming.client_run_context_suffix)
    } else if class_name == "Script" && run_context == SourceContext::Plugin {
        Some(&naming.plugin_suffix)
    } else {
        match class_name {
            "Script" => Some(&naming.server_suffix),
            "LocalScript" => Some(&naming.client_suffix),
            "ModuleScript" => Some(&naming.module_suffix),
            _ => None,
        }
    }
}

pub(crate) fn default_script_extension(policy: config::ScriptExtensionPolicy) -> &'static str {
    match policy {
        config::ScriptExtensionPolicy::Lua => "lua",
        config::ScriptExtensionPolicy::Preserve | config::ScriptExtensionPolicy::Luau => "luau",
    }
}

/// The file of a script: `stem/init` with children and a leaf file without, or
/// `stem/init` without too where the script `keeps` the folder it has.
#[allow(clippy::too_many_arguments)]
fn named_script_path(
    naming: &config::ProjectScriptNaming,
    parent_dir: &Path,
    fs_stem: &str,
    has_children: bool,
    class_name: &str,
    properties: &Map<String, Value>,
    is_file: &dyn Fn(&Path) -> bool,
    keeps: bool,
) -> Option<PathBuf> {
    let suffix = project_script_suffix(naming, class_name, properties)?;
    let keeps = keeps || naming.keeps_folders;
    let in_form = |in_folder: bool, extension: &str| match in_folder {
        true => {
            let mut path = parent_dir.join(fs_stem);
            path.push(format!("init{suffix}.{extension}"));
            path
        }
        false => parent_dir.join(format!("{fs_stem}{suffix}.{extension}")),
    };
    let extensions: &[&str] = match naming.extension {
        config::ScriptExtensionPolicy::Lua => &["lua"],
        config::ScriptExtensionPolicy::Luau => &["luau"],
        config::ScriptExtensionPolicy::Preserve => &["luau", "lua"],
    };
    if extensions.len() == 1 && (has_children || !keeps) {
        return Some(in_form(has_children, extensions[0]));
    }
    let standing = |in_folder: bool| {
        let mut files = (extensions.iter()).map(|extension| in_form(in_folder, extension));
        files.find(|file| is_file(file))
    };
    let leaf = if has_children { None } else { standing(false) };
    let standing = leaf.or_else(|| (has_children || keeps).then(|| standing(true))?);
    Some(standing.unwrap_or_else(|| in_form(has_children, extensions[0])))
}

/// The file of a script in the other form than `path`: a leaf file of
/// `stem/init` and the other way around.
pub(crate) fn in_other_form(
    path: &Path,
    class_name: &str,
    properties: &Map<String, Value>,
) -> Option<PathBuf> {
    let folder = path.parent()?;
    let naming = config::cached_script_naming(folder);
    let suffix = project_script_suffix(&naming, class_name, properties)?;
    let ending = format!("{suffix}.{}", path.extension()?.to_str()?);
    let stem = path.file_name()?.to_str()?.strip_suffix(&ending)?;
    Some(if stem == "init" {
        folder.with_file_name(format!("{}{ending}", folder.file_name()?.to_str()?))
    } else {
        folder.join(stem).join(format!("init{ending}"))
    })
}

/// Whether a script's file is the `init` of a folder.
pub(crate) fn is_folder_form(path: &Path) -> bool {
    let file = path.file_name().and_then(|file| file.to_str());
    file.filter(|file| file.starts_with("init"))
        .zip(path.parent())
        .is_some_and(|(file, folder)| {
            let naming = config::cached_script_naming(folder);
            infer_source_script(file, &naming).is_some_and(|(_, name, _)| name.is_none())
        })
}

/// The names and form a captured script takes in the project: an existing
/// file keeps its form (`stem/init...` or a leaf file) and its extension, and
/// only a script without one gets the configured default naming. Existing
/// files are looked for under `layout_dir`, the project's own directory when
/// `parent_dir` is a stage that carries no copy of the project's files.
pub(crate) fn project_script_file_names_in_layout(
    parent_dir: &Path,
    layout_dir: &Path,
    fs_stem: &str,
    has_children: bool,
    class_name: &str,
    properties: &Map<String, Value>,
) -> Option<ProjectScriptFileNames> {
    project_script_file_names_with_lookup(
        parent_dir,
        layout_dir,
        fs_stem,
        has_children,
        class_name,
        properties,
        |path| path.is_file(),
        |path| path.is_dir(),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn project_script_file_names_with_lookup(
    parent_dir: &Path,
    layout_dir: &Path,
    fs_stem: &str,
    has_children: bool,
    class_name: &str,
    properties: &Map<String, Value>,
    is_file: impl Fn(&Path) -> bool,
    is_dir: impl Fn(&Path) -> bool,
) -> Option<ProjectScriptFileNames> {
    let naming = config::cached_script_naming(parent_dir);
    let policy = naming.extension;
    let suffix = project_script_suffix(&naming, class_name, properties)?;
    let extensions: &[&str] = match policy {
        config::ScriptExtensionPolicy::Lua => &["lua"],
        config::ScriptExtensionPolicy::Luau => &["luau"],
        config::ScriptExtensionPolicy::Preserve => &["luau", "lua"],
    };
    let script_dir = layout_dir.join(fs_stem);
    let mut has_dir = None;
    // The metadata of a Script can give its context, which its file's name
    // then does not tell.
    let server = (class_name == "Script").then_some(naming.server_suffix.as_str());
    for standing in std::iter::once(suffix).chain(server.filter(|server| *server != suffix)) {
        if !has_children {
            for extension in extensions {
                if is_file(&layout_dir.join(format!("{fs_stem}{standing}.{extension}"))) {
                    return Some(ProjectScriptFileNames::new(suffix, extension, false));
                }
            }
        }
        if *has_dir.get_or_insert_with(|| is_dir(&script_dir)) {
            for extension in extensions {
                if is_file(&script_dir.join(format!("init{standing}.{extension}"))) {
                    return Some(ProjectScriptFileNames::new(suffix, extension, true));
                }
            }
        }
    }
    Some(ProjectScriptFileNames::new(
        suffix,
        default_script_extension(policy),
        has_children,
    ))
}

/// The file of a script among those that exist: one without children may
/// stand in a folder of its own.
pub(crate) fn existing_script_path(
    parent_dir: &Path,
    fs_stem: &str,
    has_children: bool,
    class_name: &str,
    properties: &Map<String, Value>,
    is_file: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let naming = config::cached_script_naming(parent_dir);
    let policy = naming.extension;
    let suffix = project_script_suffix(&naming, class_name, properties)?;
    let extensions: &[&str] = match policy {
        config::ScriptExtensionPolicy::Lua => &["lua"],
        config::ScriptExtensionPolicy::Luau => &["luau"],
        config::ScriptExtensionPolicy::Preserve => &["luau", "lua"],
    };
    let alone = (extensions.iter().filter(|_| !has_children))
        .map(|extension| parent_dir.join(format!("{fs_stem}{suffix}.{extension}")));
    let in_folder = (extensions.iter()).map(|extension| {
        parent_dir
            .join(fs_stem)
            .join(format!("init{suffix}.{extension}"))
    });
    alone.chain(in_folder).find(|path| is_file(path))
}

/// The file of the script that what is in `folder` stands below.
pub(crate) fn script_of_folder(folder: &Path) -> Option<PathBuf> {
    let (above, name) = (folder.parent()?, folder.file_name()?.to_str()?);
    let contexts = [None, Some("Client"), Some("Plugin")];
    let kinds = ["ModuleScript", "LocalScript"].map(|class| (class, None));
    let kinds = (kinds.into_iter()).chain(contexts.map(|context| ("Script", context)));
    kinds.into_iter().find_map(|(class_name, context)| {
        let context = context.map(|name| (SOURCE_PATH_CONTEXT_PROPERTY.to_string(), json!(name)));
        let properties = context.into_iter().collect();
        existing_script_path(above, name, false, class_name, &properties, Path::is_file)
    })
}

pub(crate) fn project_script_path(
    parent_dir: &Path,
    fs_stem: &str,
    has_children: bool,
    class_name: &str,
    properties: &Map<String, Value>,
    is_file: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    if !is_lua_source_class(class_name) {
        return None;
    }
    named_script_path(
        &config::cached_script_naming(parent_dir),
        parent_dir,
        fs_stem,
        has_children,
        class_name,
        properties,
        is_file,
        false,
    )
}

/// The files of a service who asks after a few: those of the listing this thread holds of its
/// folder, else those of the folders asked about, each listed once a second
/// file of it is: Windows takes as long to list a folder as to say whether one
/// file is there.
struct AskedFiles {
    held: Option<ListedFiles>,
    folders: RefCell<HashMap<PathBuf, Option<ListedFiles>>>,
}

impl AskedFiles {
    fn of(service_dir: &Path) -> Self {
        Self {
            held: Listing::held_files(service_dir),
            folders: RefCell::default(),
        }
    }

    fn has(&self, path: &Path) -> bool {
        if let Some(held) = &self.held {
            return held.has(path);
        }
        let Some(folder) = path.parent() else {
            return false;
        };
        let mut folders = self.folders.borrow_mut();
        let Some(files) = folders.get_mut(folder) else {
            folders.insert(folder.to_path_buf(), None);
            return config::lent::stands(path);
        };
        let files = files.get_or_insert_with(|| {
            Listing::level(folder).map_or_else(
                |_| ListedFiles::unknown(folder),
                |level| ListedFiles::of(&level, folder),
            )
        });
        files.has(path)
    }
}

pub(crate) fn script_file_names_for_run_context(
    class_name: &str,
    run_context: Option<&str>,
) -> Option<(&'static str, &'static str)> {
    match class_name {
        "Script" if run_context.is_some_and(|value| value.eq_ignore_ascii_case("Client")) => {
            Some(("init.client.luau", ".client.luau"))
        }
        "Script" if run_context.is_some_and(|value| value.eq_ignore_ascii_case("Plugin")) => {
            Some(("init.plugin.luau", ".plugin.luau"))
        }
        "Script" => Some(("init.server.luau", ".server.luau")),
        "LocalScript" => Some(("init.client.luau", ".client.luau")),
        "ModuleScript" => Some(("init.luau", ".luau")),
        _ => None,
    }
}

pub(crate) fn run_context_name(value: &Value) -> Option<&str> {
    value.as_str().or_else(|| {
        value.as_object().and_then(|object| {
            object
                .get("name")
                .or_else(|| object.get("Name"))
                .and_then(Value::as_str)
        })
    })
}

pub(crate) fn editor_run_context_value(name: &str) -> Value {
    json!({
        "_type": "EnumItem",
        "enumType": "Enum.RunContext",
        "name": name,
    })
}

fn build_editor_source_path_map(
    document: &SettingsBytecode,
    service: &str,
    service_dir: &Path,
    listed: &ListedFiles,
) -> HashMap<String, EditorSourceTarget> {
    let children_by_parent = settings_children_by_parent(document);
    let Some(root_index) = editor_service_root_index(document, service) else {
        return HashMap::new();
    };
    let mut map = HashMap::new();
    let mut walk = EditorSourceMapWalk {
        document,
        all_children: Children::default(),
        is_file: &|path| listed.has(path),
        children_by_parent: &children_by_parent,
        service,
        map: &mut map,
        path_segments: vec![document.instances[root_index].name.clone()],
        path_ordinals: vec![1],
    };
    walk.append_children(&children_by_parent[root_index], service_dir);
    map
}

pub(crate) fn editor_source_index(
    document: &SettingsBytecode,
    service: &str,
    service_dir: &Path,
    source_path: &Path,
    children: &EditorDocumentIndex,
) -> Option<(usize, EditorSourceTarget)> {
    let spec = infer_editor_source_path_spec_in_service(service_dir, service, source_path)?;
    let mut index = editor_service_root_index(document, service)?;
    let mut path_segments = vec![document.instances[index].name.clone()];
    let mut path_ordinals = vec![1];
    for level in 0..=spec.parent_components.len() {
        let child = children.child_of(document, index, &spec, level)?;
        path_segments.push(document.instances[child].name.clone());
        path_ordinals.push(children.name_ordinal(document, index, child));
        index = child;
    }
    let instance = &document.instances[index];
    if instance.class_name != spec.class_name || !is_lua_source_class(&instance.class_name) {
        return None;
    }
    if let Some(expected) = spec.run_context.as_deref() {
        let held = instance.properties.get("RunContext");
        let read = || children.contexts.get(&index)?.as_deref();
        let actual = held.and_then(run_context_name).or_else(read);
        if source_context(actual) != source_context(Some(expected)) {
            return None;
        }
    }
    Some((
        index,
        EditorSourceTarget {
            service: service.to_string(),
            settings_id: Some(instance.settings_id.clone()),
            path_segments,
            path_ordinals,
            class_name: instance.class_name.clone(),
        },
    ))
}

pub(crate) struct EditorDirectoryTarget {
    pub(crate) path_segments: Vec<String>,
    pub(crate) path_ordinals: Vec<usize>,
    /// The instances between the service and the directory.
    pub(crate) above: Vec<usize>,
    pub(crate) settings_ids: Vec<String>,
}

/// `children_by_parent` is the document's `settings_children_by_parent`.
pub(crate) fn editor_directory_target(
    document: &SettingsBytecode,
    children_by_parent: &[Vec<usize>],
    service: &str,
    service_dir: &Path,
    directory: &Path,
) -> Option<EditorDirectoryTarget> {
    let root_index = editor_service_root_index(document, service)?;
    let relative = directory.strip_prefix(service_dir).ok()?;
    let mut index = root_index;
    let mut path_segments = vec![document.instances[root_index].name.clone()];
    let mut path_ordinals = vec![1];
    let mut above = Vec::new();
    let mut folder = service_dir.to_path_buf();
    for component in relative.components() {
        let std::path::Component::Normal(component) = component else {
            return None;
        };
        let (stem, id) = config::name_and_row(component.to_str()?);
        let stems = editor_child_stems(document, &children_by_parent[index]);
        let mut found = stems.iter().find(|(_, own, _)| own == stem);
        let naming = config::cached_script_naming(&folder);
        if let Some(id) = id {
            found = (stems.iter()).find(|(row, ..)| document.instances[*row].settings_id == id);
        } else if naming.apart && folder.join(stem).is_dir() {
            let namesakes = twins::namesakes_of(document, &children_by_parent[index]);
            let row = twins::row_of(
                &naming,
                (&folder, stem, &folder.join(stem)),
                Asked::Folder,
                (&namesakes, found.map(|(row, ..)| *row)),
                &|row, asked| Sibling::of(document, row, children_by_parent, None, asked),
                &config::lent::stands,
            )?;
            found = stems.iter().find(|(own, ..)| *own == row);
        }
        let &(child_index, _, child_ordinal) = found?;
        folder.push(stem);
        above.push(index);
        index = child_index;
        path_segments.push(document.instances[index].name.clone());
        path_ordinals.push(child_ordinal);
    }
    let mut settings_ids = Vec::new();
    let mut pending = vec![index];
    while let Some(current) = pending.pop() {
        settings_ids.push(document.instances[current].settings_id.clone());
        pending.extend(&children_by_parent[current]);
    }
    Some(EditorDirectoryTarget {
        path_segments,
        path_ordinals,
        above,
        settings_ids,
    })
}

/// Gives `document`, the store of `service_dir`, a row for each script file in the
/// `folders` below that.
pub(crate) fn take_in_folders(
    document: &mut SettingsBytecode,
    service_dir: &Path,
    folders: &[&Path],
) -> Result<()> {
    let service = document.instances[0].name.clone();
    let mut index = EditorDocumentIndex::new(document);
    for folder in folders {
        for file in Listing::of(folder).all_under(folder)? {
            let spec = infer_editor_source_path_spec_in_service(service_dir, &service, file);
            if let Some(spec) = spec {
                let index = &mut index;
                ensure_editor_source_target_with_index(document, &spec, &|_| false, index)?;
            }
        }
    }
    Ok(())
}

pub(crate) fn merge_editor_source_files_into_document(
    document: &mut SettingsBytecode,
    service: &str,
    service_dir: &Path,
) -> Result<HashMap<String, PathBuf>> {
    let link_enforcement = service_dir
        .parent()
        .map(packed_link_enforcement)
        .transpose()?
        .flatten();
    let files = service_source_files(service, service_dir)?;
    let links = link_enforcement.as_ref();
    Ok(merge_source_files(document, service, service_dir, links, &files)?.files)
}

/// What merging script files into a document did.
pub(crate) struct MergedScripts {
    /// The file of each script by its settings id.
    pub(crate) files: HashMap<String, PathBuf>,
    /// The Folders that stand for a folder of script files that is gone.
    pub(crate) left_folders: Vec<String>,
}

/// The script files of a service whose store does not hold just the scripts
/// they stand for: another tool made, renamed or removed some.
pub(crate) struct ServiceScripts {
    service: String,
    service_dir: PathBuf,
    links: Option<LinkEnforcement>,
    files: SourceFiles,
}

/// The file of each instance that is a script, where the store of `service`
/// places it in `folder`.
pub(crate) struct ScriptPlaces {
    service: String,
    folder: PathBuf,
    paths: Vec<Option<PathBuf>>,
}

impl ScriptPlaces {
    /// The paths by instance where they are those of `service` in `folder`.
    pub(crate) fn of(self, service: &str, folder: &Path) -> Option<Vec<Option<PathBuf>>> {
        (self.service == service && self.folder == folder).then_some(self.paths)
    }
}

/// What the script files of a store say about it.
#[derive(Default)]
pub(crate) struct StoreScripts {
    /// The store whole with the scripts of its files, where it held others.
    pub(crate) merged: Option<SettingsBytecode>,
    /// Each file that does not stand where the store places it, with that
    /// place.
    pub(crate) moves: Vec<FileMove>,
    pub(crate) places: Option<ScriptPlaces>,
}

enum Compared {
    InStep(Option<ScriptPlaces>),
    Ahead(Box<ServiceScripts>),
}

impl ServiceScripts {
    /// None where `document`, the store at `settings`, holds just the scripts
    /// that have files, or the store has no folder of script files.
    pub(crate) fn ahead_of(settings: &Path, document: &SettingsBytecode) -> Result<Option<Self>> {
        Ok(match Self::compared(settings, document)? {
            Compared::InStep(_) => None,
            Compared::Ahead(scripts) => Some(*scripts),
        })
    }

    /// The scripts of a store are the ones that have files, but for packed
    /// link scripts, which need none, and the root, whose file is the `init`
    /// of the folder itself.
    fn compared(settings: &Path, document: &SettingsBytecode) -> Result<Compared> {
        let Some((service_dir, loaded)) = crate::project::storage::script_folder(settings) else {
            return Ok(Compared::InStep(None));
        };
        let _span = crate::app::profile::span("script files compared");
        let service = crate::bytecode::edit::bytecode_service_name(document, settings, "");
        let mut files = service_source_files(&service, &service_dir)?;
        if let Some(loaded) = loaded {
            files.scripts = config::scripts_of_folder(&loaded, &service_dir, files.scripts)?;
        }
        let scripts = (document.instances.iter().enumerate())
            .filter(|(_, instance)| {
                instance.parent_index.is_some() && is_lua_source_class(&instance.class_name)
            })
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        let is_file = |path: &Path| files.listed.has(path);
        let places = source_paths_among(document, &service, &service_dir, &scripts, &is_file, true);
        let mut missing = (files.scripts.iter())
            .map(|(path, _)| path_key(path))
            .collect::<AHashSet<_>>();
        let mut fileless = Vec::new();
        for (&script, place) in scripts.iter().zip(&places) {
            if !(place.as_ref()).is_some_and(|place| missing.remove(&path_key(place))) {
                fileless.push(script);
            }
        }
        let links = match missing.is_empty() && fileless.is_empty() {
            true => None,
            false => packed_link_enforcement(service_dir.parent().unwrap_or(&service_dir))?,
        };
        let packed = packed_link_scripts(document, &service, links.as_ref(), &fileless);
        if missing.is_empty() && packed.len() == fileless.len() {
            let mut paths = vec![None; document.instances.len()];
            for (script, place) in scripts.into_iter().zip(places) {
                paths[script] = place;
            }
            return Ok(Compared::InStep(Some(ScriptPlaces {
                service,
                folder: service_dir,
                paths,
            })));
        }
        Ok(Compared::Ahead(Box::new(Self {
            service,
            service_dir,
            links,
            files,
        })))
    }

    /// `merge_source_files` of these files.
    pub(crate) fn merge_into(&self, document: &mut SettingsBytecode) -> Result<MergedScripts> {
        merge_source_files(
            document,
            &self.service,
            &self.service_dir,
            self.links.as_ref(),
            &self.files,
        )
    }

    /// What the files of the store at `settings` say about `document`, as the
    /// store was read.
    pub(crate) fn merged(settings: &Path, document: &SettingsBytecode) -> Result<StoreScripts> {
        let mut scripts = match Self::compared(settings, document)? {
            Compared::InStep(places) => {
                return Ok(StoreScripts {
                    places,
                    ..Default::default()
                });
            }
            Compared::Ahead(scripts) => scripts,
        };
        let mut whole = SettingsBytecode::read_file(settings)?;
        let mut files = scripts.merge_into(&mut whole)?.files;
        let paths =
            build_editor_source_paths_by_index(&whole, &scripts.service, &scripts.service_dir);
        let moves = (whole.instances.iter().zip(&paths))
            .filter_map(|(instance, place)| {
                let (file, mut place) = (
                    files.remove(&instance.settings_id)?,
                    place.as_ref()?.clone(),
                );
                crate::bytecode::preserve_source_path_extension(&file, &mut place);
                (path_key(&file) != path_key(&place)).then_some((file, place))
            })
            .collect();
        Ok(StoreScripts {
            merged: Some(whole),
            moves,
            places: Some(ScriptPlaces {
                service: std::mem::take(&mut scripts.service),
                folder: std::mem::take(&mut scripts.service_dir),
                paths,
            }),
        })
    }
}

/// The link enforcement of the project above `src_root`, built once for
/// every document an operation merges: None without a project or an active
/// manifest at its root; a package that cannot be read or resolved is an
/// error, never "nothing is packed", so a fileless packed script is not
/// demoted to a Folder. The lookup stops at the nearest project root, so a
/// manifest of an enclosing folder never applies to a project inside it.
pub(crate) fn packed_link_enforcement(src_root: &Path) -> Result<Option<LinkEnforcement>> {
    let Some(project_root) = src_root
        .ancestors()
        .find(|ancestor| ancestor.join("renium.project.jsonc").is_file())
        .filter(|project_root| project_root.join("renium-link.json").is_file())
    else {
        return Ok(None);
    };
    let enforcement =
        crate::project::package_links::build_package_enforcement(project_root, src_root)
            .with_context(|| {
                format!(
                    "Could not place the packed link scripts of {}",
                    project_root.display()
                )
            })?;
    Ok(enforcement.is_active().then_some(enforcement))
}

type SourceFile = (PathBuf, EditorSourcePathSpec);

/// The script files of a service with the instance each one's path names.
#[derive(Default)]
struct SourceFiles {
    scripts: Vec<SourceFile>,
    listed: ListedFiles,
}

/// A script file and the place its store gives it.
pub(crate) type FileMove = (PathBuf, PathBuf);

fn service_source_files(service: &str, service_dir: &Path) -> Result<SourceFiles> {
    if !service_dir.is_dir() {
        return Ok(SourceFiles::default());
    }
    let mut scripts = Vec::new();
    let naming = config::script_naming_throughout(service_dir);
    let listing = Listing::of(service_dir);
    for file in listing.all_under(service_dir)? {
        let spec = match &naming {
            Some(naming) => named_source_path_spec(naming, service_dir, service, file),
            None => infer_editor_source_path_spec_in_service(service_dir, service, file),
        };
        if let Some(spec) = spec {
            check_utf8_name(file)?;
            scripts.push((file.clone(), spec));
        }
    }
    twins::luau_first(&mut scripts, |(file, _)| file);
    let listed = ListedFiles::of(&listing, service_dir);
    Ok(SourceFiles { scripts, listed })
}

/// Gives `document` the scripts that `files` hold, as a push does: a file it
/// has no script for adds one, and a script whose file is gone goes with it,
/// or stays as a Folder where it holds something else. A script that holds its
/// own text, as a sync rule makes it, never had a file.
fn merge_source_files(
    document: &mut SettingsBytecode,
    service: &str,
    service_dir: &Path,
    link_enforcement: Option<&LinkEnforcement>,
    files: &SourceFiles,
) -> Result<MergedScripts> {
    let source_paths = build_editor_source_path_map(document, service, service_dir, &files.listed);
    let mut actual_source_paths = HashMap::new();
    let mut index = None;
    let mut of_rows = config::lent::scripts_of_rows(service_dir);
    if !of_rows.is_empty() {
        // Studio's rows have taken the place of those that these are of.
        let rows = document.instances.iter();
        let rows = rows.map(|row| &*row.settings_id).collect::<HashSet<_>>();
        of_rows.retain(|row, _| rows.contains(&**row));
    }
    let of_rows = of_rows.into_iter();
    let of_rows =
        (of_rows.map(|(row, script)| (path_key(&script), row))).collect::<HashMap<_, _>>();
    for (path, spec) in &files.scripts {
        let settings_id = if let Some(row) = of_rows.get(&path_key(path)) {
            Some(row.clone())
        } else if let Some(target) = source_paths.get(&path_key(path)) {
            target.settings_id.clone()
        } else {
            let index = index.get_or_insert_with(|| EditorDocumentIndex::new(document));
            let made = ensure_editor_source_target_with_index(document, spec, &|_| false, index)?;
            made.target.settings_id
        };
        let settings_id = settings_id.context("Source file target has no settings ID")?;
        if let Some(previous) = actual_source_paths.insert(settings_id, path.clone())
            && path_key(&previous) != path_key(path)
        {
            bail!(
                "{} and {} are files of the same instance; rename or remove one of them",
                config::project_file_of(&previous).display(),
                config::project_file_of(path).display()
            );
        }
    }

    let mut gone = (document.instances.iter().enumerate())
        .filter(|(_, instance)| {
            instance.parent_index.is_some()
                && is_lua_source_class(&instance.class_name)
                && !actual_source_paths.contains_key(&instance.settings_id)
        })
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    let packed = packed_link_scripts(document, service, link_enforcement, &gone);
    gone.retain(|&index| !packed.contains(&index) && !has_own_text(&document.instances[index]));
    let left_folders = remove_scripts_without_files(document, service, service_dir, gone)?;
    Ok(MergedScripts {
        files: actual_source_paths,
        left_folders,
    })
}

/// Whether a script holds its text in the store, and not in a file.
pub(crate) fn has_own_text(script: &SettingsBytecodeInstance) -> bool {
    let text = script.properties.get("Source").and_then(Value::as_str);
    text.is_some_and(|text| !text.is_empty() && text != EXTERNAL_SOURCE_MARKER)
}

/// Removes the scripts `gone`, but for those that hold an instance that
/// stays, which become Folders, and the Folders that went with them. Gives the
/// paths of those that hold something else and stay.
pub(crate) fn remove_scripts_without_files(
    document: &mut SettingsBytecode,
    service: &str,
    service_dir: &Path,
    gone: Vec<usize>,
) -> Result<Vec<String>> {
    if gone.is_empty() {
        return Ok(Vec::new());
    }
    let (went, left) = rows_that_went(document, service, service_dir, &gone);
    let left = crate::bytecode::target::path_texts(document, &left);
    for index in gone.into_iter().filter(|index| !went.contains(index)) {
        change_class(&mut document.instances[index], "Folder");
    }
    if !went.is_empty() {
        let went = went.into_iter().collect::<Vec<_>>();
        crate::settings::instance::remove_instances_at_indices(document, &went, true)?;
    }
    Ok(left)
}

/// Those of the scripts `gone` and of the Folders whose folder in the source
/// tree went with them that hold nothing else, and the topmost ones of the
/// Folders that do.
fn rows_that_went(
    document: &SettingsBytecode,
    service: &str,
    service_dir: &Path,
    gone: &[usize],
) -> (HashSet<usize>, Vec<usize>) {
    let files = selected_editor_source_paths(document, service, service_dir, gone);
    let instances = &document.instances;
    let parents = (instances.iter().filter_map(|row| row.parent_index)).collect::<HashSet<_>>();
    let mut went = gone.iter().copied().collect::<HashSet<_>>();
    let mut folders = Vec::with_capacity(gone.len());
    for (&script, file) in gone.iter().zip(&files) {
        let mut at = match parents.contains(&script) {
            true => Some(script),
            false => instances[script].parent_index,
        };
        let mut folder = file.as_deref().and_then(Path::parent);
        let mut above = Vec::new();
        while let (Some(index), Some(path)) = (at, folder)
            && path != service_dir
            && !path.exists()
        {
            above.push(index);
            at = instances[index].parent_index;
            folder = path.parent();
        }
        let is_bare = |row: &&usize| {
            let instance = &instances[**row];
            instance.class_name == "Folder" && is_as_new(instance)
        };
        went.extend(above.iter().filter(is_bare));
        folders.push(above);
    }
    let mut stays = vec![false; instances.len()];
    for index in (0..instances.len()).filter(|index| !went.contains(index)) {
        let mut above = Some(index);
        while let Some(index) = above.filter(|index| !std::mem::replace(&mut stays[*index], true)) {
            above = instances[index].parent_index;
        }
    }
    let is_folder = |row: usize| went.contains(&row) || instances[row].class_name == "Folder";
    let topmost = |above: &Vec<usize>| {
        let mut above = above.iter().rev().copied();
        above.find(|row| stays[*row] && is_folder(*row))
    };
    let left = folders.iter().filter_map(topmost);
    let left = left.collect::<std::collections::BTreeSet<_>>();
    went.retain(|row| !stays[*row]);
    (went, left.into_iter().collect())
}

/// Scripts inside a read-only link package keep their text in the store
/// (`rbx lkp` inlines it and removes the file), so a missing file is not a
/// deletion for them.
pub(crate) fn packed_link_scripts(
    document: &SettingsBytecode,
    service: &str,
    link_enforcement: Option<&LinkEnforcement>,
    candidates: &[usize],
) -> HashSet<usize> {
    let Some(enforcement) = link_enforcement.filter(|_| !candidates.is_empty()) else {
        return HashSet::new();
    };
    let paths = build_editor_instance_paths(document, service);
    candidates
        .iter()
        .copied()
        .filter(|index| {
            paths
                .get(*index)
                .and_then(Option::as_ref)
                .is_some_and(|path| {
                    enforcement
                        .read_only_package_for_path(
                            service,
                            &path.path_segments,
                            &path.path_ordinals,
                        )
                        .is_some()
                })
        })
        .collect()
}

/// The file of each instance that is a script, where the files have it.
pub(crate) fn build_editor_source_paths_by_index(
    document: &SettingsBytecode,
    service: &str,
    service_dir: &Path,
) -> Vec<Option<PathBuf>> {
    source_paths_by_index(document, service, service_dir, true)
}

/// The file of each instance that is a script, named after the document alone:
/// the files may still be those of other instances.
pub(crate) fn named_source_paths_by_index(
    document: &SettingsBytecode,
    service: &str,
    service_dir: &Path,
) -> Vec<Option<PathBuf>> {
    source_paths_by_index(document, service, service_dir, false)
}

fn source_paths_by_index(
    document: &SettingsBytecode,
    service: &str,
    service_dir: &Path,
    keeps: bool,
) -> Vec<Option<PathBuf>> {
    let scripts = (document.instances.iter().enumerate())
        .filter(|(_, instance)| is_lua_source_class(&instance.class_name))
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    let mut paths = vec![None; document.instances.len()];
    let of_scripts = selected_source_paths(document, service, service_dir, &scripts, keeps);
    for (index, path) in scripts.into_iter().zip(of_scripts) {
        paths[index] = path;
    }
    paths
}

pub(crate) fn build_editor_source_paths_by_index_with_children(
    document: &SettingsBytecode,
    service: &str,
    service_dir: &Path,
    children_by_parent: &[Vec<usize>],
) -> Vec<Option<PathBuf>> {
    source_paths_for_rows(
        document,
        service,
        service_dir,
        children_by_parent,
        0..document.instances.len(),
    )
}

/// Full sibling context; results follow selected row order. Only scripts need paths.
pub(crate) fn selected_editor_source_paths(
    document: &SettingsBytecode,
    service: &str,
    service_dir: &Path,
    selected: &[usize],
) -> Vec<Option<PathBuf>> {
    selected_source_paths(document, service, service_dir, selected, false)
}

/// `selected_editor_source_paths` where the files have the scripts.
pub(crate) fn standing_source_paths(
    document: &SettingsBytecode,
    service: &str,
    service_dir: &Path,
    selected: &[usize],
) -> Vec<Option<PathBuf>> {
    selected_source_paths(document, service, service_dir, selected, true)
}

fn selected_source_paths(
    document: &SettingsBytecode,
    service: &str,
    service_dir: &Path,
    selected: &[usize],
    keeps: bool,
) -> Vec<Option<PathBuf>> {
    const ASKED_ALONE: usize = 8;
    let listed = AskedFiles::of(service_dir);
    let is_file: &dyn Fn(&Path) -> bool = match selected.len() > ASKED_ALONE {
        true => &|path| listed.has(path),
        false => &config::lent::stands,
    };
    source_paths_among(document, service, service_dir, selected, is_file, keeps)
}

/// `selected_editor_source_paths` where files also stand at the places
/// `moved` names, whatever is there now.
pub(crate) fn source_paths_with_moved(
    document: &SettingsBytecode,
    service: &str,
    service_dir: &Path,
    selected: &[usize],
    moved: &HashMap<PathBuf, PathBuf>,
) -> Vec<Option<PathBuf>> {
    let listed = AskedFiles::of(service_dir);
    let is_file = |path: &Path| moved.contains_key(path) || listed.has(path);
    source_paths_among(document, service, service_dir, selected, &is_file, true)
}

/// `selected_editor_source_paths` where `is_file` says which files exist, and
/// a script without children `keeps` the folder it has.
pub(crate) fn source_paths_among(
    document: &SettingsBytecode,
    service: &str,
    service_dir: &Path,
    selected: &[usize],
    is_file: &dyn Fn(&Path) -> bool,
    keeps: bool,
) -> Vec<Option<PathBuf>> {
    if !selected
        .iter()
        .any(|&index| is_lua_source_class(&document.instances[index].class_name))
    {
        return vec![None; selected.len()];
    }
    let _span = crate::app::profile::span("script paths");
    let contains_source = rows_with_sources(document, selected.iter().copied());
    let mut children = ahash::AHashMap::<usize, Vec<usize>>::new();
    for (index, instance) in document.instances.iter().enumerate() {
        if let Some(parent) = instance.parent_index
            && contains_source.get(parent) == Some(&true)
        {
            children.entry(parent).or_default().push(index);
        }
    }
    let mut paths = HashMap::new();
    let mut walk = EditorSourcePathWalk {
        document,
        all_children: Children::default(),
        naming: config::script_naming_throughout(service_dir),
        children: &|index| children.get(&index).map_or(&[][..], Vec::as_slice),
        contains_source: &contains_source,
        is_file,
        keeps,
        out: &mut |index, path| {
            paths.insert(index, path);
        },
    };
    walk.append_service(service, service_dir);
    let mut paths = selected.iter().map(|index| paths.remove(index)).collect();
    name_scripts_of_rows(document, service_dir, selected, &mut paths);
    paths
}

fn source_paths_for_rows(
    document: &SettingsBytecode,
    service: &str,
    service_dir: &Path,
    children_by_parent: &[Vec<usize>],
    selected: impl IntoIterator<Item = usize>,
) -> Vec<Option<PathBuf>> {
    let _span = crate::app::profile::span("script paths");
    let mut out = vec![None; document.instances.len()];
    let contains_source = rows_with_sources(document, selected);
    let listed = AskedFiles::of(service_dir);
    let mut walk = EditorSourcePathWalk {
        document,
        all_children: Children::default(),
        naming: config::script_naming_throughout(service_dir),
        children: &|index| {
            (children_by_parent.get(index)).map_or(&[][..], |children| children.as_slice())
        },
        contains_source: &contains_source,
        is_file: &|path| listed.has(path),
        keeps: false,
        out: &mut |index, path| out[index] = Some(path),
    };
    walk.append_service(service, service_dir);
    let rows = (0..document.instances.len()).collect::<Vec<_>>();
    name_scripts_of_rows(document, service_dir, &rows, &mut out);
    out
}

/// Gives those of `rows` whose names do not lead to their scripts in a staged
/// copy the paths of these.
fn name_scripts_of_rows(
    document: &SettingsBytecode,
    service_dir: &Path,
    rows: &[usize],
    paths: &mut Vec<Option<PathBuf>>,
) {
    let mut scripts = config::lent::scripts_of_rows(service_dir);
    if scripts.is_empty() {
        return;
    }
    for (row, path) in rows.iter().zip(paths) {
        if let Some(script) = scripts.remove(&document.instances[*row].settings_id) {
            *path = Some(script);
        }
    }
}

/// Which rows are scripts of `selected` or hold some.
fn rows_with_sources(
    document: &SettingsBytecode,
    selected: impl IntoIterator<Item = usize>,
) -> Vec<bool> {
    let mut contains_source = vec![false; document.instances.len()];
    for index in selected {
        if !is_lua_source_class(&document.instances[index].class_name) {
            continue;
        }
        let mut current = Some(index);
        while let Some(index) = current
            && let Some(holds @ false) = contains_source.get_mut(index)
        {
            *holds = true;
            current = document.instances[index].parent_index;
        }
    }
    contains_source
}

struct EditorSourcePathWalk<'a> {
    document: &'a SettingsBytecode,
    all_children: Children,
    /// The naming of every folder, where one holds for all.
    naming: Option<Arc<config::ProjectScriptNaming>>,
    children: &'a dyn Fn(usize) -> &'a [usize],
    contains_source: &'a [bool],
    is_file: &'a dyn Fn(&Path) -> bool,
    /// Whether a script without children stays in the folder it has.
    keeps: bool,
    out: &'a mut dyn FnMut(usize, PathBuf),
}

impl EditorSourcePathWalk<'_> {
    fn append_service(&mut self, service: &str, service_dir: &Path) {
        if let Some(root) = editor_service_root_index(self.document, service) {
            self.append_children((self.children)(root), service_dir);
        }
    }

    fn append_children(&mut self, child_indices: &[usize], parent_dir: &Path) {
        let contains_source = self.contains_source;
        let holds = |index: usize| contains_source.get(index) == Some(&true);
        if !child_indices.iter().copied().any(holds) {
            return;
        }
        let naming = self.naming_of(parent_dir);
        let files = child_files(
            self.document,
            child_indices,
            &naming,
            parent_dir,
            &self.all_children,
            self.is_file,
        );
        for (child_index, child_stem, _, file) in files {
            if holds(child_index) {
                let file = file.map(|file| parent_dir.join(file));
                self.append_node(child_index, parent_dir, &child_stem, (&naming, file));
            }
        }
    }

    fn naming_of(&self, folder: &Path) -> Arc<config::ProjectScriptNaming> {
        (self.naming.clone()).unwrap_or_else(|| config::cached_script_naming(folder))
    }

    fn append_node(
        &mut self,
        index: usize,
        parent_dir: &Path,
        fs_stem: &str,
        (naming, file): (&config::ProjectScriptNaming, Option<PathBuf>),
    ) {
        let instance = &self.document.instances[index];
        let child_indices = (self.children)(index);
        let has_children = !child_indices.is_empty();
        let source_path = is_lua_source_class(&instance.class_name).then(|| {
            file.or_else(|| {
                named_script_path(
                    naming,
                    parent_dir,
                    fs_stem,
                    has_children,
                    &instance.class_name,
                    &instance.properties,
                    self.is_file,
                    self.keeps,
                )
            })
        });
        if let Some(source_path) = source_path.flatten() {
            (self.out)(index, source_path);
            if !has_children {
                return;
            }
        }

        self.append_children(child_indices, &parent_dir.join(fs_stem));
    }
}

struct EditorSourceMapWalk<'a> {
    document: &'a SettingsBytecode,
    all_children: Children,
    is_file: &'a dyn Fn(&Path) -> bool,
    children_by_parent: &'a [Vec<usize>],
    service: &'a str,
    map: &'a mut HashMap<String, EditorSourceTarget>,
    path_segments: Vec<String>,
    path_ordinals: Vec<usize>,
}

impl EditorSourceMapWalk<'_> {
    fn append_children(&mut self, child_indices: &[usize], parent_dir: &Path) {
        let naming = config::cached_script_naming(parent_dir);
        let files = child_files(
            self.document,
            child_indices,
            &naming,
            parent_dir,
            &self.all_children,
            self.is_file,
        );
        for (child_index, child_stem, child_ordinal, file) in files {
            let file = file.map(|file| parent_dir.join(file));
            self.append_node(child_index, parent_dir, &child_stem, (child_ordinal, file));
        }
    }

    fn append_node(
        &mut self,
        index: usize,
        parent_dir: &Path,
        fs_stem: &str,
        (child_ordinal, file): (usize, Option<PathBuf>),
    ) {
        let instance = &self.document.instances[index];
        self.path_segments.push(instance.name.clone());
        self.path_ordinals.push(child_ordinal);
        let child_indices = self
            .children_by_parent
            .get(index)
            .map_or(&[][..], Vec::as_slice);
        let has_children = !child_indices.is_empty();
        let source_path = file.or_else(|| {
            project_script_path(
                parent_dir,
                fs_stem,
                has_children,
                &instance.class_name,
                &instance.properties,
                self.is_file,
            )
        });
        let is_source = source_path.is_some();
        if let Some(source_path) = source_path {
            self.map.insert(
                path_key(&source_path),
                EditorSourceTarget {
                    service: self.service.to_string(),
                    settings_id: Some(instance.settings_id.clone()),
                    path_segments: self.path_segments.clone(),
                    path_ordinals: self.path_ordinals.clone(),
                    class_name: instance.class_name.clone(),
                },
            );
        }
        if !is_source || has_children {
            self.append_children(child_indices, &parent_dir.join(fs_stem));
        }
        self.path_segments.pop();
        self.path_ordinals.pop();
    }
}

pub(crate) type EditorPathSegments = Vec<Option<Vec<String>>>;
pub(crate) type EditorPathOrdinals = Vec<Option<Vec<usize>>>;

/// The paths of a store's instances, each worked out when it is asked for.
#[derive(Default)]
pub(crate) struct StorePaths {
    /// How many names a path in the place has above the store's own.
    above: usize,
    children: OnceCell<Vec<Vec<usize>>>,
    /// Which of its siblings with one name an instance is, and whether it has
    /// any, for all children of a parent once one of them was asked for.
    numbers: RefCell<HashMap<usize, (usize, bool)>>,
}

impl StorePaths {
    /// Those of the store at `settings_file`.
    pub(crate) fn of_store(settings_file: &Path) -> Self {
        Self {
            above: crate::project::storage::names_above(settings_file).len(),
            ..Self::default()
        }
    }

    pub(crate) fn children(&self, document: &SettingsBytecode) -> &[Vec<usize>] {
        self.children
            .get_or_init(|| settings_children_by_parent(document))
    }

    fn number(&self, document: &SettingsBytecode, index: usize) -> (usize, bool) {
        let Some(parent) = document.instances[index].parent_index else {
            return (1, false);
        };
        let mut numbers = self.numbers.borrow_mut();
        if let Some(number) = numbers.get(&index) {
            return *number;
        }
        let siblings = &self.children(document)[parent];
        let mut counts = AHashMap::<&str, usize>::new();
        let ordinals = siblings.iter().map(|sibling| {
            let count = counts.entry(&document.instances[*sibling].name);
            *count.and_modify(|count| *count += 1).or_insert(1)
        });
        let ordinals = ordinals.collect::<Vec<_>>();
        numbers.extend(siblings.iter().zip(ordinals).map(|(sibling, ordinal)| {
            let shared = counts[document.instances[*sibling].name.as_str()] > 1;
            (*sibling, (ordinal, shared))
        }));
        numbers[&index]
    }

    /// The instances from the service down to the one at `index`.
    fn line(document: &SettingsBytecode, index: usize) -> Vec<usize> {
        let above = |index: &usize| document.instances[*index].parent_index;
        let mut line = std::iter::successors(Some(index), above).collect::<Vec<_>>();
        line.reverse();
        line
    }

    pub(crate) fn of(&self, document: &SettingsBytecode, index: usize) -> EditorInstancePath {
        let line = Self::line(document, index);
        EditorInstancePath {
            path_segments: (line.iter())
                .map(|index| document.instances[*index].name.clone())
                .collect(),
            path_ordinals: (line.iter())
                .map(|index| self.number(document, *index).0)
                .collect(),
            ..Default::default()
        }
    }

    /// Whether a sibling shares the name at `level` of the path in the place
    /// of the instance at `index`.
    pub(crate) fn shares_name(
        &self,
        document: &SettingsBytecode,
        index: usize,
        level: usize,
    ) -> bool {
        let line = Self::line(document, index);
        (level.checked_sub(self.above))
            .and_then(|level| line.get(level))
            .is_some_and(|index| self.number(document, *index).1)
    }

    /// The names of a path, each with its number where siblings share it, so
    /// that the path leads to this instance alone.
    pub(crate) fn names<'a>(
        &self,
        document: &'a SettingsBytecode,
        index: usize,
    ) -> Vec<(&'a str, Option<usize>)> {
        let line = Self::line(document, index).into_iter();
        line.map(|index| {
            let (ordinal, shared) = self.number(document, index);
            let name = document.instances[index].name.as_str();
            (name, shared.then_some(ordinal))
        })
        .collect()
    }
}

/// The paths of the instances under the service of a document, each worked
/// out when it is asked for, on any thread.
pub(crate) struct TreePaths {
    service: Option<usize>,
    /// Which of its siblings with one name each instance is.
    numbers: Vec<usize>,
}

impl TreePaths {
    pub(crate) fn of(
        document: &SettingsBytecode,
        service: &str,
        children_by_parent: &[Vec<usize>],
    ) -> Self {
        let mut numbers = vec![1; document.instances.len()];
        for siblings in children_by_parent.iter().filter(|kids| kids.len() > 1) {
            let mut counts = AHashMap::<&str, usize>::new();
            for sibling in siblings {
                let count = counts.entry(&document.instances[*sibling].name);
                numbers[*sibling] = *count.and_modify(|count| *count += 1).or_insert(1);
            }
        }
        Self {
            service: editor_service_root_index(document, service),
            numbers,
        }
    }

    pub(crate) fn path(
        &self,
        document: &SettingsBytecode,
        index: usize,
    ) -> Option<EditorInstancePath> {
        let line = StorePaths::line(document, index);
        (line.first() == self.service.as_ref()).then(|| EditorInstancePath {
            path_segments: (line.iter())
                .map(|index| document.instances[*index].name.clone())
                .collect(),
            path_ordinals: line.iter().map(|index| self.numbers[*index]).collect(),
            ..Default::default()
        })
    }
}

pub(crate) fn build_editor_instance_path_parts(
    document: &SettingsBytecode,
    service: &str,
) -> (EditorPathSegments, EditorPathOrdinals) {
    let paths = build_editor_instance_paths(document, service);
    let mut segments = Vec::with_capacity(paths.len());
    let mut ordinals = Vec::with_capacity(paths.len());
    for path in paths {
        if let Some(path) = path {
            segments.push(Some(path.path_segments));
            ordinals.push(Some(path.path_ordinals));
        } else {
            segments.push(None);
            ordinals.push(None);
        }
    }
    (segments, ordinals)
}

pub(crate) fn build_editor_instance_paths(
    document: &SettingsBytecode,
    service: &str,
) -> Vec<Option<EditorInstancePath>> {
    let children_by_parent = settings_children_by_parent(document);
    build_editor_instance_paths_with_children(document, service, &children_by_parent)
}

pub(crate) fn build_editor_instance_paths_for_indices(
    document: &SettingsBytecode,
    service: &str,
    indices: &[usize],
) -> HashMap<usize, EditorInstancePath> {
    let Some(root_index) = editor_service_root_index(document, service) else {
        return HashMap::new();
    };
    crate::settings::tree::count_whole_store_pass();
    let instances = &document.instances;
    let mut hierarchies = Vec::with_capacity(indices.len());
    let mut in_hierarchy = vec![false; instances.len()];
    let mut parents = vec![false; instances.len() + 1];
    let mut relevant_siblings = AHashSet::new();
    for &index in indices {
        if index >= instances.len() {
            continue;
        }
        let mut hierarchy = Vec::new();
        let mut current = Some(index);
        while let Some(current_index) = current {
            hierarchy.push(current_index);
            current = instances[current_index].parent_index;
        }
        if hierarchy.last() != Some(&root_index) {
            continue;
        }
        hierarchy.reverse();
        for current_index in &hierarchy {
            if !std::mem::replace(&mut in_hierarchy[*current_index], true) {
                let instance = &instances[*current_index];
                parents[instance.parent_index.map_or(0, |parent| parent + 1)] = true;
                relevant_siblings.insert((instance.parent_index, instance.name.as_str()));
            }
        }
        hierarchies.push((index, hierarchy));
    }

    let mut sibling_counts = AHashMap::<(Option<usize>, &str), usize>::new();
    let mut ordinals = vec![0; instances.len()];
    for (index, instance) in instances.iter().enumerate() {
        if !parents[instance.parent_index.map_or(0, |parent| parent + 1)] {
            continue;
        }
        let key = (instance.parent_index, instance.name.as_str());
        if !relevant_siblings.contains(&key) {
            continue;
        }
        let ordinal = sibling_counts
            .entry(key)
            .and_modify(|value| *value += 1)
            .or_insert(1);
        if in_hierarchy[index] {
            ordinals[index] = *ordinal;
        }
    }

    let path = |hierarchy: Vec<usize>| EditorInstancePath {
        path_segments: (hierarchy.iter())
            .map(|index| instances[*index].name.clone())
            .collect(),
        path_ordinals: hierarchy.iter().map(|index| ordinals[*index]).collect(),
        ..Default::default()
    };
    (hierarchies.into_par_iter().with_min_len(PATHS_PER_TASK))
        .map(|(index, hierarchy)| (index, path(hierarchy)))
        .collect()
}

pub(crate) fn build_editor_instance_paths_with_children(
    document: &SettingsBytecode,
    service: &str,
    children_by_parent: &[Vec<usize>],
) -> Vec<Option<EditorInstancePath>> {
    let _span = crate::app::profile::span("instance paths");
    crate::settings::tree::count_whole_store_pass();
    let mut out = vec![None; document.instances.len()];
    let Some(root_index) = editor_service_root_index(document, service) else {
        return out;
    };
    let mut root_segments = vec![document.instances[root_index].name.clone()];
    let mut root_ordinals = vec![1];
    assign_editor_instance_paths(
        document,
        children_by_parent,
        root_index,
        &mut root_segments,
        &mut root_ordinals,
        &mut out,
    );
    out
}

pub(crate) fn document_instance_path_matches(
    document: &SettingsBytecode,
    path_segments: &[String],
    path_ordinals: &[usize],
) -> Vec<(usize, EditorInstancePath)> {
    let (Some(service), Some(name)) = (path_segments.first(), path_segments.last()) else {
        return Vec::new();
    };
    let named = (document.instances.iter().enumerate())
        .filter(|(_, instance)| instance.name == *name)
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    let mut paths = build_editor_instance_paths_for_indices(document, service, &named);
    named
        .into_iter()
        .filter_map(|index| {
            let path = paths.remove(&index)?;
            if path.path_segments != path_segments {
                return None;
            }
            if !path_ordinals.is_empty() && !path_ordinals_match(&path.path_ordinals, path_ordinals)
            {
                return None;
            }
            Some((index, path))
        })
        .collect()
}

pub(crate) fn path_ordinals_match(candidate: &[usize], path_ordinals: &[usize]) -> bool {
    candidate == path_ordinals || candidate.ends_with(path_ordinals)
}

/// Where the instance of a script file stands: its service and the file names
/// from there to it. `Name.luau` and `Name/init.luau` stand at one place, but
/// where each file of one name is an instance. That of a file beside the project
/// begins with its `..`.
pub(crate) fn script_place(src_root: &Path, path: &Path) -> Option<Vec<String>> {
    let below = path.strip_prefix(src_root).ok();
    let above = below.map_or(0, |below| {
        let parts = below.components();
        let above = parts.take_while(|part| matches!(part, std::path::Component::ParentDir));
        above.count()
    });
    let src_root = match above {
        0 => std::borrow::Cow::Borrowed(src_root),
        _ => std::borrow::Cow::Owned(
            src_root.join(
                Path::new("..")
                    .iter()
                    .cycle()
                    .take(above)
                    .collect::<PathBuf>(),
            ),
        ),
    };
    let service = service_from_changed_path(&src_root, path)?;
    let spec = infer_editor_source_path_spec(&src_root, &service, path)?;
    let mut place = vec!["..".to_string(); above];
    place.push(service);
    let name = spec.place_name();
    place.extend(spec.parent_components);
    place.push(name);
    Some(place)
}

/// What a place has after the name of a script that stands beside a folder and
/// other scripts of that name.
const KIND_IN_PLACE: char = '\u{1}';
/// What it has after the name of one that is its folder's, which every place
/// below that lacks.
const CLASS_IN_PLACE: char = '\u{2}';

impl EditorSourcePathSpec {
    /// The last name of the script's place.
    pub(crate) fn place_name(&self) -> String {
        if self.apart.is_none() {
            return self.instance_stem.clone();
        }
        if self.is_init {
            return with_class_in_place(&self.instance_stem, &self.class_name);
        }
        let context = match source_context(self.run_context.as_deref()) {
            SourceContext::Client => "Client",
            SourceContext::Plugin => "Plugin",
            SourceContext::Other => "",
        };
        let (stem, class) = (&self.instance_stem, &self.class_name);
        format!("{stem}{KIND_IN_PLACE}{class}{KIND_IN_PLACE}{context}")
    }
}

/// A part of a place that also tells the class of the folder's instance.
pub(crate) fn with_class_in_place(name: &str, class: &str) -> String {
    format!("{name}{CLASS_IN_PLACE}{class}")
}

/// The name in a part of a place.
pub(crate) fn name_in_place(part: &str) -> &str {
    part.split([KIND_IN_PLACE, CLASS_IN_PLACE])
        .next()
        .unwrap_or(part)
}

/// The class that a part of a place tells of the script of a folder.
pub(crate) fn class_in_place(part: &str) -> Option<&str> {
    part.split_once(CLASS_IN_PLACE).map(|(_, class)| class)
}

/// A part of a place as places are compared.
pub(crate) fn part_key(part: &str) -> String {
    normalized_child_stem_key(part.split(CLASS_IN_PLACE).next().unwrap_or(part))
}

/// The class and the RunContext that a part of a place tells of its script.
pub(crate) fn kind_in_place(part: &str) -> Option<(&str, SourceContext)> {
    let (_, kind) = part.split_once(KIND_IN_PLACE)?;
    let (class, context) = kind.split_once(KIND_IN_PLACE)?;
    Some((class, source_context(Some(context))))
}

pub(crate) fn place_key(place: &[String]) -> String {
    let parts = place.iter().map(|part| part_key(part));
    parts.collect::<Vec<_>>().join("\0")
}

pub(crate) fn infer_editor_source_path_spec(
    src_root: &Path,
    service: &str,
    source_path: &Path,
) -> Option<EditorSourcePathSpec> {
    infer_editor_source_path_spec_in_service(&src_root.join(service), service, source_path)
}

pub(crate) fn infer_editor_source_path_spec_in_service(
    service_dir: &Path,
    service: &str,
    source_path: &Path,
) -> Option<EditorSourcePathSpec> {
    let naming = config::cached_script_naming(source_path.parent().unwrap_or(service_dir));
    named_source_path_spec(&naming, service_dir, service, source_path)
}

pub(crate) fn named_source_path_spec(
    naming: &config::ProjectScriptNaming,
    service_dir: &Path,
    service: &str,
    source_path: &Path,
) -> Option<EditorSourcePathSpec> {
    let file_name = source_path.file_name()?.to_string_lossy();
    let (class_name, leaf_name, run_context) = infer_source_script(&file_name, naming)?;
    let is_init = leaf_name.is_none();
    // Where the project gives the script another one, its file's name does not
    // tell the context.
    let run_context = (run_context.map(str::to_string))
        .filter(|_| !config::lent::is_named_by_its_row(service_dir, source_path));
    let relative = source_path.strip_prefix(service_dir).ok()?;
    let mut components = relative
        .components()
        .filter_map(|component| match component {
            std::path::Component::Normal(value) => Some(value.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>();
    if components.is_empty() {
        return None;
    }
    components.pop();

    let (parent_components, instance_name) = if let Some(leaf_name) = leaf_name {
        (components, leaf_name)
    } else {
        let instance_name = components.pop()?;
        (components, instance_name)
    };
    let instance_stem = sanitize_name(&instance_name);
    let mut path_segments = Vec::with_capacity(parent_components.len() + 2);
    path_segments.push(service.to_string());
    path_segments.extend(parent_components.iter().cloned());
    path_segments.push(instance_name.clone());
    let apart = (naming.apart).then(|| (service_dir.to_path_buf(), source_path.to_path_buf()));

    Some(EditorSourcePathSpec {
        service: service.to_string(),
        class_name: class_name.to_string(),
        run_context,
        is_init,
        instance_name,
        instance_stem,
        parent_components,
        path_segments,
        apart,
    })
}

fn without_ending<'a>(name: &'a str, ending: &str) -> Option<&'a str> {
    ends_with_ignore_ascii_case(name, ending).then(|| &name[..name.len() - ending.len()])
}

pub(crate) fn infer_source_script(
    file_name: &str,
    naming: &config::ProjectScriptNaming,
) -> Option<(&'static str, Option<String>, Option<&'static str>)> {
    let extensions: &[&str] = match naming.extension {
        config::ScriptExtensionPolicy::Lua => &["lua"],
        config::ScriptExtensionPolicy::Luau => &["luau"],
        config::ScriptExtensionPolicy::Preserve => &["luau", "lua"],
    };
    let mut extensions = extensions.iter();
    let name =
        extensions.find_map(|extension| without_ending(file_name, extension)?.strip_suffix('.'))?;
    let patterns = [
        (
            naming.client_run_context_suffix.as_str(),
            "Script",
            Some("Client"),
        ),
        (naming.plugin_suffix.as_str(), "Script", Some("Plugin")),
        (
            naming.server_suffix.as_str(),
            "Script",
            Some(naming.server_run_context.name()),
        ),
        (naming.client_suffix.as_str(), "LocalScript", None),
        (naming.module_suffix.as_str(), "ModuleScript", None),
    ];
    let mut best: Option<(&str, &'static str, Option<&'static str>)> = None;
    for (suffix, class_name, run_context) in patterns {
        if let Some(stem) = without_ending(name, suffix)
            && !stem.is_empty()
            && best.is_none_or(|(shortest, ..)| stem.len() < shortest.len())
        {
            best = Some((stem, class_name, run_context));
        }
    }
    best.map(|(stem, class_name, run_context)| {
        let stem = (!stem.eq_ignore_ascii_case("init")).then(|| stem.to_string());
        (class_name, stem, run_context)
    })
}

/// The name an edit gives an instance: a script given its file name, as in
/// `Shop.server.luau`, is named `Shop`.
pub(crate) fn name_without_file_ending(
    class_name: &str,
    name: String,
    service_dir: &Path,
) -> Result<String> {
    if name.is_empty() {
        bail!("Instance name cannot be empty");
    }
    if !is_lua_source_class(class_name) || !name.ends_with(".luau") && !name.ends_with(".lua") {
        return Ok(name);
    }
    match infer_source_script(&name, &config::cached_script_naming(service_dir)) {
        Some((class, Some(stem), _)) if class == class_name || class == "ModuleScript" => Ok(stem),
        Some((class, Some(stem), _)) => bail!(
            "{name} is the file name of a {class}, and this is a {class_name}; give the name alone, {stem}"
        ),
        _ => Ok(name),
    }
}

pub(crate) fn service_from_changed_path(src_root: &Path, changed_path: &Path) -> Option<String> {
    if let Some(service) = crate::project::storage::service_for_store(src_root, changed_path) {
        return Some(service);
    }
    let src_norm = strip_extended_prefix(src_root.to_path_buf());
    let changed_norm = strip_extended_prefix(changed_path.to_path_buf());
    if let Ok(relative) = changed_norm.strip_prefix(&src_norm) {
        let mut components = relative.components();
        return match components.next()? {
            std::path::Component::Normal(value) => Some(value.to_string_lossy().into_owned()),
            _ => None,
        };
    }
    let src_key = path_key(&src_norm);
    let changed_key = path_key(&changed_norm);
    let rest = changed_key.strip_prefix(&src_key)?;
    let rest = rest.strip_prefix('/')?;
    if rest.is_empty() {
        return None;
    }
    let changed_text = changed_norm.to_string_lossy();
    let original_rest = changed_text.get(changed_text.len() - rest.len()..)?;
    original_rest
        .split(['/', '\\'])
        .next()
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}
