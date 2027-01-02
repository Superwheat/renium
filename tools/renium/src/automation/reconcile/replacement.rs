use std::borrow::Cow;

use anyhow::anyhow;

use super::*;
use crate::settings::bytecode::blocks::{decode_rows_with_structure, store_payload_len};
use crate::settings::bytecode::property_edit::Moved;
use crate::settings::equivalence::{ByOrder, canonicalize_instances, run_is_told};
use crate::settings::tree::settings_children_by_parent;
use crate::snapshot::refs::stabilize_record_references;

pub(crate) fn project_replacement_paths(
    desired: &ProjectSnapshot,
    observed: &ProjectSnapshot,
) -> HashSet<PathBuf> {
    (desired.entries.beside(&observed.entries))
        .map(|(path, _)| path)
        .filter(|path| !derived_project_path(path))
        .cloned()
        .collect()
}

/// Those of them where the two do not hold the same.
pub(crate) fn unlike_paths(
    desired: &ProjectSnapshot,
    observed: &ProjectSnapshot,
) -> HashSet<PathBuf> {
    (desired.unlike(observed))
        .filter(|path| !derived_project_path(path))
        .cloned()
        .collect()
}

#[cfg(test)]
pub(crate) fn prepare_project_replacement(
    desired: &ProjectSnapshot,
    observed: &ProjectSnapshot,
    paths: &HashSet<PathBuf>,
    prepared: &mut HashMap<PathBuf, PreparedEditorSettingsChange>,
) -> Result<HashSet<PathBuf>> {
    prepare_project_replacement_from(desired, observed, paths, prepared, StoresRead::Changed)
}

/// How much of the two copies of a store a push reads.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum StoresRead {
    /// Both whole, as a store whose copies differ in more than a few
    /// instances is read.
    Whole,
    /// The files' whole, and of Studio's the instances that differ.
    Changed,
    /// Of both the instances that differ: for a push whose plan sends
    /// nothing but values of existing instances (`plan_reads_changed_alone`).
    ChangedOfBoth,
}

pub(crate) fn prepare_project_replacement_from(
    desired: &ProjectSnapshot,
    observed: &ProjectSnapshot,
    paths: &HashSet<PathBuf>,
    prepared: &mut HashMap<PathBuf, PreparedEditorSettingsChange>,
    read: StoresRead,
) -> Result<HashSet<PathBuf>> {
    prepare_project_replacement_importing(desired, observed, paths, prepared, (read, true), None)
}

/// The stores a push imports anew although Studio holds their instances
/// (`imported_store`).
pub(crate) type ImportedStores = std::sync::Mutex<HashSet<PathBuf>>;

/// Extracts the Roblox service name from a service settings path, supporting both
/// `instances/<Service>.renium` and `src/<Service>/__roblox_sync_settings.renium`.
pub(crate) fn settings_path_service_name(path: &Path) -> Option<&str> {
    let stem = path.file_stem()?.to_str()?;
    if stem != "__roblox_sync_settings" {
        return Some(stem);
    }
    path.parent()?.file_name()?.to_str()
}

/// The services of the stores a push imports anew. Every instance of such a
/// service is a new object, as in one `promote_heavy_deltas_to_replacement`
/// replaces.
pub(crate) fn imported_services(
    imported: ImportedStores,
    prepared: &HashMap<PathBuf, PreparedEditorSettingsChange>,
) -> Result<HashSet<String>> {
    imported
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter_map(|path| Some((path, prepared.get(path)?)))
        .map(|(path, change)| settings_service_name(path, &change.current, &change.previous))
        .collect()
}

/// `prepare_project_replacement_from` for a project whose stores may be
/// imported anew where most of their instances differ: `imported` takes the
/// paths of those. Without `imports` the plan imports no store, so each is
/// compared with all that Studio holds.
pub(crate) fn prepare_project_replacement_importing(
    desired: &ProjectSnapshot,
    observed: &ProjectSnapshot,
    paths: &HashSet<PathBuf>,
    prepared: &mut HashMap<PathBuf, PreparedEditorSettingsChange>,
    (read, imports): (StoresRead, bool),
    imported: Option<&ImportedStores>,
) -> Result<HashSet<PathBuf>> {
    let documents = paths
        .par_iter()
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(is_service_settings_file_name)
        })
        .map(|path| {
            // Byte-identical settings files decode to identical documents.
            if desired.entries.get(path) == observed.entries.get(path) {
                return Ok((path.clone(), None));
            }
            let step_started = std::time::Instant::now();
            let replaced_fast = if read != StoresRead::Whole
                && let (
                    Some(SnapshotEntry::File(desired_bytes)),
                    Some(SnapshotEntry::File(observed_bytes)),
                ) = (desired.entries.get(path), observed.entries.get(path))
                && desired_bytes.len() >= CHANGED_INSTANCES_MIN_BYTES
                && store_payload_len(observed_bytes).saturating_mul(4)
                    < store_payload_len(desired_bytes)
                && crate::settings::bytecode::blocks::instance_count(observed_bytes)
                    .zip(crate::settings::bytecode::blocks::instance_count(
                        desired_bytes,
                    ))
                    .is_some_and(|(obs_rows, des_rows)| obs_rows.saturating_mul(4) < des_rows)
            {
                replaced_store_alone(desired.entries.get(path), observed.entries.get(path))?
            } else {
                None
            };
            let (decoded, bare) = if let Some(bare) = replaced_fast {
                (None, Some(bare))
            } else {
                let changed = if read == StoresRead::Whole {
                    ChangedInstances::Whole(None)
                } else {
                    changed_instances_alone(
                        path,
                        desired.entries.get(path),
                        observed.entries.get(path),
                        read == StoresRead::ChangedOfBoth,
                        imported.is_some(),
                        true,
                    )?
                };
                match changed {
                    ChangedInstances::None => return Ok((path.clone(), None)),
                    ChangedInstances::Prepared(change) => {
                        return Ok((path.clone(), Some(*change)));
                    }
                    ChangedInstances::Whole(None) if read != StoresRead::Whole => (
                        None,
                        replaced_store_alone(
                            desired.entries.get(path),
                            observed.entries.get(path),
                        )?,
                    ),
                    ChangedInstances::Whole(current) | ChangedInstances::Apart(current) => {
                        (current, None)
                    }
                    ChangedInstances::Imported(copies) => {
                        if let Some(imported) = imported {
                            imported
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .insert(path.clone());
                        }
                        (None, Some(*copies))
                    }
                }
            };
            let (current, previous) = match bare {
                Some((current, previous)) => (anyhow::Ok(current), anyhow::Ok(previous)),
                None => rayon::join(
                    || match decoded {
                        Some(current) => Ok(current),
                        None => settings_document(desired.entries.get(path)),
                    },
                    || settings_document(observed.entries.get(path)),
                ),
            };
            let mut current = current?;
            let previous = previous?;
            let stated = states_viewport(&current);
            let instances = current.instances.len().max(previous.instances.len());
            let step = |name: &str, started: std::time::Instant| {
                if instances >= 4_096 {
                    crate::app::timing::log_timing(
                        &format!("replacement preparation of {instances} instances: {name}"),
                        started,
                    );
                }
                std::time::Instant::now()
            };
            let step_started = step("decode", step_started);
            if settings_documents_positionally_equivalent(&current, &previous) {
                drop_settings_documents(current, previous);
                return Ok((path.clone(), None));
            }
            let previous = if current.instances.is_empty() {
                // An omitted store clears authored contents through the existing
                // removal policy; engine service objects themselves remain.
                previous
            } else if service_has_only_native_containers(&previous) {
                // Only identities that survive replacement need matching.
                // Incoming descendants are not compared with outgoing content.
                let mut retained = retained_settings_document(&previous);
                drop_settings_document(previous);
                if !align_settings_ids_to_reference(&current, &mut retained) {
                    bail!(
                        "Could not align retained Studio objects in {}",
                        path.display()
                    );
                }
                read_where_paired(&mut current, &retained, desired.entries.get(path))?;
                crate::settings::equivalence::inherit_workspace_viewport_reference(
                    &mut current,
                    &retained,
                );
                retained
            } else {
                let mut previous = previous;
                let step_started = step("comparison by position", step_started);
                if !align_settings_ids_to_reference(&current, &mut previous) {
                    bail!(
                        "Could not align existing Studio objects in {}",
                        path.display()
                    );
                }
                read_where_paired(&mut current, &previous, desired.entries.get(path))?;
                let step_started = step("identity matching", step_started);
                crate::settings::equivalence::inherit_workspace_viewport_reference(
                    &mut current,
                    &previous,
                );
                let equivalent = settings_documents_equivalent(&current, &previous);
                let step_started = step("comparison", step_started);
                if equivalent {
                    drop_settings_documents(current, previous);
                    return Ok((path.clone(), None));
                }
                let current_by_id = current
                    .instances
                    .iter()
                    .enumerate()
                    .map(|(index, instance)| (instance.settings_id.as_str(), index))
                    .collect::<HashMap<_, _>>();
                let reusable = !imports
                    || previous
                        .instances
                        .iter()
                        .enumerate()
                        .any(|(index, instance)| {
                            instance.parent_index.is_some()
                                && !is_protected_engine_container(&previous, index)
                                && !is_reconciliation_protected_workspace_camera(&previous, index)
                                && current_by_id
                                    .get(instance.settings_id.as_str())
                                    .is_some_and(|&other| {
                                        settings_instances_equal(&current, other, &previous, index)
                                    })
                        });
                // With no incoming authored objects there is no native payload
                // to replace this service. Keep outgoing identities so the delta
                // planner can remove them, including children of locked containers.
                step("search for a reusable instance", step_started);
                if reusable || service_has_only_native_containers(&current) {
                    previous
                } else {
                    let retained = retained_settings_document(&previous);
                    drop_settings_document(previous);
                    retained
                }
            };
            // Instances stay in their store file only for an import, which
            // reads that file: that of a whole service, or of the new ones
            // below another. A store that took its viewport camera from Studio
            // is another document than its file gives, so its service is not
            // imported from there.
            if crate::settings::equivalence::holds_unread_instances(&current)
                && let Some(SnapshotEntry::File(bytes)) = desired.entries.get(path)
            {
                let is_whole = service_has_only_native_containers(&previous);
                if !is_whole && imported.is_some() && mapped_store_target(path).is_none() {
                    read_beside_new(&mut current, &previous, bytes)?;
                } else if !is_whole || !stated && states_viewport(&current) {
                    crate::settings::equivalence::read_unread_instances(&mut current, bytes)?;
                }
            }
            Ok((
                path.clone(),
                Some(PreparedEditorSettingsChange { previous, current }),
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut unchanged = HashSet::new();
    for (path, change) in documents {
        match change {
            Some(change) => {
                prepared.insert(path, change);
            }
            None => {
                unchanged.insert(path);
            }
        }
    }
    Ok(unchanged)
}

/// Reads the instances the files' copy left in its store file, but those below
/// a new one that nothing of `previous` stands below: what imports that one
/// reads the file.
fn read_beside_new(
    current: &mut SettingsBytecode,
    previous: &SettingsBytecode,
    store: &[u8],
) -> Result<()> {
    let held = (previous.instances.iter())
        .map(|instance| instance.settings_id.as_str())
        .collect::<HashSet<_>>();
    let below_new = crate::editor::diff::below_new_roots(current, |id| !held.contains(id));
    let rows = (current.instances.iter().zip(below_new).enumerate())
        .filter(|(_, (instance, below_new))| {
            crate::settings::held::stands_unchanged(&instance.properties)
                && (!below_new || instance.class_name == "PackageLink")
        })
        .map(|(row, _)| row)
        .collect::<Vec<_>>();
    let read = super::unlike_rows::instances_at(store, &current.instances, &rows)?;
    let read = rows_as_whole(&current.instances, read, false)?;
    for (row, read) in rows.into_iter().zip(read) {
        current.instances[row] = read;
    }
    Ok(())
}

/// Whether a Workspace store names the camera of its viewport.
fn states_viewport(document: &SettingsBytecode) -> bool {
    document.instances.iter().any(|instance| {
        instance.parent_index.is_none()
            && instance.class_name == "Workspace"
            && instance.properties.contains_key("CurrentCamera")
    })
}

/// Whether a plan is carried out from the instances that differ: it sends
/// values of instances both copies hold, creates instances the files alone
/// hold and removes instances Studio alone holds, which are read with their
/// ancestors and their namesakes. An instance of another class, or a solid
/// cut anew, is created in the place of the one it removes and takes what
/// stands under that one with it, and an import reads the store: such a plan
/// is made from the files' whole copies. So is one that moves an instance
/// to another store, where an instance that differs in nothing refers to it
/// (`moved_between_stores`).
pub(crate) fn plan_reads_changed_alone(plan: &ReconcilePushPlan) -> bool {
    plan.initial_native_services.is_empty()
        && plan.previous_class_names.is_empty()
        && !plan
            .instance_deletes
            .iter()
            .flat_map(|change| &change.instances)
            .any(|removed| plan.recreated_settings_ids.contains(&removed.settings_id))
}

/// The ids of the instances a plan removes from one store and creates in
/// another, where those alone keep it from being carried out from the
/// instances that differ. What refers to such an instance names it by its
/// id; of the instances that differ in nothing, only one that does so has
/// to be read (`unread_instance_refers`).
pub(crate) fn moved_between_stores(plan: &ReconcilePushPlan) -> Option<HashSet<String>> {
    if !plan.initial_native_services.is_empty() || !plan.previous_class_names.is_empty() {
        return None;
    }
    let mut moved = HashSet::new();
    for change in &plan.instance_deletes {
        for removed in &change.instances {
            let id = &removed.settings_id;
            if !plan.recreated_settings_ids.contains(id) {
                continue;
            }
            if plan.recreates(&change.service, id) {
                return None;
            }
            moved.insert(id.clone());
        }
    }
    Some(moved)
}

/// Whether an instance of a store that `current` holds unread refers to one
/// of `ids` by its id.
pub(crate) fn unread_instance_refers(
    entry: Option<&SnapshotEntry>,
    current: &SettingsBytecode,
    ids: &HashSet<String>,
) -> Result<bool> {
    use crate::settings::bytecode::property_edit::{decode_rows, whole_row_digests};
    let Some(SnapshotEntry::File(bytes)) = entry else {
        return Ok(true);
    };
    let Some(rows) = whole_row_digests(bytes, None, |_| Some((None, None)))? else {
        return Ok(true);
    };
    let mut unread = rows
        .named
        .into_iter()
        .filter(|row| {
            current.instances.get(*row).is_none_or(|instance| {
                crate::settings::held::stands_unchanged(&instance.properties)
            })
        })
        .collect::<Vec<_>>();
    unread.sort_unstable();
    unread.dedup();
    if unread.is_empty() {
        return Ok(false);
    }
    let (instances, _) = decode_rows(bytes, &unread)?;
    Ok(instances.iter().any(|instance| {
        instance
            .properties
            .values()
            .chain(instance.attributes.values())
            .any(|value| super::push_plan::value_references_any(value, ids))
    }))
}

/// What `changed_instances_alone` makes of two copies of a store.
enum ChangedInstances {
    /// The two hold the same.
    None,
    Prepared(Box<PreparedEditorSettingsChange>),
    /// The whole documents have to say, with the files' where it is decoded.
    Whole(Option<SettingsBytecode>),
    /// The store is imported anew (`imported_store`): the files' copy
    /// beside what Studio keeps of its own.
    Imported(Box<(SettingsBytecode, SettingsBytecode)>),
    /// The two hold their instances at other places, or other instances
    /// than one run: `changed_instances_alone` then pairs each by itself.
    /// With the files' copy where it is decoded.
    Apart(Option<SettingsBytecode>),
}

/// A store file smaller than this is read whole: two documents of it are
/// small.
const CHANGED_INSTANCES_MIN_BYTES: usize = if cfg!(test) { 1 } else { 256 * 1024 };

/// The most instances read from the store Studio holds; past that the whole
/// documents are compared, or the store is imported anew.
const MAX_CHANGED_INSTANCES: usize = 16_384;

/// The instances of each copy `told_apart` holds whole at a time: one can
/// hold a mesh's cooked data.
const COMPARED_AT_ONCE: usize = if cfg!(test) { 64 } else { 1_024 };

fn is_native_side_effect_property(class_name: &str, name: &str) -> bool {
    crate::editor::native_roots::is_property(class_name, name)
        || crate::editor::native_geometry::is_mesh_geometry_property(class_name, name)
}

pub(super) fn prepare_hybrid_bulk_delta(
    desired_bytes: &[u8],
    observed_bytes: &[u8],
    hybrid: crate::settings::bytecode::blocks::bulk_diff::BulkHybridDelta,
    has_changed_sources: bool,
) -> Result<Option<Option<PreparedEditorSettingsChange>>> {
    use crate::settings::bytecode::blocks::decode_rows_with_structure;
    use crate::settings::equivalence::inherit_workspace_viewport_reference;

    let service = hybrid.service.clone();
    let [files, studio] = &hybrid.skeletons;
    let (des_rows, obs_rows) = (&files.instances, &studio.instances);
    let (des_count, obs_count) = (des_rows.len(), obs_rows.len());
    if des_count == 0 || obs_count == 0 || hybrid.obs_to_des.len() != obs_count {
        crate::app::output::log_global(
            4,
            format_args!("[renium] hybrid prepare fallback ({service}): invalid skeleton shape"),
        );
        return Ok(None);
    }
    let mut des_to_obs = vec![None; des_count];
    for (o_idx, &d_opt) in hybrid.obs_to_des.iter().enumerate() {
        if let Some(d_idx) = d_opt {
            if d_idx >= des_count || des_to_obs[d_idx].is_some() {
                crate::app::output::log_global(
                    4,
                    format_args!(
                        "[renium] hybrid prepare fallback ({service}): non-bijective mapping"
                    ),
                );
                return Ok(None);
            }
            des_to_obs[d_idx] = Some(o_idx);
        }
    }
    let same_rows = Arc::ptr_eq(files, studio);
    let has_structural_changes = !same_rows
        && (des_count != obs_count
            || hybrid.obs_to_des.iter().enumerate().any(|(o_idx, d_opt)| {
                let Some(d_idx) = *d_opt else {
                    return true;
                };
                let (o_row, d_row) = (&obs_rows[o_idx], &des_rows[d_idx]);
                o_row.name != d_row.name
                    || o_row.class_name != d_row.class_name
                    || o_row.parent_index.and_then(|p| hybrid.obs_to_des[p]) != d_row.parent_index
            }));

    let mut diff_des = vec![false; des_count];
    let mut diff_obs = vec![false; obs_count];
    let no_named_des = vec![false; des_count];
    let no_named_obs = vec![false; obs_count];
    for &d in &hybrid.extra_desired_rows {
        if d < des_count {
            diff_des[d] = true;
            if let Some(o) = des_to_obs[d] {
                diff_obs[o] = true;
            }
        }
    }
    for &o in &hybrid.extra_observed_rows {
        if o < obs_count {
            diff_obs[o] = true;
            if let Some(d) = hybrid.obs_to_des[o] {
                diff_des[d] = true;
            }
        }
    }

    let (read_des_indices, read_obs_indices) = loop {
        let read = (true, has_changed_sources);
        let des_indices = instances_read(des_rows, (&diff_des, &no_named_des), read);
        let obs_indices = match same_rows {
            true => des_indices.clone(),
            false => instances_read(obs_rows, (&diff_obs, &no_named_obs), read),
        };
        let mut grew = false;
        for &d in &des_indices {
            if !diff_des[d] {
                diff_des[d] = true;
            }
            if let Some(o) = des_to_obs[d]
                && !diff_obs[o]
            {
                diff_obs[o] = true;
                grew = true;
            }
        }
        for &o in &obs_indices {
            if !diff_obs[o] {
                diff_obs[o] = true;
            }
            if let Some(d) = hybrid.obs_to_des[o]
                && !diff_des[d]
            {
                diff_des[d] = true;
                grew = true;
            }
        }
        if !grew {
            break (des_indices, obs_indices);
        }
    };
    if read_des_indices.len() > MAX_CHANGED_INSTANCES
        || read_obs_indices.len() > MAX_CHANGED_INSTANCES
    {
        crate::app::output::log_global(
            4,
            format_args!(
                "[renium] hybrid prepare fallback ({service}): materialized rows des={} obs={} exceed limit",
                read_des_indices.len(),
                read_obs_indices.len()
            ),
        );
        return Ok(None);
    }

    let (des_decoded, obs_decoded) = rayon::join(
        || decode_rows_with_structure(desired_bytes, des_rows, &read_des_indices),
        || decode_rows_with_structure(observed_bytes, obs_rows, &read_obs_indices),
    );
    let (Ok(des_decoded), Ok(obs_decoded)) = (des_decoded, obs_decoded) else {
        crate::app::output::log_global(
            4,
            format_args!("[renium] hybrid prepare fallback ({service}): row decode failed"),
        );
        return Ok(None);
    };

    // The rows that are read say whether the two hold the same: what holds
    // one of them is read with it, and every other one is as its counterpart.
    let mut current = rows_alone(des_rows, &read_des_indices, des_decoded)?;
    let mut previous = rows_alone(obs_rows, &read_obs_indices, obs_decoded)?;
    let new_ids = match same_rows {
        true => Vec::new(),
        false => (ids_beside(des_rows, obs_rows, &hybrid.obs_to_des)?.into_iter())
            .map(|id| id.map(Cow::into_owned))
            .collect(),
    };
    let renamed = (new_ids.iter().enumerate())
        .filter_map(|(row, id)| Some((row, id.as_deref()?)))
        .map(|(row, id)| (obs_rows[row].settings_id.clone(), id.to_string()))
        .collect::<HashMap<_, _>>();
    if !renamed.is_empty() {
        for (row, instance) in read_obs_indices.iter().zip(&mut previous.instances) {
            if let Some(id) = &new_ids[*row] {
                instance.settings_id = id.to_string();
            }
        }
        let rows = 0..previous.instances.len();
        let root_service = obs_rows[0].class_name.as_str();
        crate::settings::equivalence::remap_rows(&mut previous, rows, &renamed, root_service);
    }
    let read_at = |read: &[usize], row: usize| read.binary_search(&row).ok();
    for (o_idx, prop_name) in &hybrid.bulk_handled_on_extra {
        if let Some(d_idx) = hybrid.obs_to_des[*o_idx]
            && let Some(o_at) = read_at(&read_obs_indices, *o_idx)
            && let Some(d_at) = read_at(&read_des_indices, d_idx)
        {
            let value = current.instances[d_at].properties.get(prop_name).cloned();
            let properties = &mut previous.instances[o_at].properties;
            match value {
                Some(value) => properties.insert(prop_name.clone(), value),
                None => properties.remove(prop_name),
            };
        }
    }
    let database = rbx_reflection_database::get()?;
    let resizes_descendants = |class: &str, name: &str| {
        name == "Scale" && crate::rbx::decode::rbx_reflection_class_is_a(database, class, "Model")
    };
    let has_post_delta_native_write =
        (read_des_indices.iter().zip(&current.instances)).any(|(&d_idx, d_inst)| {
            let o_inst = des_to_obs[d_idx]
                .and_then(|o_idx| read_at(&read_obs_indices, o_idx))
                .map(|at| &previous.instances[at]);
            let falls_back = |class: &str, name: &str| {
                resizes_descendants(class, name)
                    || has_structural_changes && is_native_side_effect_property(class, name)
            };
            d_inst.properties.iter().any(|(name, val)| {
                falls_back(&d_inst.class_name, name)
                    && o_inst.and_then(|o| o.properties.get(name)) != Some(val)
            }) || o_inst.is_some_and(|o| {
                o.properties.keys().any(|name| {
                    falls_back(&o.class_name, name) && !d_inst.properties.contains_key(name)
                })
            })
        });
    if has_post_delta_native_write {
        crate::app::output::log_global(
            4,
            format_args!(
                "[renium] hybrid prepare fallback ({service}): model scale or structural edit alongside native root/geometry write"
            ),
        );
        return Ok(None);
    }
    inherit_workspace_viewport_reference(&mut current, &previous);
    let mut weight = delta_weight(&current, &previous);
    weight.service_instances = des_rows
        .iter()
        .filter(|row| row.parent_index.is_some())
        .count();
    if weight.heavy() {
        crate::app::output::log_global(
            4,
            format_args!("[renium] hybrid prepare fallback ({service}): delta weight heavy"),
        );
        return Ok(None);
    }
    if settings_documents_equivalent(&current, &previous) {
        return Ok(Some(None));
    }
    let [files, studio] = hybrid.skeletons;
    let mut previous = among_unread(studio, &read_obs_indices, previous);
    for (instance, id) in previous.instances.iter_mut().zip(new_ids) {
        if let Some(id) = id {
            instance.settings_id = id;
        }
    }
    let current = among_unread(files, &read_des_indices, current);
    Ok(Some(Some(PreparedEditorSettingsChange {
        previous,
        current,
    })))
}

/// The id each instance of `studio` takes in place of its own beside `files`:
/// that of the one it is `paired` with, or a free one where its own is taken.
fn ids_beside<'a>(
    files: &'a [SettingsBytecodeInstance],
    studio: &'a [SettingsBytecodeInstance],
    paired: &[Option<usize>],
) -> Result<Vec<Option<Cow<'a, str>>>> {
    let mut used_ids: Option<HashSet<Cow<'_, str>>> = None;
    let id_for = |(row, instance): (usize, &'a SettingsBytecodeInstance)| {
        let id = instance.settings_id.as_str();
        if let Some(paired) = paired[row] {
            let paired = files[paired].settings_id.as_str();
            return Ok((paired != id).then_some(Cow::Borrowed(paired)));
        }
        let used = used_ids.get_or_insert_with(|| {
            let ids = files.iter().map(|row| row.settings_id.as_str());
            ids.map(Cow::Borrowed).collect()
        });
        if used.insert(Cow::Borrowed(id)) {
            return Ok(None);
        }
        let fresh = (row..)
            .map(|suffix| format!("hybrid-obs-{suffix}"))
            .find(|fresh| !used.contains(fresh.as_str()))
            .context("An instance needs an id of its own")?;
        used.insert(Cow::Owned(fresh.clone()));
        Ok(Some(Cow::Owned(fresh)))
    };
    studio.iter().enumerate().map(id_for).collect()
}

/// The document of the instances at `read` alone, whose values `rows` holds:
/// what holds one of them is one of them.
fn rows_alone(
    instances: &[SettingsBytecodeInstance],
    read: &[usize],
    rows: Vec<SettingsBytecodeInstance>,
) -> Result<SettingsBytecode> {
    let mut instances = rows_as_whole(instances, rows, false)?;
    for instance in &mut instances {
        instance.parent_index = (instance.parent_index)
            .map(|parent| read.binary_search(&parent))
            .transpose()
            .map_err(|_| anyhow!("An instance was read without what holds it"))?;
    }
    Ok(SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances,
    })
}

/// `alone`, the document of the instances at `read`, among the other ones of
/// `skeleton`, each of which stands for its counterpart.
fn among_unread(
    skeleton: Arc<SettingsBytecode>,
    read: &[usize],
    alone: SettingsBytecode,
) -> SettingsBytecode {
    let mut whole = Arc::try_unwrap(skeleton).unwrap_or_else(|held| held.bare());
    whole.version = alone.version;
    (whole.instances.par_iter_mut())
        .for_each(|instance| crate::settings::held::stand_unchanged(&mut instance.properties));
    for (row, mut instance) in read.iter().zip(alone.instances) {
        instance.parent_index = whole.instances[*row].parent_index;
        whole.instances[*row] = instance;
    }
    whole
}

/// A copy of a store read by some of its instances: every other one bare
/// and standing for its counterpart of the other copy. With `as_stored` each
/// property keeps the name its file states, as `editor_settings_document`
/// leaves it.
pub(super) fn sparse_document(
    mut instances: Vec<SettingsBytecodeInstance>,
    read: &[usize],
    rows: Vec<SettingsBytecodeInstance>,
    version: u8,
    as_stored: bool,
) -> Result<SettingsBytecode> {
    (instances.par_iter_mut())
        .for_each(|instance| crate::settings::held::stand_unchanged(&mut instance.properties));
    rows_read(
        SettingsBytecode { version, instances },
        read,
        rows,
        as_stored,
    )
}

/// `document` with the rows of its store at `read`, which `rows` are, each
/// as a whole document holds it.
pub(super) fn rows_read(
    mut document: SettingsBytecode,
    read: &[usize],
    rows: Vec<SettingsBytecodeInstance>,
    as_stored: bool,
) -> Result<SettingsBytecode> {
    let rows = rows_as_whole(&document.instances, rows, as_stored)?;
    for (index, row) in read.iter().zip(rows) {
        document.instances[*index] = row;
    }
    Ok(document)
}

/// `rows` of the store that holds `instances`, each as a whole document holds
/// it.
pub(crate) fn rows_as_whole(
    instances: &[SettingsBytecodeInstance],
    mut rows: Vec<SettingsBytecodeInstance>,
    as_stored: bool,
) -> Result<Vec<SettingsBytecodeInstance>> {
    fn has_ref(value: &Value) -> bool {
        match value {
            Value::Object(map) => {
                map.get("_type").and_then(Value::as_str) == Some("Ref") || map.values().any(has_ref)
            }
            Value::Array(items) => items.iter().any(has_ref),
            _ => false,
        }
    }
    let ids = (rows.par_iter())
        .any(|row| (row.properties.values().chain(row.attributes.values())).any(has_ref))
        .then(|| {
            (instances.iter())
                .map(|instance| instance.settings_id.as_str())
                .collect::<Vec<_>>()
        });
    rows.par_chunks_mut(256).try_for_each(|rows| {
        for row in rows.iter_mut() {
            crate::settings::held::hold_payloads(&mut row.properties);
            if let Some(ids) = &ids {
                stabilize_record_references(&mut row.properties, ids);
                stabilize_record_references(&mut row.attributes, ids);
            }
        }
        if !as_stored {
            canonicalize_instances(rows)?;
        }
        for row in rows {
            row.properties.share();
            row.attributes.share();
        }
        anyhow::Ok(())
    })?;
    Ok(rows)
}

/// The instances of a copy that stand under their parent beside a namesake,
/// twins, or under one at any depth.
fn twins_or_under(instances: &[SettingsBytecodeInstance]) -> Vec<bool> {
    let mut first = AHashMap::with_capacity(instances.len());
    let mut twins = vec![false; instances.len()];
    for (index, instance) in instances.iter().enumerate() {
        let key = (
            instance.parent_index,
            instance.name.as_str(),
            instance.class_name.as_str(),
        );
        if let Some(first) = first.insert(key, index) {
            twins[first] = true;
            twins[index] = true;
        }
    }
    for (index, instance) in instances.iter().enumerate() {
        if let Some(parent) = instance.parent_index {
            twins[index] |= parent >= index || twins[parent];
        }
    }
    twins
}

/// Of Studio's instances, by `files_of` each the files' one it stands for,
/// the ones `twins_or_under` gives of either copy.
fn twins_of_both(
    (studio, files): (&[SettingsBytecodeInstance], &[SettingsBytecodeInstance]),
    files_of: impl Fn(usize) -> Option<usize>,
) -> Vec<bool> {
    let (of_studio, of_files) = (twins_or_under(studio), twins_or_under(files));
    (0..studio.len())
        .map(|index| of_studio[index] || files_of(index).is_some_and(|files| of_files[files]))
        .collect()
}

/// Whether an instance of the files' copy and Studio's, which stands at that
/// place, are read although they hold the same.
type ReadToo<'a> =
    &'a (dyn Fn(usize, &SettingsBytecodeInstance, &SettingsBytecodeInstance) -> bool + Sync);

/// Whether the check after a push misses in Studio's instance a value that the
/// comparison of the two passes over, as one its class does not have.
fn asks_more(
    _: usize,
    files: &SettingsBytecodeInstance,
    studio: &SettingsBytecodeInstance,
) -> bool {
    [true, false].into_iter().any(|properties| {
        let [files_hold, studio_holds] = [files, studio].map(|instance| match properties {
            true => &instance.properties,
            false => &instance.attributes,
        });
        super::verify::changed_map_mismatch(
            studio_holds,
            files_hold,
            studio_holds,
            properties,
            files,
        )
        .is_some()
    })
}

/// Tells the instances that differ in what they hold from the ones whose
/// rows two copies of a store only write another way: `differs` keeps each
/// of `differing`, an instance of the files' copy with Studio's, that holds
/// other values, by where Studio's stands, and their count is the answer. A
/// capture can write a value the other copy leaves out, in every row of a
/// class. Once more than `MAX_CHANGED_INSTANCES` differ the store is not
/// compared instance by instance, so the rest are left as they were, and so
/// are all of a copy that cannot be read by its rows. Of the others `differs`
/// keeps as well, uncounted, each that `read_too` names.
fn told_apart(
    (desired_bytes, observed_bytes): (&[u8], &[u8]),
    differing: &[(usize, usize)],
    (differs, read_too): (&mut [bool], Option<ReadToo<'_>>),
    moved: Option<&Moved>,
) -> Result<usize> {
    use crate::settings::bytecode::property_edit::decode_for_property_edit;
    use crate::settings::equivalence::canonicalize_instances;

    let _span = crate::app::profile::span("store rows told apart");
    let (Ok((mut files, mut files_rows)), Ok((mut studio, mut studio_rows))) = rayon::join(
        || decode_for_property_edit(desired_bytes),
        || decode_for_property_edit(observed_bytes),
    ) else {
        return Ok(differing.len());
    };
    let whole = |document: &mut SettingsBytecode, rows: &[usize]| {
        let mut instances = rows
            .iter()
            .map(|row| {
                let instance = &mut document.instances[*row];
                SettingsBytecodeInstance {
                    properties: std::mem::take(&mut instance.properties),
                    attributes: std::mem::take(&mut instance.attributes),
                    ..instance.bare()
                }
            })
            .collect::<Vec<_>>();
        canonicalize_instances(&mut instances)?;
        anyhow::Ok(instances)
    };
    let (mut unlike, mut compared) = (0, 0);
    for pairs in differing.chunks(COMPARED_AT_ONCE) {
        if unlike > MAX_CHANGED_INSTANCES {
            break;
        }
        let (of_files, of_studio): (Vec<usize>, Vec<usize>) = pairs.iter().copied().unzip();
        let read = crate::app::profile::span("store rows read for comparison");
        let (read_files, read_studio) = rayon::join(
            || files_rows.materialize(&mut files, &of_files),
            || studio_rows.materialize(&mut studio, &of_studio),
        );
        drop(read);
        if read_files.is_err() || read_studio.is_err() {
            break;
        }
        let _compared = crate::app::profile::span("store rows compared");
        // The two copies are made whole together; one of the files' that
        // cannot be is the one refused first.
        let (of_files, of_studio) = rayon::join(
            || whole(&mut files, &of_files),
            || whole(&mut studio, &of_studio),
        );
        let (of_files, mut of_studio) = (of_files?, of_studio?);
        // A reference by position is compared as the position its instance
        // has among the files'.
        if let Some(moved) = moved {
            (of_studio.par_iter_mut()).for_each(|instance| moved.in_state_whole(instance));
        }
        // Instances paired each by itself can stand under another name or
        // parent, which a push sends as well.
        let differ = of_files
            .par_iter()
            .zip(&of_studio)
            .zip(pairs)
            .map(|((files, studio), (_, row))| {
                let differ = files.name != studio.name
                    || files.parent_index != studio.parent_index
                    || !instance_values_equal(None, files, studio);
                let read = differ || read_too.is_some_and(|too| too(*row, files, studio));
                (differ, read)
            })
            .collect::<Vec<_>>();
        (of_files.into_par_iter().chain(of_studio)).for_each(drop);
        for ((_, row), (differ, read)) in pairs.iter().zip(differ) {
            differs[*row] = read;
            unlike += usize::from(differ);
        }
        compared += pairs.len();
    }
    rayon::join(
        || drop_settings_documents(files, studio),
        || drop((files_rows, studio_rows)),
    );
    Ok(unlike + differing.len() - compared)
}

/// The instances of a store a push reads whole: the ones that differ or, by
/// `named`, name another by its id, and what a comparison reads of an instance whatever it
/// holds, the roots and the cameras. `walk_ancestors` walks each read row to
/// its root; `scripts_too` also reads every `Script` row because its
/// `RunContext` is part of its file name.
pub(super) fn instances_read(
    instances: &[SettingsBytecodeInstance],
    (differs, named): (&[bool], &[bool]),
    (walk_ancestors, scripts_too): (bool, bool),
) -> Vec<usize> {
    let count = instances.len();
    let mut read = (0..count)
        .map(|index| {
            differs[index]
                || named.get(index) == Some(&true)
                || instances[index].parent_index.is_none()
                || instances[index].class_name == "Camera"
                || scripts_too && instances[index].class_name == "Script"
        })
        .collect::<Vec<_>>();
    if walk_ancestors {
        // A request names an instance by its path, and each instance on that
        // path by what tells it from its namesakes. A store can hold a
        // parent after its child, so each path is walked to its root.
        for index in 0..count {
            if !read[index] {
                continue;
            }
            let mut parent = instances[index].parent_index;
            let mut steps = 0;
            while let Some(at) = parent.filter(|at| *at < count && !read[*at]) {
                read[at] = true;
                parent = instances[at].parent_index;
                steps += 1;
                if steps > count {
                    break;
                }
            }
        }
    }
    // A request that names one of several namesakes tells it from the others
    // by what each holds, so the namesakes of an instance that is read are
    // read with it.
    let namesakes = (0..count)
        .filter(|&index| read[index])
        .map(|index| {
            (
                instances[index].parent_index,
                instances[index].name.as_str(),
            )
        })
        .collect::<AHashSet<_>>();
    let mut holds_read = vec![false; count + 1];
    for (parent, _) in &namesakes {
        holds_read[parent.map_or(0, |parent| parent + 1)] = true;
    }
    (0..count)
        .filter(|&index| {
            holds_read[instances[index].parent_index.map_or(0, |at| at + 1)]
                && namesakes.contains(&(
                    instances[index].parent_index,
                    instances[index].name.as_str(),
                ))
        })
        .collect()
}

/// The two copies of a store that holds the same instances at the same
/// places where more than `MAX_CHANGED_INSTANCES` of them differ in what
/// they hold. Sending that many instances one by one costs Studio and the
/// daemon far more than one import of the store, so the store is prepared
/// as one Studio holds nothing of: the files' copy as `replaced_store_alone`
/// reads it, beside the instances of Studio's copy that an import keeps.
/// `studio` are the instances of that copy, bare, and `files` the files'
/// with their UniqueIds alone where they were read. `None` where the import
/// cannot place a camera or a package root, as
/// `promote_heavy_deltas_to_replacement` asks.
fn imported_store(
    (desired_bytes, observed_bytes): (&[u8], &[u8]),
    (studio, files): (
        Vec<SettingsBytecodeInstance>,
        Option<Vec<SettingsBytecodeInstance>>,
    ),
) -> Result<Option<(SettingsBytecode, SettingsBytecode)>> {
    let _span = crate::app::profile::span("store prepared for import");
    // What an import keeps of Studio's copy: its roots, the engine's
    // containers under them and the camera of the viewport.
    let kept = (0..studio.len())
        .filter(|&index| {
            studio[index].parent_index.is_none_or(|parent| {
                studio.get(parent).is_some_and(|parent| {
                    parent.parent_index.is_none()
                        && (studio[index].class_name == "Camera"
                            || crate::roblox::services::is_engine_managed_container(
                                &parent.class_name,
                                &studio[index].class_name,
                            ))
                })
            })
        })
        .collect::<Vec<_>>();
    let Ok((rows, _)) =
        crate::settings::bytecode::property_edit::decode_rows(observed_bytes, &kept)
    else {
        return Ok(None);
    };
    let studio = sparse_document(studio, &kept, rows, SETTINGS_BINARY_VERSION, false)?;
    let retained = retained_settings_document(&studio);
    if !service_has_only_native_containers(&retained)
        || same_named_roots_share_a_package(&studio)
        || retained
            .instances
            .iter()
            .any(|instance| crate::settings::held::stands_unchanged(&instance.properties))
    {
        return Ok(None);
    }
    drop(studio);
    replaced_store_beside(desired_bytes, retained, files)
}

/// What `changed_instances_alone` answers for a store it has imported anew
/// (`imported_store`), said in the log: the whole documents' where the
/// import cannot take it.
fn imported_anew(
    copies: (&[u8], &[u8]),
    instances: (
        Vec<SettingsBytecodeInstance>,
        Option<Vec<SettingsBytecodeInstance>>,
    ),
    why: &str,
) -> Result<ChangedInstances> {
    let count = instances.0.len();
    let Some(copies) = imported_store(copies, instances)? else {
        return Ok(ChangedInstances::Whole(None));
    };
    log_global(
        3,
        format_args!("[renium] push imports a store of {count} instances anew: {why}"),
    );
    Ok(ChangedInstances::Imported(Box::new(copies)))
}

/// The change of a store whose two copies differ in the values of a few
/// instances, without the whole document of the store Studio holds: the
/// digests of the two files say which instances differ, and those, their
/// ancestors, the namesakes of all of them, the roots and the cameras alone
/// are read from Studio's. Every other instance of that document stands for
/// the files' instance at its place (`held::stand_unchanged`) and keeps its
/// UniqueId alone. This is taken only where the two copies hold the same
/// instances at the same places and the alignment of the whole documents
/// would leave each of them there, whatever ids Studio gave them. One copy
/// may hold one run of instances the other lacks, an instance a store edit
/// added or removed with all under it: every other instance then stands for
/// the one at its place beside the run (`Moved`).
///
/// With `files_too` the files' copy is read the same way: a push that sends
/// nothing but values of existing instances reads no other instance of it.
///
/// Copies that hold their instances at other places, as after an instance
/// was added to the files under a folder and pushed, or more than one run
/// apart, are read the same way where an id, a UniqueId or its place under
/// its parent tells every instance by itself (`told_alone`).
///
/// `viewport_first` is the order of a push that replaces: the files take the
/// camera of the viewport from Studio before the two are compared.
///
/// Whether two copies hold the same depends on their bytes alone, so a pair
/// found to is not read again while neither changes. `path` names the store:
/// one whose copies stood at other places the last time is paired so first
/// (`changed_instances_compared`).
fn changed_instances_alone(
    path: &Path,
    desired: Option<&SnapshotEntry>,
    observed: Option<&SnapshotEntry>,
    files_too: bool,
    imports_heavy: bool,
    viewport_first: bool,
) -> Result<ChangedInstances> {
    type Pairs = Mutex<HashSet<([u8; 32], [u8; 32], bool)>>;
    static SAME: std::sync::OnceLock<Pairs> = std::sync::OnceLock::new();
    let pair = match (desired, observed) {
        (Some(SnapshotEntry::File(files)), Some(SnapshotEntry::File(studio))) => {
            let (files, studio) = rayon::join(|| files.digest(), || studio.digest());
            Some((files, studio, viewport_first))
        }
        _ => None,
    };
    let same = SAME.get_or_init(Default::default);
    if pair.is_some_and(|pair| same.lock_recover().contains(&pair)) {
        return Ok(ChangedInstances::None);
    }
    let how = (files_too, imports_heavy, viewport_first);
    let changed = changed_instances_compared(path, desired, observed, how)?;
    if let (ChangedInstances::None, Some(pair)) = (&changed, pair) {
        let mut same = same.lock_recover();
        if same.len() >= 4_096 {
            same.clear();
        }
        same.insert(pair);
    }
    Ok(changed)
}

/// `changed_instances_alone` without what it remembers of equal copies.
/// Copies are compared place by place first and, where they stand apart,
/// paired each instance by itself. A store whose copies held as many
/// instances at other places the last time is paired without the comparison
/// by place, which could only say so again.
fn changed_instances_compared(
    path: &Path,
    desired: Option<&SnapshotEntry>,
    observed: Option<&SnapshotEntry>,
    how: (bool, bool, bool),
) -> Result<ChangedInstances> {
    static APART: std::sync::OnceLock<Mutex<HashSet<PathBuf>>> = std::sync::OnceLock::new();
    let apart = APART.get_or_init(Default::default);
    let copies = match (desired, observed) {
        (Some(SnapshotEntry::File(files)), Some(SnapshotEntry::File(studio))) if how.0 => {
            Some((files, studio))
        }
        _ => None,
    };
    let paired = |mut told: Told| {
        let structures = told.structures.take();
        let had_by_order = !told.by_order.is_empty();
        Ok(
            match changed_instances_placed(desired, observed, how, Some(told), structures)? {
                ChangedInstances::Apart(current) => {
                    if had_by_order
                        && let Some((files, studio)) = copies
                        && let Some(compact_told) = told_compact(files, studio)?
                    {
                        match changed_instances_placed(
                            desired,
                            observed,
                            how,
                            Some(compact_told),
                            None,
                        )? {
                            ChangedInstances::Apart(compact_current) => {
                                ChangedInstances::Whole(compact_current.or(current))
                            }
                            changed => {
                                #[cfg(test)]
                                if matches!(changed, ChangedInstances::Prepared(_)) {
                                    TOLD_ALONE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                }
                                changed
                            }
                        }
                    } else {
                        ChangedInstances::Whole(current)
                    }
                }
                changed => {
                    #[cfg(test)]
                    if matches!(changed, ChangedInstances::Prepared(_)) {
                        TOLD_ALONE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    changed
                }
            },
        )
    };
    if let Some((files, studio)) = copies
        && apart.lock_recover().contains(path)
    {
        match told_alone(files, studio, None) {
            Some((told, true)) => {
                #[cfg(test)]
                PAIRED_FIRST.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return paired(told);
            }
            Some(_) | None => {
                apart.lock_recover().remove(path);
            }
        }
    }
    let structures = match (desired, observed) {
        (Some(SnapshotEntry::File(files)), Some(SnapshotEntry::File(studio))) => {
            structures_of(files, studio)
        }
        _ => None,
    };
    let (current, structures) = match structures {
        Some((files, studio))
            if copies.is_some() && stand_apart(&files.instances, &studio.instances) =>
        {
            (None, Some((files, studio)))
        }
        Some((files, studio))
            if copies.is_some()
                && files.instances.len() != studio.instances.len()
                && Moved::between_copies(&studio.instances, &files.instances)
                    .flatten()
                    .is_none() =>
        {
            (None, Some((files, studio)))
        }
        structures => match changed_instances_placed(desired, observed, how, None, structures)? {
            ChangedInstances::Apart(current) => (current, None),
            changed => return Ok(changed),
        },
    };
    if let Some((files, studio)) = copies {
        if let Some((told, as_many_apart)) = told_alone(files, studio, structures) {
            if as_many_apart {
                apart.lock_recover().insert(path.to_path_buf());
            }
            return paired(told);
        }
        if let Some(told) = told_compact(files, studio)? {
            return paired(told);
        }
    }
    Ok(ChangedInstances::Whole(current))
}

/// The stores paired each instance by itself without a comparison by place
/// before.
#[cfg(test)]
pub(crate) static PAIRED_FIRST: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// The stores whose namesakes were paired by their order: the ones refused
/// for what such a pair holds, and the ones taken, each by `copies_key`.
#[cfg(test)]
pub(crate) static BY_ORDER: [std::sync::Mutex<Vec<u64>>; 2] = [
    std::sync::Mutex::new(Vec::new()),
    std::sync::Mutex::new(Vec::new()),
];

/// The stores prepared from instances paired each by itself.
#[cfg(test)]
pub(crate) static TOLD_ALONE: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// The stores prepared from instances aligned beside a run of instances one
/// copy alone holds, each by `copies_key` of its two copies.
#[cfg(test)]
pub(crate) static ALIGNED_BESIDE_RUN: std::sync::Mutex<Vec<u64>> =
    std::sync::Mutex::new(Vec::new());

/// What tells the two copies of a store one test prepared from those of
/// another test.
#[cfg(test)]
pub(crate) fn copies_key(desired: &[u8], observed: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (desired, observed).hash(&mut hasher);
    hasher.finish()
}

/// How `told_alone` pairs the instances of two copies of a store.
struct Told {
    /// Studio's instances among the files'.
    moved: Moved,
    /// The id the alignment gives each of Studio's.
    ids: Vec<String>,
    /// Studio's instances taken by their order among their namesakes under
    /// one parent: UniqueIds told none of those apart, as after an import
    /// of the service, which gives every instance another.
    by_order: Vec<(usize, ByOrder)>,
    /// The instances of the files' copy and of Studio's without their
    /// values, which the digests of the two read.
    structures: Option<(SettingsBytecode, SettingsBytecode)>,
}

/// How Studio's instances stand among the files', each paired by itself,
/// and the id the alignment gives each (`settings_ids_told_in_order`). Of
/// each copy only the instances with their UniqueIds, and the camera a root
/// names, are read. `None` where the whole documents have to say. With it,
/// whether the copies hold as many instances and one stands under another
/// name, class or parent than the one at its place: a comparison by place
/// finds such copies apart. `structures` are the instances of the two
/// without their values, where they are read.
fn told_alone(
    desired_bytes: &[u8],
    observed_bytes: &[u8],
    structures: Option<(SettingsBytecode, SettingsBytecode)>,
) -> Option<(Told, bool)> {
    use crate::settings::bytecode::property_edit::{decode_for_row_chunks, retained_row_columns};
    let _span = crate::app::profile::span("store instances told alone");
    let bare = |bytes: &[u8], structure: Option<SettingsBytecode>| {
        let (mut document, columns) = match structure {
            Some(structure) => (structure, retained_row_columns(bytes).ok()?),
            None => decode_for_row_chunks(bytes).ok()?,
        };
        columns
            .project_properties(
                &mut document,
                |name| name == "UniqueId" || name == "CurrentCamera",
                |instance, name, value| {
                    (name == "UniqueId" || instance.parent_index.is_none()).then_some(value)
                },
            )
            .ok()?;
        Some(document)
    };
    let (files, studio) = structures.unzip();
    let read = crate::app::profile::span("store UniqueIds read");
    let (files, studio) = rayon::join(
        || bare(desired_bytes, files),
        || bare(observed_bytes, studio),
    );
    drop(read);
    let (mut files, mut studio) = (files?, studio?);
    let told = crate::app::profile::span("store instances told in order");
    let (ids, places, by_order) =
        crate::settings::equivalence::settings_ids_told_in_order(&files, &studio)?;
    drop(told);
    let as_many_apart = stand_apart(&files.instances, &studio.instances);
    let moved = Moved::paired(places, files.instances.len());
    for instance in files.instances.iter_mut().chain(&mut studio.instances) {
        instance.properties.clear();
    }
    Some((
        Told {
            moved,
            ids,
            by_order,
            structures: Some((files, studio)),
        },
        as_many_apart,
    ))
}

/// Bounded-memory fallback for `told_alone` when UniqueIds do not uniquely pair
/// ambiguous twins (for example after a native import): runs compact streamed
/// identity matching on the v12 block stores without decoding whole documents.
fn told_compact(desired_bytes: &[u8], observed_bytes: &[u8]) -> Result<Option<Told>> {
    if !compared_by_instances(desired_bytes, observed_bytes) {
        return Ok(None);
    }
    let Some(files_count) = crate::settings::bytecode::blocks::instance_count(desired_bytes) else {
        return Ok(None);
    };
    let Some((ids, places)) =
        crate::settings::equivalence::match_block_stores_compact(desired_bytes, observed_bytes)?
    else {
        return Ok(None);
    };
    Ok(Some(Told {
        moved: Moved::paired(places, files_count),
        ids,
        by_order: Vec::new(),
        structures: None,
    }))
}

/// Whether two copies of a store are compared by their instances: a small
/// store file is read whole, and so is a store Studio holds nearly empty, or
/// holds far more of.
fn compared_by_instances(desired_bytes: &[u8], observed_bytes: &[u8]) -> bool {
    let (desired_len, observed_len) = (
        store_payload_len(desired_bytes),
        store_payload_len(observed_bytes),
    );
    desired_bytes.len() >= CHANGED_INSTANCES_MIN_BYTES
        && observed_len.saturating_mul(4) >= desired_len
        && desired_len.saturating_mul(4) >= observed_len
}

/// The instances of two v12 copies of a store, without their values, where the
/// two are compared by their instances. Their digests and pairing reuse them.
fn structures_of(
    desired_bytes: &[u8],
    observed_bytes: &[u8],
) -> Option<(SettingsBytecode, SettingsBytecode)> {
    use crate::settings::bytecode::blocks::instance_count;
    let counts = (
        instance_count(desired_bytes),
        instance_count(observed_bytes),
    );
    if !matches!(counts, (Some(_), Some(_)))
        || !compared_by_instances(desired_bytes, observed_bytes)
    {
        return None;
    }
    let (files, studio) = rayon::join(
        || SettingsBytecode::decode_structure(desired_bytes),
        || SettingsBytecode::decode_structure(observed_bytes),
    );
    Some((files.ok()?, studio.ok()?))
}

/// Whether two copies hold as many instances and one stands under another
/// name, class or parent than the one at its place: a comparison by place
/// finds such copies apart, whatever they hold.
fn stand_apart(files: &[SettingsBytecodeInstance], studio: &[SettingsBytecodeInstance]) -> bool {
    files.len() == studio.len()
        && files.iter().zip(studio).any(|(files, studio)| {
            files.name != studio.name
                || files.class_name != studio.class_name
                || files.parent_index != studio.parent_index
        })
}

/// The instance of the other copy an instance of one stands for, if any.
type Counterpart<'a> = &'a dyn Fn(usize) -> Option<usize>;

/// Studio's instances that a matching took by their order among namesakes
/// (`Told::by_order`), with the ones that stand under such an instance, where
/// they are the instances it took them for; `None` where they may not be.
/// One paired so is its counterpart only where the two and all Studio holds
/// under them hold the same, as a comparison by place asks of namesakes
/// (`positional_identity_preserved`). Where one copy holds more of the
/// namesakes, more could tell which of them an instance is, so none of this
/// may be there: an instance the files alone hold under a paired one, an
/// instance the files hold elsewhere under one Studio holds more. `studio`
/// and `files` are the instances of the two copies, and `differs` says of
/// each of Studio's whether its row differs from its counterpart's. What
/// names one of these instances is `names_one_taken_by_order`'s to find.
fn taken_by_order(
    by_order: &[(usize, ByOrder)],
    (studio, files): (&[SettingsBytecodeInstance], &[SettingsBytecodeInstance]),
    differs: &[bool],
    (files_of, studio_of): (Counterpart<'_>, Counterpart<'_>),
) -> Option<Vec<Option<ByOrder>>> {
    let mut ordered = vec![None; studio.len()];
    for (index, how) in by_order {
        ordered[*index] = Some(*how);
    }
    for index in 0..studio.len() {
        let parent = studio[index].parent_index;
        if parent.is_some_and(|parent| parent >= index) {
            return None;
        }
        let above = parent.and_then(|parent| ordered[parent]);
        if above == Some(ByOrder::More) {
            if files_of(index).is_some() {
                return None;
            }
            ordered[index] = above;
        } else if ordered[index] != Some(ByOrder::More) {
            ordered[index] = ordered[index].max(above);
            if ordered[index].is_some() && differs[index] {
                return None;
            }
        }
    }
    (0..files.len())
        .filter(|index| studio_of(*index).is_none())
        .all(|index| {
            // The nearest instance above it that Studio holds as well.
            let mut above = files[index].parent_index;
            for _ in 0..files.len() {
                let Some(parent) = above else {
                    return true;
                };
                if let Some(studio) = studio_of(parent) {
                    return ordered[studio] != Some(ByOrder::BesideMore);
                }
                above = files[parent].parent_index;
            }
            false
        })
        .then_some(ordered)
}

/// The instances taken by their order (`taken_by_order`), as the files' and
/// Studio's, whose rows differ: a comparison says whether they hold the same.
/// None where one copy holds more of such a namesake: a value no push sends
/// tells which of them it is as well, and a push removes the others.
fn ordered_differing_pairs(
    by_order: &[(usize, ByOrder)],
    studio: &[SettingsBytecodeInstance],
    differs: &[bool],
    files_of: Counterpart<'_>,
) -> Vec<(usize, usize)> {
    let mut ordered = vec![None; studio.len()];
    for &(index, how) in by_order {
        ordered[index] = Some(how);
    }
    let mut pairs = Vec::new();
    for index in 0..studio.len() {
        let parent = studio[index].parent_index;
        if parent.is_some_and(|parent| parent >= index) {
            return Vec::new();
        }
        let above = parent.and_then(|parent| ordered[parent]);
        if above == Some(ByOrder::More) {
            ordered[index] = above;
        } else if ordered[index] != Some(ByOrder::More) {
            ordered[index] = ordered[index].max(above);
            if ordered[index].is_some()
                && differs[index]
                && let Some(files_idx) = files_of(index)
            {
                if ordered[index] == Some(ByOrder::BesideMore) {
                    return Vec::new();
                }
                pairs.push((files_idx, index));
            }
        }
    }
    pairs
}

/// Whether an instance read of either copy refers to one of `taken`
/// (`taken_by_order`, of Studio's instances): namesakes that hold the same
/// are told apart by what names them, and a pairing by their order that took
/// one for the other reads as a reference that changed. `read` and
/// `read_of_files` are the instances read of Studio's copy and of the files'.
fn names_one_taken_by_order(
    taken: &[Option<ByOrder>],
    (studio, files): (&SettingsBytecode, &SettingsBytecode),
    (read, read_of_files): (&[usize], &[usize]),
    studio_of: Counterpart<'_>,
) -> bool {
    use crate::settings::bytecode::for_each_reference;
    use crate::settings::bytecode::property_edit::names_an_instance_by_id;
    let has_ref = |instance: &SettingsBytecodeInstance| {
        instance
            .properties
            .values()
            .chain(instance.attributes.values())
            .any(names_an_instance_by_id)
    };
    if !read.iter().any(|index| has_ref(&studio.instances[*index]))
        && !read_of_files
            .iter()
            .any(|index| has_ref(&files.instances[*index]))
    {
        return false;
    }
    let by_id = |document: &'_ SettingsBytecode| {
        let ids = document.instances.iter().enumerate();
        ids.map(|(index, instance)| (instance.settings_id.clone(), index))
            .collect::<HashMap<_, _>>()
    };
    let names = |instance: &SettingsBytecodeInstance,
                 ids: &HashMap<String, usize>,
                 taken: &dyn Fn(usize) -> bool| {
        let mut found = false;
        let values = instance.properties.values();
        for value in values.chain(instance.attributes.values()) {
            for_each_reference(value, &mut |reference| {
                let id = reference.get("settingsId").and_then(Value::as_str);
                found |= id.and_then(|id| ids.get(id)).is_some_and(|at| taken(*at));
            });
        }
        found
    };
    let (studio_ids, files_ids) = rayon::join(|| by_id(studio), || by_id(files));
    let of_studio = |index: usize| taken[index].is_some();
    let of_files = |index: usize| studio_of(index).is_some_and(|studio| taken[studio].is_some());
    read.iter()
        .any(|index| names(&studio.instances[*index], &studio_ids, &of_studio))
        || read_of_files
            .iter()
            .any(|index| names(&files.instances[*index], &files_ids, &of_files))
}

fn precompute_moved_run(
    told: Option<&Told>,
    structures: Option<&(SettingsBytecode, SettingsBytecode)>,
    as_many: bool,
) -> Option<Option<Moved>> {
    if told.is_some() || as_many {
        return Some(None);
    }
    let Some((files, studio)) = structures else {
        return Some(None);
    };
    let moved = Moved::between_copies(&studio.instances, &files.instances).flatten()?;
    Some(Some(moved))
}

fn moved_for_placed(
    told: Option<&Told>,
    precomputed: Option<&Moved>,
    as_many: bool,
    desired_bytes: &[u8],
    studio: &[SettingsBytecodeInstance],
) -> Option<Option<Moved>> {
    if let Some(told) = told {
        return Some(Some(told.moved.clone()));
    }
    if let Some(moved) = precomputed {
        return Some(Some(moved.clone()));
    }
    if as_many {
        return Some(None);
    }
    let moved = crate::settings::bytecode::property_edit::decode_for_row_chunks(desired_bytes)
        .ok()
        .and_then(|(files, _)| Moved::between_copies(studio, &files.instances))
        .flatten()?;
    Some(Some(moved))
}

enum PlacedFiles {
    Whole(SettingsBytecode, Vec<[u8; 16]>, Vec<bool>),
    Rows(Box<crate::settings::bytecode::property_edit::StoreRows>),
}

fn moved_file_reads(
    files: &PlacedFiles,
    moved: Option<&Moved>,
    studio_count: usize,
    read: &mut Vec<usize>,
    studio_of: impl Fn(usize) -> Option<usize>,
) -> Option<Vec<usize>> {
    let (PlacedFiles::Rows(files), Some(_)) = (files, moved) else {
        return None;
    };
    let count = files.instances.len();
    let mut of_studio = vec![false; studio_count];
    for index in read.iter() {
        of_studio[*index] = true;
    }
    let wanted = (0..count)
        .map(|index| studio_of(index).is_none_or(|studio| of_studio[studio]))
        .collect::<Vec<_>>();
    let of_files = instances_read(
        &files.instances,
        (&wanted, &vec![false; count]),
        (true, true),
    );
    let known = read.len();
    for studio in of_files.iter().filter_map(|index| studio_of(*index)) {
        if !std::mem::replace(&mut of_studio[studio], true) {
            read.push(studio);
        }
    }
    if read.len() != known {
        read.sort_unstable();
    }
    Some(of_files)
}

fn same_placed_order(
    files_instances: &[SettingsBytecodeInstance],
    skeleton: &[SettingsBytecodeInstance],
    files_digests_len: usize,
    observed_digests_len: usize,
    moved: Option<&Moved>,
) -> bool {
    let count = files_instances.len();
    let studio_count = skeleton.len();
    files_digests_len == count
        && observed_digests_len == studio_count
        && match moved.map(Moved::run) {
            Some(Some((run, _))) => run.len() == count.abs_diff(studio_count),
            Some(None) => true,
            None => {
                studio_count == count
                    && files_instances.iter().zip(skeleton).all(|(files, studio)| {
                        files.name == studio.name
                            && files.class_name == studio.class_name
                            && files.parent_index == studio.parent_index
                    })
            }
        }
}

fn placed_file_parts(files: &PlacedFiles) -> (&[SettingsBytecodeInstance], &[[u8; 16]], Vec<bool>) {
    match files {
        PlacedFiles::Whole(current, digests, named) => (&current.instances, digests, named.clone()),
        PlacedFiles::Rows(rows) => {
            let mut named = vec![false; rows.instances.len()];
            for index in &rows.named {
                if let Some(named) = named.get_mut(*index) {
                    *named = true;
                }
            }
            (&rows.instances, &rows.digests, named)
        }
    }
}

fn load_placed_files_whole(desired_bytes: &[u8]) -> Result<Option<PlacedFiles>> {
    let mut current = crate::settings::bytecode::decode_settings_bytecode_holding(desired_bytes)?;
    let digests = crate::settings::bytecode::whole_instance_digests(&current)
        .into_iter()
        .map(|(digest, _)| digest)
        .collect();
    let named = current
        .instances
        .par_iter()
        .map(|instance| {
            instance
                .properties
                .values()
                .chain(instance.attributes.values())
                .any(crate::settings::bytecode::property_edit::names_an_instance_by_id)
        })
        .collect::<Vec<_>>();
    crate::settings::equivalence::stabilize_settings_reference_ids(&mut current);
    canonicalize_settings_property_names(&mut current)?;
    Ok(Some(PlacedFiles::Whole(current, digests, named)))
}

/// `changed_instances_alone` for copies whose instances stand at the same
/// places, one run apart, or as `told` pairs them. `structures` are the
/// instances of the files' copy and of Studio's without their values, where
/// they were read before (`structures_of`).
fn changed_instances_placed(
    desired: Option<&SnapshotEntry>,
    observed: Option<&SnapshotEntry>,
    (files_too, imports_heavy, viewport_first): (bool, bool, bool),
    told: Option<Told>,
    structures: Option<(SettingsBytecode, SettingsBytecode)>,
) -> Result<ChangedInstances> {
    use crate::settings::bytecode::blocks::instance_count;
    use crate::settings::bytecode::property_edit::{
        decode_rows, whole_row_digests, whole_row_digests_of_both,
    };
    use crate::settings::equivalence::{
        align_settings_ids_beside_run, align_settings_ids_by_place,
        inherit_workspace_viewport_reference, stabilize_settings_reference_ids, take_settings_ids,
    };

    let (Some(SnapshotEntry::File(desired_bytes)), Some(SnapshotEntry::File(observed_bytes))) =
        (desired, observed)
    else {
        return Ok(ChangedInstances::Whole(None));
    };
    // A store Studio holds nearly empty is replaced, not compared.
    if !compared_by_instances(desired_bytes, observed_bytes) {
        return Ok(ChangedInstances::Whole(None));
    }
    // Copies that hold as many instances are compared place by place.
    // Where they do not, Studio's instances are digested as they stand among
    // the files', if one run of instances is all that one holds more.
    let as_many = match (
        instance_count(desired_bytes),
        instance_count(observed_bytes),
    ) {
        (Some(files), Some(studio)) => files == studio,
        _ => true,
    };
    // The digests place the parents of Studio's instances among the files';
    // its document holds them where Studio has them.
    let Some(precomputed_moved) = precompute_moved_run(told.as_ref(), structures.as_ref(), as_many)
    else {
        return Ok(ChangedInstances::Apart(None));
    };
    let own_parents = std::sync::OnceLock::new();
    let stand = |studio: &[SettingsBytecodeInstance]| {
        let moved = moved_for_placed(
            told.as_ref(),
            precomputed_moved.as_ref(),
            as_many,
            desired_bytes,
            studio,
        )?;
        if moved.is_some() {
            let parents = studio.iter().map(|instance| instance.parent_index);
            let _ = own_parents.set(parents.collect::<Vec<_>>());
        }
        Some((None, moved))
    };
    // Copies whose structures stand apart are compared whole, and of those
    // the files' document is all that is read here.
    if !files_too
        && told.is_none()
        && let Some((files, studio)) = &structures
        && stand_apart(&files.instances, &studio.instances)
    {
        let mut current =
            crate::settings::bytecode::decode_settings_bytecode_holding(desired_bytes)?;
        stabilize_settings_reference_ids(&mut current);
        canonicalize_settings_property_names(&mut current)?;
        return Ok(ChangedInstances::Apart(Some(current)));
    }
    let (files_structure, studio_structure) = structures
        .map(|(files, studio)| (files.instances, studio.instances))
        .unzip();
    let (observed_rows, files) = if files_too {
        let (files, observed_rows) = if as_many && told.is_none() {
            whole_row_digests_of_both(
                desired_bytes,
                observed_bytes,
                files_structure.zip(studio_structure),
            )
        } else {
            rayon::join(
                || whole_row_digests(desired_bytes, files_structure, |_| Some((None, None))),
                || whole_row_digests(observed_bytes, studio_structure, stand),
            )
        };
        (
            observed_rows,
            Ok(files.ok().flatten().map(Box::new).map(PlacedFiles::Rows)),
        )
    } else {
        rayon::join(
            || whole_row_digests(observed_bytes, studio_structure, stand),
            || load_placed_files_whole(desired_bytes),
        )
    };
    let Some(files) = files? else {
        return Ok(ChangedInstances::Whole(None));
    };
    // A store the digests cannot read is the whole decode's to refuse.
    let Some(observed_rows) = observed_rows.ok().flatten() else {
        return Ok(ChangedInstances::Whole(match files {
            PlacedFiles::Whole(current, ..) => Some(current),
            PlacedFiles::Rows(_) => None,
        }));
    };
    let mut skeleton = observed_rows.instances;
    if let (Some(_), Some(parents)) = (&observed_rows.moved, own_parents.get()) {
        for (instance, parent) in skeleton.iter_mut().zip(parents) {
            instance.parent_index = *parent;
        }
    }
    let (files_instances, files_digests, files_named) = placed_file_parts(&files);
    let count = files_instances.len();
    let studio_count = skeleton.len();
    let moved = observed_rows.moved;
    let same_places = same_placed_order(
        files_instances,
        &skeleton,
        files_digests.len(),
        observed_rows.digests.len(),
        moved.as_ref(),
    );
    let hand_over = |files: PlacedFiles| {
        Ok(ChangedInstances::Whole(match files {
            PlacedFiles::Whole(current, ..) => Some(current),
            PlacedFiles::Rows(_) => None,
        }))
    };
    let run = moved.as_ref().and_then(Moved::run);
    if !same_places || run.is_some_and(|run| !run_is_told(run, files_instances, &skeleton)) {
        return Ok(ChangedInstances::Apart(match files {
            PlacedFiles::Whole(current, ..) => Some(current),
            PlacedFiles::Rows(_) => None,
        }));
    }
    let moved = moved.as_ref();
    let files_of = |studio: usize| moved.map_or(Some(studio), |moved| moved.in_state(studio));
    let studio_of = |files: usize| moved.map_or(Some(files), |moved| moved.in_store(files));
    let mut differs = (0..studio_count)
        .map(|index| {
            files_of(index).is_none_or(|files| files_digests[files] != observed_rows.digests[index])
        })
        .collect::<Vec<_>>();
    // Read whatever they hold: the instances that name another by its id.
    let kept = (0..studio_count)
        .map(|index| files_of(index).is_some_and(|files| files_named[files]))
        .collect::<Vec<_>>();
    let mut taken = None;
    if let Some(by_order) = told.as_ref().map(|told| &told.by_order)
        && !by_order.is_empty()
    {
        taken = taken_by_order(
            by_order,
            (&skeleton, files_instances),
            &differs,
            (&files_of, &studio_of),
        );
        if taken.is_none() {
            let ordered_diff = ordered_differing_pairs(by_order, &skeleton, &differs, &files_of);
            if !ordered_diff.is_empty() && ordered_diff.len() <= MAX_CHANGED_INSTANCES {
                let copies = (desired_bytes.as_slice(), observed_bytes.as_slice());
                let mut checked = differs.clone();
                let unlike = told_apart(
                    copies,
                    &ordered_diff,
                    (&mut checked, Some(&asks_more)),
                    moved,
                )?;
                if unlike == 0 {
                    for (_, index) in &ordered_diff {
                        differs[*index] = false;
                    }
                    taken = taken_by_order(
                        by_order,
                        (&skeleton, files_instances),
                        &differs,
                        (&files_of, &studio_of),
                    );
                }
                differs = checked;
            }
        }
        if taken.is_none() {
            #[cfg(test)]
            BY_ORDER[0]
                .lock()
                .unwrap()
                .push(copies_key(desired_bytes, observed_bytes));
            return Ok(ChangedInstances::Apart(match files {
                PlacedFiles::Whole(current, ..) => Some(current),
                PlacedFiles::Rows(_) => None,
            }));
        }
    }
    let beside_run = told.is_none() && moved.and_then(Moved::run).is_some();
    let no_kept;
    let kept_for_read = if told.is_some() {
        no_kept = vec![false; studio_count];
        &no_kept
    } else {
        &kept
    };
    let mut read = instances_read(&skeleton, (&differs, kept_for_read), (files_too, files_too));
    if read.len() > MAX_CHANGED_INSTANCES {
        // The rows that only write the same values another way are not read.
        let mut names = kept.clone();
        for index in &observed_rows.named {
            if let Some(names) = names.get_mut(*index) {
                *names = true;
            }
        }
        let differing = (0..studio_count)
            .filter(|&index| differs[index] && !names[index])
            .filter_map(|index| Some((files_of(index)?, index)))
            .collect::<Vec<_>>();
        // Twins, which an alignment beside a run pairs by their places, are
        // read where they hold what the matching weighs otherwise.
        let twins = beside_run.then(|| twins_of_both((&skeleton, files_instances), files_of));
        let copies = (desired_bytes.as_slice(), observed_bytes.as_slice());
        let twin_apart =
            |row: usize, files: &SettingsBytecodeInstance, studio: &SettingsBytecodeInstance| {
                twins.as_ref().is_some_and(|twins| twins[row])
                    && !crate::settings::equivalence::holds_exactly(files, studio)
            };
        let unlike = told_apart(copies, &differing, (&mut differs, Some(&twin_apart)), moved)?;
        if unlike > MAX_CHANGED_INSTANCES && imports_heavy {
            // Neither copy is whole beside the ones the import reads, which
            // start from the files' instances as their digests left them.
            let files = match files {
                PlacedFiles::Rows(rows) => Some(rows.instances),
                PlacedFiles::Whole(..) => None,
            };
            let why = "most of its instances differ";
            return imported_anew(copies, (skeleton, files), why);
        }
        read = instances_read(&skeleton, (&differs, &kept), (files_too, files_too));
    }
    let read_of_files = moved_file_reads(&files, moved, studio_count, &mut read, studio_of);
    if read.len() > MAX_CHANGED_INSTANCES || read.len() == studio_count {
        return hand_over(files);
    }
    let Ok((rows, _)) = decode_rows(observed_bytes, &read) else {
        return hand_over(files);
    };
    let mut current = match files {
        PlacedFiles::Whole(current, ..) => current,
        PlacedFiles::Rows(files) => {
            let read = read_of_files.as_deref().unwrap_or(&read);
            let Ok((rows, _)) = decode_rows(desired_bytes, read) else {
                return Ok(ChangedInstances::Whole(None));
            };
            sparse_document(files.instances, read, rows, SETTINGS_BINARY_VERSION, false)?
        }
    };
    let mut previous = sparse_document(skeleton, &read, rows, current.version, false)?;
    let hand_over =
        |current: SettingsBytecode| Ok(ChangedInstances::Whole((!files_too).then_some(current)));
    if settings_documents_positionally_equivalent(&current, &previous) {
        return Ok(ChangedInstances::None);
    }
    let aligned = match (told, moved.and_then(Moved::run)) {
        (Some(told), _) => {
            take_settings_ids(&mut previous, told.ids);
            true
        }
        (None, None) => align_settings_ids_by_place(&current, &mut previous),
        (None, Some((run, of_files))) => {
            align_settings_ids_beside_run(&current, &mut previous, run, !of_files)
        }
    };
    if let Some(taken) = &taken {
        let props_differ_ignoring_uid = |a: &Map<String, Value>, b: &Map<String, Value>| {
            a.iter()
                .any(|(k, v)| k != "UniqueId" && b.get(k) != Some(v))
                || b.iter()
                    .any(|(k, v)| k != "UniqueId" && a.get(k) != Some(v))
        };
        let mut studio_check = Vec::new();
        let mut files_check = Vec::new();
        for &studio_idx in &read {
            match files_of(studio_idx) {
                Some(files_idx) => {
                    let p = &previous.instances[studio_idx];
                    let c = &current.instances[files_idx];
                    if differs[studio_idx]
                        || p.attributes != c.attributes
                        || props_differ_ignoring_uid(&p.properties, &c.properties)
                    {
                        studio_check.push(studio_idx);
                        files_check.push(files_idx);
                    }
                }
                None => studio_check.push(studio_idx),
            }
        }
        for files_idx in 0..count {
            if studio_of(files_idx).is_none() {
                files_check.push(files_idx);
            }
        }
        let named = names_one_taken_by_order(
            taken,
            (&previous, &current),
            (&studio_check, &files_check),
            &studio_of,
        );
        #[cfg(test)]
        BY_ORDER[usize::from(!named)]
            .lock()
            .unwrap()
            .push(copies_key(desired_bytes, observed_bytes));
        if named {
            return Ok(ChangedInstances::Apart((!files_too).then_some(current)));
        }
    }
    if !aligned {
        return hand_over(current);
    }
    #[cfg(test)]
    if beside_run {
        let key = copies_key(desired_bytes, observed_bytes);
        ALIGNED_BESIDE_RUN.lock().unwrap().push(key);
        if let (Ok(files), Ok(studio)) = (settings_document(desired), settings_document(observed)) {
            crate::settings::equivalence::paired_as_the_whole_matching_pairs(
                &files, studio, &current, &previous,
            );
        }
    }
    let reusable = previous
        .instances
        .iter()
        .enumerate()
        .any(|(index, instance)| {
            instance.parent_index.is_some()
                && crate::settings::held::stands_unchanged(&instance.properties)
                && !is_protected_engine_container(&previous, index)
        });
    if !reusable || service_has_only_native_containers(&previous) {
        return hand_over(current);
    }
    if viewport_first {
        inherit_workspace_viewport_reference(&mut current, &previous);
    }
    if settings_documents_equivalent(&current, &previous) {
        return Ok(ChangedInstances::None);
    }
    if !viewport_first {
        inherit_workspace_viewport_reference(&mut current, &previous);
    }
    // A delta heavy enough to replace the service is one import of the
    // store, as `promote_heavy_deltas_to_replacement` makes it; where the
    // push imports none, the whole documents send it.
    if delta_weight(&current, &previous).heavy() {
        if !imports_heavy {
            return hand_over(current);
        }
        drop((current, previous));
        let Some(studio) = whole_row_digests(observed_bytes, None, |_| Some((None, None)))
            .ok()
            .flatten()
        else {
            return Ok(ChangedInstances::Whole(None));
        };
        return imported_anew(
            (desired_bytes, observed_bytes),
            (studio.instances, None),
            "it changes more engine-set fields than a push sets one by one",
        );
    }
    Ok(ChangedInstances::Prepared(Box::new(
        PreparedEditorSettingsChange { previous, current },
    )))
}

/// The two copies of a large store of which Studio holds little: Studio's
/// whole, and the files' with only the instances a push reads beside the
/// import that carries every other one from the store file to Studio. Those
/// are the roots, the instances Studio's can be matched with (by an id, a
/// UniqueId, or a name and class), the engine's containers, the cameras and
/// the scripts, with the instances on their paths and the namesakes of all
/// of them, and the models. Every other instance stands for its row of the store file
/// (`held::stand_unchanged`) with its UniqueId alone, until
/// `equivalence::read_unread_instances` or `read_instances` reads it. `None`
/// where the whole documents are prepared.
fn replaced_store_alone(
    desired: Option<&SnapshotEntry>,
    observed: Option<&SnapshotEntry>,
) -> Result<Option<(SettingsBytecode, SettingsBytecode)>> {
    let Some(SnapshotEntry::File(desired_bytes)) = desired else {
        return Ok(None);
    };
    let observed_bytes = match observed {
        Some(SnapshotEntry::File(bytes)) => store_payload_len(bytes),
        None => 0,
        Some(_) => return Ok(None),
    };
    if desired_bytes.len() < CHANGED_INSTANCES_MIN_BYTES
        || observed_bytes.saturating_mul(4) >= store_payload_len(desired_bytes)
    {
        return Ok(None);
    }
    replaced_store_beside(desired_bytes, settings_document(observed)?, None)
}

/// `replaced_store_alone` for the files' store beside what Studio holds, or
/// keeps, of its own. `files` are the instances of a v12 store file, each
/// with its UniqueId alone, where they were read before.
fn replaced_store_beside(
    desired_bytes: &[u8],
    previous: SettingsBytecode,
    files: Option<Vec<SettingsBytecodeInstance>>,
) -> Result<Option<(SettingsBytecode, SettingsBytecode)>> {
    use crate::settings::bytecode::property_edit::{decode_for_row_chunks, retained_row_columns};
    use crate::settings::equivalence::stabilize_settings_reference_ids;

    // Every instance with its UniqueId alone, which says where Studio's
    // stand among them. A store this reader refuses is the whole decode's to
    // refuse. The files' instances give their UniqueIds as it reads them
    // where none is a held payload or stands for a pool entry.
    let as_read = |instances: &[SettingsBytecodeInstance]| {
        use crate::settings::bytecode::blocks::holds_marker;
        use crate::settings::held::holds_a_handle;
        let plain = |value: &serde_json::Value| !holds_marker(value) && !holds_a_handle(value);
        (instances.iter()).all(|instance| instance.properties.values().all(plain))
    };
    let unique_ids = previous
        .instances
        .iter()
        .filter_map(|instance| instance.properties.get("UniqueId"))
        .collect::<Vec<_>>();
    let read = match files.filter(|instances| as_read(instances)) {
        Some(instances) => retained_row_columns(desired_bytes).ok().map(|columns| {
            let version = SETTINGS_BINARY_VERSION;
            (SettingsBytecode { version, instances }, columns)
        }),
        None => decode_for_row_chunks(desired_bytes)
            .ok()
            .and_then(|(mut structure, columns)| {
                if unique_ids.is_empty() {
                    return Some((structure, columns));
                }
                let unique = |name: &str| name == "UniqueId";
                let projected =
                    columns.project_properties(&mut structure, unique, |_, _, value| {
                        unique_ids.contains(&&value).then_some(value)
                    });
                projected.ok().map(|()| (structure, columns))
            }),
    };
    let Some((mut current, columns)) = read else {
        return Ok(None);
    };
    let skeleton = &current.instances;
    let count = skeleton.len();
    // The identities of a store this much smaller are matched with the
    // instances of the files that share an id or a name and class with one
    // of them, or its UniqueId.
    if previous.instances.len() >= count / 4 {
        return Ok(None);
    }
    let chosen = crate::app::profile::span("store instances an import reads");
    let ids = previous
        .instances
        .iter()
        .map(|instance| instance.settings_id.as_str())
        .collect::<HashSet<_>>();
    let named = previous
        .instances
        .iter()
        .map(|instance| (instance.name.as_str(), instance.class_name.as_str()))
        .collect::<HashSet<_>>();
    let mut match_read = vec![false; count];
    let mut script_read = vec![false; count];
    for (index, instance) in skeleton.iter().enumerate() {
        let Some(parent) = instance.parent_index else {
            match_read[index] = true;
            continue;
        };
        if ids.contains(instance.settings_id.as_str())
            || named.contains(&(instance.name.as_str(), instance.class_name.as_str()))
            || instance
                .properties
                .get("UniqueId")
                .is_some_and(|unique_id| unique_ids.contains(&unique_id))
            || instance.class_name == "Camera"
            || skeleton.get(parent).is_some_and(|parent| {
                parent.parent_index.is_none()
                    && crate::roblox::services::is_engine_managed_container(
                        &parent.class_name,
                        &instance.class_name,
                    )
            })
        {
            match_read[index] = true;
        }
        if crate::editor::sync::is_lua_source_class(&instance.class_name) {
            script_read[index] = true;
        }
    }
    let mark_ancestors = |flags: &mut [bool]| {
        for index in 0..count {
            if !flags[index] {
                continue;
            }
            let mut parent = skeleton[index].parent_index;
            let mut steps = 0;
            while let Some(at) = parent.filter(|at| *at < count && !flags[*at]) {
                flags[at] = true;
                parent = skeleton[at].parent_index;
                steps += 1;
                if steps > count {
                    break;
                }
            }
        }
    };
    mark_ancestors(&mut match_read);
    mark_ancestors(&mut script_read);
    let namesakes = (0..count)
        .filter(|&index| match_read[index])
        .map(|index| (skeleton[index].parent_index, skeleton[index].name.as_str()))
        .collect::<HashSet<_>>();
    // The import returns the rows for all post-import fields, including pivots.
    let mut wanted = vec![false; count];
    let mut wanted_count = 0usize;
    for index in 0..count {
        if script_read[index]
            || namesakes.contains(&(skeleton[index].parent_index, skeleton[index].name.as_str()))
        {
            wanted[index] = true;
            wanted_count += 1;
        }
    }
    drop(namesakes);
    if wanted_count == count {
        return Ok(None);
    }
    drop(chosen);
    if columns.materialize_selected(&mut current, &wanted).is_err() {
        return Ok(None);
    }
    let _span = crate::app::profile::span("store instances settled for import");
    for (instance, wanted) in current.instances.iter_mut().zip(wanted) {
        if !wanted {
            crate::settings::held::stand_unchanged(&mut instance.properties);
        }
    }
    stabilize_settings_reference_ids(&mut current);
    canonicalize_settings_property_names(&mut current)?;
    Ok(Some((current, previous)))
}

/// Reads the instances the files' copy left in its store file where one of
/// them shares its id with an instance of Studio's copy: the two are
/// compared, and an instance that stands for its row compares equal to
/// anything.
fn read_where_paired(
    current: &mut SettingsBytecode,
    previous: &SettingsBytecode,
    store: Option<&SnapshotEntry>,
) -> Result<()> {
    let unread = current
        .instances
        .iter()
        .filter(|instance| crate::settings::held::stands_unchanged(&instance.properties))
        .map(|instance| instance.settings_id.as_str())
        .collect::<HashSet<_>>();
    let paired = !unread.is_empty()
        && previous
            .instances
            .iter()
            .any(|instance| unread.contains(instance.settings_id.as_str()));
    drop(unread);
    if paired && let Some(SnapshotEntry::File(bytes)) = store {
        crate::settings::equivalence::read_unread_instances(current, bytes)?;
    }
    Ok(())
}

/// The change of a store the files hold edited since Live Sync pushed it
/// last, read by the instances its two copies hold another way
/// (`rows_placed_apart`) and those a request names them beside
/// (`instances_read`). The copies share their ids, and each instance read is
/// the one `editor_settings_document` gives. `None` where the whole documents
/// are prepared: for more than `MAX_CHANGED_INSTANCES`, and for what this
/// reading refuses, which is the whole decode's to refuse.
pub(crate) fn edited_store_alone(
    current: Option<&SnapshotEntry>,
    previous: Option<&SnapshotEntry>,
) -> Option<PreparedEditorSettingsChange> {
    let (Some(SnapshotEntry::File(current)), Some(SnapshotEntry::File(previous))) =
        (current, previous)
    else {
        return None;
    };
    if !compared_by_instances(current, previous) {
        return None;
    }
    let ([(files, files_apart), (synced, synced_apart)], [in_synced, in_files]) =
        crate::project::version_control::rows_placed_apart(current, previous).ok()??;
    let read_with = |structure: &SettingsBytecode, rows: Vec<usize>| {
        let mut wanted = vec![false; structure.instances.len()];
        for row in rows {
            wanted[row] = true;
        }
        instances_read(&structure.instances, (&wanted, &[]), (true, true))
    };
    let (files_read, synced_read) = if Arc::ptr_eq(&files, &synced) {
        let read = read_with(
            &files,
            files_apart.into_iter().chain(synced_apart).collect(),
        );
        (read.clone(), read)
    } else {
        let mut synced_read = read_with(&synced, synced_apart);
        let of_files = (synced_read.iter()).filter_map(|row| in_files[*row]);
        let files_read = read_with(&files, files_apart.into_iter().chain(of_files).collect());
        synced_read.extend(files_read.iter().filter_map(|row| in_synced[*row]));
        synced_read.sort_unstable();
        synced_read.dedup();
        (files_read, synced_read)
    };
    if files_read.len().max(synced_read.len()) > MAX_CHANGED_INSTANCES {
        return None;
    }
    let document = |store: &[u8], structure: Arc<SettingsBytecode>, read: &[usize]| {
        let rows = decode_rows_with_structure(store, &structure.instances, read)?;
        let instances = structure.bare().instances;
        sparse_document(instances, read, rows, SETTINGS_BINARY_VERSION, true)
    };
    let (current, previous) = rayon::join(
        || document(current, files, &files_read),
        || document(previous, synced, &synced_read),
    );
    let (mut current, previous) = (current.ok()?, previous.ok()?);
    crate::settings::equivalence::inherit_workspace_viewport_reference(&mut current, &previous);
    Some(PreparedEditorSettingsChange { previous, current })
}

fn replaced_store_for_diff(
    (_path, left, right): (&Path, Option<&SnapshotEntry>, Option<&SnapshotEntry>),
    prepared: Option<&mut Option<PreparedEditorSettingsChange>>,
) -> Result<Option<bool>> {
    let Some((mut current, mut previous)) = replaced_store_alone(left, right)? else {
        return Ok(None);
    };
    if !align_settings_ids_to_reference(&current, &mut previous) {
        return Ok(None);
    }
    read_where_paired(&mut current, &previous, left)?;
    if settings_documents_equivalent(&current, &previous) {
        return Ok(Some(true));
    }
    if let Some(prepared) = prepared {
        crate::settings::equivalence::inherit_workspace_viewport_reference(&mut current, &previous);
        align_equivalent_values(&current, &mut previous);
        *prepared = Some(PreparedEditorSettingsChange { previous, current });
    }
    Ok(Some(false))
}

/// Whether two copies of a store are equivalent, by the instances that
/// differ (`changed_instances_alone`), with the change where they are not
/// and `prepared` takes one. `None` where the whole documents have to say
/// (`snapshot_entry_equivalent`).
pub(super) fn store_copies_by_changed(
    (path, left, right): (&Path, Option<&SnapshotEntry>, Option<&SnapshotEntry>),
    prepared: Option<&mut Option<PreparedEditorSettingsChange>>,
) -> Result<Option<bool>> {
    Ok(
        match changed_instances_alone(path, left, right, true, false, false)? {
            ChangedInstances::None => Some(true),
            ChangedInstances::Prepared(mut change) => {
                if let Some(prepared) = prepared {
                    align_equivalent_values(&change.current, &mut change.previous);
                    *prepared = Some(*change);
                }
                Some(false)
            }
            ChangedInstances::Whole(None) => {
                return replaced_store_for_diff((path, left, right), prepared);
            }
            _ => None,
        },
    )
}

/// The paths at which two snapshots differ, with the change of each store
/// where `prepared` takes them. With `by_changed` a store is compared by
/// the instances that differ where that says as much as its whole documents.
pub(crate) fn snapshot_differences_prepared(
    left: &ProjectSnapshot,
    right: &ProjectSnapshot,
    mut prepared: Option<&mut HashMap<PathBuf, PreparedEditorSettingsChange>>,
    by_changed: bool,
) -> Result<HashSet<PathBuf>> {
    let prepare = prepared.is_some();
    let unlike = left.unlike(right).collect::<Vec<_>>();
    let compared = unlike
        .into_par_iter()
        .map(|path| {
            let mut settings = None;
            let (ours, theirs) = (left.entries.get(path), right.entries.get(path));
            let is_store = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(is_service_settings_file_name);
            let told = if by_changed && is_store {
                store_copies_by_changed((path, ours, theirs), prepare.then_some(&mut settings))?
            } else if !by_changed && prepare && is_store {
                replaced_store_for_diff((path, ours, theirs), Some(&mut settings))?
            } else {
                None
            };
            let equivalent = match told {
                Some(equivalent) => equivalent,
                None => {
                    snapshot_entry_equivalent(path, ours, theirs, prepare.then_some(&mut settings))?
                }
            };
            Ok((!equivalent).then(|| (path.clone(), settings)))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut differences = HashSet::new();
    for (path, settings) in compared.into_iter().flatten() {
        if let Some(prepared) = prepared.as_mut()
            && let Some(settings) = settings
        {
            prepared.insert(path.clone(), settings);
        }
        differences.insert(path);
    }
    Ok(differences)
}

// Copy immutable source bytes into the private push stage. Complete removals
// and directory creation first, then write independent files concurrently.
// Linked paths retain the ordered copy path because they can alias one another.
pub(crate) fn stage_snapshot_paths(
    root: &Path,
    paths: &HashSet<PathBuf>,
    snapshot: &ProjectSnapshot,
) -> Result<()> {
    if snapshot
        .entries
        .values()
        .any(|entry| matches!(entry, SnapshotEntry::Symlink { .. }))
    {
        return apply_snapshot_paths(root, paths, snapshot);
    }
    let mut ordered = paths
        .iter()
        .filter(|path| !derived_project_path(path))
        .collect::<Vec<_>>();
    ordered.sort();
    let mut files = Vec::new();
    let mut directories = BTreeSet::new();
    for relative in ordered {
        let path = root.join(relative);
        match snapshot.entries.get(relative) {
            Some(SnapshotEntry::File(bytes)) => {
                remove_path(&path)?;
                if let Some(parent) = path.parent() {
                    directories.insert(parent.to_path_buf());
                }
                files.push((path, bytes));
            }
            Some(SnapshotEntry::Directory) => {
                directories.insert(path);
            }
            None => remove_path(&path)?,
            Some(SnapshotEntry::Symlink { .. }) => unreachable!(),
        }
    }
    for directory in directories {
        make_folder(&directory)?;
    }
    files
        .par_iter()
        .try_for_each(|(path, bytes)| reach(path, |at| fs::write(at, bytes)))
}

/// Every engine-set mesh or surface field that a push changes on an instance
/// Studio holds costs a native engine call that waits on a Studio frame. Past
/// this count the same end state is reached faster by replacing the service's
/// authored contents through one native import, at the cost of fresh engine
/// identities for its instances, and of the user's undo steps on them. New
/// instances do not count: they are imported beside what stays. Nor do changed
/// values the plugin can set itself: they are cheap, and some of them are
/// engine-recomputed fields that compare unequal after every import.
const HEAVY_DELTA_NATIVE_WRITES: usize = 64;

// A replacement grows with the service: its serialize, import and reference
// scan touch every instance, so a few dozen writes in a huge service stay
// incremental unless they are at least this share of it.
const HEAVY_DELTA_SERVICE_RATIO: usize = 100;

#[derive(Debug, Default, PartialEq, Eq)]
struct DeltaWeight {
    native_writes: usize,
    /// Engine-set fields the replacement itself must write afterwards, because
    /// Studio's reader does not take them from the payload.
    replacement_writes: usize,
    service_instances: usize,
    fields: BTreeMap<String, usize>,
}

impl DeltaWeight {
    fn heavy(&self) -> bool {
        self.native_writes >= HEAVY_DELTA_NATIVE_WRITES
            && self.native_writes > self.replacement_writes
            && self.native_writes * HEAVY_DELTA_SERVICE_RATIO >= self.service_instances
    }
}

/// Returns the services it promoted.
/// Every instance of a replaced service is a new object, so references from
/// other services into it must be written again, as after any recreation.
pub(crate) fn extend_replaced_service_references(
    (desired, observed): (&ProjectSnapshot, &ProjectSnapshot),
    prepared: &mut HashMap<PathBuf, PreparedEditorSettingsChange>,
    promoted: &HashSet<String>,
    plan: &mut ReconcilePushPlan,
) -> Result<()> {
    if promoted.is_empty() {
        return Ok(());
    }
    plan.replaced_services.clone_from(promoted);
    for (path, change) in &*prepared {
        if promoted.contains(&settings_service_name(
            path,
            &change.current,
            &change.previous,
        )?) {
            plan.recreated_settings_ids.extend(
                change
                    .current
                    .instances
                    .iter()
                    .filter(|instance| instance.parent_index.is_some())
                    .map(|instance| instance.settings_id.clone()),
            );
        }
    }
    append_recreated_reference_pushes(desired, prepared, plan)?;
    for path in &plan.unread_referrers {
        if let Some(change) = prepared.get_mut(path) {
            let copies = (desired.entries.get(path), observed.entries.get(path));
            super::unlike_rows::read_the_rest(change, copies)?;
        }
    }
    plan.changed_paths.sort();
    plan.changed_paths.dedup();
    plan.target_settings_ids.sort();
    plan.target_settings_ids.dedup();
    Ok(())
}

pub(crate) fn promote_heavy_deltas_to_replacement(
    context: &BoundContext,
    desired: &ProjectSnapshot,
    observed: &ProjectSnapshot,
    differences: &mut HashSet<PathBuf>,
    prepared: &mut HashMap<PathBuf, PreparedEditorSettingsChange>,
) -> Result<HashSet<String>> {
    let mut promoted = HashSet::new();
    let mut eligible = None;
    for (path, change) in prepared.iter_mut() {
        if change.current.instances.is_empty()
            || service_has_only_native_containers(&change.previous)
        {
            continue;
        }
        let weight = delta_weight(&change.current, &change.previous);
        if !weight.heavy() {
            continue;
        }
        let allowed = match eligible {
            Some(allowed) => allowed,
            None => {
                let allowed = native_replacement_eligible(context)?;
                eligible = Some(allowed);
                allowed
            }
        };
        if !allowed {
            break;
        }
        // Package roots at the top of a service are matched by name during the
        // import, which two same-named roots defeat; the incremental path never
        // touches roots it does not change.
        if same_named_roots_share_a_package(&change.current)
            || same_named_roots_share_a_package(&change.previous)
        {
            continue;
        }
        // The retained document keeps the active camera's authored ancestors;
        // when those survive, the bootstrap rule would not fire and the planner
        // would run its incremental pass against a truncated previous document.
        let retained = retained_settings_document(&change.previous);
        if !service_has_only_native_containers(&retained) {
            drop_settings_document(retained);
            continue;
        }
        let service = settings_service_name(path, &change.current, &change.previous)?;
        log_global(
            3,
            format_args!(
                "[renium] push replaces {service} natively: {} engine-set fields are too many to change one at a time ({})",
                weight.native_writes,
                weight
                    .fields
                    .iter()
                    .map(|(field, count)| format!("{field} {count}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        );
        drop_settings_document(std::mem::replace(&mut change.previous, retained));
        crate::settings::equivalence::inherit_workspace_viewport_reference(
            &mut change.current,
            &change.previous,
        );
        promoted.insert(service);
    }
    if promoted.is_empty() {
        return Ok(promoted);
    }
    // Unchanged script files accompany a native replacement so their external
    // Source markers resolve, as in a full replacement push.
    let root = Path::new(&context.root);
    let source = Path::new(&context.source)
        .strip_prefix(root)
        .map(Path::to_path_buf)
        .unwrap_or_default();
    for path in project_replacement_paths(desired, observed) {
        let service = crate::project::storage::service_for_store(
            Path::new(&context.source),
            &root.join(&path),
        )
        .or_else(|| {
            path.strip_prefix(&source).ok().and_then(|relative| {
                relative
                    .components()
                    .next()
                    .and_then(|component| match component {
                        Component::Normal(name) => name.to_str().map(str::to_string),
                        _ => None,
                    })
            })
        });
        let in_promoted = match service {
            Some(service) => promoted.contains(&service),
            None => services_for_snapshot_paths(context, &HashSet::from([path.clone()]))
                .iter()
                .any(|service| promoted.contains(service)),
        };
        if in_promoted {
            differences.insert(path);
        }
    }
    Ok(promoted)
}

/// Two top-level roots of one name and class where one holds a package link.
fn same_named_roots_share_a_package(document: &SettingsBytecode) -> bool {
    let Some(root) = document
        .instances
        .iter()
        .position(|instance| instance.parent_index.is_none())
    else {
        return false;
    };
    let children = settings_children_by_parent(document);
    let mut groups: HashMap<(&str, &str), Vec<usize>> = HashMap::new();
    for &index in children.get(root).map(Vec::as_slice).unwrap_or_default() {
        let instance = &document.instances[index];
        groups
            .entry((instance.name.as_str(), instance.class_name.as_str()))
            .or_default()
            .push(index);
    }
    groups.values().any(|members| {
        members.len() > 1
            && members.iter().any(|&member| {
                children.get(member).is_some_and(|kids| {
                    kids.iter()
                        .any(|&kid| document.instances[kid].class_name == "PackageLink")
                })
            })
    })
}

/// Files-to-Studio rules, a root `$ignoreUnknownInstances`, mounts that need
/// a stage and linked packages all keep the native import off, and a
/// bootstrap row without one fails the push; those projects stay incremental.
fn native_replacement_eligible(context: &BoundContext) -> Result<bool> {
    let root = Path::new(&context.root);
    if crate::editor::sync::files_to_studio_filter_rules(root)?.is_some()
        || root.join("renium-link.json").exists()
    {
        return Ok(false);
    }
    let Some(project) = config::try_load_project(None, Some(root))? else {
        return Ok(true);
    };
    Ok(!project
        .project
        .root
        .ignore_unknown_instances
        .unwrap_or(false)
        && !config::project_requires_temporary_stage(&project)?)
}

fn delta_weight(current: &SettingsBytecode, previous: &SettingsBytecode) -> DeltaWeight {
    let unread = |instance: &SettingsBytecodeInstance| {
        crate::settings::held::stands_unchanged(&instance.properties)
    };
    let previous_by_id = (previous.instances.iter())
        .filter(|instance| !unread(instance))
        .map(|instance| (instance.settings_id.as_str(), instance))
        .collect::<AHashMap<_, _>>();
    let mut weight = DeltaWeight::default();
    for instance in &current.instances {
        if instance.parent_index.is_none() {
            continue;
        }
        weight.service_instances += 1;
        if instance.class_name == "SurfaceAppearance"
            && instance
                .properties
                .contains_key(crate::roblox::schema::TEXTURE_PACK_PROPERTY)
        {
            weight.replacement_writes += 1;
        }
        let Some(other) =
            (previous_by_id.get(instance.settings_id.as_str())).filter(|_| !unread(instance))
        else {
            continue;
        };
        // The same rules as the comparison: an asset id in another spelling, a
        // hull that encodes the same fidelity or a field the capture cannot
        // know is no write. A saved override that the files dropped is reset
        // to its default through the same native setter.
        for name in instance
            .properties
            .keys()
            .chain(other.properties.keys())
            .collect::<BTreeSet<_>>()
        {
            if !crate::editor::native_roots::is_property(&instance.class_name, name)
                || reconciliation_maps_equal(
                    &instance.class_name,
                    &instance
                        .properties
                        .get(name)
                        .map(|value| Map::from_iter([(name.clone(), value.clone())]))
                        .unwrap_or_default(),
                    &other
                        .properties
                        .get(name)
                        .map(|previous| Map::from_iter([(name.clone(), previous.clone())]))
                        .unwrap_or_default(),
                )
            {
                continue;
            }
            weight.native_writes += 1;
            *weight
                .fields
                .entry(format!("{}.{name}", instance.class_name))
                .or_default() += 1;
        }
    }
    weight
}

pub(crate) fn apply_snapshot_paths(
    root: &Path,
    paths: &HashSet<PathBuf>,
    snapshot: &ProjectSnapshot,
) -> Result<()> {
    let (parts, mut paths) =
        (paths.iter()).partition::<Vec<_>, _>(|path| config::project_part(path).is_some());
    config::write_project_parts(
        root,
        parts.into_iter().map(|part| {
            let bytes = match snapshot.entries.get(part) {
                Some(SnapshotEntry::File(bytes)) => Some(bytes.as_slice()),
                _ => None,
            };
            (part.as_path(), bytes)
        }),
    )?;
    paths.sort();
    let mut file_writes: Vec<(PathBuf, &FileBytes)> = Vec::new();
    let mut parents_created = HashSet::<PathBuf>::new();
    for relative in paths {
        if derived_project_path(relative) {
            continue;
        }
        let path = root.join(relative);
        match snapshot.entries.get(relative) {
            None => remove_path(&path)?,
            Some(SnapshotEntry::Directory) => {
                if fs::symlink_metadata(&path)
                    .is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
                {
                    continue;
                }
                make_folder(&path)?;
            }
            Some(SnapshotEntry::File(bytes)) => {
                if let Some(parent) = path.parent()
                    && parents_created.insert(parent.to_path_buf())
                {
                    make_folder(parent)?;
                }
                file_writes.push((path, bytes));
            }
            Some(SnapshotEntry::Symlink { target, directory }) => {
                remove_path(&path)?;
                if let Some(parent) = path.parent() {
                    make_folder(parent)?;
                }
                create_symlink(target, &path, *directory)?;
            }
        }
    }
    file_writes
        .into_par_iter()
        .try_for_each(|(path, bytes)| -> Result<()> {
            match fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => {
                    if contents::holds(&path, bytes).unwrap_or(false) {
                        return Ok(());
                    }
                    return reach(&path, |at| fs::write(at, bytes));
                }
                Ok(_) => remove_path(&path)?,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("Failed to inspect {}", path.display()));
                }
            }
            reach(&path, |at| fs::write(at, bytes))
        })?;
    Ok(())
}

pub(crate) fn derived_project_path(path: &Path) -> bool {
    path == Path::new("sourcemap.json") || path.starts_with(".renium")
}

pub(crate) fn remove_path(path: &Path) -> Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| format!("Failed to inspect {}", path.display()));
        }
    };
    reach(path, |path| match metadata.is_dir() {
        true => fs::remove_dir_all(path),
        false if leads_to_folder(&metadata) => fs::remove_dir(path),
        false => crate::system::files::remove_file(path),
    })
}

/// Whether this is a link that goes as a folder does.
#[cfg(windows)]
fn leads_to_folder(link: &fs::Metadata) -> bool {
    std::os::windows::fs::FileTypeExt::is_symlink_dir(&link.file_type())
}

#[cfg(unix)]
fn leads_to_folder(_: &fs::Metadata) -> bool {
    false
}

#[cfg(unix)]
pub(crate) fn create_symlink(target: &Path, link: &Path, _directory: bool) -> Result<()> {
    std::os::unix::fs::symlink(target, link)
        .with_context(|| format!("Failed to create symbolic link {}", link.display()))
}

#[cfg(windows)]
pub(crate) fn create_symlink(target: &Path, link: &Path, directory: bool) -> Result<()> {
    if directory {
        // Windows may keep symbolic links to administrators. A junction, which
        // pnpm makes there too, is for everybody.
        std::os::windows::fs::symlink_dir(target, link).or_else(|error| {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let real = link.parent().unwrap_or(link).join(target);
            let [link, real] = [link, &real].map(|path| path.to_string_lossy().replace('/', "\\"));
            let made = std::process::Command::new("cmd")
                .raw_arg(format!("/D /C mklink /J \"{link}\" \"{real}\""))
                .creation_flags(CREATE_NO_WINDOW)
                .output();
            let is_made = made.is_ok_and(|made| made.status.success());
            is_made.then_some(()).ok_or(error)
        })
    } else {
        std::os::windows::fs::symlink_file(target, link)
    }
    .with_context(|| format!("Failed to create symbolic link {}", link.display()))
}

#[cfg(test)]
mod heavy_delta_tests {
    use super::*;
    use serde_json::json;

    fn document(rows: usize, class_name: &str) -> SettingsBytecode {
        let mut instances = vec![SettingsBytecodeInstance::new(
            "root".into(),
            "ReplicatedStorage".into(),
            "ReplicatedStorage".into(),
            None,
        )];
        for index in 0..rows {
            instances.push(SettingsBytecodeInstance::new(
                format!("editor:{index}"),
                format!("Item{index}"),
                class_name.into(),
                Some(0),
            ));
        }
        SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances,
        }
    }

    #[test]
    fn namesakes_of_either_copy_and_all_below_them_are_read_too() {
        let rows = |rows: &[(&str, Option<usize>)]| {
            let row = |(name, parent): &(&str, _)| {
                SettingsBytecodeInstance::new(
                    String::new(),
                    (*name).into(),
                    "Folder".into(),
                    *parent,
                )
            };
            rows.iter().map(row).collect::<Vec<_>>()
        };
        let studio = rows(&[
            ("root", None),
            ("Twin", Some(0)),
            ("Twin", Some(0)),
            ("Below", Some(1)),
            ("Alone", Some(0)),
            ("New", Some(0)),
        ]);
        let files = rows(&[("root", None), ("Alone", Some(0)), ("Alone", Some(0))]);
        let twins = twins_of_both((&studio, &files), |index| match index {
            0 => Some(0),
            4 => Some(1),
            _ => None,
        });
        assert_eq!(twins, [false, true, true, true, true, false]);
    }

    #[test]
    fn two_roots_of_one_name_with_a_package_are_not_imported() {
        let mut held = document(3, "Model");
        held.instances[2].name = "Item0".into();
        let link = |parent| {
            let class = "PackageLink".to_string();
            SettingsBytecodeInstance::new("link".into(), class.clone(), class, Some(parent))
        };
        assert!(!same_named_roots_share_a_package(&held));
        held.instances.push(link(3));
        assert!(!same_named_roots_share_a_package(&held));
        held.instances.push(link(2));
        assert!(same_named_roots_share_a_package(&held));
    }

    #[test]
    fn a_project_that_leaves_something_in_studio_is_not_imported() -> Result<()> {
        let root = crate::tests::support::temp_dir("import-eligible");
        let context = crate::tests::support::bound_to(&root);
        assert!(native_replacement_eligible(&context)?);
        for (project, allowed) in [
            (json!({"schemaVersion": 1}), true),
            (
                json!({"schemaVersion": 1, "root": {"$ignoreUnknownInstances": true}}),
                false,
            ),
            (
                json!({"schemaVersion": 1, "filters": [
                    {"action": "ignore", "direction": "files-to-studio", "glob": "Workspace/**"},
                ]}),
                false,
            ),
        ] {
            fs::write(root.join("renium.project.jsonc"), project.to_string())?;
            assert_eq!(native_replacement_eligible(&context)?, allowed, "{project}");
        }
        fs::write(root.join("renium.project.jsonc"), r#"{"schemaVersion": 1}"#)?;
        fs::write(root.join("renium-link.json"), "{}")?;
        assert!(!native_replacement_eligible(&context)?);
        Ok(())
    }

    #[test]
    fn changed_plugin_settable_values_do_not_promote_but_changed_fidelities_count() {
        let previous = document(100, "MeshPart");
        let mut current = document(100, "MeshPart");
        for instance in current.instances.iter_mut().skip(1) {
            instance
                .properties
                .insert("Anchored".into(), serde_json::Value::Bool(true));
        }
        assert_eq!(delta_weight(&current, &previous).native_writes, 0);
        for instance in current.instances.iter_mut().skip(1).take(64) {
            instance.properties.insert(
                "CollisionFidelity".into(),
                serde_json::json!({"_type": "EnumItem", "enumType": "Enum.CollisionFidelity", "name": "Hull", "value": 1}),
            );
        }
        // A fidelity the capture does not carry says nothing about Studio.
        assert_eq!(delta_weight(&current, &previous).native_writes, 0);
        let mut previous = previous;
        for instance in previous.instances.iter_mut().skip(1).take(64) {
            instance.properties.insert(
                "CollisionFidelity".into(),
                serde_json::json!({"_type": "EnumItem", "enumType": "Enum.CollisionFidelity", "name": "Box", "value": 3}),
            );
        }
        let weight = delta_weight(&current, &previous);
        assert_eq!(weight.native_writes, 64);
        assert_eq!(weight.service_instances, 100, "the service itself stays");
        let fields = BTreeMap::from([("MeshPart.CollisionFidelity".to_string(), 64)]);
        assert_eq!(weight.fields, fields);
        assert!(weight.heavy());
        // Of those Studio holds one: the others are new and come as an import.
        previous.instances.truncate(2);
        assert_eq!(delta_weight(&current, &previous).native_writes, 1);
        // A dropped RenderFidelity override is reset through the native setter.
        let mut current = document(100, "MeshPart");
        let mut previous = document(100, "MeshPart");
        let precise = serde_json::json!({"_type": "EnumItem", "enumType": "Enum.RenderFidelity", "name": "Precise", "value": 1});
        for instance in previous.instances.iter_mut().skip(1).take(63) {
            instance
                .properties
                .insert("RenderFidelity".into(), precise.clone());
        }
        assert_eq!(delta_weight(&current, &previous).native_writes, 63);
        assert!(!delta_weight(&current, &previous).heavy());
        previous.instances[64]
            .properties
            .insert("RenderFidelity".into(), precise.clone());
        assert!(delta_weight(&current, &previous).heavy());
        current.instances[1]
            .properties
            .insert("RenderFidelity".into(), precise);
        assert_eq!(delta_weight(&current, &previous).native_writes, 63);
        // Studio can reissue a texture pack without an edit; neither two
        // issued IDs nor a capture without the field requires a write.
        let mut current = document(70, "SurfaceAppearance");
        let mut previous = document(70, "SurfaceAppearance");
        for instance in current.instances.iter_mut().skip(1) {
            instance
                .properties
                .insert("TexturePack".into(), serde_json::json!("rbxassetid://1"));
        }
        assert_eq!(delta_weight(&current, &previous).native_writes, 0);
        for instance in previous.instances.iter_mut().skip(1) {
            instance
                .properties
                .insert("TexturePack".into(), serde_json::json!("rbxassetid://2"));
        }
        let weight = delta_weight(&current, &previous);
        assert_eq!(weight.native_writes, 0);
        // A replacement would still have to write all 70 packs afterwards.
        assert_eq!(weight.replacement_writes, 70);
        assert!(!weight.heavy());
        // The same asset in another spelling is no write.
        let mut current = document(1, "MeshPart");
        let mut previous = document(1, "MeshPart");
        current.instances[1]
            .properties
            .insert("MeshId".into(), serde_json::json!("rbxassetid://12345"));
        previous.instances[1].properties.insert(
            "MeshId".into(),
            serde_json::json!("http://www.roblox.com/asset/?id=12345"),
        );
        assert_eq!(delta_weight(&current, &previous).native_writes, 0);
    }

    #[test]
    fn hybrid_delta_reads_all_40_same_named_siblings_and_remaps_references() {
        use crate::settings::bytecode::blocks::bulk_diff::{
            BulkDiffOutcome, diff_v12_bulk_plain_properties,
        };
        let mut desired = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![
                SettingsBytecodeInstance::new(
                    "ws".into(),
                    "Workspace".into(),
                    "Workspace".into(),
                    None,
                ),
                SettingsBytecodeInstance::new(
                    "cam".into(),
                    "Camera".into(),
                    "Camera".into(),
                    Some(0),
                ),
                SettingsBytecodeInstance::new(
                    "holder".into(),
                    "Folder".into(),
                    "Folder".into(),
                    Some(0),
                ),
            ],
        };
        desired.instances[0].properties.insert(
            "CurrentCamera".into(),
            serde_json::json!({"_type": "Ref", "settingsId": "cam", "instanceIndex": 2}),
        );
        for i in 0..40 {
            let mut p = SettingsBytecodeInstance::new(
                format!("sib-{i}"),
                "Same".into(),
                "Part".into(),
                Some(2),
            );
            p.properties.insert(
                "UniqueId".into(),
                serde_json::json!({"_type": "UniqueId", "value": format!("{:032x}", i + 100)}),
            );
            p.properties
                .insert("Transparency".into(), serde_json::json!(0.0));
            desired.instances.push(p);
        }
        let mut observed = desired.clone();
        for (idx, inst) in observed.instances.iter_mut().enumerate() {
            inst.settings_id = format!("obs-{idx}");
        }
        observed.instances[0].properties.insert(
            "CurrentCamera".into(),
            serde_json::json!({"_type": "Ref", "settingsId": "obs-1", "instanceIndex": 2}),
        );
        for inst in observed.instances.iter_mut().skip(3) {
            inst.properties
                .insert("Transparency".into(), serde_json::json!(0.5));
        }
        observed.instances[3 + 24].name = "SameRenamed".into();
        let des_bytes = crate::settings::bytecode::encode_settings_bytecode(&desired).unwrap();
        let obs_bytes = crate::settings::bytecode::encode_settings_bytecode(&observed).unwrap();
        let BulkDiffOutcome::Hybrid(hybrid) =
            diff_v12_bulk_plain_properties(&des_bytes, &obs_bytes, "Workspace").unwrap()
        else {
            panic!("expected Hybrid outcome for 40-sibling rename + mass Transparency edit");
        };
        let prepared = prepare_hybrid_bulk_delta(&des_bytes, &obs_bytes, *hybrid, false)
            .unwrap()
            .flatten()
            .expect("expected prepared hybrid delta");
        for idx in 3..43 {
            assert!(
                !crate::settings::held::stands_unchanged(
                    &prepared.current.instances[idx].properties
                ),
                "sibling {idx} in desired must be materialized"
            );
            assert!(
                !crate::settings::held::stands_unchanged(
                    &prepared.previous.instances[idx].properties
                ),
                "sibling {idx} in observed must be materialized"
            );
        }
        let prev_cam = prepared.previous.instances[0]
            .properties
            .get("CurrentCamera")
            .unwrap();
        assert_eq!(prev_cam["settingsId"], "cam");
    }

    #[test]
    fn hybrid_bulk_delta_leaves_a_model_scale_change_to_the_whole_diff() {
        use crate::settings::bytecode::blocks::bulk_diff::{
            BulkDiffOutcome, diff_v12_bulk_plain_properties,
        };
        let mut desired = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![
                SettingsBytecodeInstance::new(
                    "ws".into(),
                    "Workspace".into(),
                    "Workspace".into(),
                    None,
                ),
                SettingsBytecodeInstance::new(
                    "model".into(),
                    "Scaled".into(),
                    "Model".into(),
                    Some(0),
                ),
            ],
        };
        for i in 0..40 {
            let mut part = SettingsBytecodeInstance::new(
                format!("part-{i}"),
                format!("P{i}"),
                "Part".into(),
                Some(1),
            );
            part.properties.insert(
                "Size".into(),
                serde_json::json!({"_type": "Vector3", "x": 4.0, "y": 2.0, "z": 4.0}),
            );
            desired.instances.push(part);
        }
        let mut observed = desired.clone();
        observed.instances[1]
            .properties
            .insert("Scale".into(), serde_json::json!(2.0));
        for part in observed.instances.iter_mut().skip(2) {
            part.properties.insert(
                "Size".into(),
                serde_json::json!({"_type": "Vector3", "x": 8.0, "y": 4.0, "z": 8.0}),
            );
        }
        let des_bytes = crate::settings::bytecode::encode_settings_bytecode(&desired).unwrap();
        let obs_bytes = crate::settings::bytecode::encode_settings_bytecode(&observed).unwrap();
        let BulkDiffOutcome::Hybrid(hybrid) =
            diff_v12_bulk_plain_properties(&des_bytes, &obs_bytes, "Workspace").unwrap()
        else {
            panic!("expected Hybrid outcome for a scaled model with 40 resized parts");
        };
        assert!(
            prepare_hybrid_bulk_delta(&des_bytes, &obs_bytes, *hybrid, false)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn by_order_pairing_accepts_unchanged_twin_ref_and_rejects_swapped_twin_ref() {
        let make_doc = |uid_base: u64, obs_ids: bool, swap_ref: bool, change_target: bool| {
            let id = |s: &str| {
                if obs_ids {
                    format!("obs-{s}")
                } else {
                    s.to_string()
                }
            };
            let mut instances = vec![SettingsBytecodeInstance::new(
                id("ws"),
                "Workspace".into(),
                "Workspace".into(),
                None,
            )];
            for t in 0..2 {
                let mut twin = SettingsBytecodeInstance::new(
                    id(&format!("twin-{t}")),
                    "Twin".into(),
                    "Part".into(),
                    Some(0),
                );
                twin.properties.insert(
                    "UniqueId".into(),
                    serde_json::json!({"_type": "UniqueId", "value": format!("{:032x}", uid_base + t)}),
                );
                instances.push(twin);
            }
            let target_ref = if swap_ref { 2 } else { 1 };
            let target_id = id(if swap_ref { "twin-1" } else { "twin-0" });
            let mut weld =
                SettingsBytecodeInstance::new(id("weld"), "Weld".into(), "Weld".into(), Some(0));
            weld.properties.insert(
                "UniqueId".into(),
                serde_json::json!({"_type": "UniqueId", "value": format!("{:032x}", uid_base + 10)}),
            );
            weld.properties.insert(
                "Part0".into(),
                serde_json::json!({"_type": "Ref", "settingsId": target_id, "instanceIndex": target_ref + 1}),
            );
            instances.push(weld);
            let mut changed = SettingsBytecodeInstance::new(
                id("changed"),
                "Changed".into(),
                "Part".into(),
                Some(0),
            );
            changed.properties.insert(
                "UniqueId".into(),
                serde_json::json!({"_type": "UniqueId", "value": format!("{:032x}", uid_base + 20)}),
            );
            changed.properties.insert(
                "Transparency".into(),
                serde_json::json!(if change_target { 0.5 } else { 0.0 }),
            );
            instances.push(changed);
            for i in 0..512 {
                let mut filler = SettingsBytecodeInstance::new(
                    id(&format!("pad-{i}")),
                    format!("Pad_{i}"),
                    "Part".into(),
                    Some(0),
                );
                filler.properties.insert(
                    "UniqueId".into(),
                    serde_json::json!({"_type": "UniqueId", "value": format!("{:032x}", uid_base + 100 + i)}),
                );
                instances.push(filler);
            }
            if obs_ids {
                instances.swap(5, 6);
            }
            SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances,
            }
        };
        let desired_doc = make_doc(1, false, false, false);
        let obs_unchanged_ref = make_doc(10_000, true, false, true);
        let obs_swapped_ref = make_doc(20_000, true, true, true);
        let desired_bytes =
            crate::settings::bytecode::encode_settings_bytecode(&desired_doc).unwrap();
        let obs_same_bytes =
            crate::settings::bytecode::encode_settings_bytecode(&obs_unchanged_ref).unwrap();
        let obs_swap_bytes =
            crate::settings::bytecode::encode_settings_bytecode(&obs_swapped_ref).unwrap();
        let same_key = copies_key(&desired_bytes, &obs_same_bytes);
        let swap_key = copies_key(&desired_bytes, &obs_swap_bytes);
        let desired_entry = SnapshotEntry::file(desired_bytes);
        let obs_same_entry = SnapshotEntry::file(obs_same_bytes);
        let obs_swap_entry = SnapshotEntry::file(obs_swap_bytes);

        let path = Path::new("instances/Workspace.renium");
        let res = changed_instances_alone(
            path,
            Some(&desired_entry),
            Some(&obs_same_entry),
            true,
            false,
            true,
        )
        .unwrap();
        assert!(matches!(res, ChangedInstances::Prepared(_)));
        assert!(
            BY_ORDER[1].lock().unwrap().contains(&same_key),
            "unchanged twin reference must accept by-order pairing"
        );

        let res_swap = changed_instances_alone(
            path,
            Some(&desired_entry),
            Some(&obs_swap_entry),
            true,
            false,
            true,
        )
        .unwrap();
        assert!(matches!(
            res_swap,
            ChangedInstances::Prepared(_) | ChangedInstances::Whole(_)
        ));
        assert!(
            BY_ORDER[0].lock().unwrap().contains(&swap_key),
            "swapped twin reference must reject by-order pairing and fall back"
        );
    }

    /// A service of which Studio lost or got most is sent as that, and not
    /// imported anew: each instance that is still there stays the one it is.
    #[test]
    fn a_large_removal_or_addition_is_sent_as_such() {
        let store = |parts: usize| {
            let root = ("root", "Workspace", "Workspace", None);
            let mut instances = vec![SettingsBytecodeInstance::new(
                root.0.into(),
                root.1.into(),
                root.2.into(),
                root.3,
            )];
            instances.extend((0..parts).map(|part| {
                let (id, name) = (format!("part-{part}"), format!("Part{part}"));
                SettingsBytecodeInstance::new(id, name, "Part".into(), Some(0))
            }));
            let version = SETTINGS_BINARY_VERSION;
            let store = SettingsBytecode { version, instances };
            let bytes = crate::settings::bytecode::encode_settings_bytecode(&store).unwrap();
            SnapshotEntry::file(bytes)
        };
        let [few, many] = [10_000, 10_001 + MAX_CHANGED_INSTANCES].map(store);
        let path = Path::new("instances/Workspace.renium");
        for (files, studio) in [(&few, &many), (&many, &few)] {
            let sides = (Some(files), Some(studio));
            let sent = changed_instances_alone(path, sides.0, sides.1, true, true, true).unwrap();
            assert!(!matches!(sent, ChangedInstances::Imported(_)));
        }
    }

    /// A store most of whose instances hold other values in Studio goes there
    /// in one import, beside which Studio keeps its camera; where the push
    /// imports nothing, no import is prepared.
    #[test]
    fn a_store_that_differs_nearly_everywhere_is_imported_anew() {
        let parts = MAX_CHANGED_INSTANCES + 10;
        let store = |value: f64| {
            let service = "Workspace";
            let instance = crate::tests::support::settings_instance;
            let mut instances = vec![
                instance("root", service, service, None),
                instance("camera", "Camera", "Camera", Some(0)),
            ];
            instances[0].properties.insert(
                "CurrentCamera".into(),
                serde_json::json!({"_type": "Ref", "settingsId": "camera", "instanceIndex": 2}),
            );
            instances.extend((0..parts).map(|part| {
                let (id, name) = (format!("part-{part}"), format!("Part{part}"));
                let mut part = crate::tests::support::settings_instance(id, name, "Part", Some(0));
                part.properties
                    .insert("Transparency".into(), serde_json::json!(value));
                part
            }));
            let store = crate::tests::support::settings_document(instances);
            let bytes = crate::settings::bytecode::encode_settings_bytecode(&store).unwrap();
            SnapshotEntry::file(bytes)
        };
        let (files, studio) = (store(0.5), store(0.0));
        let path = Path::new("instances/Workspace.renium");
        let sent = |imports: bool| {
            changed_instances_alone(path, Some(&files), Some(&studio), true, imports, false)
        };
        let ChangedInstances::Imported(sides) = sent(true).unwrap() else {
            panic!("no import is prepared");
        };
        let count = |side: &SettingsBytecode| {
            let of = |class: &str| {
                let rows = side.instances.iter();
                rows.filter(|row| row.class_name == class).count()
            };
            [of("Workspace"), of("Camera"), of("Part")]
        };
        let mut sides = [count(&sides.0), count(&sides.1)];
        sides.sort();
        assert_eq!(sides, [[1, 1, 0], [1, 1, parts]]);
        assert!(!matches!(
            sent(false).unwrap(),
            ChangedInstances::Imported(_)
        ));
    }
}

#[cfg(test)]
mod path_tests {
    use super::*;
    use crate::tests::support::{settings_document, settings_instance, temp_dir};

    /// What a link leads to stays when the link goes.
    #[test]
    fn a_link_comes_with_its_folder_and_goes_alone() -> Result<()> {
        let root = temp_dir("link-alone");
        fs::create_dir(root.join("library"))?;
        fs::write(root.join("library/Main.luau"), "return 1")?;
        let link = PathBuf::from("packages/Library");
        let target = SnapshotEntry::Symlink {
            target: Path::new("..").join("library"),
            directory: true,
        };
        let held = ProjectSnapshot {
            entries: PathMap::from([(link.clone(), target)]),
        };
        let paths = HashSet::from([link.clone()]);
        apply_snapshot_paths(&root, &paths, &held)?;
        let through = root.join(&link).join("Main.luau");
        assert_eq!(fs::read_to_string(through)?, "return 1");
        apply_snapshot_paths(&root, &paths, &ProjectSnapshot::default())?;
        assert!(fs::symlink_metadata(root.join(&link)).is_err());
        assert!(root.join("library/Main.luau").is_file());
        Ok(())
    }

    /// An id that stands for its value elsewhere tells no instance apart.
    #[test]
    fn an_import_takes_the_ids_of_the_files_only_where_they_are_read_whole() -> Result<()> {
        let id = json!({ "_type": "UniqueId", "value": format!("{:032x}", 7) });
        let root = || settings_instance("s", "ServerStorage", "ServerStorage", None);
        let mut rows = vec![root()];
        rows.extend((0..40).map(|at| {
            let mut row = settings_instance(format!("i{at}"), format!("I{at}"), "Folder", Some(0));
            if at == 5 {
                row.properties.insert("UniqueId".into(), id.clone());
            }
            row
        }));
        let mut known = settings_instance("x", "X", "Model", Some(0));
        known.properties.insert("UniqueId".into(), id.clone());
        let previous = settings_document(vec![root(), known]);
        let files = settings_document(rows);
        let bytes = encode_settings_bytecode(&files)?;
        let told = |files: Option<Vec<SettingsBytecodeInstance>>| {
            replaced_store_beside(&bytes, previous.clone(), files)
        };
        let whole = told(None)?;
        assert!(whole.is_some());
        assert_eq!(told(Some(files.instances.clone()))?, whole);
        let mut elsewhere = files.instances;
        let stands = crate::settings::bytecode::blocks::marker_of(b"elsewhere");
        elsewhere[6].properties["UniqueId"] = stands.into();
        assert_eq!(told(Some(elsewhere))?, whole);
        Ok(())
    }
}
