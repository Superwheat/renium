use super::*;

#[test]
fn a_service_field_the_push_never_sends_is_not_demanded_from_studio() {
    let root = |class: &str| {
        SettingsBytecodeInstance::new("root".into(), class.into(), class.into(), None)
    };
    let one = |name: &str, value: Value| Map::from_iter([(name.to_string(), value)]);
    let none = Map::new();
    for (service, name, value) in [
        ("Lighting", "Outlines", json!(false)),
        ("StarterGui", "ResetPlayerGuiOnSpawn", json!(false)),
        ("Workspace", "Wind", json!(3.0)),
    ] {
        let (root, files) = (root(service), one(name, value));
        assert!(expected_map_mismatch(&files, &none, true, &root).is_none());
        assert!(changed_map_mismatch(&none, &files, &none, true, &root).is_none());
    }
    let lighting = root("Lighting");
    let [off, on] = [false, true].map(|value| one("Outlines", json!(value)));
    assert!(changed_map_mismatch(&none, &off, &on, true, &lighting).is_some());
    let brightness = one("Brightness", json!(3.0));
    assert!(changed_map_mismatch(&none, &brightness, &none, true, &lighting).is_some());
}

#[test]
fn a_scope_set_holds_its_scopes_and_what_is_below_them() {
    let mut rng = crate::tests::support::SimRng(7);
    let mut path = || -> PathBuf {
        let names = 0..1 + rng.below(3);
        let name = |_| ["a", "a b", "a.b", "a-b", "B"][rng.below(5)];
        names.map(name).collect()
    };
    for size in (0..6).cycle().take(600) {
        let scopes = (0..size).map(|_| path()).collect::<Vec<_>>();
        let asked = path();
        let below = scopes.iter().any(|scope| asked.starts_with(scope));
        let held = ScopeSet::new(&scopes).contains(&asked);
        assert_eq!(held, below, "{asked:?} in {scopes:?}");
    }
}

/// A merge reads the rows alone that differ, also where the files got another
/// instance; the whole stores only where an id names one of another class.
#[test]
fn a_merge_reads_the_whole_stores_only_where_an_id_went_to_another_class() -> Result<()> {
    let store = |more: Option<(&str, &str)>| {
        let mut document = twin_document();
        let kept = twin_add(
            &mut document,
            0,
            "Kept",
            "Part",
            json!({"Transparency": 0.5}),
        );
        document.instances[kept].settings_id = "editor-kept".into();
        if let Some((id, class)) = more {
            let new = twin_add(&mut document, 0, "New", class, json!({}));
            document.instances[new].settings_id = id.into();
            if id == "editor-kept" {
                document.instances.remove(kept);
            }
        }
        anyhow::Ok(encode_settings_bytecode(&document)?)
    };
    let base = store(None)?;
    for (files, reads_rows) in [
        (base.clone(), true),
        (store(Some(("editor-new", "Folder")))?, true),
        (store(Some(("editor-kept", "Folder")))?, false),
    ] {
        let sides = [&base, &files, &base].map(|side| SnapshotEntry::file(side.clone()));
        let read = super::unlike_rows::unlike_rows(sides.each_ref().map(Some), None, None)?;
        assert_eq!(read.is_some(), reads_rows);
    }
    assert!(super::unlike_rows::with_values_of(&base, &base)?.is_none());
    Ok(())
}

fn twin_document() -> SettingsBytecode {
    SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![SettingsBytecodeInstance::new(
            "root".into(),
            "Workspace".into(),
            "Workspace".into(),
            None,
        )],
    }
}

fn twin_add(
    document: &mut SettingsBytecode,
    parent: usize,
    name: &str,
    class: &str,
    properties: Value,
) -> usize {
    let index = document.instances.len();
    let mut instance = SettingsBytecodeInstance::new(
        format!("editor-{index}"),
        name.into(),
        class.into(),
        Some(parent),
    );
    instance.properties = properties.as_object().unwrap().clone();
    document.instances.push(instance);
    index
}

fn twin_ref(document: &SettingsBytecode, index: usize) -> Value {
    json!({"_type":"Ref", "settingsId":document.instances[index].settings_id})
}

fn twin_observation(editor: &SettingsBytecode) -> SettingsBytecode {
    let children = crate::settings::tree::settings_children_by_parent(editor);
    let mut pending = vec![0];
    let mut order = Vec::new();
    while let Some(index) = pending.pop() {
        order.push(index);
        pending.extend(&children[index]); // LIFO reverses every sibling list.
    }
    let mut positions = vec![0; order.len()];
    for (new, &old) in order.iter().enumerate() {
        positions[old] = new;
    }
    let ids = editor
        .instances
        .iter()
        .map(|instance| {
            (
                instance.settings_id.clone(),
                format!("studio-{}", instance.settings_id),
            )
        })
        .collect::<HashMap<_, _>>();
    let instances = order
        .iter()
        .map(|&index| {
            let mut instance = editor.instances[index].clone();
            instance.parent_index = instance.parent_index.map(|parent| positions[parent]);
            instance.settings_id = ids[&instance.settings_id].clone();
            remap_record_reference_ids(&mut instance.properties, &ids, None);
            remap_record_reference_ids(&mut instance.attributes, &ids, None);
            instance
        })
        .collect();
    SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances,
    }
}

fn twin_align(editor: &mut SettingsBytecode, studio: &mut SettingsBytecode) -> Vec<String> {
    let mut conflicts = ConflictLog::new(ConflictPreference::None);
    let _ = align_first_pairing(
        Path::new("instances/Workspace.renium"),
        editor,
        studio,
        &mut Default::default(),
        &mut conflicts,
    );
    conflicts
        .open()
        .iter()
        .map(|conflict| conflict.detail.clone())
        .collect()
}

fn assert_twin_ids_unique(document: &SettingsBytecode) {
    assert_eq!(
        document.instances.len(),
        document
            .instances
            .iter()
            .map(|instance| &instance.settings_id)
            .collect::<HashSet<_>>()
            .len()
    );
}

#[test]
fn first_pairing_twins_reference_failure_rolls_back_the_entire_subtree() {
    let mut editor = twin_document();
    let left = twin_add(&mut editor, 0, "Left", "Part", json!({}));
    let right = twin_add(&mut editor, 0, "Right", "Part", json!({}));
    for class in ["Part", "Folder"] {
        let reference = twin_ref(&editor, left);
        let model = twin_add(
            &mut editor,
            0,
            "Garage",
            "Model",
            json!({"PrimaryPart":reference}),
        );
        twin_add(&mut editor, model, "Child", class, json!({}));
    }
    let mut studio = twin_observation(&editor);
    let target_id = format!("studio-{}", editor.instances[right].settings_id);
    for instance in studio
        .instances
        .iter_mut()
        .filter(|instance| instance.name == "Garage")
    {
        instance.properties.insert(
            "PrimaryPart".into(),
            json!({"_type":"Ref","settingsId":target_id}),
        );
    }
    let resolved = pairing::twins::resolve(&editor, &studio);
    let matched = resolved.partners.iter().flatten().collect::<Vec<_>>();
    assert_eq!(matched.len(), matched.iter().collect::<HashSet<_>>().len());
    assert!(
        resolved.partners.iter().any(Option::is_none),
        "different-class positional children stay unmatched"
    );
    let conflicts = twin_align(&mut editor, &mut studio);
    assert!(
        conflicts
            .iter()
            .any(|conflict| conflict.contains("different classes")),
        "{conflicts:?}"
    );
    assert_twin_ids_unique(&studio);
}

#[test]
fn load_record_drops_a_baseline_whose_packs_are_missing() -> Result<()> {
    let root = crate::tests::support::temp_dir("missing-packs");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("src/A.luau"), b"return 1")?;
    let context = BoundContext {
        id: 1,
        initialized: true,
        project: root
            .join("renium.project.jsonc")
            .to_string_lossy()
            .into_owned(),
        root: root.to_string_lossy().into_owned(),
        experience: String::new(),
        source: root.join("src").to_string_lossy().into_owned(),
        resource_lease: None,
        place_id: None,
        game_id: None,
        selector: String::new(),
        runtime_id: None,
        plugin_build: None,
        fingerprint: String::new(),
    };
    let snapshot = capture_snapshot(&root, &[PathBuf::from("src")])?;
    let mut record = PairRecord {
        version: RECORD_VERSION,
        identity: PairIdentity {
            experience: root.to_string_lossy().into_owned(),
            project: root.to_string_lossy().into_owned(),
            fingerprint: String::new(),
            game_id: None,
            place_id: None,
            local_file: None,
        },
        mode: PairMode::Reconcile,
        conflict_preference: ConflictPreference::None,
        runtime_settings: Map::new(),
        baseline: Some(store::StoredSnapshot::write(&root, "pair", &snapshot)?),
        head: None,
        conflicts: Arc::default(),
        resolution_required: false,
        last_runtime_id: None,
        local_file_stamp: None,
        local_file_digest: None,
        studio_checkpoint: Some(StudioCheckpoint {
            runtime_id: "runtime".into(),
            change_tracker_version: 4,
            seq: 7,
            service_generations: BTreeMap::new(),
        }),
        differences: Vec::new(),
        studio_differs: false,
    };
    // Studio that holds what no file can say does not hold the last sync.
    for studio_differs in [true, false] {
        record.studio_differs = studio_differs;
        write_record(&context, "pair", &record)?;
        let intact = load_record(&context, "pair")?.unwrap();
        assert!(intact.baseline.is_some());
        assert_eq!(intact.synced_checkpoint().is_none(), studio_differs);
    }
    // A listed record may be gone when it is read: a sync settles beside this.
    // The one of the pair is older, also for a clock that stands for some ms.
    fs::File::options()
        .write(true)
        .open(record_path(&context, "pair"))?
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(1))?;
    #[cfg(unix)]
    for name in ["pair.pull.rmp", "gone.rmp"] {
        let gone = root.join(".renium/reconcile").join(name);
        std::os::unix::fs::symlink("nowhere", &gone)?;
        saved_pair_identities(&root, &root).context(name)?;
        import_guard(&root).context(name)?;
        let latest = latest_sync(&root).context(name)?;
        assert_eq!(latest.is_some(), name == "pair.pull.rmp");
        fs::remove_file(gone)?;
    }
    let recorded = || {
        let path = PathBuf::from("src/A.luau");
        recorded_files(&pull_state_path(&root, "pair"), std::slice::from_ref(&path))
            .and_then(|mut files| files.entries.remove(&path))
    };
    assert!(recorded() == Some(SnapshotEntry::file(b"return 1")));
    let packs = root.join(".renium/reconcile/pair/packs");
    for entry in fs::read_dir(&packs)? {
        fs::remove_file(entry?.path())?;
    }
    assert!(recorded().is_none());
    let healed = load_record(&context, "pair")?.unwrap();
    assert!(healed.baseline.is_none());
    assert!(healed.studio_checkpoint.is_none());
    assert!(!root.join(".renium/reconcile/pair").exists());
    let bytes = fs::read(record_path(&context, "pair"))?;
    let persisted: PairRecord = rmp_serde::from_slice(&bytes)?;
    assert!(persisted.baseline.is_none());
    let _ = fs::remove_dir_all(root);
    Ok(())
}

/// The project at `root`, whose files at `paths` Live Sync last recorded.
fn with_last_sync(root: &Path, key: &str, paths: &[PathBuf]) -> Result<BoundContext> {
    let context = BoundContext {
        id: 1,
        initialized: true,
        project: root
            .join("renium.project.jsonc")
            .to_string_lossy()
            .into_owned(),
        root: root.to_string_lossy().into_owned(),
        experience: String::new(),
        source: root.join("src").to_string_lossy().into_owned(),
        resource_lease: None,
        place_id: None,
        game_id: None,
        selector: String::new(),
        runtime_id: None,
        plugin_build: None,
        fingerprint: String::new(),
    };
    let initial = capture_snapshot(root, paths)?;
    let record = PairRecord {
        version: RECORD_VERSION,
        identity: PairIdentity {
            experience: root.to_string_lossy().into_owned(),
            project: context.project.clone(),
            fingerprint: String::new(),
            game_id: None,
            place_id: None,
            local_file: None,
        },
        mode: PairMode::Reconcile,
        conflict_preference: ConflictPreference::None,
        runtime_settings: Map::new(),
        baseline: Some(store::StoredSnapshot::write(root, key, &initial)?),
        head: None,
        conflicts: Arc::default(),
        resolution_required: false,
        last_runtime_id: None,
        local_file_stamp: None,
        local_file_digest: None,
        studio_checkpoint: None,
        differences: Vec::new(),
        studio_differs: false,
    };
    write_record(&context, key, &record)?;
    Ok(context)
}

/// Live Sync's record has what a pull wrote into the tree of the project,
/// whichever file holds that.
#[test]
fn a_pull_into_the_project_file_counts_as_synced() -> Result<()> {
    let link = r#"{"schemaVersion":1,"rojoProject":"default.project.json"}"#;
    let own = r#"{"schemaVersion":1,"tree":{"Lighting":{"$properties":{"Brightness":2}}}}"#;
    let rojo = r#"{"name":"both","tree":{"$className":"DataModel","Lighting":{"$properties":{"Brightness":2}}}}"#;
    for (file, own, rojo) in [
        ("renium.project.jsonc", own, None),
        ("default.project.json", link, Some(rojo)),
    ] {
        let root = crate::tests::support::temp_dir("pull-into-project-file");
        fs::write(root.join("renium.project.jsonc"), own)?;
        if let Some(rojo) = rojo {
            fs::write(root.join(file), rojo)?;
        }
        fs::create_dir_all(root.join("src"))?;
        let part = PathBuf::from(file).join("Lighting");
        let parts = std::slice::from_ref(&part);
        let initial = capture_snapshot(&root, parts)?;
        let context = with_last_sync(&root, "pair", parts)?;
        let services = ["Lighting".into()];
        let stage = ExportProjectStage::create(&root, Path::new("src"), &services)?;
        let store = service_settings_path(&stage.import_project_root.join("Lighting"));
        let mut studio = SettingsBytecode::read_file(&store)?;
        (studio.instances[0].properties).insert("Brightness".into(), json!(5.0));
        studio.write_file(&store)?;
        stage.finish_projection(false)?;
        let mut published = stage.publish(&root, false)?;
        let pulled = published.take_pulled();
        let bridge = crate::studio::bridge::routing_tests::fixture();
        Coordinator::default().advance_pulled_baseline(&context, &bridge, "pair", pulled)?;
        let now = capture_snapshot(&root, parts)?;
        let text = fs::read_to_string(root.join(file))?;
        assert!(
            now != initial && text.contains("\"Brightness\":5"),
            "{text}"
        );
        let synced = load_record(&context, "pair")?.unwrap().baseline.unwrap();
        assert!(synced.load_scopes(&root, "pair", parts)? == now, "{file}");
        let _ = fs::remove_dir_all(root);
    }
    Ok(())
}

#[test]
fn pulled_baseline_records_studio_bytes_even_when_restoration_publishes_no_file_change()
-> Result<()> {
    let root = crate::tests::support::temp_dir("restored-pull-baseline");
    let project = root.join("renium.project.jsonc");
    fs::write(&project, br#"{"schemaVersion":1,"sourceRoot":"src"}"#)?;
    fs::create_dir_all(root.join("src/ReplicatedStorage/Pkg"))?;
    let source = PathBuf::from("src/ReplicatedStorage/Pkg/Config.luau");
    let added = PathBuf::from("src/ReplicatedStorage/Pkg/Added.luau");
    fs::write(root.join(&source), b"return 'package'")?;
    fs::write(root.join(&added), b"return 'added by restore'")?;
    let context = with_last_sync(&root, "pull-test", &[PathBuf::from("src")])?;
    let studio = SnapshotEntry::file(b"return 'studio'");
    let mut restored = crate::snapshot::export::PublishedProjectChanges {
        studio_overrides: PathMap::from([
            (source.clone(), Some(studio.clone())),
            (added.clone(), None),
        ]),
        ..Default::default()
    };
    // A no-op publication, or a user save before resume, does not make Studio
    // have the restored package's bytes.
    fs::write(root.join(&source), b"return 'later user edit'")?;
    let bridge = crate::studio::bridge::routing_tests::fixture();
    let coordinator = Coordinator::default();
    let pulled = restored.take_pulled();
    coordinator.advance_pulled_baseline(&context, &bridge, "pull-test", pulled)?;
    let recorded = || {
        let record = load_record(&context, "pull-test")?.unwrap();
        record.baseline.unwrap().load(&root, "pull-test")
    };
    let held = recorded()?;
    assert!(held.entries[&source] == studio);
    assert!(!held.entries.contains_key(&added));
    assert_eq!(fs::read(root.join(&source))?, b"return 'later user edit'");
    // A push of the file settles its conflict and with that the review.
    let detail = format!("{} changed on both sides", conflict_path(&source));
    let conflicts = Arc::from(vec![Conflict::new(ConflictKind::Script, &source, detail)]);
    let synced = || SyncedFiles {
        path: pull_state_path(&root, "pull-test"),
        ..Default::default()
    };
    let sent = std::slice::from_ref(&source);
    synced().remember(
        sent,
        &[],
        &crate::snapshot::export::collect_publish_hashes(&root, sent)?,
        PathMap::new(),
    )?;
    for (text, left) in [
        ("return 'later user edit'", Vec::new()),
        ("return 'not sent'", vec![source.clone()]),
    ] {
        fs::write(root.join(&source), text)?;
        let mut record = load_record(&context, "pull-test")?.unwrap();
        record.conflicts = Arc::clone(&conflicts);
        write_record(&context, "pull-test", &record)?;
        let (pushed, side) = ([root.join(&source)], BaselineSide::Pushed);
        let advanced =
            coordinator.advance_baseline(&context, &bridge, "pull-test", &pushed, side)?;
        assert_eq!(advanced, (left.is_empty(), left), "{text}");
        let sent = SnapshotEntry::file(b"return 'later user edit'");
        assert!(recorded()?.entries[&source] == sent, "{text}");
    }
    // Files edited or deleted right after a pull are still to be sent.
    let services = ["ReplicatedStorage".into()];
    let stage = ExportProjectStage::create(&root, Path::new("src"), &services)?;
    for path in [&source, &added] {
        fs::write(stage.project_root.join(path), "return 'pulled'")?;
    }
    use crate::snapshot::export::{PublicationStep, hook_publication_steps};
    let [edited, deleted] = [&source, &added].map(|path| root.join(path));
    let _hook = hook_publication_steps(move |step| {
        if *step == PublicationStep::Swapped {
            fs::write(&edited, "return 'edited since'").unwrap();
            fs::remove_file(&deleted).unwrap();
        }
    });
    let mut published = stage.publish(&root, false)?;
    let pulled = published.take_pulled();
    coordinator.advance_pulled_baseline(&context, &bridge, "pull-test", pulled)?;
    let (held, synced) = (
        recorded()?,
        saved_synced_files(&root, "pull-test")?.unwrap(),
    );
    for path in [&source, &added] {
        let pulled = b"return 'pulled'";
        assert!(held.entries.get(path) == Some(&SnapshotEntry::file(pulled.to_vec())));
        assert_eq!(
            synced.digest(path),
            Some(&*crate::system::files::sha256_hex(pulled))
        );
    }
    assert_eq!(fs::read(root.join(&source))?, b"return 'edited since'");
    assert!(!root.join(&added).exists());
    let mut settled = load_record(&context, "pull-test")?.unwrap();
    settled.clear_review();
    write_record(&context, "pull-test", &settled)?;
    let new = source.with_file_name("New.luau");
    fs::write(root.join(&new), "return 'new'")?;
    let edited = Coordinator::default().edited_since_sync(
        &context,
        "pull-test",
        [source.as_path(), &new].into_iter(),
        |path, digest| {
            crate::system::files::read_file_if_present(&root.join(path)).is_ok_and(|bytes| {
                bytes.is_some_and(|bytes| crate::system::files::sha256_hex(&bytes) == digest)
            })
        },
    )?;
    assert_eq!(
        BTreeSet::from_iter(edited),
        BTreeSet::from([source.clone(), added, new])
    );
    // So is what is saved during a push of the whole project.
    let sources = [PathBuf::from("src")];
    let sent = crate::snapshot::export::collect_publish_hashes(&root, &sources)?;
    let synced = saved_synced_files(&root, "pull-test")?.unwrap();
    synced.remember(&sources, &[], &sent, PathMap::new())?;
    let bridge = crate::studio::bridge::routing_tests::fixture();
    for (text, left) in [
        ("return 'edited since'", Vec::new()),
        ("return 'saved meanwhile'", vec![source.clone()]),
    ] {
        fs::write(root.join(&source), text)?;
        let pushed = Coordinator::default().record_full_editor_push_with_gate_held(
            &context,
            "pull-test",
            &bridge,
        )?;
        assert_eq!(pushed.1, left, "{text}");
        let sent = SnapshotEntry::file(b"return 'edited since'");
        assert!(recorded()?.entries[&source] == sent, "{text}");
    }
    // A push that read the files while one was away took it out of Studio,
    // whatever it named.
    let new = source.with_file_name("New.luau");
    let coordinator = Coordinator::default();
    let sent = || -> Result<_> {
        let sent = crate::snapshot::export::collect_publish_hashes(&root, &sources)?;
        let synced = saved_synced_files(&root, "pull-test")?.unwrap();
        synced.remember(&sources, &[], &sent, PathMap::new())
    };
    let whole =
        || coordinator.record_full_editor_push_with_gate_held(&context, "pull-test", &bridge);
    for named in [Some([root.join(&source)]), None] {
        sent()?;
        assert_eq!(whole()?.1, Vec::<PathBuf>::new());
        assert!(recorded()?.entries.contains_key(&new));
        fs::remove_file(root.join(&new))?;
        sent()?;
        fs::write(root.join(&new), "return 'new'")?;
        let side = BaselineSide::Pushed;
        let (_, left) = match &named {
            Some(paths) => {
                coordinator.advance_baseline(&context, &bridge, "pull-test", paths, side)?
            }
            None => whole()?,
        };
        assert_eq!(left, std::slice::from_ref(&new), "{named:?}");
        assert!(!recorded()?.entries.contains_key(&new), "{named:?}");
    }
    // Live Sync has to know of it also where the file is back only later.
    sent()?;
    whole()?;
    fs::remove_file(root.join(&new))?;
    sent()?;
    let (named, side) = ([root.join(&source)], BaselineSide::Pushed);
    let taken = coordinator.advance_baseline(&context, &bridge, "pull-test", &named, side)?;
    assert_eq!(taken.1, [new]);
    let _ = fs::remove_dir_all(root);
    Ok(())
}

#[test]
fn native_bootstrap_does_not_replace_nonempty_service_deltas() {
    let document = Arc::new(SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![
            SettingsBytecodeInstance::new(
                "root".into(),
                "Workspace".into(),
                "Workspace".into(),
                None,
            ),
            SettingsBytecodeInstance::new("mesh".into(), "Mesh".into(), "MeshPart".into(), Some(0)),
        ],
    });
    let mut changes = EditorChangeSet::default();
    for (service, mode) in [
        ("TestService", "deleteInstances"),
        ("Workspace", "upsertInstances"),
        ("TestService", "upsertInstances"),
        ("Workspace", "deleteInstances"),
    ] {
        changes.instance_changes.push(EditorInstanceChange {
            service: service.into(),
            mode: mode.into(),
            allow_deletes: false,
            instances: Vec::new(),
            preserve_instances: Vec::new(),
        });
    }
    let empty = HashMap::new();
    let before = serde_json::to_value(&changes.instance_changes).unwrap();
    let root = Path::new("");
    stage_native_bootstrap_services(&mut changes, &empty, root).unwrap();
    assert_eq!(
        serde_json::to_value(&changes.instance_changes).unwrap(),
        before
    );
    stage_native_bootstrap_services(
        &mut changes,
        &HashMap::from([("Workspace".into(), Arc::clone(&document))]),
        root,
    )
    .unwrap();
    assert_eq!(changes.instance_changes.len(), 3);
    assert_eq!(changes.instance_changes[0].service, "TestService");
    assert_eq!(changes.instance_changes[0].mode, "deleteInstances");
    assert_eq!(changes.instance_changes[1].service, "TestService");
    assert_eq!(changes.instance_changes[1].mode, "upsertInstances");
    let native = &changes.instance_changes[2];
    assert_eq!(native.service, "Workspace");
    assert_eq!(native.mode, "reconcileService");
    assert!(native.allow_deletes);
    assert_eq!(native.instances.len(), 1);
    assert_eq!(native.instances[0].settings_id, "mesh");
}

#[test]
fn native_bootstrap_preserves_retained_root_edits_and_source_paths() {
    let document = Arc::new(SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![
            SettingsBytecodeInstance::new(
                "root".into(),
                "Workspace".into(),
                "Workspace".into(),
                None,
            ),
            SettingsBytecodeInstance::new("mesh".into(), "Mesh".into(), "MeshPart".into(), Some(0)),
        ],
    });
    let mut desired = document.as_ref().clone();
    desired.instances[0]
        .properties
        .insert("Gravity".into(), json!(150));
    for index in 0..4096 {
        desired.instances.push(SettingsBytecodeInstance::new(
            format!("new-{index}"),
            format!("Part{index}"),
            "Part".into(),
            Some(0),
        ));
    }
    let mut previous = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![document.instances[0].clone()],
    };
    for name in ["Removed", "RBX_OnlyInStudio"] {
        (previous.instances[0].attributes).insert(name.into(), json!(true));
    }
    let path = PathBuf::from("src/Workspace/__roblox_sync_settings.renium");
    let prepared = HashMap::from([(
        path.clone(),
        PreparedEditorSettingsChange {
            previous,
            current: desired,
        },
    )]);
    let paths = HashSet::from([path.clone()]);
    let snapshot = ProjectSnapshot::default();
    let full = reconciliation_push_plan_for_paths_with_prepared_settings(
        &snapshot, &snapshot, &paths, &prepared, true, false,
    )
    .unwrap();
    assert_eq!(full.changed_paths, vec![path.clone()]);
    assert_eq!(full.target_settings_ids, ["Workspace/root"]);
    assert!(full.recreated_settings_ids.is_empty());
    assert_eq!(
        full.property_removals[0].deleted_attributes,
        vec!["Removed"]
    );
    assert!(full.initial_native_services.contains("Workspace"));
    let incremental = reconciliation_push_plan_for_paths_with_prepared_settings(
        &snapshot, &snapshot, &paths, &prepared, false, false,
    )
    .unwrap();
    assert_eq!(incremental.recreated_settings_ids.len(), 4097);
    assert_eq!(incremental.target_settings_ids.len(), 4098);
    assert_eq!(
        incremental.property_removals[0].deleted_attributes,
        vec!["Removed"]
    );

    let mut outgoing = prepared[&path].previous.clone();
    outgoing.instances.push(SettingsBytecodeInstance::new(
        "outgoing".into(),
        "OnlyInStudio".into(),
        "Folder".into(),
        Some(0),
    ));
    let mut before = ProjectSnapshot {
        entries: PathMap::from([(
            path.clone(),
            SnapshotEntry::file(encode_settings_bytecode(&outgoing).unwrap()),
        )]),
    };
    let mut requested = ProjectSnapshot {
        entries: PathMap::from([(
            path.clone(),
            SnapshotEntry::file(encode_settings_bytecode(&prepared[&path].current).unwrap()),
        )]),
    };
    let source_path = PathBuf::from("src/Workspace/Unchanged.server.luau");
    let source = SnapshotEntry::file(b"return 1");
    before.entries.insert(source_path.clone(), source.clone());
    requested.entries.insert(source_path.clone(), source);
    let mut replacement = HashMap::new();
    let paths = project_replacement_paths(&requested, &before);
    prepare_project_replacement(&requested, &before, &paths, &mut replacement).unwrap();
    assert_eq!(replacement[&path].previous.instances.len(), 1);
    assert_eq!(replacement[&path].current.instances.len(), 4098);
    let replaced = reconciliation_push_plan_for_paths_with_prepared_settings(
        &before,
        &requested,
        &paths,
        &replacement,
        true,
        true,
    )
    .unwrap();
    assert_eq!(replaced.target_settings_ids, ["Workspace/root"]);
    assert!(replaced.initial_native_services.contains("Workspace"));
    assert!(replaced.recreated_settings_ids.is_empty());
    assert!(replaced.instance_deletes.is_empty());
    assert!(replaced.changed_paths.contains(&source_path));
    assert_eq!(
        replaced.property_removals[0].deleted_attributes,
        vec!["Removed"]
    );
}

#[test]
fn full_push_clears_authored_contents_when_only_engine_containers_remain() {
    for (service, container) in [
        ("ReplicatedStorage", None),
        ("StarterPlayer", Some("StarterPlayerScripts")),
    ] {
        let mut current = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![SettingsBytecodeInstance::new(
                "root".into(),
                service.into(),
                service.into(),
                None,
            )],
        };
        if let Some(container) = container {
            current.instances.push(SettingsBytecodeInstance::new(
                "container".into(),
                container.into(),
                container.into(),
                Some(0),
            ));
        }
        let mut previous = current.clone();
        previous.instances.push(SettingsBytecodeInstance::new(
            "removed".into(),
            "OnlyInStudio".into(),
            "ModuleScript".into(),
            Some(current.instances.len() - 1),
        ));
        let path = PathBuf::from(format!("instances/{service}.renium"));
        let snapshot = |document: &SettingsBytecode| ProjectSnapshot {
            entries: PathMap::from([(
                path.clone(),
                SnapshotEntry::file(encode_settings_bytecode(document).unwrap()),
            )]),
        };
        let desired = snapshot(&current);
        let observed = snapshot(&previous);
        let paths = project_replacement_paths(&desired, &observed);
        let mut prepared = HashMap::new();
        let unchanged =
            prepare_project_replacement(&desired, &observed, &paths, &mut prepared).unwrap();
        assert!(!unchanged.contains(&path));
        assert!(!settings_documents_equivalent(
            &prepared[&path].current,
            &prepared[&path].previous,
        ));
        let plan = reconciliation_push_plan_for_paths_with_prepared_settings(
            &observed, &desired, &paths, &prepared, true, false,
        )
        .unwrap();
        assert!(plan.initial_native_services.is_empty());
        assert_eq!(plan.instance_deletes.len(), 1);
        assert_eq!(plan.instance_deletes[0].instances.len(), 1);
        assert_eq!(plan.instance_deletes[0].instances[0].settings_id, "removed");
    }
}

#[test]
fn full_push_reuses_populated_instances_and_plans_only_the_delta() {
    let root = SettingsBytecodeInstance::new(
        "root".into(),
        "ServerStorage".into(),
        "ServerStorage".into(),
        None,
    );
    let mut current = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![root],
    };
    for index in 0..4096 {
        let mut part = SettingsBytecodeInstance::new(
            format!("part-{index}"),
            format!("Part{index}"),
            "Part".into(),
            Some(0),
        );
        part.attributes.insert("Keep".into(), json!(true));
        current.instances.push(part);
    }
    let mut previous = current.clone();
    current.instances[43]
        .attributes
        .insert("Keep".into(), json!(false));
    previous.instances.push(SettingsBytecodeInstance::new(
        "outgoing".into(),
        "OnlyInStudio".into(),
        "Folder".into(),
        Some(0),
    ));
    let path = PathBuf::from("src/ServerStorage/__roblox_sync_settings.renium");
    let snapshot = |document: &SettingsBytecode| ProjectSnapshot {
        entries: PathMap::from([(
            path.clone(),
            SnapshotEntry::file(encode_settings_bytecode(document).unwrap()),
        )]),
    };
    let desired = snapshot(&current);
    let observed = snapshot(&previous);
    let paths = project_replacement_paths(&desired, &observed);
    let mut prepared = HashMap::new();
    prepare_project_replacement(&desired, &observed, &paths, &mut prepared).unwrap();
    assert_eq!(prepared[&path].previous.instances.len(), 4098);
    let plan = reconciliation_push_plan_for_paths_with_prepared_settings(
        &observed, &desired, &paths, &prepared, true, false,
    )
    .unwrap();
    assert!(plan.initial_native_services.is_empty());
    assert!(plan.recreated_settings_ids.is_empty());
    assert_eq!(plan.target_settings_ids, ["ServerStorage/part-42"]);
    assert!(
        plan.attribute_only_instances
            .contains(&("ServerStorage".into(), "part-42".into()))
    );
    assert_eq!(plan.instance_deletes.len(), 1);
    assert_eq!(plan.instance_deletes[0].instances.len(), 1);
    assert_eq!(
        plan.instance_deletes[0].instances[0]
            .path_segments
            .last()
            .unwrap(),
        "OnlyInStudio"
    );
    let mut changes = EditorChangeSet::default();
    changes.instance_changes.push(EditorInstanceChange {
        mode: "upsertInstances".into(),
        service: "ServerStorage".into(),
        allow_deletes: false,
        instances: vec![crate::editor::types::EditorInstanceDescriptor {
            settings_id: "part-42".into(),
            class_name: "Part".into(),
            ..Default::default()
        }],
        preserve_instances: Vec::new(),
    });
    changes.property_changes.push(EditorPropertyChange {
        service: "ServerStorage".into(),
        settings_id: Some("part-42".into()),
        class_name: "Part".into(),
        path_segments: Vec::new(),
        path_ordinals: Vec::new(),
        properties: Map::from_iter([("Anchored".into(), json!(true))]),
        reset_properties: Vec::new(),
        attributes: Map::from_iter([("Keep".into(), json!(false))]),
        deleted_attributes: vec!["Removed".into()],
        ..Default::default()
    });
    amend_reconciled_changes(&mut changes, plan).unwrap();
    assert_eq!(changes.instance_changes[0].mode, "deleteInstances");
    assert!(!changes.instance_changes[0].instances[0].anchor_only);
    assert!(changes.instance_changes[1].instances[0].anchor_only);
    assert!(changes.property_changes[0].properties.is_empty());
    assert_eq!(changes.property_changes[0].attributes["Keep"], false);
    assert_eq!(changes.property_changes[0].deleted_attributes, ["Removed"]);
}

use crate::editor::sync::EditorSettingsTransaction;
use crate::editor::types::EditorSettingsWrite;
use crate::settings::bytecode::SettingsBytecodeInstance;

#[test]
fn staged_settings_redirect_keeps_concurrent_write_protection() {
    let root = crate::tests::support::temp_dir("staged-settings-concurrency");
    let stage = root.join("stage");
    let relative = Path::new("settings.renium");
    let destination = root.join(relative);
    let document = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: Vec::new(),
    };
    let bytes = encode_settings_bytecode(&document).unwrap();
    let mut written = document.clone();
    (written.instances).push(SettingsBytecodeInstance::new(
        "players".into(),
        "Players".into(),
        "Players".into(),
        None,
    ));
    for existed in [false, true] {
        for with_snapshot in [false, true] {
            let project = if existed {
                file_snapshot(&[("settings.renium", &bytes)])
            } else {
                ProjectSnapshot::default()
            };
            let expected = with_snapshot.then_some(&project);
            for concurrent_edit in [false, true] {
                if existed || concurrent_edit {
                    fs::write(
                        &destination,
                        if concurrent_edit {
                            b"newer editor data".as_slice()
                        } else {
                            bytes.as_slice()
                        },
                    )
                    .unwrap();
                } else if destination.exists() {
                    fs::remove_file(&destination).unwrap();
                }
                let hash = existed.then(|| Sha256::digest(&bytes).into());
                let writes = |document: &SettingsBytecode| EditorChangeSet {
                    settings_writes: vec![EditorSettingsWrite::whole(
                        stage.join(relative),
                        hash,
                        document.clone().into(),
                    )],
                    ..Default::default()
                };
                let mut changes = writes(&written);
                let redirect = |changes: &mut EditorChangeSet, kept: &[PathBuf]| {
                    let kept = kept.iter().cloned().collect();
                    redirect_staged_settings_writes(
                        changes,
                        &stage,
                        &root,
                        (expected, &[]),
                        (&kept, None),
                    )
                    .map(|(generated, _)| generated)
                };
                redirect(&mut changes, &[]).unwrap();
                let mut same = writes(&document);
                let generated = redirect(&mut same, &[]).unwrap();
                let is_held = existed && with_snapshot;
                assert_eq!(same.settings_writes.is_empty(), is_held);
                assert_eq!(generated.entries.is_empty(), is_held);
                EditorSettingsTransaction::apply(&mut changes, (&stage, &root)).unwrap();
                if concurrent_edit {
                    assert!(changes.settings_writes.is_empty());
                    assert_eq!(fs::read(&destination).unwrap(), b"newer editor data");
                } else {
                    assert_eq!(changes.settings_writes[0].expected_hash, hash);
                    assert_eq!(changes.settings_writes[0].path, destination);
                    changes.settings_writes[0].path = stage.join(relative);
                    let kept = redirect(&mut changes, &[relative.to_path_buf()]).unwrap();
                    assert!(changes.settings_writes.is_empty());
                    assert!(kept.entries.contains_key(relative));
                }
            }
        }
    }
}

fn file_snapshot(entries: &[(&str, &[u8])]) -> ProjectSnapshot {
    ProjectSnapshot {
        entries: entries
            .iter()
            .map(|(path, bytes)| (PathBuf::from(path), SnapshotEntry::file(bytes.to_vec())))
            .collect(),
    }
}

/// A store that Studio writes another way than the files, and one whose file
/// has another player capacity, are no changes of Studio's.
#[test]
fn studio_holds_the_last_sync_written_its_own_way() {
    let state = crate::tests::support::temp_dir("last-sync-respelled").join("pair.pull.rmp");
    let mut files = SyncedFiles {
        path: state,
        ..Default::default()
    };
    let store = |service: &str, (name, value): (&str, Value), child: &str| {
        let service = service.to_string();
        let mut root = SettingsBytecodeInstance::new("1".into(), service.clone(), service, None);
        root.properties.insert(name.into(), value);
        let child =
            SettingsBytecodeInstance::new("2".into(), child.into(), "Folder".into(), Some(0));
        let store = encode_settings_bytecode(&SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![root, child],
        });
        store.unwrap()
    };
    let side = |workspace: &str, (capacity, child): (u32, &str)| {
        let players = store("Players", ("PreferredPlayers", json!(capacity)), child);
        let workspace = store("Workspace", ("Written", json!(workspace)), "Part");
        file_snapshot(&[
            ("instances/Workspace.renium", &workspace),
            ("instances/Players.renium", &players),
        ])
    };
    let synced = side("one", (12, "Kept"));
    let kept = synced.entries.iter().map(|(path, entry)| {
        let SnapshotEntry::File(bytes) = entry else {
            unreachable!()
        };
        (path.clone(), files.keep(path, bytes).unwrap())
    });
    files.hashes = Arc::new(kept.collect());
    let project = side("one, edited", (30, "Kept"));
    let differences = HashSet::from([PathBuf::from("instances/Workspace.renium")]);
    let respelled = side("one, respelled", (12, "Kept"));
    let left = LeftAlone::of(&synced, &respelled, HashSet::new());
    let none = LeftAlone::default();
    let unchanged = |project: &ProjectSnapshot, left: &LeftAlone, studio: &ProjectSnapshot| {
        let sides = (project, studio);
        let last = file_edits::last_sync_of((&files, left), sides, &differences, &|_| true);
        last.unwrap().1
    };
    assert!(unchanged(&project, &none, &synced));
    assert!(unchanged(&project, &left, &respelled));
    assert!(!unchanged(&project, &none, &respelled));
    let renamed = (12, "Renamed on both sides");
    let [project, studio] = ["one, edited", "one"].map(|workspace| side(workspace, renamed));
    assert!(!unchanged(&project, &none, &studio));
}

#[test]
fn a_first_push_finds_the_copies_of_a_large_service_made_ready() -> Result<()> {
    let root = crate::tests::support::temp_dir("made-ready");
    let project = root.join("default.project.json");
    let mapped = |path| json!({ "$path": path });
    let tree = json!({
        "$className": "DataModel",
        "ReplicatedStorage": { "Shared": mapped("shared") },
        "ServerScriptService": { "Server": mapped("server") },
    });
    fs::write(
        &project,
        json!({ "name": "ready", "tree": tree }).to_string(),
    )?;
    let mut files = Vec::new();
    for (folder, count) in [("shared", 40), ("server", 3)] {
        fs::create_dir(root.join(folder))?;
        for at in 0..count {
            let file = Path::new(folder).join(format!("M{at}.luau"));
            fs::write(root.join(&file), "return 1")?;
            files.push(file);
        }
    }
    let text = |path: &Path| path.to_string_lossy().into_owned();
    let context = BoundContext {
        id: 1,
        initialized: true,
        project: text(&project),
        root: text(&root),
        experience: String::new(),
        source: text(&root.join("src")),
        resource_lease: None,
        place_id: None,
        game_id: None,
        selector: String::new(),
        runtime_id: None,
        plugin_build: None,
        fingerprint: String::new(),
    };
    let _selection = bound_context::select_for_thread(&context);
    let places_looked_up = || config::LOOKED_UP.with(|[places, _]| places.take());
    places_looked_up();
    let services = services_to_make_ready(&context, files.iter())?;
    assert_eq!(services, ["ReplicatedStorage"]);
    assert_eq!(places_looked_up(), 1, "once for all folders");
    make_ready_to_send(&context, &services[0])?;
    let copies = |folder: PathBuf| {
        let listing = crate::system::listing::Listing::anew(&folder);
        let files = listing.under(&folder).iter();
        files.filter(|path| path.ends_with("M39.luau")).count()
    };
    assert_eq!(copies(root.join(".renium")), 1, "the copy to send");
    let composed = fs::canonicalize(&root)?.join("ReplicatedStorage");
    let composed = config::leave_projection(&composed);
    assert_eq!(copies(composed), 1, "the service put together");
    Ok(())
}

#[test]
fn studio_checkpoint_requires_uninterrupted_clean_tracking() {
    let context = BoundContext {
        id: 1,
        initialized: true,
        project: String::new(),
        root: String::new(),
        experience: String::new(),
        source: String::new(),
        resource_lease: None,
        place_id: None,
        game_id: None,
        selector: String::new(),
        runtime_id: Some("runtime".to_string()),
        plugin_build: None,
        fingerprint: String::new(),
    };
    let services = sync_services();
    let generations = services
        .iter()
        .map(|service| (service.clone(), Value::from(7)))
        .collect::<Map<_, _>>();
    let state = json!({
        "tracking": true,
        "trackedServices": services.len(),
        "dirtyServices": [],
        "fullSyncServices": [],
        "runtimeId": "runtime",
        "changeTrackerVersion": 4,
        "seq": 9,
        "serviceGenerations": generations.clone(),
        "checkpointGenerations": generations,
    });
    let checkpoint = StudioCheckpoint::from_state(&context, &state).unwrap();
    assert!(checkpoint.matches_state(&context, &state));
    assert_eq!(
        checkpoint.changed_services(&context, &state),
        Some(Vec::new())
    );

    let mut transaction_generation = state.clone();
    transaction_generation["serviceGenerations"][&services[0]] = Value::from(8);
    assert!(checkpoint.matches_state(&context, &transaction_generation));

    let mut interrupted = state.clone();
    interrupted["checkpointGenerations"][&services[0]] = Value::from(8);
    assert!(!checkpoint.matches_state(&context, &interrupted));
    assert_eq!(
        checkpoint.changed_services(&context, &interrupted),
        Some(vec![services[0].clone()])
    );

    let mut pending = state.clone();
    pending["dirtyServices"] = json!([&services[0]]);
    assert!(!checkpoint.matches_state(&context, &pending));
    assert_eq!(
        checkpoint.changed_services(&context, &pending),
        Some(vec![services[0].clone()])
    );

    let mut moved_references = state;
    moved_references["referencePathsMayChange"] = Value::Bool(true);
    assert_eq!(
        checkpoint.changed_services(&context, &moved_references),
        None
    );

    let mut unexpected_service = moved_references;
    unexpected_service["referencePathsMayChange"] = Value::Bool(false);
    unexpected_service["checkpointGenerations"]["UnexpectedService"] = Value::from(7);
    assert!(StudioCheckpoint::from_state(&context, &unexpected_service).is_none());
    assert_eq!(
        checkpoint.changed_services(&context, &unexpected_service),
        None
    );
}

#[test]
fn retention_checks_distinguish_editor_state_and_authored_attributes() {
    for (class, name) in [
        ("Workspace", "InsertPoint"),
        ("TextChatService", "ChatTranslationFTUXShown"),
        ("WeldConstraint", "State"),
        ("GuiObject", "AbsoluteSize"),
        ("Sound", "TimeLength"),
        ("ScrollingFrame", "CanvasPosition"),
        ("Part", "CollisionGroupId"),
    ] {
        let instance = SettingsBytecodeInstance::new("id".into(), class.into(), class.into(), None);
        let values = |value| Map::from_iter([(name.to_string(), json!(value))]);
        assert_eq!(
            expected_map_mismatch(&values(1), &values(2), true, &instance),
            None,
            "{class}.{name}"
        );
        assert_eq!(
            changed_map_mismatch(&values(0), &values(1), &values(2), true, &instance),
            None,
            "{class}.{name}"
        );
        assert!(expected_map_mismatch(&values(1), &values(2), false, &instance).is_some());
        assert!(
            changed_map_mismatch(&values(1), &Map::new(), &values(0), false, &instance).is_some()
        );
    }
    // No capture has a property that Renium does not know yet.
    let sound = SettingsBytecodeInstance::new("id".into(), "Sound".into(), "Sound".into(), None);
    let differs = |value: Value, properties| {
        let wanted = Map::from_iter([("NotKnownYet".to_string(), value)]);
        let none = Map::new();
        changed_map_mismatch(&none, &wanted, &none, properties, &sound).is_some()
    };
    assert!(!differs(json!(false), true));
    assert!(differs(json!(true), true));
    assert!(differs(json!(false), false));
    let part = SettingsBytecodeInstance::new("id".into(), "Part".into(), "Part".into(), Some(0));
    let reflectance = Map::from_iter([("Reflectance".into(), json!(0))]);
    assert!(changed_map_mismatch(&reflectance, &Map::new(), &reflectance, false, &part).is_some());
    for value in [json!(false), json!(0), json!("")] {
        let attribute = Map::from_iter([("UserValue".into(), value)]);
        assert!(expected_map_mismatch(&attribute, &Map::new(), false, &part).is_some());
        assert!(changed_map_mismatch(&attribute, &Map::new(), &attribute, false, &part).is_some());
        assert_eq!(
            changed_map_mismatch(&attribute, &Map::new(), &Map::new(), false, &part),
            None
        );
    }
    let marker = Map::from_iter([("RBX_LightingTechnologyUnifiedMigration".into(), json!(true))]);
    assert_eq!(
        expected_map_mismatch(&marker, &Map::new(), false, &part),
        None
    );
    assert_eq!(
        changed_map_mismatch(&marker, &Map::new(), &marker, false, &part),
        None
    );
    let files = twin_document();
    let mut studio = files.clone();
    studio.instances[0].attributes = marker;
    (studio.instances[0].attributes).insert("Own".into(), json!(1));
    let listed = instance_differences((&files, 0), (&studio, 0), &Default::default());
    let listed = listed.iter().map(|difference| difference.field.as_str());
    assert_eq!(listed.collect::<Vec<_>>(), ["Own"]);
}

#[test]
fn terrain_readback_accepts_rebuilt_cache_only_after_verified_voxel_replacement() {
    let instance = SettingsBytecodeInstance::new(
        "terrain".into(),
        "Terrain".into(),
        "Terrain".into(),
        Some(0),
    );
    let grid = |bytes: &str| json!({"_type": "BinaryString", "base64": base64::encode(bytes)});
    let properties = |voxels: &str, cache: &str| {
        Map::from_iter([
            ("SmoothGrid".into(), grid(voxels)),
            ("PhysicsGrid".into(), grid(cache)),
        ])
    };
    let before = properties("empty", "empty cache");
    let desired = properties("voxels", "saved cache");
    let observed = properties("voxels", "rebuilt cache");
    assert!(expected_map_mismatch(&desired, &observed, true, &instance).is_none());
    assert!(changed_map_mismatch(&before, &desired, &observed, true, &instance).is_none());
    // Without a voxel replacement, a physics-only write still verifies exactly.
    let physics_only = properties("voxels", "previous cache");
    assert!(changed_map_mismatch(&physics_only, &desired, &observed, true, &instance).is_some());
    for actual in [properties("outside painting", "rebuilt cache"), Map::new()] {
        assert!(expected_map_mismatch(&desired, &actual, true, &instance).is_some());
        assert!(changed_map_mismatch(&before, &desired, &actual, true, &instance).is_some());
    }
    let mut missing_cache = observed.clone();
    missing_cache.remove("PhysicsGrid");
    assert!(expected_map_mismatch(&desired, &missing_cache, true, &instance).is_some());
    // Same-named attributes remain authored values.
    assert!(expected_map_mismatch(&desired, &observed, false, &instance).is_some());
    assert!(changed_map_mismatch(&before, &desired, &observed, false, &instance).is_some());
}

#[test]
fn push_verification_follows_game_settings_policy_without_hiding_saved_values() {
    let path = PathBuf::from("src/Players/__roblox_sync_settings.renium");
    let document = |name: &str, capacity: Option<i64>, auto_loads: bool| SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![SettingsBytecodeInstance {
            settings_id: "players".to_string(),
            name: "Players".to_string(),
            class_name: "Players".to_string(),
            parent_index: None,
            properties: std::iter::once(("CharacterAutoLoads".to_string(), json!(auto_loads)))
                .chain(capacity.map(|value| (name.to_string(), json!(value))))
                .collect(),
            attributes: Map::new(),
        }],
    };
    let entry = |document: &SettingsBytecode| {
        SnapshotEntry::file(encode_settings_bytecode(document).unwrap())
    };
    for name in [
        "MaxPlayers",
        "PreferredPlayers",
        "MaxPlayersInternal",
        "PreferredPlayersInternal",
    ] {
        let before = entry(&document(name, Some(12), true));
        let desired_document = document(name, Some(60), false);
        let desired = entry(&desired_document);
        let observed = entry(&document(name, None, false));
        let failed_ordinary_write = entry(&document(name, None, true));
        for previous in [None, Some(&before)] {
            assert_eq!(
                settings_delta_mismatch(&path, previous, Some(&desired), Some(&observed), None)
                    .unwrap(),
                None,
                "{name} is not a push target"
            );
            assert!(
                settings_delta_mismatch(
                    &path,
                    previous,
                    Some(&desired),
                    Some(&failed_ordinary_write),
                    None
                )
                .unwrap()
                .is_some_and(|detail| detail.contains("CharacterAutoLoads"))
            );
        }
        let decoded = settings_document(Some(&desired)).unwrap();
        let logical_name = name.strip_suffix("Internal").unwrap_or(name);
        assert_eq!(decoded.instances[0].properties[logical_name], json!(60));
        assert!(!settings_documents_equivalent(
            &decoded,
            &settings_document(Some(&observed)).unwrap()
        ));

        // A store that differs from Studio in the capacity alone gives a
        // push nothing to write; with another field it is a difference.
        let observed_capacity = document(name, Some(12), false);
        assert!(super::verify::differs_only_in_externally_managed_fields(
            &desired_document,
            &observed_capacity
        ));
        assert!(super::verify::differs_only_in_externally_managed_fields(
            &desired_document,
            &document(name, None, false)
        ));
        assert!(!super::verify::differs_only_in_externally_managed_fields(
            &desired_document,
            &document(name, Some(12), true)
        ));

        // This policy applies to properties of the actual service root,
        // not attributes, a same-named Folder, or a nested instance.
        let missing = Map::new();
        let mut instance = desired_document.instances[0].clone();
        let requested = Map::from_iter([(name.to_string(), json!(60))]);
        for (class, parent, properties) in [
            ("Players", None, false),
            ("Folder", None, true),
            ("Players", Some(0), true),
        ] {
            instance.class_name = class.to_string();
            instance.parent_index = parent;
            assert!(expected_map_mismatch(&requested, &missing, properties, &instance).is_some());
            assert!(
                changed_map_mismatch(&missing, &requested, &missing, properties, &instance)
                    .is_some()
            );
        }
    }
    // Physics has the velocity of a part, and only that.
    let mut instance = document("MaxPlayers", None, true).instances.remove(0);
    let speeds = [7.0, 2.0].map(|speed| {
        let speed = json!({ "_type": "Vector3", "x": 0.0, "y": speed, "z": 0.0 });
        Map::from_iter([("Velocity".into(), speed)])
    });
    for (class, is_own) in [("Part", true), ("BodyVelocity", false)] {
        instance.class_name = class.into();
        let mismatch = expected_map_mismatch(&speeds[0], &speeds[1], true, &instance);
        assert_eq!(mismatch.is_none(), is_own, "{class}");
    }
}

#[test]
fn push_verification_batch_preserves_all_failures_and_decode_errors() {
    let before = ProjectSnapshot::default();
    let mut desired = ProjectSnapshot::default();
    let mut observed = ProjectSnapshot::default();
    for service in ["ReplicatedStorage", "ServerStorage", "Workspace"] {
        let path = PathBuf::from(format!("src/{service}/__roblox_sync_settings.renium"));
        let mut document = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![SettingsBytecodeInstance::new(
                "root".to_string(),
                service.to_string(),
                service.to_string(),
                None,
            )],
        };
        for index in 1..=2_048 {
            let mut part = SettingsBytecodeInstance::new(
                format!("part{index}"),
                format!("Part{index:04}"),
                "Part".to_string(),
                Some(0),
            );
            part.properties.insert("Anchored".to_string(), json!(true));
            document.instances.push(part);
        }
        desired.entries.insert(
            path.clone(),
            SnapshotEntry::file(encode_settings_bytecode(&document).unwrap()),
        );
        if service != "ServerStorage" {
            for index in [17, 1_537] {
                document.instances[index]
                    .properties
                    .insert("Anchored".to_string(), json!(false));
            }
        }
        observed.entries.insert(
            path,
            SnapshotEntry::file(encode_settings_bytecode(&document).unwrap()),
        );
    }
    let script = PathBuf::from("src/ServerScriptService/Script.server.luau");
    desired
        .entries
        .insert(script.clone(), SnapshotEntry::file(b"print(1)\n"));
    observed
        .entries
        .insert(script, SnapshotEntry::file(b"print(1)\r\n"));
    let paths = desired.entries.keys().cloned().collect();
    let expected_paths = vec![
        PathBuf::from("src/ReplicatedStorage/__roblox_sync_settings.renium"),
        PathBuf::from("src/Workspace/__roblox_sync_settings.renium"),
    ];
    for workers in [1, 4] {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(workers)
            .build()
            .unwrap();
        pool.install(|| {
            let (mismatches, detail) = snapshot_intended_delta_mismatches(
                &before,
                &desired,
                &observed,
                &paths,
                &mut HashMap::new(),
            )
            .unwrap();
            assert_eq!(mismatches, expected_paths);
            assert!(
                detail.as_deref().is_some_and(
                    |detail| detail.starts_with("Part0017.Anchored was not retained (")
                ),
                "{detail:?}"
            );
            let mut malformed = observed.clone();
            malformed
                .entries
                .insert(expected_paths[0].clone(), SnapshotEntry::file(vec![0]));
            assert!(
                snapshot_intended_delta_mismatches(
                    &before,
                    &desired,
                    &malformed,
                    &paths,
                    &mut HashMap::new()
                )
                .is_err()
            );
        });
    }
}

#[test]
fn a_configuration_change_keeps_the_baseline_and_forces_a_full_capture() {
    let root = crate::tests::support::temp_dir("configuration-change-baseline");
    let snapshot = file_snapshot(&[("src/A.luau", b"return 1")]);
    let mut record = PairRecord {
        version: RECORD_VERSION,
        identity: PairIdentity {
            experience: canonical_string(&root).unwrap(),
            project: canonical_string(&root).unwrap(),
            fingerprint: "before-the-link".into(),
            game_id: Some(10),
            place_id: Some(20),
            local_file: None,
        },
        mode: PairMode::Reconcile,
        conflict_preference: ConflictPreference::None,
        runtime_settings: Map::new(),
        baseline: Some(StoredSnapshot::write(&root, "pair", &snapshot).unwrap()),
        head: None,
        conflicts: Arc::new(vec![Conflict::legacy("stale".into())]),
        resolution_required: true,
        last_runtime_id: None,
        local_file_stamp: None,
        local_file_digest: None,
        studio_checkpoint: Some(StudioCheckpoint {
            runtime_id: "runtime".into(),
            change_tracker_version: 4,
            seq: 7,
            service_generations: BTreeMap::new(),
        }),
        differences: Vec::new(),
        studio_differs: false,
    };
    note_configuration_change(&mut record);
    assert!(record.baseline.as_ref().unwrap().matches(&snapshot));
    assert!(record.studio_checkpoint.is_none());
    assert!(record.conflicts.is_empty());
    assert!(!record.resolution_required);
}

fn workspace_store_snapshot(document: SettingsBytecode) -> ProjectSnapshot {
    file_snapshot(&[(
        "instances/Workspace.renium",
        &encode_settings_bytecode(&document).unwrap(),
    )])
}

#[test]
fn a_merge_settles_a_reference_to_an_instance_the_other_side_removed_from_another_store() {
    let instance = |id: &str, name: &str, class_name: &str, parent| {
        SettingsBytecodeInstance::new(
            id.to_string(),
            name.to_string(),
            class_name.to_string(),
            parent,
        )
    };
    let reference = json!({
        "_type": "Ref",
        "settingsId": "target",
        "pathSegments": ["Workspace", "Kit", "Target"],
        "pathOrdinals": [1, 1, 1],
    });
    let workspace_path = PathBuf::from("instances/Workspace.renium");
    let replicated_path = PathBuf::from("instances/ReplicatedStorage.renium");
    let snapshot = |with_target: bool, value: Option<&Value>| {
        let mut workspace = vec![instance("ws", "Workspace", "Workspace", None)];
        if with_target {
            workspace.push(instance("kit", "Kit", "Folder", Some(0)));
            workspace.push(instance("target", "Target", "Folder", Some(1)));
        }
        let mut pointer = instance("pointer", "Pointer", "ObjectValue", Some(0));
        if let Some(value) = value {
            pointer
                .properties
                .insert("Value".to_string(), value.clone());
        }
        let encode = |instances| {
            encode_settings_bytecode(&SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances,
            })
            .unwrap()
        };
        file_snapshot(&[
            ("instances/Workspace.renium", &encode(workspace)),
            (
                "instances/ReplicatedStorage.renium",
                &encode(vec![
                    instance("rs", "ReplicatedStorage", "ReplicatedStorage", None),
                    pointer,
                ]),
            ),
        ])
    };
    // The files point ReplicatedStorage.Pointer at Workspace.Kit.Target
    // while Studio removes Kit: each store changed on one side only.
    let baseline = snapshot(true, None);
    let editor = snapshot(true, Some(&reference));
    let studio = snapshot(false, None);
    let merge = |preference| {
        let (merged, conflicts, changes) =
            merge_snapshots_with_changes(Some(&baseline), &editor, &studio, preference, None)
                .unwrap();
        let names = settings_document(merged.entries.get(&workspace_path))
            .unwrap()
            .instances
            .iter()
            .map(|instance| instance.name.clone())
            .collect::<Vec<_>>();
        let value = settings_document(merged.entries.get(&replicated_path))
            .unwrap()
            .instances[1]
            .properties
            .get("Value")
            .cloned();
        (names, value, conflicts, changes)
    };
    let (_, _, conflicts, _) = merge(ConflictPreference::None);
    assert_eq!(
        conflicts
            .iter()
            .map(|conflict| conflict.detail.as_str())
            .collect::<Vec<_>>(),
        [
            "instances/ReplicatedStorage.renium: ReplicatedStorage/Pointer: Value refers to Workspace.Kit.Target (id=target), which Studio removed; deciding studio clears Value if Workspace.Kit.Target stays removed; deciding editor keeps Value, bringing Workspace.Kit.Target back if removed"
        ]
    );
    let (names, value, conflicts, changes) = merge(ConflictPreference::Editor);
    assert!(conflicts.is_empty(), "{conflicts:?}");
    assert!(
        changes
            .preferred
            .unwrap()
            .starts_with("The files' side was taken for 1 conflict: ")
    );
    assert_eq!(names, ["Workspace", "Kit", "Target"]);
    assert_eq!(value, Some(reference.clone()));
    assert!(changes.studio.contains(&workspace_path));
    assert!(!changes.editor.contains(&workspace_path));
    let (names, value, conflicts, changes) = merge(ConflictPreference::Studio);
    assert!(conflicts.is_empty(), "{conflicts:?}");
    assert_eq!(
        changes.preferred.as_deref(),
        Some(
            "Studio's side was taken for 1 conflict: instances/ReplicatedStorage.renium: ReplicatedStorage/Pointer: Value refers to Workspace.Kit.Target (id=target), which Studio removed. `rbx rev --sync latest`, run next, takes that back."
        )
    );
    assert_eq!(names, ["Workspace"]);
    assert_eq!(value, Some(json!({"_type": "Ref"})));
    assert!(changes.editor.contains(&replicated_path));
    // The files removed Kit, and the reference still says where Target was
    // before Studio renamed that.
    let mut stale = reference.clone();
    stale["pathSegments"][1] = json!("Box");
    let (_, conflicts, _) = merge_snapshots_with_changes(
        Some(&snapshot(true, Some(&stale))),
        &snapshot(false, Some(&stale)),
        &snapshot(true, Some(&reference)),
        ConflictPreference::None,
        None,
    )
    .unwrap();
    assert_eq!(conflicts.len(), 1, "{conflicts:?}");
}

fn reference_merge_instance(
    id: &str,
    name: &str,
    class_name: &str,
    parent: Option<usize>,
    value: Option<&Value>,
) -> SettingsBytecodeInstance {
    let mut instance = SettingsBytecodeInstance::new(
        id.to_string(),
        name.to_string(),
        class_name.to_string(),
        parent,
    );
    if let Some(value) = value {
        instance
            .properties
            .insert("Value".to_string(), value.clone());
    }
    instance
}

fn reference_merge_store(instances: Vec<SettingsBytecodeInstance>) -> SnapshotEntry {
    SnapshotEntry::File(
        encode_settings_bytecode(&SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances,
        })
        .unwrap()
        .into(),
    )
}

#[test]
fn what_studio_keeps_in_a_description_goes_with_it() {
    let path = PathBuf::from("instances/Workspace.renium");
    let red = json!(1);
    let snapshot = |described: Option<&Value>, part: Option<&Value>| {
        let instance = reference_merge_instance;
        let mut rows = vec![instance("ws", "Workspace", "Workspace", None, None)];
        if let Some(value) = described {
            let class = "HumanoidDescription";
            rows.push(instance("look", "Look", class, Some(0), Some(value)));
        }
        if let Some(value) = part {
            let class = "BodyPartDescription";
            rows.push(instance("part", class, class, Some(1), Some(value)));
        }
        ProjectSnapshot {
            entries: PathMap::from([(path.clone(), reference_merge_store(rows))]),
        }
    };
    let (green, removed) = (json!(2), snapshot(None, None));
    for (last, now, conflicted) in [
        (None, (&red, &red), 0),
        (Some(&red), (&red, &green), 0),
        (None, (&green, &green), 2),
        (Some(&red), (&green, &green), 2),
    ] {
        let (merged, conflicts, _) = merge_snapshots_with_changes(
            Some(&snapshot(Some(&red), last)),
            &removed,
            &snapshot(Some(now.0), Some(now.1)),
            ConflictPreference::None,
            None,
        )
        .unwrap();
        assert_eq!(
            conflicts.len(),
            conflicted,
            "{last:?} {now:?} {conflicts:?}"
        );
        let merged = settings_document(merged.entries.get(&path)).unwrap();
        assert_eq!(merged.instances.len(), 1);
    }
}

#[test]
fn a_merge_settles_a_reference_whose_target_the_other_side_replaced_at_its_path() {
    let instance = reference_merge_instance;
    let reference = json!({
        "_type": "Ref",
        "settingsId": "target",
        "pathSegments": ["Workspace", "Kit", "Target"],
        "pathOrdinals": [1, 1, 1],
    });
    let workspace_path = PathBuf::from("instances/Workspace.renium");
    let replicated_path = PathBuf::from("instances/ReplicatedStorage.renium");
    let snapshot = |replaced: bool, value: Option<&Value>| {
        let target = if replaced {
            instance("replacement", "Target", "Part", Some(1), None)
        } else {
            instance("target", "Target", "Folder", Some(1), None)
        };
        ProjectSnapshot {
            entries: PathMap::from([
                (
                    workspace_path.clone(),
                    reference_merge_store(vec![
                        instance("ws", "Workspace", "Workspace", None, None),
                        instance("kit", "Kit", "Folder", Some(0), None),
                        target,
                    ]),
                ),
                (
                    replicated_path.clone(),
                    reference_merge_store(vec![
                        instance("rs", "ReplicatedStorage", "ReplicatedStorage", None, None),
                        instance("pointer", "Pointer", "ObjectValue", Some(0), value),
                    ]),
                ),
            ]),
        }
    };
    // The files point ReplicatedStorage.Pointer at Workspace.Kit.Target
    // while Studio removes that folder and puts a part at its path.
    let baseline = snapshot(false, None);
    let editor = snapshot(false, Some(&reference));
    let studio = snapshot(true, None);
    let merge = |preference| {
        let (merged, conflicts, _) =
            merge_snapshots_with_changes(Some(&baseline), &editor, &studio, preference, None)
                .unwrap();
        let targets = settings_document(merged.entries.get(&workspace_path))
            .unwrap()
            .instances
            .iter()
            .filter(|instance| instance.name == "Target")
            .map(|instance| instance.settings_id.clone())
            .collect::<BTreeSet<_>>();
        let value = settings_document(merged.entries.get(&replicated_path))
            .unwrap()
            .instances[1]
            .properties
            .get("Value")
            .cloned();
        (targets, value, conflicts)
    };
    let ids = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<BTreeSet<_>>();
    let (_, _, conflicts) = merge(ConflictPreference::None);
    assert_eq!(
        conflicts
            .iter()
            .map(|conflict| conflict.detail.as_str())
            .collect::<Vec<_>>(),
        [
            "instances/ReplicatedStorage.renium: ReplicatedStorage/Pointer: Value refers to Workspace.Kit.Target (id=target), which Studio removed; deciding studio clears Value if Workspace.Kit.Target stays removed; deciding editor keeps Value, bringing Workspace.Kit.Target back if removed"
        ]
    );
    let (targets, value, conflicts) = merge(ConflictPreference::Editor);
    assert!(conflicts.is_empty(), "{conflicts:?}");
    assert_eq!(targets, ids(&["replacement", "target"]));
    assert_eq!(value.unwrap()["settingsId"], "target");
    let (targets, value, conflicts) = merge(ConflictPreference::Studio);
    assert!(conflicts.is_empty(), "{conflicts:?}");
    assert_eq!(targets, ids(&["replacement"]));
    assert_eq!(value, Some(json!({"_type": "Ref"})));
    // The side that moved the target since says where it is, while the files
    // edit the instance that names it. Studio may name it by its path alone.
    let mut moved = reference.clone();
    moved["pathSegments"][1] = json!("Box");
    let mut by_path = reference.clone();
    by_path.as_object_mut().unwrap().remove("settingsId");
    let cases = [
        (&moved, &reference),
        (&moved, &by_path),
        (&reference, &moved),
    ];
    for (files, studio) in cases {
        let side = |held: &Value| {
            let mut side = snapshot(false, Some(held));
            if held == &moved {
                let store = side.entries.get_mut(&workspace_path).unwrap();
                let mut document = settings_document(Some(store)).unwrap();
                document.instances[1].name = "Box".into();
                *store = reference_merge_store(document.instances);
            }
            side
        };
        let mut files = side(files);
        let store = files.entries.get_mut(&replicated_path).unwrap();
        let mut document = settings_document(Some(store)).unwrap();
        document.instances[1].name = "Renamed".into();
        *store = reference_merge_store(document.instances);
        let (merged, conflicts, _) = merge_snapshots_with_changes(
            Some(&side(&reference)),
            &files,
            &side(studio),
            ConflictPreference::None,
            None,
        )
        .unwrap();
        assert!(conflicts.is_empty(), "{conflicts:?}");
        let pointer = &settings_document(merged.entries.get(&replicated_path))
            .unwrap()
            .instances[1];
        assert_eq!(
            (pointer.name.as_str(), pointer.properties.get("Value")),
            ("Renamed", Some(&moved)),
            "Studio holds {studio}"
        );
    }
}

#[test]
fn a_restored_reference_target_brings_back_what_it_refers_to() {
    let instance = reference_merge_instance;
    let reference = |service: &str, name: &str, id: &str| {
        json!({
            "_type": "Ref",
            "settingsId": id,
            "pathSegments": [service, name],
            "pathOrdinals": [1, 1],
        })
    };
    let workspace_path = PathBuf::from("src/Workspace/__roblox_sync_settings.renium");
    let replicated_path = PathBuf::from("src/ReplicatedStorage/__roblox_sync_settings.renium");
    let server_path = PathBuf::from("src/ServerStorage/__roblox_sync_settings.renium");
    let source_path = PathBuf::from("src/ServerStorage/C.luau");
    let source = b"return 'c'".as_slice();
    // Workspace.A refers to Workspace.B, B to the script ServerStorage.C.
    let snapshot = |with_targets: bool, value: Option<&Value>| {
        let mut workspace = vec![instance("ws", "Workspace", "Workspace", None, None)];
        let mut server = vec![instance("ss", "ServerStorage", "ServerStorage", None, None)];
        let mut entries = PathMap::new();
        if with_targets {
            workspace.push(instance(
                "a",
                "A",
                "ObjectValue",
                Some(0),
                Some(&reference("Workspace", "B", "b")),
            ));
            workspace.push(instance(
                "b",
                "B",
                "ObjectValue",
                Some(0),
                Some(&reference("ServerStorage", "C", "c")),
            ));
            server.push(instance("c", "C", "ModuleScript", Some(0), None));
            entries.insert(source_path.clone(), SnapshotEntry::file(source.to_vec()));
        }
        entries.insert(workspace_path.clone(), reference_merge_store(workspace));
        entries.insert(server_path.clone(), reference_merge_store(server));
        entries.insert(
            replicated_path.clone(),
            reference_merge_store(vec![
                instance("rs", "ReplicatedStorage", "ReplicatedStorage", None, None),
                instance("pointer", "Pointer", "ObjectValue", Some(0), value),
            ]),
        );
        ProjectSnapshot { entries }
    };
    // The files point ReplicatedStorage.Pointer at A while Studio removes
    // A, B and C.
    let baseline = snapshot(true, None);
    let editor = snapshot(true, Some(&reference("Workspace", "A", "a")));
    let studio = snapshot(false, None);
    let (merged, conflicts, changes) = merge_snapshots_with_changes(
        Some(&baseline),
        &editor,
        &studio,
        ConflictPreference::Editor,
        None,
    )
    .unwrap();
    assert!(conflicts.is_empty(), "{conflicts:?}");
    let names = |path: &PathBuf| {
        settings_document(merged.entries.get(path))
            .unwrap()
            .instances
            .into_iter()
            .map(|instance| instance.name)
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&workspace_path), ["Workspace", "A", "B"]);
    assert_eq!(names(&server_path), ["ServerStorage", "C"]);
    assert!(merged.entries.get(&source_path) == editor.entries.get(&source_path));
    for path in [&workspace_path, &server_path, &source_path] {
        assert!(changes.studio.contains(path), "{}", path.display());
        assert!(!changes.editor.contains(path), "{}", path.display());
    }
}

#[test]
fn first_pairing_unions_separate_files_and_blocks_same_file_conflicts() {
    let editor = file_snapshot(&[("src/A.luau", b"return 'editor'")]);
    let studio = file_snapshot(&[("src/B.luau", b"return 'studio'")]);
    let (merged, conflicts) =
        merge_snapshots(None, &editor, &studio, ConflictPreference::None).unwrap();
    assert!(conflicts.is_empty());
    assert_eq!(merged.entries.len(), 2);

    let studio = file_snapshot(&[("src/A.luau", b"return 'studio'")]);
    let (_, conflicts) = merge_snapshots(None, &editor, &studio, ConflictPreference::None).unwrap();
    assert_eq!(conflicts.len(), 1);

    let editor = file_snapshot(&[("src/A.luau", b"local a = 1\r\nreturn a\r\n")]);
    let studio = file_snapshot(&[("src/A.luau", b"local a = 1\nreturn a\n")]);
    let (merged, conflicts) =
        merge_snapshots(None, &editor, &studio, ConflictPreference::None).unwrap();
    assert!(conflicts.is_empty());
    assert!(merged == editor);
    assert!(snapshots_equivalent(&editor, &studio).unwrap());

    let service_root = |id: &str| SettingsBytecodeInstance {
        settings_id: id.to_string(),
        name: "ReplicatedStorage".to_string(),
        class_name: "ReplicatedStorage".to_string(),
        parent_index: None,
        properties: Map::new(),
        attributes: Map::new(),
    };
    let child = |id: &str, name: &str| SettingsBytecodeInstance {
        settings_id: id.to_string(),
        name: name.to_string(),
        class_name: "Folder".to_string(),
        parent_index: Some(0),
        properties: Map::new(),
        attributes: Map::new(),
    };
    let settings_snapshot = |document: SettingsBytecode| ProjectSnapshot {
        entries: [(
            PathBuf::from("src/ReplicatedStorage/__roblox_sync_settings.renium"),
            SnapshotEntry::file(encode_settings_bytecode(&document).unwrap()),
        )]
        .into_iter()
        .collect(),
    };
    let editor = settings_snapshot(SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![
            service_root("editor-root"),
            child("editor-child", "FromEditor"),
        ],
    });
    let studio = settings_snapshot(SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![
            service_root("studio-root"),
            child("studio-child", "FromStudio"),
        ],
    });
    let (merged, conflicts) =
        merge_snapshots(None, &editor, &studio, ConflictPreference::None).unwrap();
    assert!(conflicts.is_empty());
    let merged = settings_document(merged.entries.get(Path::new(
        "src/ReplicatedStorage/__roblox_sync_settings.renium",
    )))
    .unwrap();
    assert_eq!(merged.instances.len(), 3);

    let duplicate = |id: &str, value: &str| SettingsBytecodeInstance {
        settings_id: id.to_string(),
        name: "Duplicate".to_string(),
        class_name: "StringValue".to_string(),
        parent_index: Some(0),
        properties: Map::from_iter([("Value".to_string(), Value::String(value.to_string()))]),
        attributes: Map::new(),
    };
    let editor = settings_snapshot(SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![
            service_root("editor-root"),
            duplicate("editor-a", "A"),
            duplicate("editor-b", "B"),
        ],
    });
    let studio = settings_snapshot(SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![
            service_root("studio-root"),
            duplicate("studio-a", "B"),
            duplicate("studio-b", "A"),
        ],
    });
    let (merged, conflicts) =
        merge_snapshots(None, &editor, &studio, ConflictPreference::Editor).unwrap();
    assert!(conflicts.is_empty(), "{conflicts:?}");
    assert_eq!(
        settings_document(merged.entries.values().next())
            .unwrap()
            .instances
            .len(),
        3
    );

    // A hull compares by the fidelity it encodes in the first comparison;
    // the merge itself keeps whichever bytes Studio has.
    let hull = |bytes: &[u8]| json!({"_type": "SharedString", "base64": base64::encode(bytes)});
    let meshed = |id: &str, hull_value: Value| SettingsBytecodeInstance {
        settings_id: id.to_string(),
        name: "Mesh".to_string(),
        class_name: "MeshPart".to_string(),
        parent_index: Some(0),
        properties: Map::from_iter([("PhysicalConfigData".to_string(), hull_value)]),
        attributes: Map::new(),
    };
    let same_fidelity = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![
            service_root("root"),
            meshed("files", hull(b"CSGPHS\x08\0\0\0\x01\0first cook")),
            meshed("files", hull(b"CSGPHS\x08\0\0\0\x01\0second cook")),
            meshed("files", hull(b"CSGPHS\x08\0\0\0\x02\0box")),
            meshed("files", hull(b"CSGPHS\0\0\0\0BLOCK")),
            meshed("files", hull(b"opaque legacy hull a")),
            meshed("files", hull(b"opaque legacy hull b")),
        ],
    };
    assert!(settings_instances_equal(
        &same_fidelity,
        1,
        &same_fidelity,
        2
    ));
    assert!(!settings_instances_equal(
        &same_fidelity,
        1,
        &same_fidelity,
        3
    ));
    assert!(settings_instances_equal(
        &same_fidelity,
        3,
        &same_fidelity,
        4
    ));
    assert!(!settings_instances_equal(
        &same_fidelity,
        5,
        &same_fidelity,
        6
    ));
    assert!(settings_instances_equal(
        &same_fidelity,
        5,
        &same_fidelity,
        5
    ));

    let editor = settings_snapshot(SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![service_root("editor-root"), child("editor-child", "Same")],
    });
    let mut studio_child = child("studio-child", "Same");
    studio_child.class_name = "Model".to_string();
    let studio = settings_snapshot(SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![service_root("studio-root"), studio_child],
    });
    let (_, conflicts) =
        merge_snapshots(None, &editor, &studio, ConflictPreference::Editor).unwrap();
    assert!(
        conflicts
            .iter()
            .any(|conflict| conflict.detail.contains("different classes"))
    );
}

#[test]
fn three_way_merge_keeps_independent_changes() {
    let baseline = file_snapshot(&[
        ("src/A.luau", b"return 'base-a'"),
        ("src/B.luau", b"return 'base-b'"),
    ]);
    let editor = file_snapshot(&[
        ("src/A.luau", b"return 'editor'"),
        ("src/B.luau", b"return 'base-b'"),
    ]);
    let studio = file_snapshot(&[
        ("src/A.luau", b"return 'base-a'"),
        ("src/B.luau", b"return 'studio'"),
    ]);
    let (merged, conflicts) =
        merge_snapshots(Some(&baseline), &editor, &studio, ConflictPreference::None).unwrap();
    assert!(conflicts.is_empty());
    assert!(
        merged.entries.get(Path::new("src/A.luau")) == editor.entries.get(Path::new("src/A.luau"))
    );
    assert!(
        merged.entries.get(Path::new("src/B.luau")) == studio.entries.get(Path::new("src/B.luau"))
    );

    let shared = file_snapshot(&[("src/A.luau", b"return 'shared'")]);
    let reverted = file_snapshot(&[("src/A.luau", b"return 'base-a'")]);
    let changed = file_snapshot(&[("src/A.luau", b"return 'studio-again'")]);
    let (_, stale_conflicts) = merge_snapshots(
        Some(&baseline),
        &reverted,
        &changed,
        ConflictPreference::None,
    )
    .unwrap();
    assert!(stale_conflicts.is_empty());
    let (_, current_conflicts) =
        merge_snapshots(Some(&shared), &reverted, &changed, ConflictPreference::None).unwrap();
    assert_eq!(current_conflicts.len(), 1);

    let deleted = ProjectSnapshot::default();
    let (merged, structural_conflicts) = merge_snapshots(
        Some(&shared),
        &deleted,
        &changed,
        ConflictPreference::Editor,
    )
    .unwrap();
    assert!(structural_conflicts.is_empty());
    assert!(!merged.entries.contains_key(Path::new("src/A.luau")));
    let (merged, structural_conflicts) = merge_snapshots(
        Some(&shared),
        &deleted,
        &changed,
        ConflictPreference::Studio,
    )
    .unwrap();
    assert!(structural_conflicts.is_empty());
    assert!(
        merged.entries.get(Path::new("src/A.luau")) == changed.entries.get(Path::new("src/A.luau"))
    );

    let parent = PathBuf::from("src/Folder");
    let baseline = ProjectSnapshot {
        entries: [(parent.clone(), SnapshotEntry::Directory)]
            .into_iter()
            .collect(),
    };
    let studio = ProjectSnapshot {
        entries: [
            (parent, SnapshotEntry::Directory),
            (
                PathBuf::from("src/Folder/New.luau"),
                SnapshotEntry::file(b"return true"),
            ),
        ]
        .into_iter()
        .collect(),
    };
    let (merged, structural_conflicts) = merge_snapshots(
        Some(&baseline),
        &ProjectSnapshot::default(),
        &studio,
        ConflictPreference::Editor,
    )
    .unwrap();
    assert!(structural_conflicts.is_empty());
    assert!(
        merged.entries.get(Path::new("src/Folder/New.luau"))
            == studio.entries.get(Path::new("src/Folder/New.luau"))
    );

    let instance = |id: &str, name: &str, parent_index: Option<usize>| SettingsBytecodeInstance {
        settings_id: id.to_string(),
        name: name.to_string(),
        class_name: "Folder".to_string(),
        parent_index,
        properties: Map::new(),
        attributes: Map::new(),
    };
    let settings_snapshot = |instances| ProjectSnapshot {
        entries: [(
            PathBuf::from("src/ReplicatedStorage/__roblox_sync_settings.renium"),
            SnapshotEntry::File(
                encode_settings_bytecode(&SettingsBytecode {
                    version: SETTINGS_BINARY_VERSION,
                    instances,
                })
                .unwrap()
                .into(),
            ),
        )]
        .into_iter()
        .collect(),
    };
    let baseline = settings_snapshot(vec![
        instance("root", "ReplicatedStorage", None),
        instance("a", "A", Some(0)),
        instance("b", "B", Some(0)),
    ]);
    let editor = settings_snapshot(vec![
        instance("root", "ReplicatedStorage", None),
        instance("a", "A", Some(0)),
        instance("b", "B", Some(1)),
    ]);
    let studio = settings_snapshot(vec![
        instance("root", "ReplicatedStorage", None),
        instance("b", "B", Some(0)),
        instance("a", "A", Some(1)),
    ]);
    let (merged, cycle_conflicts) =
        merge_snapshots(Some(&baseline), &editor, &studio, ConflictPreference::None).unwrap();
    assert!(!cycle_conflicts.is_empty());
    assert_eq!(
        settings_document(merged.entries.values().next())
            .unwrap()
            .instances
            .len(),
        3
    );
    for (preference, expected_a, expected_b) in [
        (ConflictPreference::Studio, Some("b"), Some("root")),
        (ConflictPreference::Editor, Some("root"), Some("a")),
    ] {
        let (merged, conflicts) =
            merge_snapshots(Some(&baseline), &editor, &studio, preference).unwrap();
        assert!(conflicts.is_empty());
        let document = settings_document(merged.entries.values().next()).unwrap();
        let parents = document
            .instances
            .iter()
            .map(|instance| {
                (
                    instance.settings_id.as_str(),
                    instance
                        .parent_index
                        .map(|parent| document.instances[parent].settings_id.as_str()),
                )
            })
            .collect::<HashMap<_, _>>();
        assert_eq!(parents["a"], expected_a);
        assert_eq!(parents["b"], expected_b);
    }

    let script_snapshot = |name: &str, source: &[u8]| ProjectSnapshot {
        entries: [
            (
                PathBuf::from("src/ReplicatedStorage/__roblox_sync_settings.renium"),
                SnapshotEntry::File(
                    encode_settings_bytecode(&SettingsBytecode {
                        version: SETTINGS_BINARY_VERSION,
                        instances: vec![
                            instance("root", "ReplicatedStorage", None),
                            SettingsBytecodeInstance {
                                settings_id: "script".to_string(),
                                name: name.to_string(),
                                class_name: "ModuleScript".to_string(),
                                parent_index: Some(0),
                                properties: Map::new(),
                                attributes: Map::new(),
                            },
                        ],
                    })
                    .unwrap()
                    .into(),
                ),
            ),
            (
                PathBuf::from(format!("src/ReplicatedStorage/{name}.luau")),
                SnapshotEntry::file(source.to_vec()),
            ),
        ]
        .into_iter()
        .collect(),
    };
    let baseline = script_snapshot("Original", b"return 'base'");
    let editor = script_snapshot("EditorName", b"return 'editor'");
    let studio = script_snapshot("StudioName", b"return 'studio'");
    let (merged, conflicts) = merge_snapshots(
        Some(&baseline),
        &editor,
        &studio,
        ConflictPreference::Editor,
    )
    .unwrap();
    assert!(conflicts.is_empty());
    assert!(
        merged
            .entries
            .contains_key(Path::new("src/ReplicatedStorage/EditorName.luau"))
    );
    assert!(
        !merged
            .entries
            .contains_key(Path::new("src/ReplicatedStorage/StudioName.luau"))
    );
    let (merged, conflicts) = merge_snapshots(
        Some(&baseline),
        &editor,
        &studio,
        ConflictPreference::Studio,
    )
    .unwrap();
    assert!(conflicts.is_empty());
    assert!(
        merged
            .entries
            .contains_key(Path::new("src/ReplicatedStorage/StudioName.luau"))
    );
    assert!(
        !merged
            .entries
            .contains_key(Path::new("src/ReplicatedStorage/EditorName.luau"))
    );
}

#[test]
fn source_edit_conflicts_with_script_deletion_before_source_enters_baseline() {
    let settings_path = PathBuf::from("src/ReplicatedStorage/__roblox_sync_settings.renium");
    let source_path = PathBuf::from("src/ReplicatedStorage/Logic.luau");
    let settings = |include_script| {
        let mut instances = vec![SettingsBytecodeInstance {
            settings_id: "root".to_string(),
            name: "ReplicatedStorage".to_string(),
            class_name: "ReplicatedStorage".to_string(),
            parent_index: None,
            properties: Map::new(),
            attributes: Map::new(),
        }];
        if include_script {
            instances.push(SettingsBytecodeInstance {
                settings_id: "script".to_string(),
                name: "Logic".to_string(),
                class_name: "ModuleScript".to_string(),
                parent_index: Some(0),
                properties: Map::new(),
                attributes: Map::new(),
            });
        }
        SnapshotEntry::File(
            encode_settings_bytecode(&SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances,
            })
            .unwrap()
            .into(),
        )
    };
    let baseline = ProjectSnapshot {
        entries: [(settings_path.clone(), settings(true))]
            .into_iter()
            .collect(),
    };
    let editor = ProjectSnapshot {
        entries: [
            (settings_path.clone(), settings(true)),
            (
                source_path.clone(),
                SnapshotEntry::file(b"return 'edited before baseline'"),
            ),
        ]
        .into_iter()
        .collect(),
    };
    let studio = ProjectSnapshot {
        entries: [(settings_path.clone(), settings(false))]
            .into_iter()
            .collect(),
    };

    let (_, conflicts) =
        merge_snapshots(Some(&baseline), &editor, &studio, ConflictPreference::None).unwrap();
    assert_eq!(conflicts.len(), 1);
    assert!(
        conflicts[0]
            .detail
            .contains("the files changed it and Studio removed it"),
        "{conflicts:?}"
    );

    let (merged, conflicts) = merge_snapshots(
        Some(&baseline),
        &editor,
        &studio,
        ConflictPreference::Editor,
    )
    .unwrap();
    assert!(conflicts.is_empty());
    assert!(merged.entries.contains_key(&source_path));
    assert_eq!(
        settings_document(merged.entries.get(&settings_path))
            .unwrap()
            .instances
            .len(),
        2
    );

    let (merged, conflicts) = merge_snapshots(
        Some(&baseline),
        &editor,
        &studio,
        ConflictPreference::Studio,
    )
    .unwrap();
    assert!(conflicts.is_empty());
    assert!(!merged.entries.contains_key(&source_path));
    assert_eq!(
        settings_document(merged.entries.get(&settings_path))
            .unwrap()
            .instances
            .len(),
        1
    );

    let (_, conflicts) =
        merge_snapshots(Some(&baseline), &studio, &editor, ConflictPreference::None).unwrap();
    assert_eq!(conflicts.len(), 1);
    assert!(
        conflicts[0]
            .detail
            .contains("Studio changed it and the files removed it"),
        "{conflicts:?}"
    );

    let (merged, conflicts) = merge_snapshots(
        Some(&baseline),
        &studio,
        &editor,
        ConflictPreference::Studio,
    )
    .unwrap();
    assert!(conflicts.is_empty());
    assert!(merged.entries.contains_key(&source_path));

    let (merged, conflicts) = merge_snapshots(
        Some(&baseline),
        &studio,
        &editor,
        ConflictPreference::Editor,
    )
    .unwrap();
    assert!(conflicts.is_empty());
    assert!(!merged.entries.contains_key(&source_path));
}

#[test]
fn a_script_the_merge_brings_back_keeps_its_source_file() {
    let settings_path = PathBuf::from("src/ReplicatedStorage/__roblox_sync_settings.renium");
    let source_path = PathBuf::from("src/ReplicatedStorage/Logic.luau");
    let instance = |id: &str, name: &str, class_name: &str, parent_index: Option<usize>| {
        SettingsBytecodeInstance {
            settings_id: id.to_string(),
            name: name.to_string(),
            class_name: class_name.to_string(),
            parent_index,
            properties: Map::new(),
            attributes: Map::new(),
        }
    };
    let root = || instance("root", "ReplicatedStorage", "ReplicatedStorage", None);
    let logic = || instance("script", "Logic", "ModuleScript", Some(0));
    let snapshot = |instances: Vec<SettingsBytecodeInstance>, source: Option<&[u8]>| {
        let mut snapshot = ProjectSnapshot::default();
        snapshot.entries.insert(
            settings_path.clone(),
            SnapshotEntry::File(
                encode_settings_bytecode(&SettingsBytecode {
                    version: SETTINGS_BINARY_VERSION,
                    instances,
                })
                .unwrap()
                .into(),
            ),
        );
        if let Some(source) = source {
            snapshot
                .entries
                .insert(source_path.clone(), SnapshotEntry::file(source.to_vec()));
        }
        snapshot
    };
    let names = |merged: &ProjectSnapshot| {
        settings_document(merged.entries.get(&settings_path))
            .unwrap()
            .instances
            .into_iter()
            .map(|instance| instance.name)
            .collect::<Vec<_>>()
    };
    let source = b"return 'base'".as_slice();
    let baseline = snapshot(
        vec![
            root(),
            logic(),
            instance("ptr", "Pointer", "ObjectValue", Some(0)),
        ],
        Some(source),
    );
    let removed = snapshot(
        vec![root(), instance("ptr", "Pointer", "ObjectValue", Some(0))],
        None,
    );
    let mut pointer = instance("ptr", "Pointer", "ObjectValue", Some(0));
    pointer.properties.insert(
        "Value".to_string(),
        json!({"_type": "Ref", "settingsId": "script"}),
    );
    let referred = snapshot(vec![root(), logic(), pointer], Some(source));

    // The files removed the script, Studio points at it and wins: the script
    // comes back with the source Studio has, which the files now lack.
    let (merged, conflicts, changes) = merge_snapshots_with_changes(
        Some(&baseline),
        &removed,
        &referred,
        ConflictPreference::Studio,
        None,
    )
    .unwrap();
    assert!(conflicts.is_empty(), "{conflicts:?}");
    assert_eq!(names(&merged), ["ReplicatedStorage", "Logic", "Pointer"]);
    assert!(merged.entries.get(&source_path) == referred.entries.get(&source_path));
    assert!(changes.editor.contains(&source_path));
    assert!(!changes.studio.contains(&source_path));

    // The same with the sides swapped.
    let (merged, conflicts, changes) = merge_snapshots_with_changes(
        Some(&baseline),
        &referred,
        &removed,
        ConflictPreference::Editor,
        None,
    )
    .unwrap();
    assert!(conflicts.is_empty(), "{conflicts:?}");
    assert_eq!(names(&merged), ["ReplicatedStorage", "Pointer", "Logic"]);
    assert!(merged.entries.get(&source_path) == referred.entries.get(&source_path));
    assert!(changes.studio.contains(&source_path));
    assert!(!changes.editor.contains(&source_path));

    // The removal wins: the script and its source stay removed.
    let (merged, conflicts) = merge_snapshots(
        Some(&baseline),
        &removed,
        &referred,
        ConflictPreference::Editor,
    )
    .unwrap();
    assert!(conflicts.is_empty(), "{conflicts:?}");
    assert_eq!(names(&merged), ["ReplicatedStorage", "Pointer"]);
    assert!(!merged.entries.contains_key(&source_path));

    // A script kept for an attribute Studio gave it keeps its source too.
    let mut marked = logic();
    marked.attributes.insert("Mark".to_string(), json!(1));
    let changed = snapshot(
        vec![
            root(),
            marked,
            instance("ptr", "Pointer", "ObjectValue", Some(0)),
        ],
        Some(source),
    );
    let (merged, conflicts, changes) = merge_snapshots_with_changes(
        Some(&baseline),
        &removed,
        &changed,
        ConflictPreference::Studio,
        None,
    )
    .unwrap();
    assert!(conflicts.is_empty(), "{conflicts:?}");
    assert_eq!(names(&merged), ["ReplicatedStorage", "Logic", "Pointer"]);
    assert!(merged.entries.get(&source_path) == changed.entries.get(&source_path));
    assert!(changes.editor.contains(&source_path));

    // A script that comes back as the parent of an added instance keeps its
    // source as well.
    let folder_path = PathBuf::from("src/ReplicatedStorage/Logic");
    let init_path = folder_path.join("init.luau");
    let nested = |mut snapshot: ProjectSnapshot| {
        if let Some(source) = snapshot.entries.remove(&source_path) {
            snapshot
                .entries
                .insert(folder_path.clone(), SnapshotEntry::Directory);
            snapshot.entries.insert(init_path.clone(), source);
        }
        snapshot
    };
    let old = || instance("old", "Old", "Folder", Some(1));
    let baseline = nested(snapshot(vec![root(), logic(), old()], Some(source)));
    let removed = snapshot(vec![root()], None);
    let added = nested(snapshot(
        vec![
            root(),
            logic(),
            old(),
            instance("new", "New", "Folder", Some(1)),
        ],
        Some(source),
    ));
    let (merged, conflicts, changes) = merge_snapshots_with_changes(
        Some(&baseline),
        &removed,
        &added,
        ConflictPreference::Studio,
        None,
    )
    .unwrap();
    assert!(conflicts.is_empty(), "{conflicts:?}");
    assert_eq!(names(&merged), ["ReplicatedStorage", "Logic", "New"]);
    assert!(merged.entries.get(&init_path) == added.entries.get(&init_path));
    assert!(merged.entries.get(&folder_path) == Some(&SnapshotEntry::Directory));
    assert!(changes.editor.contains(&init_path));
    assert!(changes.editor.contains(&folder_path));
    assert!(!changes.studio.contains(&init_path));
}

fn new_branch_fixture() -> (SettingsBytecode, SettingsBytecode, SettingsBytecode) {
    let instance = |id: &str, name: &str, class: &str, parent| {
        SettingsBytecodeInstance::new(id.to_string(), name.to_string(), class.to_string(), parent)
    };
    let base = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![instance(
            "root",
            "ReplicatedStorage",
            "ReplicatedStorage",
            None,
        )],
    };
    let mut editor = base.clone();
    editor.instances.extend([
        instance("button", "ShiftLockButton", "TextButton", Some(0)),
        instance("corner", "UICorner", "UICorner", Some(1)),
        instance("ref", "Reference", "ObjectValue", Some(1)),
    ]);
    for name in [
        "TopLeftRadius",
        "TopRightRadius",
        "BottomLeftRadius",
        "BottomRightRadius",
    ] {
        editor.instances[2].properties.insert(
            name.to_string(),
            json!({"_type":"UDim","scale":1.0,"offset":0.0}),
        );
    }
    editor.instances[3].properties.insert(
        "Value".to_string(),
        json!({"_type":"Ref","settingsId":"corner"}),
    );
    let mut studio = editor.clone();
    // New instance IDs can collide across observations, including cycles and
    // an unrelated addition occupying the ID wanted by a matching node.
    studio.instances[1].settings_id = "corner".to_string();
    studio.instances[2].settings_id = "button".to_string();
    studio.instances[3].settings_id = "studio-ref".to_string();
    studio.instances[3].properties.insert(
        "Value".to_string(),
        json!({"_type":"Ref","settingsId":"button"}),
    );
    studio.instances[1]
        .properties
        .insert("Sink".to_string(), json!({"_type":"EnumItem","name":"1"}));
    studio
        .instances
        .push(instance("ref", "StudioOnly", "Folder", Some(0)));
    (base, editor, studio)
}

#[test]
fn reconciliation_matches_new_branches_without_duplicating_property_differences() {
    let path = Path::new("src/ReplicatedStorage/__roblox_sync_settings.renium");
    for iteration in 0..32 {
        let (base, mut editor, mut studio) = new_branch_fixture();
        // Vary traversal indices independently of structural path IDs.
        for i in 0..iteration {
            studio.instances.push(SettingsBytecodeInstance::new(
                format!("unrelated-{i}"),
                format!("Unrelated{i}"),
                "Folder".to_string(),
                Some(0),
            ));
        }
        if iteration % 2 == 0 {
            std::mem::swap(&mut editor, &mut studio);
        }
        let snapshot = |doc: &SettingsBytecode| {
            file_snapshot(&[(
                path.to_str().unwrap(),
                &encode_settings_bytecode(doc).unwrap(),
            )])
        };
        let (merged, conflicts) = merge_snapshots(
            Some(&snapshot(&base)),
            &snapshot(&editor),
            &snapshot(&studio),
            ConflictPreference::None,
        )
        .unwrap();
        assert!(conflicts.is_empty(), "{conflicts:?}");
        let merged = settings_document(merged.entries.get(path)).unwrap();
        for name in ["ShiftLockButton", "UICorner", "Reference", "StudioOnly"] {
            assert_eq!(
                merged.instances.iter().filter(|i| i.name == name).count(),
                1,
                "{name}, iteration {iteration}"
            );
        }
        let corner = merged
            .instances
            .iter()
            .find(|i| i.name == "UICorner")
            .unwrap();
        assert_eq!(
            corner.properties,
            new_branch_fixture().1.instances[2].properties
        );
        let holder = merged
            .instances
            .iter()
            .find(|i| i.name == "Reference")
            .unwrap();
        assert_eq!(holder.properties["Value"]["settingsId"], corner.settings_id);
        assert_eq!(
            merged
                .instances
                .iter()
                .map(|i| &i.settings_id)
                .collect::<HashSet<_>>()
                .len(),
            merged.instances.len()
        );
        let mut plan = ReconcilePushPlan::default();
        append_settings_push_plan(path, &merged, &studio, &mut plan).unwrap();
        assert!(
            !plan.recreated_settings_ids.contains(&corner.settings_id),
            "untouched corner scheduled for recreation"
        );
        assert!(
            plan.property_removals
                .iter()
                .all(|change| change.settings_id.as_deref() != Some(&corner.settings_id)),
            "unchanged radii scheduled for reset"
        );
    }
}

#[test]
fn new_duplicates_keep_persistent_identity_after_edits_and_reordering() {
    let root =
        SettingsBytecodeInstance::new("root".into(), "Workspace".into(), "Workspace".into(), None);
    let base = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![root],
    };
    let mut editor = base.clone();
    for i in 1..=2 {
        let mut part = SettingsBytecodeInstance::new(
            format!("debug:old-{i}"),
            "Part".into(),
            "Part".into(),
            Some(0),
        );
        part.properties.insert(
            "UniqueId".into(),
            json!({"_type":"UniqueId","value":format!("{i:032x}")}),
        );
        part.properties
            .insert("Transparency".into(), json!(i as f64 / 10.0));
        editor.instances.push(part);
    }
    let mut studio = editor.clone();
    studio.instances[1].settings_id = "debug:new-1".into();
    studio.instances[2].settings_id = "debug:new-2".into();
    studio.instances[1]
        .properties
        .insert("Transparency".into(), json!(0.7));
    studio.instances[2]
        .properties
        .insert("Transparency".into(), json!(0.8));
    studio.instances[0].properties.insert(
        "PrimaryPart".into(),
        json!({"_type":"Ref","settingsId":"debug:new-1"}),
    );
    studio.instances.swap(1, 2);
    let mut first_pair = studio.clone();
    let mut first_pair_conflicts = ConflictLog::new(ConflictPreference::None);
    align_first_pairing(
        Path::new("instances/Workspace.renium"),
        &mut editor.clone(),
        &mut first_pair,
        &mut Default::default(),
        &mut first_pair_conflicts,
    );
    let first_pair_conflicts = first_pair_conflicts.open();
    assert!(!first_pair_conflicts.is_empty());
    assert!(
        first_pair_conflicts
            .iter()
            .all(|conflict| conflict.kind != ConflictKind::Pairing),
        "{first_pair_conflicts:?}"
    );
    align_new_instance_ids(&base, &editor, &mut studio).unwrap();
    assert_eq!(studio.instances[1].settings_id, "debug:old-2");
    assert_eq!(studio.instances[2].settings_id, "debug:old-1");
    assert_eq!(
        studio.instances[0].properties["PrimaryPart"]["settingsId"],
        "debug:old-1"
    );
    assert_eq!(studio.instances[2].properties["Transparency"], 0.7);
    let mut conflicts = ConflictLog::new(ConflictPreference::None);
    let merged = merge_reconciliation_settings_documents(
        Path::new("instances/Workspace.renium"),
        [&base, &editor, &studio],
        &Default::default(),
        &mut conflicts,
        &HashSet::new(),
        &HashSet::new(),
    );
    assert_eq!(
        merged.instances.len(),
        3,
        "matched parts must not be duplicated"
    );
    assert!(
        !conflicts.open().is_empty(),
        "identity matching must retain the real value conflict"
    );
}

#[test]
fn native_import_settlement_keeps_checked_values_and_rejects_failed_captures() -> Result<()> {
    let path = PathBuf::from("instances/Workspace.renium");
    let mut root =
        SettingsBytecodeInstance::new("root".into(), "Workspace".into(), "Workspace".into(), None);
    root.properties.insert(
        "CurrentCamera".into(),
        json!({"_type":"Ref", "settingsId":"viewport"}),
    );
    let mut camera =
        SettingsBytecodeInstance::new("viewport".into(), "Camera".into(), "Camera".into(), Some(0));
    camera.properties.insert("FieldOfView".into(), json!(70));
    let mut before = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![root, camera],
    };
    let mut desired = before.clone();
    let mut part =
        SettingsBytecodeInstance::new("part".into(), "Part".into(), "Part".into(), Some(0));
    part.properties.insert("Transparency".into(), json!(0.25));
    part.properties.insert(
        "UniqueId".into(),
        json!({"_type":"UniqueId", "value":format!("{:032x}", 1)}),
    );
    desired.instances.push(part);
    let mut observed = desired.clone();
    observed.instances[1]
        .properties
        .insert("FieldOfView".into(), json!(90));
    observed.instances[2].properties.insert(
        "UniqueId".into(),
        json!({"_type":"UniqueId", "value":format!("{:032x}", 2)}),
    );
    let snapshot = |document: &SettingsBytecode| -> Result<ProjectSnapshot> {
        Ok(ProjectSnapshot {
            entries: PathMap::from([(
                path.clone(),
                SnapshotEntry::file(encode_settings_bytecode(document)?),
            )]),
        })
    };
    let desired_snapshot = snapshot(&desired)?;
    let before_snapshot = snapshot(&before)?;
    let paths = HashSet::from([path.clone()]);
    let mut readback = snapshot(&observed)?;
    let mut prepared = HashMap::from([(
        path.clone(),
        PreparedPushVerification {
            previous: std::mem::replace(
                &mut before,
                SettingsBytecode {
                    version: SETTINGS_BINARY_VERSION,
                    instances: Vec::new(),
                },
            ),
            desired: Some(Arc::new(desired.clone())),
        },
    )]);
    let (failures, _) = verify_and_settle_native_import(
        (&before_snapshot, &desired_snapshot),
        &mut readback,
        &mut PredecodedStores::default(),
        &paths,
        &mut prepared,
        None,
    )?;
    assert!(failures.is_empty());
    let settled = settings_document(readback.entries.get(&path))?;
    assert_eq!(settled.instances[1].properties["FieldOfView"], json!(70));
    assert_eq!(
        settled.instances[2].properties["UniqueId"],
        observed.instances[2].properties["UniqueId"]
    );
    assert!(matches!(
        crate::settings::equivalence::align_pulled_settings_bytes_to_reference(
            match &readback.entries[&path] {
                SnapshotEntry::File(bytes) => bytes,
                _ => unreachable!(),
            },
            &encode_settings_bytecode(&observed)?,
        )?,
        crate::settings::equivalence::SettingsAlignment::Equivalent
    ));

    observed.instances[2]
        .properties
        .insert("Transparency".into(), json!(0.5));
    let mut rejected = snapshot(&observed)?;
    let original = rejected.clone();
    let (failures, _) = verify_and_settle_native_import(
        (&before_snapshot, &desired_snapshot),
        &mut rejected,
        &mut PredecodedStores::default(),
        &paths,
        &mut HashMap::new(),
        None,
    )?;
    assert_eq!(failures, vec![path]);
    assert!(
        rejected == original,
        "A failed verification must not produce settled bytes"
    );
    Ok(())
}

/// Studio has to let go of the parts that a removed joint holds, also one
/// below what goes, before a push places them.
#[test]
fn a_plan_names_the_joints_among_what_it_removes() {
    let instance = |id: &str, class: &str, parent: Option<usize>| {
        SettingsBytecodeInstance::new(id.into(), id.into(), class.into(), parent)
    };
    let document = |instances: &[SettingsBytecodeInstance]| SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: instances.to_vec(),
    };
    let before = [
        instance("Workspace", "Workspace", None),
        instance("Torso", "Part", Some(0)),
        instance("Stays", "Weld", Some(1)),
        instance("Arm", "Model", Some(0)),
        instance("Hand", "Part", Some(3)),
        instance("Grip", "WeldConstraint", Some(4)),
        instance("Wrist", "Motor6D", Some(4)),
        instance("Rope", "RopeConstraint", Some(4)),
    ];
    let path = PathBuf::from("instances/Workspace.renium");
    let mut plan = ReconcilePushPlan::default();
    append_aligned_settings_push_plan(
        &path,
        &document(&before[..3]),
        &document(&before),
        &mut plan,
    )
    .unwrap();
    let mut told = (plan.removed_joints.iter())
        .map(|joint| {
            assert_eq!(joint.reset_properties, ["Part1"]);
            format!("{}:{}", joint.class_name, joint.path_segments.join("."))
        })
        .collect::<Vec<_>>();
    told.sort();
    assert_eq!(
        told,
        [
            "Motor6D:Workspace.Arm.Hand.Wrist",
            "WeldConstraint:Workspace.Arm.Hand.Grip"
        ]
    );
}

#[test]
fn omitted_engine_container_keeps_anchor_but_removes_ordinary_contents() {
    for (service, class_name) in [
        ("Workspace", "Terrain"),
        ("StarterPlayer", "StarterPlayerScripts"),
        ("StarterPlayer", "StarterCharacterScripts"),
        ("TextChatService", "ChatWindowConfiguration"),
        ("TextChatService", "ChatInputBarConfiguration"),
        ("TextChatService", "BubbleChatConfiguration"),
        ("TextChatService", "ChannelTabsConfiguration"),
    ] {
        let instance = |id: &str, name: &str, class: &str, parent_index| SettingsBytecodeInstance {
            settings_id: id.into(),
            name: name.into(),
            class_name: class.into(),
            parent_index,
            properties: Map::new(),
            attributes: Map::new(),
        };
        let root = instance("root", service, service, None);
        let container = instance("anchor", class_name, class_name, Some(0));
        let child = instance("child", "RemovedContent", "Folder", Some(1));
        let namesake = instance("namesake", class_name, "Folder", Some(0));
        let document = |instances| SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances,
        };
        let before = document(vec![root.clone(), container.clone(), child, namesake]);
        let desired = document(vec![root.clone()]);
        let actual = document(vec![root, container]);
        let path = PathBuf::from(format!("src/{service}/__roblox_sync_settings.renium"));
        let mut plan = ReconcilePushPlan::default();
        append_aligned_settings_push_plan(&path, &desired, &before, &mut plan).unwrap();
        let deleted: HashSet<_> = plan
            .instance_deletes
            .iter()
            .flat_map(|change| {
                change
                    .instances
                    .iter()
                    .map(|entry| entry.settings_id.as_str())
            })
            .collect();
        let authored = ["child", "namesake"];
        assert_eq!(deleted, HashSet::from(authored), "{class_name}");
        let mut back = ReconcilePushPlan::default();
        append_aligned_settings_push_plan(&path, &before, &desired, &mut back).unwrap();
        assert_eq!(
            back.recreated_settings_ids,
            HashSet::from(authored.map(String::from)),
            "{class_name}"
        );
        let entry =
            |doc: &SettingsBytecode| SnapshotEntry::file(encode_settings_bytecode(doc).unwrap());
        for desired in [Some(entry(&desired)), None] {
            assert_eq!(
                settings_delta_mismatch(
                    &path,
                    Some(&entry(&before)),
                    desired.as_ref(),
                    Some(&entry(&actual)),
                    None
                )
                .unwrap(),
                None,
                "{class_name}"
            );
            assert!(
                settings_delta_mismatch(
                    &path,
                    Some(&entry(&before)),
                    desired.as_ref(),
                    Some(&entry(&before)),
                    None
                )
                .unwrap()
                .is_some(),
                "Contents must be removed"
            );
        }
        let mut authored = actual.clone();
        authored.instances[1]
            .attributes
            .insert("Authored".into(), json!(true));
        assert!(
            settings_delta_mismatch(
                &path,
                Some(&entry(&actual)),
                Some(&entry(&authored)),
                Some(&entry(&actual)),
                None
            )
            .unwrap()
            .is_some(),
            "Authored anchor edits must verify"
        );
    }
}

#[test]
fn ordinary_reconciliation_never_deletes_a_package_link() {
    let root = SettingsBytecodeInstance {
        settings_id: "root".to_string(),
        name: "ReplicatedStorage".to_string(),
        class_name: "ReplicatedStorage".to_string(),
        parent_index: None,
        properties: Map::new(),
        attributes: Map::new(),
    };
    let package_link = SettingsBytecodeInstance {
        settings_id: "link".to_string(),
        name: "PackageLink".to_string(),
        class_name: "PackageLink".to_string(),
        parent_index: Some(0),
        properties: Map::new(),
        attributes: Map::new(),
    };
    let baseline_doc = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![root.clone(), package_link],
    };
    let editor_doc = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![root],
    };
    let settings_path = PathBuf::from("src/ReplicatedStorage/__roblox_sync_settings.renium");
    let snapshot = |document: &SettingsBytecode| ProjectSnapshot {
        entries: [(
            settings_path.clone(),
            SnapshotEntry::file(encode_settings_bytecode(document).unwrap()),
        )]
        .into_iter()
        .collect(),
    };
    let baseline = snapshot(&baseline_doc);
    let editor = snapshot(&editor_doc);
    let studio = snapshot(&baseline_doc);
    let (_, conflicts) = merge_snapshots(
        Some(&baseline),
        &editor,
        &studio,
        ConflictPreference::Editor,
    )
    .unwrap();
    assert!(
        conflicts
            .iter()
            .any(|conflict| conflict.detail.contains("PackageLink"))
    );
    assert!(
        validate_editor_package_links(&baseline, &editor, std::slice::from_ref(&settings_path))
            .is_err()
    );
}

#[test]
fn reconciliation_allows_replacing_an_entire_package_root() {
    let instance =
        |id: &str, name: &str, class_name: &str, parent_index| SettingsBytecodeInstance {
            settings_id: id.to_string(),
            name: name.to_string(),
            class_name: class_name.to_string(),
            parent_index,
            properties: Map::new(),
            attributes: Map::new(),
        };
    let root = instance("root", "Workspace", "Workspace", None);
    let old_package = instance("old-package", "Old car", "Model", Some(0));
    let old_link = instance("old-link", "PackageLink", "PackageLink", Some(1));
    let new_package = instance("new-package", "New car", "Model", Some(0));
    let new_link = instance("new-link", "PackageLink", "PackageLink", Some(1));
    let document = |instances| SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances,
    };
    let settings_path = PathBuf::from("src/Workspace/__roblox_sync_settings.renium");
    let snapshot = |document: SettingsBytecode| ProjectSnapshot {
        entries: [(
            settings_path.clone(),
            SnapshotEntry::file(encode_settings_bytecode(&document).unwrap()),
        )]
        .into_iter()
        .collect(),
    };
    let baseline = snapshot(document(vec![
        root.clone(),
        old_package.clone(),
        old_link.clone(),
    ]));
    let editor = baseline.clone();
    let studio = snapshot(document(vec![root.clone(), new_package, new_link]));

    let (merged, conflicts) =
        merge_snapshots(Some(&baseline), &editor, &studio, ConflictPreference::None).unwrap();
    assert!(conflicts.is_empty());
    let merged = settings_document(merged.entries.get(&settings_path)).unwrap();
    assert!(
        merged
            .instances
            .iter()
            .any(|instance| instance.name == "New car")
    );
    assert!(
        !merged
            .instances
            .iter()
            .any(|instance| instance.name == "Old car")
    );

    let removed_package = snapshot(document(vec![root]));
    assert!(
        validate_editor_package_links(
            &baseline,
            &removed_package,
            std::slice::from_ref(&settings_path),
        )
        .is_ok()
    );
    let direct_link_removal = snapshot(document(vec![
        instance("root", "Workspace", "Workspace", None),
        old_package,
    ]));
    assert!(
        validate_editor_package_links(
            &baseline,
            &direct_link_removal,
            std::slice::from_ref(&settings_path),
        )
        .is_err()
    );
}

#[test]
fn package_link_guard_uses_project_identity_not_export_ids() {
    let document = |ids: [&str; 4], moved: bool, package_content: &str| SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![
            SettingsBytecodeInstance {
                settings_id: ids[0].to_string(),
                name: "ReplicatedStorage".to_string(),
                class_name: "ReplicatedStorage".to_string(),
                parent_index: None,
                properties: Map::new(),
                attributes: Map::new(),
            },
            SettingsBytecodeInstance {
                settings_id: ids[1].to_string(),
                name: "Container".to_string(),
                class_name: "Folder".to_string(),
                parent_index: Some(0),
                properties: Map::new(),
                attributes: Map::new(),
            },
            SettingsBytecodeInstance {
                settings_id: ids[2].to_string(),
                name: "Package".to_string(),
                class_name: "Folder".to_string(),
                parent_index: Some(usize::from(moved)),
                properties: Map::new(),
                attributes: Map::new(),
            },
            SettingsBytecodeInstance {
                settings_id: ids[3].to_string(),
                name: "PackageLink".to_string(),
                class_name: "PackageLink".to_string(),
                parent_index: Some(2),
                properties: Map::from_iter([(
                    "PackageContent".to_string(),
                    Value::String(package_content.to_string()),
                )]),
                attributes: Map::new(),
            },
        ],
    };
    let path = PathBuf::from("src/ReplicatedStorage/__roblox_sync_settings.renium");
    let snapshot = |document: &SettingsBytecode| ProjectSnapshot {
        entries: [(
            path.clone(),
            SnapshotEntry::file(encode_settings_bytecode(document).unwrap()),
        )]
        .into_iter()
        .collect(),
    };
    let baseline = snapshot(&document(
        ["root", "container", "package", "link"],
        false,
        "rbxassetid://1",
    ));
    let exported = snapshot(&document(
        ["debug:1", "debug:2", "debug:3", "debug:4"],
        false,
        "rbxassetid://1",
    ));
    assert!(
        validate_editor_package_links(&baseline, &exported, std::slice::from_ref(&path)).is_ok()
    );
    let mut transport_omission = document(
        ["debug:1", "debug:2", "debug:3", "debug:4"],
        false,
        "rbxassetid://1",
    );
    transport_omission.instances[3]
        .properties
        .remove("PackageContent");
    transport_omission.instances[3]
        .properties
        .insert("Archivable".to_string(), Value::Bool(true));
    assert!(
        validate_editor_package_links(
            &baseline,
            &snapshot(&transport_omission),
            std::slice::from_ref(&path),
        )
        .is_ok()
    );
    let mut runtime_state = document(
        ["debug:1", "debug:2", "debug:3", "debug:4"],
        false,
        "rbxassetid://1",
    );
    runtime_state.instances[3]
        .properties
        .insert("ModifiedState".to_string(), Value::Number(1.into()));
    assert!(
        validate_editor_package_links(
            &baseline,
            &snapshot(&runtime_state),
            std::slice::from_ref(&path),
        )
        .is_ok()
    );
    let aligned = align_snapshot_ids(&baseline, &exported).unwrap();
    let aligned = settings_document(aligned.entries.get(&path)).unwrap();
    assert_eq!(aligned.instances[3].settings_id, "link");
    assert_eq!(
        aligned.instances[3].properties.get("PackageContent"),
        Some(&Value::String("rbxassetid://1".to_string()))
    );

    let moved = snapshot(&document(
        ["root", "container", "package", "link"],
        true,
        "rbxassetid://1",
    ));
    assert!(validate_editor_package_links(&baseline, &moved, std::slice::from_ref(&path)).is_ok());

    let edited = snapshot(&document(
        ["debug:1", "debug:2", "debug:3", "debug:4"],
        false,
        "rbxassetid://2",
    ));
    assert!(
        validate_editor_package_links(&baseline, &edited, std::slice::from_ref(&path)).is_err()
    );
}

#[test]
fn reconciliation_pushes_only_semantically_changed_instances() {
    let settings_snapshot = |service: &str, document: SettingsBytecode| {
        (
            PathBuf::from(format!("src/{service}/__roblox_sync_settings.renium")),
            SnapshotEntry::file(encode_settings_bytecode(&document).unwrap()),
        )
    };
    let root = |service: &str| SettingsBytecodeInstance {
        settings_id: format!("{service}-root"),
        name: service.to_string(),
        class_name: service.to_string(),
        parent_index: None,
        properties: Map::new(),
        attributes: Map::new(),
    };
    let replicated = |value: &str| SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![
            root("ReplicatedStorage"),
            SettingsBytecodeInstance {
                settings_id: "changed-folder".to_string(),
                name: "Changed".to_string(),
                class_name: "Folder".to_string(),
                parent_index: Some(0),
                properties: Map::from_iter([(
                    "Archivable".to_string(),
                    Value::String(value.to_string()),
                )]),
                attributes: Map::new(),
            },
        ],
    };
    let server = |asset_id: &str, replacement_class: &str| SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![
            root("ServerStorage"),
            SettingsBytecodeInstance {
                settings_id: "replacement".to_string(),
                name: "Replacement".to_string(),
                class_name: replacement_class.to_string(),
                parent_index: Some(0),
                properties: Map::new(),
                attributes: Map::new(),
            },
            SettingsBytecodeInstance {
                settings_id: "public".to_string(),
                name: "Public".to_string(),
                class_name: "Folder".to_string(),
                parent_index: Some(0),
                properties: Map::new(),
                attributes: Map::new(),
            },
            SettingsBytecodeInstance {
                settings_id: "package-link".to_string(),
                name: "PackageLink".to_string(),
                class_name: "PackageLink".to_string(),
                parent_index: Some(2),
                properties: Map::from_iter([(
                    "PackageId".to_string(),
                    Value::String(asset_id.to_string()),
                )]),
                attributes: Map::new(),
            },
        ],
    };
    let studio = ProjectSnapshot {
        entries: [
            settings_snapshot("ReplicatedStorage", replicated("before")),
            settings_snapshot("ServerStorage", server("old", "Folder")),
        ]
        .into_iter()
        .collect(),
    };
    let merged = ProjectSnapshot {
        entries: [
            settings_snapshot("ReplicatedStorage", replicated("after")),
            settings_snapshot("ServerStorage", server("new", "Model")),
        ]
        .into_iter()
        .collect(),
    };

    let plan = reconciliation_push_plan(&studio, &merged).unwrap();
    assert_eq!(
        plan.changed_paths,
        vec![
            PathBuf::from("src/ReplicatedStorage/__roblox_sync_settings.renium"),
            PathBuf::from("src/ServerStorage/__roblox_sync_settings.renium"),
        ]
    );
    assert_eq!(
        plan.target_settings_ids,
        [
            "ReplicatedStorage/changed-folder",
            "ServerStorage/replacement"
        ]
    );
    assert_eq!(
        plan.previous_class_names
            .get(&("ServerStorage".to_string(), "replacement".to_string()))
            .map(String::as_str),
        Some("Folder")
    );
    assert!(
        !plan
            .target_settings_ids
            .iter()
            .any(|id| id.ends_with("/package-link"))
    );
    assert!(plan.instance_deletes.is_empty());

    let ordered = |ids: [&str; 3]| SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: std::iter::once(root("ReplicatedStorage"))
            .chain(ids.into_iter().map(|id| SettingsBytecodeInstance {
                settings_id: id.to_string(),
                name: id.to_uppercase(),
                class_name: "Folder".to_string(),
                parent_index: Some(0),
                properties: Map::new(),
                attributes: Map::new(),
            }))
            .collect(),
    };
    let mut order_plan = ReconcilePushPlan::default();
    append_settings_push_plan(
        Path::new("src/ReplicatedStorage/__roblox_sync_settings.renium"),
        &ordered(["a", "c", "b"]),
        &ordered(["a", "b", "c"]),
        &mut order_plan,
    )
    .unwrap();
    assert!(order_plan.target_settings_ids.is_empty());
}

#[test]
fn a_store_means_its_own_instance_by_an_id_that_is_made_anew_in_another() {
    let store = |service: &str, holds: bool| {
        let row = reference_merge_instance;
        let mut rows = vec![row("root", service, service, None, None)];
        if holds {
            rows.push(row("2", "Target", "Folder", Some(0), None));
        }
        let target = json!({"_type": "Ref", "settingsId": "2"});
        rows.push(row("3", "Holder", "ObjectValue", Some(0), Some(&target)));
        reference_merge_store(rows)
    };
    let [other, own, made] = ["Lighting", "ReplicatedStorage", "ServerStorage"];
    let path = |service: &str| PathBuf::from(format!("instances/{service}.renium"));
    let project = ProjectSnapshot {
        entries: PathMap::from([
            (path(other), store(other, false)),
            (path(own), store(own, true)),
            (path(made), store(made, true)),
        ]),
    };
    let mut plan = ReconcilePushPlan {
        recreated_settings_ids: HashSet::from(["2".to_string()]),
        recreated_instances: HashMap::from([(made.to_string(), HashSet::from(["2".to_string()]))])
            .into(),
        ..Default::default()
    };
    append_recreated_reference_pushes(&project, &HashMap::new(), &mut plan).unwrap();
    plan.target_settings_ids.sort();
    assert_eq!(plan.target_settings_ids, ["Lighting/3", "ServerStorage/3"]);
}

#[test]
fn what_refers_into_a_service_that_is_replaced_is_sent_again() -> Result<()> {
    let row = reference_merge_instance;
    let [replaced, other] = ["ReplicatedStorage", "ServerStorage"];
    let path = |service: &str| PathBuf::from(format!("instances/{service}.renium"));
    let target = json!({"_type": "Ref", "settingsId": "target",
        "pathSegments": [replaced, "Target"], "pathOrdinals": [1, 1]});
    let made = vec![
        row("root", replaced, replaced, None, None),
        row("target", "Target", "Folder", Some(0), None),
    ];
    let refers = vec![
        row("root", other, other, None, None),
        row("holder", "Holder", "ObjectValue", Some(0), Some(&target)),
        row("beside", "Beside", "ObjectValue", Some(0), None),
    ];
    let files = ProjectSnapshot {
        entries: PathMap::from([
            (path(replaced), reference_merge_store(made.clone())),
            (path(other), reference_merge_store(refers)),
        ]),
    };
    let change = PreparedEditorSettingsChange {
        previous: SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: made[..1].to_vec(),
        },
        current: SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: made,
        },
    };
    let mut prepared = HashMap::from([(path(replaced), change)]);
    for (promoted, sent) in [
        (HashSet::new(), vec![]),
        (
            HashSet::from([replaced.to_string()]),
            vec!["ServerStorage/holder"],
        ),
    ] {
        let mut plan = ReconcilePushPlan::default();
        let sides = (&files, &files);
        replacement::extend_replaced_service_references(
            sides,
            &mut prepared,
            &promoted,
            &mut plan,
        )?;
        assert_eq!(plan.target_settings_ids, sent);
        assert_eq!(plan.replaced_services, promoted);
    }
    Ok(())
}

#[test]
fn incremental_cross_service_recreation_reapplies_target_service_referrers() {
    let root = |service: &str| SettingsBytecodeInstance {
        settings_id: format!("{service}-root"),
        name: service.to_string(),
        class_name: service.to_string(),
        parent_index: None,
        properties: Map::new(),
        attributes: Map::new(),
    };
    let target = SettingsBytecodeInstance {
        settings_id: "target".to_string(),
        name: "Target".to_string(),
        class_name: "Folder".to_string(),
        parent_index: Some(0),
        properties: Map::new(),
        attributes: Map::new(),
    };
    let holder = |service: &str| SettingsBytecodeInstance {
        settings_id: "holder".to_string(),
        name: "Holder".to_string(),
        class_name: "ObjectValue".to_string(),
        parent_index: Some(0),
        properties: Map::from_iter([(
            "Value".to_string(),
            json!({
                "_type": "Ref",
                "settingsId": "target",
                "pathSegments": [service, "Target"],
                "pathOrdinals": [1, 1]
            }),
        )]),
        attributes: Map::new(),
    };
    let replicated_path = PathBuf::from("src/ReplicatedStorage/__roblox_sync_settings.renium");
    let storage_path = PathBuf::from("src/ServerStorage/__roblox_sync_settings.renium");
    let previous_replicated = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![root("ReplicatedStorage"), target.clone()],
    };
    let previous_storage = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![root("ServerStorage"), holder("ReplicatedStorage")],
    };
    let current_replicated = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![root("ReplicatedStorage")],
    };
    let current_storage = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![root("ServerStorage"), holder("ServerStorage"), target],
    };
    let previous = ProjectSnapshot {
        entries: [
            (
                replicated_path.clone(),
                SnapshotEntry::file(encode_settings_bytecode(&previous_replicated).unwrap()),
            ),
            (
                storage_path.clone(),
                SnapshotEntry::file(encode_settings_bytecode(&previous_storage).unwrap()),
            ),
        ]
        .into_iter()
        .collect(),
    };
    let current = ProjectSnapshot {
        entries: [
            (
                replicated_path.clone(),
                SnapshotEntry::file(encode_settings_bytecode(&current_replicated).unwrap()),
            ),
            (
                storage_path.clone(),
                SnapshotEntry::file(encode_settings_bytecode(&current_storage).unwrap()),
            ),
        ]
        .into_iter()
        .collect(),
    };
    let scopes = vec![replicated_path.clone(), storage_path.clone()];
    let prepared = prepare_editor_settings_changes(&previous, &current, &scopes).unwrap();
    let plan = reconciliation_push_plan_for_paths_with_prepared_settings(
        &previous,
        &current,
        &scopes.into_iter().collect(),
        &prepared,
        false,
        false,
    )
    .unwrap();

    assert!(
        plan.target_settings_ids
            .iter()
            .any(|id| id.ends_with("/target"))
    );
    assert!(
        plan.target_settings_ids
            .iter()
            .any(|id| id.ends_with("/holder"))
    );
}

#[test]
fn reconciliation_uses_targeted_deletes_and_blocks_direct_package_link_deletes() {
    targeted_deletes(
        "src/ServerStorage/__roblox_sync_settings.renium",
        &["ServerStorage"],
    );
    targeted_deletes(
        "instances/StarterPlayer/StarterPlayerScripts/Client.renium",
        &["StarterPlayer", "StarterPlayerScripts", "Client"],
    );
}

/// The deletes of a store whose tree stands at `place` in the game.
fn targeted_deletes(store: &str, place: &[&str]) {
    let root = SettingsBytecodeInstance {
        settings_id: "root".to_string(),
        name: place[place.len() - 1].to_string(),
        class_name: place[place.len() - 1].to_string(),
        parent_index: None,
        properties: Map::new(),
        attributes: Map::new(),
    };
    let folder = SettingsBytecodeInstance {
        settings_id: "folder".to_string(),
        name: "Removed".to_string(),
        class_name: "Folder".to_string(),
        parent_index: Some(0),
        properties: Map::new(),
        attributes: Map::new(),
    };
    let snapshot = |instances| ProjectSnapshot {
        entries: [(
            PathBuf::from(store),
            SnapshotEntry::File(
                encode_settings_bytecode(&SettingsBytecode {
                    version: SETTINGS_BINARY_VERSION,
                    instances,
                })
                .unwrap()
                .into(),
            ),
        )]
        .into_iter()
        .collect(),
    };
    let desired = snapshot(vec![root.clone()]);
    let studio = snapshot(vec![root.clone(), folder.clone()]);
    let plan = reconciliation_push_plan(&studio, &desired).unwrap();
    assert!(plan.changed_paths.is_empty());
    assert!(plan.target_settings_ids.is_empty());
    assert_eq!(plan.instance_deletes.len(), 1);
    assert_eq!(plan.instance_deletes[0].instances.len(), 1);
    assert_eq!(plan.instance_deletes[0].service, place[0]);
    assert_eq!(
        plan.instance_deletes[0].instances[0].path_segments,
        [place, &["Removed"]].concat()
    );

    let plan = reconciliation_push_plan(&studio, &ProjectSnapshot::default()).unwrap();
    assert!(plan.changed_paths.is_empty());
    assert!(plan.target_settings_ids.is_empty());
    assert_eq!(plan.instance_deletes.len(), 1);
    assert_eq!(plan.instance_deletes[0].instances.len(), 1);
    assert_eq!(plan.instance_deletes[0].instances[0].settings_id, "folder");

    let mut changes = EditorChangeSet::default();
    changes.instance_changes.push(EditorInstanceChange {
        mode: "upsertInstances".to_string(),
        service: "ReplicatedStorage".to_string(),
        allow_deletes: false,
        instances: Vec::new(),
        preserve_instances: Vec::new(),
    });
    amend_reconciled_changes(&mut changes, plan).unwrap();
    assert_eq!(changes.instance_changes[0].mode, "deleteInstances");
    assert_eq!(changes.instance_changes[1].mode, "upsertInstances");

    let package_link = SettingsBytecodeInstance {
        settings_id: "link".to_string(),
        name: "PackageLink".to_string(),
        class_name: "PackageLink".to_string(),
        parent_index: Some(1),
        properties: Map::new(),
        attributes: Map::new(),
    };
    let studio = snapshot(vec![root.clone(), folder.clone(), package_link]);
    let plan = reconciliation_push_plan(&studio, &desired).unwrap();
    assert_eq!(plan.instance_deletes.len(), 1);
    assert_eq!(plan.instance_deletes[0].instances[0].settings_id, "folder");

    let package_link = SettingsBytecodeInstance {
        settings_id: "link".to_string(),
        name: "PackageLink".to_string(),
        class_name: "PackageLink".to_string(),
        parent_index: Some(1),
        properties: Map::new(),
        attributes: Map::new(),
    };
    let studio = snapshot(vec![root.clone(), folder.clone(), package_link]);
    let desired = snapshot(vec![root, folder]);
    assert!(reconciliation_push_plan(&studio, &desired).is_err());
}

mod twins_repro;

mod twins_picked;

mod twins_review;

mod twins_subsets;

mod settled_references;

mod held_baseline;

mod merge_rules;

mod conflict_records;

mod held_back_rows;
mod live_store_edits;

mod new_rows_in_store;

mod first_pairing_rows;

#[test]
fn a_file_identity_reused_for_another_class_is_a_new_instance_not_a_replacement() {
    let instance =
        |id: &str, name: &str, class_name: &str, parent: Option<usize>| SettingsBytecodeInstance {
            settings_id: id.to_string(),
            name: name.to_string(),
            class_name: class_name.to_string(),
            parent_index: parent,
            properties: Map::new(),
            attributes: Map::new(),
        };
    let settings_path = PathBuf::from("src/Workspace/__roblox_sync_settings.renium");
    let snapshot = |document: &SettingsBytecode| ProjectSnapshot {
        entries: [(
            settings_path.clone(),
            SnapshotEntry::file(encode_settings_bytecode(document).unwrap()),
        )]
        .into_iter()
        .collect(),
    };
    // The baseline and Studio agree: a Model holding a Part and a light.
    let baseline = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![
            instance("ws", "Workspace", "Workspace", None),
            instance("garage", "Garage", "Folder", Some(0)),
            instance("a", "Model", "Model", Some(1)),
            instance("b", "Part", "Part", Some(2)),
            instance("c", "Light", "PointLight", Some(3)),
        ],
    };
    // The files replaced the subtree with a revised copy; its new instances
    // were numbered from the store's size and so reuse the old identities for
    // other classes.
    let revised = |id: &str, name: &str, class_name: &str, parent: Option<usize>| {
        let mut revised = instance(id, name, class_name, parent);
        revised.attributes = Map::from_iter([("Revision".to_string(), json!(2))]);
        revised
    };
    let editor = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![
            instance("ws", "Workspace", "Workspace", None),
            instance("garage", "Garage", "Folder", Some(0)),
            revised("c", "Model", "Model", Some(1)),
            revised("a", "Part", "Part", Some(2)),
            revised("b", "Light", "PointLight", Some(3)),
        ],
    };
    let mut released = editor.clone();
    release_reassigned_editor_ids(&baseline, &mut released, &baseline, &HashSet::new());
    let released_ids = released
        .instances
        .iter()
        .map(|instance| instance.settings_id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(&released_ids[..2], &["ws", "garage"]);
    assert!(
        released_ids[2..]
            .iter()
            .all(|id| !["a", "b", "c"].contains(id)),
        "{released_ids:?}"
    );
    assert_eq!(released_ids.iter().collect::<HashSet<_>>().len(), 5);

    let base = snapshot(&baseline);
    let (merged, conflicts, changes) = merge_snapshots_with_changes(
        Some(&base),
        &snapshot(&editor),
        &base,
        ConflictPreference::None,
        None,
    )
    .unwrap();
    assert!(conflicts.is_empty(), "{conflicts:?}");
    assert_eq!(changes.studio, HashSet::from([settings_path.clone()]));
    let merged_doc = settings_document(merged.entries.get(&settings_path)).unwrap();
    let classes = merged_doc
        .instances
        .iter()
        .map(|instance| (instance.name.as_str(), instance.class_name.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(
        classes,
        vec![
            ("Workspace", "Workspace"),
            ("Garage", "Folder"),
            ("Model", "Model"),
            ("Part", "Part"),
            ("Light", "PointLight"),
        ]
    );
    // Studio keeps every instance in place; nothing is replaced by a stranger.
    let prepared = HashMap::from([(
        settings_path.clone(),
        PreparedEditorSettingsChange {
            previous: changes.aligned_studio[&settings_path].clone(),
            current: merged_doc,
        },
    )]);
    let plan = reconciliation_push_plan_for_paths_with_prepared_settings(
        &base,
        &merged,
        &changes.studio,
        &prepared,
        false,
        false,
    )
    .unwrap();
    assert!(
        plan.previous_class_names.is_empty(),
        "{:?}",
        plan.previous_class_names
    );
    assert!(
        plan.recreated_settings_ids.is_empty(),
        "{:?}",
        plan.recreated_settings_ids
    );
    assert_eq!(plan.target_settings_ids.len(), 3);
    assert_eq!(plan.in_place_instances.len(), 3);
}

/// Told by the last sync, or without one by the UniqueIds both copies hold.
#[test]
fn a_class_changed_in_the_files_among_namesakes_changes_in_place() {
    let store = PathBuf::from("instances/Workspace.renium");
    for last_sync in [true, false] {
        let mut document = twin_document();
        twin_add(&mut document, 0, "Car", "Model", json!({}));
        for size in 1..=40 {
            let mut held = json!({ "Size": { "_type": "Vector3", "x": size, "y": 1, "z": 1 } });
            if !last_sync {
                let id = format!("{size:032x}");
                held["UniqueId"] = json!({ "_type": "UniqueId", "value": id });
            }
            let color = twin_add(&mut document, 1, "Color", "MeshPart", held);
            twin_add(&mut document, color, "Mesh", "Folder", json!({}));
        }
        // Every Studio session numbers its instances anew.
        let [synced, studio] = [0, 3].map(|session| {
            if session > 0 {
                let mesh_alone = ("DoubleSided".to_string(), json!(true));
                document.instances[8].properties.extend([mesh_alone]);
            }
            for (index, instance) in document.instances.iter_mut().enumerate() {
                instance.settings_id = format!("debug:0_{}", index + session);
            }
            workspace_store_snapshot(document.clone())
        });
        let mut document = settings_document(synced.entries.get(&store)).unwrap();
        let mut ids = HashSet::new();
        for (index, instance) in document.instances.iter_mut().enumerate().skip(2) {
            match index % 6 {
                2 => {
                    instance.class_name = "Part".to_string();
                    ids.insert(("Workspace".to_string(), instance.settings_id.clone()));
                }
                4 => _ = (instance.properties).insert("Transparency".to_string(), json!(0.25)),
                _ => {}
            }
        }
        let files = workspace_store_snapshot(document);
        let mut prepared = HashMap::new();
        let differing = if last_sync {
            let preference = ConflictPreference::None;
            let (merged, conflicts, changes) =
                merge_snapshots_with_changes(Some(&synced), &files, &studio, preference, None)
                    .unwrap();
            assert!(conflicts.is_empty(), "{conflicts:?}");
            assert!(merged.entries.get(&store) == files.entries.get(&store));
            let previous = changes.aligned_studio[&store].clone();
            let current = settings_document(merged.entries.get(&store)).unwrap();
            let change = PreparedEditorSettingsChange { previous, current };
            prepared.insert(store.clone(), change);
            changes.studio
        } else {
            let found = Some(&mut prepared);
            super::replacement::snapshot_differences_prepared(&files, &studio, found, true).unwrap()
        };
        let plan = reconciliation_push_plan_for_paths_with_prepared_settings(
            &studio, &files, &differing, &prepared, false, false,
        )
        .unwrap();
        assert!(plan.instance_deletes.is_empty());
        let changed = plan.previous_class_names.into_keys();
        assert_eq!(changed.collect::<HashSet<_>>(), ids);
        assert_eq!(plan.target_settings_ids.len(), 27);
    }
}

#[test]
fn a_script_made_a_folder_in_the_files_gets_no_guid_of_the_script() {
    let mut synced = twin_document();
    let guid = |value: &str| json!({ "ScriptGuid": value });
    let row = twin_add(&mut synced, 0, "Main", "Script", guid("{a}"));
    let [mut files, mut studio] = [synced.clone(), synced.clone()];
    studio.instances[row].properties = guid("{b}").as_object().unwrap().clone();
    files.instances[row].class_name = "Folder".to_string();
    files.instances[row].properties.clear();
    super::pairing::align_transient_script_guids(&mut synced, &mut files, &mut studio);
    assert!(files.instances[row].properties.is_empty());
    assert_eq!(json!(synced.instances[row].properties), guid("{b}"));
    assert_eq!(json!(studio.instances[row].properties), guid("{b}"));
}

#[test]
fn a_store_missing_from_the_files_is_a_conflict_not_a_deletion() {
    let store = PathBuf::from("instances/Workspace.renium");
    let mut document = twin_document();
    twin_add(&mut document, 0, "Thing", "Folder", json!({}));
    let studio = workspace_store_snapshot(document);
    let baseline = studio.clone();
    let editor = ProjectSnapshot::default();
    for preference in [ConflictPreference::None, ConflictPreference::Editor] {
        let (merged, conflicts) =
            merge_snapshots(Some(&baseline), &editor, &studio, preference).unwrap();
        assert_eq!(conflicts.len(), 1, "{conflicts:?}");
        assert!(
            conflicts[0]
                .detail
                .contains("instances/Workspace.renium is missing")
                && conflicts[0].detail.contains("`rbx pl -s Workspace`")
                && conflicts[0]
                    .detail
                    .contains("`rbx ps instances/Workspace.renium -u`"),
            "{}",
            conflicts[0]
        );
        assert!(merged.entries.get(&store) == studio.entries.get(&store));
    }
    let (merged, conflicts) = merge_snapshots(
        Some(&baseline),
        &editor,
        &studio,
        ConflictPreference::Studio,
    )
    .unwrap();
    assert!(conflicts.is_empty(), "{conflicts:?}");
    assert!(merged.entries.get(&store) == studio.entries.get(&store));
    let (merged, conflicts) =
        merge_snapshots(None, &editor, &studio, ConflictPreference::None).unwrap();
    assert!(
        conflicts.is_empty(),
        "a first pairing writes the store: {conflicts:?}"
    );
    assert!(merged.entries.get(&store) == studio.entries.get(&store));
}

/// The scripts beside a lost store go by the form of file that Studio has,
/// whichever theirs is by now.
#[test]
fn scripts_beside_a_lost_store_merge_in_either_form_of_their_file() -> Result<()> {
    let root = crate::tests::support::project_dir("lost-store-forms");
    let _cleanup = OnDrop::new(|| _ = fs::remove_dir_all(&root));
    let project = root.join("renium.project.jsonc");
    let _selection = crate::app::context::select_automation_for_thread(None, project, None);
    let held_beside = Path::new("src/ReplicatedStorage/__roblox_sync_settings.renium");
    let mut synced = scripts_snapshot(
        &[
            ("main", "Main", "ModuleScript"),
            ("below", "Below", "ModuleScript"),
        ],
        &[("Main/init.luau", "two"), ("Main/Below.luau", "three")],
    );
    let mut document = settings_document(synced.entries.remove(held_beside).as_ref())?;
    document.instances[2].parent_index = Some(1);
    let bytes = encode_settings_bytecode(&document)?;
    let store = "instances/ReplicatedStorage.renium".into();
    (synced.entries).insert(store, SnapshotEntry::file(bytes));
    type Files<'a> = &'a [(&'a str, &'a str)];
    let cases: [(Files, Files); 5] = [
        (&[("Main.luau", "two")], &[]),
        (&[("Main.luau", "one")], &[("Main/init.luau", "one")]),
        (&[("Main/init.luau", "one")], &[("Main/init.luau", "one")]),
        (
            &[("Main.luau", "two"), ("New/init.luau", "new")],
            &[("New.luau", "new")],
        ),
        (
            &[
                ("Main.luau", "two"),
                ("New.luau", "new"),
                ("New/In.luau", "in"),
            ],
            &[("New/In.luau", "in"), ("New/init.luau", "new")],
        ),
    ];
    for (files, sent) in cases {
        let mut files = scripts_snapshot(&[], files);
        files.entries.remove(held_beside);
        let (merged, conflicts, mut changes) = merge_snapshots_with_changes(
            Some(&synced),
            &files,
            &synced,
            ConflictPreference::Studio,
            None,
        )?;
        assert!(conflicts.is_empty(), "{conflicts:?}");
        let mut wanted = synced.clone();
        for (name, text) in sent {
            let path = PathBuf::from("src/ReplicatedStorage").join(name);
            wanted
                .entries
                .insert(path.clone(), SnapshotEntry::file(text.as_bytes().to_vec()));
            assert!(changes.studio.remove(&path), "{name}");
        }
        assert!(changes.studio.is_empty(), "{:?}", changes.studio);
        for path in files.entries.keys().chain(wanted.entries.keys()) {
            let [here, there] = [&files, &wanted].map(|side| side.entries.get(path));
            assert!(merged.entries.get(path) == there, "{}", path.display());
            assert_eq!(
                changes.editor.contains(path),
                here != there,
                "{}",
                path.display()
            );
        }
    }
    Ok(())
}

/// At a commit from before Renium no store is left, and the files alone say
/// which scripts there are.
#[test]
fn a_script_gone_with_every_store_of_a_rojo_project_is_removed() -> Result<()> {
    let root = crate::tests::support::temp_dir("before-renium");
    let _cleanup = OnDrop::new(|| _ = fs::remove_dir_all(&root));
    let project = root.join("renium.project.jsonc");
    fs::create_dir_all(root.join("src/ReplicatedStorage"))?;
    let held_beside = Path::new("src/ReplicatedStorage/__roblox_sync_settings.renium");
    let store = PathBuf::from("instances/ReplicatedStorage.renium");
    let mut synced = scripts_snapshot(
        &[
            ("main", "Main", "ModuleScript"),
            ("new", "New", "ModuleScript"),
        ],
        &[("Main.luau", "one"), ("New.luau", "two")],
    );
    let held = synced.entries.remove(held_beside).unwrap();
    synced.entries.insert(store.clone(), held);
    let mut files = scripts_snapshot(&[], &[("Main.luau", "one")]);
    files.entries.remove(held_beside);
    let tree = r#""tree":{"ReplicatedStorage":{"$path":"src/ReplicatedStorage"}}"#;
    fs::write(
        root.join("default.project.json"),
        format!(r#"{{"name":"g",{tree}}}"#),
    )?;
    for (text, stays) in [
        (r#"{"schemaVersion":1}"#, true),
        (
            r#"{"schemaVersion":1,"rojoProject":"default.project.json"}"#,
            false,
        ),
    ] {
        fs::write(&project, text)?;
        let _selection =
            crate::app::context::select_automation_for_thread(None, project.clone(), None);
        let (merged, conflicts, _) = merge_snapshots_with_changes(
            Some(&synced),
            &files,
            &synced,
            ConflictPreference::None,
            None,
        )?;
        // Without Rojo the missing store is told of.
        assert_eq!(conflicts.is_empty(), !stays, "{conflicts:?}");
        let rows = settings_document(merged.entries.get(&store))?.instances;
        let has = |id: &str| rows.iter().any(|row| row.settings_id == id);
        assert!(has("main"));
        assert_eq!(has("new"), stays, "{text}");
        let new = Path::new("src/ReplicatedStorage/New.luau");
        assert_eq!(merged.entries.contains_key(new), stays, "{text}");
        // A start leaves such files without stores, and the last sync keeps them.
        for (last, had_stores) in [(&synced, true), (&files, false)] {
            let last = StoredSnapshot::write(&root, "pair", last)?;
            let left_out =
                super::lost_stores::stores_left_out(&files, Some(&last), (&root, "pair"))?;
            assert_eq!(left_out.is_some(), had_stores && !stays, "{text}");
            if let Some(left_out) = left_out {
                assert_eq!(left_out.entries.keys().collect::<Vec<_>>(), [&store]);
                let rows = settings_document(left_out.entries.get(&store))?.instances;
                assert!(!rows.iter().any(|row| row.settings_id == "new"));
            }
        }
    }
    Ok(())
}

/// Studio gives a script with children the file `Main/init.luau`, whichever form
/// the files have; one the files have in neither form has to be gone.
#[test]
fn a_pushed_script_is_verified_in_the_form_studio_gives_its_file() -> Result<()> {
    let [single, init] = ["Main.luau", "Main/init.luau"];
    let side = |files: &[(&str, &str)]| scripts_snapshot(&[], files);
    let before = side(&[(init, "text")]);
    let paths = [single, init].map(|name| PathBuf::from("src/ReplicatedStorage").join(name));
    let cases = [
        (vec![(single, "text")], vec![(init, "text")], None),
        (vec![(single, "new")], vec![(init, "text")], Some(0)),
        (vec![(single, "text")], vec![], Some(0)),
        (vec![], vec![(init, "text")], Some(1)),
        (vec![], vec![], None),
    ];
    for (files, studio, refused) in cases {
        let (mismatches, _) = snapshot_intended_delta_mismatches(
            &before,
            &side(&files),
            &side(&studio),
            &paths.iter().cloned().collect(),
            &mut HashMap::new(),
        )?;
        let refused = refused.map(|form: usize| paths[form].clone());
        assert_eq!(mismatches, Vec::from_iter(refused), "{files:?} {studio:?}");
    }
    Ok(())
}

#[test]
fn the_worker_refuses_a_vanished_store_and_names_an_undecodable_one() {
    let store = PathBuf::from("instances/Workspace.renium");
    let mut document = twin_document();
    twin_add(&mut document, 0, "Thing", "Folder", json!({}));
    let previous = workspace_store_snapshot(document);
    let scopes = [store.clone()];
    let message =
        match prepare_editor_settings_changes(&previous, &ProjectSnapshot::default(), &scopes) {
            Ok(_) => panic!("a vanished store was accepted"),
            Err(error) => format!("{error:#}"),
        };
    assert!(
        message.contains("instances/Workspace.renium is missing")
            && message.contains("`rbx pl -s Workspace`"),
        "{message}"
    );
    let garbage = file_snapshot(&[("instances/Workspace.renium", b"not a store")]);
    let message = match prepare_editor_settings_changes(&previous, &garbage, &scopes) {
        Ok(_) => panic!("an undecodable store was accepted"),
        Err(error) => format!("{error:#}"),
    };
    assert!(
        message.contains("Could not read the store instances/Workspace.renium")
            && message.contains("Invalid settings bytecode magic"),
        "{message}"
    );
}

/// One service with these `(identity, name, class)` instances under its
/// root, and these script files.
fn scripts_snapshot(instances: &[(&str, &str, &str)], files: &[(&str, &str)]) -> ProjectSnapshot {
    service_snapshot("ReplicatedStorage", instances, files)
}

fn service_snapshot(
    service: &str,
    instances: &[(&str, &str, &str)],
    files: &[(&str, &str)],
) -> ProjectSnapshot {
    let mut document = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![SettingsBytecodeInstance::new(
            "root".into(),
            service.into(),
            service.into(),
            None,
        )],
    };
    for (id, name, class) in instances {
        document.instances.push(SettingsBytecodeInstance::new(
            (*id).into(),
            (*name).into(),
            (*class).into(),
            Some(0),
        ));
    }
    let mut snapshot = ProjectSnapshot::default();
    let folder = Path::new("src").join(service);
    snapshot.entries.insert(
        folder.join("__roblox_sync_settings.renium"),
        SnapshotEntry::file(encode_settings_bytecode(&document).unwrap()),
    );
    for (name, source) in files {
        snapshot.entries.insert(
            folder.join(name),
            SnapshotEntry::file(source.as_bytes().to_vec()),
        );
    }
    snapshot
}

fn script_text(snapshot: &ProjectSnapshot, name: &str) -> Option<String> {
    match snapshot
        .entries
        .get(PathBuf::from("src/ReplicatedStorage").join(name))
    {
        Some(SnapshotEntry::File(bytes)) => Some(String::from_utf8_lossy(bytes).into_owned()),
        _ => None,
    }
}

/// The stores of older projects count their ids each for itself, and the last
/// sync may lack one of them.
#[test]
fn a_folder_is_no_script_of_another_store_with_its_id() -> Result<()> {
    let main = ("1", "Main", "Script");
    let text = ("Main.server.luau", "print()");
    let shared = ("1", "Shared", "Folder");
    let synced = service_snapshot("ServerScriptService", &[main], &[text]);
    let scripts = [main, ("new", "Live", "Script")];
    let texts = [text, ("Live.server.luau", "")];
    let mut files = service_snapshot("ServerScriptService", &scripts, &texts);
    (files.entries).extend(scripts_snapshot(&[shared], &[]).entries);
    let shop = [shared, ("2", "Shop", "ModuleScript")];
    let mut studio = synced.clone();
    (studio.entries).extend(scripts_snapshot(&shop, &[("Shop.luau", "return 1")]).entries);
    let (merged, conflicts) =
        merge_snapshots(Some(&synced), &files, &studio, ConflictPreference::None)?;
    assert!(conflicts.is_empty(), "{conflicts:?}");
    let store = Path::new("src/ReplicatedStorage/__roblox_sync_settings.renium");
    let held = settings_document(merged.entries.get(store))?;
    let held = held
        .instances
        .iter()
        .map(|row| (&*row.name, &*row.class_name));
    let wanted = [("Shared", "Folder"), ("Shop", "ModuleScript")];
    assert_eq!(held.skip(1).collect::<Vec<_>>(), wanted);
    Ok(())
}

/// The store of a Rojo project that maps folders keeps the row of a script
/// whose file was deleted.
#[test]
fn a_script_both_sides_removed_goes_where_its_row_is_left() {
    let row = [("a", "A", "ModuleScript")];
    let baseline = scripts_snapshot(&row, &[("A.luau", "return 1")]);
    let (editor, studio) = (scripts_snapshot(&row, &[]), scripts_snapshot(&[], &[]));
    for preference in [ConflictPreference::None, ConflictPreference::Editor] {
        let (merged, conflicts) =
            merge_snapshots(Some(&baseline), &editor, &studio, preference).unwrap();
        assert!(conflicts.is_empty(), "{conflicts:?}");
        assert!(merged.entries == studio.entries);
    }
}

#[test]
fn what_studio_changed_of_a_script_the_files_removed_is_a_conflict_where_its_row_is_left() {
    let row = [("a", "A", "ModuleScript")];
    let store = Path::new("src/ReplicatedStorage/__roblox_sync_settings.renium");
    let baseline = scripts_snapshot(&row, &[("A.luau", "return 1")]);
    let editor = scripts_snapshot(&row, &[]);
    let renamed = scripts_snapshot(&[("a", "B", "ModuleScript")], &[("B.luau", "return 1")]);
    let mut marked = baseline.clone();
    let mut document = settings_document(marked.entries.get(store)).unwrap();
    (document.instances[1].attributes).insert("Mark".into(), json!(1));
    let held = SnapshotEntry::file(encode_settings_bytecode(&document).unwrap());
    marked.entries.insert(store.into(), held);
    for studio in [renamed, marked] {
        let merge =
            |preference| merge_snapshots(Some(&baseline), &editor, &studio, preference).unwrap();
        assert_eq!(merge(ConflictPreference::None).1.len(), 1);
        for (preference, wanted) in [
            (ConflictPreference::Editor, &scripts_snapshot(&[], &[])),
            (ConflictPreference::Studio, &studio),
        ] {
            let (merged, _) = merge(preference);
            assert!(merged.entries.keys().eq(wanted.entries.keys()));
            let [is, should_be] =
                [&merged, wanted].map(|side| settings_document(side.entries.get(store)).unwrap());
            assert!(settings_documents_equivalent(&is, &should_be));
        }
    }
}

#[test]
fn a_folder_left_for_a_deleted_script_keeps_its_attribute() {
    let store = PathBuf::from("src/ReplicatedStorage/__roblox_sync_settings.renium");
    let baseline = scripts_snapshot(&[("a", "A", "ModuleScript")], &[("A.luau", "return 1")]);
    let mut editor = scripts_snapshot(&[("a", "A", "Folder")], &[]);
    let mut document = settings_document(editor.entries.get(&store)).unwrap();
    (document.instances[1].attributes).insert("Mine".into(), json!(1));
    let written = SnapshotEntry::file(encode_settings_bytecode(&document).unwrap());
    editor.entries.insert(store.clone(), written);
    let (merged, conflicts) = merge_snapshots(
        Some(&baseline),
        &editor,
        &baseline,
        ConflictPreference::None,
    )
    .unwrap();
    assert!(conflicts.is_empty(), "{conflicts:?}");
    let merged = settings_document(merged.entries.get(&store)).unwrap();
    assert_eq!(merged.instances[1].class_name, "Folder");
    assert_eq!(
        merged.instances[1].attributes,
        document.instances[1].attributes
    );
}

#[test]
fn both_sides_editing_a_script_one_side_renamed_is_a_conflict_at_the_files_path() {
    let baseline = scripts_snapshot(
        &[("a", "A", "ModuleScript")],
        &[("A.luau", "return 'base'")],
    );
    let editor = scripts_snapshot(
        &[("a", "A", "ModuleScript")],
        &[("A.luau", "return 'edit'")],
    );
    let studio = scripts_snapshot(
        &[("a", "B", "ModuleScript")],
        &[("B.luau", "return 'studio'")],
    );
    let (_, conflicts) =
        merge_snapshots(Some(&baseline), &editor, &studio, ConflictPreference::None).unwrap();
    assert_eq!(
        conflicts
            .iter()
            .map(|conflict| conflict.detail.as_str())
            .collect::<Vec<_>>(),
        ["src/ReplicatedStorage/A.luau changed on both sides"]
    );
    for (preference, text) in [
        (ConflictPreference::Editor, "return 'edit'"),
        (ConflictPreference::Studio, "return 'studio'"),
    ] {
        let (merged, conflicts) =
            merge_snapshots(Some(&baseline), &editor, &studio, preference).unwrap();
        assert!(conflicts.is_empty(), "{conflicts:?}");
        assert_eq!(script_text(&merged, "B.luau").as_deref(), Some(text));
        assert_eq!(script_text(&merged, "A.luau"), None);
    }

    // Where Studio only renamed it, the preference had nothing to settle.
    let studio = scripts_snapshot(
        &[("a", "B", "ModuleScript")],
        &[("B.luau", "return 'base'")],
    );
    let (merged, conflicts, changes) = merge_snapshots_with_changes(
        Some(&baseline),
        &editor,
        &studio,
        ConflictPreference::Editor,
        None,
    )
    .unwrap();
    assert!(conflicts.is_empty(), "{conflicts:?}");
    assert_eq!(changes.preferred, None);
    let text = script_text(&merged, "B.luau");
    assert_eq!(text.as_deref(), Some("return 'edit'"));

    // Studio can hold the text where a script goes or comes already, as that
    // of a copy or of the one that left: it goes to the script all the same.
    let script = |id, name| (id, name, "ModuleScript");
    let moved = [("A.luau", "return 'base'"), ("B.luau", "return 'base'")];
    let copied = [("B.luau", "return 'edit'"), ("B_2.luau", "return 'edit'")];
    let was = [("A.luau", "return 'base'"), ("B.luau", "return 'edit'")];
    let (a, b) = (script("a", "A"), script("a", "B"));
    let copy = script("copy", "B");
    for (now, files, studio, text) in [
        (&[b, copy][..], copied, (&[a, copy][..], &was[..]), "B.luau"),
        (&[b, script("new", "A")], moved, (&[a], &was[..1]), "A.luau"),
        (&[b], moved, (&[a], &was[..1]), "A.luau"),
    ] {
        let files = scripts_snapshot(now, &files);
        let studio = scripts_snapshot(studio.0, studio.1);
        let mut prepared = HashMap::new();
        let found = Some(&mut prepared);
        let differing =
            super::replacement::snapshot_differences_prepared(&files, &studio, found, true)
                .unwrap();
        let plan = reconciliation_push_plan_for_paths_with_prepared_settings(
            &studio, &files, &differing, &prepared, false, false,
        )
        .unwrap();
        let text = Path::new("src/ReplicatedStorage").join(text);
        assert!(
            plan.changed_paths.contains(&text),
            "{now:?} {:?}",
            plan.changed_paths
        );
    }
}

#[test]
fn a_script_kept_against_its_removal_does_not_take_the_text_of_the_one_that_reused_its_identity() {
    let baseline = scripts_snapshot(
        &[("editor:9", "Old", "ModuleScript")],
        &[("Old.luau", "return 'old'")],
    );
    let editor = scripts_snapshot(
        &[("editor:9", "New", "Script")],
        &[("New.server.luau", "print('new')")],
    );
    let mut studio = scripts_snapshot(
        &[("editor:9", "Old", "ModuleScript")],
        &[("Old.luau", "return 'old'")],
    );
    let store = PathBuf::from("src/ReplicatedStorage/__roblox_sync_settings.renium");
    let mut document = settings_document(studio.entries.get(&store)).unwrap();
    document.instances[1]
        .attributes
        .insert("Mark".into(), json!(1));
    studio.entries.insert(
        store,
        SnapshotEntry::file(encode_settings_bytecode(&document).unwrap()),
    );
    let (merged, conflicts) = merge_snapshots(
        Some(&baseline),
        &editor,
        &studio,
        ConflictPreference::Studio,
    )
    .unwrap();
    assert!(conflicts.is_empty(), "{conflicts:?}");
    assert_eq!(
        script_text(&merged, "Old.luau").as_deref(),
        Some("return 'old'")
    );
    assert_eq!(
        script_text(&merged, "New.server.luau").as_deref(),
        Some("print('new')")
    );
}

/// The store of a converted project names a script as before until a pull
/// writes it, while its file has the new name already.
#[test]
fn a_new_script_where_a_renamed_one_stood_keeps_its_file() {
    let module = "ModuleScript";
    let moved = ("Moved.luau", "return 'moved'");
    let new = ("Old.luau", "return 'new'");
    let baseline = scripts_snapshot(&[("a", "Old", module)], &[moved]);
    let studio = scripts_snapshot(&[("a", "Moved", module), ("b", "B", "Folder")], &[moved]);
    for name in ["Moved", "Old"] {
        let rows = [("a", name, module), ("c", "C", "Folder")];
        let files = scripts_snapshot(&rows, &[moved, new]);
        let (merged, conflicts) =
            merge_snapshots(Some(&baseline), &files, &studio, ConflictPreference::None).unwrap();
        assert!(conflicts.is_empty(), "{name}: {conflicts:?}");
        for (file, text) in [moved, new] {
            assert_eq!(script_text(&merged, file).as_deref(), Some(text), "{name}");
        }
    }
}

/// A `ReplicatedStorage` whose rows name the row above them, with its files and
/// the folders above these.
fn nested_snapshot(rows: &[(&str, &str, &str, usize)], files: &[(&str, &[u8])]) -> ProjectSnapshot {
    let flat = (rows.iter())
        .map(|(id, name, class, _)| (*id, *name, *class))
        .collect::<Vec<_>>();
    let mut snapshot = scripts_snapshot(&flat, &[]);
    let folder = Path::new("src/ReplicatedStorage");
    let store = folder.join("__roblox_sync_settings.renium");
    let mut document = settings_document(snapshot.entries.get(&store)).unwrap();
    for (row, (.., above)) in document.instances[1..].iter_mut().zip(rows) {
        row.parent_index = Some(*above);
    }
    let held = SnapshotEntry::file(encode_settings_bytecode(&document).unwrap());
    snapshot.entries.insert(store, held);
    for (name, text) in files {
        let file = folder.join(name);
        for above in file.ancestors().skip(1).take_while(|at| *at != folder) {
            (snapshot.entries).insert(above.into(), SnapshotEntry::Directory);
        }
        snapshot
            .entries
            .insert(file, SnapshotEntry::file(text.to_vec()));
    }
    snapshot
}

fn names_below<'a>(paths: impl Iterator<Item = &'a PathBuf>) -> Vec<String> {
    let mut names = paths
        .filter(|path| !crate::snapshot::export::is_store_path(path))
        .filter_map(|path| path.strip_prefix("src/ReplicatedStorage").ok())
        .map(conflict_path)
        .collect::<Vec<_>>();
    names.sort_unstable();
    names
}

#[test]
fn a_script_below_folders_that_each_side_renamed_one_of_stands_below_both_new_names() {
    let side = |outer, inner, text: &[u8]| {
        let rows = [
            ("outer", outer, "Folder", 0),
            ("inner", inner, "Folder", 1),
            ("a", "A", "ModuleScript", 2),
        ];
        nested_snapshot(&rows, &[(&format!("{outer}/{inner}/A.luau"), text)])
    };
    let baseline = side("Old", "In", b"return 1");
    let editor = side("New", "In", b"return 2");
    let studio = side("Old", "Inner", b"return 1");
    let (merged, conflicts, changes) = merge_snapshots_with_changes(
        Some(&baseline),
        &editor,
        &studio,
        ConflictPreference::None,
        None,
    )
    .unwrap();
    assert!(conflicts.is_empty(), "{conflicts:?}");
    let text = script_text(&merged, "New/Inner/A.luau");
    assert_eq!(text.as_deref(), Some("return 2"));
    let whole = ["New", "New/Inner", "New/Inner/A.luau"];
    assert_eq!(names_below(merged.entries.keys()), whole);
    let of_files = ["New/In", "New/In/A.luau", "New/Inner", "New/Inner/A.luau"];
    assert_eq!(names_below(changes.editor.iter()), of_files);
    let of_studio = ["Old", "Old/Inner", "Old/Inner/A.luau"];
    assert_eq!(
        names_below(changes.studio.iter()),
        [&whole[..], &of_studio].concat()
    );
}

#[test]
fn a_folder_kept_for_the_script_studio_edited_is_no_change_for_studio() {
    let rows = [
        ("folder", "Folder", "Folder", 0),
        ("a", "A", "ModuleScript", 1),
    ];
    let side = |text: &[u8]| nested_snapshot(&rows, &[("Folder/A.luau", text)]);
    let (baseline, studio) = (side(b"return 1"), side(b"return 2"));
    let (merged, conflicts, changes) = merge_snapshots_with_changes(
        Some(&baseline),
        &nested_snapshot(&[], &[]),
        &studio,
        ConflictPreference::Studio,
        None,
    )
    .unwrap();
    assert!(conflicts.is_empty(), "{conflicts:?}");
    let kept = ["Folder", "Folder/A.luau"];
    assert_eq!(names_below(merged.entries.keys()), kept);
    assert_eq!(names_below(changes.editor.iter()), kept);
    assert_eq!(names_below(changes.studio.iter()), [""; 0]);
}

/// Both files still stand, so nothing but the stores tells it.
#[test]
fn two_scripts_both_sides_gave_each_others_names_take_the_edits_of_both_along() {
    let text = |name: &str, first: &str, last: &str| {
        format!("-- {name}{first}\nlocal a\nlocal b\nlocal c\nreturn 1{last}\n")
    };
    let side = |names: [&str; 2], first: &str, last: &str| {
        let rows = [
            ("a", names[0], "ModuleScript"),
            ("b", names[1], "ModuleScript"),
        ];
        let files = names.map(|name| format!("{name}.luau"));
        let texts = ["a", "b"].map(|name| text(name, first, last));
        scripts_snapshot(&rows, &[(&files[0], &texts[0]), (&files[1], &texts[1])])
    };
    let baseline = side(["A", "B"], "", "");
    let editor = side(["B", "A"], " files", "");
    let studio = side(["B", "A"], "", " + 1");
    let (merged, conflicts) =
        merge_snapshots(Some(&baseline), &editor, &studio, ConflictPreference::None).unwrap();
    assert!(conflicts.is_empty(), "{conflicts:?}");
    for (file, name) in [("B.luau", "a"), ("A.luau", "b")] {
        let wanted = text(name, " files", " + 1");
        assert_eq!(script_text(&merged, file), Some(wanted), "{file}");
    }
}

#[test]
fn a_script_studio_only_renamed_takes_the_edit_of_a_file_that_is_no_unicode_along() {
    let side = |name, text: &[u8]| {
        let rows = [("a", name, "ModuleScript", 0)];
        nested_snapshot(&rows, &[(&format!("{name}.luau"), text)])
    };
    let baseline = side("Old", b"return '\xe9'");
    let edited = b"return '\xe9\xe9'";
    let (editor, studio) = (side("Old", edited), side("New", b"return '\xe9'"));
    let (merged, conflicts) =
        merge_snapshots(Some(&baseline), &editor, &studio, ConflictPreference::None).unwrap();
    assert!(conflicts.is_empty(), "{conflicts:?}");
    assert_eq!(names_below(merged.entries.keys()), ["New.luau"]);
    let file = merged
        .entries
        .get(Path::new("src/ReplicatedStorage/New.luau"));
    assert!(file == Some(&SnapshotEntry::file(edited.to_vec())));
}

/// The files of a project with mounted folders are not brought into the form
/// their scripts take.
#[test]
fn a_script_without_children_stays_in_the_folder_both_sides_have() {
    let file = "Alone/init.luau";
    let store = Path::new("src/ReplicatedStorage/__roblox_sync_settings.renium");
    let rows = [("a", "Alone", "ModuleScript")];
    let studio = scripts_snapshot(&rows, &[(file, "return 1")]);
    let mut last = scripts_snapshot(&[], &[(file, "return 1")]);
    let mut files = scripts_snapshot(&[], &[(file, "return 2")]);
    for has_store in [true, false] {
        if !has_store {
            last.entries.remove(store);
            files.entries.remove(store);
        }
        let (merged, conflicts) =
            merge_snapshots(Some(&last), &files, &studio, ConflictPreference::None).unwrap();
        assert!(conflicts.is_empty(), "{has_store}: {conflicts:?}");
        let texts = [file, "Alone.luau"].map(|file| script_text(&merged, file));
        assert_eq!(texts, [Some("return 2".into()), None], "{has_store}");
    }
}

/// Each side moved an instance into a script, and the decisions take both out
/// of it again.
#[test]
fn a_script_that_loses_what_both_sides_put_into_it_has_its_plain_file() {
    let side = |file: &str, one: usize, other: usize| {
        let rows = [
            ("a", "A", "ModuleScript"),
            ("there", "There", "Folder"),
            ("one", "One", "Folder"),
            ("other", "Other", "Folder"),
        ];
        let mut side = scripts_snapshot(&rows, &[(file, "return 1")]);
        let store = Path::new("src/ReplicatedStorage/__roblox_sync_settings.renium");
        let mut document = settings_document(side.entries.get(store)).unwrap();
        document.instances[3].parent_index = Some(one);
        document.instances[4].parent_index = Some(other);
        // Without a last sync these tell that an instance moved.
        for instance in &mut document.instances[1..] {
            let unique_id = super::sim::unique_id(&instance.settings_id);
            instance.properties.insert("UniqueId".into(), unique_id);
        }
        let store_now = SnapshotEntry::file(encode_settings_bytecode(&document).unwrap());
        side.entries.insert(store.into(), store_now);
        side
    };
    let last = side("A.luau", 0, 0);
    let (files, studio) = (side("A/init.luau", 1, 2), side("A/init.luau", 2, 1));
    for last in [Some(&last), None] {
        let merge = |by_id: BTreeMap<String, ConflictSide>| {
            let decisions = ConflictDecisions {
                preference: ConflictPreference::None,
                by_id,
            };
            merge_snapshots_with_changes(last, &files, &studio, decisions, None).unwrap()
        };
        let first = last.is_none();
        let sides = (merge(BTreeMap::new()).1.into_iter()).map(|conflict| {
            let side = match conflict.instance.unwrap().id.as_str() {
                "one" => ConflictSide::Studio,
                _ => ConflictSide::Editor,
            };
            (conflict.id, side)
        });
        let sides = sides.collect::<BTreeMap<_, _>>();
        assert_eq!(sides.len(), 2, "first pairing: {first}");
        let (merged, conflicts, _) = merge(sides);
        assert!(
            conflicts.is_empty(),
            "first pairing: {first}: {conflicts:?}"
        );
        let texts = ["A/init.luau", "A.luau"].map(|file| script_text(&merged, file));
        assert_eq!(
            texts,
            [None, Some("return 1".into())],
            "first pairing: {first}"
        );
    }
}

/// A store for `a_store_prepared_from_its_changed_instances_is_pushed_as_the_whole_documents_push_it`:
/// a Workspace with a camera and parts of a few classes, some of them
/// namesakes, most with a UniqueId, some holding a shared payload, a
/// reference or an attribute.
fn changed_instances_store(rng: &mut crate::tests::support::SimRng) -> SettingsBytecode {
    let mut root =
        SettingsBytecodeInstance::new("1".into(), "Workspace".into(), "Workspace".into(), None);
    root.properties.insert("Gravity".into(), json!(196.2));
    let with_camera = rng.below(4) != 0;
    let mut instances = vec![root];
    if with_camera {
        instances[0].properties.insert(
            "CurrentCamera".into(),
            json!({"_type": "Ref", "instanceIndex": 2}),
        );
        let mut camera = SettingsBytecodeInstance::new(
            "debug:0_9".into(),
            "Camera".into(),
            "Camera".into(),
            Some(0),
        );
        camera.properties.insert("FieldOfView".into(), json!(70.0));
        instances.push(camera);
    }
    let count = 4 + rng.below(20);
    for index in 0..count {
        let position = instances.len();
        let class = ["Part", "MeshPart", "Folder", "Model", "UnionOperation"][rng.below(5)];
        let name = if rng.below(4) == 0 {
            "Twin".to_string()
        } else {
            format!("Item{index}")
        };
        // An instance without a UniqueId mostly has an id the store gave it,
        // which tells it as well.
        let unique = rng.below(8) != 0;
        let id = if rng.below(3) == 0 || !unique && rng.below(12) != 0 {
            format!("item-{index}")
        } else {
            format!("debug:0_{}", 100 + index)
        };
        let parent = if position > 2 && rng.below(3) == 0 {
            1 + usize::from(with_camera) + rng.below(position - 1 - usize::from(with_camera))
        } else {
            0
        };
        let mut instance = SettingsBytecodeInstance::new(id, name, class.into(), Some(parent));
        if unique {
            instance.properties.insert(
                "UniqueId".into(),
                json!({"_type": "UniqueId", "value": format!("{:024x}{:08x}", 7, index + 1)}),
            );
        }
        if class != "Folder" && class != "Model" {
            instance
                .properties
                .insert("Transparency".into(), json!(rng.below(4) as f64 / 4.0));
            instance
                .properties
                .insert("Anchored".into(), json!(rng.below(2) == 0));
            instance.properties.insert(
                "Size".into(),
                json!({"_type": "Vector3", "x": 1.0 + rng.below(3) as f64, "y": 1.0, "z": 2.0}),
            );
            instance.properties.insert(
                "Material".into(),
                json!({"_type": "EnumItem", "name": (["Plastic", "Wood", "Neon"][rng.below(3)])}),
            );
        }
        if class == "UnionOperation" {
            for name in ["MeshData2", "ChildData2"] {
                instance.properties.insert(
                    name.into(),
                    json!({"_type": "SharedString", "base64": base64::encode(format!("{name}-{}", rng.below(3)))}),
                );
            }
        }
        if class == "MeshPart" || class == "UnionOperation" {
            instance.properties.insert(
                "PhysicalConfigData".into(),
                json!({"_type": "SharedString", "base64": base64::encode(format!("CSGPHS-hull-{}", rng.below(3)))}),
            );
            instance.properties.insert(
                "MeshId".into(),
                json!(format!("rbxassetid://{}", 100 + rng.below(3))),
            );
        }
        if position > 1 && rng.below(5) == 0 {
            instance.properties.insert(
                "Target".into(),
                json!({"_type": "Ref", "instanceIndex": 1 + rng.below(position)}),
            );
        }
        // A reference by an id and a path, as a capture gives one it could
        // not place.
        if position > 2 && rng.below(8) == 0 {
            let target = &instances[1 + rng.below(position - 1)];
            instance.properties.insert(
                "Pointer".into(),
                json!({
                    "_type": "Ref",
                    "settingsId": target.settings_id,
                    "pathSegments": ["Workspace", target.name],
                    "pathOrdinals": [1, 1],
                }),
            );
        }
        if rng.below(4) == 0 {
            instance
                .attributes
                .insert("Level".into(), json!(rng.below(5)));
        }
        if rng.below(6) == 0 {
            instance.properties.insert(
                "HistoryId".into(),
                json!(format!("history-{}", rng.below(9))),
            );
        }
        instances.push(instance);
    }
    SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances,
    }
}

fn plan_text(plan: &ReconcilePushPlan) -> String {
    fn sorted(items: impl Iterator<Item = String>) -> String {
        let mut items = items.collect::<Vec<_>>();
        items.sort();
        items.join(" | ")
    }
    let pair = |(service, id): &(String, String)| format!("{service}/{id}");
    [
        sorted(plan.initial_native_services.iter().cloned()),
        sorted(
            plan.changed_paths
                .iter()
                .map(|path| path.display().to_string()),
        ),
        plan.target_settings_ids.join(" | "),
        sorted(plan.recreated_settings_ids.iter().cloned()),
        sorted(
            (plan.recreated_instances.iter()).flat_map(|(service, ids)| {
                ids.iter()
                    .map(move |id| pair(&(service.clone(), id.clone())))
            }),
        ),
        sorted(
            plan.previous_class_names
                .iter()
                .map(|(key, class)| format!("{}={class}", pair(key))),
        ),
        sorted(plan.previous_paths.iter().map(|(key, path)| {
            format!(
                "{}={:?}{:?}",
                pair(key),
                path.path_segments,
                path.path_ordinals
            )
        })),
        sorted(
            plan.previous_identities
                .iter()
                .map(|(key, id)| format!("{}={id}", pair(key))),
        ),
        // The planner lists the instances of one removal in no fixed order.
        sorted(plan.instance_deletes.iter().map(|change| {
            let mut change = serde_json::to_value(change).unwrap();
            if let Some(instances) = change["instances"].as_array_mut() {
                instances.sort_by_key(Value::to_string);
            }
            change.to_string()
        })),
        sorted(
            plan.property_removals
                .iter()
                .map(|change| serde_json::to_string(change).unwrap()),
        ),
        sorted(
            plan.geometry_properties
                .iter()
                .map(|(key, names)| format!("{}={names:?}", pair(key))),
        ),
        sorted(plan.attribute_only_instances.iter().map(pair)),
        sorted(plan.in_place_instances.iter().map(pair)),
        sorted(
            plan.unchanged_native_root_properties
                .iter()
                .map(|(key, names)| {
                    let mut names = names.clone();
                    names.sort();
                    format!("{}={names:?}", pair(key))
                }),
        ),
    ]
    .join("\n")
}

/// What the write step sends for a change set, as text.
fn request_text(changes: &crate::editor::types::EditorChangeSet) -> Result<String, String> {
    let mut lists = [
        serde_json::to_value(&changes.source_changes),
        serde_json::to_value(&changes.instance_changes),
        serde_json::to_value(&changes.property_changes),
    ]
    .map(|list| list.map_err(|error| error.to_string()));
    let mut out = Vec::new();
    for list in &mut lists {
        let list = list.as_mut().map_err(|error| error.clone())?;
        if let Some(items) = list.as_array_mut() {
            // The planner lists the instances of one removal in no fixed
            // order.
            for item in items.iter_mut() {
                if let Some(instances) = item["instances"].as_array_mut() {
                    instances.sort_by_key(Value::to_string);
                }
            }
            items.sort_by_key(Value::to_string);
        }
        // A request states payloads, never a handle or an instance that
        // stands for another.
        out.push(
            serde_json::to_string(&crate::settings::held::AsPayloads(list))
                .map_err(|error| format!("request: {error}"))?,
        );
    }
    // A store the push writes is written with every instance.
    let written = changes
        .settings_writes
        .iter()
        .map(|write| {
            (
                write.document.instances.len(),
                crate::settings::equivalence::holds_unread_instances(&write.document),
            )
        })
        .collect::<Vec<_>>();
    Ok(format!(
        "{}\nwhole instances {:?}\nwritten {written:?}",
        out.join("\n"),
        changes
            .whole_instances
            .iter()
            .map(|(service, path)| format!(
                "{service}{:?}{:?}",
                path.path_segments, path.path_ordinals
            ))
            .collect::<Vec<_>>()
    ))
}

/// One change of a store, most of them of a value of one instance.
fn change_an_instance(rng: &mut crate::tests::support::SimRng, document: &mut SettingsBytecode) {
    let count = document.instances.len();
    let index = rng.below(count);
    // Two instances trade their UniqueIds: each is now told for the other.
    if rng.below(12) == 0 {
        let other = rng.below(count);
        let take = |document: &mut SettingsBytecode, at: usize| {
            document.instances[at].properties.remove("UniqueId")
        };
        let (first, second) = (take(document, index), take(document, other));
        for (at, unique_id) in [(index, second), (other, first)] {
            if let Some(unique_id) = unique_id {
                document.instances[at]
                    .properties
                    .insert("UniqueId".into(), unique_id);
            }
        }
        return;
    }
    let instance = &mut document.instances[index];
    match rng.below(15) {
        // The mesh of a union is cut anew.
        14 => {
            if instance.class_name == "UnionOperation" {
                instance.properties.insert(
                    "MeshData2".into(),
                    json!({"_type": "SharedString", "base64": base64::encode(format!("recut-{}", rng.below(3)))}),
                );
            }
        }
        0 | 1 => {
            instance
                .properties
                .insert("Transparency".into(), json!(rng.below(8) as f64 / 8.0));
        }
        2 => {
            instance.properties.insert(
                "Size".into(),
                json!({"_type": "Vector3", "x": 4.0 + rng.below(3) as f64, "y": 1.0, "z": 2.0}),
            );
        }
        3 => {
            instance.properties.insert(
                "PhysicalConfigData".into(),
                json!({"_type": "SharedString", "base64": base64::encode(format!("CSGPHS-other-{}", rng.below(3)))}),
            );
        }
        4 => {
            instance.properties.remove("Anchored");
        }
        5 => {
            instance
                .attributes
                .insert("Level".into(), json!(rng.below(9)));
        }
        6 => {
            instance.attributes.remove("Level");
        }
        7 => {
            instance.properties.insert(
                "Target".into(),
                json!({"_type": "Ref", "instanceIndex": 1 + rng.below(count)}),
            );
        }
        8 => {
            instance.properties.insert(
                "UniqueId".into(),
                json!({"_type": "UniqueId", "value": format!("{:024x}{:08x}", 9, rng.below(40) + 1)}),
            );
        }
        // What the engine alone sets.
        9 => {
            instance.properties.insert(
                "HistoryId".into(),
                json!(format!("history-{}", rng.below(9))),
            );
        }
        10 => {
            instance
                .properties
                .insert("Gravity".into(), json!(50.0 + rng.below(3) as f64));
        }
        11 => {
            instance.properties.insert(
                "Material".into(),
                json!({"_type": "EnumItem", "name": (["Plastic", "Wood", "Neon"][rng.below(3)])}),
            );
        }
        // Another instance, or one less: the two copies no longer stand
        // instance for instance.
        12 => {
            if index > 0 {
                instance.name = format!("Renamed{}", rng.below(3));
            }
        }
        _ => {
            if rng.below(3) == 0 {
                let parent = rng.below(count);
                document.instances.push(SettingsBytecodeInstance::new(
                    format!("added-{count}"),
                    "Added".into(),
                    "Folder".into(),
                    Some(parent),
                ));
            }
        }
    }
}

/// Every parent and every reference by position of a store at the place
/// `placed` gives its instance.
fn place_instances(document: &mut SettingsBytecode, placed: &dyn Fn(usize) -> Option<usize>) {
    fn place(value: &mut Value, placed: &dyn Fn(usize) -> Option<usize>) {
        match value {
            Value::Object(map) => {
                if let Some(index) = map.get("instanceIndex").and_then(Value::as_u64) {
                    let index = (index as usize).checked_sub(1).and_then(placed);
                    map.insert(
                        "instanceIndex".into(),
                        json!(index.map_or(0, |index| index + 1)),
                    );
                }
                map.values_mut().for_each(|value| place(value, placed));
            }
            Value::Array(values) => values.iter_mut().for_each(|value| place(value, placed)),
            _ => {}
        }
    }
    for instance in &mut document.instances {
        instance.parent_index = instance.parent_index.and_then(placed);
        for value in instance
            .properties
            .values_mut()
            .chain(instance.attributes.values_mut())
        {
            place(value, placed);
        }
    }
}

/// A leaf goes to the end of its store, where a store edit writes an
/// instance it adds: Studio holds that one among the others, as the last
/// child of its parent.
fn move_a_leaf_to_the_end(
    rng: &mut crate::tests::support::SimRng,
    document: &mut SettingsBytecode,
) {
    let count = document.instances.len();
    let leaves = (1..count)
        .filter(|index| {
            !document
                .instances
                .iter()
                .any(|instance| instance.parent_index == Some(*index))
        })
        .collect::<Vec<_>>();
    if leaves.is_empty() {
        return;
    }
    let moved = leaves[rng.below(leaves.len())];
    let instance = document.instances.remove(moved);
    document.instances.push(instance);
    place_instances(document, &|index| {
        Some(match index.cmp(&moved) {
            std::cmp::Ordering::Less => index,
            std::cmp::Ordering::Equal => count - 1,
            std::cmp::Ordering::Greater => index - 1,
        })
    });
}

/// One run of instances more in a store, or one less, as a store edit
/// leaves it: an instance somewhere among the others, at times with a child
/// and at times the namesake of another, or a leaf gone. Every reference by
/// position follows the instances.
fn add_or_remove_a_run(rng: &mut crate::tests::support::SimRng, document: &mut SettingsBytecode) {
    let place_all = place_instances;
    let count = document.instances.len();
    if rng.below(2) == 0 {
        let leaves = (1..count)
            .filter(|index| {
                !document
                    .instances
                    .iter()
                    .any(|instance| instance.parent_index == Some(*index))
            })
            .collect::<Vec<_>>();
        if leaves.is_empty() {
            return;
        }
        // Half the time the first of two a place alone cannot tell apart.
        let alike = |first: usize, second: usize| {
            let (first, second) = (&document.instances[first], &document.instances[second]);
            first.name == second.name
                && first.class_name == second.class_name
                && first.parent_index == second.parent_index
        };
        let firsts = leaves
            .iter()
            .copied()
            .filter(|leaf| (leaf + 1..count).any(|other| alike(*leaf, other)))
            .collect::<Vec<_>>();
        let gone = if !firsts.is_empty() && rng.below(2) == 0 {
            firsts[rng.below(firsts.len())]
        } else {
            leaves[rng.below(leaves.len())]
        };
        document.instances.remove(gone);
        place_all(document, &|index| match index.cmp(&gone) {
            std::cmp::Ordering::Less => Some(index),
            std::cmp::Ordering::Equal => None,
            std::cmp::Ordering::Greater => Some(index - 1),
        });
        return;
    }
    // Half the time the namesake of another instance under the same parent
    // and of its class: right ahead of it, or anywhere under that parent.
    let like_at = rng.below(count);
    let like = &document.instances[like_at];
    let twin = rng.below(2) == 0;
    let (name, class, parent, at) = match like.parent_index.filter(|_| twin) {
        Some(parent) => (
            like.name.clone(),
            like.class_name.to_string(),
            parent,
            if rng.below(2) == 0 {
                like_at
            } else {
                parent + 1 + rng.below(count - parent)
            },
        ),
        None => {
            let at = 1 + rng.below(count);
            ("Added".to_string(), "Part".to_string(), rng.below(at), at)
        }
    };
    let with_child = rng.below(3) == 0;
    let by = 1 + usize::from(with_child);
    place_all(document, &|index| {
        Some(if index >= at { index + by } else { index })
    });
    let mut added = SettingsBytecodeInstance::new(
        format!("editor:{count}"),
        name,
        class.as_str().into(),
        Some(parent),
    );
    if class != "Folder" && class != "Model" {
        added
            .properties
            .insert("Transparency".into(), json!(rng.below(8) as f64 / 8.0));
    }
    document.instances.insert(at, added);
    if with_child {
        document.instances.insert(
            at + 1,
            SettingsBytecodeInstance::new(
                format!("editor:{}", count + 1),
                "Under".into(),
                "Folder".into(),
                Some(at),
            ),
        );
    }
}

/// Script files: of each its name, the files' text and Studio's.
type ScriptFiles = Vec<(String, Option<String>, Option<String>)>;

/// The files' texts of `scripts`, written beside `store`.
fn write_script_files(store: &Path, scripts: &ScriptFiles) -> Result<(), String> {
    for (name, text, _) in scripts {
        if let Some(text) = text {
            std::fs::write(store.with_file_name(name), text).map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

/// Scripts under the roots of two copies of a store, their sources in files:
/// each with the text Studio holds or another, held by the files alone, with
/// its file gone, a file the store knows nothing of, or a file renamed to
/// run where another kind of script does. Some run on the client or as a
/// plugin, which their file names say. Gives of each file its name, the
/// files' text and Studio's, and whether the files alone hold one of the
/// instances.
fn scripts_beside(
    seed: u64,
    files: &mut SettingsBytecode,
    studio: &mut SettingsBytecode,
) -> (ScriptFiles, bool) {
    let mut rng = crate::tests::support::SimRng(seed.wrapping_mul(0x2545_f491_4f6c_dd1d) | 1);
    let (mut scripts, mut uneven) = (Vec::new(), false);
    let count = if seed.is_multiple_of(2) {
        1 + rng.below(4)
    } else {
        0
    };
    for index in 0..count {
        let (class, context, suffix) = [
            ("Script", None, ".server.luau"),
            ("ModuleScript", None, ".luau"),
            ("LocalScript", None, ".client.luau"),
            ("Script", Some("Client"), ".client.luau"),
            ("Script", Some("Plugin"), ".plugin.luau"),
        ][rng.below(5)];
        let name = format!("Code{index}");
        let script = || {
            let mut script = SettingsBytecodeInstance::new(
                format!("code-{index}"),
                name.clone(),
                class.into(),
                Some(0),
            );
            if let Some(context) = context {
                script.properties.insert(
                    "RunContext".into(),
                    crate::editor::paths::editor_run_context_value(context),
                );
            }
            script
        };
        let kind = rng.below(7);
        // The file of a script that runs elsewhere, named as a server
        // script's: Studio holds it under its own name.
        if kind == 6 && context.is_some() {
            files.instances.push(script());
            studio.instances.push(script());
            scripts.push((
                format!("{name}.server.luau"),
                Some("return 1\n".to_string()),
                None,
            ));
            scripts.push((
                format!("{name}{suffix}"),
                None,
                Some("return 1\n".to_string()),
            ));
            continue;
        }
        let (in_files, in_studio) = (kind != 4, kind != 2 && kind != 4);
        uneven |= kind == 2;
        if in_files {
            files.instances.push(script());
        }
        if in_studio {
            studio.instances.push(script());
        }
        scripts.push((
            format!("{name}{suffix}"),
            (kind != 3).then(|| format!("return {}\n", 1 + usize::from(kind == 1))),
            in_studio.then(|| "return 1\n".to_string()),
        ));
    }
    (scripts, uneven)
}

/// A store whose two copies differ in a few instances is prepared from
/// those instances alone, without the whole document of the copy Studio
/// holds. What a push makes of it is what it makes of the two whole
/// documents: the same stores unchanged, the same plan, the same saved-field
/// differences and the same verdict on what Studio holds afterwards.
/// Gives the namesakes of a class under one parent what the first of them
/// holds, but for its UniqueId.
fn twins_alike(document: &mut SettingsBytecode) {
    let mut first = HashMap::new();
    for index in 0..document.instances.len() {
        let instance = &document.instances[index];
        if instance.name != "Twin" {
            continue;
        }
        let key = (instance.parent_index, instance.class_name.clone());
        let Some(&model) = first.get(&key) else {
            first.insert(key, index);
            continue;
        };
        let (mut properties, attributes) = {
            let model: &SettingsBytecodeInstance = &document.instances[model];
            (model.properties.clone(), model.attributes.clone())
        };
        let instance = &mut document.instances[index];
        match instance.properties.remove("UniqueId") {
            Some(unique) => properties.insert("UniqueId".into(), unique),
            None => properties.remove("UniqueId"),
        };
        instance.properties = properties;
        instance.attributes = attributes;
    }
}

/// Namesakes under the root whose own values are alike, told apart by their
/// children: Studio gave the child of its one the files' other value, and
/// the files added a folder and a namesake that holds the child Studio's
/// does, a run beside the namesake Studio holds unchanged.
fn namesakes_told_by_their_children(studio: &mut SettingsBytecode, files: &mut SettingsBytecode) {
    let part = |id: &str, name: &str, parent: usize, material: &str| {
        let mut part =
            SettingsBytecodeInstance::new(id.into(), name.into(), "Part".into(), Some(parent));
        part.properties.insert(
            "Material".into(),
            json!({"_type": "EnumItem", "name": material}),
        );
        part
    };
    let folder = |id: &str, name: &str| {
        SettingsBytecodeInstance::new(id.into(), name.into(), "Folder".into(), Some(0))
    };
    let at = studio.instances.len();
    studio.instances.extend([
        part("debug:0_801", "Namesake", 0, "Wood"),
        part("debug:0_802", "Under", at, "Neon"),
        folder("debug:0_803", "Beside"),
    ]);
    let at = files.instances.len();
    files.instances.extend([
        part("debug:0_801", "Namesake", 0, "Wood"),
        part("debug:0_802", "Under", at, "Wood"),
        folder("debug:0_803", "Beside"),
        folder("editor:801", "Added"),
        part("editor:802", "Namesake", 0, "Wood"),
        part("editor:803", "Under", at + 4, "Neon"),
    ]);
}

/// What came between two copies of a store since the files were written:
/// Studio's ids, the files' edits. Answers whether Studio opened the place
/// again, and whether a push imported the service.
fn copies_apart(
    seed: u64,
    rng: &mut crate::tests::support::SimRng,
    studio: &mut SettingsBytecode,
    files: &mut SettingsBytecode,
) -> (bool, bool) {
    // Studio opened the place again since the files were written: it
    // gave every instance another id of its own and another UniqueId.
    let reopened = rng.below(3) == 0;
    if reopened {
        for (index, instance) in studio.instances.iter_mut().enumerate() {
            // Studio numbers anew from where it did before, so an id of
            // its own can be the one the files hold for another instance.
            if instance.settings_id.starts_with("debug:") {
                instance.settings_id = if seed.is_multiple_of(2) {
                    format!("debug:0_{}", 500 + index)
                } else {
                    format!("debug:0_{}", 100 + index)
                };
            }
            if instance.properties.contains_key("UniqueId") {
                instance.properties.insert(
                    "UniqueId".into(),
                    json!({"_type": "UniqueId", "value": format!("{:024x}{:08x}", 5, index + 1)}),
                );
            }
        }
    }
    // A push imported the service since: every instance of Studio's is
    // another object, under an id of Studio's own and another UniqueId.
    let imported = seed % 7 == 3;
    if imported {
        for (index, instance) in studio.instances.iter_mut().enumerate().skip(1) {
            instance.settings_id = format!("debug:1_{}", 900 + index);
            if instance.properties.contains_key("UniqueId") {
                instance.properties.insert(
                    "UniqueId".into(),
                    json!({"_type": "UniqueId", "value": format!("{:024x}{:08x}", 9, index + 1)}),
                );
            }
        }
    }
    let changes = if imported {
        rng.below(2)
    } else {
        rng.below(5) + usize::from(!seed.is_multiple_of(16))
    };
    for _ in 0..changes {
        change_an_instance(rng, files);
    }
    // A store edit added an instance to the files, or took one away.
    if seed.is_multiple_of(3) {
        add_or_remove_a_run(rng, files);
    }
    // The files hold an instance at the end that Studio holds among
    // the others.
    if (seed % 5 == 1 || imported) && !seed.is_multiple_of(3) {
        move_a_leaf_to_the_end(rng, files);
    }
    (reopened, imported)
}

#[test]
fn a_store_prepared_from_its_changed_instances_is_pushed_as_the_whole_documents_push_it() {
    use crate::tests::support::{SimRng, run_seeds_and};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (from_changed, whole, planned, unchanged_stores) = (
        AtomicUsize::new(0),
        AtomicUsize::new(0),
        AtomicUsize::new(0),
        AtomicUsize::new(0),
    );
    let under_other_ids = AtomicUsize::new(0);
    let from_both = AtomicUsize::new(0);
    let sent_from_both = AtomicUsize::new(0);
    let from_blocks_of_both = AtomicUsize::new(0);
    let runs = AtomicUsize::new(0);
    let runs_sent_from_both = AtomicUsize::new(0);
    let compared_by_changed = AtomicUsize::new(0);
    let (with_scripts, sources_sent) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let told_alone_before = super::replacement::TOLD_ALONE.load(Ordering::Relaxed);
    // The copies of each store this test prepares (`copies_key`).
    let copies = std::sync::Mutex::new(HashSet::new());
    let paired_first_before = super::replacement::PAIRED_FIRST.load(Ordering::Relaxed);
    let failed = [596, 1923, 2601, 1590000439, 2800002433];
    run_seeds_and(300, &failed, |seed, _| {
        use crate::settings::bytecode::blocks::sim::{blocks_of_both, in_blocks};
        let mut rng = SimRng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        // Stores of several blocks: a block both copies hold byte for byte
        // is not read row by row.
        let block_rows = [1, 3, 8, 4096][(seed >> 2) as usize % 4];
        let mut studio = changed_instances_store(&mut rng);
        // Namesakes that hold the same, as copies of one model do.
        if seed % 14 == 3 {
            twins_alike(&mut studio);
        }
        let mut files = studio.clone();
        let (reopened, imported) = copies_apart(seed, &mut rng, &mut studio, &mut files);
        if seed % 13 == 6 && files.instances.len() == studio.instances.len() {
            namesakes_told_by_their_children(&mut studio, &mut files);
        }
        let run = files.instances.len() != studio.instances.len();
        // Scripts beside them, their sources in files: with the text Studio
        // holds or another, held by the files alone, with its file gone, or
        // a file the store knows nothing of. Each is its file name, the
        // files' text and Studio's.
        let (scripts, uneven) = scripts_beside(seed, &mut files, &mut studio);
        let scripts_differ = scripts.iter().any(|(_, files, studio)| files != studio);
        // One run of instances apart, with no script the files alone hold
        // beside it.
        let run = run && !uneven;
        // After an import a run is told only where no namesake stands by it.
        if run && !imported {
            runs.fetch_add(1, Ordering::Relaxed);
        }
        let path = PathBuf::from("src/Workspace/__roblox_sync_settings.renium");
        let snapshot = |document: &SettingsBytecode, of_files: bool| {
            let mut entries = PathMap::from([(
                path.clone(),
                SnapshotEntry::File(
                    in_blocks(document, block_rows)
                        .map_err(|error| format!("{error:#}"))?
                        .into(),
                ),
            )]);
            for (name, files, studio) in &scripts {
                if let Some(text) = if of_files { files } else { studio } {
                    entries.insert(
                        PathBuf::from("src/Workspace").join(name),
                        SnapshotEntry::file(text.clone().into_bytes()),
                    );
                }
            }
            Ok::<_, String>(ProjectSnapshot { entries })
        };
        let (Ok(desired), Ok(observed)) = (snapshot(&files, true), snapshot(&studio, false)) else {
            return Ok(());
        };
        let held_by_both = match (desired.entries.get(&path), observed.entries.get(&path)) {
            (Some(SnapshotEntry::File(files)), Some(SnapshotEntry::File(studio))) => {
                let key = super::replacement::copies_key(files, studio);
                copies.lock().unwrap().insert(key);
                blocks_of_both(files, studio)
            }
            _ => 0,
        };
        let paths = project_replacement_paths(&desired, &observed);
        // What the write step sends to Studio for a plan, made from the
        // documents the push prepared.
        let project_root = crate::tests::support::temp_dir(&format!("changed-instances-{seed}"));
        let store = project_root.join(&path);
        std::fs::create_dir_all(store.parent().unwrap()).map_err(|error| error.to_string())?;
        if let Some(SnapshotEntry::File(bytes)) = desired.entries.get(&path) {
            std::fs::write(&store, bytes).map_err(|error| error.to_string())?;
        }
        write_script_files(&store, &scripts)?;
        let sent = |prepared: &mut HashMap<PathBuf, PreparedEditorSettingsChange>,
                    plan: ReconcilePushPlan|
         -> Result<String, String> {
            let mut args = crate::cli::PushEditorChangesArgs::new(
                crate::cli::ProjectSourceArgs {
                    project_root: project_root.clone(),
                    src_root: PathBuf::from("src"),
                },
                crate::cli::BridgeConnectionArgs::local(0.1),
            );
            args.changed_paths.clone_from(&plan.changed_paths);
            args.target_settings_ids
                .clone_from(&plan.target_settings_ids);
            args.exact_target_ids = true;
            args.targets_extend_paths = true;
            args.override_packages = true;
            let documents = prepared
                .remove(&path)
                .map(|change| ("Workspace".to_string(), Arc::new(change.current)))
                .into_iter()
                .collect();
            let prepared = PreparedEditorDocuments {
                documents,
                ..Default::default()
            };
            let mut changes = crate::editor::sync::collect_prepared_editor_changes(&args, prepared)
                .map_err(|error| format!("collect: {error:#}"))?;
            super::push_plan::amend_reconciled_changes(&mut changes, plan)
                .map_err(|error| format!("amend: {error:#}"))?;
            request_text(&changes)
        };
        let pushed = |read: StoresRead| -> Result<(Vec<String>, bool, bool), String> {
            let prepare = || {
                let mut prepared = HashMap::new();
                let unchanged = prepare_project_replacement_from(
                    &desired,
                    &observed,
                    &paths,
                    &mut prepared,
                    read,
                )
                .map_err(|error| format!("prepare: {error:#}"))?;
                Ok::<_, String>((prepared, unchanged))
            };
            let (prepared, unchanged) = prepare()?;
            let stands =
                prepared.get(&path).is_some_and(|change| {
                    change.previous.instances.iter().any(|instance| {
                        crate::settings::held::stands_unchanged(&instance.properties)
                    })
                });
            let mut said = vec![format!("unchanged {}", unchanged.contains(&path))];
            let plan = reconciliation_push_plan_for_paths_with_prepared_settings(
                &observed, &desired, &paths, &prepared, false, false,
            );
            let alone = plan.as_ref().is_ok_and(plan_reads_changed_alone);
            let planned = plan.as_ref().is_ok_and(|plan| {
                !plan.target_settings_ids.is_empty() || !plan.changed_paths.is_empty()
            });
            said.push(match plan {
                Ok(plan) => plan_text(&plan),
                Err(error) => format!("no plan: {error:#}"),
            });
            // The write step, where the plan gives it something to send.
            if planned {
                let (mut prepared, _) = prepare()?;
                let plan = reconciliation_push_plan_for_paths_with_prepared_settings(
                    &observed, &desired, &paths, &prepared, false, false,
                )
                .map_err(|error| format!("{error:#}"))?;
                // A plan that reads more than the changed instances is
                // carried out from the files' whole copy.
                if read != StoresRead::ChangedOfBoth || plan_reads_changed_alone(&plan) {
                    said.push(match sent(&mut prepared, plan) {
                        Ok(sent) => sent,
                        Err(error) => format!("not sent: {error}"),
                    });
                }
            }
            if let Some(change) = prepared.get(&path) {
                said.push(format!(
                    "equivalent {} managed {} saved {:?}",
                    settings_documents_equivalent(&change.current, &change.previous),
                    super::verify::differs_only_in_externally_managed_fields(
                        &change.current,
                        &change.previous
                    ),
                    crate::settings::equivalence::saved_field_differences(
                        &change.current,
                        &change.previous
                    )
                    .len(),
                ));
            }
            // Studio afterwards: what the files hold, what it held before,
            // and the files with one value of its own.
            let mut partly = files.clone();
            if let Some(instance) = partly.instances.last_mut() {
                instance
                    .properties
                    .insert("Transparency".into(), json!(0.875));
            }
            for after in [
                Some(&desired),
                Some(&observed),
                snapshot(&partly, true).ok().as_ref(),
            ] {
                let Some(after) = after else {
                    continue;
                };
                let (mut prepared, _) = prepare()?;
                let verification = prepared
                    .remove(&path)
                    .map(|change| PreparedPushVerification {
                        previous: change.previous,
                        desired: Some(Arc::new(change.current)),
                    });
                said.push(format!(
                    "verified {:?}",
                    super::verify::settings_delta_mismatch(
                        &path,
                        observed.entries.get(&path),
                        desired.entries.get(&path),
                        after.entries.get(&path),
                        verification,
                    )
                    // Of two instances apart either one may be named.
                    .map(|mismatch| mismatch.is_some())
                    .map_err(|error| format!("{error:#}"))
                ));
            }
            Ok((said, stands, alone))
        };
        let (expected, _, expected_alone) = pushed(StoresRead::Whole)?;
        let (said, stands, _) = pushed(StoresRead::Changed)?;
        // Of both copies the changed instances alone: the plan made from
        // them says whether it may be carried out from them, as the plan
        // made from the whole copies says, and where it may, the push is the
        // same push.
        let (of_both, both_stand, alone) = pushed(StoresRead::ChangedOfBoth)?;
        if alone != expected_alone {
            return Err(format!(
                "read by the changed instances of both copies the plan reads them alone: {alone}, read whole: {expected_alone}"
            ));
        }
        // A push that replaces nothing compares the two copies the same
        // way: whether they differ, and the push its plan makes, which a
        // plan the instances that differ do not carry out makes from the
        // whole copies.
        let compared = |by_changed: bool| -> Result<(Vec<String>, bool), String> {
            let mut prepared = HashMap::new();
            let differences =
                snapshot_differences_prepared(&desired, &observed, Some(&mut prepared), by_changed)
                    .map_err(|error| format!("compare: {error:#}"))?;
            let plan = reconciliation_push_plan_for_paths_with_prepared_settings(
                &observed,
                &desired,
                &differences,
                &prepared,
                true,
                false,
            );
            let stands = plan.as_ref().is_ok_and(plan_reads_changed_alone)
                && prepared.get(&path).is_some_and(|change| {
                    crate::settings::equivalence::holds_unread_instances(&change.current)
                });
            let plan = match plan {
                Ok(plan) if by_changed => super::push_flow::plan_from_whole_stores(
                    (StoresRead::ChangedOfBoth, false, plan),
                    (&desired, &observed),
                    &differences,
                    &mut prepared,
                ),
                plan => plan,
            };
            let mut said = vec![format!("differs {}", differences.contains(&path))];
            match plan {
                Ok(plan) => {
                    said.push(plan_text(&plan));
                    if !plan.target_settings_ids.is_empty() || !plan.changed_paths.is_empty() {
                        said.push(match sent(&mut prepared, plan) {
                            Ok(sent) => sent,
                            Err(error) => format!("not sent: {error}"),
                        });
                    }
                }
                Err(error) => said.push(format!("no plan: {error:#}")),
            }
            Ok((said, stands))
        };
        let (whole_compared, _) = compared(false)?;
        let (by_changed, compared_stand) = compared(true)?;
        if by_changed != whole_compared {
            return Err(format!(
                "compared by the changed instances:\n{}\ncompared whole:\n{}",
                by_changed.join("\n"),
                whole_compared.join("\n")
            ));
        }
        if compared_stand {
            compared_by_changed.fetch_add(1, Ordering::Relaxed);
        }
        let _ = std::fs::remove_dir_all(&project_root);
        if alone && of_both != expected {
            return Err(format!(
                "from the changed instances of both copies ({both_stand}):
{}
from the whole documents:
{}",
                of_both.join(
                    "
"
                ),
                expected.join(
                    "
"
                )
            ));
        }
        if alone && both_stand && scripts_differ {
            with_scripts.fetch_add(1, Ordering::Relaxed);
            if of_both.iter().any(|said| said.contains("\"source\":\"")) {
                sources_sent.fetch_add(1, Ordering::Relaxed);
            }
        }
        if alone && both_stand {
            from_both.fetch_add(1, Ordering::Relaxed);
            if held_by_both > 0 {
                from_blocks_of_both.fetch_add(1, Ordering::Relaxed);
            }
            // The write step made a request from them, and it named values.
            if of_both
                .iter()
                .any(|said| said.contains("whole instances") && said.contains("\"properties\":{\""))
            {
                sent_from_both.fetch_add(1, Ordering::Relaxed);
            }
            // A plan that creates or removes the instances of a run is
            // carried out from them as well.
            if run && of_both.iter().any(|said| said.contains("whole instances")) {
                runs_sent_from_both.fetch_add(1, Ordering::Relaxed);
            }
        }
        if said != expected {
            return Err(format!(
                "from the changed instances ({stands}):\n{}\nfrom the whole documents:\n{}",
                said.join("\n"),
                expected.join("\n")
            ));
        }
        if stands {
            from_changed.fetch_add(1, Ordering::Relaxed);
            if reopened {
                under_other_ids.fetch_add(1, Ordering::Relaxed);
            }
        } else {
            whole.fetch_add(1, Ordering::Relaxed);
        }
        if expected[0] == "unchanged true" {
            unchanged_stores.fetch_add(1, Ordering::Relaxed);
        } else if !expected[1].lines().nth(2).unwrap_or_default().is_empty() {
            planned.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    });
    if std::env::var_os("RENIUM_SIM_SEED").is_none() {
        let counts = [
            &from_changed,
            &whole,
            &planned,
            &unchanged_stores,
            &under_other_ids,
            &from_both,
            &sent_from_both,
            &from_blocks_of_both,
            &runs,
            &runs_sent_from_both,
        ]
        .map(|count| count.load(Ordering::Relaxed));
        // The stores whose instances stand at other places in the two
        // copies and were prepared from the ones that differ all the same.
        let told_alone = super::replacement::TOLD_ALONE.load(Ordering::Relaxed) - told_alone_before;
        assert!(told_alone >= 100, "paired each by itself: {told_alone}");
        // The preparations of this test aligned beside a run of instances
        // one copy alone holds: about four for each store with a run over
        // 3,000 seeds, five over the 300 run by default.
        let copies = copies.into_inner().unwrap();
        // Counted and let go: an assert that failed holding it would fail
        // every later preparation of this binary too.
        let aligned = (super::replacement::ALIGNED_BESIDE_RUN
            .lock()
            .unwrap()
            .iter())
        .filter(|key| copies.contains(*key))
        .count();
        assert!(
            aligned >= 2 * counts[8],
            "aligned beside a run: {aligned}, of {} stores with a run",
            counts[8]
        );
        // The ones paired so without a comparison by place before: the store
        // stood apart the last time it was compared.
        let paired_first =
            super::replacement::PAIRED_FIRST.load(Ordering::Relaxed) - paired_first_before;
        assert!(paired_first >= 5, "paired first: {paired_first}");
        // The ones whose namesakes were paired by their order: refused for
        // what such a pair holds, and taken.
        let by_order = [0, 1].map(|taken| {
            super::replacement::BY_ORDER[taken]
                .lock()
                .unwrap()
                .iter()
                .filter(|key| copies.contains(*key))
                .count()
        });
        assert!(
            by_order[0] >= 5 && by_order[1] >= 8,
            "namesakes paired by their order, refused and taken: {by_order:?}"
        );
        let compared = compared_by_changed.load(Ordering::Relaxed);
        assert!(
            compared >= 100,
            "compared by the changed instances: {compared}"
        );
        let (with_scripts, sources_sent) = (
            with_scripts.load(Ordering::Relaxed),
            sources_sent.load(Ordering::Relaxed),
        );
        assert!(
            with_scripts >= 40 && sources_sent >= 35,
            "beside scripts that differ: {with_scripts}, {sources_sent} of them with a source sent"
        );
        assert!(
            counts[0] >= 30
                && counts[1] >= 30
                && counts[2] >= 50
                && counts[3] >= 10
                && counts[4] >= 5
                && counts[5] >= 12
                && counts[6] >= 8
                && counts[7] >= 8
                && counts[9] >= 20,
            "prepared from the changed instances {} ({} of them under other ids, {} with both copies read so, {} of those with values sent, {} of them with blocks both hold, {} of them sent from both with a run of instances one copy alone holds), from whole documents {}, with a plan {}, unchanged {}",
            counts[0],
            counts[4],
            counts[5],
            counts[6],
            counts[7],
            counts[9],
            counts[1],
            counts[2],
            counts[3]
        );
    }
}

/// An instance the files hold in another store than Studio does is removed
/// from one and created in the other. Prepared from the instances that
/// differ, with what refers to the moved one, the push says and sends what
/// the push prepared from the whole documents says and sends.
#[test]
fn an_instance_moved_to_another_store_is_pushed_from_the_changed_instances_as_the_whole_documents_push_it()
 {
    use crate::settings::bytecode::blocks::sim::in_blocks;
    use crate::tests::support::{SimRng, run_seeds};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (moved_alone, with_referrers) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let referred_unchanged = AtomicUsize::new(0);
    run_seeds(200, |seed, _| {
        let mut rng = SimRng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let block_rows = [1, 3, 8, 4096][(seed >> 2) as usize % 4];
        let mut studio_a = changed_instances_store(&mut rng);
        let refers = |instance: &SettingsBytecodeInstance| {
            let values = format!("{:?}{:?}", instance.properties, instance.attributes);
            values.contains("instanceIndex") || values.contains("settingsId")
        };
        let leaves = (1..studio_a.instances.len())
            .filter(|index| {
                let instance = &studio_a.instances[*index];
                instance.class_name != "Camera"
                    && !refers(instance)
                    && !studio_a
                        .instances
                        .iter()
                        .any(|other| other.parent_index == Some(*index))
            })
            .collect::<Vec<_>>();
        if leaves.is_empty() {
            return Ok(());
        }
        let at = leaves[rng.below(leaves.len())];
        let id = studio_a.instances[at].settings_id.clone();
        let mut studio_b = SettingsBytecode {
            version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
            instances: vec![SettingsBytecodeInstance::new(
                "rs".into(),
                "ReplicatedStorage".into(),
                "ReplicatedStorage".into(),
                None,
            )],
        };
        for index in 0..1 + rng.below(6) {
            let mut instance = SettingsBytecodeInstance::new(
                format!("b{index}"),
                ["Shared", "Assets", "Shared", "Kit"][rng.below(4)].into(),
                ["Folder", "Part"][rng.below(2)].into(),
                Some(rng.below(index + 1)),
            );
            instance
                .properties
                .insert("Transparency".into(), json!(rng.below(4) as f64 / 4.0));
            studio_b.instances.push(instance);
        }
        // What refers to the moved instance names it by its place in the
        // store that holds it and by its id from another store.
        let by_id = json!({"_type": "Ref", "settingsId": id});
        let pointer = |store: &str, index: usize, parent: usize, value: Value| {
            let mut instance = SettingsBytecodeInstance::new(
                format!("{store}-pointer{index}"),
                "Pointer".into(),
                "ObjectValue".into(),
                Some(parent),
            );
            instance.properties.insert("Value".into(), value);
            instance
        };
        let (in_a, in_b) = (rng.below(3), rng.below(3));
        let mut files_a = studio_a.clone();
        for index in 0..in_a {
            let here = json!({"_type": "Ref", "instanceIndex": at + 1});
            studio_a.instances.push(pointer("a", index, 0, here));
            files_a
                .instances
                .push(pointer("a", index, 0, by_id.clone()));
        }
        let moved = files_a.instances.remove(at);
        place_instances(&mut files_a, &|index| match index.cmp(&at) {
            std::cmp::Ordering::Less => Some(index),
            std::cmp::Ordering::Equal => None,
            std::cmp::Ordering::Greater => Some(index - 1),
        });
        let mut files_b = studio_b.clone();
        let parent = rng.below(files_b.instances.len());
        let there = files_b.instances.len() + in_b;
        for index in 0..in_b {
            let parent = rng.below(studio_b.instances.len());
            studio_b
                .instances
                .push(pointer("b", index, parent, by_id.clone()));
            let here = json!({"_type": "Ref", "instanceIndex": there + 1});
            files_b.instances.push(pointer("b", index, parent, here));
        }
        files_b.instances.push(SettingsBytecodeInstance {
            parent_index: Some(parent),
            ..moved
        });
        // A third store refers to it by its id in both copies: an instance
        // that differs in nothing, beside one that does.
        let mut studio_c = SettingsBytecode {
            version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
            instances: vec![SettingsBytecodeInstance::new(
                "ss".into(),
                "ServerStorage".into(),
                "ServerStorage".into(),
                None,
            )],
        };
        let in_c = rng.below(3);
        for index in 0..in_c {
            studio_c
                .instances
                .push(pointer("c", index, 0, by_id.clone()));
        }
        for index in 0..2 + rng.below(4) {
            let mut instance = SettingsBytecodeInstance::new(
                format!("c{index}"),
                "Crate".into(),
                "Part".into(),
                Some(0),
            );
            instance
                .properties
                .insert("Transparency".into(), json!(0.25));
            studio_c.instances.push(instance);
        }
        let mut files_c = studio_c.clone();
        if let Some(instance) = files_c.instances.last_mut() {
            instance
                .properties
                .insert("Transparency".into(), json!(0.5));
        }
        let stores = ["Workspace", "ReplicatedStorage", "ServerStorage"]
            .map(|service| PathBuf::from(format!("src/{service}/__roblox_sync_settings.renium")));
        let snapshot = |documents: [&SettingsBytecode; 3]| {
            let mut entries = PathMap::new();
            for (path, document) in stores.iter().zip(documents) {
                let bytes =
                    in_blocks(document, block_rows).map_err(|error| format!("{error:#}"))?;
                entries.insert(path.clone(), SnapshotEntry::file(bytes));
            }
            Ok::<_, String>(ProjectSnapshot { entries })
        };
        let (Ok(desired), Ok(observed)) = (
            snapshot([&files_a, &files_b, &files_c]),
            snapshot([&studio_a, &studio_b, &studio_c]),
        ) else {
            return Ok(());
        };
        let paths = project_replacement_paths(&desired, &observed);
        let project_root = crate::tests::support::temp_dir(&format!("moved-instance-{seed}"));
        for (path, entry) in &desired.entries {
            let store = project_root.join(path);
            std::fs::create_dir_all(store.parent().unwrap()).map_err(|error| error.to_string())?;
            if let SnapshotEntry::File(bytes) = entry {
                std::fs::write(&store, bytes).map_err(|error| error.to_string())?;
            }
        }
        let pushed = |read: StoresRead| -> Result<(Vec<String>, bool, usize), String> {
            let mut prepared = HashMap::new();
            prepare_project_replacement_from(&desired, &observed, &paths, &mut prepared, read)
                .map_err(|error| format!("prepare: {error:#}"))?;
            let plan = reconciliation_push_plan_for_paths_with_prepared_settings(
                &observed, &desired, &paths, &prepared, true, false,
            )
            .map_err(|error| format!("plan: {error:#}"))?;
            // The plan as the push carries it out.
            let plan = super::push_flow::plan_from_whole_stores(
                (read, true, plan),
                (&desired, &observed),
                &paths,
                &mut prepared,
            )
            .map_err(|error| format!("plan from whole stores: {error:#}"))?;
            // Whether a store is still read for what differs alone.
            let alone = prepared.values().any(|change| {
                crate::settings::equivalence::holds_unread_instances(&change.current)
            });
            let targets = plan.target_settings_ids.len();
            let mut said = vec![plan_text(&plan)];
            let mut args = crate::cli::PushEditorChangesArgs::new(
                crate::cli::ProjectSourceArgs {
                    project_root: project_root.clone(),
                    src_root: PathBuf::from("src"),
                },
                crate::cli::BridgeConnectionArgs::local(0.1),
            );
            args.changed_paths.clone_from(&plan.changed_paths);
            args.target_settings_ids
                .clone_from(&plan.target_settings_ids);
            args.exact_target_ids = true;
            args.targets_extend_paths = true;
            args.override_packages = true;
            let documents = prepared
                .into_iter()
                .map(|(path, change)| {
                    let service = ["Workspace", "ReplicatedStorage", "ServerStorage"]
                        [stores.iter().position(|store| *store == path).unwrap_or(0)];
                    (service.to_string(), Arc::new(change.current))
                })
                .collect();
            let prepared = PreparedEditorDocuments {
                documents,
                ..Default::default()
            };
            let sent = crate::editor::sync::collect_prepared_editor_changes(&args, prepared)
                .map_err(|error| format!("collect: {error:#}"))
                .and_then(|mut changes| {
                    super::push_plan::amend_reconciled_changes(&mut changes, plan)
                        .map_err(|error| format!("amend: {error:#}"))?;
                    request_text(&changes)
                });
            said.push(sent.unwrap_or_else(|error| format!("not sent: {error}")));
            Ok((said, alone, targets))
        };
        let whole = pushed(StoresRead::Whole);
        let of_both = pushed(StoresRead::ChangedOfBoth);
        let _ = std::fs::remove_dir_all(&project_root);
        let (whole, _, _) = whole?;
        let (of_both, alone, targets) = of_both?;
        if of_both != whole {
            return Err(format!(
                "from the changed instances of both copies:\n{}\nfrom the whole documents:\n{}",
                of_both.join("\n"),
                whole.join("\n")
            ));
        }
        if alone {
            moved_alone.fetch_add(1, Ordering::Relaxed);
        }
        // The moved instance, and each instance that refers to it.
        if in_a + in_b + in_c > 0 && targets > in_a + in_b + in_c {
            with_referrers.fetch_add(1, Ordering::Relaxed);
        }
        if in_c > 0 {
            referred_unchanged.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    });
    if std::env::var_os("RENIUM_SIM_SEED").is_none() {
        let (moved, referred) = (
            moved_alone.load(Ordering::Relaxed),
            with_referrers.load(Ordering::Relaxed),
        );
        let unchanged = referred_unchanged.load(Ordering::Relaxed);
        assert!(
            moved >= 100 && referred >= 80 && unchanged >= 60,
            "{moved} moves pushed from what differs, {referred} of them with what refers to the moved one, {unchanged} from an instance that differs in nothing"
        );
    }
}

/// Moves the last instance of a store to `ahead`, as Studio holds a terrain
/// of its own ahead of the service's other children. Only a child of the
/// root that no other instance shares its name with is moved.
fn holds_last_child_ahead(store: &mut SettingsBytecode, ahead: usize) -> bool {
    fn place_references(value: &mut Value, place: &dyn Fn(usize) -> usize) {
        match value {
            Value::Object(fields) => {
                if let Some(index) = fields.get("instanceIndex").and_then(Value::as_u64) {
                    fields.insert("instanceIndex".into(), json!(place(index as usize - 1) + 1));
                }
                for value in fields.values_mut() {
                    place_references(value, place);
                }
            }
            Value::Array(items) => {
                for value in items {
                    place_references(value, place);
                }
            }
            _ => {}
        }
    }
    let last = store.instances.len() - 1;
    if last <= ahead
        || store.instances[last].parent_index != Some(0)
        || store.instances[..last]
            .iter()
            .any(|instance| instance.name == store.instances[last].name)
    {
        return false;
    }
    let place = |index: usize| match index {
        index if index == last => ahead,
        index if index >= ahead => index + 1,
        index => index,
    };
    let instance = store.instances.pop().unwrap();
    store.instances.insert(ahead, instance);
    for instance in &mut store.instances {
        instance.parent_index = instance.parent_index.map(place);
        let values = instance.properties.values_mut();
        for value in values.chain(instance.attributes.values_mut()) {
            place_references(value, &place);
        }
    }
    true
}

/// A large store is verified a range of rows at a time, with neither copy
/// whole in memory. Whatever Studio holds afterwards, that verification says
/// what the whole documents say, and the store it settles holds what theirs
/// holds: every instance under the files' id, with Studio's values, the
/// files' value of a field the push left pending, and the files' viewport
/// camera.
#[test]
fn a_pushed_store_verified_by_its_rows_is_verified_as_its_whole_documents_verify_it() {
    use crate::editor::types::PendingImportFields;
    use crate::tests::support::{SimRng, run_seeds};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (by_changed, reordered) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let (
        verified,
        refused,
        with_pending,
        with_camera,
        settled,
        left_out_verified,
        left_out_refused,
    ) = (
        AtomicUsize::new(0),
        AtomicUsize::new(0),
        AtomicUsize::new(0),
        AtomicUsize::new(0),
        AtomicUsize::new(0),
        AtomicUsize::new(0),
        AtomicUsize::new(0),
    );
    run_seeds(300, |seed, _| {
        let mut rng = SimRng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let mut files = changed_instances_store(&mut rng);
        // A reference by an id alone, as a store holds one whose path nobody
        // recorded.
        if rng.below(3) == 0 {
            for instance in &mut files.instances {
                if let Some(pointer) = instance
                    .properties
                    .get_mut("Pointer")
                    .and_then(Value::as_object_mut)
                {
                    pointer.remove("pathSegments");
                    pointer.remove("pathOrdinals");
                }
            }
        }
        let files = files;
        // Studio before the push: a place of its own, or the files' store
        // with a few other values.
        let mut before = files.clone();
        if rng.below(2) == 0 {
            before
                .instances
                .truncate(1 + usize::from(files.instances[1].class_name == "Camera"));
            before.instances[0]
                .properties
                .insert("Gravity".into(), json!(50.0));
        } else {
            for _ in 0..1 + rng.below(3) {
                change_an_instance(&mut rng, &mut before);
            }
        }
        // Studio after the push: the files' instances under ids and
        // UniqueIds of its own.
        let mut after = files.clone();
        let own_ids = rng.below(4) != 0;
        let renamed = after
            .instances
            .iter()
            .enumerate()
            .map(|(index, instance)| {
                let id = if own_ids && instance.settings_id.starts_with("debug:") {
                    format!("debug:9_{}", 300 + index)
                } else {
                    instance.settings_id.clone()
                };
                (instance.settings_id.clone(), id)
            })
            .collect::<HashMap<_, _>>();
        let placed = after
            .instances
            .iter()
            .map(|instance| renamed[&instance.settings_id].clone())
            .collect::<Vec<_>>();
        for (index, instance) in after.instances.iter_mut().enumerate() {
            instance
                .settings_id
                .clone_from(&renamed[&instance.settings_id]);
            // Studio states by an id a reference the files state by the
            // place of its instance.
            if rng.below(5) == 0
                && let Some(place) = instance
                    .properties
                    .get("Target")
                    .and_then(|target| target.get("instanceIndex"))
                    .and_then(Value::as_u64)
                && let Some(id) = placed.get(place as usize - 1)
            {
                instance
                    .properties
                    .insert("Target".into(), json!({"_type": "Ref", "settingsId": id}));
            }
            if instance.properties.contains_key("UniqueId") && rng.below(3) != 0 {
                instance.properties.insert(
                    "UniqueId".into(),
                    json!({"_type": "UniqueId", "value": format!("{:024x}{:08x}", 11, index + 1)}),
                );
            }
            // A reference by an id names the instance under Studio's id.
            if let Some(pointer) = instance.properties.get_mut("Pointer")
                && let Some(id) = pointer.get("settingsId").and_then(Value::as_str)
                && let Some(own) = renamed.get(id)
            {
                pointer["settingsId"] = json!(own);
            }
        }
        let mut pending = Vec::new();
        let mut left_out = None;
        let kind = rng.below(10);
        let last = after.instances.len() - 1;
        match kind {
            // The capture left out a value the files spell out: the one a
            // new instance of the class holds, or another.
            9 => {
                let index = 1 + rng.below(last);
                if let Some(value) = after.instances[index].properties.remove("Transparency") {
                    let same = rng.below(3) != 0;
                    let held = if same { value } else { json!(0.0625) };
                    let class_name = &files.instances[index].class_name;
                    let values = NewInstanceValues::knowing(class_name, "Transparency", held);
                    left_out = Some((values, same));
                }
            }
            // One value is another.
            0 => {
                after.instances[1 + rng.below(last)]
                    .properties
                    .insert("Transparency".into(), json!(0.875));
            }
            // A field the push reported pending is not there yet.
            1 | 2 | 8 => {
                let index = 1 + rng.below(last);
                let unique = files
                    .instances
                    .iter()
                    .filter(|other| {
                        other.parent_index == files.instances[index].parent_index
                            && other.name == files.instances[index].name
                    })
                    .count()
                    == 1;
                if unique
                    && files.instances[index].parent_index == Some(0)
                    && let Some(value) = after.instances[index].properties.remove("Transparency")
                {
                    pending.push(PendingImportFields {
                        service: "Workspace".into(),
                        settings_id: (kind == 1)
                            .then(|| files.instances[index].settings_id.clone()),
                        class_name: files.instances[index].class_name.clone(),
                        path_segments: vec![
                            "Workspace".into(),
                            files.instances[index].name.clone(),
                        ],
                        path_ordinals: vec![1, 1],
                        properties: Map::from_iter([("Transparency".to_string(), value)]),
                    });
                }
            }
            // An instance is missing.
            3 => {
                let removed = after.instances.len() - 1;
                if after
                    .instances
                    .iter()
                    .all(|instance| instance.parent_index != Some(removed))
                {
                    after.instances.pop();
                }
            }
            // The viewport camera holds what Studio shows.
            4 | 5 => {
                if let Some(camera) = after
                    .instances
                    .iter_mut()
                    .find(|instance| instance.class_name == "Camera")
                {
                    camera.properties.insert("FieldOfView".into(), json!(33.0));
                }
            }
            // Studio still holds a value the files no longer state.
            7 => {
                let index = 1 + rng.below(last);
                if let Some(held) = before.instances.iter_mut().find(|instance| {
                    instance.settings_id == files.instances[index].settings_id
                        && instance.properties.contains_key("Anchored")
                }) {
                    held.properties.insert("Reflectance".into(), json!(0.5));
                    after.instances[index]
                        .properties
                        .insert("Reflectance".into(), json!(0.5));
                }
            }
            // Two instances hold each other's values.
            6 => {
                let (left, right) = (1 + rng.below(last), 1 + rng.below(last));
                if left != right {
                    let (left_values, right_values) = (
                        after.instances[left].properties.clone(),
                        after.instances[right].properties.clone(),
                    );
                    after.instances[left].properties = right_values;
                    after.instances[right].properties = left_values;
                }
            }
            _ => {}
        }
        let ahead = 1 + usize::from(files.instances[1].class_name == "Camera");
        let moved = rng.below(3) == 0 && holds_last_child_ahead(&mut after, ahead);
        let path = PathBuf::from("src/Workspace/__roblox_sync_settings.renium");
        let entry = |document: &SettingsBytecode| {
            encode_settings_bytecode(document)
                .map(SnapshotEntry::file)
                .map_err(|error| format!("{error:#}"))
        };
        let (Ok(desired), Ok(observed), Ok(studio)) =
            (entry(&files), entry(&after), entry(&before))
        else {
            return Ok(());
        };
        let snapshot = |entry: &SnapshotEntry| ProjectSnapshot {
            entries: PathMap::from([(path.clone(), entry.clone())]),
        };
        let (project, held) = (snapshot(&desired), snapshot(&studio));
        let paths = project_replacement_paths(&project, &held);
        // Studio's copy from before whole, or read by the instances the
        // push changed.
        let read = if seed % 3 == 0 {
            StoresRead::ChangedOfBoth
        } else {
            StoresRead::Whole
        };
        let prepared = || {
            let mut prepared = HashMap::new();
            prepare_project_replacement_from(&project, &held, &paths, &mut prepared, read)
                .map_err(|error| format!("prepare: {error:#}"))?;
            Ok::<_, String>(
                prepared
                    .remove(&path)
                    .map(|change| PreparedPushVerification {
                        previous: change.previous,
                        desired: (seed % 2 == 0).then(|| Arc::new(change.current)),
                    }),
            )
        };
        let settle = rng.below(4) != 0 && read == StoresRead::Whole;
        let changed_alone = !settle
            && pending.is_empty()
            && prepared()?.is_some_and(|prepared| {
                crate::settings::equivalence::holds_unread_instances(&prepared.previous)
            });
        // A store the push asked nothing of: Studio held it as the files do.
        let unasked = settle && seed % 5 == 4;
        let outcome = |whole_documents: bool| {
            let prepared = if unasked {
                None
            } else {
                let Some(mut prep) = prepared()? else {
                    return Ok(None);
                };
                if !whole_documents {
                    let both_sparse = prep
                        .desired
                        .as_deref()
                        .is_some_and(crate::settings::equivalence::holds_unread_instances)
                        && crate::settings::equivalence::holds_unread_instances(&prep.previous);
                    // An import of the whole service keeps of Studio's copy
                    // what outlasts it, which always is small.
                    let kept = prep.previous.instances.len();
                    let small_previous =
                        kept < super::verify::rows::MIN_ROWS || kept < before.instances.len();
                    if !both_sparse && !small_previous && seed % 2 == 1 {
                        None
                    } else if !both_sparse && small_previous {
                        prep.desired = None;
                        Some(prep)
                    } else {
                        Some(prep)
                    }
                } else {
                    Some(prep)
                }
            };
            super::verify::settings_delta_outcome(
                &path,
                (
                    if unasked { &desired } else { &studio },
                    &desired,
                    &observed,
                ),
                prepared,
                (&pending, left_out.as_ref().map(|(values, _)| values)),
                (settle, whole_documents),
            )
            .map(Some)
            .map_err(|error| format!("{error:#}"))
        };
        let (by_rows, whole) = (outcome(false), outcome(true));
        let (by_rows, whole) = match (by_rows, whole) {
            (Ok(Some(by_rows)), Ok(Some(whole))) => (by_rows, whole),
            (Ok(None), Ok(None)) => return Ok(()),
            (Err(by_rows), Err(whole)) if by_rows == whole => return Ok(()),
            (by_rows, whole) => {
                return Err(format!(
                    "by rows {:?}, whole {:?}",
                    by_rows.map(|outcome| outcome.map(|outcome| outcome.0)),
                    whole.map(|outcome| outcome.map(|outcome| outcome.0))
                ));
            }
        };
        if by_rows.0 != whole.0 {
            return Err(format!(
                "by rows the store says {:?}, whole it says {:?}",
                by_rows.0, whole.0
            ));
        }
        match (&left_out, whole.0.is_some()) {
            (Some((_, true)), false) => left_out_verified.fetch_add(1, Ordering::Relaxed),
            (Some((_, false)), true) => left_out_refused.fetch_add(1, Ordering::Relaxed),
            _ => 0,
        };
        if changed_alone {
            by_changed.fetch_add(1, Ordering::Relaxed);
        }
        if whole.0.is_some() {
            refused.fetch_add(1, Ordering::Relaxed);
        } else {
            verified.fetch_add(1, Ordering::Relaxed);
            if moved {
                reordered.fetch_add(1, Ordering::Relaxed);
            }
            if !pending.is_empty() {
                with_pending.fetch_add(1, Ordering::Relaxed);
            }
            if matches!(kind, 4 | 5) {
                with_camera.fetch_add(1, Ordering::Relaxed);
            }
        }
        match (by_rows.1, whole.1) {
            (Some(by_rows), Some(whole)) => {
                let document = |bytes: Vec<u8>| {
                    settings_document(Some(&SnapshotEntry::file(bytes)))
                        .map_err(|error| format!("{error:#}"))
                };
                let (by_rows, whole) = (document(by_rows)?, document(whole)?);
                if let Some(index) = (0..whole.instances.len().max(by_rows.instances.len()))
                    .find(|&index| by_rows.instances.get(index) != whole.instances.get(index))
                {
                    return Err(format!(
                        "settled by rows, instance {index} is\n{:?}\nand settled whole it is\n{:?}",
                        by_rows.instances.get(index),
                        whole.instances.get(index)
                    ));
                }
                settled.fetch_add(1, Ordering::Relaxed);
            }
            (None, None) => {}
            (by_rows, whole) => {
                return Err(format!(
                    "by rows a store is settled: {}, whole: {}",
                    by_rows.is_some(),
                    whole.is_some()
                ));
            }
        }
        Ok(())
    });
    if std::env::var_os("RENIUM_SIM_SEED").is_none() {
        let counts = [
            &verified,
            &refused,
            &with_pending,
            &with_camera,
            &settled,
            &left_out_verified,
            &left_out_refused,
            &by_changed,
        ]
        .map(|count| count.load(Ordering::Relaxed));
        let reordered = reordered.load(Ordering::Relaxed);
        assert!(reordered >= 10, "{reordered} verified in another order");
        let unprepared = super::verify::rows::UNPREPARED.load(Ordering::Relaxed);
        assert!(
            unprepared >= 10,
            "{unprepared} verified without a copy from before"
        );
        assert!(
            counts[0] >= 80
                && counts[1] >= 20
                && counts[2] >= 3
                && counts[3] >= 10
                && counts[4] >= 60
                && counts[5] >= 1
                && counts[6] >= 1
                && counts[7] >= 8,
            "{} judged from the instances the push changed, verified {} ({} with a pending field, {} with another viewport camera, {} settled, {} with a value the capture left out), refused {} ({} for a value the capture left out)",
            counts[7],
            counts[0],
            counts[2],
            counts[3],
            counts[4],
            counts[5],
            counts[1],
            counts[6]
        );
    }
}

/// Studio holds two namesakes in the other order behind a terrain of its
/// own, and the value a push asked of one of them did not arrive: read by
/// its rows, the store is refused as its whole documents refuse it.
#[test]
fn a_lost_write_among_reordered_namesakes_is_refused_by_rows() {
    let store = |rows: &[(&str, &str, f64, f64)]| {
        let mut instances = vec![SettingsBytecodeInstance::new(
            "debug:0".into(),
            "Workspace".into(),
            "Workspace".into(),
            None,
        )];
        for (index, (name, class, transparency, reflectance)) in rows.iter().enumerate() {
            let id = format!("debug:{}", index + 1);
            let mut instance =
                SettingsBytecodeInstance::new(id, (*name).into(), (*class).into(), Some(0));
            if *class == "Part" {
                let values = &mut instance.properties;
                values.insert("Transparency".into(), json!(transparency));
                values.insert("Reflectance".into(), json!(reflectance));
            }
            instances.push(instance);
        }
        let document = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances,
        };
        SnapshotEntry::file(encode_settings_bytecode(&document).unwrap())
    };
    let terrain = ("Terrain", "Terrain", 0.0, 0.0);
    let before = store(&[("A", "Part", 0.0, 0.25), ("A", "Part", 0.5, 0.75), terrain]);
    let files = store(&[("A", "Part", 0.5, 0.25), ("A", "Part", 0.5, 0.75), terrain]);
    let after = store(&[terrain, ("A", "Part", 0.5, 0.75), ("A", "Part", 0.0, 0.25)]);
    let path = PathBuf::from("src/Workspace/__roblox_sync_settings.renium");
    let snapshot = |entry: &SnapshotEntry| ProjectSnapshot {
        entries: PathMap::from([(path.clone(), entry.clone())]),
    };
    let (project, held) = (snapshot(&files), snapshot(&before));
    let paths = project_replacement_paths(&project, &held);
    let outcome = |whole_documents: bool| {
        let mut prepared = HashMap::new();
        prepare_project_replacement_from(&project, &held, &paths, &mut prepared, StoresRead::Whole)
            .unwrap();
        let change = prepared.remove(&path).unwrap();
        let prepared = PreparedPushVerification {
            previous: change.previous,
            desired: None,
        };
        super::verify::settings_delta_outcome(
            &path,
            (&before, &files, &after),
            Some(prepared),
            (&[], None),
            (false, whole_documents),
        )
        .unwrap()
        .0
    };
    let (by_rows, whole) = (outcome(false), outcome(true));
    assert!(whole.is_some(), "the whole documents verify a lost write");
    assert_eq!(by_rows, whole);
}

/// A pull answered from a baseline writes no sourcemap for the services it
/// does not capture, so it answers only while the sourcemap is the one the
/// last pull on the baseline left. A push of script sources keeps that
/// sourcemap where Studio holds them byte for byte; one of a store or of
/// other files does not, nor does a settlement that kept files back.
#[test]
fn a_baseline_answers_a_pull_only_while_the_sourcemap_is_as_its_pull_left_it() -> Result<()> {
    let root = crate::tests::support::temp_dir("sourcemap-as-left");
    let sourcemap = PathBuf::from("sourcemap.json");
    fs::write(root.join(&sourcemap), b"{\"name\":\"left\"}")?;
    let mut published = crate::snapshot::export::PublishedProjectChanges::default();
    let kept = Box::new(PathMap::from([(
        sourcemap.clone(),
        crate::snapshot::export::file_publish_state(b"{\"name\":\"kept\"}"),
    )]));
    assert!(
        settled_sourcemap(&published, Some(kept.clone())) == Some(kept),
        "a pull that wrote no sourcemap keeps the record it had"
    );
    published.publish_paths = vec![PathBuf::from("src"), sourcemap.clone()];
    published.settled =
        crate::snapshot::export::collect_publish_hashes(&root, std::slice::from_ref(&sourcemap))?;
    let (module, store) = (
        PathBuf::from("src/ReplicatedStorage/Module.luau"),
        crate::system::files::service_settings_path(Path::new("src/ReplicatedStorage")),
    );
    let project = |module_bytes: &[u8], store_bytes: &[u8]| ProjectSnapshot {
        entries: PathMap::from([
            (module.clone(), SnapshotEntry::file(module_bytes.to_vec())),
            (store.clone(), SnapshotEntry::file(store_bytes.to_vec())),
        ]),
    };
    let mut held = VerifiedFullPush {
        connections: Vec::new(),
        input: Value::Null,
        project: project(b"return 1", b"store"),
        paths: vec![PathBuf::from("src")],
        proof: Value::Null,
        expires: Instant::now(),
        sourcemap: settled_sourcemap(&published, None),
        pulled: None,
        left: LeftAlone::default(),
        held_back: None,
        relay: None,
    };
    assert!(held.sourcemap.is_some() && sourcemap_as_left(&root, &held)?);
    let verified = |inexact: u64| Map::from_iter([("sourceInexact".to_string(), json!(inexact))]);
    let exact = verified(0);
    assert!(sourcemap_after_push(&held, &project(b"return 2", b"store"), &exact) == held.sourcemap);
    assert!(
        sourcemap_after_push(&held, &project(b"return 2\n", b"store"), &verified(1)).is_none(),
        "Studio holds the script without the file's final line break"
    );
    assert!(sourcemap_after_push(&held, &project(b"return 2", b"store"), &Map::new()).is_none());
    assert!(sourcemap_after_push(&held, &held.project, &Map::new()) == held.sourcemap);
    assert!(sourcemap_after_push(&held, &project(b"return 1", b"renamed"), &exact).is_none());
    let mut added = project(b"return 1", b"store");
    added.entries.insert(
        PathBuf::from("src/ReplicatedStorage/Other.luau"),
        SnapshotEntry::file(b"return 3"),
    );
    assert!(sourcemap_after_push(&held, &added, &exact).is_none());
    let pulled = super::import_settle::pulled_sourcemap;
    assert!(pulled(&published) == held.sourcemap);
    published.preserved.push(module.clone());
    assert!(pulled(&published).is_none(), "a file kept back");
    published.preserved.clear();
    published.read_only_links_restored.push(json!({}));
    assert!(pulled(&published).is_none(), "a link restored");
    published.read_only_links_restored.clear();
    published.studio_overrides.insert(module.clone(), None);
    assert!(pulled(&published).is_none(), "a Studio override kept");
    fs::write(root.join(&sourcemap), b"{\"name\":\"edited\"}")?;
    assert!(!sourcemap_as_left(&root, &held)?);
    sourcemap_made_anew(&root, b"{\"name\":\"edited\"}");
    assert!(
        sourcemap_as_left(&root, &held)?,
        "Renium made it anew from the files"
    );
    fs::remove_file(root.join(&sourcemap))?;
    assert!(!sourcemap_as_left(&root, &held)?);
    held.sourcemap = None;
    assert!(!sourcemap_as_left(&root, &held)?);
    Ok(())
}

#[test]
fn a_store_new_to_the_baseline_still_gets_first_pairing_review() {
    let baseline = file_snapshot(&[("src/Other/Existing.luau", b"return 1")]);
    let mut editor_doc = twin_document();
    twin_add(&mut editor_doc, 0, "Thing", "Folder", json!({}));
    editor_doc.instances[1]
        .attributes
        .insert("Author".into(), json!("files"));
    let mut studio_doc = editor_doc.clone();
    studio_doc.instances[1].attributes.clear();
    let editor = workspace_store_snapshot(editor_doc);
    let studio = workspace_store_snapshot(studio_doc);
    let (_, fresh_conflicts) =
        merge_snapshots(None, &editor, &studio, ConflictPreference::None).unwrap();
    assert!(
        !fresh_conflicts.is_empty(),
        "control must require first-pairing review"
    );
    let (merged, retained_conflicts) =
        merge_snapshots(Some(&baseline), &editor, &studio, ConflictPreference::None).unwrap();
    let merged_doc = settings_document(merged.entries.values().next()).unwrap();
    assert!(
        !retained_conflicts.is_empty(),
        "retained baseline accepted conflicting new scope without review: fresh={fresh_conflicts:?}, merged attributes={:?}",
        merged_doc.instances[1].attributes
    );
}

#[test]
fn a_store_new_to_the_baseline_reports_class_mismatches() {
    let baseline = file_snapshot(&[("src/Other/Existing.luau", b"return 1")]);
    let mut editor_doc = twin_document();
    twin_add(&mut editor_doc, 0, "Thing", "Folder", json!({}));
    let mut studio_doc = twin_document();
    twin_add(&mut studio_doc, 0, "Thing", "Part", json!({}));
    studio_doc.instances[1].settings_id = "observed-thing".into();
    let editor = workspace_store_snapshot(editor_doc);
    let studio = workspace_store_snapshot(studio_doc);
    let (_, fresh_conflicts) =
        merge_snapshots(None, &editor, &studio, ConflictPreference::None).unwrap();
    assert!(
        !fresh_conflicts.is_empty(),
        "control must require first-pairing review"
    );
    let (merged, retained_conflicts) =
        merge_snapshots(Some(&baseline), &editor, &studio, ConflictPreference::None).unwrap();
    let merged_doc = settings_document(merged.entries.values().next()).unwrap();
    assert!(
        !retained_conflicts.is_empty(),
        "retained baseline silently merged class mismatch: fresh={fresh_conflicts:?}, classes={:?}",
        merged_doc
            .instances
            .iter()
            .map(|i| &i.class_name)
            .collect::<Vec<_>>()
    );
}

#[test]
fn in_place_edits_preserve_observed_paths_through_reordered_duplicate_ancestors() {
    let node = |id: &str, name: &str, class: &str, parent| {
        SettingsBytecodeInstance::new(id.into(), name.into(), class.into(), parent)
    };
    let mut desired = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![
            node("root", "Workspace", "Workspace", None),
            node("a", "Lampost", "Model", Some(0)),
            node("b", "Lampost", "Model", Some(0)),
            node("light-a", "Light", "Model", Some(1)),
            node("light-b", "Light", "Model", Some(2)),
            node("we", "we", "Shirt", Some(3)),
        ],
    };
    let mut observed = desired.clone();
    // Studio states an empty address under its other name. A reset of that
    // one after the write would empty the first again.
    observed.instances[5]
        .properties
        .insert("ShirtTemplateContent".into(), json!(""));
    desired.instances[5]
        .properties
        .insert("ShirtTemplate".into(), json!("rbxassetid://1"));
    observed.instances.swap(1, 2);
    observed.instances[3].parent_index = Some(2);
    observed.instances[4].parent_index = Some(1);
    desired.instances[5]
        .attributes
        .insert("Changed".into(), json!(true));
    let mut plan = ReconcilePushPlan::default();
    append_aligned_settings_push_plan(
        Path::new("instances/Workspace.renium"),
        &desired,
        &observed,
        &mut plan,
    )
    .unwrap();
    assert_eq!(plan.target_settings_ids, ["Workspace/we"]);
    assert!((plan.property_removals.iter()).all(|row| row.reset_properties.is_empty()));
    let key = |id: &str| ("Workspace".to_string(), id.to_string());
    assert!(plan.in_place_instances.contains(&key("we")));
    assert_eq!(plan.previous_paths[&key("we")].path_ordinals, [1, 2, 1, 1]);
    assert_eq!(plan.previous_paths[&key("a")].path_ordinals, [1, 2]);
    assert_eq!(
        plan.previous_paths[&key("light-a")].path_ordinals,
        [1, 2, 1]
    );
    assert!(
        !plan.previous_paths.contains_key(&key("light-b")),
        "Do not traverse unrelated subtrees for a small edit"
    );
}

#[test]
fn incremental_editor_plan_uses_persisted_ids_for_duplicate_siblings() {
    let path = PathBuf::from("src/Workspace/__roblox_sync_settings.renium");
    let root = SettingsBytecodeInstance {
        settings_id: "1".to_string(),
        name: "Workspace".to_string(),
        class_name: "Workspace".to_string(),
        parent_index: None,
        properties: Map::new(),
        attributes: Map::new(),
    };
    let duplicate = |index: usize| SettingsBytecodeInstance {
        settings_id: format!("debug:{index}"),
        name: "Duplicate".to_string(),
        class_name: "StringValue".to_string(),
        parent_index: Some(0),
        properties: Map::from_iter([("Value".to_string(), json!(index.to_string()))]),
        attributes: Map::new(),
    };
    let package_link = SettingsBytecodeInstance {
        settings_id: "debug:package-link".to_string(),
        name: "PackageLink".to_string(),
        class_name: "PackageLink".to_string(),
        parent_index: Some(0),
        properties: Map::from_iter([("PackageContent".to_string(), json!("rbxassetid://1"))]),
        attributes: Map::new(),
    };
    let mut previous_instances = Vec::with_capacity(4_098);
    previous_instances.push(root.clone());
    previous_instances.extend((0..4_096).map(duplicate));
    previous_instances.push(package_link.clone());
    let previous_document = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: previous_instances,
    };
    let mut current_document = previous_document.clone();
    current_document.instances[1_001]
        .properties
        .insert("Value".to_string(), json!("changed"));
    current_document.instances.remove(2_001);
    current_document.instances.push(SettingsBytecodeInstance {
        settings_id: "debug:new".to_string(),
        ..duplicate(4_096)
    });

    let snapshot = |document: &SettingsBytecode| ProjectSnapshot {
        entries: [(
            path.clone(),
            SnapshotEntry::file(encode_settings_bytecode(document).unwrap()),
        )]
        .into_iter()
        .collect(),
    };
    let previous = snapshot(&previous_document);
    let current = snapshot(&current_document);
    let prepared =
        prepare_editor_settings_changes(&previous, &current, std::slice::from_ref(&path)).unwrap();
    let plan = reconciliation_push_plan_for_paths_with_prepared_settings(
        &previous,
        &current,
        &HashSet::from_iter([path.clone()]),
        &prepared,
        false,
        false,
    )
    .unwrap();

    assert_eq!(plan.changed_paths, vec![path]);
    assert_eq!(
        plan.target_settings_ids,
        ["Workspace/debug:1000", "Workspace/debug:new"]
    );
    assert_eq!(plan.instance_deletes.len(), 1);
    assert_eq!(plan.instance_deletes[0].instances.len(), 1);
    assert_eq!(
        plan.instance_deletes[0].instances[0].settings_id,
        "debug:2000"
    );
}

#[test]
fn prepared_full_push_reuses_the_same_duplicate_and_reference_mapping() {
    let root =
        SettingsBytecodeInstance::new("root".into(), "Workspace".into(), "Workspace".into(), None);
    let mut first = SettingsBytecodeInstance::new(
        "first".into(),
        "Duplicate".into(),
        "StringValue".into(),
        Some(0),
    );
    first.properties.insert("Value".into(), json!("first"));
    let mut second = first.clone();
    second.settings_id = "second".into();
    second.properties.insert("Value".into(), json!("second"));
    let mut pointer = SettingsBytecodeInstance::new(
        "pointer".into(),
        "Pointer".into(),
        "ObjectValue".into(),
        Some(0),
    );
    pointer
        .properties
        .insert("Value".into(), json!({"_type":"Ref","settingsId":"first"}));
    let mut desired = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![root, first, second, pointer],
    };
    let mut observed = desired.clone();
    observed.instances.swap(1, 2);
    observed.instances[1].settings_id = "debug:second".into();
    observed.instances[2].settings_id = "debug:first".into();
    observed.instances[3].properties.insert(
        "Value".into(),
        json!({"_type":"Ref","settingsId":"debug:first"}),
    );
    desired.instances[0]
        .attributes
        .insert("Revision".into(), json!(1));
    let path = PathBuf::from("src/Workspace/__roblox_sync_settings.renium");
    let snapshot = |doc: &SettingsBytecode| ProjectSnapshot {
        entries: PathMap::from([(
            path.clone(),
            SnapshotEntry::file(encode_settings_bytecode(doc).unwrap()),
        )]),
    };
    let studio = snapshot(&observed);
    let project = snapshot(&desired);
    let mut prepared = HashMap::new();
    let paths =
        snapshot_differences_prepared(&project, &studio, Some(&mut prepared), false).unwrap();
    assert_eq!(paths, snapshot_differences(&project, &studio).unwrap());
    assert_eq!(prepared.len(), 1);
    let change = &prepared[&path];
    assert_eq!(change.previous.instances[1].settings_id, "second");
    assert_eq!(change.previous.instances[2].settings_id, "first");
    assert_eq!(
        change.previous.instances[3].properties["Value"]["settingsId"],
        "first"
    );
    let expected = reconciliation_push_plan_for_paths_with_prepared_settings(
        &studio,
        &project,
        &paths,
        &HashMap::new(),
        false,
        false,
    )
    .unwrap();
    let actual = reconciliation_push_plan_for_paths_with_prepared_settings(
        &studio, &project, &paths, &prepared, false, false,
    )
    .unwrap();
    assert_eq!(actual.changed_paths, expected.changed_paths);
    assert_eq!(actual.target_settings_ids, expected.target_settings_ids);
    assert_eq!(
        actual.recreated_settings_ids,
        expected.recreated_settings_ids
    );
    assert_eq!(
        serde_json::to_value(&actual.instance_deletes).unwrap(),
        serde_json::to_value(&expected.instance_deletes).unwrap()
    );
    assert_eq!(
        serde_json::to_value(&actual.property_removals).unwrap(),
        serde_json::to_value(&expected.property_removals).unwrap()
    );
}

#[test]
fn new_duplicate_names_with_different_values_are_not_guessed() {
    let (base, editor, mut studio) = new_branch_fixture();
    studio.instances[1]
        .properties
        .insert("Text".to_string(), json!("studio"));
    let mut duplicate = studio.instances[1].clone();
    duplicate.settings_id = "duplicate".to_string();
    studio.instances.push(duplicate);
    let before = encode_settings_bytecode(&studio).unwrap();
    let error = align_new_instance_ids(&base, &editor, &mut studio).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Ambiguous new duplicate instances")
    );
    assert_eq!(encode_settings_bytecode(&studio).unwrap(), before);
}

#[test]
fn new_duplicates_in_a_different_sibling_order_pair_by_their_data() {
    let (base, editor, mut studio) = new_branch_fixture();
    let mut editor = editor;
    let border = |id: &str, x: f64| {
        let mut part = SettingsBytecodeInstance::new(
            id.to_string(),
            "Border".to_string(),
            "Part".to_string(),
            Some(0),
        );
        part.properties.insert(
            "Size".to_string(),
            json!({"_type":"Vector3","x":x,"y":1.0,"z":1.0}),
        );
        part
    };
    editor.instances.push(border("left", 1.0));
    editor.instances.push(border("middle", 2.0));
    editor.instances.push(border("right", 3.0));
    studio.instances.push(border("s3", 3.0));
    studio.instances.push(border("s1", 1.0));
    studio.instances.push(border("s2", 2.0));
    align_new_instance_ids(&base, &editor, &mut studio).unwrap();
    let id_of = |x: f64| {
        studio
            .instances
            .iter()
            .find(|i| i.name == "Border" && i.properties["Size"]["x"] == json!(x))
            .unwrap()
            .settings_id
            .clone()
    };
    assert_eq!(id_of(1.0), "left");
    assert_eq!(id_of(2.0), "middle");
    assert_eq!(id_of(3.0), "right");
}

#[test]
fn extra_new_duplicates_on_one_side_are_additions_once_the_rest_pair_by_data() {
    let border = |id: &str, x: f64| {
        let mut part = SettingsBytecodeInstance::new(
            id.to_string(),
            "Border".to_string(),
            "Part".to_string(),
            Some(0),
        );
        part.properties.insert(
            "Size".to_string(),
            json!({"_type":"Vector3","x":x,"y":1.0,"z":1.0}),
        );
        part
    };
    let (base, mut editor, mut studio) = new_branch_fixture();
    editor.instances.push(border("left", 1.0));
    editor.instances.push(border("right", 2.0));
    studio.instances.push(border("extra", 9.0));
    studio.instances.push(border("s2", 2.0));
    studio.instances.push(border("s1", 1.0));
    align_new_instance_ids(&base, &editor, &mut studio).unwrap();
    let id_of = |x: f64| {
        studio
            .instances
            .iter()
            .find(|i| i.name == "Border" && i.properties["Size"]["x"] == json!(x))
            .unwrap()
            .settings_id
            .clone()
    };
    assert_eq!(id_of(1.0), "left");
    assert_eq!(id_of(2.0), "right");
    assert_eq!(id_of(9.0), "extra");

    let (base, mut editor, mut studio) = new_branch_fixture();
    editor.instances.push(border("left", 1.0));
    editor.instances.push(border("changed", 2.0));
    studio.instances.push(border("s1", 1.0));
    studio.instances.push(border("s2", 3.0));
    let error = align_new_instance_ids(&base, &editor, &mut studio).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Ambiguous new duplicate instances")
    );
}

#[test]
fn children_follow_a_new_parent_paired_with_a_reordered_sibling() {
    let (base, mut editor, mut studio) = new_branch_fixture();
    let part = |id: &str, x: f64| {
        let mut part = SettingsBytecodeInstance::new(
            id.to_string(),
            "Part".to_string(),
            "Part".to_string(),
            Some(0),
        );
        part.properties.insert(
            "Size".to_string(),
            json!({"_type":"Vector3","x":x,"y":1.0,"z":1.0}),
        );
        part
    };
    let texture = |id: &str, parent: usize, r: f64| {
        let mut texture = SettingsBytecodeInstance::new(
            id.to_string(),
            "Texture".to_string(),
            "Texture".to_string(),
            Some(parent),
        );
        texture.properties.insert(
            "Color3".to_string(),
            json!({"_type":"Color3","r":r,"g":1.0,"b":1.0}),
        );
        texture
    };
    let editor_first = editor.instances.len();
    editor.instances.push(part("first", 1.0));
    editor.instances.push(part("second", 2.0));
    editor
        .instances
        .push(texture("first-texture", editor_first, 1.0));
    editor
        .instances
        .push(texture("second-texture", editor_first + 1, 0.5));
    let studio_first = studio.instances.len();
    studio.instances.push(part("s2", 2.0));
    studio.instances.push(part("s1", 1.0));
    studio
        .instances
        .push(texture("s2-texture", studio_first, 0.5));
    studio
        .instances
        .push(texture("s1-texture", studio_first + 1, 1.0));
    align_new_instance_ids(&base, &editor, &mut studio).unwrap();
    let id_of = |name: &str, r: f64| {
        studio
            .instances
            .iter()
            .find(|i| i.name == name && i.properties["Color3"]["r"] == json!(r))
            .unwrap()
            .settings_id
            .clone()
    };
    assert_eq!(id_of("Texture", 1.0), "first-texture");
    assert_eq!(id_of("Texture", 0.5), "second-texture");
}

#[test]
fn matched_new_property_conflicts_do_not_become_copies() {
    let (base, mut editor, mut studio) = new_branch_fixture();
    editor.instances[1]
        .properties
        .insert("Text".to_string(), json!("editor"));
    studio.instances[1]
        .properties
        .insert("Text".to_string(), json!("studio"));
    align_new_instance_ids(&base, &editor, &mut studio).unwrap();
    let mut conflicts = ConflictLog::new(ConflictPreference::None);
    let merged = merge_reconciliation_settings_documents(
        Path::new("instances/StarterGui.renium"),
        [&base, &editor, &studio],
        &Default::default(),
        &mut conflicts,
        &HashSet::new(),
        &HashSet::new(),
    );
    assert_eq!(
        merged
            .instances
            .iter()
            .filter(|i| i.name == "ShiftLockButton")
            .count(),
        1
    );
    assert!(
        conflicts
            .open()
            .iter()
            .any(|c| c.field.as_deref() == Some("Text"))
    );
}

#[test]
fn aligning_new_instances_keeps_the_ids_of_references_into_other_services() {
    // Studio numbers a folder `2` that the files added as `fresh`.
    let baseline = workspace_with_outside_holder(&[], None);
    let editor = workspace_with_outside_holder(&[("fresh", "A", "Folder")], None);
    let mut studio = workspace_with_outside_holder(&[("2", "A", "Folder")], Some("holder"));
    align_new_instance_ids(&baseline, &editor, &mut studio).unwrap();
    assert_eq!(studio.instances[1].settings_id, "fresh");
    assert_eq!(*held_reference(&studio), outside_reference_to_id_2());
}

#[test]
fn a_first_pairing_keeps_the_ids_of_references_into_other_services() {
    let mut editor = workspace_with_outside_holder(&[("fresh", "A", "Folder")], Some("holder"));
    let mut studio = workspace_with_outside_holder(&[("2", "A", "Folder")], Some("studio-holder"));
    let mut conflicts = ConflictLog::new(ConflictPreference::None);
    align_first_pairing(
        Path::new("instances/Workspace.renium"),
        &mut editor,
        &mut studio,
        &mut Default::default(),
        &mut conflicts,
    );
    assert!(conflicts.open().is_empty(), "{:?}", conflicts.open());
    assert_eq!(studio.instances[1].settings_id, "fresh");
    assert_eq!(*held_reference(&studio), outside_reference_to_id_2());
}

#[test]
fn first_pairing_twins_changed_group_keeps_every_positional_slot() {
    let mut editor = twin_document();
    for value in ["A", "B", "C"] {
        twin_add(
            &mut editor,
            0,
            "NotGlass",
            "StringValue",
            json!({"Value":value}),
        );
    }
    let mut studio = twin_observation(&editor);
    studio.instances[1]
        .properties
        .insert("Value".into(), json!("edited"));
    let resolved = pairing::twins::resolve(&editor, &studio);
    assert_eq!(resolved.partners, vec![Some(0), Some(1), Some(2), Some(3)]);
    let conflicts = twin_align(&mut editor, &mut studio);
    assert!(
        conflicts
            .iter()
            .any(|conflict| conflict.contains("ambiguous duplicate")),
        "{conflicts:?}"
    );
    assert_twin_ids_unique(&studio);
}

#[test]
fn target_ownership_ends_with_the_live_pair() {
    let coordinator = Coordinator::default();
    let first = PairIdentity {
        experience: "experience".to_string(),
        project: "first".to_string(),
        fingerprint: "first-fingerprint".to_string(),
        game_id: Some(1),
        place_id: Some(2),
        local_file: None,
    };
    let second = PairIdentity {
        project: "second".to_string(),
        fingerprint: "second-fingerprint".to_string(),
        ..first.clone()
    };

    assert_eq!(coordinator.claim_target(&first), None);
    assert_eq!(coordinator.claim_target(&second), Some("first".to_string()));

    coordinator.release_target(&first.pair_key());

    assert_eq!(coordinator.claim_target(&second), None);
}

#[test]
fn a_stripped_package_link_stays_in_studio_on_the_first_comparison() {
    let root = crate::tests::support::temp_dir("stripped-link-comparison");
    let _cleanup = OnDrop::new(|| {
        crate::project::storage::forget(&root);
        let _ = fs::remove_dir_all(&root);
    });
    crate::tests::support::write_packed_link_project(&root);
    config::load_project(Some(&root.join("renium.project.jsonc")), None).unwrap();
    let _selection = crate::app::context::select_automation_for_thread(
        None,
        root.join("renium.project.jsonc"),
        None,
    );
    let scopes = [PathBuf::from("instances"), PathBuf::from("src")];
    let editor = capture_snapshot(&root, &scopes).unwrap();
    let store = PathBuf::from("instances/ReplicatedStorage.renium");
    let mut captured = settings_document(editor.entries.get(&store)).unwrap();
    captured
        .instances
        .push(crate::tests::support::settings_instance(
            "studio:link",
            "PackageLink",
            "PackageLink",
            Some(1),
        ));
    let mut studio = ProjectSnapshot::default();
    studio.entries.insert(
        store.clone(),
        SnapshotEntry::file(encode_settings_bytecode(&captured).unwrap()),
    );
    let links_in = |snapshot: &ProjectSnapshot| {
        settings_document(snapshot.entries.get(&store))
            .unwrap()
            .instances
            .iter()
            .filter(|instance| instance.class_name == "PackageLink")
            .count()
    };
    let (merged, _) = merge_snapshots(None, &editor, &studio, ConflictPreference::None).unwrap();
    assert_eq!(
        links_in(&merged),
        1,
        "control: the raw capture pulls the link into the store"
    );

    pack_read_only_link_scripts(&root, &root.join("src"), &editor, &mut studio).unwrap();
    assert_eq!(links_in(&studio), 0);
    let (merged, conflicts) =
        merge_snapshots(None, &editor, &studio, ConflictPreference::None).unwrap();
    assert!(conflicts.is_empty(), "{conflicts:?}");
    assert_eq!(links_in(&merged), 0);

    let package = root.join("links").join("shared.renium");
    let mut linked = SettingsBytecode::read_file(&package).unwrap();
    linked
        .instances
        .push(crate::tests::support::settings_instance(
            "editor:link",
            "PackageLink",
            "PackageLink",
            Some(0),
        ));
    linked.write_file(&package).unwrap();
    let mut kept = ProjectSnapshot::default();
    kept.entries.insert(
        store.clone(),
        SnapshotEntry::file(encode_settings_bytecode(&captured).unwrap()),
    );
    pack_read_only_link_scripts(&root, &root.join("src"), &editor, &mut kept).unwrap();
    assert_eq!(
        links_in(&kept),
        1,
        "a package that carries its own link keeps Studio's in the capture"
    );
}

#[test]
fn a_weld_studio_replaced_with_a_rigid_constraint_is_not_put_back() {
    use super::pairing::{drop_joints_studio_migrated, give_joints_studio_replaced};
    let document = |joint: Option<(&str, &str)>| {
        let mut instances = vec![
            SettingsBytecodeInstance::new(
                "ws".into(),
                "Workspace".into(),
                "Workspace".into(),
                None,
            ),
            SettingsBytecodeInstance::new("hat".into(), "Hat".into(), "Accessory".into(), Some(0)),
            SettingsBytecodeInstance::new("handle".into(), "Handle".into(), "Part".into(), Some(1)),
            SettingsBytecodeInstance::new(
                "mesh".into(),
                "Mesh".into(),
                "SpecialMesh".into(),
                Some(2),
            ),
        ];
        if let Some((class, name)) = joint {
            instances.push(SettingsBytecodeInstance::new(
                name.to_lowercase(),
                name.into(),
                class.into(),
                Some(2),
            ));
        }
        SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances,
        }
    };
    let mut editor = document(Some(("Weld", "AccessoryWeld")));
    drop_joints_studio_migrated(
        &mut editor,
        &document(Some(("RigidConstraint", "AccessoryRigidConstraint"))),
    );
    assert_eq!(
        editor,
        document(None),
        "Studio replaced the weld while loading"
    );

    let mut editor = document(Some(("Weld", "AccessoryWeld")));
    drop_joints_studio_migrated(&mut editor, &document(None));
    assert_eq!(
        editor,
        document(Some(("Weld", "AccessoryWeld"))),
        "a deleted weld is a Studio edit"
    );

    let mut editor = document(Some(("Weld", "AccessoryWeld")));
    let mut both = document(Some(("RigidConstraint", "AccessoryRigidConstraint")));
    both.instances.push(SettingsBytecodeInstance::new(
        "weld".into(),
        "AccessoryWeld".into(),
        "Weld".into(),
        Some(2),
    ));
    drop_joints_studio_migrated(&mut editor, &both);
    assert_eq!(
        editor,
        document(Some(("Weld", "AccessoryWeld"))),
        "Studio still holds the weld"
    );

    for joint in [("Weld", "Joint"), ("Folder", "AccessoryWeld")] {
        let mut editor = document(Some(joint));
        drop_joints_studio_migrated(
            &mut editor,
            &document(Some(("RigidConstraint", "AccessoryRigidConstraint"))),
        );
        assert_eq!(
            editor,
            document(Some(joint)),
            "only the accessory weld is migrated"
        );
    }

    let mut editor = document(Some(("Weld", "AccessoryWeld")));
    editor.instances[1].name = "Cap".into();
    let before = editor.clone();
    drop_joints_studio_migrated(
        &mut editor,
        &document(Some(("RigidConstraint", "AccessoryRigidConstraint"))),
    );
    assert_eq!(
        editor, before,
        "another accessory's constraint says nothing"
    );

    for (duplicate_editor, duplicate_studio) in [(true, false), (false, true), (true, true)] {
        let mut editor = document(Some(("Weld", "AccessoryWeld")));
        let mut studio = document(Some(("RigidConstraint", "AccessoryRigidConstraint")));
        for (document, duplicate) in [
            (&mut editor, duplicate_editor),
            (&mut studio, duplicate_studio),
        ] {
            if duplicate {
                let parent = document.instances.len();
                document.instances.push(SettingsBytecodeInstance::new(
                    "second-hat".into(),
                    "Hat".into(),
                    "Accessory".into(),
                    Some(0),
                ));
                document.instances.push(SettingsBytecodeInstance::new(
                    "second-handle".into(),
                    "Handle".into(),
                    "Part".into(),
                    Some(parent),
                ));
            }
        }
        let before = editor.clone();
        drop_joints_studio_migrated(&mut editor, &studio);
        assert_eq!(
            editor, before,
            "a same-named accessory is not proof of migration"
        );
    }

    let files = document(Some(("Weld", "AccessoryWeld")));
    for (joint, replaced) in [
        (Some(("RigidConstraint", "AccessoryRigidConstraint")), true),
        (None, false),
        (Some(("RigidConstraint", "Joint")), false),
    ] {
        let before = document(joint);
        let mut studio = before.clone();
        assert_eq!(
            give_joints_studio_replaced(&files, &mut studio),
            replaced,
            "a pushed weld that Studio holds as {joint:?}"
        );
        let given = studio.instances.split_off(before.instances.len());
        assert_eq!(studio, before);
        assert_eq!(given, files.instances[4..][..usize::from(replaced)]);
    }
}

fn held_reference(document: &SettingsBytecode) -> &Value {
    &document
        .instances
        .iter()
        .find(|instance| instance.name == "Holder")
        .unwrap()
        .properties["Value"]
}

/// A reference to ReplicatedStorage.Target, which is `2` in its store, as
/// some instance of Workspace is in the tests below: stores number their
/// instances alike.
fn outside_reference_to_id_2() -> Value {
    json!({
        "_type": "Ref",
        "settingsId": "2",
        "pathSegments": ["ReplicatedStorage", "Target"],
        "pathOrdinals": [1, 1],
    })
}

/// The comparison's packing as one call: the enforcement built for the
/// operation, then the fold.
fn pack_read_only_link_scripts(
    root: &Path,
    src_root: &Path,
    editor: &ProjectSnapshot,
    studio: &mut ProjectSnapshot,
) -> Result<()> {
    match packing_link_enforcement(root, src_root)? {
        Some(enforcement) => pack_read_only_link_scripts_with(&enforcement, root, editor, studio),
        None => Ok(()),
    }
}

/// A Workspace store of `children`, by (id, name, class), with a Holder
/// that refers to ReplicatedStorage.Target when `holder` gives its id.
fn workspace_with_outside_holder(
    children: &[(&str, &str, &str)],
    holder: Option<&str>,
) -> SettingsBytecode {
    let instance = reference_merge_instance;
    let outside = outside_reference_to_id_2();
    let mut instances = vec![instance("ws", "Workspace", "Workspace", None, None)];
    instances.extend(
        children
            .iter()
            .map(|(id, name, class_name)| instance(id, name, class_name, Some(0), None)),
    );
    instances
        .extend(holder.map(|id| instance(id, "Holder", "ObjectValue", Some(0), Some(&outside))));
    SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances,
    }
}

/// A script is never passed over where its file is gone, whatever its name.
#[test]
fn a_store_may_have_scripts_at_the_files_of_its_scripts_alone() -> Result<()> {
    use crate::tests::support::{settings_document, settings_instance};
    let long = "Long".repeat(60);
    let names = [
        "Main",
        "main",
        "Main",
        "init",
        "Init.server",
        "A.server",
        "Bad:Name?",
        "con",
        "",
        "Dot.",
        "\u{dc}n\u{ef}",
        "Back\\slash",
        &long,
        &long,
    ];
    let mut rows = vec![
        settings_instance("root", "ReplicatedStorage", "ReplicatedStorage", None),
        settings_instance("holder", "Holder", "ModuleScript", Some(0)),
        settings_instance("held", "Held", "Script", Some(1)),
    ];
    rows.extend(names.iter().enumerate().map(|(at, name)| {
        let class = ["ModuleScript", "Script", "LocalScript"][at % 3];
        settings_instance(format!("id-{at}"), *name, class, Some(at % 2))
    }));
    let count = rows.len() - 1;
    let document = settings_document(rows);
    let folder = Path::new("src/ReplicatedStorage");
    let path = folder.join(crate::system::files::SERVICE_SETTINGS_FILE_NAME);
    let store = SnapshotEntry::file(encode_settings_bytecode(&document)?);
    let may_have =
        |file: &PathBuf| super::merge::may_have_scripts_at(&path, &store, std::iter::once(&file));
    let files = super::merge::source_paths_by_settings_index(&document, &path)?;
    let files = files.into_iter().flatten().collect::<Vec<_>>();
    assert_eq!(files.len(), count);
    for file in &files {
        assert!(may_have(file)?, "{}", file.display());
    }
    for other in ["Other.luau", "Holder/Gone.luau"] {
        assert!(!may_have(&folder.join(other))?, "{other}");
    }
    Ok(())
}

#[test]
fn work_that_studio_changed_under_goes_once_more_and_no_other() {
    let changed = "Studio changed Workspace during native export; retry the sync";
    for (answers, tells, runs) in [
        (vec![Some(changed), None], None, 2),
        (vec![Some(changed), Some(changed), None], None, 3),
        (
            vec![Some("Studio is not open"), None],
            Some("Studio is not open"),
            1,
        ),
        (vec![None, None], None, 1),
    ] {
        let mut answers = answers.into_iter();
        let count = answers.len();
        let told = retry_where_studio_changed(|| match answers.next().unwrap() {
            Some(error) => Err(anyhow::anyhow!(error).context("Failed to read the place")),
            None => Ok(()),
        });
        let told = told.err().map(|error| error.root_cause().to_string());
        assert_eq!((told.as_deref(), count - answers.len()), (tells, runs));
    }
}

#[test]
fn what_studio_computes_anew_by_itself_is_no_value_it_lost() {
    use super::verify::verification_values_equal;
    let frame = |x: f64, turned: f64| json!({"_type": "CFrame", "components": [x, 2.0, 3.0, 1.0, turned, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]});
    let speed = |x: f64| json!({"_type": "Vector3", "x": x, "y": 0.0, "z": 0.0});
    let pack = |id: &str| json!(id);
    for (class, name, sent, held, is_kept) in [
        (
            "Part",
            "CFrame",
            frame(1.0, 0.0),
            frame(1.0005, 0.00005),
            true,
        ),
        ("Part", "CFrame", frame(1.0, 0.0), frame(1.01, 0.0), false),
        ("Part", "CFrame", frame(1.0, 0.0), frame(1.0, 0.001), false),
        (
            "Part",
            "AssemblyLinearVelocity",
            speed(1.0),
            speed(9.0),
            true,
        ),
        (
            "Attachment",
            "AssemblyLinearVelocity",
            speed(1.0),
            speed(9.0),
            false,
        ),
        ("Part", "Size", speed(1.0), speed(9.0), false),
        ("PackageLink", "ModifiedState", json!(0), json!(2), true),
        ("PackageLink", "Name", json!("a"), json!("b"), false),
        (
            "SurfaceAppearance",
            "TexturePack",
            pack("rbxassetid://1"),
            pack("rbxassetid://2"),
            true,
        ),
        (
            "SurfaceAppearance",
            "TexturePack",
            pack("rbxassetid://1"),
            pack(""),
            false,
        ),
        ("Folder", "TexturePack", pack("a"), pack("b"), false),
        (
            "Part",
            "PivotOffset",
            frame(1.0, 0.0),
            frame(1.0005, 0.00005),
            false,
        ),
    ] {
        let equal = verification_values_equal(true, class, name, Some(&sent), Some(&held));
        assert_eq!(equal, is_kept, "{class}.{name}: {sent} and {held}");
    }
}

/// Studio takes no new shape for a union it has, so that is made anew with all
/// that stands in it. One right below a service keeps its place.
#[test]
fn a_union_of_another_shape_is_made_anew_with_what_stands_in_it() -> Result<()> {
    use crate::tests::support::{settings_document, settings_instance};
    let store = |shape: &str, text: &str, moved_to: usize| {
        let mut rows = vec![
            settings_instance("root", "Workspace", "Workspace", None),
            settings_instance("box", "Box", "Folder", Some(0)),
            settings_instance("lens", "Lens", "UnionOperation", Some(1)),
            settings_instance("text", "Text", "StringValue", Some(2)),
            settings_instance("hold", "Hold", "Weld", Some(2)),
            settings_instance("moved", "Moved", "Folder", Some(moved_to)),
            settings_instance("near", "Near", "Folder", Some(1)),
            settings_instance("same", "Same", "UnionOperation", Some(1)),
            settings_instance("top", "Top", "UnionOperation", Some(0)),
        ];
        for (row, name, value) in [
            (2, "AssetId", shape),
            (3, "Value", text),
            (7, "Name2", shape),
            (8, "AssetId", shape),
        ] {
            rows[row].properties.insert(name.into(), json!(value));
        }
        settings_document(rows)
    };
    let (files, studio) = (store("bent", "new", 1), store("flat", "old", 2));
    let mut plan = ReconcilePushPlan::default();
    let path = Path::new("instances/Workspace.renium");
    super::push_plan::append_aligned_settings_push_plan(path, &files, &studio, &mut plan)?;
    let sent = ["lens", "text", "hold", "moved", "same", "top"];
    assert_eq!(
        plan.target_settings_ids,
        sent.map(|id| format!("Workspace/{id}"))
    );
    let mut made = plan.recreated_settings_ids.iter().collect::<Vec<_>>();
    made.sort();
    assert_eq!(made, ["hold", "lens", "text"]);
    let deletes = plan
        .instance_deletes
        .iter()
        .flat_map(|change| &change.instances);
    let deleted = deletes.map(|row| row.settings_id.as_str());
    assert_eq!(deleted.collect::<Vec<_>>(), ["lens"]);
    let joints = plan
        .removed_joints
        .iter()
        .map(|joint| joint.settings_id.as_deref());
    assert_eq!(joints.collect::<Vec<_>>(), [Some("hold")]);
    Ok(())
}

/// What a push names of Studio has the identity that Studio's own copy gave it,
/// where that copy is the one the plan was made from.
#[test]
fn a_plan_names_what_studio_has_by_the_identities_of_its_copy() -> Result<()> {
    use crate::editor::types::{EditorInstanceChange, EditorInstanceDescriptor};
    use crate::tests::support::{settings_document, settings_instance};
    let path = PathBuf::from("instances/Workspace.renium");
    let store = |ids: [&str; 3], name: &str| {
        settings_document(vec![
            settings_instance(ids[0], "Workspace", "Workspace", None),
            settings_instance(ids[1], name, "Folder", Some(0)),
            settings_instance(ids[2], "Gone", "Folder", Some(0)),
        ])
    };
    for (name, is_same) in [("Kept", true), ("Another", false)] {
        let captured = store(["debug:1", "debug:2", "debug:3"], name);
        let bytes = encode_settings_bytecode(&captured)?;
        let studio = ProjectSnapshot {
            entries: PathMap::from([(path.clone(), SnapshotEntry::file(bytes))]),
        };
        let previous = store(["root", "kept", "gone"], "Kept");
        let current = previous.clone();
        let change = PreparedEditorSettingsChange { previous, current };
        let mut plan = ReconcilePushPlan::default();
        for service in ["Workspace", "Lighting"] {
            let (key, place) = (
                (service.to_string(), "kept".to_string()),
                Default::default(),
            );
            plan.previous_paths.insert(key, place);
            plan.instance_deletes.push(EditorInstanceChange {
                mode: "deleteInstances".into(),
                service: service.into(),
                allow_deletes: false,
                instances: vec![EditorInstanceDescriptor {
                    settings_id: "gone".into(),
                    ..Default::default()
                }],
                preserve_instances: Vec::new(),
            });
        }
        let prepared = HashMap::from([(path.clone(), change)]);
        super::push_plan::attach_capture_identities(&mut plan, &studio, &prepared)?;
        let known = |service: &str| {
            let key = (service.to_string(), "kept".to_string());
            plan.previous_identities.get(&key).map(String::as_str)
        };
        let deleted = plan
            .instance_deletes
            .iter()
            .map(|change| change.instances[0].previous_settings_id.as_deref());
        let named = |id: &'static str| is_same.then_some(id);
        assert_eq!(
            [known("Workspace"), known("Lighting")],
            [named("debug:2"), None]
        );
        assert_eq!(deleted.collect::<Vec<_>>(), [named("debug:3"), None]);
    }
    Ok(())
}

type Across<'a> = &'a [(&'a str, &'a str, &'a str, usize)];

fn across_stores(stores: [(&str, Across<'_>); 3]) -> ProjectSnapshot {
    let entries = stores.map(|(service, rows)| {
        // A capture gives every service this id.
        let root = crate::tests::support::settings_instance("1", service, service, None);
        let rows = (rows.iter()).map(|(id, name, class, above)| {
            crate::tests::support::settings_instance(*id, *name, *class, Some(*above))
        });
        let rows = [root].into_iter().chain(rows).collect();
        let document = crate::tests::support::settings_document(rows);
        let path = format!("src/{service}/__roblox_sync_settings.renium");
        let store = encode_settings_bytecode(&document).unwrap();
        (PathBuf::from(path), SnapshotEntry::file(store))
    });
    ProjectSnapshot {
        entries: entries.into_iter().collect(),
    }
}

const TOOL: (&str, &str, &str, usize) = ("tool", "Tool", "ModuleScript", 0);
const SHELF: (&str, &str, &str, usize) = ("shelf", "Shelf", "Folder", 0);
const BOX: (&str, &str, &str, usize) = ("box", "Box", "Folder", 0);

#[test]
fn what_studio_moved_counts_where_the_files_changed_where_it_was() -> Result<()> {
    let side = |a: Across<'_>, b: Across<'_>, c: Across<'_>| {
        across_stores([
            ("ReplicatedStorage", a),
            ("ServerStorage", b),
            ("Workspace", c),
        ])
    };
    let last = side(&[TOOL, SHELF], &[BOX], &[]);
    let moved = side(&[SHELF], &[BOX, TOOL], &[]);
    let made = ("made", "Made", "Folder", 0);
    for (what, studio, files, counts) in [
        (
            "edited",
            &moved,
            side(&[TOOL, SHELF, made], &[BOX], &[]),
            [true, false],
        ),
        (
            "elsewhere",
            &moved,
            side(&[TOOL, SHELF], &[BOX], &[made]),
            [false, false],
        ),
        ("removed", &moved, side(&[SHELF], &[BOX], &[]), [true, true]),
        (
            "moved too",
            &moved,
            side(&[SHELF], &[BOX, TOOL], &[]),
            [true, false],
        ),
        (
            "another removed",
            &moved,
            side(&[TOOL], &[BOX], &[]),
            [true, false],
        ),
        (
            "new below the removed",
            &side(&[TOOL, SHELF, ("new", "New", "Folder", 2)], &[], &[]),
            side(&[TOOL], &[BOX], &[]),
            [false, false],
        ),
    ] {
        let sides = SnapshotSides {
            baseline: Some(&last),
            editor: &files,
            studio,
            paired: None,
            aligned: None,
            lost: &[],
            circles: &[],
            beside: None,
        };
        let found = [false, true].map(|beside| moves_across::studio_moved(&sides, beside));
        let [alone, beside] = found;
        assert_eq!([alone?, beside?], counts, "{what}");
    }
    Ok(())
}

/// Each store of a place opened from its file can number its instances on its
/// own: one id in two stores is no instance that stands twice.
#[test]
fn stores_that_share_ids_merge_where_nobody_moved_anything() -> Result<()> {
    use crate::tests::support::{settings_document, settings_instance};
    let side = |roots: [&str; 2], below: [&[(&str, &str)]; 2]| {
        let services = ["ReplicatedStorage", "ServerStorage"];
        let stores = services.into_iter().zip(roots).zip(below);
        let entries = stores.map(|((service, root), below)| {
            let root = settings_instance(root, service, service, None);
            let below = below.iter();
            let below = below.map(|(id, name)| settings_instance(*id, *name, "Folder", Some(0)));
            let document = settings_document([root].into_iter().chain(below).collect());
            let store = encode_settings_bytecode(&document).unwrap();
            let path = format!("src/{service}/__roblox_sync_settings.renium");
            (PathBuf::from(path), SnapshotEntry::file(store))
        });
        ProjectSnapshot {
            entries: entries.collect(),
        }
    };
    let (home, hall, mine) = (("2", "Home"), ("2", "Hall"), ("mine", "Mine"));
    let (lamp, room) = (("3", "Lamp"), ("3", "Room"));
    for (what, last, studio, files) in [
        (
            "the services",
            side(["storage", "1"], [&[("home", "Home")], &[("hall", "Hall")]]),
            side(["1", "shared"], [&[("home", "Home")], &[("hall", "Hall")]]),
            side(
                ["storage", "1"],
                [&[("home", "Home")], &[("hall", "Hall"), mine]],
            ),
        ),
        (
            "what they hold",
            side(["1", "1"], [&[home], &[hall, room]]),
            side(["1", "shared"], [&[home, lamp], &[hall, room]]),
            side(["1", "1"], [&[home], &[hall, room, mine]]),
        ),
        (
            "one that is new in each",
            side(["storage", "1"], [&[("home", "Home")], &[("hall", "Hall")]]),
            side(
                ["1", "shared"],
                [&[("home", "Home"), lamp], &[("hall", "Hall")]],
            ),
            side(
                ["storage", "1"],
                [&[("home", "Home")], &[("hall", "Hall"), room]],
            ),
        ),
    ] {
        let sides = SnapshotSides {
            baseline: Some(&last),
            editor: &files,
            studio: &studio,
            paired: None,
            aligned: None,
            lost: &[],
            circles: &[],
            beside: None,
        };
        assert!(moves_across::studio_moved(&sides, false)?, "{what}");
        let merged = merge_snapshot_sides(&sides, ConflictPreference::None.into(), None);
        let (merged, asked, _) = merged.with_context(|| what.to_string())?;
        assert!(asked.is_empty(), "{what}: {asked:?}");
        let names = |project: &ProjectSnapshot| -> Result<BTreeSet<String>> {
            let mut names = BTreeSet::new();
            for entry in project.entries.values() {
                if let SnapshotEntry::File(store) = entry {
                    let store = SettingsBytecode::decode_structure(store)?;
                    names.extend(store.instances.into_iter().map(|row| row.name));
                }
            }
            Ok(names)
        };
        let expected = names(&studio)?.union(&names(&files)?).cloned().collect();
        assert_eq!(names(&merged)?, expected, "{what}");
    }
    Ok(())
}

/// The files moved a script to another service and another one took its place:
/// a pull names Studio's, which still stands there, after that one.
#[test]
fn a_script_gets_the_name_it_had_where_another_took_its_place_in_the_files() -> Result<()> {
    let root = crate::tests::support::temp_dir("named-as-last");
    let side = |a: Across<'_>, b: Across<'_>| {
        let none: Across<'_> = &[];
        across_stores([
            ("ReplicatedStorage", a),
            ("ServerStorage", b),
            ("Workspace", none),
        ])
    };
    let copy = ("copy", "Tool", "ModuleScript", 0);
    let before = side(&[TOOL, SHELF], &[BOX]);
    let files = side(&[copy, SHELF], &[BOX, TOOL]);
    let mut last = SyncedFiles {
        path: root.join("state.pull.rmp"),
        ..Default::default()
    };
    let mut hashes = PathMap::default();
    for (path, entry) in &before.entries {
        let SnapshotEntry::File(bytes) = entry else {
            continue;
        };
        hashes.insert(path.clone(), last.keep(path, bytes.to_vec())?);
    }
    last.hashes = Arc::new(hashes);
    let renamed_shelf = ("shelf", "Tool", "ModuleScript", 0);
    for (what, rows, named) in [
        ("alone", vec![copy, SHELF], vec!["tool", "shelf"]),
        (
            "beside its own",
            vec![copy, SHELF, ("tool", "Kept", "ModuleScript", 0)],
            vec!["copy", "shelf", "tool"],
        ),
        ("another known one", vec![renamed_shelf], vec!["shelf"]),
    ] {
        let mut studio = side(&rows, &[BOX]);
        let changed = moves_across::name_moved_as_last(&mut studio, &files, &last)?;
        let store = PathBuf::from("src/ReplicatedStorage/__roblox_sync_settings.renium");
        let document = settings_document(studio.entries.get(&store)).unwrap();
        let ids = document.instances[1..].iter().map(|row| &*row.settings_id);
        assert_eq!(ids.collect::<Vec<_>>(), named, "{what}");
        assert_eq!(changed.contains(&store), what == "alone", "{what}");
    }
    Ok(())
}

/// A script file that the lost store comes back with goes with its script, one
/// that the files have anyway stays.
#[test]
fn what_another_store_took_leaves_a_lost_one_with_the_files_given_back() -> Result<()> {
    let none: Across<'_> = &[];
    let script = PathBuf::from("src/ReplicatedStorage/Tool.luau");
    let side = |a: Across<'_>, b: Across<'_>| {
        let mut side = across_stores([
            ("ReplicatedStorage", a),
            ("ServerStorage", b),
            ("Workspace", none),
        ]);
        let text = SnapshotEntry::file(b"return 1".to_vec());
        side.entries.insert(script.clone(), text);
        side
    };
    let last = side(&[TOOL, SHELF], &[BOX]);
    let lost = [PathBuf::from(
        "src/ReplicatedStorage/__roblox_sync_settings.renium",
    )];
    for came_back in [true, false] {
        let mut files = side(&[TOOL, SHELF], &[BOX, TOOL]);
        let went = lost_stores::leave_what_moved(&mut files, &last, &lost, &|_| came_back)?;
        assert!(went.contains(&script), "{went:?}");
        assert_eq!(files.entries.contains_key(&script), !came_back);
        let store = settings_document(files.entries.get(&lost[0])).unwrap();
        let ids = store.instances[1..].iter().map(|row| &*row.settings_id);
        assert_eq!(ids.collect::<Vec<_>>(), ["shelf"]);
    }
    Ok(())
}

/// What the files have no more while a store is lost comes back into the service
/// it was in, and into no other.
#[test]
fn what_may_have_moved_into_a_lost_store_comes_back_where_it_was() -> Result<()> {
    let none: Across<'_> = &[];
    let inner = ("inner", "Inner", "Folder", 1);
    let services = ["ReplicatedStorage", "ServerStorage", "Workspace"];
    let path =
        |service: &str| PathBuf::from(format!("src/{service}/__roblox_sync_settings.renium"));
    for was_in in 0..2 {
        let side = |rows| {
            let mut stores = services.map(|service| (service, none));
            stores[was_in].1 = rows;
            across_stores(stores)
        };
        let stood = [BOX, inner];
        let (last, mut files) = (side(&stood), side(none));
        for lost in [1 - was_in, 2] {
            let lost = [path(services[lost])];
            common_state::with_what_may_have_moved(&mut files, [&last, &last], &lost, &|_| true)?;
            for (at, service) in services.iter().enumerate() {
                let store = settings_document(files.entries.get(path(service))).unwrap();
                let ids = store.instances[1..].iter().map(|row| &*row.settings_id);
                let stands: &[&str] = if at == was_in { &["box", "inner"] } else { &[] };
                assert_eq!(ids.collect::<Vec<_>>(), stands, "{service} {lost:?}");
            }
            files = side(none);
        }
    }
    Ok(())
}

#[test]
fn a_store_no_sync_had_comes_for_a_script_the_files_lost_and_for_no_other() -> Result<()> {
    let script = PathBuf::from("src/ReplicatedStorage/Tool.luau");
    let store = PathBuf::from("src/ReplicatedStorage/__roblox_sync_settings.renium");
    let mut studio = across_stores([
        ("ReplicatedStorage", &[TOOL, SHELF]),
        ("ServerStorage", &[]),
        ("Workspace", &[]),
    ]);
    let text = |text: &str| SnapshotEntry::file(text.as_bytes().to_vec());
    studio.entries.insert(script.clone(), text("return 1"));
    let differences = [store.clone(), script.clone()].into();
    for edited in [true, false] {
        let mut files = studio.clone();
        files.entries.remove(&store);
        files.entries.remove(&script);
        if edited {
            files.entries.insert(script.clone(), text("return 2"));
        }
        let given = lost_stores::with_stores_never_had(
            Path::new("src"),
            &|path| *path == *script,
            (&files, &studio),
            (&differences, &[]),
            &|_| true,
        )?;
        let stores = given.map(|(_, stores)| stores);
        assert_eq!(stores, (!edited).then(|| vec![store.clone()]));
    }
    Ok(())
}

#[test]
fn a_store_that_a_pull_left_names_what_moved_in_another_by_its_new_place() -> Result<()> {
    use crate::snapshot::export::{PublishEntryState, PublishedProjectChanges};
    use crate::tests::support::{settings_document, settings_instance};
    let moved = |name: &str| {
        encode_settings_bytecode(&settings_document(vec![
            settings_instance("root", "ReplicatedStorage", "ReplicatedStorage", None),
            settings_instance("moved", name, "Folder", Some(0)),
        ]))
    };
    let holder = |more: &[&str]| {
        let mut holder = settings_instance("holder", "Holder", "ObjectValue", Some(0));
        let place = json!({
            "_type": "Ref", "settingsId": "moved",
            "pathSegments": ["ReplicatedStorage", "Two"], "pathOrdinals": [1, 1],
        });
        holder.properties.insert("Value".into(), place);
        let root = settings_instance("root", "ServerStorage", "ServerStorage", None);
        let more = more.iter();
        let more = more.map(|name| settings_instance(*name, *name, "Folder", Some(0)));
        encode_settings_bytecode(&settings_document(
            [root, holder].into_iter().chain(more).collect(),
        ))
    };
    for (what, read, merged, edited, named) in [
        ("left and edited", false, false, true, true),
        ("left as it was", false, false, false, false),
        ("merged", true, true, true, true),
        ("taken and edited since", true, false, true, false),
    ] {
        let root = crate::tests::support::project_dir("stores-a-pull-left");
        let [target, referrer] = ["ReplicatedStorage", "ServerStorage"]
            .map(|service| service_settings_path(&Path::new("src").join(service)));
        let mut files = SyncedFiles {
            path: root.join("state.pull.rmp"),
            ..Default::default()
        };
        let held = files.keep(&referrer, holder(&[])?)?;
        let hashes = [
            (target.clone(), files.keep(&target, moved("Two")?)?),
            (referrer.clone(), held.clone()),
        ];
        files.hashes = Arc::new(hashes.into_iter().collect());
        let now = moved("Three")?;
        let on_disk = holder(if edited { &["Edited"] } else { &[] })?;
        for (path, bytes) in [(&target, &now), (&referrer, &on_disk)] {
            crate::system::files::atomic_write_file(&root.join(path), bytes)?;
        }
        let entry = |sha256: String| PublishEntryState::File { sha256, length: 1 };
        let mut pulled = PublishedProjectChanges {
            publish_paths: vec![target.clone()],
            settled: [(
                target.clone(),
                entry(crate::system::files::sha256_hex(&now)),
            )]
            .into(),
            ..Default::default()
        };
        if read {
            pulled.publish_paths.push(referrer.clone());
            pulled.settled.insert(referrer.clone(), entry(held.clone()));
        }
        if merged {
            pulled.both.insert(referrer.clone(), Some(held));
        }
        let both = settled_by_pull(&files, &root, &pulled)?;
        let Some(digest) = both.get(&referrer) else {
            assert!(!named, "{what}");
            continue;
        };
        let store = files
            .kept_as(&referrer, digest.as_deref().unwrap())
            .unwrap();
        let store = crate::settings::bytecode::decode_settings_bytecode(&store)?;
        let place = &store.instances[1].properties["Value"]["pathSegments"];
        assert_eq!(
            *place == json!(["ReplicatedStorage", "Three"]),
            named,
            "{what}"
        );
        assert_eq!(store.instances.len(), 2, "{what}");
    }
    Ok(())
}
