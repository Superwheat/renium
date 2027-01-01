use super::*;
use clap::Parser;

#[test]
fn temporary_import_roots_never_become_explorer_services() {
    let (root, _) = fixture();
    let _cleanup = crate::system::files::OnDrop::new(|| {
        let _ = fs::remove_dir_all(&root);
    });
    let stage = ".replicatedstorage.25104-5.renium-import";
    for name in [
        stage,
        ".serverstorage.25104-4.renium-import",
        ".workspace.25104-6.renium-import",
        ".custom",
        "user.renium-import",
    ] {
        fs::create_dir(root.join(name)).unwrap();
        fs::write(service_settings_path(&root.join(name)), "").unwrap();
    }
    let services = explorer_daemon_services(&root, &[]).unwrap();
    assert!(!services.iter().any(|name| is_import_stage_name(name)));
    assert!(services.iter().any(|name| name == ".custom"));
    assert!(services.iter().any(|name| name == "user.renium-import"));
    let mut state = ExplorerDaemonState::new(
        ExplorerDaemonArgs::try_parse_from([
            "ed",
            "--project-root",
            root.to_str().unwrap(),
            "--src",
            root.to_str().unwrap(),
        ])
        .unwrap(),
    )
    .unwrap();
    state.services.push(stage.into());
    state
        .service_states
        .insert(stage.into(), ExplorerServiceState::empty(stage));
    fs::remove_dir_all(root.join(stage)).unwrap();
    state.reload_services(&[stage.to_string()]).unwrap();
    assert!(!state.services.iter().any(|name| is_import_stage_name(name)));
    assert!(!state.service_states.contains_key(stage));
}

#[test]
fn revealing_opens_only_the_parents_and_a_corrupt_store_keeps_the_last_good_view() {
    let (root, _) = fixture();
    let _cleanup = crate::system::files::OnDrop::new(|| {
        let _ = fs::remove_dir_all(&root);
    });
    fs::create_dir(root.join("src")).unwrap();
    fs::rename(root.join("Workspace"), root.join("src/Workspace")).unwrap();
    fs::write(
        root.join("renium.project.jsonc"),
        r#"{"schemaVersion":1,"sourceRoot":"src"}"#,
    )
    .unwrap();
    let mut state = ExplorerDaemonState::new(
        ExplorerDaemonArgs::try_parse_from([
            "ed",
            "--project-root",
            root.to_str().unwrap(),
            "--src",
            "src",
        ])
        .unwrap(),
    )
    .unwrap();
    state.initialize().unwrap();
    let before = state.service_states["Workspace"]
        .document
        .as_ref()
        .unwrap()
        .instances
        .len();
    let closed = state.total_rows(ExplorerViewMode::Normal);
    let folder = state.reveal("Workspace:folder-7").unwrap();
    assert_eq!(state.total_rows(ExplorerViewMode::Normal), closed + 1000);
    assert_eq!(state.reveal("Workspace:script-7"), Some(folder + 1));
    assert_eq!(state.total_rows(ExplorerViewMode::Normal), closed + 1001);
    let version = state.snapshot_version;
    let file = service_settings_path(&root.join("src/Workspace"));
    let valid = fs::read(&file).unwrap();
    fs::write(&file, b"truncated").unwrap();
    assert!(ExplorerServiceState::load(&state.src_root, "Workspace").is_err());
    let error = state.reload_services(&["Workspace".into()]).unwrap_err();
    assert!(format!("{error:#}").contains("Workspace"), "{error:#}");
    assert_eq!(state.snapshot_version, version);
    assert_eq!(
        state.service_states["Workspace"]
            .document
            .as_ref()
            .unwrap()
            .instances
            .len(),
        before
    );
    fs::write(&file, valid).unwrap();
    assert!(
        state
            .reload_services(&["Workspace".into()])
            .unwrap()
            .is_empty()
    );
    assert!(state.snapshot_version > version);

    let mut document = SettingsBytecode::read_file(&file).unwrap();
    document.instances[2].name = "Renamed".into();
    let mut moved = document.instances.remove(4);
    document.instances.iter_mut().skip(4).for_each(|instance| {
        instance.parent_index = instance
            .parent_index
            .map(|parent| parent - usize::from(parent > 4));
    });
    document.write_file(&file).unwrap();
    moved.parent_index = Some(0);
    moved.settings_id = "given anew".into();
    let guid = ("ScriptGuid".into(), json!("{1}"));
    moved.properties.extend([guid]);
    let storage = root.join("src/ServerStorage");
    let root_instance = |name: &str| {
        SettingsBytecodeInstance::new("storage".into(), name.into(), name.into(), None)
    };
    SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![root_instance("ServerStorage"), moved],
    }
    .write_file(&service_settings_path(&storage))
    .unwrap();
    let services = ["Workspace".into(), "ServerStorage".into()];
    let of = |path: &str| state.src_root.join(path);
    let expected = [
        (
            of("Workspace/Folder0/Code.luau"),
            of("Workspace/Folder0/Renamed.luau"),
        ),
        (
            of("Workspace/Folder1/Code.luau"),
            of("ServerStorage/Code.luau"),
        ),
    ];
    assert_eq!(state.reload_services(&services).unwrap(), expected);

    let file = service_settings_path(&storage);
    let mut document = SettingsBytecode::read_file(&file).unwrap();
    document.instances[1].name = "Later".into();
    document.instances[1].settings_id = "given again".into();
    document.write_file(&file).unwrap();
    let of = |path: &str| state.src_root.join(path);
    let expected = [(
        of("ServerStorage/Code.luau"),
        of("ServerStorage/Later.luau"),
    )];
    assert_eq!(state.reload_services(&services).unwrap(), expected);
}

#[test]
fn a_script_that_is_switched_off_is_shown_so() {
    let (root, mut document) = fixture();
    let _cleanup = crate::system::files::OnDrop::new(|| {
        let _ = fs::remove_dir_all(&root);
    });
    let kinds = [
        ("Script", "Enabled", false, true),
        ("LocalScript", "Disabled", true, true),
        ("Script", "Enabled", true, false),
        ("Folder", "Enabled", false, false),
    ];
    for (index, (class, property, value, _)) in (1..).zip(&kinds) {
        let instance = &mut document.instances[index];
        instance.class_name = (*class).into();
        instance.properties = [((*property).into(), json!(value))].into_iter().collect();
    }
    document
        .write_file(&service_settings_path(&root.join("Workspace")))
        .unwrap();
    let folder = root.to_str().unwrap();
    let args = ["ed", "--project-root", folder, "--src", folder];
    let args = ExplorerDaemonArgs::try_parse_from(args).unwrap();
    let mut state = ExplorerDaemonState::new(args).unwrap();
    state.initialize().unwrap();
    for (index, (class, property, value, off)) in (1..).zip(&kinds) {
        let mut rows = Vec::new();
        let service = &state.service_states["Workspace"];
        state.push_instance_row(&mut rows, service, index, 1, ExplorerViewMode::Normal);
        let flags = rows[0][7].as_u64().unwrap();
        let shown = flags & u64::from(EXPLORER_ROW_DISABLED) != 0;
        assert_eq!(shown, *off, "{class} {property}={value}");
    }
}

fn fixture() -> (PathBuf, SettingsBytecode) {
    let root = crate::system::files::create_unique_directory(
        &std::env::temp_dir(),
        "renium-explorer-test-",
    )
    .unwrap();
    let service_dir = root.join("Workspace");
    fs::create_dir_all(&service_dir).unwrap();
    let mut instances = vec![SettingsBytecodeInstance::new(
        "root".into(),
        "Workspace".into(),
        "Workspace".into(),
        None,
    )];
    for n in 0..1000 {
        let parent = instances.len();
        instances.push(SettingsBytecodeInstance::new(
            format!("folder-{n}"),
            format!("Folder{n}"),
            "Folder".into(),
            Some(0),
        ));
        instances.push(SettingsBytecodeInstance::new(
            format!("script-{n}"),
            "Code".into(),
            "ModuleScript".into(),
            Some(parent),
        ));
    }
    let document = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances,
    };
    document
        .write_file(&service_settings_path(&service_dir))
        .unwrap();
    (root, document)
}

#[test]
fn lazy_indexes_preserve_source_references_and_metadata_aliases() {
    let (root, mut document) = fixture();
    let _cleanup = crate::system::files::OnDrop::new(|| {
        let _ = fs::remove_dir_all(&root);
    });
    let service_dir = root.join("Workspace");
    let file = service_settings_path(&service_dir);
    let sources = build_editor_source_paths_by_index(&document, "Workspace", &service_dir);
    let script = sources[2].as_ref().unwrap();
    fs::create_dir_all(script.parent().unwrap()).unwrap();
    fs::write(script, "return 123").unwrap();
    document.instances[2]
        .properties
        .insert("Target".into(), json!({"_type":"Ref", "instanceIndex":2}));
    document.write_file(&file).unwrap();
    let args = BytecodeExplorerBatchArgs::try_parse_from([
        "bb", "-f", file.to_str().unwrap(), "-s", "Workspace", "-j",
        r#"[{"type":"instance","id":"script-0","fields":"Source,Target,f,canonical","output":"compact"}]"#,
        "-o", "full",
    ]).unwrap();
    let result = bytecode_explorer_batch_result(args).unwrap();
    let node = &result["results"][0];
    assert_eq!(node["props"]["Source"], "return 123");
    assert_eq!(node["props"]["Target"]["settingsId"], "folder-0");
    assert_eq!(
        node["props"]["Target"]["pathSegments"],
        json!(["Workspace", "Folder0"])
    );
    assert_eq!(node["canonicalSettingsId"], "script-0");
    assert_eq!(node["settingsFile"], json!(file));
}

#[test]
fn a_read_leaves_out_what_the_engine_makes_and_what_is_only_bytes() {
    let payload = json!({"_type": "SharedString", "base64": "AAAA"});
    for (name, value, hidden) in [
        ("MeshSize", json!([1, 2, 3]), true),
        ("VertexCount", json!(3), true),
        ("UnscaledVolume", json!(1.5), true),
        ("UniqueId", json!("1"), true),
        ("HistoryId", json!("1"), true),
        ("PhysicalConfigData", payload, true),
        ("Size", json!([1, 2, 3]), false),
        ("Anchored", json!(true), false),
    ] {
        assert_eq!(hidden_by_default(name, &value), hidden, "{name}");
    }
}
