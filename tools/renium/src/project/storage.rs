//! Resolve authoritative stores independently of the script directory.
//!
//! Loaded projects register their exact source root. Temporary projections keep
//! the self-contained legacy layout; they must never resolve into a real project.
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

use anyhow::{Context, Result, bail};

use crate::bytecode::acquire_settings_file_locks;
use crate::rbx::model::is_service_class;
use crate::system::contents::Looks;
use crate::system::files::{
    SERVICE_SETTINGS_FILE_NAME, absolutize_for_daemon, as_in_project, create_unique_directory,
    exact_path_key as path_slash, path_key, sanitize_name,
};
use crate::system::listing::{held_once, is_private};

use super::config::{LoadedProject, MappedPart, OwnParts};

#[derive(Clone)]
struct StoreLayout {
    loaded: Arc<LoadedProject>,
    project: PathBuf,
    source: PathBuf,
    mapped: Arc<Mapped>,
    /// The command that searched its folders for stores at their old places, or
    /// the `ListedOnce` in a program that serves.
    searched: Option<u64>,
    /// Whether it is only a part of the project that maps it.
    nested: bool,
}

/// The stores of what a project maps, the same while `own` is and the `looks`
/// stand.
#[derive(Default)]
struct Mapped {
    own: OwnParts,
    looks: Looks,
    /// Each folder with its store.
    stores: Vec<(PathBuf, PathBuf)>,
    /// Where a library once had stores, and where they belong.
    moves: Vec<(PathBuf, PathBuf)>,
}

impl StoreLayout {
    /// Whether the thread works for this project, where several hold a path.
    fn is_selected(&self, project: Option<&PathBuf>) -> bool {
        project == Some(&self.loaded.path)
    }
}

static LAYOUTS: OnceLock<RwLock<HashMap<String, StoreLayout>>> = OnceLock::new();

impl StoreLayout {
    /// Whether the folder has the layout of a project that goes by another file.
    fn is_beside_its_project(&self) -> bool {
        let file = |loaded: &LoadedProject| path_key(&absolutize_for_daemon(&loaded.path));
        let own = file(&self.loaded);
        LAYOUTS.get().is_some_and(|layouts| {
            let layouts = layouts.read().unwrap_or_else(|e| e.into_inner());
            layouts.values().any(|other| {
                !other.nested && other.project == self.project && file(&other.loaded) != own
            })
        })
    }
}

pub(crate) fn prepare(loaded: &LoadedProject, nested: bool) -> Result<()> {
    super::config::validate_relative_portable_path(&loaded.project.source_root, "sourceRoot")?;
    let mut layout = StoreLayout {
        loaded: Arc::new(loaded.clone()),
        project: absolutize_for_daemon(&loaded.root),
        source: absolutize_for_daemon(&loaded.root.join(&loaded.project.source_root)),
        mapped: Arc::default(),
        searched: crate::app::context::command().or_else(crate::system::listing::holding),
        nested,
    };
    let instances = layout.project.join("instances");
    if layout.source.starts_with(&instances) || instances.starts_with(&layout.source) {
        bail!("sourceRoot must be separate from the project's instances directory");
    }
    // The stores of a library beside the file of its project are that one's.
    if nested && layout.is_beside_its_project() {
        return Ok(());
    }
    let own = super::config::own_parts(loaded)?;
    let known = layout_for_source(&layout.source).filter(|known| known.project == layout.project);
    let stands = |mapped: &&Arc<Mapped>| mapped.own == own && mapped.looks.stand();
    let look = || {
        let mapped = known.as_ref().map(|known| &known.mapped).filter(stands);
        mapped.map_or_else(
            || Mapped::of(own.clone(), &layout, &instances).map(Arc::new),
            |mapped| Ok(Arc::clone(mapped)),
        )
    };
    layout.mapped = match is_private(&layout.project) {
        true => look()?,
        false => held_once((layout.project.clone(), own.clone()), |_| true, look)?,
    };
    // A command loads its project a dozen times, and searches it once.
    let is_searched = known.is_some_and(|known| {
        known.mapped.stores == layout.mapped.stores
            && known.searched.is_some()
            && known.searched == layout.searched
    });
    if !is_searched {
        migrate_legacy_stores(&layout)?;
    }
    let mut layouts = LAYOUTS
        .get_or_init(Default::default)
        .write()
        .unwrap_or_else(|e| e.into_inner());
    layouts.retain(|_, previous| {
        let same = previous.project == layout.project;
        layout.nested &= !same || previous.nested;
        !same
    });
    layouts.insert(path_key(&layout.source), layout);
    Ok(())
}

impl Mapped {
    fn of(own: OwnParts, layout: &StoreLayout, instances: &Path) -> Result<Self> {
        let mut made = Self {
            own,
            ..Self::default()
        };
        super::config::ensure_reachable(&layout.loaded.root, &layout.source, "sourceRoot")?;
        for mapped in super::config::mapped_parts(&made.own, &mut made.looks) {
            made.take_in(mapped, layout, instances)?;
        }
        Ok(made)
    }

    fn take_in(
        &mut self,
        mapped: MappedPart,
        layout: &StoreLayout,
        instances: &Path,
    ) -> Result<()> {
        let (target, source) = (mapped.target, mapped.source);
        if source.starts_with("..") && !layout.loaded.shares_with_rojo() {
            let (source, target) = (path_slash(&source), target.join("."));
            bail!(
                "{target} is mapped to {source}, which is outside the project. Take it out of {}, then `rbx lka --source {source} --path {target}` and `rbx lk` keep a copy of it in the project",
                layout.loaded.tree_file().display()
            );
        }
        super::config::validate_mapped_source(&layout.loaded, &source, "tree source")?;
        let named = path_slash(&source);
        let source = absolutize_for_daemon(&mapped.root.join(source));
        super::config::ensure_reachable(&layout.loaded.root, &source, "tree source")?;
        if !mapped.is_folder {
            return Ok(());
        }
        if source.starts_with(instances) || instances.starts_with(&source) {
            bail!(
                "{} is mapped to {named}, where Renium keeps its instances folder. Move the files of it into a folder of their own and map that",
                target.join(".")
            );
        }
        let store = store_at(instances, &target).context("Mapped store has no name")?;
        if target.len() > 1 || source != layout.source.join(store.file_stem().unwrap_or_default()) {
            // A library once had the stores of what it maps.
            let old = store_at(&mapped.root.join("instances"), &target[mapped.above..]);
            self.moves.extend(old.map(|old| (old, store.clone())));
            self.stores.push((source, store));
        }
        Ok(())
    }
}

/// The store of the instance at `target` in a project's `instances` folder.
fn store_at(instances: &Path, target: &[String]) -> Option<PathBuf> {
    let (name, above) = target.split_last()?;
    let mut folder = instances.to_path_buf();
    folder.extend(above.iter().map(|name| sanitize_name(name)));
    Some(store_file(&folder, sanitize_name(name).as_ref()))
}

/// The stores of what the project at `root` maps at `target` and in it.
pub(crate) fn stores_below(root: &Path, target: &[String]) -> Result<Vec<PathBuf>> {
    let own = store_at(&root.join("instances"), target).context("A store needs a target")?;
    let mut stores = store_files(root)?;
    stores.retain(|store| *store == own || store.starts_with(own.with_extension("")));
    Ok(stores)
}

/// Whether a loaded project maps the folder of the project file at `path`.
pub(crate) fn is_mapped_library(path: &Path) -> bool {
    let path = absolutize_for_daemon(path);
    LAYOUTS.get().is_some_and(|layouts| {
        let layouts = layouts.read().unwrap_or_else(|e| e.into_inner());
        layouts.values().any(|outer| {
            path.starts_with(&outer.project) && super::config::maps_project(&outer.loaded, &path)
        })
    })
}

/// Whether `prepare` last took in this project file for the folder it is in.
pub(crate) fn is_prepared(loaded: &LoadedProject) -> bool {
    LAYOUTS.get().is_some_and(|layouts| {
        let layouts = layouts.read().unwrap_or_else(|e| e.into_inner());
        let mut layouts = layouts.values();
        layouts.any(|layout| layout.loaded.path == loaded.path)
    })
}

fn layout_for_source(source: &Path) -> Option<StoreLayout> {
    LAYOUTS
        .get()?
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(&path_key(&absolutize_for_daemon(source)))
        .cloned()
}

/// The root of every project this process has loaded.
pub(crate) fn project_roots() -> Vec<PathBuf> {
    LAYOUTS.get().map_or_else(Vec::new, |layouts| {
        layouts
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|layout| !layout.nested)
            .map(|layout| layout.project.clone())
            .collect()
    })
}

/// The root and source folder of the loaded project that holds `path`, with
/// the path inside it. What a project maps beside itself is its own where that
/// is in no other project. The copies under `.renium` belong to none.
pub(crate) fn project_of(path: &Path) -> Option<(PathBuf, PathBuf, PathBuf)> {
    let path = absolutize_for_daemon(path);
    if path.iter().any(|part| part == ".renium") {
        return None;
    }
    let key = path_key(&path);
    let layouts = LAYOUTS.get()?.read().unwrap_or_else(|e| e.into_inner());
    let depth = |layout: &StoreLayout| layout.project.components().count();
    let selected = crate::app::context::project_override();
    let holding = layouts.values().filter(|layout| !layout.nested);
    let holding = holding.filter_map(|layout| {
        if key.starts_with(&format!("{}/", path_key(&layout.project))) {
            return Some((layout, true, Cow::Borrowed(&path)));
        }
        let beside = as_in_project(&layout.project, path.clone());
        let mut mapped = layout.mapped.stores.iter();
        let is_mapped = mapped.any(|(source, _)| beside.starts_with(source));
        is_mapped.then_some((layout, false, Cow::Owned(beside)))
    });
    let (layout, _, path) = holding.max_by_key(|(layout, is_inside, _)| {
        let is_selected = layout.is_selected(selected.as_ref());
        (is_selected, *is_inside, depth(layout))
    })?;
    let inside = path.components().skip(depth(layout)).collect();
    Some((layout.project.clone(), layout.source.clone(), inside))
}

pub(crate) fn source_folders(project: &Path) -> Vec<PathBuf> {
    let project = absolutize_for_daemon(project);
    LAYOUTS.get().map_or_else(Vec::new, |layouts| {
        layouts
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|layout| layout.project == project)
            .flat_map(|layout| {
                std::iter::once(&layout.source)
                    .chain(layout.mapped.stores.iter().map(|(source, _)| source))
                    .cloned()
            })
            .collect()
    })
}

/// Every store under a project root, service stores and mapped ones, in
/// path order.
pub(crate) fn store_files(project: &Path) -> Result<Vec<PathBuf>> {
    let mut stores = Vec::new();
    let mut pending = vec![project.join("instances")];
    while let Some(directory) = pending.pop() {
        if !directory.is_dir() {
            continue;
        }
        for entry in fs::read_dir(&directory)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                pending.push(path);
            } else if is_store_file(&path) {
                stores.push(path);
            }
        }
    }
    stores.sort();
    Ok(stores)
}

/// A store is named after the instance it holds: `Workspace.renium`. A file
/// whose stem is no instance name (`...renium` has the stem `..`) is no store,
/// so its name never becomes a folder of the source tree.
fn is_store_file(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "renium") && store_stem(path).is_some()
}

/// The instance name a store file is named after.
fn store_stem(path: &Path) -> Option<&str> {
    path.file_stem()?.to_str().filter(|stem| {
        crate::system::files::validate_filesystem_instance_name(stem, "store").is_ok()
    })
}

pub(crate) fn instances_root(source: &Path) -> Option<PathBuf> {
    layout_for_source(source).map(|layout| layout.project.join("instances"))
}

/// Git does not retain empty script directories; their instance store still does.
pub(crate) fn source_directory_exists(source: &Path) -> bool {
    source.is_dir()
        || settings_path(source).is_some_and(|path| {
            path.is_file() && source_directory(&path) == absolutize_for_daemon(source)
        })
}

pub(crate) fn source_for_instances(root: &Path) -> Option<PathBuf> {
    let root = absolutize_for_daemon(root);
    LAYOUTS
        .get()?
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .find(|layout| layout.project.join("instances") == root)
        .map(|layout| layout.source.clone())
}

pub(crate) fn service_for_store(source: &Path, path: &Path) -> Option<String> {
    if path.extension().is_none_or(|ext| ext != "renium") {
        return None;
    }
    let root = instances_root(source)?;
    let path = absolutize_for_daemon(path);
    let relative = path.strip_prefix(root).ok()?;
    if relative.components().count() == 1 {
        store_stem(&path).map(str::to_owned)
    } else {
        relative
            .components()
            .next()?
            .as_os_str()
            .to_str()
            .map(str::to_owned)
    }
}

pub(crate) fn store_service_name(path: &Path) -> Option<String> {
    if path
        .file_name()
        .is_some_and(|name| name == SERVICE_SETTINGS_FILE_NAME)
    {
        path.parent()?.file_name()?.to_str().map(str::to_owned)
    } else {
        store_stem(path).map(str::to_owned)
    }
}

/// The instance whose tree the store at `path`, from the project's root,
/// holds, by the names from its service down.
pub(crate) fn store_target(path: &Path) -> Option<Vec<String>> {
    let above = path.strip_prefix("instances").ok().and_then(Path::parent);
    let mut target = (above.into_iter().flat_map(Path::components))
        .map(|name| name.as_os_str().to_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()?;
    target.push(store_service_name(path)?);
    Some(target)
}

/// The stores of the folders below a service that a loaded project maps, each
/// with the names of the instance it holds from the service down.
pub(crate) fn mapped_stores(project: &Path) -> Vec<(Vec<String>, PathBuf)> {
    let project = absolutize_for_daemon(project);
    let layouts = LAYOUTS.get_or_init(Default::default);
    let layouts = layouts.read().unwrap_or_else(|e| e.into_inner());
    (layouts.values().filter(|layout| layout.project == project))
        .flat_map(|layout| &layout.mapped.stores)
        .filter_map(|(_, store)| {
            let target = store_target(store.strip_prefix(&project).ok()?)?;
            (target.len() > 1).then(|| (target, store.clone()))
        })
        .collect()
}

/// The names from the service down to the instance the store at `path` holds,
/// without its own.
pub(crate) fn names_above(path: &Path) -> Vec<String> {
    let target = project_of(path).and_then(|(.., inside)| store_target(&inside));
    let mut names = target.unwrap_or_default();
    names.pop();
    names
}

/// What tells the store at `path` from the others of its project: the names
/// from the service down to the instance it holds, with slashes between them.
pub(crate) fn store_key(path: &Path) -> Option<String> {
    let mut names = names_above(path);
    names.push(store_service_name(path)?);
    Some(names.join("/"))
}

/// The source root of the project the store at `path` belongs to.
pub(crate) fn source_root_of(path: &Path) -> Option<PathBuf> {
    let project = project_of(path).map(|(_, source, _)| source);
    project.or_else(|| source_directory(path).parent().map(Path::to_path_buf))
}

/// Every store there is in the project with this source root: those of its
/// services and of the folders it maps.
pub(crate) fn stores_beside(source_root: &Path) -> Result<Vec<PathBuf>> {
    let services = service_directories(source_root)?;
    let mut stores = (services.iter())
        .map(|folder| crate::system::files::service_settings_path(folder))
        .collect::<Vec<_>>();
    if let Some(layout) = layout_for_source(source_root) {
        let mapped = mapped_stores(&layout.project).into_iter();
        stores.extend(mapped.map(|(_, store)| store));
    }
    stores.retain(|store| store.is_file());
    Ok(stores)
}

/// The service the store at `path` lies in, its own or that of the mapped
/// folder it holds.
pub(crate) fn service_of_store(path: &Path) -> Option<String> {
    let above = names_above(path).into_iter().next();
    above.or_else(|| store_service_name(path))
}

pub(crate) fn resolve_explicit_file(path: &Path) -> Result<PathBuf> {
    super::config::try_load_project(None, path.parent())?;
    Ok(
        if path
            .file_name()
            .is_some_and(|name| name == SERVICE_SETTINGS_FILE_NAME)
        {
            path.parent()
                .and_then(settings_path)
                .unwrap_or_else(|| path.to_path_buf())
        } else {
            path.to_path_buf()
        },
    )
}

pub(crate) fn relocated_legacy_path(root: &Path, relative: &Path) -> Option<PathBuf> {
    if relative.file_name()? != SERVICE_SETTINGS_FILE_NAME {
        return None;
    }
    let destination = settings_path(root.join(relative).parent()?)?;
    destination
        .strip_prefix(absolutize_for_daemon(root))
        .ok()
        .map(Path::to_path_buf)
}

pub(crate) fn settings_path(service_dir: &Path) -> Option<PathBuf> {
    let absolute = absolutize_for_daemon(service_dir);
    if let Some(layouts) = LAYOUTS.get() {
        let layouts = layouts.read().unwrap_or_else(|e| e.into_inner());
        let selected = crate::app::context::project_override();
        let key = path_key(&absolute);
        if let Some((_, (_, store))) = layouts
            .values()
            .flat_map(|layout| {
                layout
                    .mapped
                    .stores
                    .iter()
                    .map(move |mapped| (layout, mapped))
            })
            .filter(|(_, (source, _))| path_key(source) == key)
            .max_by_key(|(layout, _)| (layout.is_selected(selected.as_ref()), !layout.nested))
        {
            return Some(store.clone());
        }
    }
    let instances = instances_root(service_dir.parent()?)?;
    Some(store_file(&instances, service_dir.file_name()?))
}

fn store_file(instances: &Path, service: &OsStr) -> PathBuf {
    let mut name = service.to_os_string();
    name.push(".renium");
    instances.join(name)
}

/// The folder of the script files of the store at `settings`, with the project
/// that maps it there; a staged store stands in its folder and has none.
pub(crate) fn script_folder(settings: &Path) -> Option<(PathBuf, Option<Arc<LoadedProject>>)> {
    let settings = absolutize_for_daemon(settings);
    if (settings.file_name()).is_some_and(|name| name == SERVICE_SETTINGS_FILE_NAME) {
        return Some((settings.parent()?.to_path_buf(), None));
    }
    let layouts = LAYOUTS.get()?.read().unwrap_or_else(|e| e.into_inner());
    layouts.values().find_map(|layout| {
        let mapped =
            (layout.mapped.stores.iter()).find(|(_, store)| path_key(store) == path_key(&settings));
        let folder = match mapped {
            Some((source, _)) => source.clone(),
            None if settings.parent() == Some(layout.project.join("instances").as_path()) => {
                layout.source.join(store_stem(&settings)?)
            }
            None => return None,
        };
        Some((folder, Some(layout.loaded.clone())))
    })
}

pub(crate) fn source_directory(settings: &Path) -> PathBuf {
    script_folder(settings).map_or_else(
        || {
            let settings = absolutize_for_daemon(settings);
            settings.parent().unwrap_or(Path::new(".")).to_path_buf()
        },
        |(folder, _)| folder,
    )
}

pub(crate) fn forget(root: &Path) {
    crate::system::files::forget_reach(root);
    if let Some(layouts) = LAYOUTS.get() {
        let root = absolutize_for_daemon(root);
        layouts
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, layout| !layout.project.starts_with(&root));
    }
}

/// Copies the stores of a source root.
pub(crate) fn copy_stores_to_stage(source: &Path, destination: &Path) -> Result<()> {
    for service in service_directories(source)? {
        let settings = service_store(&service);
        if !settings.is_file() || source_directory(&settings) != absolutize_for_daemon(&service) {
            continue;
        }
        let target = destination.join(service.file_name().unwrap_or_default());
        fs::create_dir_all(&target)?;
        fs::copy(settings, target.join(SERVICE_SETTINGS_FILE_NAME))?;
    }
    Ok(())
}

/// The store of the service a folder of the source root is named after, also
/// where the project maps the folder itself to another instance.
pub(crate) fn service_store(folder: &Path) -> PathBuf {
    match (folder.parent().and_then(instances_root), folder.file_name()) {
        (Some(instances), Some(service)) => store_file(&instances, service),
        _ => folder.join(SERVICE_SETTINGS_FILE_NAME),
    }
}

/// Whether a folder by its name alone stands for a service. `Packages` is one
/// too, but a folder of that name holds what a package manager installs.
pub(crate) fn names_a_service(folder: &str) -> bool {
    folder != "Packages" && is_service_class(folder)
}

/// Whether a folder of the source root stands for a service.
pub(crate) fn holds_service(folder: &Path) -> bool {
    let name = folder.file_name();
    service_store(folder).is_file()
        || (name.and_then(|name| name.to_str())).is_some_and(names_a_service)
}

/// Include services with instance data but no script directory (also after clone).
pub(crate) fn service_directories(source: &Path) -> Result<Vec<PathBuf>> {
    let mut services = BTreeSet::new();
    let instances = instances_root(source);
    if let Some(instances) = instances.as_ref().filter(|path| path.is_dir()) {
        for entry in fs::read_dir(instances)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_file() && is_store_file(&path) {
                services.extend(path.file_stem().map(OsStr::to_os_string));
            }
        }
    }
    if source.is_dir() {
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            let name = entry.file_name();
            let holds_service = || match instances {
                Some(_) => name.to_str().is_some_and(names_a_service),
                None => holds_service(&entry.path()),
            };
            if !services.contains(&name) && entry.file_type()?.is_dir() && holds_service() {
                services.insert(name);
            }
        }
    }
    Ok(services.iter().map(|name| source.join(name)).collect())
}

fn migrate_legacy_stores(layout: &StoreLayout) -> Result<()> {
    let mut moves = layout.mapped.moves.clone();
    moves.retain(|(old, new)| old != new && old.is_file());
    for entry in if layout.source.is_dir() {
        Some(fs::read_dir(&layout.source)?)
    } else {
        None
    }
    .into_iter()
    .flatten()
    {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let old = entry.path().join(SERVICE_SETTINGS_FILE_NAME);
        if !old.is_file() {
            continue;
        }
        if fs::symlink_metadata(&old)?.file_type().is_symlink() {
            bail!("Cannot migrate a symlinked store: {}", old.display());
        }
        let new = layout
            .mapped
            .stores
            .iter()
            .find(|(source, _)| *source == entry.path())
            .map(|(_, store)| store.clone())
            .unwrap_or_else(|| store_file(&layout.project.join("instances"), &entry.file_name()));
        moves.push((old, new));
    }
    for (source, store) in &layout.mapped.stores {
        // A folder of the source root named like its target once had its store
        // at the place of a service of that name.
        let name = source
            .file_name()
            .filter(|_| source.parent() == Some(&layout.source));
        let as_service = name.map(|name| store_file(&layout.project.join("instances"), name));
        let olds = [Some(source.join(SERVICE_SETTINGS_FILE_NAME)), as_service];
        for (old, as_service) in olds.into_iter().flatten().zip([false, true]) {
            let is_service = || (name.and_then(OsStr::to_str)).is_some_and(is_service_class);
            if old.is_file()
                && old != *store
                && !moves.iter().any(|(path, _)| path == &old)
                && !(as_service && is_service())
            {
                moves.push((old, store.clone()));
            }
        }
    }
    // A library that a project around it maps leaves that one its stores.
    if moves.is_empty()
        || !layout.nested && super::config::is_mapped_from_around(&layout.loaded.path)
    {
        return Ok(());
    }
    // Lock both layouts so two CLI/daemon loads can resume the same migration.
    let _locks = acquire_settings_file_locks(
        moves
            .iter()
            .flat_map(|(old, new)| [old.as_path(), new.as_path()]),
    )?;
    let mut copies = Vec::new();
    for (old, new) in moves {
        if fs::symlink_metadata(&old).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
            bail!("Cannot migrate a symlinked store: {}", old.display());
        }
        let bytes = match fs::read(&old) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        if new.exists() && fs::read(&new)? != bytes {
            bail!(
                "Store migration conflict: {} and {} differ. Preserve both and reconcile them before retrying.",
                old.display(),
                new.display()
            );
        }
        copies.push((old, new, bytes));
    }
    // Publish complete bytes without replacing an independently created file.
    // A crash after publication leaves equal copies, which the next load resumes.
    for (old, new, bytes) in copies {
        if !new.exists() {
            let temporary =
                create_unique_directory(&layout.project.join(".renium/store-migration"), "")?;
            let cleanup = crate::system::files::OnDrop::new(|| {
                let _ = fs::remove_dir_all(&temporary);
            });
            let staged = temporary.join("store");
            let mut file = fs::File::create(&staged)?;
            file.write_all(&bytes)?;
            crate::system::files::force_to_disk(&file)?;
            drop(file);
            fs::hard_link(&staged, &new)
                .with_context(|| format!("Could not publish migrated store {}", new.display()))?;
            drop(cleanup);
        }
        if fs::read(&old)? != bytes || fs::read(&new)? != bytes {
            bail!(
                "Store changed during migration; both copies were retained: {}",
                old.display()
            );
        }
        fs::remove_file(&old)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::config;
    use crate::settings::bytecode::{
        SETTINGS_BINARY_VERSION, SettingsBytecode, SettingsBytecodeInstance,
    };
    use crate::system::files::OnDrop;
    use clap::Parser;
    use serde_json::{Value, json};

    fn fixture() -> Result<PathBuf> {
        let root = crate::tests::support::temp_dir("storage");
        fs::write(
            root.join("renium.project.jsonc"),
            br#"{"schemaVersion":1,"sourceRoot":"code/scripts"}"#,
        )?;
        Ok(root)
    }

    #[test]
    fn instance_only_services_keep_references_during_single_and_batch_rename() -> Result<()> {
        let root = fixture()?;
        let _cleanup = OnDrop::new(|| {
            forget(&root);
            let _ = fs::remove_dir_all(&root);
        });
        config::load_project(Some(&root.join("renium.project.jsonc")), None)?;
        let source = root.join("instances/ReplicatedStorage.renium");
        let target = root.join("instances/ServerStorage.renium");
        let document = |service: &str, child: &str, class: &str| SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![
                SettingsBytecodeInstance::new(
                    format!("{service}:root"),
                    service.into(),
                    service.into(),
                    None,
                ),
                SettingsBytecodeInstance::new(child.into(), child.into(), class.into(), Some(0)),
            ],
        };
        document("ReplicatedStorage", "Target", "Folder").write_file(&source)?;
        let mut holder = document("ServerStorage", "Holder", "ObjectValue");
        holder.instances[1].properties.insert("Value".into(), json!({
            "_type":"Ref", "settingsId":"Target", "pathSegments":["ReplicatedStorage","Target"], "pathOrdinals":[1,1]
        }));
        holder.write_file(&target)?;
        assert!(!root.join("code/scripts").exists());
        crate::bytecode::bytecode_set_property(
            crate::cli::BytecodeSetPropertyArgs::try_parse_from([
                "bs",
                source.to_str().unwrap(),
                "-i",
                "Target",
                "-p",
                "Name",
                "--str",
                "Renamed",
            ])?,
        )?;
        assert_eq!(
            SettingsBytecode::read_file(&target)?.instances[1].properties["Value"]["pathSegments"],
            json!(["ReplicatedStorage", "Renamed"])
        );
        let batch = root.join("batch.json");
        fs::write(
            &batch,
            serde_json::to_vec(&json!([{
                "service":"ReplicatedStorage", "settingsId":"Target", "pathSegments":["ReplicatedStorage","Renamed"], "scope":"metadata", "property":"Name", "value":"Again"
            }]))?,
        )?;
        crate::bytecode::bytecode_apply_property_batch(
            crate::cli::BytecodeApplyPropertyBatchArgs {
                project_root: root.clone(),
                input: batch,
                direction: "studio-to-files".into(),
                override_packages: false,
            },
        )?;
        assert_eq!(
            SettingsBytecode::read_file(&target)?.instances[1].properties["Value"]["pathSegments"],
            json!(["ReplicatedStorage", "Again"])
        );
        assert!(!root.join("code/scripts").exists());
        Ok(())
    }

    #[test]
    fn migration_is_exact_resumable_and_keeps_places_independent() -> Result<()> {
        let root = fixture()?;
        let _cleanup = OnDrop::new(|| {
            forget(&root);
            let _ = fs::remove_dir_all(&root);
        });
        let source = root.join("code/scripts");
        let old = source.join("Workspace").join(SERVICE_SETTINGS_FILE_NAME);
        fs::create_dir_all(old.parent().unwrap())?;
        // Migration must preserve opaque current/future bytes, not re-encode IDs,
        // references, Terrain grids or PackageLink properties.
        fs::write(&old, b"\0\xffopaque store data")?;
        let script = source.join("Workspace/Main.server.luau");
        fs::write(&script, b"print('preserved')\n")?;
        let loaded = config::load_project(Some(&root.join("renium.project.jsonc")), None)?;
        let new = root.join("instances/Workspace.renium");
        assert_eq!(fs::read(&new)?, b"\0\xffopaque store data");
        assert!(!old.exists());
        assert_eq!(source_directory(&new), source.join("Workspace"));
        assert_eq!(fs::read(&script)?, b"print('preserved')\n");
        // A process interrupted after publishing can leave an equal old copy.
        fs::write(&old, fs::read(&new)?)?;
        prepare(&loaded, false)?;
        assert!(!old.exists());
        let other = root.join("places/other");
        fs::create_dir_all(&other)?;
        fs::write(
            other.join("renium.project.jsonc"),
            br#"{"schemaVersion":1}"#,
        )?;
        let other_project = config::load_project(Some(&other.join("renium.project.jsonc")), None)?;
        assert_eq!(
            settings_path(&other_project.root.join("src/Workspace")),
            Some(other.join("instances/Workspace.renium"))
        );
        assert_eq!(settings_path(&source.join("Workspace")), Some(new));
        Ok(())
    }

    #[test]
    fn migration_conflict_preserves_every_original() -> Result<()> {
        let root = fixture()?;
        let _cleanup = OnDrop::new(|| {
            forget(&root);
            let _ = fs::remove_dir_all(&root);
        });
        for name in ["Workspace", "ServerStorage"] {
            let old = root
                .join("code/scripts")
                .join(name)
                .join(SERVICE_SETTINGS_FILE_NAME);
            fs::create_dir_all(old.parent().unwrap())?;
            fs::write(old, name.as_bytes())?;
        }
        fs::create_dir_all(root.join("instances"))?;
        fs::write(
            root.join("instances/Workspace.renium"),
            b"newer independent edit",
        )?;
        let error = config::load_project(Some(&root.join("renium.project.jsonc")), None)
            .err()
            .context("Expected collision refusal")?;
        assert!(error.to_string().contains("migration conflict"));
        assert_eq!(
            fs::read(root.join("instances/Workspace.renium"))?,
            b"newer independent edit"
        );
        for name in ["Workspace", "ServerStorage"] {
            assert_eq!(
                fs::read(
                    root.join("code/scripts")
                        .join(name)
                        .join(SERVICE_SETTINGS_FILE_NAME)
                )?,
                name.as_bytes()
            );
        }
        assert!(!root.join("instances/ServerStorage.renium").exists());
        Ok(())
    }

    /// The project that maps a library has the store of it, whichever of the
    /// two is loaded first.
    #[test]
    fn the_store_of_a_library_lies_with_the_project_that_maps_it() -> Result<()> {
        let root = fixture()?;
        let _cleanup = OnDrop::new(|| {
            forget(&root);
            let _ = fs::remove_dir_all(&root);
        });
        let library = root.join("src/lib");
        let (files, below) = (library.join("src"), library.join("src/Sub"));
        let write = |file: &Path, text: Value| fs::write(file, text.to_string());
        fs::create_dir_all(&below)?;
        fs::create_dir_all(library.join("instances"))?;
        write(
            &library.join("default.project.json"),
            json!({"name": "Lib", "tree": {"$path": "src", "Below": {"$path": "src/Sub"}}}),
        )?;
        let project = root.join("renium.project.jsonc");
        let maps = |lib: &str| {
            json!({
                "schemaVersion": 1,
                "mounts": [{"source": lib, "target": "ReplicatedStorage.Lib"}],
                "syncRules": [{"pattern": "**/*.project.json", "use": "nested-project"}],
            })
        };
        let olds = [
            files.join(SERVICE_SETTINGS_FILE_NAME),
            library.join("instances/Below.renium"),
        ];
        let stores = ["Lib", "Lib/Below"]
            .map(|name| root.join(format!("instances/ReplicatedStorage/{name}.renium")));
        let hold = || olds.iter().try_for_each(|old| fs::write(old, "held"));
        for lib in ["src/lib", "src/lib/default.project.json"] {
            write(&project, maps(lib))?;
            forget(&root);
            hold()?;
            assert_eq!(config::load_project(None, Some(&files))?.root, library);
            assert!(olds.iter().all(|old| old.is_file()), "{lib}");
            forget(&root);
            let loaded = config::load_project(Some(&project), None)?;
            assert!(olds.iter().all(|old| !old.exists()), "{lib}");
            if lib == "src/lib" {
                for folder in [&library, &files] {
                    let staged = config::project_source_to_staged_relatives(&loaded, folder)?;
                    assert_eq!(staged, [Path::new("ReplicatedStorage/Lib")]);
                }
            }
            config::load_nested_project(&library.join("default.project.json"))?;
            // Its files belong to the project a command runs for.
            assert_eq!(config::load_project(None, Some(&files))?.root, root);
            let found = stores_below(&root, &["ReplicatedStorage", "Lib"].map(Into::into))?;
            assert!(found.len() == 2 && stores.iter().all(|store| found.contains(store)));
            for (store, folder) in stores.iter().zip([&files, &below]) {
                assert_eq!(settings_path(folder).as_ref(), Some(store));
                assert_eq!(source_directory(store), *folder);
                let held = project_of(&folder.join("In.luau")).context("The project has it")?;
                assert_eq!(held.0, loaded.root);
                assert_eq!(fs::read(store)?, b"held", "{lib}");
                fs::remove_file(store)?;
            }
        }
        // One that no project maps has its store itself.
        write(&project, maps("src/other"))?;
        forget(&root);
        hold()?;
        config::load_project(None, Some(&files))?;
        assert!(!olds[0].exists() && olds[1].exists());
        Ok(())
    }

    #[test]
    fn projects_side_by_side_keep_their_files_apart() -> Result<()> {
        let repo = crate::tests::support::temp_dir("side-by-side");
        let _cleanup = OnDrop::new(|| {
            forget(&repo.join("lobby"));
            forget(&repo.join("race"));
            let _ = fs::remove_dir_all(&repo);
        });
        for (game, path) in [("lobby", "../shared"), ("race", "src")] {
            for folder in ["src", "../shared", "../other"] {
                fs::create_dir_all(repo.join(game).join(folder))?;
            }
            let tree =
                json!({"$className": "DataModel", "ReplicatedStorage": {"Kit": {"$path": path}}});
            let file = repo.join(game).join("default.project.json");
            fs::write(&file, json!({"name": game, "tree": tree}).to_string())?;
            config::load_project(Some(&file), None)?;
        }
        for (path, holder) in [
            ("race/src/A.luau", Some(("race", "src/A.luau"))),
            ("lobby/src/A.luau", Some(("lobby", "src/A.luau"))),
            ("shared/A.luau", Some(("lobby", "../shared/A.luau"))),
            ("other/A.luau", None),
        ] {
            let found = project_of(&repo.join(path)).map(|(project, _, inside)| (project, inside));
            let holder =
                holder.map(|(project, inside)| (repo.join(project), PathBuf::from(inside)));
            assert_eq!(found, holder, "{path}");
        }
        Ok(())
    }

    /// What a project maps is looked up again only where something changed: a
    /// library came, maps another folder or went.
    #[test]
    fn a_project_loaded_again_knows_what_it_maps() -> Result<()> {
        let root = fixture()?;
        let _cleanup = OnDrop::new(|| {
            forget(&root);
            let _ = fs::remove_dir_all(&root);
        });
        for folder in ["lib/src", "lib/other", "plain"] {
            fs::create_dir_all(root.join(folder))?;
        }
        let project = root.join("renium.project.jsonc");
        let mount =
            |source: &str| json!({"source": source, "target": format!("Lighting.{source}")});
        let mounts = ["lib", "plain", "later"].map(mount);
        let maps = json!({
            "schemaVersion": 1,
            "mounts": mounts,
            "syncRules": [{"pattern": "**/*.project.json", "use": "nested-project"}],
        });
        fs::write(&project, maps.to_string())?;
        let load = || -> Result<Arc<Mapped>> {
            let loaded = config::load_project(Some(&project), None)?;
            let source = loaded.root.join(&loaded.project.source_root);
            Ok(layout_for_source(&source).context("It is loaded")?.mapped)
        };
        let library = root.join("lib/default.project.json");
        for (folder, inside) in [
            ("lib", None),
            ("lib/src", Some("src")),
            ("lib/other", Some("other")),
            ("lib", None),
        ] {
            match inside {
                Some(inside) => {
                    let tree = json!({"name": "Lib", "tree": {"$path": inside}});
                    fs::write(&library, tree.to_string())?;
                }
                None => _ = fs::remove_file(&library),
            }
            let folders = [folder, "plain", "later"].map(|folder| root.join(folder));
            assert!((load()?.stores.iter().map(|(source, _)| source)).eq(&folders));
            // Until then a write could leave the time of the last one.
            std::thread::sleep(std::time::Duration::from_millis(150));
            assert!(Arc::ptr_eq(&load()?, &load()?));
        }
        fs::write(root.join("later"), "")?;
        assert_eq!(load()?.stores.len(), 2);
        Ok(())
    }

    #[test]
    fn mounted_store_migrates_and_roundtrips_without_scripts() -> Result<()> {
        let root = fixture()?;
        let _cleanup = OnDrop::new(|| {
            forget(&root);
            let _ = fs::remove_dir_all(&root);
        });
        fs::write(
            root.join("renium.project.jsonc"),
            serde_json::to_vec(&json!({
                "schemaVersion":1,
                "mounts":[{"source":"src/shared", "target":"ReplicatedStorage.Shared"}]
            }))?,
        )?;
        let document = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![
                SettingsBytecodeInstance::new(
                    "shared".into(),
                    "Shared".into(),
                    "Folder".into(),
                    None,
                ),
                SettingsBytecodeInstance::new(
                    "child".into(),
                    "Child".into(),
                    "Folder".into(),
                    Some(0),
                ),
            ],
        };
        let project = root.join("renium.project.jsonc");
        let new = root.join("instances/ReplicatedStorage/Shared.renium");
        let in_folder = root.join("src/shared").join(SERVICE_SETTINGS_FILE_NAME);
        for old in [root.join("instances/shared.renium"), in_folder.clone()] {
            let _ = fs::remove_file(&new);
            fs::create_dir_all(root.join("instances"))?;
            document.write_file(&old)?;
            let bytes = fs::read(&old)?;
            config::load_project(Some(&project), None)?;
            assert_eq!(fs::read(&new)?, bytes);
            assert!(!old.exists());
        }
        let loaded = config::load_project(Some(&project), None)?;
        fs::remove_dir(root.join("src/shared"))?;
        let stage = config::stage_project(&loaded)?;
        config::syncback_project_projection(&loaded, &stage, None, &mut Default::default())?;
        let next = config::stage_project(&loaded)?;
        let projected = SettingsBytecode::read_file(&crate::system::files::service_settings_path(
            &next.root().join("ReplicatedStorage"),
        ))?;
        assert_eq!(
            projected
                .instances
                .iter()
                .filter(|instance| instance.name == "Child")
                .count(),
            1
        );
        assert!(!in_folder.exists());

        let kept = ["notes.md", ".luaurc", ".env"].map(|file| format!("With {file}/{file}"));
        for file in [
            "Child/.gitkeep",
            "Gone/.DS_Store",
            "Gone/Below/.gitkeep",
            "Gone/Below/.keep",
            "Gone/Else/Thumbs.db",
        ]
        .into_iter()
        .chain(kept.iter().map(String::as_str))
        {
            let file = root.join("src/shared").join(file);
            fs::create_dir_all(file.parent().context("a file has a folder")?)?;
            fs::write(file, "kept")?;
        }
        config::syncback_project_projection(&loaded, &next, None, &mut Default::default())?;
        let left = |folder: &str| root.join("src/shared").join(folder).exists();
        assert!(left("Child/.gitkeep") && kept.iter().all(|file| left(file)));
        assert!(!left("Gone"));
        Ok(())
    }
}
