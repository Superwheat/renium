use super::*;

pub(crate) fn supporting_settings_scopes(
    context: &BoundContext,
    paths: &HashSet<PathBuf>,
) -> Result<Vec<PathBuf>> {
    let root = Path::new(&context.root);
    let source = Path::new(&context.source);
    services_for_snapshot_paths(context, paths)
        .into_iter()
        .map(|service| {
            service_settings_path(&source.join(service))
                .strip_prefix(root)
                .map(Path::to_path_buf)
                .context("Supporting store is outside its project root")
        })
        .collect()
}

/// The link enforcement a comparison folds packed scripts with, built once
/// per operation: None without an active manifest; a manifest whose package
/// cannot be read or resolved is an error, never "nothing is packed".
pub(crate) fn packing_link_enforcement(
    root: &Path,
    src_root: &Path,
) -> Result<Option<crate::project::package_links::LinkEnforcement>> {
    let enforcement = crate::project::package_links::build_package_enforcement(root, src_root)
        .with_context(|| {
            format!(
                "Could not place the packed link scripts of {}",
                root.display()
            )
        })?;
    Ok(enforcement.has_read_only_packages().then_some(enforcement))
}

fn read_store_structure(bytes: &[u8]) -> Result<SettingsBytecode> {
    crate::settings::bytecode::blocks::BlockStore::open(bytes)?.structure()
}

/// `rbx lkp` leaves a packed script's text in its store and removes its file,
/// while a Studio capture carries that text in a file and the external marker
/// in the store. Folding the captured text into Studio's row lets the two
/// stores compare, and the capture's file no longer reads as a script to
/// pull. Which scripts count is decided by the link manifest, the signal the
/// push side uses, not by the store carrying inline text.
pub(super) fn has_inline_read_only_link_scripts(
    enforcement: &crate::project::package_links::LinkEnforcement,
    editor: &ProjectSnapshot,
) -> Result<bool> {
    let ro_services: HashSet<&str> = enforcement
        .read_only_packages
        .iter()
        .map(|target| target.service.as_str())
        .collect();
    if ro_services.is_empty() {
        return Ok(false);
    }
    for (path, entry) in &editor.entries {
        if !path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(is_service_settings_file_name)
        {
            continue;
        }
        let SnapshotEntry::File(editor_bytes) = entry else {
            continue;
        };
        let editor_doc = read_store_structure(editor_bytes)
            .with_context(|| format!("Could not read the store {}", path.display()))?;
        let service = settings_service_name(path, &editor_doc, &editor_doc)?;
        if !ro_services.contains(service.as_str()) {
            continue;
        }
        let editor_paths = crate::editor::paths::build_editor_instance_paths(&editor_doc, &service);
        let candidates: Vec<usize> = editor_doc
            .instances
            .iter()
            .enumerate()
            .zip(&editor_paths)
            .filter(|((_, instance), _)| is_lua_source_class(&instance.class_name))
            .filter_map(|((index, _), instance_path)| {
                let p = instance_path.as_ref()?;
                enforcement.read_only_package_for_path(
                    &service,
                    &p.path_segments,
                    &p.path_ordinals,
                )?;
                Some(index)
            })
            .collect();
        if candidates.is_empty() {
            continue;
        }
        let rows = crate::settings::bytecode::blocks::BlockStore::open(&**editor_bytes)
            .and_then(|store| store.rows(&candidates))
            .with_context(|| format!("Could not read the store {}", path.display()))?;
        if rows.iter().any(|(_, row)| {
            row.properties
                .get("Source")
                .and_then(Value::as_str)
                .is_some_and(|text| text != crate::settings::EXTERNAL_SOURCE_MARKER)
        }) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn pack_read_only_link_scripts_with(
    enforcement: &crate::project::package_links::LinkEnforcement,
    root: &Path,
    editor: &ProjectSnapshot,
    studio: &mut ProjectSnapshot,
) -> Result<()> {
    let ro_services: HashSet<&str> = enforcement
        .read_only_packages
        .iter()
        .map(|target| target.service.as_str())
        .collect();
    if ro_services.is_empty() {
        return Ok(());
    }
    let stores = editor
        .entries
        .keys()
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(is_service_settings_file_name)
        })
        .cloned()
        .collect::<Vec<_>>();
    let mut removed = Vec::new();
    for path in stores {
        let (Some(SnapshotEntry::File(editor_bytes)), Some(SnapshotEntry::File(studio_bytes))) =
            (editor.entries.get(&path), studio.entries.get(&path))
        else {
            continue;
        };
        let editor_doc = read_store_structure(editor_bytes)
            .with_context(|| format!("Could not read the store {}", path.display()))?;
        let service = settings_service_name(&path, &editor_doc, &editor_doc)?;
        if !ro_services.contains(service.as_str()) {
            continue;
        }
        let editor_paths = crate::editor::paths::build_editor_instance_paths(&editor_doc, &service);
        let candidates: Vec<_> = editor_doc
            .instances
            .iter()
            .enumerate()
            .zip(&editor_paths)
            .filter(|((_, instance), _)| is_lua_source_class(&instance.class_name))
            .filter_map(|((index, _), instance_path)| {
                let p = instance_path.as_ref()?;
                enforcement.read_only_package_for_path(
                    &service,
                    &p.path_segments,
                    &p.path_ordinals,
                )?;
                Some((index, (p.path_segments.clone(), p.path_ordinals.clone())))
            })
            .collect();
        if candidates.is_empty() {
            continue;
        }
        let row_indices: Vec<usize> = candidates.iter().map(|(i, _)| *i).collect();
        let rows = crate::settings::bytecode::blocks::BlockStore::open(&**editor_bytes)
            .and_then(|store| store.rows(&row_indices))
            .with_context(|| format!("Could not read the store {}", path.display()))?
            .into_iter()
            .collect::<HashMap<_, _>>();
        let packed: HashMap<_, _> = candidates
            .into_iter()
            .filter_map(|(index, key)| {
                let text = rows.get(&index)?.properties.get("Source")?.as_str()?;
                (text != crate::settings::EXTERNAL_SOURCE_MARKER).then(|| (key, text.to_string()))
            })
            .collect();
        if packed.is_empty() {
            continue;
        }
        let mut studio_doc = decode_settings_bytecode(studio_bytes)
            .with_context(|| format!("Could not read Studio's copy of {}", path.display()))?;
        let studio_paths = crate::editor::paths::build_editor_instance_paths(&studio_doc, &service);
        let service_dir = crate::project::storage::source_directory(&root.join(&path));
        let source_paths = named_source_paths_by_index(&studio_doc, &service, &service_dir);
        let mut folded = false;
        for (index, instance_path) in studio_paths.iter().enumerate() {
            let Some(instance_path) = instance_path else {
                continue;
            };
            let Some(inline) = packed.get(&(
                instance_path.path_segments.clone(),
                instance_path.path_ordinals.clone(),
            )) else {
                continue;
            };
            let Some(relative) = source_paths[index]
                .as_ref()
                .and_then(|source_path| source_path.strip_prefix(root).ok())
            else {
                continue;
            };
            let Some(SnapshotEntry::File(captured)) = studio.entries.get(relative) else {
                continue;
            };
            let same = crate::system::text::normalized_source_bytes(captured).eq(
                crate::system::text::normalized_source_bytes(inline.as_bytes()),
            );
            let text = if same {
                inline.clone()
            } else {
                String::from_utf8_lossy(captured).into_owned()
            };
            studio_doc.instances[index]
                .properties
                .insert("Source".to_string(), Value::String(text));
            let relative = relative.to_path_buf();
            studio.entries.remove(&relative);
            removed.push(relative);
            folded = true;
        }
        if folded {
            studio.entries.insert(
                path,
                SnapshotEntry::file(encode_settings_bytecode(&studio_doc)?),
            );
        }
    }
    drop_directories_emptied_by_folding(editor, studio, &removed);
    drop_stripped_package_links(enforcement, editor, studio)
}

/// `lkp --share` strips the PackageLink at the root of a shared copy, so the
/// consumer's store holds none there while Studio keeps its own. The link is
/// Studio's to keep until `upl` removes it: it leaves the capture before the
/// comparison, so neither a pull writes it into the store nor a push plans
/// its removal.
fn drop_stripped_package_links(
    enforcement: &crate::project::package_links::LinkEnforcement,
    editor: &ProjectSnapshot,
    studio: &mut ProjectSnapshot,
) -> Result<()> {
    let ro_services: HashSet<&str> = enforcement
        .read_only_packages
        .iter()
        .map(|target| target.service.as_str())
        .collect();
    if ro_services.is_empty() {
        return Ok(());
    }
    let stores = studio
        .entries
        .keys()
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(is_service_settings_file_name)
        })
        .cloned()
        .collect::<Vec<_>>();
    for path in stores {
        let Some(SnapshotEntry::File(studio_bytes)) = studio.entries.get(&path) else {
            continue;
        };
        let structure = crate::settings::bytecode::blocks::BlockStore::open(&**studio_bytes)
            .and_then(|store| store.structure())
            .with_context(|| format!("Could not read Studio's copy of {}", path.display()))?;
        let service = settings_service_name(&path, &structure, &structure)?;
        if !ro_services.contains(service.as_str())
            || !structure
                .instances
                .iter()
                .any(|instance| instance.class_name == "PackageLink")
        {
            continue;
        }
        let editor_link_parents = match editor.entries.get(&path) {
            Some(SnapshotEntry::File(bytes)) => {
                let editor_doc = read_store_structure(bytes)
                    .with_context(|| format!("Could not read the store {}", path.display()))?;
                let service = settings_service_name(&path, &editor_doc, &editor_doc)?;
                let paths =
                    crate::editor::paths::build_editor_instance_paths(&editor_doc, &service);
                editor_doc
                    .instances
                    .iter()
                    .filter(|instance| instance.class_name == "PackageLink")
                    .filter_map(|instance| paths[instance.parent_index?].clone())
                    .map(|parent| (parent.path_segments, parent.path_ordinals))
                    .collect::<HashSet<_>>()
            }
            _ => HashSet::new(),
        };
        let mut studio_doc = decode_settings_bytecode(studio_bytes)
            .with_context(|| format!("Could not read Studio's copy of {}", path.display()))?;
        let studio_paths = crate::editor::paths::build_editor_instance_paths(&studio_doc, &service);
        let stripped = studio_doc
            .instances
            .iter()
            .enumerate()
            .filter(|(_, instance)| instance.class_name == "PackageLink")
            .filter_map(|(index, instance)| {
                let parent = studio_paths[instance.parent_index?].as_ref()?;
                let key = (parent.path_segments.clone(), parent.path_ordinals.clone());
                (enforcement.unlink_matches_package(&service, &key.0, &key.1)
                    && !editor_link_parents.contains(&key))
                .then_some(index)
            })
            .collect::<Vec<_>>();
        if stripped.is_empty() {
            continue;
        }
        crate::settings::instance::remove_instances_at_indices(&mut studio_doc, &stripped, true)?;
        studio.entries.insert(
            path,
            SnapshotEntry::file(encode_settings_bytecode(&studio_doc)?),
        );
    }
    Ok(())
}

/// A folded script's directory existed in the capture only to hold its
/// file; when nothing else is left in it and the files have no such
/// directory, the capture's entry would read as a directory the push removed.
fn drop_directories_emptied_by_folding(
    editor: &ProjectSnapshot,
    studio: &mut ProjectSnapshot,
    removed: &[PathBuf],
) {
    for relative in removed {
        for directory in relative.ancestors().skip(1) {
            if directory.as_os_str().is_empty() || editor.entries.contains_key(directory) {
                break;
            }
            let occupied = studio
                .entries
                .keys()
                .any(|entry| entry != directory && entry.starts_with(directory));
            if occupied {
                break;
            }
            if studio.entries.remove(directory).is_none() {
                break;
            }
        }
    }
}

pub(crate) fn baseline_scopes(context: &BoundContext, paths: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let root = Path::new(&context.root);
    let source = Path::new(&context.source);
    let loaded = config::load_project(Some(Path::new(&context.project)), None)?;
    let inputs = project_watch_inputs(&loaded)?;
    let own = loaded.own_files();
    let mut scopes = Vec::new();
    for path in paths {
        let absolute = absolutize_under(root, path);
        let relative = absolute.strip_prefix(root).with_context(|| {
            format!(
                "Acknowledged path {} is outside {}",
                absolute.display(),
                root.display()
            )
        })?;
        if relative.as_os_str().is_empty()
            || derived_project_path(relative)
            || own.contains(&absolute)
        {
            continue;
        }
        let represented = config::project_part(&absolute)
            .is_some_and(|(file, _)| own.contains(file))
            || absolute.starts_with(source)
            || inputs.files.contains(&absolute)
            || inputs
                .directories
                .iter()
                .any(|directory| absolute.starts_with(directory));
        if represented {
            scopes.push(relative.to_path_buf());
        }
    }
    scopes.sort_unstable();
    scopes.dedup_by(|scope, above| scope.starts_with(above));
    Ok(scopes)
}

pub(crate) fn validate_editor_package_links(
    baseline: &ProjectSnapshot,
    current: &ProjectSnapshot,
    scopes: &[PathBuf],
) -> Result<()> {
    for path in service_settings_paths(baseline, current, scopes) {
        if baseline.entries.get(&path) == current.entries.get(&path) {
            continue;
        }
        let before = settings_document(baseline.entries.get(&path))?;
        let mut after = settings_document(current.entries.get(&path))?;
        align_observation_ids_to_baseline(&before, &mut after);
        validate_package_link_documents(&path, &before, &after)?;
    }
    Ok(())
}

pub(crate) fn service_settings_paths(
    baseline: &ProjectSnapshot,
    current: &ProjectSnapshot,
    scopes: &[PathBuf],
) -> Vec<PathBuf> {
    let scopes = ScopeSet::new(scopes);
    let mut paths = baseline
        .entries
        .keys()
        .chain(current.entries.keys())
        .filter(|path| {
            scopes.contains(path)
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(is_service_settings_file_name)
        })
        .cloned()
        .collect::<Vec<_>>();
    paths.sort();
    paths.dedup();
    paths
}

#[cfg(test)]
pub(crate) fn prepare_editor_settings_changes(
    previous: &ProjectSnapshot,
    current: &ProjectSnapshot,
    scopes: &[PathBuf],
) -> Result<HashMap<PathBuf, PreparedEditorSettingsChange>> {
    prepare_editor_settings_changes_from(previous, current, scopes, false)
}

/// The change of each store the files hold edited since `previous`. With
/// `by_changed`, which a project that pushes its stores as held gives
/// (`project_pushes_stores_as_held`), a store is prepared from the instances
/// that differ (`edited_store_alone`) where nothing but stores and script
/// files changed (`stores_read_of`). `incremental_push_plan` then says
/// whether its plan is carried out from them.
pub(crate) fn prepare_editor_settings_changes_from(
    previous: &ProjectSnapshot,
    current: &ProjectSnapshot,
    scopes: &[PathBuf],
    by_changed: bool,
) -> Result<HashMap<PathBuf, PreparedEditorSettingsChange>> {
    let by_changed = by_changed && {
        let paths = unlike_paths(current, previous);
        super::push_flow::stores_read_of(true, &paths, current, previous)
            == StoresRead::ChangedOfBoth
    };
    service_settings_paths(previous, current, scopes)
        .into_iter()
        .filter(|path| previous.entries.get(path) != current.entries.get(path))
        .map(|path| {
            let previous_entry = previous.entries.get(&path);
            let current_entry = current.entries.get(&path);
            if previous_entry.is_some() && current_entry.is_none() {
                bail!("{}", missing_store_message(&[&path]));
            }
            let alone = by_changed
                .then(|| edited_store_alone(current_entry, previous_entry))
                .flatten();
            let change = match alone {
                Some(change) => change,
                None => {
                    let (previous_document, current_document) = rayon::join(
                        || editor_settings_document(previous_entry),
                        || {
                            editor_settings_document(current_entry).with_context(|| {
                                format!("Could not read the store {}", path.display())
                            })
                        },
                    );
                    let mut change = PreparedEditorSettingsChange {
                        previous: previous_document?,
                        current: current_document?,
                    };
                    crate::settings::equivalence::inherit_workspace_viewport_reference(
                        &mut change.current,
                        &change.previous,
                    );
                    change
                }
            };
            validate_package_link_documents(&path, &change.previous, &change.current)?;
            Ok((path, change))
        })
        .collect()
}

/// The plan of an incremental push from the stores it prepared. One the
/// instances that differ do not carry out (`plan_reads_changed_alone`) is
/// made again from the whole documents, which `prepared` then holds. So is
/// one that creates an instance beside another store: what refers to a new
/// instance is sent again, and a store is read for what names an id only
/// where it holds an instance more itself, never for another store's. Studio
/// has the instances of `previous` in the `kept` order.
pub(crate) fn incremental_push_plan(
    (previous, current, scopes): (&ProjectSnapshot, &ProjectSnapshot, &[PathBuf]),
    changed: &HashSet<PathBuf>,
    prepared: &mut HashMap<PathBuf, PreparedEditorSettingsChange>,
    (bootstrap, kept): (bool, &KeptOrder),
) -> Result<ReconcilePushPlan> {
    let planned = |prepared: &mut HashMap<PathBuf, PreparedEditorSettingsChange>| {
        studio_order::stand_as_kept(prepared, kept);
        let mut plan = reconciliation_push_plan_for_paths_with_prepared_settings(
            previous, current, changed, prepared, bootstrap, false,
        )?;
        plan.order = studios_order(current, previous, prepared)?;
        Ok(plan)
    };
    let plan = planned(prepared);
    let unread = |change: &PreparedEditorSettingsChange| {
        crate::settings::equivalence::holds_unread_instances(&change.current)
    };
    let carried = plan.as_ref().is_ok_and(|plan| {
        plan_reads_changed_alone(plan)
            && plan.unread_referrers.is_empty()
            && (prepared.len() == 1 || plan.recreated_settings_ids.is_empty())
    });
    if carried || !prepared.values().any(unread) {
        return plan;
    }
    *prepared = prepare_editor_settings_changes_from(previous, current, scopes, false)?;
    planned(prepared)
}

pub(crate) fn validate_package_link_documents(
    path: &Path,
    before: &SettingsBytecode,
    after: &SettingsBytecode,
) -> Result<()> {
    let before_links = before
        .instances
        .iter()
        .enumerate()
        .filter(|(_, instance)| instance.class_name == "PackageLink")
        .map(|(index, instance)| (instance.settings_id.as_str(), index))
        .collect::<HashMap<_, _>>();
    let after_links = after
        .instances
        .iter()
        .enumerate()
        .filter(|(_, instance)| instance.class_name == "PackageLink")
        .map(|(index, instance)| (instance.settings_id.as_str(), index))
        .collect::<HashMap<_, _>>();
    let made = after_links
        .iter()
        .find(|(id, _)| !before_links.contains_key(*id));
    if let Some((_, link)) = made {
        let linked = after.instances[*link].parent_index.unwrap_or_default();
        bail!(
            "{}",
            unmade_package_link(&crate::bytecode::target::place_text(after, path, linked))
        );
    }
    let mismatch =
        before_links
            .iter()
            .find_map(|(id, before_index)| match after_links.get(id).copied() {
                Some(after_index)
                    if package_link_instances_equal(before, *before_index, after, after_index) =>
                {
                    None
                }
                Some(after_index) => Some(package_link_mismatch_detail(
                    id,
                    before,
                    *before_index,
                    after,
                    after_index,
                )),
                None if package_parent_is_missing(before, *before_index, after) => None,
                None => Some(format!("PackageLink identity {id} is missing")),
            });
    if let Some(mismatch) = mismatch {
        bail!(
            "{} changes a PackageLink directly; use the package workflow instead ({mismatch})",
            path.display(),
        );
    }
    Ok(())
}

/// Why a linked package that only the files hold does not go to Studio.
pub(crate) fn unmade_package_link(package: &str) -> String {
    format!(
        "{package} is a linked Roblox package that Studio does not have, and only Studio makes the link. Insert the package in Studio, or take the link out of the files: with `rbx upl {package}`, or in the model file that holds it"
    )
}

pub(crate) fn package_link_mismatch_detail(
    id: &str,
    left: &SettingsBytecode,
    left_index: usize,
    right: &SettingsBytecode,
    right_index: usize,
) -> String {
    let left_instance = &left.instances[left_index];
    let right_instance = &right.instances[right_index];
    if left_instance.name != right_instance.name {
        return format!("PackageLink {id} was renamed");
    }
    if left_instance.class_name != right_instance.class_name {
        return format!("PackageLink {id} changed class");
    }
    if settings_parent_id(left, left_index) != settings_parent_id(right, right_index) {
        return format!("PackageLink {id} changed parent");
    }
    if !reconciliation_values_map_equal(&left_instance.attributes, &right_instance.attributes) {
        return format!("PackageLink {id} changed attributes");
    }
    format!("PackageLink {id} changed properties")
}

pub(crate) fn package_link_instances_equal(
    left: &SettingsBytecode,
    left_index: usize,
    right: &SettingsBytecode,
    right_index: usize,
) -> bool {
    let left_instance = &left.instances[left_index];
    let right_instance = &right.instances[right_index];
    let stable_properties_equal = || {
        let stable = |name: &str| name != "ModifiedState";
        left_instance
            .properties
            .iter()
            .filter(|(name, _)| stable(name))
            .all(|(name, value)| {
                right_instance
                    .properties
                    .get(name)
                    .is_none_or(|other| reconciliation_values_equal(value, other, false))
            })
            && right_instance
                .properties
                .iter()
                .filter(|(name, _)| stable(name))
                .all(|(name, value)| {
                    left_instance
                        .properties
                        .get(name)
                        .is_none_or(|other| reconciliation_values_equal(value, other, false))
                })
    };
    left_instance.name == right_instance.name
        && left_instance.class_name == right_instance.class_name
        && settings_parent_id(left, left_index) == settings_parent_id(right, right_index)
        && stable_properties_equal()
        && reconciliation_values_map_equal(&left_instance.attributes, &right_instance.attributes)
}

#[cfg(test)]
pub(crate) fn align_snapshot_ids(
    reference: &ProjectSnapshot,
    observed: &ProjectSnapshot,
) -> Result<ProjectSnapshot> {
    let mut aligned = observed.clone();
    for (path, entry) in &mut aligned.entries {
        if !path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(is_service_settings_file_name)
        {
            continue;
        }
        let Some(reference_entry) = reference.entries.get(path) else {
            continue;
        };
        let reference = settings_document(Some(reference_entry))?;
        let mut observed = settings_document(Some(entry))?;
        if !align_settings_ids_to_reference(&reference, &mut observed) {
            bail!(
                "Failed to align duplicate instance identities in {}",
                path.display()
            );
        }
        *entry = SnapshotEntry::file(encode_settings_bytecode(&observed)?);
    }
    Ok(aligned)
}

pub(crate) fn sync_services() -> Vec<String> {
    DEFAULT_SYNC_SERVICES
        .iter()
        .map(|service| (*service).to_string())
        .collect()
}

pub(crate) fn selected_push_delta_services(
    context: &BoundContext,
    args: &PushEditorChangesArgs,
) -> Result<Option<Vec<String>>> {
    if !args.target_settings_ids.is_empty() || args.replace_studio && args.sends_parts_of_stores() {
        return Ok(None);
    }
    let changed_paths = expand_editor_changed_paths(args)?;
    if changed_paths.is_empty() && args.sends_parts_of_stores() {
        return Ok(Some(sync_services()));
    }
    let (root, source) = (Path::new(&context.root), Path::new(&context.source));
    // Only Studio's copy tells what a deleted script was where no store does.
    let gone_without_a_store = |path: &Path| {
        let path = absolutize_under(root, path);
        is_source_path(&path)
            && !path.exists()
            && crate::editor::paths::service_from_changed_path(source, &path).is_some_and(
                |service| {
                    !super::lost_stores::stores_not_there(root, source, &[service]).is_empty()
                },
            )
    };
    if !changed_paths.iter().any(|path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(is_service_settings_file_name)
            || gone_without_a_store(path)
    }) {
        return Ok(None);
    }
    services_named(context, args).map(Some)
}

/// The services of the files that the push `args` names.
pub(crate) fn services_named(
    context: &BoundContext,
    args: &PushEditorChangesArgs,
) -> Result<Vec<String>> {
    let root = Path::new(&context.root);
    let changed_paths = expand_editor_changed_paths(args)?;
    let mut relative_paths = HashSet::with_capacity(changed_paths.len());
    for path in changed_paths {
        let absolute = absolutize_under(root, &path);
        let Ok(relative) = absolute.strip_prefix(root) else {
            return Ok(sync_services());
        };
        relative_paths.insert(relative.to_path_buf());
    }
    Ok(services_for_snapshot_paths(context, &relative_paths))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::package_links::{LinkEnforcement, ReadOnlyPackageEnforcement};
    use crate::tests::support::{settings_document, settings_instance};

    fn read_only_library() -> LinkEnforcement {
        let package = settings_document(vec![settings_instance("l", "Lib", "Folder", None)]);
        let mut links = LinkEnforcement::default();
        links.read_only_packages.push(ReadOnlyPackageEnforcement {
            link_id: "Lib".into(),
            service: "ReplicatedStorage".into(),
            target_segments: vec!["Lib".into()],
            target_ordinals: vec![1],
            expected_fingerprint: String::new(),
            package: Some(package.into()),
        });
        links
    }

    fn store(service: &str) -> PathBuf {
        let folder = Path::new("src").join(service);
        folder.join(crate::system::files::SERVICE_SETTINGS_FILE_NAME)
    }

    /// A store of `service` with two folders, and what stands in these.
    fn snapshot(service: &str, rows: [(&str, &str); 2]) -> Result<ProjectSnapshot> {
        let mut instances = vec![
            settings_instance("s", service, service, None),
            settings_instance("l", "Lib", "Folder", Some(0)),
            settings_instance("o", "Other", "Folder", Some(0)),
        ];
        for (at, (class, text)) in rows.into_iter().enumerate() {
            let mut row = settings_instance(format!("r{at}"), "In", class, Some(at + 1));
            if !text.is_empty() {
                row.properties.insert("Source".into(), text.into());
            }
            instances.push(row);
        }
        let bytes = encode_settings_bytecode(&settings_document(instances))?;
        Ok(ProjectSnapshot {
            entries: PathMap::from([(store(service), SnapshotEntry::file(bytes))]),
        })
    }

    #[test]
    fn text_in_the_store_counts_for_scripts_of_read_only_links_alone() -> Result<()> {
        const MARKER: &str = crate::settings::EXTERNAL_SOURCE_MARKER;
        let links = read_only_library();
        for (service, texts, wanted) in [
            ("ReplicatedStorage", ["return 1", MARKER], true),
            ("ReplicatedStorage", [MARKER, "return 1"], false),
            ("ServerStorage", ["return 1", MARKER], false),
        ] {
            let editor = snapshot(service, texts.map(|text| ("ModuleScript", text)))?;
            let has = has_inline_read_only_link_scripts(&links, &editor)?;
            assert_eq!(has, wanted, "{service} {texts:?}");
        }
        Ok(())
    }

    /// The package has no PackageLink of its own, and neither has the copy in
    /// the files: the one in Studio is no news.
    #[test]
    fn a_link_that_sharing_took_off_stays_out_of_the_comparison() -> Result<()> {
        let (link, script) = (("PackageLink", ""), ("ModuleScript", "return 1"));
        for (service, in_files, left) in [
            ("ReplicatedStorage", script, vec!["Other"]),
            ("ReplicatedStorage", link, vec!["Lib", "Other"]),
            ("ServerStorage", script, vec!["Lib", "Other"]),
        ] {
            let editor = snapshot(service, [in_files, link])?;
            let mut studio = snapshot(service, [link, link])?;
            drop_stripped_package_links(&read_only_library(), &editor, &mut studio)?;
            let Some(SnapshotEntry::File(bytes)) = studio.entries.get(store(service).as_path())
            else {
                panic!("the store went");
            };
            let rows = decode_settings_bytecode(bytes)?.instances;
            let links = rows.iter().filter(|row| row.class_name == "PackageLink");
            let above = links.map(|row| &*rows[row.parent_index.unwrap()].name);
            assert_eq!(above.collect::<Vec<_>>(), left, "{service} {in_files:?}");
        }
        Ok(())
    }
}
