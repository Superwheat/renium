use super::*;

pub(crate) struct StagedPushResult {
    pub(crate) generated: ProjectSnapshot,
    pub(crate) summary: Map<String, Value>,
}

#[derive(Debug)]
pub(crate) struct SkippedPushReview;

impl std::fmt::Display for SkippedPushReview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The push was skipped at the Studio review (rbx rv skip, or no answer within 90 s); nothing was applied. Run the push again and answer with rbx rv apply, or pass --yes")
    }
}
impl std::error::Error for SkippedPushReview {}

#[derive(Default)]
pub(crate) struct AppliedEditorChanges {
    pub(crate) accepted: BTreeMap<PathBuf, Option<PublishEntryState>>,
    pub(crate) summary: Map<String, Value>,
    /// The project paths at which Studio holds other than the files after
    /// the push: it deferred fields of instances the push imported there.
    /// The last sync holds them as Studio does, and no file of them is
    /// accepted.
    pub(crate) deferred: Vec<PathBuf>,
}

pub(crate) fn accepted_editor_entries(
    root: &Path,
    previous: &ProjectSnapshot,
    current: &ProjectSnapshot,
    generated: &ProjectSnapshot,
) -> BTreeMap<PathBuf, Option<PublishEntryState>> {
    previous
        .entries
        .keys()
        .chain(current.entries.keys())
        .chain(generated.entries.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|path| {
            let entry = generated
                .entries
                .get(path)
                .or_else(|| current.entries.get(path));
            let state = entry.map(|entry| match entry {
                SnapshotEntry::Directory => PublishEntryState::Directory,
                SnapshotEntry::File(bytes) => PublishEntryState::File {
                    sha256: format!("{:x}", Sha256::digest(bytes)),
                    length: bytes.len() as u64,
                    hash: fnv1a(bytes),
                },
                SnapshotEntry::Symlink { target, .. } => PublishEntryState::Symlink(target.clone()),
            });
            (root.join(path), state)
        })
        .collect()
}

#[test]
fn editor_acknowledgment_uses_captured_and_generated_bytes_including_deletions() {
    let path = PathBuf::from("src/Workspace/__roblox_sync_settings.renium");
    let removed = PathBuf::from("src/removed.luau");
    let previous = ProjectSnapshot {
        entries: BTreeMap::from([
            (path.clone(), SnapshotEntry::File(b"old".to_vec())),
            (removed.clone(), SnapshotEntry::File(b"removed".to_vec())),
        ]),
    };
    let current = ProjectSnapshot {
        entries: BTreeMap::from([(path.clone(), SnapshotEntry::File(b"captured".to_vec()))]),
    };
    let generated = ProjectSnapshot {
        entries: BTreeMap::from([(path.clone(), SnapshotEntry::File(b"generated".to_vec()))]),
    };
    let root = Path::new("project");
    let accepted = accepted_editor_entries(root, &previous, &current, &generated);
    assert!(matches!(accepted.get(&root.join(removed)), Some(None)));
    assert!(
        matches!(accepted.get(&root.join(path)), Some(Some(PublishEntryState::File { length: 9, hash, .. })) if *hash == fnv1a(b"generated"))
    );
}

pub(crate) struct StagedPushRequest<'a> {
    pub(crate) plan: ReconcilePushPlan,
    pub(crate) prepared_documents: HashMap<String, Arc<SettingsBytecode>>,
    pub(crate) virtual_files: Option<Arc<crate::editor::types::VirtualStageFiles>>,
    pub(crate) guard: Option<&'a StudioChangeGuard>,
    pub(crate) args: PushEditorChangesArgs,
    pub(crate) expected_project: Option<&'a ProjectSnapshot>,
    /// Live Sync keeps later edits pending and pushes them next, so a file
    /// edited during this push is not a reason to refuse it.
    pub(crate) later_edits_follow: bool,
    pub(crate) kept_stores: HashSet<PathBuf>,
}

pub(crate) fn push_staged_project(
    context: &BoundContext,
    stage: &ExportProjectStage,
    bridge: &BridgeServer,
    request: StagedPushRequest<'_>,
) -> Result<StagedPushResult> {
    let StagedPushRequest {
        plan,
        prepared_documents,
        virtual_files,
        guard,
        args: mut push_args,
        expected_project,
        later_edits_follow,
        kept_stores,
    } = request;
    if plan.is_empty() {
        return Ok(StagedPushResult {
            generated: ProjectSnapshot::default(),
            summary: Map::from_iter([
                ("ok".to_string(), Value::Bool(true)),
                ("unchanged".to_string(), Value::Bool(true)),
            ]),
        });
    }
    let supporting = crate::app::profile::span("staged push supporting data");
    let changed_paths = plan.changed_paths.iter().cloned().collect::<HashSet<_>>();
    let supporting_paths = supporting_settings_scopes(context, &changed_paths)?
        .into_iter()
        .filter(|path| !changed_paths.contains(path))
        .collect::<Vec<_>>();
    // A reconcile pushes the project as it captured it; the stage already
    // holds that supporting data, and later edits stay pending in Live Sync.
    if !supporting_paths.is_empty() && !later_edits_follow {
        let root = Path::new(&context.root);
        let staged = expected_project
            .is_none()
            .then(|| capture_snapshot(&stage.project_root, &supporting_paths))
            .transpose()?;
        let current = capture_snapshot(root, &supporting_paths)?;
        let supporting_paths = supporting_paths.into_iter().collect::<HashSet<_>>();
        let reference = expected_project
            .or(staged.as_ref())
            .expect("reference snapshot");
        let differences = snapshot_path_differences(reference, &current, &supporting_paths)?;
        if !differences.is_empty() {
            bail!(
                "Supporting project data {} changed while its Studio update was being prepared; retry the sync",
                root.join(&differences[0]).display()
            );
        }
        if expected_project.is_none() {
            apply_snapshot_paths(&stage.project_root, &supporting_paths, &current)?;
        }
    }
    drop(supporting);
    let project_root = push_args.project.project_root.clone();
    let mut planned_paths = plan.changed_paths.clone();
    planned_paths.extend(plan.bulk_property_paths.iter().cloned());
    // Only the files this push sends matter here. Edits elsewhere in the
    // project stay pending in Live Sync and follow once this push lands.
    let validate_project = || -> Result<()> {
        let Some(expected_project) = expected_project.filter(|_| !later_edits_follow) else {
            return Ok(());
        };
        if let Some(changed) =
            snapshot_paths_match_disk(&project_root, &planned_paths, expected_project)?
        {
            bail!(
                "Project file {} changed while its Studio update was being prepared; retry the sync",
                project_root.join(changed).display()
            );
        }
        Ok(())
    };
    let staged = staged_context(context, stage, &push_args.project.src_root)?;
    let _selection = bound_context::select(&staged);
    pin_edit_runtime(&staged, bridge)?;
    let source_relative =
        project_relative_source_root(&push_args.project.project_root, &push_args.project.src_root)?;
    push_args
        .project
        .project_root
        .clone_from(&stage.project_root);
    push_args.project.src_root = stage.project_root.join(source_relative);
    push_args.paths.clear();
    push_args.changed_paths.clone_from(&plan.changed_paths);
    push_args.changed_paths_files.clear();
    push_args
        .target_settings_ids
        .clone_from(&plan.target_settings_ids);
    push_args.exact_target_ids = true;
    push_args.targets_extend_paths = true;
    push_args.link_project_root = Some(PathBuf::from(&context.root));
    push_args.target_settings_id_files.clear();
    push_args.target_properties.clear();
    push_args.verify_sources = true;
    push_args.upsert_instances_only = false;
    let initial_documents = prepared_documents
        .iter()
        .filter(|(service, _)| plan.initial_native_services.contains(*service))
        .map(|(service, document)| (service.clone(), Arc::clone(document)))
        .collect::<HashMap<_, _>>();
    #[cfg(all(test, any(windows, target_os = "macos")))]
    if let Some(result) =
        super::push_flow_tests::mutation(context, &push_args, &plan, &prepared_documents)
    {
        return result;
    }
    let mut generated = ProjectSnapshot::default();
    let summary = push_reconciled_editor_changes_with_warm_bridge(
        push_args,
        bridge,
        guard,
        PreparedEditorDocuments {
            documents: prepared_documents,
            native_services: plan.initial_native_services.clone(),
            virtual_files,
            ..PreparedEditorDocuments::default()
        },
        |changes| {
            amend_reconciled_changes(changes, plan)?;
            stage_native_bootstrap_services(changes, &initial_documents)
        },
        |changes| {
            let _span = crate::app::profile::span("staged settings writes redirected");
            generated = redirect_staged_settings_writes(
                changes,
                &stage.project_root,
                Path::new(&context.root),
                expected_project,
                &kept_stores,
            )?;
            Ok(())
        },
        validate_project,
    )?;
    if summary.get("skippedByReview").and_then(Value::as_bool) == Some(true) {
        return Err(SkippedPushReview.into());
    }
    let _span = crate::app::profile::span("imported documents released");
    rayon::spawn(move || {
        for document in initial_documents.into_values() {
            if let Some(document) = Arc::into_inner(document) {
                drop_settings_document(document);
            }
        }
    });
    Ok(StagedPushResult { generated, summary })
}

pub(crate) fn stage_native_bootstrap_services(
    changes: &mut EditorChangeSet,
    documents: &HashMap<String, Arc<SettingsBytecode>>,
) -> Result<()> {
    changes
        .instance_changes
        .retain(|change| !documents.contains_key(&change.service));
    for (service, document) in documents {
        if changes.native_property_documents.contains_key(service) {
            changes.instance_changes.push(EditorInstanceChange {
                service: service.clone(),
                mode: "reconcileService".into(),
                allow_deletes: true,
                instances: Vec::new(),
                preserve_instances: Vec::new(),
            });
        } else {
            // Only the import of a whole service reads the instances a
            // document left in its store file.
            anyhow::ensure!(
                !crate::settings::equivalence::holds_unread_instances(document),
                "The store of {service} was prepared for an import that does not take place; retry the push"
            );
            crate::editor::diff::append_editor_instance_reconcile(changes, document, service);
        }
    }
    Ok(())
}

pub(crate) fn redirect_staged_settings_writes(
    changes: &mut EditorChangeSet,
    staged_root: &Path,
    project_root: &Path,
    expected_project: Option<&ProjectSnapshot>,
    kept_stores: &HashSet<PathBuf>,
) -> Result<ProjectSnapshot> {
    let mut generated = ProjectSnapshot::default();
    for mut write in std::mem::take(&mut changes.settings_writes) {
        let relative = write
            .path
            .strip_prefix(staged_root)
            .with_context(|| {
                format!(
                    "Generated settings path {} is outside its reconciliation stage",
                    write.path.display()
                )
            })?
            .to_path_buf();
        let destination = project_root.join(&relative);
        // The staged document may already contain merged Studio data or aligned IDs.
        // Its hash guards the stage, not the original project we will publish into.
        let expected_hash = if let Some(project) = expected_project {
            match project.entries.get(&relative) {
                Some(SnapshotEntry::File(bytes)) => Some(Sha256::digest(bytes).into()),
                None => None,
                Some(_) => bail!("Settings path {} was not a file", destination.display()),
            }
        } else {
            write.expected_hash
        };
        if settings_file_hash(&destination)? != expected_hash {
            bail!(
                "Settings file {} changed while its Studio update was being prepared; retry the sync",
                destination.display()
            );
        }
        write.path = destination;
        write.expected_hash = expected_hash;
        let store = SnapshotEntry::File(write.store_bytes()?.into_owned());
        if !kept_stores.contains(&relative) {
            changes.settings_writes.push(write);
        }
        generated.entries.insert(relative, store);
    }
    Ok(generated)
}

pub(crate) fn amend_reconciled_changes(
    changes: &mut EditorChangeSet,
    mut plan: ReconcilePushPlan,
) -> Result<()> {
    if changes
        .instance_changes
        .iter()
        .any(|change| change.mode == "reconcileService")
    {
        bail!("Reconciliation cannot replace an entire Studio service");
    }
    plan.instance_deletes.append(&mut changes.instance_changes);
    changes.instance_changes = plan.instance_deletes;
    for change in &mut changes.instance_changes {
        for instance in &mut change.instances {
            if plan
                .in_place_instances
                .contains(&(change.service.clone(), instance.settings_id.clone()))
            {
                // This identity, class, name and parent already matched the
                // captured target. Keep its lookup anchor without an upsert.
                instance.anchor_only = true;
            }
            // Only an upsert creates; a removal of the same identity (a
            // replaced solid operation) must still find the old instance.
            if change.mode == "upsertInstances"
                && plan
                    .recreated_instances
                    .contains(&(change.service.clone(), instance.settings_id.clone()))
            {
                instance.recreate = true;
            }
            if let Some(previous) = plan
                .previous_class_names
                .get(&(change.service.clone(), instance.settings_id.clone()))
            {
                instance.previous_class_name = Some(previous.clone());
            }
            if let Some(previous) = plan
                .previous_paths
                .get(&(change.service.clone(), instance.settings_id.clone()))
            {
                instance.previous_path_segments = previous.path_segments.clone();
                instance.previous_path_ordinals = previous.path_ordinals.clone();
            }
            if let Some(identity) = plan
                .previous_identities
                .get(&(change.service.clone(), instance.settings_id.clone()))
            {
                instance.previous_settings_id = Some(identity.clone());
            }
        }
    }
    move_escaping_instances_before_deletes(&mut changes.instance_changes);
    for removal in plan.property_removals {
        if let Some(change) = changes.property_changes.iter_mut().find(|change| {
            change.service == removal.service
                && change.settings_id == removal.settings_id
                && change.path_segments == removal.path_segments
                && change.path_ordinals == removal.path_ordinals
        }) {
            change.reset_properties.extend(removal.reset_properties);
            change.deleted_attributes.extend(removal.deleted_attributes);
            change.reset_properties.sort();
            change.reset_properties.dedup();
            change.deleted_attributes.sort();
            change.deleted_attributes.dedup();
        } else {
            changes.property_changes.push(removal);
        }
    }
    for change in &mut changes.property_changes {
        if change.settings_id.as_ref().is_some_and(|id| {
            plan.attribute_only_instances
                .contains(&(change.service.clone(), id.clone()))
        }) {
            // These values already matched the captured Studio instance. An
            // attribute edit must not replay every property setter on that object.
            change.properties.clear();
            change.reset_properties.clear();
        }
    }
    changes
        .unchanged_native_root_properties
        .extend(plan.unchanged_native_root_properties);
    changes.strip_unchanged_native_root_properties();
    for change in &changes.property_changes {
        if let Some(id) = &change.settings_id
            && let Some(properties) = plan
                .geometry_properties
                .remove(&(change.service.clone(), id.clone()))
        {
            changes
                .geometry_readbacks
                .push(crate::editor::native_geometry::GeometryReadback {
                    service: change.service.clone(),
                    settings_id: id.clone(),
                    path_segments: change.path_segments.clone(),
                    path_ordinals: change.path_ordinals.clone(),
                    properties,
                });
        }
    }
    changes
        .property_changes
        .append(&mut plan.extra_property_changes);
    changes
        .bulk_property_patches
        .append(&mut plan.bulk_property_patches);
    changes.capture_before_terrain |= plan.capture_before_terrain;
    if changes.before_terrain_smooth.is_none() {
        changes.before_terrain_smooth = plan.before_terrain_smooth.take();
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn reconciliation_push_plan(
    studio: &ProjectSnapshot,
    merged: &ProjectSnapshot,
) -> Result<ReconcilePushPlan> {
    let mut paths = studio
        .entries
        .keys()
        .chain(merged.entries.keys())
        .cloned()
        .collect::<Vec<_>>();
    paths.sort();
    paths.dedup();

    let paths = paths.into_iter().collect::<HashSet<_>>();
    reconciliation_push_plan_for_paths_with_prepared_settings(
        studio,
        merged,
        &paths,
        &HashMap::new(),
        false,
        false,
    )
}

pub(crate) fn reconciliation_push_plan_for_paths_with_prepared_settings(
    studio: &ProjectSnapshot,
    merged: &ProjectSnapshot,
    paths: &HashSet<PathBuf>,
    prepared_settings: &HashMap<PathBuf, PreparedEditorSettingsChange>,
    bootstrap: bool,
    replace: bool,
) -> Result<ReconcilePushPlan> {
    let mut paths = paths.iter().cloned().collect::<Vec<_>>();
    paths.sort();

    // Select full-service imports before constructing individual insertion and
    // recreated-reference records that the import would immediately discard.
    let mut plan = ReconcilePushPlan {
        initial_native_services: if bootstrap {
            prepared_settings
                .iter()
                .filter(|(_, change)| {
                    !change.current.instances.is_empty()
                        && (replace || service_has_only_native_containers(&change.previous))
                })
                .map(|(path, change)| {
                    settings_service_name(path, &change.current, &change.previous)
                })
                .collect::<Result<_>>()?
        } else {
            HashSet::new()
        },
        ..Default::default()
    };
    for path in paths {
        let studio_entry = studio.entries.get(&path);
        let merged_entry = merged.entries.get(&path);
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(is_service_settings_file_name)
        {
            if let Some(prepared) = prepared_settings.get(&path) {
                if plan.before_terrain_smooth.is_none() {
                    plan.before_terrain_smooth = prepared.previous.instances.iter().find_map(|i| {
                        (i.class_name == "Terrain"
                            && !crate::settings::held::stands_unchanged(&i.properties))
                        .then(|| i.properties.get("SmoothGrid"))
                        .flatten()
                        .and_then(|v| {
                            base64::decode(
                                crate::settings::held::resolve(v).get("base64")?.as_str()?,
                            )
                            .ok()
                        })
                    });
                }
                let targets_before = plan.target_settings_ids.len();
                let phase = Instant::now();
                append_aligned_settings_push_plan(
                    &path,
                    &prepared.current,
                    &prepared.previous,
                    &mut plan,
                )?;
                log_reconcile_timing("incremental settings delta", phase);
                if plan.target_settings_ids.len() > targets_before {
                    plan.changed_paths.push(path);
                }
                continue;
            }
            let desired = settings_document(merged_entry)?;
            let observed = settings_document(studio_entry)?;
            if settings_documents_equivalent(&desired, &observed) {
                continue;
            }
            let targets_before = plan.target_settings_ids.len();
            append_settings_push_plan(&path, &desired, &observed, &mut plan)?;
            if plan.target_settings_ids.len() > targets_before {
                plan.changed_paths.push(path);
            }
        } else if !matches!(merged_entry, Some(SnapshotEntry::Directory))
            && (replace || !entries_equivalent(&path, studio_entry, merged_entry))
        {
            plan.changed_paths.push(path);
        }
    }
    append_recreated_reference_pushes(merged, prepared_settings, &mut plan)?;
    plan.changed_paths.sort();
    plan.changed_paths.dedup();
    plan.target_settings_ids.sort();
    plan.target_settings_ids.dedup();
    Ok(plan)
}

pub(crate) fn append_recreated_reference_pushes(
    desired: &ProjectSnapshot,
    prepared_settings: &HashMap<PathBuf, PreparedEditorSettingsChange>,
    plan: &mut ReconcilePushPlan,
) -> Result<()> {
    let _span = crate::app::profile::span("references to recreated instances");
    let targeted = plan
        .target_settings_ids
        .iter()
        .map(String::as_str)
        .collect::<HashSet<_>>();
    let mut recreated = plan
        .recreated_settings_ids
        .iter()
        .map(String::as_str)
        .collect::<HashSet<_>>();
    recreated.extend(
        plan.instance_deletes
            .iter()
            .flat_map(|change| &change.instances)
            .map(|instance| instance.settings_id.as_str())
            .filter(|settings_id| targeted.contains(settings_id)),
    );
    recreated.extend(
        plan.previous_class_names
            .keys()
            .map(|(_, settings_id)| settings_id.as_str()),
    );
    if recreated.is_empty() {
        return Ok(());
    }
    let stores = desired
        .entries
        .iter()
        .filter(|(path, _)| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(is_service_settings_file_name)
        })
        .collect::<Vec<_>>();
    // A store names another store's instance by its id, which its strings
    // then hold: one that holds none of them is not decoded. The stores are
    // looked through together and decoded one at a time.
    let read = (stores.par_iter())
        .map(|(path, entry)| {
            prepared_settings.contains_key(*path)
                || !matches!(entry, SnapshotEntry::File(bytes)
                    if !crate::settings::bytecode::may_name_any(bytes, &recreated))
        })
        .collect::<Vec<_>>();
    let mut referring = Vec::new();
    for ((path, entry), _) in stores.into_iter().zip(read).filter(|(_, read)| *read) {
        let mut decoded = None;
        let document = match prepared_settings.get(path) {
            Some(prepared) => &prepared.current,
            None => &*decoded.insert(settings_document(Some(entry))?),
        };
        // Full-service payloads already carry every outgoing reference, including
        // the serializer's post-apply exceptions. Only incremental services need
        // additional referrer selections when an identity is recreated elsewhere.
        let service = settings_service_name(path, document, document)?;
        if !plan.initial_native_services.contains(&service) {
            let ids = document
                .instances
                .par_iter()
                .filter(|instance| {
                    instance.class_name != "PackageLink"
                        && instance
                            .properties
                            .values()
                            .chain(instance.attributes.values())
                            .any(|value| value_references_any(value, &recreated))
                })
                .map(|instance| instance.settings_id.clone())
                .collect::<Vec<_>>();
            referring.push((path, service, ids));
        }
        if let Some(decoded) = decoded {
            drop_settings_document(decoded);
        }
    }
    for (path, service, ids) in referring {
        for id in ids {
            plan.changed_paths.push(path.clone());
            plan.target_settings_ids.push(id.clone());
            plan.attribute_only_instances.remove(&(service.clone(), id));
        }
    }
    Ok(())
}

pub(crate) fn value_references_any<S: std::borrow::Borrow<str> + Eq + std::hash::Hash>(
    value: &Value,
    settings_ids: &HashSet<S>,
) -> bool {
    match value {
        Value::Array(values) => values
            .iter()
            .any(|value| value_references_any(value, settings_ids)),
        Value::Object(object) => {
            let direct = object.get("_type").and_then(Value::as_str) == Some("Ref")
                && object
                    .get("settingsId")
                    .or_else(|| object.get("instanceId"))
                    .and_then(Value::as_str)
                    .is_some_and(|settings_id| settings_ids.contains(settings_id));
            direct
                || object
                    .values()
                    .any(|value| value_references_any(value, settings_ids))
        }
        _ => false,
    }
}

pub(crate) fn append_settings_push_plan(
    path: &Path,
    desired: &SettingsBytecode,
    observed: &SettingsBytecode,
    plan: &mut ReconcilePushPlan,
) -> Result<()> {
    let mut observed = observed.clone();
    let service = settings_service_name(path, desired, &observed)?;
    if !align_settings_ids_to_reference(desired, &mut observed) {
        bail!("Could not align Studio identities in {service}; Studio was not changed");
    }
    align_equivalent_values(desired, &mut observed);
    append_aligned_settings_push_plan(path, desired, &observed, plan)
}

/// A solid-model operation's geometry (its CSG tree, mesh, hull and the asset
/// it was built from) is engine data the plugin cannot write, so an operation
/// paired with one of different geometry cannot be edited into it in place.
fn solid_geometry_replaced(
    desired: &SettingsBytecode,
    desired_index: usize,
    observed: &SettingsBytecode,
    observed_index: usize,
) -> bool {
    let instance = &desired.instances[desired_index];
    let existing = &observed.instances[observed_index];
    // A direct child of the service root is re-imported through the additive
    // root path, which needs its name absent from Studio; such an operation
    // keeps the in-place path until that import can replace by identity.
    let nested = instance
        .parent_index
        .is_some_and(|parent| desired.instances[parent].parent_index.is_some());
    if !nested
        || instance.class_name != existing.class_name
        || !crate::rbx::encode::is_solid_model_operation(&instance.class_name)
    {
        return false;
    }
    crate::rbx::encode::engine_geometry_properties(&instance.class_name)
        .iter()
        .copied()
        .chain(["AssetId"])
        .any(|name| instance.properties.get(name) != existing.properties.get(name))
}

pub(crate) fn settings_service_name(
    path: &Path,
    desired: &SettingsBytecode,
    observed: &SettingsBytecode,
) -> Result<String> {
    desired
        .instances
        .iter()
        .chain(&observed.instances)
        .find(|instance| instance.parent_index.is_none())
        .map(|instance| instance.name.clone())
        .with_context(|| format!("{} has no service root", path.display()))
}

fn collect_unchanged_native_properties(
    instance: &crate::settings::bytecode::SettingsBytecodeInstance,
    observed: &crate::settings::bytecode::SettingsBytecodeInstance,
    database: &rbx_reflection::ReflectionDatabase,
) -> Vec<String> {
    let mut unchanged = instance
        .properties
        .iter()
        .filter(|(name, value)| {
            let unreadable = !matches!(name.as_str(), "Tags" | "Attributes")
                && crate::rbx::encode::rbx_property_descriptor(
                    database,
                    &instance.class_name,
                    name,
                )
                .is_some_and(|d| matches!(d.scriptability, rbx_reflection::Scriptability::None));
            (unreadable
                || crate::editor::native_roots::is_property(&instance.class_name, name)
                || crate::editor::native_geometry::is_mesh_geometry_property(
                    &instance.class_name,
                    name,
                ))
                && reconciliation_property_values_equal(
                    &instance.class_name,
                    name,
                    Some(value),
                    observed.properties.get(name.as_str()),
                )
        })
        .map(|(name, _)| name.clone())
        .collect::<Vec<_>>();
    let fidelity = crate::rbx::encode::stated_collision_fidelity;
    if !unchanged.iter().any(|name| name == "CollisionFidelity")
        && fidelity(&instance.properties) == fidelity(&observed.properties)
    {
        unchanged.push("CollisionFidelity".to_string());
    }
    unchanged
}

pub(crate) fn append_aligned_settings_push_plan(
    path: &Path,
    desired: &SettingsBytecode,
    observed: &SettingsBytecode,
    plan: &mut ReconcilePushPlan,
) -> Result<()> {
    let service = settings_service_name(path, desired, observed)?;
    let bootstrap = plan.initial_native_services.contains(&service);
    if bootstrap
        && let Some(root) = desired
            .instances
            .iter()
            .find(|instance| instance.parent_index.is_none())
    {
        // Keep collection explicitly targeted even when no retained field differs.
        // Newly inserted descendants are already covered by the binary import.
        plan.target_settings_ids.push(root.settings_id.clone());
    }
    let database = rbx_reflection_database::get()?;
    let (desired_by_id, observed_by_id) = rayon::join(
        || {
            desired
                .instances
                .iter()
                .enumerate()
                .map(|(index, instance)| (instance.settings_id.as_str(), index))
                .collect::<HashMap<_, _>>()
        },
        || {
            observed
                .instances
                .iter()
                .enumerate()
                .map(|(index, instance)| (instance.settings_id.as_str(), index))
                .collect::<HashMap<_, _>>()
        },
    );
    let mut pending_property_removals = Vec::new();

    struct InstanceDelta {
        desired_index: usize,
        observed_index: Option<usize>,
        reset_properties: Vec<String>,
        deleted_attributes: Vec<String>,
    }

    let instance_deltas = desired
        .instances
        .par_iter()
        .enumerate()
        .filter_map(|(desired_index, instance)| {
            if instance.class_name == "PackageLink" {
                return None;
            }
            let observed_index = observed_by_id.get(instance.settings_id.as_str()).copied();
            if observed_index.is_some_and(|observed_index| {
                is_reconciliation_protected_workspace_camera(observed, observed_index)
                    || settings_instances_equal(desired, desired_index, observed, observed_index)
            }) {
                return None;
            }
            if !bootstrap
                && let Some(observed_index) = observed_index
                && solid_geometry_replaced(desired, desired_index, observed, observed_index)
            {
                return Some(InstanceDelta {
                    desired_index,
                    observed_index: None,
                    reset_properties: Vec::new(),
                    deleted_attributes: Vec::new(),
                });
            }
            let Some(observed_index) = observed_index else {
                if bootstrap {
                    return None;
                }
                return Some(InstanceDelta {
                    desired_index,
                    observed_index: None,
                    reset_properties: Vec::new(),
                    deleted_attributes: Vec::new(),
                });
            };
            let observed_instance = &observed.instances[observed_index];
            let (reset_properties, deleted_attributes) =
                if observed_instance.class_name == instance.class_name {
                    (
                        observed_instance
                            .properties
                            .keys()
                            .filter(|name| {
                                name.as_str() != "ScriptGuid"
                                    && instance.parent_index.is_some()
                                    && crate::rbx::decode::property_has_serialized_form(
                                        database,
                                        &instance.class_name,
                                        name,
                                    )
                                    && !reconciliation_property_is_derived(name)
                                    // A field the files may leave out without saying
                                    // anything (InputSinkEnabled, the newer Lighting
                                    // fields) is never reset to a default.
                                    && !crate::settings::equivalence::capture_may_omit(
                                        &instance.class_name,
                                        name,
                                    )
                                    // Lighting states its clock through TimeOfDay; a
                                    // reset of ClockTime is answered with the same
                                    // value and fails verification.
                                    && !(instance.class_name == "Lighting"
                                        && name.as_str() == "ClockTime")
                                    // A union's triangle count is the engine's; Studio
                                    // refuses the write.
                                    && !(name.as_str() == "TriangleCount"
                                        && crate::rbx::encode::is_solid_model_operation(
                                            &instance.class_name
                                        ))
                                    // Resets obey the same capability rules as writes.
                                    // Engine-derived fields (for example cooked mesh
                                    // data after switching to Box) still participate
                                    // in the complete post-push verification.
                                    && !crate::editor::review::is_engine_managed_editor_property(
                                        &instance.class_name, name, database,
                                    )
                                    && !instance.properties.contains_key(*name)
                                    && !crate::rbx::encode::states_other_content_uri(
                                        &instance.class_name,
                                        name,
                                        &instance.properties,
                                    )
                                    // A store written with the legacy spelling
                                    // still states the script's enabled flag.
                                    && !(name.as_str() == "Enabled"
                                        && instance.properties.contains_key("Disabled"))
                            })
                            .cloned()
                            .collect(),
                        observed_instance
                            .attributes
                            .keys()
                            .filter(|name| !instance.attributes.contains_key(*name))
                            .cloned()
                            .collect(),
                    )
                } else {
                    (Vec::new(), Vec::new())
                };
            Some(InstanceDelta {
                desired_index,
                observed_index: Some(observed_index),
                reset_properties,
                deleted_attributes,
            })
        })
        .collect::<Vec<_>>();
    // A solid-model operation whose geometry changed is imported anew: its
    // Studio instance is removed below and the new one carries no previous
    // location, so Studio creates it instead of editing the old one.
    let replaced_geometry = instance_deltas
        .iter()
        .filter(|delta| delta.observed_index.is_none())
        .filter_map(|delta| {
            let id = desired.instances[delta.desired_index].settings_id.as_str();
            observed_by_id.get(id).map(|index| (id, *index))
        })
        .collect::<HashMap<_, _>>();
    // The aligned identity can have a different ordinal, even when its own
    // name and parent identity are unchanged. Preserve the observed paths for
    // exactly the upsert selection, including lookup-only ancestors/siblings.
    let previous_indices = if instance_deltas.is_empty() {
        Vec::new()
    } else {
        let filter = crate::editor::types::EditorPropertyFilter {
            settings_ids: instance_deltas
                .iter()
                .map(|delta| desired.instances[delta.desired_index].settings_id.clone())
                .collect(),
            ..Default::default()
        };
        let (_, mut selected) =
            crate::editor::diff::editor_target_indices(desired, &service, &filter);
        crate::editor::diff::expand_ambiguous_editor_siblings(desired, &mut selected);
        selected
            .iter()
            .filter_map(|index| {
                let id = desired.instances[*index].settings_id.as_str();
                if replaced_geometry.contains_key(id) {
                    return None;
                }
                observed_by_id.get(id).copied()
            })
            .collect()
    };
    for delta in instance_deltas {
        let instance = &desired.instances[delta.desired_index];
        plan.target_settings_ids.push(instance.settings_id.clone());
        let Some(observed_index) = delta.observed_index else {
            plan.recreated_settings_ids
                .insert(instance.settings_id.clone());
            plan.recreated_instances
                .insert((service.clone(), instance.settings_id.clone()));
            continue;
        };
        let observed_instance = &observed.instances[observed_index];
        if !bootstrap
            && instance.name == observed_instance.name
            && instance.class_name == observed_instance.class_name
            && settings_parent_id(desired, delta.desired_index)
                == settings_parent_id(observed, observed_index)
        {
            plan.in_place_instances
                .insert((service.clone(), instance.settings_id.clone()));
        }
        if plan
            .in_place_instances
            .contains(&(service.clone(), instance.settings_id.clone()))
            && reconciliation_maps_equal(
                &instance.class_name,
                &instance.properties,
                &observed_instance.properties,
            )
        {
            plan.attribute_only_instances
                .insert((service.clone(), instance.settings_id.clone()));
        } else if plan
            .in_place_instances
            .contains(&(service.clone(), instance.settings_id.clone()))
        {
            let unchanged =
                collect_unchanged_native_properties(instance, observed_instance, database);
            if !unchanged.is_empty() {
                plan.unchanged_native_root_properties
                    .insert((service.clone(), instance.settings_id.clone()), unchanged);
            }
        }
        let geometry =
            crate::editor::native_geometry::generated_properties(observed_instance, instance);
        if !geometry.is_empty() {
            plan.geometry_properties
                .insert((service.clone(), instance.settings_id.clone()), geometry);
        }
        if observed_instance.class_name != instance.class_name {
            plan.previous_class_names.insert(
                (service.clone(), instance.settings_id.clone()),
                observed_instance.class_name.clone(),
            );
        } else if !delta.reset_properties.is_empty() || !delta.deleted_attributes.is_empty() {
            pending_property_removals.push((
                delta.desired_index,
                delta.reset_properties,
                delta.deleted_attributes,
            ));
        }
    }

    if bootstrap {
        for (i, inst) in desired.instances.iter().enumerate() {
            let retained = inst.parent_index.is_none_or(|p| {
                let root = &desired.instances[p];
                root.parent_index.is_none()
                    && crate::roblox::services::is_engine_managed_container(
                        &root.class_name,
                        &inst.class_name,
                    )
            });
            if retained
                && let Some(&o) = observed_by_id.get(inst.settings_id.as_str())
                && inst.name == observed.instances[o].name
                && inst.class_name == observed.instances[o].class_name
                && settings_parent_id(desired, i) == settings_parent_id(observed, o)
            {
                let unchanged =
                    collect_unchanged_native_properties(inst, &observed.instances[o], database);
                if !unchanged.is_empty() {
                    plan.unchanged_native_root_properties
                        .insert((service.clone(), inst.settings_id.clone()), unchanged);
                }
            }
        }
    }

    if !previous_indices.is_empty() {
        let previous_paths =
            build_editor_instance_paths_for_indices(observed, &service, &previous_indices);
        for index in previous_indices {
            if let Some(path) = previous_paths.get(&index).cloned() {
                plan.previous_paths.insert(
                    (
                        service.clone(),
                        observed.instances[index].settings_id.clone(),
                    ),
                    path,
                );
            }
        }
    }

    if !pending_property_removals.is_empty() {
        let removal_indices = pending_property_removals
            .iter()
            .map(|(index, _, _)| *index)
            .collect::<Vec<_>>();
        let desired_paths =
            build_editor_instance_paths_for_indices(desired, &service, &removal_indices);
        for (desired_index, reset_properties, deleted_attributes) in pending_property_removals {
            let instance = &desired.instances[desired_index];
            let path_info = desired_paths
                .get(&desired_index)
                .cloned()
                .with_context(|| format!("Could not locate {} in {}", instance.name, service))?;
            plan.property_removals.push(EditorPropertyChange {
                service: service.clone(),
                settings_id: Some(instance.settings_id.clone()),
                path_segments: path_info.path_segments,
                path_ordinals: path_info.path_ordinals,
                class_name: instance.class_name.clone(),
                properties: Map::new(),
                reset_properties,
                attributes: Map::new(),
                deleted_attributes,
                attributes_complete: false,
            });
        }
    }

    let replaced_observed = replaced_geometry.values().copied().collect::<HashSet<_>>();
    let removed = observed
        .instances
        .iter()
        .enumerate()
        .filter(|(index, instance)| {
            instance.parent_index.is_some()
                && (!desired_by_id.contains_key(instance.settings_id.as_str())
                    || replaced_observed.contains(index))
                && !is_reconciliation_protected_workspace_camera(observed, *index)
                && !is_protected_engine_container(observed, *index)
        })
        .map(|(index, _)| index)
        .collect::<HashSet<_>>();
    if removed.is_empty() {
        return Ok(());
    }
    let root_removals = removed
        .iter()
        .copied()
        .filter(|index| {
            observed.instances[*index]
                .parent_index
                .is_none_or(|parent| !removed.contains(&parent))
        })
        .collect::<Vec<_>>();
    if root_removals.is_empty() {
        return Ok(());
    }
    let observed_paths =
        build_editor_instance_paths_for_indices(observed, &service, &root_removals);
    let mut descriptors = Vec::with_capacity(root_removals.len());
    let sibling_counts = editor_sibling_group_counts(observed);
    for index in root_removals {
        if observed.instances[index].class_name == "PackageLink" {
            bail!(
                "Reconciliation would remove PackageLink {} directly; Studio was not changed",
                observed.instances[index].name
            );
        }
        let path_info = observed_paths.get(&index).cloned().with_context(|| {
            format!(
                "Could not locate removed instance {} in {}",
                observed.instances[index].name, service
            )
        })?;
        descriptors.push(
            editor_instance_descriptor_from_path(
                observed,
                index,
                path_info.path_segments,
                path_info.path_ordinals,
                &sibling_counts,
            )
            .context("Failed to describe a reconciled instance removal")?,
        );
    }
    plan.instance_deletes.push(EditorInstanceChange {
        mode: "deleteInstances".to_string(),
        service,
        allow_deletes: false,
        instances: descriptors,
        preserve_instances: Vec::new(),
    });
    Ok(())
}

/// Records, for every previous path and every removal the plan names, the
/// identity Studio's capture gave that instance. The merge renames the
/// capture's identities to the files' but keeps its instance order, so the
/// capture is read beside the aligned document index by index. A capture
/// whose shape differs is skipped: the paths then stand alone.
pub(crate) fn attach_capture_identities(
    plan: &mut ReconcilePushPlan,
    studio: &ProjectSnapshot,
    prepared: &HashMap<PathBuf, PreparedEditorSettingsChange>,
) -> Result<()> {
    for (path, change) in prepared {
        let Some(entry) = studio.entries.get(path) else {
            continue;
        };
        let aligned = &change.previous;
        let service = settings_service_name(path, &change.current, aligned)?;
        let needs_identities = plan
            .previous_paths
            .keys()
            .any(|(path_service, _)| *path_service == service)
            || plan
                .instance_deletes
                .iter()
                .any(|delete| delete.service == service && !delete.instances.is_empty());
        if !needs_identities {
            continue;
        }
        let capture = match entry {
            SnapshotEntry::File(bytes) => SettingsBytecode::decode_structure(bytes)?,
            _ => settings_document(Some(entry))?,
        };
        let same_shape = capture.instances.len() == aligned.instances.len()
            && capture
                .instances
                .iter()
                .zip(&aligned.instances)
                .all(|(captured, aligned)| {
                    captured.class_name == aligned.class_name
                        && captured.name == aligned.name
                        && captured.parent_index == aligned.parent_index
                });
        if !same_shape {
            crate::app::output::log_global(
                3,
                format_args!(
                    "[renium] capture identities skipped for {}: capture shape differs from the aligned document",
                    path.display()
                ),
            );
            continue;
        }
        let index_by_id = aligned
            .instances
            .iter()
            .enumerate()
            .map(|(index, instance)| (instance.settings_id.as_str(), index))
            .collect::<HashMap<_, _>>();
        let identities = plan
            .previous_paths
            .keys()
            .filter(|(path_service, _)| *path_service == service)
            .filter_map(|key| {
                index_by_id
                    .get(key.1.as_str())
                    .map(|index| (key.clone(), capture.instances[*index].settings_id.clone()))
            })
            .collect::<Vec<_>>();
        crate::app::output::log_global(
            4,
            format_args!(
                "[renium] capture identities for {}: {} previous locations",
                path.display(),
                identities.len()
            ),
        );
        plan.previous_identities.extend(identities);
        for delete in plan
            .instance_deletes
            .iter_mut()
            .filter(|delete| delete.service == service)
        {
            for descriptor in &mut delete.instances {
                if let Some(index) = index_by_id.get(descriptor.settings_id.as_str()) {
                    descriptor.previous_settings_id =
                        Some(capture.instances[*index].settings_id.clone());
                }
            }
        }
    }
    Ok(())
}

/// A delete detaches the whole subtree, so an instance moving out of a
/// deleted subtree must move first or Studio can no longer identify it.
pub(crate) fn move_escaping_instances_before_deletes(
    instance_changes: &mut Vec<EditorInstanceChange>,
) {
    let mut deleted = HashMap::<String, HashSet<Vec<String>>>::new();
    for change in instance_changes.iter() {
        if change.mode == "deleteInstances" && !change.instances.is_empty() {
            let paths = deleted.entry(change.service.clone()).or_default();
            paths.extend(
                change
                    .instances
                    .iter()
                    .map(|instance| instance.path_segments.clone()),
            );
        }
    }
    if deleted.is_empty() {
        return;
    }
    // Every path a proper prefix of `path`, the shortest first.
    fn above(path: &[String]) -> impl Iterator<Item = &[String]> {
        (0..path.len()).map(move |length| &path[..length])
    }
    let mut escapes = Vec::new();
    for change in instance_changes.iter_mut() {
        if change.mode != "upsertInstances" {
            continue;
        }
        let Some(deleted) = deleted.get(&change.service) else {
            continue;
        };
        let leaving = change
            .instances
            .iter()
            .filter(|instance| {
                above(&instance.previous_path_segments).any(|path| deleted.contains(path))
            })
            .map(|instance| instance.settings_id.clone())
            .collect::<HashSet<_>>();
        if leaving.is_empty() {
            continue;
        }
        let mut at_path = HashMap::<&[String], Vec<&String>>::new();
        for instance in &change.instances {
            let at = at_path.entry(instance.path_segments.as_slice());
            at.or_default().push(&instance.settings_id);
        }
        let ancestors = change
            .instances
            .iter()
            .filter(|instance| leaving.contains(&instance.settings_id))
            .flat_map(|instance| above(&instance.path_segments))
            .filter_map(|path| at_path.get(path))
            .flatten()
            .map(|ancestor| (*ancestor).clone())
            .collect::<HashSet<_>>();
        let (escaping, mut staying): (Vec<_>, Vec<_>) =
            change.instances.drain(..).partition(|instance| {
                leaving.contains(&instance.settings_id) || ancestors.contains(&instance.settings_id)
            });
        // The entries that stay still place their own children under those
        // ancestors; a lookup-only copy keeps them resolvable by identity
        // instead of by a desired ordinal Studio may not share.
        staying.extend(
            escaping
                .iter()
                .filter(|instance| !leaving.contains(&instance.settings_id))
                .cloned()
                .map(|mut anchor| {
                    anchor.anchor_only = true;
                    anchor.recreate = false;
                    anchor
                }),
        );
        change.instances = staying;
        escapes.push(EditorInstanceChange {
            mode: "upsertInstances".to_string(),
            service: change.service.clone(),
            allow_deletes: false,
            instances: escaping,
            preserve_instances: Vec::new(),
        });
    }
    if escapes.is_empty() {
        return;
    }
    instance_changes
        .retain(|change| !change.instances.is_empty() || !change.preserve_instances.is_empty());
    escapes.append(instance_changes);
    *instance_changes = escapes;
}

fn file_bytes_equal(path: &Path, expected: &[u8]) -> Result<bool> {
    use std::io::Read;
    let mut file =
        fs::File::open(path).with_context(|| format!("Failed to read {}", path.display()))?;
    let mut buf = [0_u8; 64 * 1024];
    let mut offset = 0_usize;
    loop {
        let n = file
            .read(&mut buf)
            .with_context(|| format!("Failed to read {}", path.display()))?;
        if n == 0 {
            return Ok(offset == expected.len());
        }
        let end = offset + n;
        if end > expected.len() || buf[..n] != expected[offset..end] {
            return Ok(false);
        }
        offset = end;
    }
}

/// Checks whether the disk entries under `roots` still equal the corresponding
/// entries in `expected`, without allocating full file copies into RAM.
/// Returns `Ok(Some(first_diff_path))` on mismatch, `Ok(None)` when identical.
pub(crate) fn snapshot_paths_match_disk<'a>(
    root: &Path,
    roots: &[PathBuf],
    expected: &'a ProjectSnapshot,
) -> Result<Option<PathBuf>> {
    let planned = ScopeSet::new(roots);
    let mut expected_count = 0_usize;
    for path in expected.entries.keys() {
        if planned.contains(path) {
            expected_count += 1;
        }
    }
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
    let mut to_verify: Vec<(PathBuf, PathBuf, &[u8])> = Vec::new();
    let check_file = |seen: &mut BTreeSet<PathBuf>,
                      to_verify: &mut Vec<(PathBuf, PathBuf, &'a [u8])>,
                      relative: PathBuf,
                      path: PathBuf,
                      metadata: &fs::Metadata|
     -> Result<Option<PathBuf>> {
        if !seen.insert(relative.clone()) {
            return Ok(None);
        }
        let Some(SnapshotEntry::File(expected_bytes)) = expected.entries.get(&relative) else {
            return Ok(Some(relative));
        };
        let len = metadata.len();
        if len != expected_bytes.len() as u64 {
            return Ok(Some(relative));
        }
        to_verify.push((relative, path, expected_bytes.as_slice()));
        Ok(None)
    };
    let root_entries: Vec<(PathBuf, Option<fs::Metadata>)> = if roots.len() >= 64 {
        crate::snapshot::import::script_io_pool().install(|| {
            roots
                .par_iter()
                .filter(|relative_root| !derived_project_path(relative_root))
                .map(|relative_root| {
                    let path = root.join(relative_root);
                    match fs::symlink_metadata(&path) {
                        Ok(metadata) => Ok((relative_root.clone(), Some(metadata))),
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {
                            Ok((relative_root.clone(), None))
                        }
                        Err(error) => Err(error)
                            .with_context(|| format!("Failed to inspect {}", path.display())),
                    }
                })
                .collect::<Result<Vec<_>>>()
        })?
    } else {
        roots
            .iter()
            .filter(|relative_root| !derived_project_path(relative_root))
            .map(|relative_root| {
                let path = root.join(relative_root);
                match fs::symlink_metadata(&path) {
                    Ok(metadata) => Ok((relative_root.clone(), Some(metadata))),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        Ok((relative_root.clone(), None))
                    }
                    Err(error) => {
                        Err(error).with_context(|| format!("Failed to inspect {}", path.display()))
                    }
                }
            })
            .collect::<Result<Vec<_>>>()?
    };
    for (relative_root, metadata) in root_entries {
        let Some(metadata) = metadata else {
            continue;
        };
        let path = root.join(&relative_root);
        if metadata.file_type().is_symlink() {
            if seen.insert(relative_root.clone()) {
                let entry = SnapshotEntry::Symlink {
                    target: fs::read_link(&path)?,
                    directory: fs::metadata(&path).is_ok_and(|target| target.is_dir()),
                };
                if expected.entries.get(&relative_root) != Some(&entry) {
                    return Ok(Some(relative_root));
                }
            }
            continue;
        }
        if metadata.is_file() {
            if let Some(diff) =
                check_file(&mut seen, &mut to_verify, relative_root, path, &metadata)?
            {
                return Ok(Some(diff));
            }
            continue;
        }
        if !metadata.is_dir() {
            bail!("Unsupported project entry {}", path.display());
        }
        for entry in WalkDir::new(&path).follow_links(false) {
            let entry = entry?;
            let relative = entry.path().strip_prefix(root)?.to_path_buf();
            if derived_project_path(&relative) {
                continue;
            }
            if entry.file_type().is_dir() {
                if seen.insert(relative.clone())
                    && expected.entries.get(&relative) != Some(&SnapshotEntry::Directory)
                {
                    return Ok(Some(relative));
                }
            } else if entry.file_type().is_file() {
                let meta = fs::symlink_metadata(entry.path())?;
                if let Some(diff) = check_file(
                    &mut seen,
                    &mut to_verify,
                    relative,
                    entry.into_path(),
                    &meta,
                )? {
                    return Ok(Some(diff));
                }
            } else if entry.file_type().is_symlink() && seen.insert(relative.clone()) {
                let sym = SnapshotEntry::Symlink {
                    target: fs::read_link(entry.path())?,
                    directory: fs::metadata(entry.path()).is_ok_and(|target| target.is_dir()),
                };
                if expected.entries.get(&relative) != Some(&sym) {
                    return Ok(Some(relative));
                }
            }
        }
    }
    if seen.len() != expected_count {
        for path in expected.entries.keys() {
            if planned.contains(path) && !seen.contains(path) {
                return Ok(Some(path.clone()));
            }
        }
    }
    let mismatch = crate::snapshot::import::script_io_pool().install(|| {
        to_verify
            .into_par_iter()
            .map(
                |(relative, path, expected_bytes)| -> Result<Option<PathBuf>> {
                    Ok((!file_bytes_equal(&path, expected_bytes)?).then_some(relative))
                },
            )
            .try_reduce(|| None, |a, b| Ok(a.or(b)))
    })?;
    Ok(mismatch)
}

#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
enum WalkedEntryKind {
    Directory,
    File(u64),
    Symlink,
}

struct WalkedEntry {
    relative: PathBuf,
    path: PathBuf,
    kind: WalkedEntryKind,
}

fn walk_dir_entries_parallel(root: &Path, dir: &Path) -> Result<Vec<WalkedEntry>> {
    let mut results = Vec::new();
    let root_rel = dir.strip_prefix(root)?.to_path_buf();
    if !derived_project_path(&root_rel) {
        results.push(WalkedEntry {
            relative: root_rel,
            path: dir.to_path_buf(),
            kind: WalkedEntryKind::Directory,
        });
    }
    let mut frontier = vec![dir.to_path_buf()];
    while !frontier.is_empty() {
        let level = crate::snapshot::import::script_io_pool().install(|| {
            frontier
                .par_iter()
                .map(|folder| -> Result<(Vec<WalkedEntry>, Vec<PathBuf>)> {
                    let mut entries = Vec::new();
                    let mut subdirs = Vec::new();
                    for entry in fs::read_dir(folder)
                        .with_context(|| format!("Failed to read directory {}", folder.display()))?
                    {
                        let entry = entry?;
                        let path = entry.path();
                        let relative = path.strip_prefix(root)?.to_path_buf();
                        if derived_project_path(&relative) {
                            continue;
                        }
                        let file_type = entry.file_type()?;
                        if file_type.is_symlink() {
                            entries.push(WalkedEntry {
                                relative,
                                path,
                                kind: WalkedEntryKind::Symlink,
                            });
                        } else if file_type.is_dir() {
                            subdirs.push(path.clone());
                            entries.push(WalkedEntry {
                                relative,
                                path,
                                kind: WalkedEntryKind::Directory,
                            });
                        } else if file_type.is_file() {
                            let meta = fs::symlink_metadata(&path)?;
                            entries.push(WalkedEntry {
                                relative,
                                path,
                                kind: WalkedEntryKind::File(meta.len()),
                            });
                        }
                    }
                    Ok((entries, subdirs))
                })
                .collect::<Result<Vec<_>>>()
        })?;
        frontier = Vec::new();
        for (mut entries, subdirs) in level {
            results.append(&mut entries);
            frontier.extend(subdirs);
        }
    }
    Ok(results)
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn snapshot_matches_disk(
    root: &Path,
    roots: &[PathBuf],
    expected: &ProjectSnapshot,
) -> Result<bool> {
    snapshot_matches_disk_entries(root, roots, expected, expected.entries.len())
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn snapshot_matches_disk_subset(
    root: &Path,
    roots: &[PathBuf],
    expected: &ProjectSnapshot,
) -> Result<bool> {
    let scope = ScopeSet::new(roots);
    let expected_count = expected
        .entries
        .keys()
        .filter(|path| scope.contains(path))
        .count();
    snapshot_matches_disk_entries(root, roots, expected, expected_count)
}

#[cfg(any(windows, target_os = "macos"))]
fn snapshot_matches_disk_entries(
    root: &Path,
    roots: &[PathBuf],
    expected: &ProjectSnapshot,
    expected_count: usize,
) -> Result<bool> {
    let mut seen: HashSet<PathBuf> = HashSet::with_capacity(expected.entries.len());
    let mut seen_non_file = 0_usize;
    let mut to_verify: Vec<(PathBuf, &[u8])> = Vec::new();
    let mut check_file =
        |seen: &mut HashSet<PathBuf>, relative: PathBuf, path: PathBuf, len: u64| -> Result<bool> {
            if !seen.insert(relative.clone()) {
                return Ok(true);
            }
            let Some(SnapshotEntry::File(expected_bytes)) = expected.entries.get(&relative) else {
                return Ok(false);
            };
            if len != expected_bytes.len() as u64 {
                return Ok(false);
            }
            to_verify.push((path, expected_bytes.as_slice()));
            Ok(true)
        };
    for relative_root in roots {
        if derived_project_path(relative_root) {
            continue;
        }
        let path = root.join(relative_root);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("Failed to inspect {}", path.display()));
            }
        };
        if metadata.file_type().is_symlink() {
            if !seen.insert(relative_root.clone()) {
                continue;
            }
            let entry = SnapshotEntry::Symlink {
                target: fs::read_link(&path)?,
                directory: fs::metadata(&path).is_ok_and(|target| target.is_dir()),
            };
            if expected.entries.get(relative_root) != Some(&entry) {
                return Ok(false);
            }
            seen_non_file += 1;
            continue;
        }
        if metadata.is_file() {
            if !check_file(&mut seen, relative_root.clone(), path, metadata.len())? {
                return Ok(false);
            }
            continue;
        }
        if !metadata.is_dir() {
            bail!("Unsupported project entry {}", path.display());
        }
        for entry in walk_dir_entries_parallel(root, &path)? {
            match entry.kind {
                WalkedEntryKind::Directory => {
                    if !seen.insert(entry.relative.clone()) {
                        continue;
                    }
                    if expected.entries.get(&entry.relative) != Some(&SnapshotEntry::Directory) {
                        return Ok(false);
                    }
                    seen_non_file += 1;
                }
                WalkedEntryKind::File(len) => {
                    if !check_file(&mut seen, entry.relative, entry.path, len)? {
                        return Ok(false);
                    }
                }
                WalkedEntryKind::Symlink => {
                    if !seen.insert(entry.relative.clone()) {
                        continue;
                    }
                    let sym = SnapshotEntry::Symlink {
                        target: fs::read_link(&entry.path)?,
                        directory: fs::metadata(&entry.path).is_ok_and(|target| target.is_dir()),
                    };
                    if expected.entries.get(&entry.relative) != Some(&sym) {
                        return Ok(false);
                    }
                    seen_non_file += 1;
                }
            }
        }
    }
    if seen_non_file + to_verify.len() != expected_count {
        return Ok(false);
    }
    crate::snapshot::import::script_io_pool().install(|| {
        to_verify
            .into_par_iter()
            .try_fold(
                || true,
                |acc, (path, expected_bytes)| -> Result<bool> {
                    if !acc {
                        return Ok(false);
                    }
                    file_bytes_equal(&path, expected_bytes)
                },
            )
            .try_reduce(|| true, |a, b| Ok(a && b))
    })
}

pub(crate) fn capture_snapshot(root: &Path, roots: &[PathBuf]) -> Result<ProjectSnapshot> {
    let mut entries = BTreeMap::new();
    let mut files = Vec::new();
    for relative_root in roots {
        if derived_project_path(relative_root) {
            continue;
        }
        let path = root.join(relative_root);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("Failed to inspect {}", path.display()));
            }
        };
        if metadata.file_type().is_symlink() {
            entries.insert(
                relative_root.clone(),
                SnapshotEntry::Symlink {
                    target: fs::read_link(&path)?,
                    directory: fs::metadata(&path).is_ok_and(|target| target.is_dir()),
                },
            );
            continue;
        }
        if metadata.is_file() {
            files.push((relative_root.clone(), path));
            continue;
        }
        if !metadata.is_dir() {
            bail!("Unsupported project entry {}", path.display());
        }
        for entry in walk_dir_entries_parallel(root, &path)? {
            match entry.kind {
                WalkedEntryKind::Directory => {
                    entries.insert(entry.relative, SnapshotEntry::Directory);
                }
                WalkedEntryKind::File(_) => {
                    files.push((entry.relative, entry.path));
                }
                WalkedEntryKind::Symlink => {
                    entries.insert(
                        entry.relative,
                        SnapshotEntry::Symlink {
                            target: fs::read_link(&entry.path)?,
                            directory: fs::metadata(&entry.path)
                                .is_ok_and(|target| target.is_dir()),
                        },
                    );
                }
            }
        }
    }
    let contents = crate::snapshot::import::script_io_pool().install(|| {
        files
            .into_par_iter()
            .map(|(relative, path)| Ok((relative, SnapshotEntry::File(fs::read(path)?))))
            .collect::<Result<Vec<_>>>()
    })?;
    entries.extend(contents);
    Ok(ProjectSnapshot { entries })
}

#[cfg(test)]
mod review_threshold_tests {
    use super::*;
    use crate::cli::{BridgeConnectionArgs, ProjectSourceArgs};
    use crate::studio::bridge::routing_tests::{connect, edit_info, fixture};
    use std::thread;
    use tungstenite::{Message, WebSocket, protocol::Role};

    #[test]
    fn a_staged_push_reviews_against_the_authored_projects_threshold() {
        // Pinning the staged context selects it process-wide; keep this isolated.
        if std::env::var_os("RENIUM_TEST_STAGED_REVIEW").is_none() {
            let status = crate::system::tools::hidden_command(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "automation::reconcile::push_plan::review_threshold_tests::a_staged_push_reviews_against_the_authored_projects_threshold",
                ])
                .env("RENIUM_TEST_STAGED_REVIEW", "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let root = crate::tests::support::temp_dir("staged-review-threshold");
        fs::write(
            root.join("renium.project.jsonc"),
            r#"{"schemaVersion":1,"sourceRoot":"src","tree":{}}"#,
        )
        .unwrap();
        let script = PathBuf::from("src/ServerScriptService/Main.server.luau");
        fs::create_dir_all(root.join("src/ServerScriptService")).unwrap();
        fs::write(root.join(&script), "return 1").unwrap();
        fs::create_dir_all(root.join(".renium")).unwrap();
        fs::write(
            root.join(".renium").join("config.json"),
            r#"{"schemaVersion":1,"liveSync":{"changesThreshold":0}}"#,
        )
        .unwrap();
        let studio = capture_snapshot(&root, &[PathBuf::from("src")]).unwrap();
        fs::write(root.join(&script), "return 2").unwrap();
        let merged = capture_snapshot(&root, &[PathBuf::from("src")]).unwrap();
        let plan = reconciliation_push_plan(&studio, &merged).unwrap();
        assert_eq!(plan.changed_paths, std::slice::from_ref(&script));
        let stage = ExportProjectStage::create(
            &root,
            &root.join("src"),
            &["ServerScriptService".to_string()],
        )
        .unwrap();
        apply_snapshot_paths(
            &stage.project_root,
            &plan.changed_paths.iter().cloned().collect(),
            &merged,
        )
        .unwrap();
        assert!(
            !stage
                .project_root
                .join(".renium")
                .join("config.json")
                .exists(),
            "the stage carries no place configuration"
        );
        let context = BoundContext {
            id: 1,
            initialized: true,
            project: root.display().to_string(),
            root: root.display().to_string(),
            experience: root.display().to_string(),
            source: root.join("src").display().to_string(),
            resource_lease: None,
            place_id: Some(20),
            game_id: Some(10),
            selector: String::new(),
            runtime_id: Some("staged-review".into()),
            plugin_build: None,
            fingerprint: String::new(),
        };
        let bridge = fixture();
        let stream = connect(&bridge, 0, edit_info("staged-review", 20));
        let reviews = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&reviews);
        let plugin = thread::spawn(move || {
            let mut socket = WebSocket::from_raw_socket(stream, Role::Client, None);
            while let Ok(message) = socket.read() {
                let Message::Text(text) = message else {
                    continue;
                };
                let request: Value = serde_json::from_str(&text).unwrap();
                let result = match request["method"].as_str().unwrap() {
                    "getLiveSourceBatch" => json!({
                        "rows": [{ "index": 0, "source": "return 1", "className": "Script" }]
                    }),
                    "getEditorMutationPackages" => json!({ "packages": [] }),
                    "requestEditorPushReview" => {
                        seen.lock().unwrap().push(request["params"].clone());
                        json!({ "required": true, "reviewId": "studio-1" })
                    }
                    "getEditorPushReviewDecision" => {
                        json!({ "decided": true, "decision": "skip" })
                    }
                    _ => json!({}),
                };
                let answer = json!({ "id": request["id"], "ok": true, "result": result });
                if socket
                    .send(Message::Text(answer.to_string().into()))
                    .is_err()
                {
                    break;
                }
            }
        });
        let args = PushEditorChangesArgs::new(
            ProjectSourceArgs {
                project_root: root.clone(),
                src_root: PathBuf::from("src"),
            },
            BridgeConnectionArgs::local(0.1),
        );
        let skipped = push_staged_project(
            &context,
            &stage,
            &bridge,
            StagedPushRequest {
                plan,
                prepared_documents: HashMap::new(),
                virtual_files: None,
                guard: None,
                args,
                expected_project: None,
                later_edits_follow: true,
                kept_stores: HashSet::new(),
            },
        );
        let Err(skipped) = skipped else {
            panic!("a skipped review must not apply the staged push")
        };
        assert!(skipped.is::<SkippedPushReview>());
        assert!(
            format!("{skipped:#}").contains("skipped at the Studio review"),
            "{skipped:#}"
        );
        {
            let reviews = reviews.lock().unwrap();
            assert_eq!(reviews.len(), 1, "{reviews:?}");
            assert!(
                reviews[0]["changeCount"]
                    .as_u64()
                    .is_some_and(|count| count >= 1)
            );
            assert_eq!(
                reviews[0]["changesThreshold"],
                json!(0),
                "the authored place configuration decides the review: {}",
                reviews[0]
            );
        }
        drop(stage);
        drop(bridge);
        plugin.join().unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn snapshot_matches_disk_handles_nested_roots_without_hiding_missing_files() -> Result<()> {
        let root = crate::tests::support::temp_dir("nested-snapshot-matches-disk");
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = fs::remove_dir_all(&root);
        });
        fs::create_dir_all(root.join("src/Workspace"))?;
        fs::create_dir_all(root.join("src/ServerStorage"))?;
        fs::write(root.join("src/Workspace/a.luau"), "return 1")?;
        fs::write(root.join("src/ServerStorage/b.luau"), "return 2")?;
        let expected = capture_snapshot(&root, &[PathBuf::from("src")])?;
        fs::remove_dir_all(root.join("src/ServerStorage"))?;
        assert!(
            !snapshot_matches_disk(
                &root,
                &[PathBuf::from("src"), PathBuf::from("src/Workspace")],
                &expected,
            )?,
            "nested roots must not double-count entries and hide missing files"
        );
        Ok(())
    }

    #[test]
    fn bootstrap_retained_container_strips_unchanged_unreadable_defaults_only() -> Result<()> {
        let mut desired_props = Map::new();
        desired_props.insert("Gravity".to_string(), json!(120.0));
        desired_props.insert(
            "PrimalPhysicsSolver".to_string(),
            json!({"_type": "EnumItem", "enumType": "Enum.PrimalPhysicsSolver", "name": "Default", "value": 0}),
        );
        desired_props.insert(
            "StreamingIntegrityMode".to_string(),
            json!({"_type": "EnumItem", "enumType": "Enum.StreamingIntegrityMode", "name": "MinimumRadiusPause", "value": 2}),
        );
        let desired = SettingsBytecode {
            version: 1,
            instances: vec![crate::settings::bytecode::SettingsBytecodeInstance {
                settings_id: "ws-root".to_string(),
                name: "Workspace".to_string(),
                class_name: "Workspace".to_string(),
                parent_index: None,
                properties: desired_props.clone(),
                attributes: Map::new(),
            }],
        };
        let observed = SettingsBytecode {
            version: 1,
            instances: vec![crate::settings::bytecode::SettingsBytecodeInstance {
                settings_id: "ws-root".to_string(),
                name: "Workspace".to_string(),
                class_name: "Workspace".to_string(),
                parent_index: None,
                properties: Map::from_iter([("Gravity".to_string(), json!(196.2))]),
                attributes: Map::new(),
            }],
        };
        let mut plan = ReconcilePushPlan {
            initial_native_services: HashSet::from(["Workspace".to_string()]),
            ..Default::default()
        };
        append_aligned_settings_push_plan(
            Path::new("instances/Workspace.renium"),
            &desired,
            &observed,
            &mut plan,
        )?;
        let mut changes = crate::editor::types::EditorChangeSet {
            property_changes: vec![crate::editor::types::EditorPropertyChange {
                service: "Workspace".to_string(),
                settings_id: Some("ws-root".to_string()),
                class_name: "Workspace".to_string(),
                properties: desired_props,
                ..Default::default()
            }],
            unchanged_native_root_properties: plan.unchanged_native_root_properties,
            ..Default::default()
        };
        changes.strip_unchanged_native_root_properties();
        let remaining = &changes.property_changes[0].properties;
        assert!(!remaining.contains_key("PrimalPhysicsSolver"));
        assert!(remaining.contains_key("StreamingIntegrityMode"));
        assert!(remaining.contains_key("Gravity"));
        Ok(())
    }
}
