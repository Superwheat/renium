use std::cell::{Ref, RefCell, RefMut};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ahash::{AHashMap, AHashSet};
use anyhow::{Context, Result, bail};
use serde_json::{Map, Value};

use crate::editor::diff::{EditorSiblingGroupCounts, editor_instance_descriptor_from_path};
use crate::editor::paths::{editor_run_context_value, run_context_name, source_paths_among};
use crate::editor::sync::is_lua_source_class;
use crate::editor::twins::{self, Asked, Namesakes, Sibling};
use crate::editor::types::{
    EditorSourceEnsureResult, EditorSourcePathSpec, EditorSourceTarget, VirtualStageFiles,
};
use crate::project::config::cached_script_naming;
use crate::roblox::services::container_class;
use crate::settings::bytecode::{SettingsBytecode, SettingsBytecodeInstance};
use crate::settings::instance::{self as instance_api, AddInstanceSpec};
use crate::settings::tree::{
    editor_child_stems, editor_service_root_index, settings_children_by_parent,
};
use crate::system::files::{
    fnv1a_hex, normalized_child_stem_key, sanitize_name, service_settings_path, unique_child_stem,
    validate_filesystem_instance_name,
};

pub(crate) fn read_editor_service_settings(
    src_root: &Path,
    service: &str,
) -> Result<Option<SettingsBytecode>> {
    validate_filesystem_instance_name(service, "service")?;
    let service_dir = src_root.join(service);
    let settings_path = service_settings_path(&service_dir);
    if !settings_path.exists() {
        return Ok(None);
    }
    SettingsBytecode::read_file(&settings_path).map(Some)
}

pub(crate) fn read_editor_service_settings_cached(
    src_root: &Path,
    service: &str,
) -> Result<Option<Arc<SettingsBytecode>>> {
    validate_filesystem_instance_name(service, "service")?;
    let settings_path = service_settings_path(&src_root.join(service));
    if !settings_path.exists() {
        return Ok(None);
    }
    SettingsBytecode::read_file_cached(&settings_path).map(Some)
}

pub(crate) fn ensure_editor_source_target_in_bytecode(
    document: &mut SettingsBytecode,
    spec: &EditorSourcePathSpec,
) -> Result<EditorSourceEnsureResult> {
    let mut index = EditorDocumentIndex::new(document);
    ensure_editor_source_target_with_index(document, spec, &|_| false, &mut index)
}

/// Gives an instance another class, without the properties only its old one
/// has.
pub(crate) fn change_class(instance: &mut SettingsBytecodeInstance, class_name: &str) {
    instance.class_name = class_name.to_string();
    keep_fields_of(class_name, &mut instance.properties, None);
}

/// Leaves of `properties` those that `class_name` has, as the database says or
/// an instance that `is` one. Any other is one of the class it had before.
pub(crate) fn keep_fields_of(
    class_name: &str,
    properties: &mut Map<String, Value>,
    is: Option<&Map<String, Value>>,
) {
    if let Ok(database) = rbx_reflection_database::get() {
        properties.retain(|name, _| {
            is.is_some_and(|is| is.contains_key(name))
                || crate::rbx::encode::rbx_logical_property_name(database, class_name, name)
                    .is_some()
        });
    }
}

/// Gives a folder that was the script `was` its class back, with what only
/// that has.
pub(crate) fn restore_script(
    instance: &mut SettingsBytecodeInstance,
    was: &SettingsBytecodeInstance,
) {
    let mut folder = was.clone();
    change_class(&mut folder, "Folder");
    change_class(instance, &was.class_name);
    let of_script = was.properties.iter();
    let of_script = of_script.filter(|(name, _)| !folder.properties.contains_key(*name));
    instance
        .properties
        .extend(of_script.map(|(name, value)| (name.clone(), value.clone())));
}

/// The children and settings ids of a document, kept up to date with the
/// instances an ensure adds, so that ensuring many sources reads the whole
/// document once. The ids are read when an ensure first adds an instance, and
/// the names of a parent's children when a file under it is first looked for.
#[derive(Default)]
pub(crate) struct EditorDocumentIndex {
    pub(crate) children: Vec<Vec<usize>>,
    /// The RunContexts read of the scripts in a document without values.
    pub(crate) contexts: HashMap<usize, Option<String>>,
    names: RefCell<HashMap<usize, ChildNames>>,
    ids: Option<HashSet<String>>,
    /// The children of a parent by their names, where each file of one name is
    /// an instance.
    by_name: RefCell<HashMap<usize, Namesakes>>,
    /// The instances made for the script of a folder, which has the others of the
    /// folder below it once they are made too.
    in_folder: HashSet<usize>,
    /// Which files were looked for, and whether they are there.
    stood: RefCell<HashMap<PathBuf, bool>>,
    /// The files of a stage that is not on disk.
    pub(crate) files: Option<Arc<VirtualStageFiles>>,
    /// The scripts that a push takes out: each finds its instance as if the
    /// others were still there.
    pub(crate) gone: Arc<HashSet<PathBuf>>,
}

/// The children of one parent by the stem of their files and by their names.
#[derive(Default)]
struct ChildNames {
    by_stem: HashMap<String, usize>,
    by_name: HashMap<String, Vec<usize>>,
    used_stems: AHashSet<String>,
    next_suffixes: AHashMap<String, usize>,
}

impl ChildNames {
    fn add(&mut self, document: &SettingsBytecode, child: usize) -> String {
        let SettingsBytecodeInstance {
            name, class_name, ..
        } = &document.instances[child];
        let (used, next) = (&mut self.used_stems, &mut self.next_suffixes);
        let stem = unique_child_stem(name, class_name, used, next);
        self.by_stem.insert(normalized_child_stem_key(&stem), child);
        self.by_name.entry(name.clone()).or_default().push(child);
        stem
    }
}

impl EditorDocumentIndex {
    pub(crate) fn new(document: &SettingsBytecode) -> Self {
        Self {
            children: settings_children_by_parent(document),
            ..Self::default()
        }
    }

    fn names(&self, document: &SettingsBytecode, parent: usize) -> RefMut<'_, ChildNames> {
        RefMut::map(self.names.borrow_mut(), |names| {
            names.entry(parent).or_insert_with(|| {
                crate::settings::tree::count_whole_store_pass();
                let mut names = ChildNames::default();
                for &child in self.children.get(parent).into_iter().flatten() {
                    names.add(document, child);
                }
                names
            })
        })
    }

    fn ids(&mut self, document: &SettingsBytecode) -> &HashSet<String> {
        self.ids.get_or_insert_with(|| {
            crate::settings::tree::count_whole_store_pass();
            (document.instances.iter())
                .map(|instance| instance.settings_id.clone())
                .collect()
        })
    }

    fn added(&mut self, document: &SettingsBytecode, index: usize) {
        let instance = &document.instances[index];
        self.children.resize_with(index + 1, Vec::new);
        if let Some(parent) = instance.parent_index
            && parent < index
        {
            self.children[parent].push(index);
            if let Some(names) = self.names.get_mut().get_mut(&parent) {
                let stem = names.add(document, index);
                if let Some(namesakes) = self.by_name.get_mut().get_mut(&parent) {
                    twins::add_namesake(namesakes, document, index, &stem);
                }
            }
        }
        if let Some(ids) = &mut self.ids {
            ids.insert(instance.settings_id.clone());
        }
    }

    /// Notes that the instance at `index` got another class: `unique_child_stem`
    /// gives a module with a dot in its name another stem.
    pub(crate) fn class_changed(&self, document: &SettingsBytecode, index: usize) {
        let instance = &document.instances[index];
        if let Some(parent) = instance
            .parent_index
            .filter(|_| instance.name.contains('.'))
        {
            self.names.borrow_mut().remove(&parent);
            self.by_name.borrow_mut().remove(&parent);
        }
    }

    pub(crate) fn child_by_stem(
        &self,
        document: &SettingsBytecode,
        parent: usize,
        stem: &str,
    ) -> Option<usize> {
        let names = self.names(document, parent);
        names.by_stem.get(&normalized_child_stem_key(stem)).copied()
    }

    /// The child of `parent` that `spec` names at `level` of its path, below
    /// the service.
    pub(crate) fn child_of(
        &self,
        document: &SettingsBytecode,
        parent: usize,
        spec: &EditorSourcePathSpec,
        level: usize,
    ) -> Option<usize> {
        let above = spec.parent_components.get(level);
        let stem = above.unwrap_or(&spec.instance_stem);
        let numbered = self.child_by_stem(document, parent, stem);
        let Some((service_dir, file)) = &spec.apart else {
            return numbered;
        };
        let asked = match above {
            Some(_) => Asked::Folder,
            None => Asked::Script(&spec.class_name, spec.run_context.as_deref(), spec.is_init),
        };
        let folder = folder_at(service_dir, spec, level);
        let is_gone = self.gone.contains(file);
        twins::row_of(
            &cached_script_naming(&folder),
            (&folder, stem, file),
            asked,
            (&*self.children_by_name(document, parent), numbered),
            &|row, asked| self.sibling(document, row, asked),
            &|path| self.stands(path) || is_gone && self.gone.contains(path),
        )
    }

    /// The file that the instance at `row`, whose file `spec` names, goes on
    /// with where that is gone.
    pub(crate) fn heir_of(
        &self,
        document: &SettingsBytecode,
        row: usize,
        spec: &EditorSourcePathSpec,
    ) -> Option<PathBuf> {
        let (service_dir, file) = spec.apart.as_ref()?;
        let parent = document.instances[row].parent_index?;
        let folder = folder_at(service_dir, spec, spec.parent_components.len());
        twins::heir_of(
            &cached_script_naming(&folder),
            (&folder, &spec.instance_stem, file),
            row,
            &self.children_by_name(document, parent),
            &|row, asked| self.sibling(document, row, asked),
            &|path| self.stands(path),
        )
    }

    fn sibling<'a>(&self, document: &'a SettingsBytecode, row: usize, asked: bool) -> Sibling<'a> {
        let context = self.contexts.get(&row).and_then(Option::as_deref);
        let mut sibling = Sibling::of(document, row, &self.children, context, asked);
        sibling.has_children |= self.in_folder.contains(&row);
        sibling
    }

    fn stands(&self, path: &Path) -> bool {
        if let Some(stood) = self.stood.borrow().get(path) {
            return *stood;
        }
        let held = self.files.as_ref();
        let stands = held.is_some_and(|files| files.file_bytes(path).is_some())
            || crate::project::config::lent::stands(path);
        (self.stood.borrow_mut()).insert(path.to_path_buf(), stands);
        stands
    }

    fn children_by_name(&self, document: &SettingsBytecode, parent: usize) -> Ref<'_, Namesakes> {
        if !self.by_name.borrow().contains_key(&parent) {
            let children = self.children.get(parent).map_or(&[][..], Vec::as_slice);
            let found = twins::namesakes_of(document, children);
            self.by_name.borrow_mut().insert(parent, found);
        }
        Ref::map(self.by_name.borrow(), |namesakes| &namesakes[&parent])
    }

    /// The children of `parent` that a folder called `stem` may stand for, which
    /// are several where files of one name are `apart`.
    pub(crate) fn folders_named(
        &self,
        document: &SettingsBytecode,
        parent: usize,
        stem: &str,
        apart: bool,
    ) -> Vec<usize> {
        let numbered = self.child_by_stem(document, parent, stem);
        if !apart {
            return numbered.into_iter().collect();
        }
        let namesakes = self.children_by_name(document, parent);
        let named = namesakes.named(&normalized_child_stem_key(stem)).iter();
        let mut rows = named.map(|(row, _)| *row).collect::<Vec<_>>();
        rows.extend(numbered.filter(|row| !rows.contains(row)));
        rows.retain(|row| !self.sibling(document, *row, false).stands_alone());
        rows
    }

    /// The Script instances that may be the one `spec` names.
    pub(crate) fn scripts_named(
        &self,
        document: &SettingsBytecode,
        spec: &EditorSourcePathSpec,
    ) -> Vec<usize> {
        if spec.apart.is_none() {
            return self.source_target(document, spec).into_iter().collect();
        }
        let Some(parent) = self.source_parent(document, spec) else {
            return Vec::new();
        };
        let numbered = self.child_by_stem(document, parent, &spec.instance_stem);
        let namesakes = self.children_by_name(document, parent);
        let named = namesakes.named(&normalized_child_stem_key(&spec.instance_stem));
        let named = named.iter().map(|(row, _)| *row);
        let rows = named.chain(numbered);
        rows.filter(|row| document.instances[*row].class_name == "Script")
            .collect()
    }

    /// Whether the instance at `row` has others of its name beside it.
    pub(crate) fn shares_name(&self, document: &SettingsBytecode, row: usize) -> bool {
        let parent = document.instances[row].parent_index;
        parent.is_some_and(|parent| self.namesakes(document, parent, row).len() > 1)
    }

    /// The files of the other scripts with the name and class of the one that
    /// `spec` names, where one of them is new, among the `adopted`: nothing but
    /// their texts tells them apart, so they go to Studio together.
    pub(crate) fn files_alike(
        &self,
        document: &SettingsBytecode,
        spec: &EditorSourcePathSpec,
        (service, src_root): (&str, &Path),
        adopted: &HashSet<String>,
    ) -> Vec<PathBuf> {
        if spec.apart.is_none() || adopted.is_empty() {
            return Vec::new();
        }
        let Some(row) = self.source_target(document, spec) else {
            return Vec::new();
        };
        let own = &document.instances[row];
        let Some(parent) = own.parent_index else {
            return Vec::new();
        };
        let key = normalized_child_stem_key(&sanitize_name(&own.name));
        let namesakes = self.children_by_name(document, parent);
        let is_alike = |row: &usize| document.instances[*row].class_name == own.class_name;
        let rows = namesakes.named(&key).iter().map(|(row, _)| *row);
        let mut rows = rows.filter(is_alike).collect::<Vec<_>>();
        if rows.len() < 2
            || !(rows.iter()).any(|row| adopted.contains(&document.instances[*row].settings_id))
        {
            return Vec::new();
        }
        rows.retain(|alike| *alike != row);
        let folder = src_root.join(service);
        let is_file = |path: &Path| self.stands(path);
        let files = source_paths_among(document, service, &folder, &rows, &is_file, false);
        files.into_iter().flatten().collect()
    }

    /// The children of `parent` named as the one at `child`, itself included.
    fn namesakes(
        &self,
        document: &SettingsBytecode,
        parent: usize,
        child: usize,
    ) -> RefMut<'_, Vec<usize>> {
        RefMut::map(self.names(document, parent), |names| {
            (names.by_name)
                .entry(document.instances[child].name.clone())
                .or_default()
        })
    }

    pub(crate) fn name_ordinal(
        &self,
        document: &SettingsBytecode,
        parent: usize,
        child: usize,
    ) -> usize {
        let namesakes = self.namesakes(document, parent, child);
        let at = namesakes.iter().position(|index| *index == child);
        at.map_or(1, |position| position + 1)
    }

    /// An id for a new instance, made from its parent and name: a push whose
    /// store write was left out gives the file the same one the next time.
    fn next_settings_id(
        &mut self,
        document: &SettingsBytecode,
        parent: usize,
        name: &str,
        reserved: &dyn Fn(&str) -> bool,
    ) -> String {
        let parent = &document.instances[parent].settings_id;
        let ids = self.ids(document);
        (0_usize..)
            .map(|twin| fnv1a_hex(format!("{parent}\0{name}\0{twin}").as_bytes()))
            .map(|key| format!("editor:{key}"))
            .find(|candidate| !ids.contains(candidate) && !reserved(candidate))
            .expect("a document holds fewer instances than there are ids")
    }

    fn add(
        &mut self,
        document: &mut SettingsBytecode,
        name: String,
        class_name: String,
        parent: usize,
        reserved: &dyn Fn(&str) -> bool,
    ) -> Result<usize> {
        let settings_id = self.next_settings_id(document, parent, &name, reserved);
        let ids = self.ids(document);
        let added = instance_api::add_instance_where(
            document,
            AddInstanceSpec::new(Some(settings_id), name, class_name, Some(parent)),
            |_, settings_id| ids.contains(settings_id),
        )?;
        self.added(document, added.index);
        Ok(added.index)
    }

    /// Gives `document` the instance `row` of `from`, which has the index
    /// `held`, where it lacks it: with its id there and those it stands in, and
    /// without their values. `None` where it has no place for it.
    fn take_script(
        &mut self,
        document: &mut SettingsBytecode,
        (from, held): (&SettingsBytecode, &Self),
        row: usize,
    ) -> Result<Option<usize>> {
        let taken = &from.instances[row];
        if self.ids(document).contains(&taken.settings_id) {
            let same = |own: &SettingsBytecodeInstance| own.settings_id == taken.settings_id;
            return Ok(document.instances.iter().position(same));
        }
        let Some(from_parent) = taken.parent_index else {
            return Ok(editor_service_root_index(document, &taken.name));
        };
        let Some(parent) = self.take_script(document, (from, held), from_parent)? else {
            return Ok(None);
        };
        let names = held.names(from, from_parent);
        let Some((stem, _)) = names.by_stem.iter().find(|(_, child)| **child == row) else {
            return Ok(None);
        };
        if let Some(child) = self.names(document, parent).by_stem.get(stem) {
            return Ok(Some(*child));
        }
        let mut added = AddInstanceSpec::new(
            Some(taken.settings_id.clone()),
            taken.name.clone(),
            taken.class_name.clone(),
            Some(parent),
        );
        let context = taken.properties.get_key_value("RunContext");
        (added.properties).extend(context.map(|(name, value)| (name.clone(), value.clone())));
        let added = instance_api::add_instance_where(document, added, |_, _| false)?;
        self.added(document, added.index);
        Ok(Some(added.index))
    }

    /// The instance that holds the one `spec` names.
    fn source_parent(
        &self,
        document: &SettingsBytecode,
        spec: &EditorSourcePathSpec,
    ) -> Option<usize> {
        let root = editor_service_root_index(document, &spec.service)?;
        (0..spec.parent_components.len()).try_fold(root, |parent, level| {
            self.child_of(document, parent, spec, level)
        })
    }

    /// Whether the document holds what the instance `spec` names is in.
    pub(crate) fn holds_parents(
        &self,
        document: &SettingsBytecode,
        spec: &EditorSourcePathSpec,
    ) -> bool {
        spec.parent_components.is_empty() || self.source_parent(document, spec).is_some()
    }

    /// The instance `spec` names where the document already holds it.
    pub(crate) fn source_target(
        &self,
        document: &SettingsBytecode,
        spec: &EditorSourcePathSpec,
    ) -> Option<usize> {
        let parent = self.source_parent(document, spec)?;
        self.child_of(document, parent, spec, spec.parent_components.len())
    }
}

/// The folder of what `spec` names at `level` of its path, below the service.
fn folder_at(service_dir: &Path, spec: &EditorSourcePathSpec, level: usize) -> PathBuf {
    let mut folder = service_dir.to_path_buf();
    folder.extend(&spec.parent_components[..level]);
    folder
}

/// Gives `document` those of the `scripts`, by id and path, that it lacks and
/// `from` holds, under their ids there. Says whether it lacked any.
pub(crate) fn take_scripts<'a>(
    document: &mut SettingsBytecode,
    from: &SettingsBytecode,
    scripts: impl Iterator<Item = (&'a str, &'a [String])>,
) -> Result<bool> {
    let rows = (from.instances.iter().enumerate())
        .map(|(row, instance)| (instance.settings_id.as_str(), row))
        .collect::<HashMap<_, _>>();
    let stands_at = |row: usize, path: &[String]| {
        let around = std::iter::successors(Some(row), |row| from.instances[*row].parent_index);
        let mut names = around.map(|row| from.instances[row].name.as_str());
        let mut path = path.iter().rev();
        names.all(|name| path.next().is_some_and(|other| other == name))
    };
    let held = EditorDocumentIndex::new(from);
    let mut index = EditorDocumentIndex::new(document);
    let count = document.instances.len();
    for (id, path) in scripts {
        if let Some(&row) = rows.get(id).filter(|row| stands_at(**row, path)) {
            index.take_script(document, (from, &held), row)?;
        }
    }
    Ok(document.instances.len() > count)
}

/// `ensure_editor_source_target_in_bytecode` with the document's index, which
/// it keeps up to date. `reserved` names identities the same collection
/// already removed from `document` (a renamed directory deletes its scripts
/// before it creates the new ones); a created instance never takes one of
/// them.
pub(crate) fn ensure_editor_source_target_with_index(
    document: &mut SettingsBytecode,
    spec: &EditorSourcePathSpec,
    reserved: &dyn Fn(&str) -> bool,
    index: &mut EditorDocumentIndex,
) -> Result<EditorSourceEnsureResult> {
    let mut changed = false;
    let mut upsert_instance_paths = Vec::new();
    let mut replace_instance_paths = Vec::new();
    let mut target_class_replaced = false;
    let mut target_previous_class_name = None;
    let root_index = if let Some(index) = editor_service_root_index(document, &spec.service) {
        index
    } else {
        document.instances.push(SettingsBytecodeInstance::new(
            "editor:0".to_string(),
            spec.service.clone(),
            spec.service.clone(),
            None,
        ));
        index.added(document, document.instances.len() - 1);
        changed = true;
        document.instances.len() - 1
    };

    let mut current_index = root_index;
    let mut path_segments = vec![document.instances[root_index].name.clone()];
    let mut path_ordinals = vec![1];
    for (level, component) in spec.parent_components.iter().enumerate() {
        if let Some(child_index) = index.child_of(document, current_index, spec, level) {
            let child_ordinal = index.name_ordinal(document, current_index, child_index);
            current_index = child_index;
            path_segments.push(document.instances[current_index].name.clone());
            path_ordinals.push(child_ordinal);
            upsert_instance_paths.push((
                current_index,
                path_segments.clone(),
                path_ordinals.clone(),
                true,
            ));
            continue;
        }

        let component_class =
            container_class(&document.instances[current_index].class_name, component);
        let parent_index = current_index;
        current_index = index.add(
            document,
            component.clone(),
            component_class.to_string(),
            parent_index,
            reserved,
        )?;
        path_segments.push(component.clone());
        path_ordinals.push(index.name_ordinal(document, parent_index, current_index));
        changed = true;

        upsert_instance_paths.push((
            current_index,
            path_segments.clone(),
            path_ordinals.clone(),
            false,
        ));
    }

    let target_index = if let Some(child_index) =
        index.child_of(document, current_index, spec, spec.parent_components.len())
    {
        let held = &document.instances[child_index].class_name;
        if *held != spec.class_name {
            if held != "Folder" && !is_lua_source_class(held) {
                path_segments.push(document.instances[child_index].name.clone());
                bail!(
                    "A script file has the place of the {held} `{}` and would replace it. Name the file differently, or `{}/NAME.luau` for a script inside the {held}",
                    path_segments.join("."),
                    spec.instance_stem,
                );
            }
            target_previous_class_name = Some(held.clone());
            change_class(&mut document.instances[child_index], &spec.class_name);
            index.class_changed(document, child_index);
            changed = true;
            target_class_replaced = true;
        }
        child_index
    } else {
        changed = true;
        let made = index.add(
            document,
            spec.instance_name.clone(),
            spec.class_name.clone(),
            current_index,
            reserved,
        )?;
        if spec.is_init {
            index.in_folder.insert(made);
        }
        made
    };

    if document.instances[target_index].class_name == "Script" {
        if let Some(run_context) = spec.run_context.as_ref()
            && document.instances[target_index]
                .properties
                .get("RunContext")
                .and_then(run_context_name)
                .is_none_or(|value| {
                    // The name of a file does not tell these two apart.
                    let is_kept = run_context == "Legacy" && value.eq_ignore_ascii_case("Server");
                    !is_kept && !value.eq_ignore_ascii_case(run_context)
                })
        {
            document.instances[target_index].properties.insert(
                "RunContext".to_string(),
                editor_run_context_value(run_context),
            );
            changed = true;
        }
    } else if document.instances[target_index]
        .properties
        .remove("RunContext")
        .is_some()
    {
        changed = true;
    }

    let target_ordinal = index.name_ordinal(document, current_index, target_index);
    path_segments.push(document.instances[target_index].name.clone());
    path_ordinals.push(target_ordinal);
    let target = EditorSourceTarget {
        service: spec.service.clone(),
        settings_id: Some(document.instances[target_index].settings_id.clone()),
        path_segments: path_segments.clone(),
        path_ordinals: path_ordinals.clone(),
        class_name: document.instances[target_index].class_name.clone(),
    };
    if target_class_replaced {
        replace_instance_paths.push((target_index, path_segments.clone(), path_ordinals.clone()));
    } else {
        upsert_instance_paths.push((
            target_index,
            path_segments.clone(),
            path_ordinals.clone(),
            false,
        ));
    }
    let document: &SettingsBytecode = document;
    let mut sibling_counts = EditorSiblingGroupCounts::new();
    for &instance in upsert_instance_paths
        .iter()
        .map(|(instance, ..)| instance)
        .chain(replace_instance_paths.iter().map(|(instance, ..)| instance))
    {
        let name = document.instances[instance].name.as_str();
        if let Some(parent) = document.instances[instance].parent_index {
            (sibling_counts.entry((parent, name)))
                .or_insert_with(|| index.namesakes(document, parent, instance).clone());
        }
    }
    let upsert_instances = upsert_instance_paths
        .into_iter()
        .map(|(index, segments, ordinals, anchor_only)| {
            let mut descriptor = editor_instance_descriptor_from_path(
                document,
                index,
                segments,
                ordinals,
                &sibling_counts,
            )
            .context("Failed to describe a source upsert")?;
            descriptor.anchor_only = anchor_only;
            Ok(descriptor)
        })
        .collect::<Result<Vec<_>>>()?;
    let replace_instances = replace_instance_paths
        .into_iter()
        .map(|(index, segments, ordinals)| {
            let mut descriptor = editor_instance_descriptor_from_path(
                document,
                index,
                segments.clone(),
                ordinals.clone(),
                &sibling_counts,
            )
            .context("Failed to describe a source replacement")?;
            descriptor.previous_path_segments = segments;
            descriptor.previous_path_ordinals = ordinals;
            descriptor.previous_class_name = target_previous_class_name.clone();
            Ok(descriptor)
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(EditorSourceEnsureResult {
        target,
        upsert_instances,
        replace_instances,
        changed,
    })
}

pub(crate) fn is_protected_engine_container(document: &SettingsBytecode, index: usize) -> bool {
    let Some(instance) = document.instances.get(index) else {
        return false;
    };
    if instance.name != instance.class_name {
        return false;
    }
    let Some(parent_index) = instance.parent_index else {
        return false;
    };
    document.instances.get(parent_index).is_some_and(|parent| {
        parent.parent_index.is_none()
            && parent.name == parent.class_name
            && crate::roblox::services::is_engine_managed_container(
                &parent.class_name,
                &instance.class_name,
            )
    })
}

pub(crate) fn editor_child_by_stem(
    document: &SettingsBytecode,
    parent_index: usize,
    stem: &str,
) -> Option<usize> {
    crate::settings::tree::count_whole_store_pass();
    let child_indices = document
        .instances
        .iter()
        .enumerate()
        .filter_map(|(index, instance)| {
            (instance.parent_index == Some(parent_index)).then_some(index)
        })
        .collect::<Vec<_>>();
    let wanted = normalized_child_stem_key(stem);
    editor_child_stems(document, &child_indices)
        .into_iter()
        .find_map(|(index, child_stem, _)| {
            (normalized_child_stem_key(&child_stem) == wanted).then_some(index)
        })
}

pub(crate) fn document_instance_index_by_settings_id(
    document: &SettingsBytecode,
    settings_id: &str,
) -> Option<usize> {
    crate::settings::tree::count_whole_store_pass();
    document
        .instances
        .iter()
        .position(|instance| instance.settings_id == settings_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::support::{SimRng, settings_document, settings_instance};

    #[test]
    fn a_script_file_takes_the_place_of_a_folder_alone() {
        let root = settings_instance("root", "Workspace", "Workspace", None);
        for (class, taken) in [("Folder", true), ("StringValue", false)] {
            let mut held = settings_instance("held", "Main", class, Some(0));
            let of_folders = ("NotInTheDatabase".to_string(), Value::Bool(true));
            held.properties.extend([of_folders]);
            let mut document = settings_document(vec![root.clone(), held]);
            let spec = EditorSourcePathSpec {
                apart: None,
                service: "Workspace".into(),
                class_name: "ModuleScript".into(),
                run_context: None,
                is_init: false,
                instance_name: "Main".into(),
                instance_stem: "Main".into(),
                parent_components: Vec::new(),
                path_segments: vec!["Main".into()],
            };
            let ensured = ensure_editor_source_target_in_bytecode(&mut document, &spec);
            assert_eq!(ensured.is_ok(), taken);
            let held = &document.instances[1];
            assert_eq!(held.class_name == "ModuleScript", taken);
            assert_eq!(held.properties.is_empty(), taken);
        }
    }

    /// A store that somebody wrote anew during a push gets the scripts it
    /// lacks, with the context that their files cannot tell.
    #[test]
    fn a_store_takes_the_scripts_it_lacks_and_no_other() {
        let context = editor_run_context_value("Client");
        let mut script = settings_instance("main", "Main", "Script", Some(1));
        (script.properties).insert("RunContext".to_string(), context.clone());
        let root = settings_instance("root", "Workspace", "Workspace", None);
        let folder = settings_instance("box", "Box", "Folder", Some(0));
        let from = settings_document(vec![root.clone(), folder, script]);
        let path = ["Workspace", "Box", "Main"].map(String::from);
        let take = |document: &mut SettingsBytecode| {
            take_scripts(document, &from, [("main", &path[..])].into_iter()).unwrap()
        };
        let mut lacks = settings_document(vec![root.clone()]);
        assert!(take(&mut lacks));
        let ids = |document: &SettingsBytecode| {
            let rows = document.instances.iter();
            rows.map(|row| row.settings_id.clone()).collect::<Vec<_>>()
        };
        assert_eq!(ids(&lacks), ["root", "box", "main"]);
        assert_eq!(lacks.instances[2].properties["RunContext"], context);
        assert!(!take(&mut lacks), "it has all of them");
        let renamed = settings_instance("main", "Other", "Script", Some(0));
        let mut renamed = settings_document(vec![root, renamed]);
        assert!(!take(&mut renamed));
        assert_eq!(ids(&renamed), ["root", "main"]);
    }

    /// The file of a script with the context Server is named as one with the
    /// context Legacy.
    #[test]
    fn a_script_keeps_the_context_that_its_file_cannot_tell() {
        for (held, of_file, left) in [
            ("Server", "Legacy", "Server"),
            ("Server", "Client", "Client"),
            ("Client", "Legacy", "Legacy"),
            ("client", "Client", "client"),
        ] {
            let mut script = settings_instance("main", "Main", "Script", Some(0));
            (script.properties).insert("RunContext".into(), editor_run_context_value(held));
            let root = settings_instance("root", "Workspace", "Workspace", None);
            let mut document = settings_document(vec![root, script]);
            let spec = EditorSourcePathSpec {
                apart: None,
                service: "Workspace".into(),
                class_name: "Script".into(),
                run_context: Some(of_file.into()),
                is_init: false,
                instance_name: "Main".into(),
                instance_stem: "Main".into(),
                parent_components: Vec::new(),
                path_segments: vec!["Main".into()],
            };
            ensure_editor_source_target_in_bytecode(&mut document, &spec).unwrap();
            let context = &document.instances[1].properties["RunContext"];
            assert_eq!(run_context_name(context), Some(left), "{held} {of_file}");
        }
    }

    /// The ordinal among same-named siblings as it was counted over the
    /// whole document.
    fn scanned_name_ordinal(document: &SettingsBytecode, parent: usize, child: usize) -> usize {
        let mut ordinal = 0;
        for (index, instance) in document.instances.iter().enumerate() {
            if instance.parent_index == Some(parent)
                && instance.name == document.instances[child].name
            {
                ordinal += 1;
                if index == child {
                    return ordinal;
                }
            }
        }
        1
    }

    #[test]
    fn the_index_finds_children_as_the_whole_document_scans_did() {
        const NAMES: [&str; 6] = ["A", "a", "B", "init", "A b", "A_b"];
        crate::tests::support::run_seeds(64, |seed, _| {
            let mut rng = SimRng(seed);
            let mut instances = vec![settings_instance("root", "Workspace", "Workspace", None)];
            for at in 1..2 + rng.below(60) {
                let parent = rng.below(at);
                let name = NAMES[rng.below(NAMES.len())];
                instances.push(settings_instance(
                    format!("i{at}"),
                    name,
                    "Folder",
                    Some(parent),
                ));
            }
            let mut document = settings_document(instances);
            let mut index = EditorDocumentIndex::new(&document);
            for _ in 0..rng.below(8) {
                let parent = rng.below(document.instances.len());
                let name = NAMES[rng.below(NAMES.len())].to_string();
                index
                    .add(&mut document, name, "Folder".to_string(), parent, &|_| {
                        false
                    })
                    .map_err(|error| error.to_string())?;
            }
            for parent in 0..document.instances.len() {
                for stem in NAMES.iter().chain(&["A_2", "a_3", "init_2", "A_b_2"]) {
                    let found = index.child_by_stem(&document, parent, stem);
                    if found != editor_child_by_stem(&document, parent, stem) {
                        return Err(format!("stem {stem} under {parent}"));
                    }
                }
                for &child in &index.children[parent] {
                    if index.name_ordinal(&document, parent, child)
                        != scanned_name_ordinal(&document, parent, child)
                    {
                        return Err(format!("ordinal of {child}"));
                    }
                }
            }
            Ok(())
        });
    }
}
