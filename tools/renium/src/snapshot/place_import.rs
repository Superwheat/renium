use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use ahash::{AHashMap, AHashSet};
use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use rbx_binary::{FlatDom, FlatInstance};
use rbx_dom_weak::types::{Ref as RbxRef, Variant};
use rbx_dom_weak::{InstanceBuilder, UstrMap, WeakDom};
use rbx_reflection::ReflectionDatabase;
use serde_json::{Value, json};

use crate::app::context;
use crate::app::output::print_json_output;
use crate::app::timing::set_quiet_timings;
use crate::automation::reconcile::{
    ProjectSnapshot, capture_snapshot, import_guard, remember_import,
};
use crate::automation::runtime::pull_summary;
use crate::cli::ImportPlaceArgs;
use crate::project::config;
use crate::project::layout::apply_configured_project_layout;
use crate::project::place_file::{numbered, stand_in_at};
use crate::rbx::decode::{
    NativePropertyFilter, is_class_default, native_property_filter,
    rbx_properties_to_unshared_native_settings_records,
};
use crate::rbx::encode::settings_root_indices;
use crate::rbx::model::{BytecodeModelImportRefs, RbxPlaceFormat, is_service_class, refer_to};
use crate::roblox::services::explorer_service_order;
use crate::settings::bytecode::SettingsBytecode;
use crate::settings::tree::settings_children_by_parent;
use crate::snapshot::export::{
    ExportExecutionSetup, ExportProjectStage, PublishedProjectChanges, PullGuard,
    finish_export_import, finish_export_publication, prepare_export_execution,
};
use crate::snapshot::import::parse_services;
use crate::snapshot::types::{
    ExportedSnapshotParts, NativeSettingsProperty, NativeSettingsValue, SnapshotInstance,
};
use crate::studio::native::editor::rbx_variant_referent;
use crate::system::LockRecover;
use crate::system::files::{
    canonical_path, path_extension_is, path_word, resolve_existing_project_root,
    service_settings_path,
};

/// Imports a saved place file into the project the same way a pull imports
/// Studio's binary export, without a Studio session.
pub(crate) fn import_place_file(mut args: ImportPlaceArgs) -> Result<()> {
    crate::project::layout::ensure_named_project_root()?;
    let unnamed = args.project_root == Path::new(".") && context::named_root().is_none();
    apply_configured_project_layout(&mut args.project_root, &mut args.src_dir)?;
    if unnamed && context::project_override().is_none() {
        ensure_in_project_folder(&args.project_root, &args.input)?;
    }
    set_quiet_timings(true);
    let total_started = Instant::now();
    let project_root = resolve_existing_project_root(&args.project_root)?;
    config::validate_relative_portable_path(&args.src_dir, "srcDir")?;
    let services = parse_services(&args.services)?;
    let flat = read_place(&args.input, &services)?;
    let whole = args.services.concat().trim().is_empty();
    let left_out = whole.then(|| left_out(&flat, &services));
    let others = other_services(&flat)?;
    let project = (project_root.as_path(), args.src_dir.as_path());
    let guard = match args.replace_local {
        true => None,
        false => Some((import_guard(&project_root)?, true)),
    };
    let (imported, services, published) =
        import_services(project, flat, &services, guard, total_started)?;
    let base = crate::rbx::model::record_import(&project_root, &args.input, whole, others)?;
    remember_import(
        &project_root,
        &args.input,
        &published.publish_paths,
        &published.settled,
    )?;
    let mut result = pull_summary(&services, &published);
    result["instances"] = json!(imported);
    result["importBase"] = json!(base);
    if let Some(left_out) = left_out.filter(|left_out| !left_out.is_empty()) {
        let file = crate::rbx::model::OTHER_SERVICES_FILE;
        let named = left_out.keys().next().map_or("", String::as_str);
        result["note"] = json!(format!(
            "leftOut has the services Renium does not sync: {file} keeps them as they are for what is built; `rbx v {file} {named}` shows one"
        ));
        result["leftOut"] = json!(left_out);
    }
    print_json_output(&result, false)
}

/// What a place holds in services that are not imported, by service.
fn left_out(flat: &FlatDom, services: &[String]) -> BTreeMap<String, String> {
    let subtrees = service_subtrees(flat).into_iter();
    let others = subtrees.filter(|(service, rows)| {
        let is_internal = crate::project::place_diff::is_engine_internal_service(service);
        !services.contains(service) && rows.len() > 1 && !is_internal
    });
    others
        .map(|(service, rows)| {
            let scripts = rows.iter().filter(|&&row| {
                crate::editor::sync::is_lua_source_class(&flat.instances[row].class)
            });
            let told = match scripts.count() {
                0 => format!("{} inside", rows.len() - 1),
                scripts => format!("{} inside, {scripts} of them scripts", rows.len() - 1),
            };
            (service, told)
        })
        .collect()
}

/// The services of a place that Renium does not sync, as a place of their own.
/// Something stands there for what they refer to in the others.
fn other_services(flat: &FlatDom) -> Result<Option<Vec<u8>>> {
    let children = children_by_index(flat);
    let synced = |row: &usize| explorer_service_order(&flat.instances[*row].class).is_some();
    let mut rows = flat.root_indices.clone();
    rows.retain(|row| !synced(row));
    if rows.is_empty() {
        return Ok(None);
    }
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let mut next = 0;
    while let Some(&row) = rows.get(next) {
        let instance = &flat.instances[row];
        let parent = (instance.parent_index)
            .map_or(dom.root_ref(), |parent| flat.instances[parent].referent);
        let builder = InstanceBuilder::new(instance.class)
            .with_referent(instance.referent)
            .with_name(&instance.name)
            .with_properties(instance.properties.iter().cloned());
        dom.insert(parent, builder);
        rows.extend(&children[row]);
        next += 1;
    }
    let refers = |row: &usize| {
        let values = flat.instances[*row].properties.iter();
        values.filter_map(|(_, value)| rbx_variant_referent(value))
    };
    let outside = (rows.iter().flat_map(refers))
        .filter(|to| to.is_some() && dom.get_by_ref(*to).is_none())
        .collect::<AHashSet<_>>();
    if !outside.is_empty() {
        let paths = PlacePaths::new(flat, |instance| outside.contains(&instance.referent));
        for row in &rows {
            let instance = &flat.instances[*row];
            for (name, value) in &instance.properties {
                let to = rbx_variant_referent(value).and_then(|to| {
                    Some((
                        paths.segments.get(&to)?.clone(),
                        paths.ordinals[&to].clone(),
                    ))
                });
                if let Some((segments, ordinals)) = to {
                    let to = stand_in_at(&mut dom, &numbered(segments, ordinals));
                    let owner = dom.get_by_ref_mut(instance.referent);
                    let value = owner.and_then(|owner| owner.properties.get_mut(name));
                    refer_to(value.context("A copied instance lost a value")?, to);
                }
            }
        }
    }
    let mut bytes = Vec::new();
    rbx_binary::to_writer(&mut bytes, &dom, dom.root().children())?;
    Ok(Some(bytes))
}

/// Brings a service the project does not hold in from the place the project
/// was imported from, which is given back, where that is still there and has
/// it. Script files that stand in the service stay as they are.
pub(crate) fn import_from_base(
    project: &config::LoadedProject,
    service: &str,
) -> Result<Option<PathBuf>> {
    let base = crate::rbx::model::recorded_import_base(&project.root)?;
    let Some((place, _)) = base.filter(|(place, _)| place.is_file()) else {
        return Ok(None);
    };
    let services = [service.to_string()];
    let flat = read_place(&place, &services)?;
    let mut roots = flat.root_indices.iter().map(|root| &flat.instances[*root]);
    if !roots.any(|root| root.class.as_str() == service) {
        return Ok(None);
    }
    set_quiet_timings(true);
    let root = resolve_existing_project_root(&project.root)?;
    let within = (root.as_path(), project.project.source_root.as_path());
    let guard = Some((import_guard(&root)?, false));
    let (_, _, published) = import_services(within, flat, &services, guard, Instant::now())?;
    remember_import(&root, &place, &published.publish_paths, &published.settled)?;
    Ok(Some(place))
}

/// Converts `services` of a place into the stores and scripts of the project
/// at `(root, source folder)`. Files that `guard` finds changed stay, or stop
/// the import where it comes with true. Gives the number of instances and the
/// services.
fn import_services(
    (project_root, src_dir): (&Path, &Path),
    flat: FlatDom,
    services: &[String],
    guard: Option<(PullGuard, bool)>,
    started: Instant,
) -> Result<(usize, Vec<String>, PublishedProjectChanges)> {
    let project = (project_root, src_dir);
    let (imported, services, mut stage) =
        stage_services(project, flat, services, (guard, false), started)?;
    if let Some(loaded) = &mut stage.loaded {
        loaded.project.take_unknown_instances();
    }
    let published =
        finish_export_publication(Some(stage), project_root, false, Some(src_dir), || Ok(()))?;
    Ok((imported, services, published))
}

/// What the files of the project at `(root, source folder)` would hold of
/// `services` with `place` imported into them, and the UniqueIds it holds. One
/// that describes instances and changed or went since the sync that `held` it
/// is told as it was then.
pub(crate) fn place_files(
    project: (&Path, &Path),
    place: &Path,
    services: &[String],
    held: Option<crate::snapshot::export::SyncedFiles>,
) -> Result<ProjectSnapshot> {
    let mut flat = read_place(place, services)?;
    give_unsaved_values(&mut flat, project.0)?;
    let (_, _, mut stage) = stage_services(project, flat, services, (None, true), Instant::now())?;
    stage.mark_settings_aligned();
    stage.last_sync = held;
    stage.finish_projection(false)?;
    let mut files = capture_snapshot(&stage.project_root, stage.publish_paths())?;
    if let Some(scripts) = stage.virtual_scripts() {
        // The stage leaves out the scripts that the project has the same.
        let same = Vec::from_iter(scripts.skipped_paths.lock_recover().iter().cloned());
        (files.entries).extend(capture_snapshot(project.0, &same)?.entries);
    }
    Ok(files)
}

/// Gives a service what the project file has of it and the place does not name,
/// as Studio opens it.
fn give_unsaved_values(flat: &mut FlatDom, root: &Path) -> Result<()> {
    let Some(loaded) = config::try_load_project(None, Some(root))? else {
        return Ok(());
    };
    let database = rbx_reflection_database::get()?;
    for &root in &flat.root_indices {
        let service = &mut flat.instances[root];
        let class = service.class;
        let given = loaded.project.tree.get(class.as_str());
        let Some((given, defaults)) = given.zip(database.classes.get(class.as_str())) else {
            continue;
        };
        for name in given.properties.keys() {
            let saved = crate::bytecode::property_derived_from(&class, name).unwrap_or(name);
            let names = [name.as_str(), saved];
            let is_named = (service.properties.iter()).any(|(held, _)| names.contains(&&**held));
            if !is_named && let Some(value) = defaults.default_properties.get(saved) {
                service.properties.push((saved.into(), value.clone()));
            }
        }
    }
    Ok(())
}

fn stage_services(
    (project_root, src_dir): (&Path, &Path),
    mut flat: FlatDom,
    services: &[String],
    (guard, with_unique_ids): (Option<(PullGuard, bool)>, bool),
    started: Instant,
) -> Result<(usize, Vec<String>, ExportProjectStage)> {
    let database = rbx_reflection_database::get().context("Failed to load Roblox reflection DB")?;
    let paths = PlacePaths::referenced(&flat);
    let mut subtrees = service_subtrees(&flat);
    let ExportExecutionSetup {
        mut project_stage,
        sourcemap_writer,
        direct_import_dispatcher,
        mut export_services,
    } = prepare_export_execution(src_dir, project_root, (None, None), services, started)?;
    project_stage.leave_nothing();
    if let Some((guard, stops)) = guard {
        project_stage.guard_local_work(guard, stops);
    }
    export_services.sort_by_key(|service| subtrees.get(service).map_or(0, Vec::len));
    // The stores the import is aligned with: the stage's copy of the project's.
    let stored_root = project_stage
        .import_project_root
        .join(&project_stage.import_src_dir);
    let copied = project_stage.copy_gate();
    let mut filters = UstrMap::default();
    let mut imported = 0usize;
    let mut deferred_last: Option<(String, ExportedSnapshotParts)> = None;
    let service_count = export_services.len();
    for (idx, service) in export_services.iter().enumerate() {
        direct_import_dispatcher.check_error()?;
        let parts = match subtrees.remove(service) {
            Some(indices) => {
                imported += indices.len() - 1;
                convert_service(
                    service,
                    &mut flat.instances,
                    (
                        &indices,
                        stored_service(&stored_root, service, copied.as_ref())?.as_ref(),
                    ),
                    &paths,
                    database,
                    (&mut filters, with_unique_ids),
                )?
            }
            None => empty_service_parts(service),
        };
        if idx + 1 == service_count && parts.instances.len() >= 4_096 {
            deferred_last = Some((service.clone(), parts));
        } else {
            direct_import_dispatcher.enqueue_parts(service, parts)?;
        }
    }
    drop((flat, paths, subtrees, filters));
    crate::daemon::memory::release_between_phases();
    if let Some((service, parts)) = deferred_last {
        direct_import_dispatcher.enqueue_parts(&service, parts)?;
    }
    finish_export_import(direct_import_dispatcher, sourcemap_writer)?;
    Ok((imported, export_services, project_stage))
}

/// An import replaces a project's files, so one from a folder below a project
/// names the project it is for.
fn ensure_in_project_folder(project: &Path, place: &Path) -> Result<()> {
    let here = canonical_path(&std::env::current_dir()?)?;
    if here != project && here.starts_with(project) {
        let place = path_word(place);
        bail!(
            "This folder is part of the project {}, whose files the import would replace. Import into that project with `rbx -r {} pi {place}`, or make this folder a project of its own with `rbx -r . pi {place}`",
            project.display(),
            path_word(project)
        );
    }
    Ok(())
}

fn read_place(path: &Path, services: &[String]) -> Result<FlatDom> {
    if path_extension_is(path, &["rbxm", "rbxmx"]) {
        let file = path_word(path);
        bail!(
            "{file} is a model, not a place. `rbx bim Workspace --model {file}` puts it into the project"
        );
    }
    let raw = std::fs::read(path).with_context(|| format!("Failed to read {}", path.display()))?;
    // The content decides the format, as it does for Studio: an XML place
    // saved under an .rbxl name imports like any other.
    let format = RbxPlaceFormat::sniff(&raw).unwrap_or(RbxPlaceFormat::from_path(path)?);
    let (bytes, xml_hulls) = match format {
        RbxPlaceFormat::Binary => (raw, None),
        RbxPlaceFormat::Xml => {
            let dom = crate::rbx::model::read_xml(Cursor::new(&raw))
                .with_context(|| format!("Failed to read {}", path.display()))?;
            // The binary intermediate fills absent hulls with BLOCK defaults.
            // Keep only values the XML actually carried, without discarding
            // the computed hulls present on other instances of the same class.
            let hulls = dom
                .descendants()
                .filter(|instance| {
                    instance.properties.contains_key(&rbx_dom_weak::Ustr::from(
                        crate::rbx::encode::COLLISION_HULL_PROPERTY,
                    ))
                })
                .map(|instance| {
                    crate::rbx::model::rbx_dom_instance_path_parts(&dom, instance.referent())
                })
                .collect::<HashSet<_>>();
            let mut bytes = Vec::new();
            rbx_binary::to_writer(&mut bytes, &dom, dom.root().children())
                .with_context(|| format!("Failed to convert {}", path.display()))?;
            (bytes, Some(hulls))
        }
    };
    let mut flat = rbx_binary::Deserializer::new()
        .elide_defaults(true)
        .retain_defaults_for_properties(
            crate::rbx::encode::RETAINED_DEFAULT_PROPERTIES
                .iter()
                .map(|name| name.to_string())
                .collect(),
        )
        .retain_defaults_for_classes(services.iter().cloned().collect())
        .deserialize_flat(Cursor::new(bytes))
        .with_context(|| format!("{} is not a valid place file", path.display()))?;
    crate::rbx::encode::name_state_of_apart_welds(&mut flat);
    name_hour_as_studio(&mut flat)?;
    if let Some(hulls) = xml_hulls {
        let paths = PlacePaths::new(&flat, |instance| {
            (instance.properties.iter())
                .any(|(name, _)| name.as_str() == crate::rbx::encode::COLLISION_HULL_PROPERTY)
        });
        for instance in &mut flat.instances {
            let Some(segments) = paths.segments.get(&instance.referent) else {
                continue;
            };
            let path = (segments.clone(), paths.ordinals[&instance.referent].clone());
            if !hulls.contains(&path) {
                instance.properties.retain(|(name, _)| {
                    name.as_str() != crate::rbx::encode::COLLISION_HULL_PROPERTY
                });
            }
        }
    }
    if flat.root_indices.is_empty() {
        bail!("{} contains no services", path.display());
    }
    Ok(flat)
}

/// Studio saves the hour as the text TimeOfDay, and Rojo as the number a project
/// gives.
fn name_hour_as_studio(flat: &mut FlatDom) -> Result<()> {
    let lightings = (flat.instances.iter_mut()).filter(|it| it.class.as_str() == "Lighting");
    for lighting in lightings {
        if (lighting.properties.iter()).any(|(name, _)| name.as_str() == "TimeOfDay") {
            continue;
        }
        let clock = (lighting.properties.iter_mut()).find(|(name, _)| name.as_str() == "ClockTime");
        if let Some((name, value)) = clock
            && let Variant::Float32(hour) = value
            && let Value::String(text) =
                crate::bytecode::edit::time_of_day_from_hours(&json!(hour.rem_euclid(24.0)))?
        {
            (*name, *value) = ("TimeOfDay".into(), Variant::String(text));
        }
    }
    Ok(())
}

struct PlacePaths {
    segments: Arc<HashMap<RbxRef, Vec<String>>>,
    ordinals: Arc<HashMap<RbxRef, Vec<usize>>>,
}

fn children_by_index(flat: &FlatDom) -> Vec<Vec<usize>> {
    let mut children = vec![Vec::new(); flat.instances.len()];
    for (index, instance) in flat.instances.iter().enumerate() {
        if let Some(parent) = instance.parent_index {
            children[parent].push(index);
        }
    }
    children
}

impl PlacePaths {
    /// The paths of the instances `wanted` takes, each with the place of every
    /// instance on it among its same-named siblings.
    fn new(flat: &FlatDom, wanted: impl Fn(&FlatInstance) -> bool) -> Self {
        let mut ordinal = vec![1; flat.instances.len()];
        for siblings in children_by_index(flat) {
            let mut counts = AHashMap::<&str, usize>::new();
            for child in siblings {
                let count = counts
                    .entry(flat.instances[child].name.as_str())
                    .or_default();
                *count += 1;
                ordinal[child] = *count;
            }
        }
        let mut segments = HashMap::new();
        let mut ordinals = HashMap::new();
        for (index, instance) in flat.instances.iter().enumerate() {
            if !wanted(instance) {
                continue;
            }
            let (mut path, mut ords) = (Vec::new(), Vec::new());
            let mut above = Some(index);
            while let Some(at) = above {
                let node = &flat.instances[at];
                path.push(
                    if node.parent_index.is_none() && is_service_class(node.class.as_str()) {
                        node.class.to_string()
                    } else {
                        node.name.clone()
                    },
                );
                ords.push(ordinal[at]);
                above = node.parent_index;
            }
            path.reverse();
            ords.reverse();
            segments.insert(instance.referent, path);
            ordinals.insert(instance.referent, ords);
        }
        Self {
            segments: Arc::new(segments),
            ordinals: Arc::new(ordinals),
        }
    }

    /// The paths of the instances a reference in the place points at, the
    /// only ones a converted value names by path. Copying every instance's
    /// path for each service took half the time of a 200,000-instance import.
    fn referenced(flat: &FlatDom) -> Self {
        let targets = (flat.instances.iter())
            .flat_map(|instance| &instance.properties)
            .filter_map(|(_, value)| rbx_variant_referent(value))
            .collect::<AHashSet<_>>();
        Self::new(flat, |instance| targets.contains(&instance.referent))
    }
}

/// Each service's instances in parent-before-child order, starting with the
/// service itself.
fn service_subtrees(flat: &FlatDom) -> HashMap<String, Vec<usize>> {
    let children = children_by_index(flat);
    let mut subtrees = HashMap::new();
    for &root in &flat.root_indices {
        let mut order = Vec::new();
        let mut stack = vec![root];
        while let Some(index) = stack.pop() {
            order.push(index);
            stack.extend(children[index].iter().rev());
        }
        subtrees.insert(flat.instances[root].class.to_string(), order);
    }
    subtrees
}

fn clock_time_from_time_of_day(text: &str) -> Option<f64> {
    crate::settings::equivalence::time_of_day_seconds(text)
        .map(|seconds| f64::from((seconds / 3600.0) as f32))
}

fn normalize_lighting_clock(
    native_properties: &mut [NativeSettingsProperty],
    properties: &mut serde_json::Map<String, Value>,
) {
    // Scalar strings normally take the compact native path; JSON values are
    // only the fallback. Normalize whichever representation carries the clock.
    let text = native_properties
        .iter_mut()
        .find_map(|property| match (&*property.name, &mut property.value) {
            ("TimeOfDay", NativeSettingsValue::String(text)) => Some(text),
            _ => None,
        })
        .or_else(|| match properties.get_mut("TimeOfDay") {
            Some(Value::String(text)) => Some(text),
            _ => None,
        });
    let Some(text) = text else { return };
    let Some(canonical) = crate::settings::equivalence::canonical_time_of_day(text) else {
        return;
    };
    *text = canonical;
    let clock_time = clock_time_from_time_of_day(text);
    if !properties.contains_key("ClockTime")
        && !native_properties
            .iter()
            .any(|property| property.name == "ClockTime")
        && let Some(clock_time) = clock_time
    {
        properties.insert("ClockTime".to_string(), json!(clock_time));
    }
}

fn empty_service_parts(service: &str) -> ExportedSnapshotParts {
    ExportedSnapshotParts {
        class_defaults: Value::Object(Default::default()),
        instances: vec![SnapshotInstance {
            name: service.to_string(),
            class_name: service.into(),
            instance_index: Some(1),
            ..Default::default()
        }],
        native_properties_by_instance: Some(vec![Vec::new()]),
        unread_root_fields: Vec::new(),
        open_root_fields: Vec::new(),
    }
}

fn external_targets<T: Clone>(
    map: &HashMap<RbxRef, T>,
    local: &AHashMap<RbxRef, usize>,
) -> HashMap<RbxRef, T> {
    map.iter()
        .filter(|(referent, _)| !local.contains_key(*referent))
        .map(|(referent, value)| (*referent, value.clone()))
        .collect()
}

/// The instances of the store the project has of a service, without their
/// values, when it has one with a root, read once the stage holds its copy
/// of the project.
fn stored_service(
    stored_root: &Path,
    service: &str,
    copied: Option<&crate::snapshot::import::ImportReadyGate>,
) -> Result<Option<SettingsBytecode>> {
    let path = service_settings_path(&stored_root.join(service));
    if let Some(copied) = copied {
        copied()?;
    }
    let read = match crate::settings::bytecode::blocks::damaged(&path) {
        true => SettingsBytecode::read_file,
        false => SettingsBytecode::read_structure_file,
    };
    Ok(read(&path)
        .ok()
        .filter(|store| settings_root_indices(store).len() == 1))
}

/// The ids an import gives a service's instances, by position, so that the
/// alignment that follows pairs them with the store as the place does. A
/// place file says where an instance stands, not which stored instance it
/// is, while that alignment takes an id both sides carry for one instance.
/// Going down from the root, an instance takes the id of the stored child of
/// the same parent that alone has its name and class, or of the one stored
/// child of its class that is gone when it is the one new child of that
/// class and has the same children: a rename. Every other instance, same-named
/// siblings among them, takes a number above all the store's, and the
/// alignment pairs it by what it is. `imported` is name, class and parent.
fn stored_ids(
    store: &SettingsBytecode,
    imported: &[(&str, &str, Option<usize>)],
) -> Vec<Option<String>> {
    let stored_children = settings_children_by_parent(store);
    let mut imported_children = vec![Vec::new(); imported.len()];
    for (index, (_, _, parent)) in imported.iter().enumerate() {
        if let Some(parent) = parent {
            imported_children[*parent].push(index);
        }
    }
    let stored_key = |index: usize| {
        let instance = &store.instances[index];
        (instance.name.as_str(), instance.class_name.as_str())
    };
    let imported_key = |index: usize| (imported[index].0, imported[index].1);
    let same_children = |new: usize, old: usize| {
        let mut new = imported_children[new]
            .iter()
            .map(|child| imported_key(*child))
            .collect::<Vec<_>>();
        let mut old = stored_children[old]
            .iter()
            .map(|child| stored_key(*child))
            .collect::<Vec<_>>();
        new.sort_unstable();
        old.sort_unstable();
        new == old
    };
    let mut paired = vec![None; imported.len()];
    let mut pending = vec![(0, settings_root_indices(store)[0])];
    while let Some((new_parent, old_parent)) = pending.pop() {
        paired[new_parent] = Some(old_parent);
        let mut groups = AHashMap::<(&str, &str), (Vec<usize>, Vec<usize>)>::new();
        for &child in &imported_children[new_parent] {
            groups.entry(imported_key(child)).or_default().0.push(child);
        }
        for &child in &stored_children[old_parent] {
            groups.entry(stored_key(child)).or_default().1.push(child);
        }
        let mut renamed = AHashMap::<&str, (Vec<usize>, Vec<usize>)>::new();
        for ((_, class), (new, old)) in groups {
            match (new.as_slice(), old.as_slice()) {
                ([new], [old]) => pending.push((*new, *old)),
                (_, []) => renamed.entry(class).or_default().0.extend(new),
                ([], _) => renamed.entry(class).or_default().1.extend(old),
                _ => {}
            }
        }
        for pair in renamed.into_values() {
            if let ([new], [old]) = (pair.0.as_slice(), pair.1.as_slice())
                && same_children(*new, *old)
            {
                pending.push((*new, *old));
            }
        }
    }
    let mut number = store
        .instances
        .iter()
        .filter_map(|instance| u32::from_str_radix(&instance.settings_id, 16).ok())
        .max()
        .map_or(1, |highest| u64::from(highest).max(1));
    paired
        .into_iter()
        .enumerate()
        .map(|(position, paired)| match paired {
            _ if position == 0 => None,
            Some(index) => Some(store.instances[index].settings_id.clone()),
            None => {
                number += 1;
                Some(format!("{number:x}"))
            }
        })
        .collect()
}

/// An instance of a service as the place holds it, by its position there.
struct SavedInstance {
    local: usize,
    class: rbx_dom_weak::Ustr,
    name: String,
    parent_index: Option<usize>,
    properties: Vec<(rbx_dom_weak::Ustr, rbx_dom_weak::types::Variant)>,
    id: Option<String>,
}

/// The parts of a service, whose instances' values it takes out of the
/// place: no other service reads them.
fn convert_service(
    service: &str,
    instances: &mut [FlatInstance],
    (indices, stored): (&[usize], Option<&SettingsBytecode>),
    paths: &PlacePaths,
    database: &ReflectionDatabase<'_>,
    (filters, with_unique_ids): (&mut UstrMap<NativePropertyFilter>, bool),
) -> Result<ExportedSnapshotParts> {
    let local_by_global = indices
        .iter()
        .enumerate()
        .map(|(local, &global)| (global, local))
        .collect::<AHashMap<_, _>>();
    let new_index_by_ref = indices
        .iter()
        .enumerate()
        .map(|(local, &global)| (instances[global].referent, local))
        .collect();
    let refs = BytecodeModelImportRefs {
        path_segments_by_ref: Arc::new(external_targets(&paths.segments, &new_index_by_ref)),
        path_ordinals_by_ref: Arc::new(external_targets(&paths.ordinals, &new_index_by_ref)),
        new_index_by_ref,
        ..Default::default()
    };
    let mut ids = stored.map(|store| {
        let imported = indices
            .iter()
            .enumerate()
            .map(|(local, &global)| {
                let instance = &instances[global];
                let parent = instance.parent_index;
                (
                    if local == 0 { service } else { &instance.name },
                    instance.class.as_str(),
                    parent.and_then(|parent| local_by_global.get(&parent).copied()),
                )
            })
            .collect::<Vec<_>>();
        stored_ids(store, &imported)
    });
    for &global in indices {
        let class = instances[global].class;
        (filters.entry(class)).or_insert_with(|| native_property_filter(database, &class));
    }
    let taken = (indices.iter().enumerate())
        .map(|(local, &global)| {
            let instance = &mut instances[global];
            let parent = instance.parent_index;
            SavedInstance {
                local,
                class: instance.class,
                name: match local {
                    0 => service.to_string(),
                    _ => std::mem::take(&mut instance.name),
                },
                parent_index: parent.and_then(|parent| Some(local_by_global.get(&parent)? + 1)),
                properties: std::mem::take(&mut instance.properties),
                id: ids.as_mut().and_then(|ids| ids[local].take()),
            }
        })
        .collect::<Vec<_>>();
    let convert = |saved: SavedInstance| -> Result<_> {
        let (local, class_name) = (saved.local, saved.class.as_str());
        let filter = &filters[&saved.class];
        let properties = (saved.properties.iter())
            .filter(|(name, value)| match name.as_str() {
                "HistoryId" => false,
                "UniqueId" => with_unique_ids && local > 0,
                // Every service has these, and mostly to say that it has none.
                "Capabilities" | "SourceAssetId" if local == 0 => {
                    !is_class_default(database, class_name, name, value)
                }
                _ => true,
            })
            .map(|(name, value)| (name, value));
        let (mut native_properties, mut properties, attributes, source) =
            rbx_properties_to_unshared_native_settings_records(
                class_name,
                properties,
                database,
                &refs,
                Some(filter),
                // Below the service nothing filters or rewrites a shared
                // string, so its payload is held once for all the instances
                // that carry it, as a capture holds it: a copy for each
                // instance was most of what an import held.
                local > 0,
            );
        if filter.reconstruct_decal_color_map {
            let value = properties
                .get("TextureContent")
                .cloned()
                .unwrap_or_else(|| Value::String(String::new()));
            properties.insert("ColorMapContent".to_string(), value);
        }
        if filter.reconstruct_weld_enabled
            && let Some(raw_state) = properties.remove("State")
        {
            let state = raw_state
                .as_i64()
                .context("WeldConstraint.State was not an integer")?;
            native_properties.push(NativeSettingsProperty {
                name: "State".into(),
                value: NativeSettingsValue::Int(state),
            });
            if state == 0 {
                properties.insert("Enabled".to_string(), Value::Bool(false));
            }
        }
        if let Some(source) = source {
            properties.insert("Source".to_string(), Value::String(source));
        }
        if local == 0 {
            if class_name == "Lighting" {
                normalize_lighting_clock(&mut native_properties, &mut properties);
            }
            properties.insert("Archivable".to_string(), Value::Bool(true));
        }
        let instance = SnapshotInstance {
            name: saved.name,
            class_name: saved.class,
            properties,
            attributes,
            instance_index: Some(local + 1),
            parent_index: saved.parent_index,
            transported_settings_id: saved.id,
            ..Default::default()
        };
        Ok((instance, native_properties))
    };
    let (converted, native_by_instance) = if taken.len() >= 1_024 {
        taken.into_par_iter().map(convert).collect::<Result<_>>()?
    } else {
        taken.into_iter().map(convert).collect::<Result<_>>()?
    };
    Ok(ExportedSnapshotParts {
        class_defaults: Value::Object(Default::default()),
        instances: converted,
        native_properties_by_instance: Some(native_by_instance),
        unread_root_fields: Vec::new(),
        open_root_fields: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_time_of_day_of_a_file_gives_the_clock_only_where_it_has_none() {
        let read = |mut properties: serde_json::Map<String, serde_json::Value>| {
            super::normalize_lighting_clock(&mut [], &mut properties);
            properties
        };
        let properties = |value: serde_json::Value| value.as_object().unwrap().clone();
        let added = read(properties(serde_json::json!({ "TimeOfDay": "6:30:00" })));
        assert_eq!(added["ClockTime"], 6.5);
        assert_eq!(added["TimeOfDay"], "06:30:00");
        let both = serde_json::json!({ "TimeOfDay": "06:30:00", "ClockTime": 14.25 });
        assert_eq!(read(properties(both))["ClockTime"], 14.25);
        assert!(read(properties(serde_json::json!({}))).is_empty());
    }

    use std::fs::File;
    use std::path::PathBuf;

    use super::*;
    use crate::app::output::capture_json_output;
    use crate::system::files::create_unique_directory;

    #[test]
    fn place_import_with_unique_ids_matches_main_96_store_bytes() {
        use rbx_dom_weak::types::UniqueId;

        let root = crate::tests::support::temp_dir("import-unique-ids");
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = std::fs::remove_dir_all(&root);
        });
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let workspace = dom.insert(dom.root_ref(), InstanceBuilder::new("Workspace"));
        let folder = dom.insert(workspace, InstanceBuilder::new("Folder").with_name("Group"));
        let part = dom.insert(
            folder,
            InstanceBuilder::new("Part")
                .with_name("SavedPart")
                .with_property("Anchored", true),
        );
        let target = dom.insert(
            workspace,
            InstanceBuilder::new("ObjectValue")
                .with_name("Target")
                .with_property("Value", part),
        );
        let storage = dom.insert(dom.root_ref(), InstanceBuilder::new("ReplicatedStorage"));
        let script = dom.insert(
            storage,
            InstanceBuilder::new("ModuleScript")
                .with_name("Config")
                .with_property("Source", "return 7"),
        );
        for (index, referent) in [workspace, folder, part, target, storage, script]
            .into_iter()
            .enumerate()
        {
            let node = dom.get_by_ref_mut(referent).unwrap();
            node.properties.insert(
                "UniqueId".into(),
                UniqueId::new(index as u32 + 1, 17, 23).into(),
            );
            node.properties.insert(
                "HistoryId".into(),
                UniqueId::new(index as u32 + 101, 19, 29).into(),
            );
        }
        std::fs::write(root.join("renium.project.jsonc"), r#"{"schemaVersion":1}"#).unwrap();
        // These complete store fixtures were generated by import_place_file
        // on main 96c0e94e, as v11 stores. Exercise the command's importer,
        // including its default-elided state, for both saved-place formats:
        // it writes the v12 store of the same document.
        for format in [RbxPlaceFormat::Binary, RbxPlaceFormat::Xml] {
            format
                .write(&root.join("place.rbxl"), &dom, dom.root().children())
                .unwrap();
            assert_eq!(run(&root)["ok"], true);
            for (service, expected) in [
                (
                    "Workspace",
                    include_bytes!("fixtures/import-unique-id-workspace.renium").as_slice(),
                ),
                (
                    "ReplicatedStorage",
                    include_bytes!("fixtures/import-unique-id-storage.renium").as_slice(),
                ),
            ] {
                let actual =
                    std::fs::read(root.join("instances").join(format!("{service}.renium")))
                        .unwrap();
                let expected = crate::settings::bytecode::encode_settings_bytecode(
                    &crate::settings::bytecode::decode_settings_bytecode(expected).unwrap(),
                )
                .unwrap();
                assert_eq!(actual, expected, "{format:?}: {service}");
            }
        }
    }

    fn run(root: &Path) -> Value {
        import(root, false).expect("place import")
    }

    fn import(root: &Path, replace_local: bool) -> Result<Value> {
        capture_json_output(|| {
            import_place_file(ImportPlaceArgs {
                input: root.join("place.rbxl"),
                replace_local,
                project_root: root.to_path_buf(),
                src_dir: PathBuf::from("src"),
                services: Vec::new(),
            })
        })
    }

    #[test]
    fn binary_and_misnamed_xml_imports_rebuild_binary_rig_data_and_saved_lighting() {
        use rbx_dom_weak::types::{BinaryString, SharedString, Variant};
        let binary = BinaryString::from(vec![0, 255, 1, 128, 0, 7]);
        let shared = SharedString::new(vec![255, 0, 128, 3]);
        for xml in [false, true] {
            let root = crate::tests::support::temp_dir("import-engine-data");
            let _cleanup = crate::system::files::OnDrop::new(|| {
                let _ = std::fs::remove_dir_all(&root);
            });
            let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
            let workspace = dom.insert(dom.root_ref(), InstanceBuilder::new("Workspace"));
            dom.insert(
                workspace,
                InstanceBuilder::new("KeyframeSequence")
                    .with_property("GuidBinaryString", binary.clone()),
            );
            dom.insert(
                workspace,
                InstanceBuilder::new("AnimationRigData")
                    .with_property("name", binary.clone())
                    .with_property("parent", binary.clone())
                    .with_property("rootMotion", binary.clone())
                    .with_property("FutureSharedTable", shared.clone()),
            );
            dom.insert(
                dom.root_ref(),
                InstanceBuilder::new("Lighting")
                    .with_property("TimeOfDay", "-10:35:20")
                    .with_property("PrioritizeLightingQuality", true),
            );
            let mut bytes = Vec::new();
            if xml {
                rbx_xml::to_writer(
                    &mut bytes,
                    &dom,
                    dom.root().children(),
                    rbx_xml::EncodeOptions::new()
                        .property_behavior(rbx_xml::EncodePropertyBehavior::WriteUnknown),
                )
                .unwrap();
            } else {
                rbx_binary::to_writer(&mut bytes, &dom, dom.root().children()).unwrap();
            }
            // Both formats deliberately use .rbxl: import must inspect content.
            std::fs::write(root.join("place.rbxl"), bytes).unwrap();
            std::fs::write(root.join("renium.project.jsonc"), r#"{"schemaVersion":1}"#).unwrap();
            assert_eq!(run(&root)["ok"], true);
            let stored =
                SettingsBytecode::read_file(&root.join("instances/Workspace.renium")).unwrap();
            let rig = stored
                .instances
                .iter()
                .find(|node| node.class_name == "AnimationRigData")
                .unwrap();
            for name in ["name", "parent", "rootMotion"] {
                assert_eq!(
                    *crate::settings::held::resolve(&rig.properties[name]),
                    json!({"_type":"BinaryString", "base64":base64::encode(&binary)}),
                    "{name}, xml={xml}"
                );
            }
            let lighting =
                SettingsBytecode::read_file(&root.join("instances/Lighting.renium")).unwrap();
            assert_eq!(lighting.instances[0].properties["TimeOfDay"], "13:24:40");
            assert_eq!(
                lighting.instances[0].properties["PrioritizeLightingQuality"],
                true
            );
            // Rebuild from the stores alone: the remembered input must not
            // supply a field the import accidentally lost.
            std::fs::remove_file(root.join(".renium/import-base.json")).unwrap();
            let output = root.join("rebuilt.rbxl");
            crate::rbx::model::bytecode_export_place(crate::cli::BytecodeExportPlaceArgs {
                project: crate::cli::ProjectSourceArgs {
                    project_root: root.clone(),
                    src_root: "src".into(),
                },
                services: Vec::new(),
                output: output.clone(),
                format: None,
                base: None,
                pretty: false,
            })
            .unwrap();
            let rebuilt = rbx_binary::from_reader(File::open(output).unwrap()).unwrap();
            for (class, name, expected) in [
                ("Lighting", "TimeOfDay", Variant::String("13:24:40".into())),
                ("Lighting", "PrioritizeLightingQuality", Variant::Bool(true)),
                (
                    "KeyframeSequence",
                    "GuidBinaryString",
                    Variant::BinaryString(binary.clone()),
                ),
                (
                    "AnimationRigData",
                    "name",
                    Variant::BinaryString(binary.clone()),
                ),
                (
                    "AnimationRigData",
                    "parent",
                    Variant::BinaryString(binary.clone()),
                ),
                (
                    "AnimationRigData",
                    "rootMotion",
                    Variant::BinaryString(binary.clone()),
                ),
                (
                    "AnimationRigData",
                    "FutureSharedTable",
                    Variant::SharedString(shared.clone()),
                ),
            ] {
                let node = rebuilt
                    .descendants()
                    .find(|node| node.class == class)
                    .unwrap();
                assert_eq!(
                    node.properties.get(&name.into()),
                    Some(&expected),
                    "{class}.{name}, xml={xml}"
                );
            }
        }
    }

    #[test]
    fn a_place_file_tells_the_values_of_a_project_file_as_studio_does() {
        use rbx_dom_weak::types::{Color3, Variant};
        let root = crate::tests::support::temp_dir("place-parts");
        let _cleanup = crate::system::files::OnDrop::new(|| drop(std::fs::remove_dir_all(&root)));
        std::fs::create_dir_all(root.join("src")).unwrap();
        let project = r#"{"name":"g","tree":{"$className":"DataModel","Lighting":{
            "$properties":{"Ambient":[0.2,0.2,0.2],"ClockTime":3}}}}"#;
        std::fs::write(root.join("default.project.json"), project).unwrap();
        // As Studio saves it, as Rojo builds it, and not at all.
        let hours = [
            ("TimeOfDay", Variant::String("14:00:00".into())),
            ("ClockTime", Variant::Float32(14.0)),
            ("FogEnd", Variant::Float32(9.0)),
        ];
        for (name, hour) in hours {
            let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
            let lighting = InstanceBuilder::new("Lighting")
                .with_property("Ambient", Color3::new(0.2, 0.2, 0.2))
                .with_property(name, hour);
            dom.insert(dom.root_ref(), lighting);
            let mut bytes = Vec::new();
            rbx_binary::to_writer(&mut bytes, &dom, dom.root().children()).unwrap();
            let place = root.join("place.rbxl");
            std::fs::write(&place, bytes).unwrap();
            let files = place_files(
                (&root, Path::new("src")),
                &place,
                &["Lighting".to_string()],
                None,
            );
            let files = files.unwrap().entries;
            let part = files.get(Path::new("default.project.json/Lighting"));
            let Some(crate::automation::reconcile::SnapshotEntry::File(part)) = part else {
                panic!("{name}: {:?}", files.keys().collect::<Vec<_>>());
            };
            let color = r#"{"_type":"Color3","b":0.2,"g":0.2,"r":0.2}"#;
            assert_eq!(
                std::str::from_utf8(part).unwrap(),
                format!(r#"{{"$properties":{{"Ambient":{color},"ClockTime":14}}}}"#),
                "{name}"
            );
        }
    }

    #[test]
    fn xml_import_preserves_partial_hulls_without_inventing_boxes() {
        let root = crate::tests::support::temp_dir("xml-partial-hulls");
        let path = root.join("place.rbxlx");
        let mut dom = crate::tests::support::renamed_service_place();
        let service = dom
            .descendants()
            .find(|node| node.class == "ServerStorage")
            .unwrap()
            .referent();
        dom.insert(
            service,
            InstanceBuilder::new("MeshPart")
                .with_name("Computed")
                .with_property(
                    "PhysicalConfigData",
                    rbx_dom_weak::types::SharedString::new(b"CSGPHS-hull".to_vec()),
                ),
        );
        dom.insert(
            service,
            InstanceBuilder::new("MeshPart").with_name("Missing"),
        );
        rbx_xml::to_writer_default(File::create(&path).unwrap(), &dom, dom.root().children())
            .unwrap();
        let flat = read_place(&path, &["Workspace".into(), "ServerStorage".into()]).unwrap();
        for name in ["Computed", "Missing"] {
            let instance = flat
                .instances
                .iter()
                .find(|instance| instance.name == name)
                .unwrap();
            assert_eq!(
                instance
                    .properties
                    .iter()
                    .any(|(key, _)| key.as_str() == "PhysicalConfigData"),
                name == "Computed",
                "{name}"
            );
        }
    }

    #[test]
    fn place_import_writes_scripts_stores_and_references_once() {
        let root = create_unique_directory(&std::env::temp_dir(), "renium-place-import-")
            .expect("temp project");
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let workspace = dom.insert(
            dom.root_ref(),
            InstanceBuilder::new("Workspace").with_property("SourceAssetId", -1i64),
        );
        let door = dom.insert(
            workspace,
            InstanceBuilder::new("Part")
                .with_name("Door")
                .with_property("Anchored", true),
        );
        dom.insert(
            workspace,
            InstanceBuilder::new("ObjectValue")
                .with_name("Target")
                .with_property("Value", door),
        );
        let storage = dom.insert(dom.root_ref(), InstanceBuilder::new("ReplicatedStorage"));
        dom.insert(
            storage,
            InstanceBuilder::new("ModuleScript")
                .with_name("Config")
                .with_property("Source", "return 1"),
        );
        dom.insert(
            storage,
            InstanceBuilder::new("Script")
                .with_name("Legacy")
                .with_property("Source", "return 2")
                .with_property("Disabled", true),
        );
        dom.insert(
            storage,
            InstanceBuilder::new("Script")
                .with_name("Active")
                .with_property("Source", "return 3")
                .with_property("Disabled", false),
        );
        let commands = InstanceBuilder::new("ModuleScript").with_name("Commands");
        let chat = InstanceBuilder::new("Chat").with_child(commands);
        dom.insert(dom.root_ref(), chat);
        let mut bytes = Vec::new();
        rbx_binary::to_writer(&mut bytes, &dom, dom.root().children()).expect("place bytes");
        std::fs::write(root.join("place.rbxl"), bytes).expect("place file");
        std::fs::write(
            root.join("renium.project.jsonc"),
            "{
  \"schemaVersion\": 1
}
",
        )
        .expect("project file");

        let first = run(&root);
        assert_eq!(first["ok"], true);
        assert_eq!(first["instances"], 5);
        assert_eq!(
            first["leftOut"],
            json!({ "Chat": "1 inside, 1 of them scripts" })
        );
        let others = std::fs::read(root.join(crate::rbx::model::OTHER_SERVICES_FILE)).unwrap();
        let others = rbx_binary::from_reader(others.as_slice()).unwrap();
        let roots = others.root().children().iter();
        let roots = roots.map(|root| others.get_by_ref(*root).unwrap().class.as_str());
        assert_eq!(roots.collect::<Vec<_>>(), ["Chat"]);
        let storage_store =
            SettingsBytecode::read_file(&root.join("instances").join("ReplicatedStorage.renium"))
                .expect("storage store");
        let script = |name: &str| {
            storage_store
                .instances
                .iter()
                .find(|instance| instance.name == name)
                .expect(name)
        };
        assert_eq!(script("Legacy").properties["Enabled"], false);
        assert!(!script("Active").properties.contains_key("Enabled"));
        let exported = root.join("exported.rbxl");
        crate::rbx::model::bytecode_export_place(crate::cli::BytecodeExportPlaceArgs {
            project: crate::cli::ProjectSourceArgs {
                project_root: root.clone(),
                src_root: PathBuf::from("src"),
            },
            services: Vec::new(),
            output: exported.clone(),
            format: None,
            base: None,
            pretty: false,
        })
        .expect("place export");
        let exported_dom =
            rbx_binary::from_reader(std::fs::File::open(&exported).expect("exported file"))
                .expect("exported dom");
        let exported_script = |name: &str| {
            exported_dom
                .descendants()
                .find(|instance| instance.name == name && instance.class == "Script")
                .expect(name)
        };
        assert_eq!(
            exported_script("Legacy")
                .properties
                .get(&rbx_dom_weak::Ustr::from("Disabled")),
            Some(&rbx_dom_weak::types::Variant::Bool(true))
        );
        assert_ne!(
            exported_script("Active")
                .properties
                .get(&rbx_dom_weak::Ustr::from("Disabled")),
            Some(&rbx_dom_weak::types::Variant::Bool(true))
        );
        let script = walkdir::WalkDir::new(root.join("src"))
            .into_iter()
            .filter_map(Result::ok)
            .find(|entry| {
                entry
                    .path()
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("Config."))
            })
            .expect("a script file");
        assert_eq!(
            std::fs::read_to_string(script.path()).expect("script source"),
            "return 1"
        );
        let workspace =
            SettingsBytecode::read_file(&root.join("instances").join("Workspace.renium"))
                .expect("workspace store");
        let door = workspace
            .instances
            .iter()
            .find(|instance| instance.name == "Door")
            .expect("door");
        assert_eq!(door.properties["Anchored"], true);
        let workspace_root = workspace
            .instances
            .iter()
            .find(|instance| instance.parent_index.is_none())
            .expect("workspace root");
        assert!(!workspace_root.properties.contains_key("SourceAssetId"));
        assert_eq!(workspace_root.properties["Archivable"], true);
        let door_index = workspace
            .instances
            .iter()
            .position(|instance| instance.name == "Door")
            .expect("door index");
        let target = workspace
            .instances
            .iter()
            .find(|instance| instance.name == "Target")
            .expect("target");
        assert_eq!(target.properties["Value"]["_type"], "Ref");
        assert_eq!(
            target.properties["Value"]["instanceIndex"],
            json!(door_index + 1)
        );

        let second = run(&root);
        assert!(second.get("changedPaths").is_none(), "{second}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_place_file_holds_what_it_was_imported_into_or_built_from() {
        use crate::automation::reconcile::place_state_path;
        use crate::snapshot::export::SyncedFiles;
        let root = crate::tests::support::temp_dir("place-file-sync");
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = std::fs::remove_dir_all(&root);
        });
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let storage = dom.insert(dom.root_ref(), InstanceBuilder::new("ReplicatedStorage"));
        for name in ["Config", "Edited"] {
            dom.insert(
                storage,
                InstanceBuilder::new("ModuleScript")
                    .with_name(name)
                    .with_property("Source", "return 1"),
            );
        }
        let mut bytes = Vec::new();
        rbx_binary::to_writer(&mut bytes, &dom, dom.root().children()).unwrap();
        std::fs::write(root.join("place.rbxl"), bytes).unwrap();
        std::fs::write(root.join("renium.project.jsonc"), r#"{"schemaVersion":1}"#).unwrap();
        run(&root);
        let files = [
            "src/ReplicatedStorage/Config.luau",
            "src/ReplicatedStorage/Edited.luau",
            "instances/ReplicatedStorage.renium",
        ];
        let synced = |place: &str| {
            let state = place_state_path(&root, &root.join(place)).unwrap();
            SyncedFiles::read(state)
                .unwrap()
                .map(|synced| files.map(|file| synced.hashes[Path::new(file)].clone()))
        };
        let digests = || {
            files.map(|file| {
                crate::system::files::sha256_hex(&std::fs::read(root.join(file)).unwrap())
            })
        };
        let imported = digests();
        assert_eq!(synced("place.rbxl"), Some(imported));

        std::fs::write(root.join(files[1]), "return 2").unwrap();
        for output in ["built.rbxl", "place.rbxl"] {
            crate::rbx::model::bytecode_export_place(crate::cli::BytecodeExportPlaceArgs {
                project: crate::cli::ProjectSourceArgs {
                    project_root: root.clone(),
                    src_root: "src".into(),
                },
                services: Vec::new(),
                output: root.join(output),
                format: None,
                base: None,
                pretty: false,
            })
            .unwrap();
            assert_eq!(synced(output), Some(digests()), "{output}");
        }

        // An import stops at files that are not what one or a sync left.
        std::fs::write(root.join(files[0]), "return 'mine'").unwrap();
        let notes = root.join("src/ReplicatedStorage/notes.txt");
        std::fs::write(&notes, "notes").unwrap();
        let refused = format!("{:#}", import(&root, false).unwrap_err());
        assert!(refused.contains(files[0]), "{refused}");
        assert!(!refused.contains(files[1]), "{refused}");
        let replaced = import(&root, true).unwrap();
        assert!(replaced.get("removedPathCount").is_none(), "{replaced}");
        assert!(notes.is_file());
        let id = replaced["historyId"].as_str().unwrap();
        let undone = crate::automation::reconcile::history::revert_sync(&root, "src".as_ref(), id);
        undone.unwrap();
        assert!(notes.is_file());
        let config = std::fs::read_to_string(root.join(files[0])).unwrap();
        assert_eq!(config, "return 'mine'");
    }

    /// A second import of a place that changed in two separate spots keeps
    /// the id of every instance that is still there: the number an instance
    /// has in the file is not the stored instance of that number. A renamed
    /// instance keeps its id and so do its descendants; an instance that
    /// stands where another one was, with other children, does not take its id.
    #[test]
    fn a_second_import_keeps_ids_when_instances_shift() {
        let root = crate::tests::support::temp_dir("reimport-ids");
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = std::fs::remove_dir_all(&root);
        });
        std::fs::write(root.join("renium.project.jsonc"), r#"{"schemaVersion":1}"#).unwrap();
        let write_place = |pads: usize, pallets: usize, cases: &str, shelf: &str| {
            let folder = |name: &str, class: &str, count: usize| {
                (0..count).fold(
                    InstanceBuilder::new("Folder").with_name(name),
                    |folder, _| folder.with_child(InstanceBuilder::new(class).with_name("Item")),
                )
            };
            let cases = InstanceBuilder::new("Folder")
                .with_name(cases)
                .with_child(folder("Misc", "MeshPart", pallets))
                .with_child(InstanceBuilder::new("Part").with_name(shelf));
            let dom = WeakDom::new(
                InstanceBuilder::new("DataModel").with_child(
                    InstanceBuilder::new("Workspace")
                        .with_name("Workspace")
                        .with_child(folder("Front", "Part", pads))
                        .with_child(cases),
                ),
            );
            RbxPlaceFormat::Binary
                .write(&root.join("place.rbxl"), &dom, dom.root().children())
                .unwrap();
        };
        let ids = || {
            let store =
                SettingsBytecode::read_file(&root.join("instances/Workspace.renium")).unwrap();
            let all = store
                .instances
                .iter()
                .map(|instance| instance.settings_id.clone())
                .collect::<Vec<_>>();
            let named = [0, 1, 2, 3].map(|rank| {
                let node = |name: &str| store.instances.iter().find(|node| node.name == name);
                let found = match rank {
                    0 => node("Front"),
                    1 => node("Cases")
                        .or_else(|| node("Crates"))
                        .or_else(|| node("Decor")),
                    2 => node("Misc"),
                    _ => node("Shelf").or_else(|| node("Lamp")),
                };
                found.unwrap().settings_id.clone()
            });
            (named, all)
        };
        write_place(6, 4, "Cases", "Shelf");
        assert_eq!(run(&root)["ok"], true);
        let here = canonical_path(&std::env::current_dir().unwrap()).unwrap();
        let place = Path::new("place.rbxl");
        assert!(ensure_in_project_folder(&here, place).is_ok());
        assert!(ensure_in_project_folder(here.parent().unwrap(), place).is_err());
        let (before, _) = ids();
        for (pads, pallets, cases) in [(3, 9, "Cases"), (3, 9, "Crates"), (5, 2, "Cases")] {
            write_place(pads, pallets, cases, "Shelf");
            assert_eq!(run(&root)["ok"], true);
            let (after, all) = ids();
            assert_eq!(after, before, "{pads} {pallets} {cases}");
            assert_eq!(all.iter().collect::<HashSet<_>>().len(), all.len());
        }
        write_place(5, 2, "Decor", "Lamp");
        assert_eq!(run(&root)["ok"], true);
        let (after, all) = ids();
        assert_eq!(after[0], before[0]);
        for old in &before[1..] {
            assert!(!all.contains(old), "{old} was handed to another instance");
        }
    }

    #[test]
    fn renamed_service_place_import_keeps_cross_service_references() {
        for format in [RbxPlaceFormat::Binary, RbxPlaceFormat::Xml] {
            let root = crate::tests::support::temp_dir("renamed-service-import");
            let _cleanup = crate::system::files::OnDrop::new(|| {
                let _ = std::fs::remove_dir_all(&root);
            });
            let dom = crate::tests::support::renamed_service_place();
            format
                .write(&root.join("place.rbxl"), &dom, dom.root().children())
                .unwrap();
            std::fs::write(root.join("renium.project.jsonc"), r#"{"schemaVersion":1}"#).unwrap();
            assert_eq!(run(&root)["ok"], true);
            let workspace =
                SettingsBytecode::read_file(&root.join("instances/Workspace.renium")).unwrap();
            let reference = &workspace
                .instances
                .iter()
                .find(|node| node.name == "External")
                .unwrap()
                .properties["Value"];
            assert_eq!(
                reference["pathSegments"],
                json!(["ServerStorage", "InService", "Renamed"]),
                "{format:?}"
            );
            assert_eq!(reference["pathOrdinals"], json!([1, 1, 2]));
            let service =
                SettingsBytecode::read_file(&root.join("instances/ServerStorage.renium")).unwrap();
            assert_eq!(service.instances[0].name, "ServerStorage");
            // Rebuild without the original place: only the imported reference
            // can identify the target, including its duplicate-name ordinal.
            std::fs::remove_file(root.join(".renium/import-base.json")).unwrap();
            let output = root.join("rebuilt.rbxl");
            crate::rbx::model::bytecode_export_place(crate::cli::BytecodeExportPlaceArgs {
                project: crate::cli::ProjectSourceArgs {
                    project_root: root.clone(),
                    src_root: "src".into(),
                },
                services: vec!["Workspace".into(), "ServerStorage".into()],
                output: output.clone(),
                format: None,
                base: None,
                pretty: false,
            })
            .unwrap();
            let rebuilt = RbxPlaceFormat::Binary.read(&output).unwrap();
            let reference = rebuilt
                .descendants()
                .find(|node| node.name == "External")
                .unwrap();
            let rbx_dom_weak::types::Variant::Ref(target) = reference.properties[&"Value".into()]
            else {
                panic!("ObjectValue.Value is not a reference");
            };
            let target = rebuilt
                .get_by_ref(target)
                .expect("rebuilt reference target");
            assert_eq!(target.name, "Renamed");
            assert_eq!(target.properties[&"Anchored".into()], true.into());
            let parent = rebuilt.get_by_ref(target.parent()).unwrap();
            assert_eq!(
                rebuilt.get_by_ref(parent.parent()).unwrap().class,
                "ServerStorage"
            );
        }
    }

    #[test]
    fn a_time_of_day_gives_the_clock_unless_the_place_has_one() {
        use crate::snapshot::types::PropertyName;

        let clock = |native: Option<&'static str>, given: Value| {
            let mut native = (native.into_iter())
                .map(|name| NativeSettingsProperty {
                    name: PropertyName::from(name),
                    value: NativeSettingsValue::Float64(9.0),
                })
                .collect::<Vec<_>>();
            let mut properties = given.as_object().unwrap().clone();
            normalize_lighting_clock(&mut native, &mut properties);
            Value::Object(properties)
        };
        let noon = json!({"TimeOfDay": "12:00:00", "ClockTime": 12.0});
        assert_eq!(clock(None, json!({"TimeOfDay": "12:0:0"})), noon);
        assert_eq!(
            clock(Some("Brightness"), json!({"TimeOfDay": "12:0:0"})),
            noon
        );
        let own = json!({"TimeOfDay": "12:00:00", "ClockTime": 3.0});
        assert_eq!(clock(None, own.clone()), own);
        let without = json!({"TimeOfDay": "12:00:00"});
        assert_eq!(clock(Some("ClockTime"), without.clone()), without);
    }

    #[test]
    fn a_renamed_folder_keeps_its_id_in_whatever_order_its_children_come() {
        use crate::tests::support::{settings_document, settings_instance};

        let store = |inside: [&str; 2]| {
            settings_document(vec![
                settings_instance("1", "Workspace", "Workspace", None),
                settings_instance("2", "Old", "Folder", Some(0)),
                settings_instance(format!("of {}", inside[0]), inside[0], "Part", Some(1)),
                settings_instance(format!("of {}", inside[1]), inside[1], "Part", Some(1)),
            ])
        };
        let place = |inside: [&'static str; 2]| {
            let [first, second] = inside.map(|name| (name, "Part", Some(1)));
            let root = ("Workspace", "Workspace", None);
            [root, ("New", "Folder", Some(0)), first, second]
        };
        for inside in [["A", "B"], ["B", "A"]] {
            for stored in [["A", "B"], ["B", "A"]] {
                let ids = stored_ids(&store(stored), &place(inside));
                let held = inside.map(|name| format!("of {name}"));
                let expected = ["2", &held[0], &held[1]].map(|id| Some(id.to_string()));
                assert_eq!(ids[0], None, "the service has an id of its own");
                assert_eq!(ids[1..], expected, "{inside:?} {stored:?}");
            }
        }
        let gate: crate::snapshot::import::ImportReadyGate =
            std::sync::Arc::new(|| anyhow::bail!("not copied"));
        let root = crate::tests::support::temp_dir("store-not-copied");
        let error = stored_service(&root, "Workspace", Some(&gate))
            .err()
            .unwrap();
        assert_eq!(error.to_string(), "not copied");
    }
}
