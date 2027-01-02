use super::*;
use crate::app::output::capture_json_output;
use crate::cli::{
    BridgeConnectionArgs, LinkAddArgs, LinkApplyArgs, LinkDeletePackageArgs, LinkMoveTargetArgs,
    LinkPackArgs, LinkStatusArgs, LinkTargetArgs, ProjectSourceArgs, PushEditorChangesArgs,
};
use crate::editor::document::read_editor_service_settings;
use crate::editor::paths::build_editor_source_paths_by_index;
use crate::editor::sync::collect_editor_changes;
use crate::settings::EXTERNAL_SOURCE_MARKER;
use crate::tests::support::{project_dir, settings_document, settings_instance, temp_dir};

#[path = "pull_tests.rs"]
pub(super) mod pull_tests;

fn test_link_apply_args(dir: &Path) -> LinkApplyArgs {
    LinkApplyArgs {
        project: ProjectSourceArgs {
            project_root: dir.to_path_buf(),
            src_root: PathBuf::from("src"),
        },
        manifest: PathBuf::from("renium-link.json"),
        link: None,
        check: false,
        force_targets: false,
        force_target: Vec::new(),
        offline: true,
        strict: false,
        git_path: "git".into(),
        wally_path: "wally".into(),
        cache_dir: None,
        experience: false,
        shared_consumer: false,
        pretty: false,
    }
}

fn link_target_args(service: &str, path: &str) -> LinkTargetArgs {
    LinkTargetArgs {
        service: Some(service.into()),
        path_segments_json: path.into(),
        path_ordinals_json: "[]".into(),
        writable: false,
    }
}

fn write_link_test_service(service_dir: &Path) {
    fs::create_dir_all(service_dir).unwrap();
    settings_document(vec![settings_instance(
        "root",
        "ReplicatedStorage",
        "ReplicatedStorage",
        None,
    )])
    .write_file(&service_settings_path(service_dir))
    .unwrap();
}

fn write_package_link_manifest(dir: &Path, service: &str, read_only: bool, targets: &[&str]) {
    write_link_manifest(
        &dir.join("renium-link.json"),
        &LinkManifest {
            version: LINK_MANIFEST_VERSION,
            cache_dir: None,
            links: vec![LinkEntry {
                id: "pkg".into(),
                read_only,
                source: LinkSource::Local {
                    path: "links/pkg.renium".into(),
                },
                targets: targets
                    .iter()
                    .map(|target| LinkTargetRef {
                        service: service.into(),
                        path: vec![service.into(), (*target).into()],
                        ords: Vec::new(),
                    })
                    .collect(),
            }],
            broken: Vec::new(),
        },
    )
    .unwrap();
}

fn test_link_status(dir: &Path) -> Value {
    capture_json_output(|| {
        link_status(LinkStatusArgs {
            project: ProjectSourceArgs {
                project_root: dir.to_path_buf(),
                src_root: "src".into(),
            },
            manifest: "renium-link.json".into(),
            cache_dir: None,
            experience: false,
            pretty: false,
        })
    })
    .unwrap()
}

#[test]
fn package_check_status_and_push_agree_on_external_sources_and_references() {
    let dir = project_dir("link-comparison");
    let src_root = dir.join("src");
    let service_dir = src_root.join("ReplicatedStorage");
    write_link_test_service(&service_dir);
    let store = service_settings_path(&service_dir);
    let mut document = SettingsBytecode::read_file(&store).unwrap();
    document
        .instances
        .push(settings_instance("other", "Other", "Folder", Some(0)));
    document.write_file(&store).unwrap();
    fs::create_dir_all(dir.join("links")).unwrap();
    let mut model = settings_instance("model", "Pkg", "Model", None);
    model.properties.insert(
        "PrimaryPart".into(),
        json!({"_type": "Ref", "instanceIndex": 1}),
    );
    let mut script = settings_instance("script", "Code", "ModuleScript", Some(0));
    script.properties.insert("Source".into(), json!("return 1"));
    settings_document(vec![
        model,
        settings_instance("part", "Part", "Part", Some(0)),
        script,
    ])
    .write_file(&dir.join("links/pkg.renium"))
    .unwrap();
    write_package_link_manifest(&dir, "ReplicatedStorage", true, &["First", "Second"]);
    link_apply(test_link_apply_args(&dir)).unwrap();
    let applied = fs::read(&store).unwrap();
    let again = capture_json_output(|| link_apply(test_link_apply_args(&dir))).unwrap();
    assert_eq!(again["changedPaths"], json!([]), "{again}");
    assert_eq!(fs::read(&store).unwrap(), applied);
    let check = || {
        let mut args = test_link_apply_args(&dir);
        args.check = true;
        capture_json_output(|| link_apply(args)).unwrap()
    };
    let push_args = || PushEditorChangesArgs {
        changed_paths: vec![store.clone()],
        ..PushEditorChangesArgs::new(
            ProjectSourceArgs {
                project_root: dir.clone(),
                src_root: "src".into(),
            },
            BridgeConnectionArgs::local(0.0),
        )
    };
    let push = || collect_editor_changes(&push_args());
    assert_eq!(check()["differenceCount"], json!(0));
    let status = test_link_status(&dir);
    assert_eq!(status["driftedTargets"], json!(0));
    assert_eq!(
        commands::link_lines(&dir, &status),
        [
            "pkg from local:links/pkg.renium (read-only): ReplicatedStorage.First, ReplicatedStorage.Second"
        ]
    );
    push().unwrap();
    let source = service_dir.join("First/Code.luau");
    assert_eq!(fs::read_to_string(&source).unwrap(), "return 1");
    assert!(fs::metadata(&source).unwrap().permissions().readonly());
    document = SettingsBytecode::read_file(&store).unwrap();
    let first = resolve_editor_instance_by_path_ordinals(
        &document,
        "ReplicatedStorage",
        &["First".into()],
        &[1],
    )
    .unwrap();
    let code = document
        .instances
        .iter()
        .find(|instance| instance.parent_index == Some(first) && instance.name == "Code")
        .unwrap();
    assert_eq!(
        code.properties.get("Source"),
        Some(&json!(EXTERNAL_SOURCE_MARKER))
    );
    assert_eq!(check()["differenceCount"], json!(0));
    assert_eq!(test_link_status(&dir)["driftedTargets"], json!(0));
    push().unwrap();
    set_path_readonly(&source, false).unwrap();
    fs::write(&source, "return 2").unwrap();
    assert_eq!(check()["differenceCount"], json!(1));
    let status = test_link_status(&dir);
    assert_eq!(status["driftedTargets"], json!(1));
    let line = commands::link_lines(&dir, &status).concat();
    assert!(
        line.contains("ReplicatedStorage.First (differs: 1 of 3 instances differ; first: ")
            && line.ends_with("), ReplicatedStorage.Second"),
        "{line}"
    );
    assert!(push().is_err());
    link_apply(test_link_apply_args(&dir)).unwrap();
    assert_eq!(fs::read_to_string(&source).unwrap(), "return 1");
    assert!(fs::metadata(&source).unwrap().permissions().readonly());
    assert_eq!(check()["differenceCount"], json!(0));
    push().unwrap();
    let mut held = crate::editor::types::VirtualStageFiles::new(&dir);
    for copy in ["First", "Second"] {
        let file = format!("src/ReplicatedStorage/{copy}/Code.luau");
        set_path_readonly(&dir.join(&file), false).unwrap();
        fs::remove_file(dir.join(&file)).unwrap();
        held.insert_file(Path::new(&file), b"return 1".to_vec().into());
    }
    assert!(push().is_err());
    crate::editor::sync::collect_editor_changes_with_link_enforcement_and_documents(
        &push_args(),
        &dir,
        &src_root,
        &build_link_enforcement(&dir, &src_root, None).unwrap(),
        &mut crate::editor::types::PreparedEditorDocuments {
            virtual_files: Some(std::sync::Arc::new(held)),
            ..Default::default()
        },
    )
    .unwrap();
}

fn write_link_lock(project_root: &Path, lock: &LinkLock) -> Result<()> {
    let path = link_lock_path(project_root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create {}", parent.display()))?;
    }
    let content = serde_json::to_string_pretty(lock)? + "\n";
    write_utf8_file(&path, &content)
}

fn link_target_dir_and_leaf_at(
    target_path: &Path,
    containment_root: &Path,
    target: &LinkTargetRef,
) -> Result<(PathBuf, String)> {
    let segments = validate_filesystem_link_target_ref(target)?;
    let leaf = segments.last().cloned().unwrap();
    let dir = target_path
        .parent()
        .context("Link target has no parent directory")?
        .to_path_buf();
    ensure_existing_ancestor_inside(containment_root, &dir.join(&leaf), "link target")?;
    Ok((dir, leaf))
}

fn link_target_dir_and_leaf(src_root: &Path, target: &LinkTargetRef) -> Result<(PathBuf, String)> {
    let segments = validate_filesystem_link_target_ref(target)?;
    let target_path = src_root
        .join(&target.service)
        .join(segments.iter().collect::<PathBuf>());
    link_target_dir_and_leaf_at(&target_path, src_root, target)
}

fn resolve_editor_instance_by_path(
    document: &SettingsBytecode,
    service: &str,
    segments_after_service: &[String],
) -> Option<usize> {
    resolve_editor_instance_by_path_ordinals(document, service, segments_after_service, &[])
}

#[test]
fn link_add_rejects_target_owned_by_another_link() {
    let dir = project_dir("link-add-target-collision");
    let manifest_path = dir.join("renium-link.json");
    write_link_manifest(
        &manifest_path,
        &LinkManifest {
            version: LINK_MANIFEST_VERSION,
            cache_dir: None,
            links: vec![LinkEntry {
                id: "country-a".into(),
                read_only: true,
                source: LinkSource::Local {
                    path: "links/a.renium".into(),
                },
                targets: vec![LinkTargetRef {
                    service: "StarterGui".into(),
                    path: vec!["StarterGui".into(), "CountryService".into()],
                    ords: Vec::new(),
                }],
            }],
            broken: Vec::new(),
        },
    )
    .unwrap();

    let error = link_add(LinkAddArgs {
        project: ProjectSourceArgs {
            project_root: dir.clone(),
            src_root: PathBuf::from("src"),
        },
        manifest: PathBuf::from("renium-link.json"),
        id: Some("country-b".into()),
        source_type: "local".into(),
        source: Some("links/b.renium".into()),
        source_ref: None,
        source_subpath: None,
        target: link_target_args("StarterGui", r#"["StarterGui","CountryService"]"#),
        pretty: false,
    })
    .unwrap_err()
    .to_string();

    assert!(error.contains("already a renium-link target"));
    assert_eq!(read_link_manifest(&manifest_path).unwrap().links.len(), 1);
}

#[test]
fn link_apply_writable_package_target_preserves_local_edits() {
    let dir = project_dir("apply-writable-package");
    let src_root = dir.join("src");
    let service_dir = src_root.join("ReplicatedStorage");
    write_link_test_service(&service_dir);

    let package_dir = dir.join("links");
    fs::create_dir_all(&package_dir).unwrap();
    let package_path = package_dir.join("pkg.renium");
    let mut script = settings_instance("pkg:1", "Code", "ModuleScript", Some(0));
    script.properties.insert("Source".into(), json!("return 1"));
    settings_document(vec![
        settings_instance("pkg:0", "Pkg", "Folder", None),
        script,
    ])
    .write_file(&package_path)
    .unwrap();

    write_package_link_manifest(&dir, "ReplicatedStorage", false, &["Pkg"]);

    link_apply(test_link_apply_args(&dir)).unwrap();
    let code = service_dir.join("Pkg/Code.luau");
    assert_eq!(fs::read_to_string(&code).unwrap(), "return 1");
    fs::write(&code, "return 2").unwrap();

    let mut document = read_editor_service_settings(&src_root, "ReplicatedStorage")
        .unwrap()
        .unwrap();
    let pkg_index =
        resolve_editor_instance_by_path(&document, "ReplicatedStorage", &["Pkg".to_string()])
            .unwrap();
    instance_api::add_instance(
        &mut document,
        AddInstanceSpec::new(None, "LocalChild".into(), "Folder".into(), Some(pkg_index)),
    )
    .unwrap();
    document
        .write_file(&service_settings_path(&service_dir))
        .unwrap();

    link_apply(test_link_apply_args(&dir)).unwrap();
    let document = read_editor_service_settings(&src_root, "ReplicatedStorage")
        .unwrap()
        .unwrap();
    assert!(
        resolve_editor_instance_by_path(
            &document,
            "ReplicatedStorage",
            &["Pkg".to_string(), "LocalChild".to_string()],
        )
        .is_some(),
        "local edit inside writable package target must survive link-apply"
    );
    assert_eq!(fs::read_to_string(&code).unwrap(), "return 2");

    // Another tool left the text of a script in the store.
    let store = service_settings_path(&service_dir);
    let text = |document: &mut SettingsBytecode, set: Option<&str>| {
        let mut rows = document.instances.iter_mut();
        let row = rows.find(|row| row.name == "Code").unwrap();
        if let Some(set) = set {
            row.properties.insert("Source".into(), json!(set));
        }
        row.properties["Source"].clone()
    };
    let mut document = SettingsBytecode::read_file(&store).unwrap();
    text(&mut document, Some("return 2"));
    document.write_file(&store).unwrap();
    link_apply(test_link_apply_args(&dir)).unwrap();
    let mut document = SettingsBytecode::read_file(&store).unwrap();
    assert_eq!(text(&mut document, None), EXTERNAL_SOURCE_MARKER);
    assert_eq!(fs::read_to_string(&code).unwrap(), "return 2");

    let force = |ords: &str| {
        let mut args = test_link_apply_args(&dir);
        let target = r#"{"service":"ReplicatedStorage","path":["ReplicatedStorage","Pkg"]"#;
        args.force_target = vec![format!("{target}{ords}}}")];
        link_apply(args)
    };
    let refused = format!("{:#}", force(r#","ords":[0]"#).unwrap_err());
    assert!(refused.contains("positive integers"), "{refused}");
    assert_eq!(fs::read_to_string(&code).unwrap(), "return 2");
    force("").unwrap();
    assert_eq!(fs::read_to_string(&code).unwrap(), "return 1");
}

/// A package with one script, as the link `pkg` brings it to `Pkg`.
fn write_code_package(dir: &Path, source: &str) {
    let mut script = settings_instance("pkg:1", "Code", "ModuleScript", Some(0));
    script.properties.insert("Source".into(), json!(source));
    let package = dir.join("links/pkg.renium");
    fs::create_dir_all(package.parent().unwrap()).unwrap();
    settings_document(vec![
        settings_instance("pkg:0", "Pkg", "Folder", None),
        script,
    ])
    .write_file(&package)
    .unwrap();
}

#[test]
fn a_target_noted_by_an_earlier_version_is_known_as_edited_or_not() {
    let dir = project_dir("link-earlier-note");
    let service_dir = dir.join("src/ReplicatedStorage");
    write_link_test_service(&service_dir);
    write_package_link_manifest(&dir, "ReplicatedStorage", false, &["Pkg"]);
    write_code_package(&dir, "return 1");
    link_apply(test_link_apply_args(&dir)).unwrap();
    let code = service_dir.join("Pkg/Code.luau");
    let note_as_before = |source: &str| {
        let text = format!(
            "path=[\"#root0\"];class=\"Folder\";properties={{}};attributes={{}}\npath=[\"#root0\",\"Code\"];class=\"ModuleScript\";properties={{\"Source\":\"{source}\"}};attributes={{}}\n"
        );
        let mut lock = read_link_lock(&dir).unwrap();
        let files = &mut lock.entries.get_mut("pkg").unwrap().files;
        let noted = files
            .iter_mut()
            .find(|(key, _)| key.starts_with("package-target:"));
        *noted.unwrap().1 = fnv1a_hex(text.as_bytes());
        write_link_lock(&dir, &lock).unwrap();
    };
    note_as_before("return 1");
    write_code_package(&dir, "return 2");
    link_apply(test_link_apply_args(&dir)).unwrap();
    assert_eq!(fs::read_to_string(&code).unwrap(), "return 2");
    note_as_before("return 2");
    fs::write(&code, "return 'mine'").unwrap();
    write_code_package(&dir, "return 3");
    link_apply(test_link_apply_args(&dir)).unwrap();
    assert_eq!(fs::read_to_string(&code).unwrap(), "return 'mine'");
}

#[test]
fn a_package_deleted_with_its_uses_takes_their_instances_and_scripts() {
    let dir = project_dir("link-delete-uses");
    let service_dir = dir.join("src/ReplicatedStorage");
    write_link_test_service(&service_dir);
    write_package_link_manifest(&dir, "ReplicatedStorage", true, &["Pkg", "Again"]);
    write_code_package(&dir, "return 1");
    link_apply(test_link_apply_args(&dir)).unwrap();
    let delete = |action: &str| {
        capture_json_output(|| {
            link_delete_package(LinkDeletePackageArgs {
                project: ProjectSourceArgs {
                    project_root: dir.clone(),
                    src_root: PathBuf::from("src"),
                },
                manifest: PathBuf::from("renium-link.json"),
                id: "pkg".into(),
                action: action.into(),
                pretty: false,
            })
        })
    };
    let scripts = ["Pkg/Code.luau", "Again/Code.luau"].map(|file| service_dir.join(file));
    let used = delete("delete-unused").unwrap_err().to_string();
    assert!(used.contains("2 active use(s)"), "{used}");
    assert!(scripts.iter().all(|script| script.is_file()));
    delete("delete-uses").unwrap();
    assert!(scripts.iter().all(|script| !script.exists()));
    assert!(!dir.join("links/pkg.renium").exists());
    assert!(!dir.join("renium-link.json").exists());
    let store = SettingsBytecode::read_file(&service_settings_path(&service_dir)).unwrap();
    let left = store.instances.iter().map(|left| left.name.as_str());
    assert_eq!(left.collect::<Vec<_>>(), ["ReplicatedStorage"]);
}

#[test]
fn a_moved_target_gets_its_package_where_it_leads_now() {
    let dir = project_dir("link-move");
    let service_dir = dir.join("src/ReplicatedStorage");
    write_link_test_service(&service_dir);
    write_package_link_manifest(&dir, "ReplicatedStorage", true, &["Pkg", "Again"]);
    write_code_package(&dir, "return 1");
    let move_to = |old: &str, new: &str| {
        capture_json_output(|| {
            link_move_target(LinkMoveTargetArgs {
                project: ProjectSourceArgs {
                    project_root: dir.clone(),
                    src_root: PathBuf::from("src"),
                },
                manifest: PathBuf::from("renium-link.json"),
                old_service: None,
                old_path_segments_json: format!("ReplicatedStorage.{old}"),
                old_path_ordinals_json: "[]".into(),
                new_service: None,
                new_path_segments_json: format!("ReplicatedStorage.{new}"),
                new_path_ordinals_json: "[]".into(),
                pretty: false,
            })
        })
    };
    let taken = move_to("Pkg", "Again").unwrap_err().to_string();
    assert!(
        taken.contains("already a renium-link target owned by link pkg"),
        "{taken}"
    );
    let none = move_to("Nothing", "New").unwrap_err().to_string();
    assert!(
        none.contains("ReplicatedStorage.Nothing is not a renium-link target"),
        "{none}"
    );
    assert_eq!(
        move_to("Pkg", "Other.Deep.Pkg").unwrap()["links"],
        json!(["pkg"])
    );
    link_apply(test_link_apply_args(&dir)).unwrap();
    let code = service_dir.join("Other/Deep/Pkg/Code.luau");
    assert_eq!(fs::read_to_string(code).unwrap(), "return 1");
    let store = SettingsBytecode::read_file(&service_settings_path(&service_dir)).unwrap();
    let classes = |name: &str| {
        let named = store.instances.iter().filter(|one| one.name == name);
        named.map(|one| one.class_name.as_str()).collect::<Vec<_>>()
    };
    assert_eq!(
        [classes("Other"), classes("Deep")],
        [["Folder"], ["Folder"]]
    );
}

/// A folder that the project maps in the place of the target.
#[test]
fn a_link_takes_over_a_mapped_folder_as_a_whole() {
    let dir = temp_dir("link-mapped-folder");
    let kit = dir.join("kit");
    fs::create_dir_all(&kit).unwrap();
    let project = dir.join("renium.project.jsonc");
    fs::write(
        &project,
        r#"{"schemaVersion": 1, "mounts": [{"source": "kit", "target": "ReplicatedStorage.Pkg"}]}"#,
    )
    .unwrap();
    config::load_project(Some(&project), None).unwrap();
    write_link_test_service(&dir.join("src/ReplicatedStorage"));
    let store = service_settings_path(&kit);
    settings_document(vec![
        settings_instance("kit", "Pkg", "Model", None),
        settings_instance("old", "Old", "ModuleScript", Some(0)),
    ])
    .write_file(&store)
    .unwrap();
    fs::write(kit.join("Old.luau"), "return 0").unwrap();
    write_package_link_manifest(&dir, "ReplicatedStorage", true, &["Pkg"]);
    write_code_package(&dir, "return 1");
    link_apply(test_link_apply_args(&dir)).unwrap();
    let held = SettingsBytecode::read_file(&store).unwrap();
    let held = held
        .instances
        .iter()
        .map(|one| (one.name.as_str(), one.class_name.as_str()));
    assert_eq!(
        held.collect::<Vec<_>>(),
        [("Pkg", "Folder"), ("Code", "ModuleScript")]
    );
    assert_eq!(
        fs::read_to_string(kit.join("Code.luau")).unwrap(),
        "return 1"
    );
    assert!(!kit.join("Old.luau").exists());
}

#[test]
fn restoring_a_link_never_writes_an_empty_script_over_a_consumer_file() {
    let dir = temp_dir("externalize-missing-source");
    let service_dir = dir.join("src").join("ServerScriptService");
    fs::create_dir_all(&service_dir).unwrap();
    let document = settings_document(vec![
        SettingsBytecodeInstance {
            settings_id: "root".into(),
            name: "ServerScriptService".into(),
            class_name: "ServerScriptService".into(),
            parent_index: None,
            properties: Map::new(),
            attributes: Map::new(),
        },
        SettingsBytecodeInstance {
            settings_id: "public".into(),
            name: "Public".into(),
            class_name: "Folder".into(),
            parent_index: Some(0),
            properties: Map::new(),
            attributes: Map::new(),
        },
        SettingsBytecodeInstance {
            settings_id: "kept".into(),
            name: "SafeTeleport".into(),
            class_name: "ModuleScript".into(),
            parent_index: Some(1),
            properties: Map::new(),
            attributes: Map::new(),
        },
        SettingsBytecodeInstance {
            settings_id: "written".into(),
            name: "DataStore".into(),
            class_name: "ModuleScript".into(),
            parent_index: Some(1),
            properties: Map::from_iter([("Source".into(), json!("return 2"))]),
            attributes: Map::new(),
        },
    ]);
    let paths = build_editor_source_paths_by_index(&document, "ServerScriptService", &service_dir);
    let kept_path = paths[2].clone().unwrap();
    let written_path = paths[3].clone().unwrap();
    fs::create_dir_all(kept_path.parent().unwrap()).unwrap();
    fs::write(&kept_path, "return 1").unwrap();
    let mut package = settings_document(document.instances[1..].to_vec());
    for instance in &mut package.instances {
        instance.parent_index = instance
            .parent_index
            .and_then(|parent| parent.checked_sub(1));
    }
    package.instances[1]
        .properties
        .insert("Source".into(), json!("return 'from the package'"));
    package.instances[2].properties.remove("Source");
    let mut document = document;
    let mut changes = commands::LinkApplyChanges::default();
    let selector = (
        "ServerScriptService".to_string(),
        vec!["Public".to_string()],
        vec![1usize],
    );
    let mut filled = document.clone();
    let mut filled_changes = commands::LinkApplyChanges::default();
    assert!(
        commands::externalize_target_scripts(
            &mut filled,
            &selector,
            &service_dir,
            Some(&package),
            true,
            &mut filled_changes
        )
        .unwrap()
    );
    assert_eq!(
        filled_changes
            .transaction_writes
            .get(&kept_path)
            .map(|bytes| bytes.as_slice()),
        Some(b"return 'from the package'".as_slice()),
        "a record without Source takes the package's text for the same path"
    );
    assert!(
        commands::externalize_target_scripts(
            &mut document,
            &selector,
            &service_dir,
            None,
            true,
            &mut changes
        )
        .unwrap()
    );
    assert!(
        !changes.transaction_writes.contains_key(&kept_path),
        "a record without Source must not overwrite the consumer's file"
    );
    assert_eq!(fs::read_to_string(&kept_path).unwrap(), "return 1");
    assert_eq!(
        changes
            .transaction_writes
            .get(&written_path)
            .map(|bytes| bytes.as_slice()),
        Some(b"return 2".as_slice())
    );
    assert_eq!(
        document.instances[2].properties["Source"],
        json!(EXTERNAL_SOURCE_MARKER),
        "an existing file keeps the record external"
    );
    filled.instances.truncate(3);
    filled.instances[2].properties.clear();
    assert!(
        commands::externalize_target_scripts(
            &mut filled,
            &selector,
            &service_dir,
            None,
            true,
            &mut changes
        )
        .unwrap(),
        "a record that is external now is a change of the store"
    );
}

#[test]
fn link_target_rejects_filesystem_escape_segments() {
    let target = LinkTargetRef {
        service: "ReplicatedStorage".into(),
        path: vec![
            "ReplicatedStorage".into(),
            "..".into(),
            "..".into(),
            "escaped".into(),
        ],
        ords: vec![],
    };

    assert!(validate_link_target_ref(&target).is_ok());
    assert!(validate_filesystem_link_target_ref(&target).is_err());
    assert!(link_target_dir_and_leaf(Path::new("src"), &target).is_err());
    let target =
        commands::parse_link_target(None, "ReplicatedStorage.Shared.Logger", "[]").unwrap();
    assert_eq!(target.service, "ReplicatedStorage");
    let error = commands::parse_link_target(None, "Shared.Logger", "[]")
        .err()
        .unwrap();
    assert!(
        error.to_string().contains("There is no service Shared"),
        "{error}"
    );
}

#[test]
fn package_replacement_keeps_a_reference_into_another_service_with_a_replaced_id() {
    let root = temp_dir("package-outside-reference");
    let package_path = root.join("kit.renium");
    let mut leaf = settings_instance("pkg:1", "Leaf", "Folder", Some(0));
    leaf.attributes.insert("Revision".to_string(), json!(1));
    let top = settings_instance("pkg:0", "A", "Folder", None);
    let more = settings_instance("pkg:2", "More", "Folder", Some(0));
    settings_document(vec![top, leaf, more])
        .write_file(&package_path)
        .unwrap();
    // ReplicatedStorage.Target has the id that Workspace.P.A.Leaf has in
    // its own store.
    let outside = json!({
        "_type": "Ref",
        "settingsId": "4",
        "pathSegments": ["ReplicatedStorage", "Target"],
        "pathOrdinals": [1, 1],
    });
    let mut pointer = settings_instance("5", "Pointer", "ObjectValue", Some(0));
    pointer
        .properties
        .insert("Value".to_string(), outside.clone());
    // One into its own store names the row where its instance is then.
    let inside = |row: usize| {
        json!({
            "_type": "Ref",
            "settingsId": "6",
            "instanceIndex": row,
            "pathSegments": ["Workspace", "P", "After"],
            "pathOrdinals": [1, 1, 1],
        })
    };
    pointer.properties.insert("Own".into(), inside(6));
    pointer.attributes.insert("Own".into(), inside(6));
    let mut document = settings_document(vec![
        settings_instance("1", "Workspace", "Workspace", None),
        settings_instance("2", "P", "Folder", Some(0)),
        settings_instance("3", "A", "Folder", Some(1)),
        settings_instance("4", "Leaf", "Folder", Some(2)),
        pointer,
        settings_instance("6", "After", "Folder", Some(1)),
    ]);
    materialize_package_target(
        &mut document,
        PackageMaterialization {
            service_dir: &root.join("src").join("Workspace"),
            service: "Workspace",
            target_segments: &["P".to_string(), "A".to_string()],
            target_ordinals: &[],
            package: &SettingsBytecode::read_file(&package_path).unwrap(),
            label: "Package",
            filesystem_target: false,
            plans_removals: true,
            external_references: &HashSet::new(),
            displace_into: None,
        },
    )
    .unwrap();
    let by_name = |name: &str| {
        document
            .instances
            .iter()
            .find(|instance| instance.name == name)
            .unwrap()
    };
    assert_eq!(by_name("Leaf").settings_id, "4");
    assert_eq!(by_name("Leaf").attributes["Revision"], json!(1));
    assert_eq!(by_name("Pointer").properties["Value"], outside);
    assert_eq!(document.instances[6].name, "After");
    let expected = inside(7);
    assert_eq!(by_name("Pointer").properties["Own"], expected);
    assert_eq!(by_name("Pointer").attributes["Own"], expected);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn pack_then_materialize_round_trips_any_instance() {
    let root = temp_dir("roundtrip");
    let src_root = root.join("src");
    let svc_dir = src_root.join("ReplicatedStorage");
    fs::create_dir_all(svc_dir.join("Widget")).unwrap();
    fs::write(svc_dir.join("Widget").join("Mod.luau"), "return 7").unwrap();

    let mk = |id: &str, name: &str, class: &str, parent: Option<usize>| {
        settings_instance(id, name, class, parent)
    };
    let mut anchored = mk("editor:2", "Block", "Part", Some(1));
    anchored
        .properties
        .insert("Anchored".to_string(), json!(true));
    let source_doc = settings_document(vec![
        mk("editor:0", "ReplicatedStorage", "ReplicatedStorage", None),
        mk("editor:1", "Widget", "Folder", Some(0)),
        anchored,
        mk("editor:3", "Mod", "ModuleScript", Some(1)),
    ]);

    let source_paths =
        build_editor_source_paths_by_index(&source_doc, "ReplicatedStorage", &svc_dir);
    let widget_index =
        resolve_editor_instance_by_path(&source_doc, "ReplicatedStorage", &["Widget".to_string()])
            .unwrap();
    let (package, _) =
        pack_subtree_to_bytecode(&source_doc, widget_index, &source_paths, &[]).unwrap();
    assert_eq!(package.instances.len(), 3);
    let package_path = root.join("widget.renium");
    package.write_file(&package_path).unwrap();

    let mut target_doc = settings_document(vec![settings_instance(
        "editor:0",
        "ServerStorage",
        "ServerStorage",
        None,
    )]);
    let changed = materialize_package_target(
        &mut target_doc,
        PackageMaterialization {
            service_dir: &src_root.join("ServerStorage"),
            service: "ServerStorage",
            target_segments: &["Widget".to_string()],
            target_ordinals: &[],
            package: &SettingsBytecode::read_file(&package_path).unwrap(),
            label: "Package",
            filesystem_target: true,
            plans_removals: true,
            external_references: &HashSet::new(),
            displace_into: None,
        },
    )
    .unwrap()
    .removals;

    assert!(
        target_doc
            .instances
            .iter()
            .any(|i| i.name == "Widget" && i.class_name == "Folder")
    );
    let block = target_doc
        .instances
        .iter()
        .find(|i| i.name == "Block")
        .unwrap();
    assert_eq!(block.class_name, "Part");
    assert_eq!(block.properties.get("Anchored"), Some(&json!(true)));
    let module = target_doc
        .instances
        .iter()
        .find(|i| i.name == "Mod")
        .unwrap();
    assert_eq!(module.properties.get("Source"), Some(&json!("return 7")));
    assert!(changed.is_empty());
    let _ = fs::remove_dir_all(&root);
}

const SHARED_EXPERIENCE_MANIFEST: &str = r#"{
  "version": 2,
  "gameId": 7,
  "startPlace": "lobby",
  "placeOrder": [11, 22, 33],
  "places": {
    "lobby": { "placeId": 11, "name": "Lobby", "root": "places/lobby" },
    "race": { "placeId": 22, "name": "Race", "root": "places/race" },
    "menu": { "placeId": 33, "name": "Menu", "root": "places/menu" }
  }
}
"#;

struct SharedFixture {
    root: PathBuf,
    lobby: PathBuf,
    race: PathBuf,
    menu: PathBuf,
    config_path: PathBuf,
}

impl SharedFixture {
    fn store(place: &Path) -> PathBuf {
        let scripts = ["code", "src"].map(|folder| place.join(folder).join("ReplicatedStorage"));
        let scripts = scripts.iter().find(|folder| folder.is_dir());
        service_settings_path(scripts.unwrap())
    }

    fn public(place: &Path) -> (SettingsBytecode, usize) {
        let document = SettingsBytecode::read_file(&Self::store(place)).unwrap();
        let index =
            resolve_editor_instance_by_path(&document, "ReplicatedStorage", &["Public".into()])
                .unwrap();
        (document, index)
    }

    fn child_names(document: &SettingsBytecode, parent: usize) -> Vec<String> {
        document
            .instances
            .iter()
            .filter(|instance| instance.parent_index == Some(parent))
            .map(|instance| instance.name.clone())
            .collect()
    }

    fn script_file(place: &Path, name: &str) -> PathBuf {
        let (document, public) = Self::public(place);
        let index = document
            .instances
            .iter()
            .position(|instance| instance.parent_index == Some(public) && instance.name == name)
            .unwrap();
        build_editor_source_paths_by_index(
            &document,
            "ReplicatedStorage",
            &place.join("src").join("ReplicatedStorage"),
        )[index]
            .clone()
            .unwrap()
    }

    fn edit_public_child(
        place: &Path,
        name: &str,
        edit: impl FnOnce(&mut SettingsBytecodeInstance),
    ) {
        let (mut document, public) = Self::public(place);
        let index = document
            .instances
            .iter()
            .position(|instance| instance.parent_index == Some(public) && instance.name == name)
            .unwrap();
        edit(&mut document.instances[index]);
        document.write_file(&Self::store(place)).unwrap();
    }
}

fn shared_fixture(name: &str) -> SharedFixture {
    let root = temp_dir(name);
    fs::write(
        root.join("renium.experience.json"),
        SHARED_EXPERIENCE_MANIFEST,
    )
    .unwrap();
    let place = |alias: &str| {
        let dir = root.join("places").join(alias);
        fs::create_dir_all(dir.join("src").join("ReplicatedStorage")).unwrap();
        fs::write(dir.join("renium.project.jsonc"), r#"{"schemaVersion":1}"#).unwrap();
        dir
    };
    let (lobby, race, menu) = (place("lobby"), place("race"), place("menu"));

    let lobby_service = lobby.join("src").join("ReplicatedStorage");
    let mut panel = settings_instance("panel", "Panel", "Frame", Some(1));
    panel.attributes.insert("Theme".into(), json!("dark"));
    let lobby_document = settings_document(vec![
        settings_instance("root", "ReplicatedStorage", "ReplicatedStorage", None),
        settings_instance("public", "Public", "Folder", Some(0)),
        settings_instance("config", "Config", "ModuleScript", Some(1)),
        panel,
        settings_instance("link", "PackageLink", "PackageLink", Some(1)),
        settings_instance("topbar", "TopbarPlus", "Folder", Some(1)),
        settings_instance("topbar-link", "PackageLink", "PackageLink", Some(5)),
    ]);
    lobby_document
        .write_file(&service_settings_path(&lobby_service))
        .unwrap();
    let config_path =
        build_editor_source_paths_by_index(&lobby_document, "ReplicatedStorage", &lobby_service)[2]
            .clone()
            .unwrap();
    fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    fs::write(&config_path, "return 1").unwrap();

    settings_document(vec![
        settings_instance("root", "ReplicatedStorage", "ReplicatedStorage", None),
        settings_instance("race-public", "Public", "Folder", Some(0)),
        settings_instance("old", "Old", "Folder", Some(1)),
        settings_instance("race-link", "PackageLink", "PackageLink", Some(1)),
    ])
    .write_file(&SharedFixture::store(&race))
    .unwrap();
    let race_public = race.join("src").join("ReplicatedStorage").join("Public");
    fs::create_dir_all(race_public.join("Old")).unwrap();
    fs::write(race_public.join("Old").join("Stray.luau"), "return 'stray'").unwrap();

    write_link_test_service(&menu.join("src").join("ReplicatedStorage"));
    SharedFixture {
        root,
        lobby,
        race,
        menu,
        config_path,
    }
}

fn share_public(fixture: &SharedFixture, all_places: bool) -> Value {
    share_public_from(&fixture.lobby, None, all_places).unwrap()
}

fn share_public_from(place: &Path, id: Option<&str>, all_places: bool) -> Result<Value> {
    capture_json_output(|| {
        link_pack(LinkPackArgs {
            project: ProjectSourceArgs {
                project_root: place.to_path_buf(),
                src_root: PathBuf::from("src"),
            },
            manifest: PathBuf::from("renium-link.json"),
            link_folder: None,
            id: id.map(str::to_string),
            target: link_target_args("ReplicatedStorage", r#"["ReplicatedStorage","Public"]"#),
            share: true,
            all_places,
            pretty: false,
        })
    })
}

fn shared_status(start: &Path) -> Value {
    let status = capture_json_output(|| {
        link_status(LinkStatusArgs {
            project: ProjectSourceArgs {
                project_root: start.to_path_buf(),
                src_root: PathBuf::from("src"),
            },
            manifest: PathBuf::from("renium-link.json"),
            cache_dir: None,
            experience: true,
            pretty: false,
        })
    })
    .unwrap();
    let one = status["shared"][0].clone();
    let fine = one.get("error").is_none() && one.get("errors").is_none();
    assert_eq!(status["ok"], fine, "{status}");
    one
}

#[test]
fn shared_link_live_sync_propagates_and_consumer_pushes_pass_enforcement() {
    let fixture = shared_fixture("shared-link-live");
    share_public(&fixture, false);
    let lobby_store = SharedFixture::store(&fixture.lobby);
    let race_store = SharedFixture::store(&fixture.race);

    assert!(
        shared_link_sources_touched(&fixture.lobby, std::slice::from_ref(&fixture.config_path))
            .unwrap()
    );
    assert!(
        shared_link_sources_touched(&fixture.lobby, std::slice::from_ref(&lobby_store)).unwrap()
    );
    assert!(
        !shared_link_sources_touched(
            &fixture.lobby,
            &[fixture
                .lobby
                .join("src")
                .join("ServerScriptService")
                .join("Main.server.luau")]
        )
        .unwrap()
    );
    assert!(
        !shared_link_sources_touched(&fixture.race, std::slice::from_ref(&race_store)).unwrap()
    );

    let idle = propagate_shared_links_from(&fixture.lobby).unwrap();
    assert!(idle.summary.is_none() && idle.failure.is_none());
    assert_eq!(behind_shared_note(&fixture.race).unwrap(), None);
    fs::write(&fixture.config_path, "return 3").unwrap();
    let behind = behind_shared_note(&fixture.race).unwrap().unwrap();
    assert!(behind.contains("public from lobby"), "{behind}");
    let outcome = propagate_shared_links_from(&fixture.lobby).unwrap();
    assert_eq!(
        outcome.summary.as_deref(),
        Some("public repacked from lobby, applied to race")
    );
    assert!(outcome.failure.is_none());

    let push = |changed_paths: Vec<PathBuf>| {
        collect_editor_changes(&PushEditorChangesArgs {
            changed_paths,
            ..PushEditorChangesArgs::new(
                ProjectSourceArgs {
                    project_root: fixture.race.clone(),
                    src_root: PathBuf::from("src"),
                },
                BridgeConnectionArgs::local(0.0),
            )
        })
    };
    let config_mirror = SharedFixture::script_file(&fixture.race, "Config");
    let pushed = push(vec![race_store.clone(), config_mirror.clone()]).unwrap();
    assert!(
        pushed
            .source_changes
            .iter()
            .any(|change| change.source.as_deref() == Some("return 3"))
    );

    set_path_readonly(&config_mirror, false).unwrap();
    fs::write(&config_mirror, "return 'local edit'").unwrap();
    let refused = push(vec![config_mirror.clone()]).err().unwrap();
    assert!(format!("{refused:#}").contains("read-only link \"public\""));
    fs::write(&config_mirror, "return 3").unwrap();
    assert!(push(vec![config_mirror]).is_ok());

    let added = fixture
        .race
        .join("src")
        .join("ReplicatedStorage")
        .join("Public")
        .join("Added.luau");
    fs::write(&added, "return 'new'").unwrap();
    let refused = push(vec![added.clone()]).err().unwrap();
    assert!(format!("{refused:#}").contains("read-only link \"public\""));
    fs::remove_file(&added).unwrap();

    SharedFixture::edit_public_child(&fixture.race, "Panel", |panel| {
        panel.attributes.insert("Theme".into(), json!("light"));
    });
    let refused = push(vec![race_store.clone()]).err().unwrap();
    assert!(format!("{refused:#}").contains("read-only link \"public\""));

    fs::write(&race_store, "no store").unwrap();
    fs::write(&fixture.config_path, "return 4").unwrap();
    let outcome = propagate_shared_links_from(&fixture.lobby).unwrap();
    let failure = outcome.failure.unwrap_or_default();
    assert!(failure.starts_with("public in race: "), "{failure}");
    let _ = fs::remove_dir_all(&fixture.root);
}

#[test]
fn replacing_a_target_keeps_package_internal_references() {
    let root = temp_dir("link-replace-refs");
    let src_root = root.join("src");
    let svc_dir = src_root.join("ReplicatedStorage");
    fs::create_dir_all(&svc_dir).unwrap();
    let mk = |id: &str, name: &str, class: &str, parent: Option<usize>| {
        settings_instance(id, name, class, parent)
    };
    let mut flag = mk("editor:1", "Flag", "Model", Some(0));
    flag.properties.insert(
        "PrimaryPart".to_string(),
        json!({"_type":"Ref","settingsId":"editor:2"}),
    );
    let source_doc = settings_document(vec![
        mk("editor:0", "ReplicatedStorage", "ReplicatedStorage", None),
        flag,
        mk("editor:2", "Base", "Part", Some(1)),
        mk("editor:3", "Sign", "Part", Some(1)),
    ]);
    let source_paths =
        build_editor_source_paths_by_index(&source_doc, "ReplicatedStorage", &svc_dir);
    let flag_index =
        resolve_editor_instance_by_path(&source_doc, "ReplicatedStorage", &["Flag".to_string()])
            .unwrap();
    let (package, _) =
        pack_subtree_to_bytecode(&source_doc, flag_index, &source_paths, &[]).unwrap();
    let package_path = root.join("flag.renium");
    package.write_file(&package_path).unwrap();

    let mut old_flag = mk("editor:1", "Flag", "Model", Some(0));
    old_flag.properties.insert(
        "PrimaryPart".to_string(),
        json!({"_type":"Ref","settingsId":"editor:2"}),
    );
    let mut target_doc = settings_document(vec![
        mk("editor:0", "ServerStorage", "ServerStorage", None),
        old_flag,
        mk("editor:2", "OldBase", "Part", Some(1)),
        mk("editor:3", "Other", "Folder", Some(0)),
    ]);
    materialize_package_target(
        &mut target_doc,
        PackageMaterialization {
            service_dir: &src_root.join("ServerStorage"),
            service: "ServerStorage",
            target_segments: &["Flag".to_string()],
            target_ordinals: &[],
            package: &SettingsBytecode::read_file(&package_path).unwrap(),
            label: "Package",
            filesystem_target: true,
            plans_removals: true,
            external_references: &HashSet::new(),
            displace_into: None,
        },
    )
    .unwrap();
    let base_id = target_doc
        .instances
        .iter()
        .find(|instance| instance.name == "Base")
        .unwrap()
        .settings_id
        .clone();
    let primary = target_doc
        .instances
        .iter()
        .find(|instance| instance.name == "Flag")
        .unwrap()
        .properties
        .get("PrimaryPart")
        .cloned()
        .unwrap();
    assert_eq!(primary["settingsId"], json!(base_id));
    let encoded = encode_settings_bytecode(&target_doc).unwrap();
    let decoded = crate::settings::bytecode::decode_settings_bytecode(&encoded).unwrap();
    let primary = decoded
        .instances
        .iter()
        .find(|instance| instance.name == "Flag")
        .unwrap()
        .properties
        .get("PrimaryPart")
        .cloned()
        .unwrap();
    let base_index = decoded
        .instances
        .iter()
        .position(|instance| instance.name == "Base")
        .unwrap();
    assert_eq!(
        crate::settings::bytecode::settings_reference_index(&primary["instanceIndex"]),
        Some(base_index)
    );
    let _ = fs::remove_dir_all(&root);
}

/// What a linked car holds, as its package has it at `at` and turned by
/// `turn` about the Y axis.
fn placed_car(root: usize, at: [f64; 3], turn: f64) -> Vec<SettingsBytecodeInstance> {
    let place = |own: [f64; 3]| {
        let (sin, cos) = turn.sin_cos();
        let (x, z) = (cos * own[0] + sin * own[2], cos * own[2] - sin * own[0]);
        json!({"_type": "CFrame", "components": [
            at[0] + x, at[1] + own[1], at[2] + z, cos, 0.0, sin, 0.0, 1.0, 0.0, -sin, 0.0, cos,
        ]})
    };
    let mut car = settings_instance("car", "Car", "Model", (root > 0).then_some(0));
    car.properties.insert("WorldPivot".into(), place([0.0; 3]));
    car.properties
        .insert("Tags".into(), json!(["Vehicle", "Ready"]));
    let mut body = settings_instance("body", "Body", "Part", Some(root));
    body.properties
        .insert("CFrame".into(), place([0.0, 2.0, 0.0]));
    body.properties.insert("Transparency".into(), json!(0.5));
    let mut seat = settings_instance("seat", "Seat", "Part", Some(root));
    seat.properties
        .insert("CFrame".into(), place([1.0, 3.0, -4.0]));
    let mut driver = settings_instance("driver", "Driver", "ObjectValue", Some(root));
    driver.properties.insert(
        "Value".into(),
        json!({"_type": "Ref", "instanceIndex": root + 2, "settingsId": "seat"}),
    );
    let mut script = settings_instance("main", "Main", "ModuleScript", Some(root));
    script
        .properties
        .insert("Source".into(), json!("local a = 1\nreturn a\n"));
    vec![car, body, seat, driver, script]
}

/// A linked model may stand elsewhere, and Studio gives a copy ids, caches
/// and an order of its own: none of it is an edit. What is one is named.
#[test]
fn a_copy_that_stands_elsewhere_is_the_package_and_a_difference_is_named() {
    let package = settings_document(placed_car(0, [12.0, 3.0, 5.0], 0.4));
    let fingerprint = package_document_fingerprint(&package).unwrap();
    let mut copy = settings_document(vec![settings_instance(
        "root",
        "ServerStorage",
        "ServerStorage",
        None,
    )]);
    copy.instances
        .extend(placed_car(1, [5000.0, 10.0, -3000.0], 0.7));
    let named = |document: &SettingsBytecode, name: &str| {
        (document.instances.iter())
            .position(|instance| instance.name == name)
            .unwrap()
    };
    // Another order of the children, which the reference follows.
    copy.instances.swap(2, 5);
    copy.instances.swap(3, 4);
    let seat = named(&copy, "Seat");
    let driver = named(&copy, "Driver");
    copy.instances[driver].properties["Value"]["instanceIndex"] = json!(seat);
    for (index, instance) in copy.instances.iter_mut().enumerate() {
        for id in ["UniqueId", "HistoryId"] {
            instance.properties.insert(
                id.into(),
                json!({"_type": "UniqueId", "value": format!("{index:032x}")}),
            );
        }
        instance
            .attributes
            .insert("RBX_Kept".into(), json!("by the engine"));
    }
    let car = &mut copy.instances[1].properties;
    car["Tags"] = json!(["Ready", "Vehicle", "Ready"]);
    for blob in ["SerializedOverrides", "BlobOfAStudioToCome"] {
        car.insert(blob.into(), json!({"_type": "BinaryString", "base64": ""}));
    }
    let seat_values = &mut copy.instances[seat].properties;
    seat_values.insert("Transparency".into(), json!(0));
    let body = named(&copy, "Body");
    let body_values = &mut copy.instances[body].properties;
    body_values.insert("CanCollide".into(), json!(true));
    let noisy = body_values["CFrame"]["components"][0].as_f64().unwrap() + 0.004;
    body_values["CFrame"]["components"][0] = json!(noisy);
    let main = named(&copy, "Main");
    let text = &mut copy.instances[main].properties;
    text["Source"] = json!("local a = 1\r\nreturn a\r\n");
    text.insert(
        "ScriptGuid".into(),
        json!("{00000000-0000-0000-0000-000000000001}"),
    );

    let target = ["Car".to_string()];
    let compare = |document: &SettingsBytecode| {
        let at = ("ServerStorage", &target[..], &[1_usize][..]);
        let difference = package_target_difference(document, at.0, at.1, at.2, &package).unwrap();
        let matches =
            package_target_matches(document, at.0, at.1, at.2, &package, &fingerprint).unwrap();
        assert_eq!(matches, difference.is_none(), "{difference:?}");
        difference
    };
    assert_eq!(compare(&copy), None);

    type Edit = fn(&mut SettingsBytecode, usize);
    let edits: [(&str, Edit, &[&str]); 8] = [
        (
            "Body",
            |copy, at| copy.instances[at].properties["Transparency"] = json!(0.25),
            &[
                "Body",
                "Part",
                "property Transparency: target 0.25 vs package 0.5",
            ],
        ),
        (
            "Body",
            |copy, at| {
                let x = &mut copy.instances[at].properties["CFrame"]["components"][0];
                *x = json!(x.as_f64().unwrap() + 0.1);
            },
            &["Body", "property CFrame"],
        ),
        (
            "Seat",
            |copy, at| {
                let turn = &mut copy.instances[at].properties["CFrame"]["components"][4];
                *turn = json!(0.01);
            },
            &["Seat", "property CFrame"],
        ),
        (
            "Car",
            |copy, at| copy.instances[at].properties["Tags"] = json!(["Ready", "Vehicle", "Wet"]),
            &["Model", "property Tags", "Wet"],
        ),
        (
            "Seat",
            |copy, at| {
                copy.instances[at]
                    .attributes
                    .insert("Side".into(), json!("left"));
            },
            // The Body of the copy lies within what counts as the same place.
            &[
                "1 of 5 instances differ",
                "Seat",
                "attribute Side: target \"left\" vs package absent",
            ],
        ),
        (
            "Driver",
            |copy, at| {
                copy.instances[at].properties["Value"] =
                    json!({"_type": "Ref", "instanceIndex": 1, "settingsId": "car"});
            },
            &["Driver", "property Value"],
        ),
        (
            "Main",
            |copy, at| copy.instances[at].properties["Source"] = json!("return 2\n"),
            &["Main", "property Source", "return 2"],
        ),
        (
            "Car",
            |copy, at| {
                let extra = settings_instance("extra", "Extra", "Folder", Some(at));
                copy.instances.push(extra);
            },
            &["target has 6 instances, package 5"],
        ),
    ];
    for (name, edit, words) in edits {
        let mut edited = copy.clone();
        edit(&mut edited, named(&copy, name));
        let difference = compare(&edited).unwrap_or_default();
        for word in words {
            assert!(difference.contains(word), "{name}: {difference}");
        }
        let told = difference.matches("Transparency:").count();
        let changed = words.iter().any(|word| word.contains("Transparency:"));
        assert_eq!(told, usize::from(changed), "{name}: {difference}");
    }
    // Only a Model stands somewhere as a whole.
    for (class, packed, moves) in [
        ("Model", "Model", true),
        ("Model", "Folder", false),
        ("Folder", "Model", false),
        ("Folder", "Folder", false),
    ] {
        let (mut copy, mut package) = (copy.clone(), package.clone());
        copy.instances[1].class_name = class.into();
        package.instances[0].class_name = packed.into();
        let anchors = placement_anchors(&copy, 1, &package, 0).unwrap();
        assert_eq!(anchors.is_some(), moves, "{class} of a {packed}");
    }

    let line = |name: &str| format!("0/{name};properties={{}};attributes={{}}");
    let [door, lamp] = ["Door", "Lamp"].map(line);
    let same = |one: [&String; 2], other: [&String; 2]| {
        let [one, other] = [one, other].map(|lines| lines.map(String::as_str).join("\n"));
        fingerprint_texts_match(Some(&one), &other)
    };
    assert!(same([&door, &lamp], [&lamp, &door]));
    assert!(!same([&door, &door], [&door, &lamp]));

    let carriage = json!("one\r\ntwo");
    assert_eq!(fingerprint_value("Value", &carriage), carriage);
    assert_eq!(fingerprint_value("Source", &carriage), json!("one\ntwo"));
}

#[test]
fn a_copy_without_a_pivot_stands_where_its_first_part_does() {
    let model = |places: [f64; 4]| {
        let mut rows = vec![settings_instance("model", "Gate", "Model", None)];
        for (name, x) in ["A", "B", "C", "D"].into_iter().zip(places) {
            let mut part = settings_instance(name, name, "Part", Some(0));
            let place = json!({"_type": "CFrame", "components": [
                x, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0,
            ]});
            part.properties.insert("CFrame".into(), place);
            rows.push(part);
        }
        settings_document(rows)
    };
    let package = model([1.0, 2.0, 3.0, 4.0]);
    let copy = model([11.0, 22.0, 33.0, 44.0]);
    for _ in 0..20 {
        let moved = model_placement_delta(&copy, 0, &package, 0).unwrap();
        let moved = moved.unwrap().to_json(false);
        assert_eq!(moved["components"][0], json!(10.0), "{moved}");
    }
}

/// Parts of one name are told apart by what they hold, and each part of the
/// package answers for one of the copy. The copy is the second of its name.
#[test]
fn parts_of_one_name_in_a_copy_are_each_held_against_one_of_the_package() {
    let wheels = |root: usize, at: [f64; 2]| {
        let parent = (root > 0).then_some(0);
        let mut set = vec![settings_instance("set", "Set", "Folder", parent)];
        for (id, x) in ["left", "right"].into_iter().zip(at) {
            let mut wheel = settings_instance(id, "Wheel", "Part", Some(root));
            let place = [x, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
            let place = json!({"_type": "CFrame", "components": place});
            wheel.properties.insert("CFrame".into(), place);
            set.push(wheel);
        }
        set
    };
    let package = settings_document(wheels(0, [1.0, 9.0]));
    let difference = |at: [f64; 2]| {
        let root = settings_instance("root", "ServerStorage", "ServerStorage", None);
        let first = settings_instance("first", "Set", "Folder", Some(0));
        let mut document = settings_document(vec![root, first]);
        document.instances.extend(wheels(2, at));
        let path = ["Set".to_string()];
        package_target_difference(&document, "ServerStorage", &path, &[2], &package).unwrap()
    };
    assert_eq!(difference([1.0, 9.0]), None);
    assert_eq!(difference([9.004, 1.004]), None);
    for at in [[1.001, 1.002], [1.0, 1.001]] {
        let told = difference(at).unwrap_or_default();
        assert!(told.contains("property CFrame"), "{at:?}: {told}");
    }
    for at in [[1.001, 5.0], [1.0, 1.001]] {
        let told = difference(at).unwrap_or_default();
        assert!(told.starts_with("1 of 3 instances differ"), "{told}");
    }

    let line = |values: Value| format!("Kit|Folder;properties={values};attributes={{}}");
    let other = line(json!({"B": 2, "D": 2}));
    let told = describe_fingerprint_difference(
        &line(json!({"C": 1, "D": 1})),
        &[&other],
        "target",
        "package",
    );
    let named = told.split("property ").skip(1);
    let named = named.map(|part| &part[..1]).collect::<String>();
    assert_eq!(named, "BCD", "{told}");
    let told = describe_fingerprint_difference(
        &line(json!({"D": 1})),
        &[&line(json!({"D": 2}))],
        "target",
        "package",
    );
    assert_eq!(told.matches("property D").count(), 1, "{told}");
}

/// A place whose store holds one id twice takes the link all the same: the
/// copy keeps the ids it had, and takes another where its own is taken.
#[test]
fn a_copy_takes_fresh_ids_where_its_own_are_taken() {
    let root = temp_dir("link-duplicate-ids");
    let package = settings_document(placed_car(0, [0.0; 3], 0.0));
    let mut instances = vec![settings_instance(
        "root",
        "ServerStorage",
        "ServerStorage",
        None,
    )];
    instances.extend(placed_car(1, [0.0; 3], 0.0));
    instances.push(settings_instance("seat", "Elsewhere", "Folder", Some(0)));
    let mut package = package;
    for (rows, of) in [
        (&mut instances, "here"),
        (&mut package.instances, "package"),
    ] {
        for name in ["Body", "Seat"] {
            let row = rows.iter_mut().find(|row| row.name == name);
            let own = format!("{name} {of}");
            row.unwrap()
                .properties
                .insert("UniqueId".into(), json!(own));
        }
    }
    let mut document = settings_document(instances);
    materialize_package_target(
        &mut document,
        PackageMaterialization {
            service_dir: &root.join("src").join("ServerStorage"),
            service: "ServerStorage",
            target_segments: &["Car".to_string()],
            target_ordinals: &[],
            package: &package,
            label: "Package",
            filesystem_target: true,
            plans_removals: true,
            external_references: &HashSet::from(["body".to_string()]),
            displace_into: None,
        },
    )
    .unwrap();
    let own = |name: &str| {
        let row = document.instances.iter().find(|row| row.name == name);
        row.unwrap().properties.get("UniqueId")
    };
    assert_eq!(own("Body"), Some(&json!("Body here")));
    assert_eq!(own("Seat"), None, "the ids of the package's own place");
    let id = |name: &str| {
        let mut found = (document.instances.iter()).filter(|instance| instance.name == name);
        let id = found.next().unwrap().settings_id.clone();
        assert!(found.next().is_none(), "{name}");
        id
    };
    assert_eq!(
        [id("Elsewhere"), id("Car"), id("Body")],
        ["seat", "car", "body"]
    );
    assert_ne!(id("Seat"), "seat");
    let ids = (document.instances.iter())
        .map(|instance| instance.settings_id.as_str())
        .collect::<HashSet<_>>();
    assert_eq!(ids.len(), document.instances.len());
    let driver = (document.instances.iter())
        .find(|instance| instance.name == "Driver")
        .unwrap();
    assert_eq!(driver.properties["Value"]["settingsId"], json!(id("Seat")));
    let _ = fs::remove_dir_all(&root);
}

/// The places of a shared link that differ are named with the instance and
/// the property, and a file that somebody put into a copy counts too.
#[test]
fn a_shared_copy_that_differs_names_what_differs() {
    let fixture = shared_fixture("shared-link-difference");
    let next = share_public(&fixture, false)["next"].clone();
    let unlink = "`rbx --place lobby upl ReplicatedStorage -i ";
    assert!(next.as_str().unwrap().contains(unlink), "{next}");
    let check = || {
        let mut args = test_link_apply_args(&fixture.race);
        args.check = true;
        match capture_json_output(|| link_apply(args)) {
            Ok(result) => result.to_string(),
            Err(error) => format!("{error:#}"),
        }
    };
    let ok = json!({ "race": "ok" });
    let differs = json!({ "race": "drift" });
    let status = shared_status(&fixture.root);
    assert_eq!(status["places"], ok);
    assert!(status.get("drift").is_none(), "{status}");
    let clean = check();
    assert!(clean.contains("\"drift\":null"), "{clean}");
    assert!(!clean.contains("\"drift\":{}"), "{clean}");

    let theme = |value: &'static str| {
        SharedFixture::edit_public_child(&fixture.race, "Panel", |panel| {
            panel.attributes["Theme"] = json!(value);
        });
    };
    theme("light");
    let status = shared_status(&fixture.root);
    assert_eq!(status["places"], differs);
    let said = "attribute Theme: target \"light\" vs package \"dark\"";
    let named = status["drift"]["race"].as_str().unwrap();
    assert!(named.contains("Panel") && named.contains(said), "{named}");
    let checked = check();
    assert!(checked.replace('\\', "").contains(said), "{checked}");
    theme("dark");
    assert_eq!(shared_status(&fixture.root)["places"], ok);

    let public = fixture
        .race
        .join("src")
        .join("ReplicatedStorage")
        .join("Public");
    let stray = public.join("Mine.luau");
    fs::write(&stray, "return 'mine'").unwrap();
    let status = shared_status(&fixture.root);
    assert_eq!(status["places"], differs);
    let named = status["drift"]["race"].as_str().unwrap();
    assert!(
        named.starts_with("stray file ") && named.ends_with("Mine.luau"),
        "{named}"
    );
    let checked = check();
    assert!(checked.contains("stray file "), "{checked}");
    link_apply(test_link_apply_args(&fixture.race)).unwrap();
    assert_eq!(shared_status(&fixture.root)["places"], ok);
    assert!(!stray.exists());
    let kept = fixture.race.join(".renium/link-replaced/public/Mine.luau");
    assert_eq!(fs::read_to_string(kept).unwrap(), "return 'mine'");

    let (mut document, at) = SharedFixture::public(&fixture.race);
    document.instances[at].name = "Elsewhere".into();
    (document.write_file(&SharedFixture::store(&fixture.race))).unwrap();
    let status = shared_status(&fixture.root);
    assert_eq!(status["places"], json!({ "race": "missing" }));
    assert!(status["drift"].is_null(), "{status}");

    let store = SharedFixture::store(&fixture.lobby);
    let mut document = SettingsBytecode::read_file(&store).unwrap();
    (document.instances.iter_mut())
        .filter(|row| row.class_name == "PackageLink")
        .for_each(|row| row.class_name = "Folder".into());
    document.write_file(&store).unwrap();
    assert!(share_public(&fixture, false)["next"].is_null());
    let _ = fs::remove_dir_all(&fixture.root);
}

/// A script that somebody put into a read-only copy is not in the package:
/// the check names its file, and the link waits until it is out of the way.
#[test]
fn a_file_beside_a_linked_copy_is_named_and_stays() {
    let root = temp_dir("link-stray-file");
    crate::tests::support::write_packed_link_project(&root);
    link_apply(test_link_apply_args(&root)).unwrap();
    let check = || {
        let mut args = test_link_apply_args(&root);
        args.check = true;
        match capture_json_output(|| link_apply(args)) {
            Ok(result) => result.to_string(),
            Err(error) => format!("{error:#}"),
        }
    };
    let clean = check();
    assert!(clean.contains("\"drift\":null"), "{clean}");
    let stray = root.join("src/ReplicatedStorage/Shared/Mine.luau");
    fs::write(&stray, "return 'mine'").unwrap();
    assert!(check().contains("stray file "), "{}", check());
    assert_eq!(test_link_status(&root)["targets"][0]["drift"], json!(true));
    let refused = link_apply(test_link_apply_args(&root)).unwrap_err();
    let refused = format!("{refused:#}");
    assert!(
        refused.contains("an unowned file that Renium will not delete")
            && refused.contains("Mine.luau"),
        "{refused}"
    );
    assert_eq!(fs::read_to_string(&stray).unwrap(), "return 'mine'");
    fs::remove_file(&stray).unwrap();
    link_apply(test_link_apply_args(&root)).unwrap();
    assert_eq!(check(), clean);
    let _ = fs::remove_dir_all(&root);
}

/// However many copies a package has, a push reads it once.
#[test]
fn a_push_reads_a_package_with_many_copies_once() {
    let root = temp_dir("link-package-reads");
    crate::tests::support::write_packed_link_project(&root);
    let store = root.join("instances").join("ReplicatedStorage.renium");
    let mut document = SettingsBytecode::read_file(&store).unwrap();
    let mut targets = vec![json!(["ReplicatedStorage", "Shared"])];
    for copy in 0..12 {
        let name = format!("Shared{copy}");
        targets.push(json!(["ReplicatedStorage", &name]));
        let at = document.instances.len();
        document.instances.push(settings_instance(
            format!("copy:{copy}"),
            name,
            "Folder",
            Some(0),
        ));
        let mut util = document.instances[2].clone();
        util.settings_id = format!("util:{copy}");
        util.parent_index = Some(at);
        document.instances.push(util);
    }
    document.write_file(&store).unwrap();
    let targets = (targets.iter())
        .map(|path| json!({"service": "ReplicatedStorage", "path": path}))
        .collect::<Vec<_>>();
    let link = json!({"version": 1, "broken": [], "links": [{
        "id": "shared", "readOnly": true, "targets": targets,
        "source": {"type": "local", "path": "links/shared.renium"},
    }]});
    fs::write(root.join("renium-link.json"), link.to_string()).unwrap();
    READ_ONLY_PACKAGE_READS.set(0);
    collect_editor_changes(&PushEditorChangesArgs {
        changed_paths: vec![store],
        ..PushEditorChangesArgs::new(
            ProjectSourceArgs::at(&root),
            BridgeConnectionArgs::local(0.0),
        )
    })
    .unwrap();
    assert_eq!(READ_ONLY_PACKAGE_READS.get(), 1);
    let _ = fs::remove_dir_all(&root);
}

/// A link whose copy was edited in the files stands in the way of what would
/// push it, and of nothing else.
#[test]
fn a_push_asks_only_the_links_it_can_reach() {
    let root = temp_dir("link-push-reach");
    crate::tests::support::write_packed_link_project(&root);
    let store = root.join("instances").join("ReplicatedStorage.renium");
    let mut document = SettingsBytecode::read_file(&store).unwrap();
    document.instances[1]
        .attributes
        .insert("Edited".into(), json!(true));
    for (id, name, parent) in [("editor:3", "Free", 0), ("editor:4", "Leaf", 3)] {
        document
            .instances
            .push(settings_instance(id, name, "Folder", Some(parent)));
    }
    document.write_file(&store).unwrap();
    let push = |ids: &[&str]| {
        collect_editor_changes(&PushEditorChangesArgs {
            changed_paths: vec![store.clone()],
            target_settings_ids: ids.iter().map(ToString::to_string).collect(),
            ..PushEditorChangesArgs::new(
                ProjectSourceArgs::at(&root),
                BridgeConnectionArgs::local(0.0),
            )
        })
        .map(drop)
        .map_err(|error| format!("{error:#}"))
    };
    for free in [&["editor:3"][..], &["editor:4"], &["editor:3", "editor:4"]] {
        assert_eq!(push(free), Ok(()), "{free:?}");
    }
    for linked in [&[][..], &["editor:0"], &["editor:1"], &["editor:2"]] {
        let refused = push(linked).unwrap_err();
        assert!(
            refused.contains("Cannot edit read-only link \"shared\""),
            "{linked:?}: {refused}"
        );
    }
    let _ = fs::remove_dir_all(&root);
}

/// A renamed copy of a script goes on as the copy it is, as a renamed package
/// does; one that is gone, and whose id stands on another script, does not.
#[test]
fn a_renamed_copy_of_a_script_keeps_its_link() {
    let dir = project_dir("link-renamed-script");
    let service_dir = dir.join("src").join("ReplicatedStorage");
    write_link_test_service(&service_dir);
    let store = service_settings_path(&service_dir);
    fs::create_dir_all(dir.join("links")).unwrap();
    let source = dir.join("links").join("Log.luau");
    fs::write(&source, "return 1").unwrap();
    let target = |name: &str| LinkTargetRef {
        service: "ReplicatedStorage".into(),
        path: vec!["ReplicatedStorage".into(), name.into()],
        ords: Vec::new(),
    };
    let manifest_path = dir.join("renium-link.json");
    let manifest = LinkManifest {
        version: LINK_MANIFEST_VERSION,
        cache_dir: None,
        links: vec![LinkEntry {
            id: "log".into(),
            read_only: false,
            source: LinkSource::Local {
                path: "links/Log.luau".into(),
            },
            targets: vec![target("Log")],
        }],
        broken: Vec::new(),
    };
    write_link_manifest(&manifest_path, &manifest).unwrap();
    let apply = || capture_json_output(|| link_apply(test_link_apply_args(&dir))).unwrap();
    let rename = |from: &str, to: &str| {
        let mut document = SettingsBytecode::read_file(&store).unwrap();
        let mut rows = document.instances.iter_mut();
        rows.find(|row| row.name == from).unwrap().name = to.into();
        document.write_file(&store).unwrap();
        let [from, to] = [from, to].map(|name| service_dir.join(format!("{name}.luau")));
        fs::rename(from, to).unwrap();
    };
    let targets = || {
        let manifest = read_link_manifest(&manifest_path).unwrap();
        let targets = manifest.links[0].targets.iter();
        let targets = targets.map(|target| target.path[1].clone());
        (targets.collect::<Vec<_>>(), manifest.broken.len())
    };
    let applied = apply();
    let changed = applied["changedPaths"].to_string();
    assert!(
        changed.contains("Log.luau") && changed.contains(".renium"),
        "{applied}"
    );
    let copy = service_dir.join("Log.luau");
    assert_eq!(fs::read_to_string(&copy).unwrap(), "return 1");
    let document = SettingsBytecode::read_file(&store).unwrap();
    let row = document.instances.iter().find(|row| row.name == "Log");
    let id = &row.unwrap().settings_id;
    assert_eq!(applied["links"][0]["settingsIds"], json!([id]), "{applied}");
    let lock = read_link_lock(&dir).unwrap();
    let mut locked = lock.entries["log"].targets.values();
    assert_eq!(locked.next().unwrap().settings_id.as_ref(), Some(id));

    // Its file alone moved since an import.
    let place = dir.join("Game.rbxl");
    fs::write(&place, "").unwrap();
    let scopes = [PathBuf::from("src")];
    let left = crate::snapshot::export::collect_publish_hashes(&dir, &scopes).unwrap();
    crate::automation::reconcile::remember_import(&dir, &place, &scopes, &left).unwrap();
    fs::rename(&copy, service_dir.join("Logs.luau")).unwrap();
    apply();
    assert_eq!(targets(), (vec!["Logs".to_string()], 0));
    assert!(!copy.exists());

    rename("Logs", "Logger");
    fs::write(&source, "return 2").unwrap();
    let applied = apply();
    assert_eq!(applied.get("warnings"), None, "{applied}");
    assert_eq!(targets(), (vec!["Logger".to_string()], 0));
    let moved = service_dir.join("Logger.luau");
    assert_eq!(fs::read_to_string(&moved).unwrap(), "return 2");
    assert!(!copy.exists());

    // A merge brought the source and the copy, and the lock of one side.
    fs::write(&source, "return 3").unwrap();
    fs::write(&moved, "return 3").unwrap();
    let applied = apply();
    assert_eq!(applied.get("warnings"), None, "{applied}");
    fs::write(&source, "return 4").unwrap();
    apply();
    assert_eq!(fs::read_to_string(&moved).unwrap(), "return 4");

    rename("Logger", "Other");
    let mut document = SettingsBytecode::read_file(&store).unwrap();
    let mut rows = document.instances.iter_mut();
    let row = rows.find(|row| row.name == "Other").unwrap();
    row.settings_id = "numbered-anew".into();
    document.write_file(&store).unwrap();
    let mut lock = read_link_lock(&dir).unwrap();
    for locked in lock.entries.get_mut("log").unwrap().targets.values_mut() {
        locked.settings_id = Some("numbered-anew".into());
    }
    write_link_lock(&dir, &lock).unwrap();
    let other = service_dir.join("Other.luau");
    fs::write(&other, "return 'mine'").unwrap();
    let applied = apply();
    assert!(
        applied["warnings"][0]
            .as_str()
            .unwrap()
            .contains("was deleted")
    );
    assert_eq!(targets(), (vec!["Logger".to_string()], 1));
    assert_eq!(fs::read_to_string(&other).unwrap(), "return 'mine'");
}

/// A project with the link `pkg` applied to `Pkg`, its store, the package and
/// what the store held before.
fn project_with_a_locked_id(name: &str) -> (PathBuf, PathBuf, PathBuf, SettingsBytecode) {
    let dir = project_dir(name);
    let service_dir = dir.join("src").join("ReplicatedStorage");
    fs::create_dir_all(&service_dir).unwrap();
    let settings_path = service_settings_path(&service_dir);
    let package_path = dir.join("links").join("pkg.renium");
    fs::create_dir_all(package_path.parent().unwrap()).unwrap();
    settings_document(vec![
        settings_instance("pkg", "Pkg", "Folder", None),
        settings_instance("part", "Part", "Part", Some(0)),
    ])
    .write_file(&package_path)
    .unwrap();
    let store = settings_document(vec![
        settings_instance("root", "ReplicatedStorage", "ReplicatedStorage", None),
        settings_instance("pkg", "Pkg", "Folder", Some(0)),
        settings_instance("part", "Part", "Part", Some(1)),
        settings_instance("other", "Other", "Folder", Some(0)),
        settings_instance("mine", "Mine", "Part", Some(3)),
    ]);
    store.write_file(&settings_path).unwrap();
    write_package_link_manifest(&dir, "ReplicatedStorage", true, &["Pkg"]);
    link_apply(test_link_apply_args(&dir)).unwrap();
    (dir, settings_path, package_path, store)
}

fn target_of(dir: &Path) -> Vec<String> {
    let manifest = read_link_manifest(&dir.join("renium-link.json")).unwrap();
    link_target_segments(&manifest.links[0].targets[0])
}

/// The instances of a store by the names of their parents and their own.
fn names_in(store: &Path) -> Vec<(String, String)> {
    let document = SettingsBytecode::read_file(store).unwrap();
    let rows = document.instances.iter().map(|row| {
        let above = row
            .parent_index
            .map(|above| &document.instances[above].name);
        (above.cloned().unwrap_or_default(), row.name.clone())
    });
    let mut names = rows.collect::<Vec<_>>();
    names.sort();
    names
}

/// The id a lock holds for a target can come to stand on another instance (a
/// store rebuilt from a place file is numbered anew, a removed instance's id
/// is given out again). Apply follows the id to a renamed target, also when a
/// new instance took the old name, never to an instance that is not the
/// target, and writes nothing when it cannot tell which of two it is.
#[test]
fn link_apply_follows_a_locked_id_only_to_its_target() {
    let (dir, settings_path, package_path, _) = project_with_a_locked_id("link-locked-id");
    let target = || target_of(&dir);
    let names = || names_in(&settings_path);
    let untouched = names();

    for elsewhere in ["part", "other", "mine"] {
        let mut lock = read_link_lock(&dir).unwrap();
        for locked in lock.entries.get_mut("pkg").unwrap().targets.values_mut() {
            locked.settings_id = Some(elsewhere.into());
        }
        write_link_lock(&dir, &lock).unwrap();
        link_apply(test_link_apply_args(&dir)).unwrap();
        assert_eq!(target(), ["Pkg"], "{elsewhere}");
        assert_eq!(names(), untouched, "{elsewhere}");
        let lock = read_link_lock(&dir).unwrap();
        let locked = lock.entries["pkg"].targets.values().next().unwrap();
        assert_eq!(locked.settings_id.as_deref(), Some("pkg"), "{elsewhere}");
    }

    let mut document = SettingsBytecode::read_file(&settings_path).unwrap();
    document.instances[1].name = "Renamed".into();
    document
        .instances
        .push(settings_instance("new", "Pkg", "Folder", Some(0)));
    let new = document.instances.len() - 1;
    document
        .instances
        .push(settings_instance("keep", "Keep", "Part", Some(new)));
    document.write_file(&settings_path).unwrap();
    // What it held when it was last applied is not known.
    let mut lock = read_link_lock(&dir).unwrap();
    lock.entries.get_mut("pkg").unwrap().files.clear();
    write_link_lock(&dir, &lock).unwrap();
    link_apply(test_link_apply_args(&dir)).unwrap();
    assert_eq!(target(), ["Renamed"]);
    assert!(names().contains(&("Pkg".to_string(), "Keep".to_string())));
    assert!(names().contains(&("Renamed".to_string(), "Part".to_string())));

    // Renamed while the package changed: what it held then tells it.
    let mut document = SettingsBytecode::read_file(&settings_path).unwrap();
    document.instances[1].name = "Later".into();
    document
        .instances
        .push(settings_instance("between", "Renamed", "Folder", Some(0)));
    document.write_file(&settings_path).unwrap();
    let packaged = SettingsBytecode::read_file(&package_path).unwrap();
    let mut newer = packaged.clone();
    newer
        .instances
        .push(settings_instance("wheel", "Wheel", "Part", Some(0)));
    newer.write_file(&package_path).unwrap();
    link_apply(test_link_apply_args(&dir)).unwrap();
    assert_eq!(target(), ["Later"]);
    assert!(names().contains(&("Later".to_string(), "Wheel".to_string())));

    // Back at the name and the package it had.
    let mut document = SettingsBytecode::read_file(&settings_path).unwrap();
    for node in &mut document.instances {
        match node.name.as_str() {
            "Later" => node.name = "Renamed".into(),
            "Renamed" => node.name = "Between".into(),
            _ => {}
        }
    }
    document.write_file(&settings_path).unwrap();
    packaged.write_file(&package_path).unwrap();
    link_apply(test_link_apply_args(&dir)).unwrap();
    assert_eq!(target(), ["Renamed"]);

    // Renamed again with a change of its own, and another instance under the name it had.
    let mut document = SettingsBytecode::read_file(&settings_path).unwrap();
    document.instances[1].name = "Edited".into();
    document
        .instances
        .push(settings_instance("extra", "Extra", "Part", Some(1)));
    document
        .instances
        .push(settings_instance("squatter", "Renamed", "Folder", Some(0)));
    document.write_file(&settings_path).unwrap();
    let unclear = names();
    let (result, warnings) = commands::apply_project_links(
        &test_link_apply_args(&dir),
        &dir,
        &dir.join("src"),
        &dir.join("renium-link.json"),
        read_link_manifest(&dir.join("renium-link.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(warnings, 1, "{result}");
    let warning = result["warnings"][0].as_str().unwrap();
    assert!(
        warning.contains("rbx lkm") && !warning.contains("(ords"),
        "{warning}"
    );
    assert_eq!(target(), ["Renamed"]);
    assert_eq!(names(), unclear);

    // Forcing the target says the instance at its path is the target.
    let mut forced = test_link_apply_args(&dir);
    forced.force_target =
        vec![r#"{"service":"ReplicatedStorage","path":["ReplicatedStorage","Renamed"]}"#.into()];
    link_apply(forced).unwrap();
    assert_eq!(target(), ["Renamed"]);
    assert!(names().contains(&("Renamed".to_string(), "Part".to_string())));
    assert!(names().contains(&("Edited".to_string(), "Extra".to_string())));
}

#[test]
fn a_deleted_target_is_not_what_carries_its_id_now() {
    let (dir, settings_path, _, store) = project_with_a_locked_id("link-deleted-target");
    let target = || target_of(&dir);
    let names = || names_in(&settings_path);

    // The target is deleted, and its id stands on an instance with none of the package's children,
    // on one of another class, or on the target of another link.
    let root = settings_instance("root", "ReplicatedStorage", "ReplicatedStorage", None);
    let on = |name: &str, class: &str| settings_instance("pkg", name, class, Some(0));
    let part = |parent: usize| settings_instance("part", "Part", "Part", Some(parent));
    let other = settings_instance("other", "Other", "Folder", Some(0));
    let mut gone = vec![root.clone(), on("Unrelated", "Folder")];
    for left in [
        vec![root.clone(), on("Unrelated", "Model"), part(1)],
        vec![root.clone(), on("Unrelated", "Folder"), other, part(2)],
        vec![root, on("Second", "Folder"), part(1)],
        gone.clone(),
    ] {
        let second = left[1].name == "Second";
        store.write_file(&settings_path).unwrap();
        let targets: &[&str] = if second { &["Pkg", "Second"] } else { &["Pkg"] };
        write_package_link_manifest(&dir, "ReplicatedStorage", true, targets);
        fs::remove_file(link_lock_path(&dir)).unwrap();
        link_apply(test_link_apply_args(&dir)).unwrap();
        let count = left.len();
        settings_document(left).write_file(&settings_path).unwrap();
        link_apply(test_link_apply_args(&dir)).unwrap();
        let manifest = read_link_manifest(&dir.join("renium-link.json")).unwrap();
        assert_eq!(target(), ["Pkg"]);
        assert_eq!(manifest.broken.len(), 1, "{:?}", names());
        assert_eq!(names().len(), count);
    }

    // Its id went with it: an instance that carries it later is not the target either.
    write_package_link_manifest(&dir, "ReplicatedStorage", true, &["Pkg"]);
    gone.push(settings_instance("part", "Part", "Part", Some(1)));
    gone.push(settings_instance("own", "Own", "Part", Some(1)));
    settings_document(gone).write_file(&settings_path).unwrap();
    link_apply(test_link_apply_args(&dir)).unwrap();
    assert_eq!(target(), ["Pkg"]);
    assert!(names().contains(&("Unrelated".to_string(), "Own".to_string())));
}

#[test]
fn link_apply_package_refuses_removing_instance_referenced_by_unloaded_v12_store() {
    let dir = project_dir("link-apply-unloaded-ref");
    let ws_dir = dir.join("src").join("Workspace");
    let rs_dir = dir.join("src").join("ReplicatedStorage");
    fs::create_dir_all(&ws_dir).unwrap();
    fs::create_dir_all(&rs_dir).unwrap();
    let ws_store = service_settings_path(&ws_dir);
    let rs_store = service_settings_path(&rs_dir);
    settings_document(vec![settings_instance(
        "rs-root",
        "ReplicatedStorage",
        "ReplicatedStorage",
        None,
    )])
    .write_file(&rs_store)
    .unwrap();
    let package_path = dir.join("links").join("pkg.renium");
    fs::create_dir_all(package_path.parent().unwrap()).unwrap();
    settings_document(vec![
        settings_instance("pkg-root", "Pkg", "Folder", None),
        settings_instance("pkg-child", "Target", "Part", Some(0)),
    ])
    .write_file(&package_path)
    .unwrap();
    write_package_link_manifest(&dir, "ReplicatedStorage", true, &["Pkg"]);
    link_apply(test_link_apply_args(&dir)).unwrap();

    let rs_doc = SettingsBytecode::read_file(&rs_store).unwrap();
    let target_id = rs_doc
        .instances
        .iter()
        .find(|inst| inst.name == "Target")
        .unwrap()
        .settings_id
        .clone();
    let mut ref_holder = settings_instance("ws-ref", "Holder", "ObjectValue", Some(0));
    ref_holder.properties.insert(
        "Value".into(),
        json!({
            "_type": "Ref",
            "settingsId": target_id,
            "pathSegments": ["ReplicatedStorage", "Pkg", "Target"],
            "pathOrdinals": [1, 1, 1],
        }),
    );
    settings_document(vec![
        settings_instance("ws-root", "Workspace", "Workspace", None),
        ref_holder,
    ])
    .write_file(&ws_store)
    .unwrap();

    settings_document(vec![settings_instance("pkg-root", "Pkg", "Folder", None)])
        .write_file(&package_path)
        .unwrap();
    let err = link_apply(test_link_apply_args(&dir)).unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("would remove ReplicatedStorage.Pkg.Target ("),
        "{msg}"
    );
    assert!(msg.contains(": Workspace.Holder."), "{msg}");
}

#[test]
fn the_stores_that_refer_to_an_instance_are_named_in_order() {
    let services = ["Lighting", "Players", "SoundService", "StarterGui", "Teams"];
    let store = |service: &str| PathBuf::from(format!("instances/{service}.renium"));
    let mut documents = HashMap::new();
    for service in services {
        let mut holder = settings_instance("holder", "Holder", "ObjectValue", Some(0));
        let target = json!({"_type": "Ref", "settingsId": "target"});
        holder.properties.insert("Value".into(), target);
        let root = settings_instance("root", service, service, None);
        documents.insert(store(service), settings_document(vec![root, holder]));
    }
    let name = "ReplicatedStorage";
    let target = settings_instance("target", "Target", "Folder", Some(0));
    let root = settings_instance("root", name, name, None);
    let mut own = settings_instance("own", "Own", "ObjectValue", Some(0));
    let value = json!({"_type": "Ref", "settingsId": "target", "pathSegments": [name, "Target"]});
    own.properties.insert("Value".into(), value);
    documents.insert(store(name), settings_document(vec![root, target, own]));
    let expected = services.map(|service| format!("{service}.renium: {service}.Holder"));
    for gone in [false, true] {
        let own = documents.get_mut(&store(name)).unwrap();
        (own.instances).retain(|row| !gone || row.settings_id != "target");
        let found = external_reference_sources(&documents, &store(name), "target");
        assert_eq!(found, expected, "{gone}");
    }
}

#[test]
fn an_update_gives_a_reference_to_its_target_the_id_that_it_has_now() {
    let dir = project_dir("link-stale-reference");
    let [ws_store, rs_store] = ["Workspace", "ReplicatedStorage"].map(|service| {
        let folder = dir.join("src").join(service);
        fs::create_dir_all(&folder).unwrap();
        service_settings_path(&folder)
    });
    write_link_test_service(&dir.join("src/ReplicatedStorage"));
    write_package_link_manifest(&dir, "ReplicatedStorage", true, &["Pkg"]);
    write_code_package(&dir, "return 1");
    link_apply(test_link_apply_args(&dir)).unwrap();
    let mut holder = settings_instance("ws-ref", "Holder", "ObjectValue", Some(0));
    let value = json!({
        "_type": "Ref",
        "settingsId": "of-before",
        "pathSegments": ["ReplicatedStorage", "Pkg", "Code"],
        "pathOrdinals": [1, 1, 1],
    });
    holder.properties.insert("Value".into(), value);
    settings_document(vec![
        settings_instance("ws-root", "Workspace", "Workspace", None),
        holder,
    ])
    .write_file(&ws_store)
    .unwrap();
    write_code_package(&dir, "return 2");
    link_apply(test_link_apply_args(&dir)).unwrap();
    let named = |store: &Path, name: &str| {
        let store = SettingsBytecode::read_file(store).unwrap();
        let mut instances = store.instances.into_iter();
        instances.find(|instance| instance.name == name).unwrap()
    };
    let target = named(&rs_store, "Code").settings_id;
    let held = &named(&ws_store, "Holder").properties["Value"];
    assert_eq!(held["settingsId"], json!(target));
}

#[test]
fn link_manifest_rejects_duplicate_ids() {
    let root = temp_dir("manifest-duplicate-id");
    let path = root.join("renium-link.json");
    fs::write(
            &path,
            r#"{
                "version": 1,
                "links": [
                    {"id":"dup","readOnly":true,"source":{"type":"local","path":"links/a.renium"},"targets":[{"service":"ReplicatedStorage","path":["ReplicatedStorage","A"],"ords":[]}]},
                    {"id":"dup","readOnly":true,"source":{"type":"local","path":"links/b.renium"},"targets":[{"service":"ReplicatedStorage","path":["ReplicatedStorage","B"],"ords":[]}]}
                ],
                "broken": []
            }"#,
        )
        .unwrap();

    let error = format!(
        "{:#}",
        read_link_manifest(&path)
            .err()
            .expect("duplicate ids should be rejected")
    );
    assert!(error.contains("duplicate renium-link id"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn link_add_unbreaks_matching_target() {
    let dir = project_dir("link-add-unbreaks");
    let manifest_path = dir.join("renium-link.json");
    fs::write(
        &manifest_path,
        r#"{
                "version":1,
                "links":[{
                    "id":"pkg",
                    "source":{"type":"local","path":"links/pkg.renium"},
                    "targets":[{"service":"ReplicatedStorage","path":["ReplicatedStorage","Pkg"]}]
                }],
                "broken":[{"service":"ReplicatedStorage","path":["ReplicatedStorage","Pkg"]}]
            }"#,
    )
    .unwrap();

    link_add(LinkAddArgs {
        project: ProjectSourceArgs {
            project_root: dir.clone(),
            src_root: PathBuf::from("src"),
        },
        manifest: PathBuf::from("renium-link.json"),
        id: Some("pkg".into()),
        source_type: "local".into(),
        source: None,
        source_ref: None,
        source_subpath: None,
        target: link_target_args("ReplicatedStorage", r#"["ReplicatedStorage","Pkg"]"#),
        pretty: false,
    })
    .unwrap();

    let manifest = read_link_manifest(&manifest_path).unwrap();
    assert_eq!(manifest.links[0].targets.len(), 1);
    assert!(manifest.broken.is_empty());
}

#[test]
fn a_link_names_a_package_of_the_library_the_same_on_every_computer() {
    if !crate::tests::support::runs_for_a_new_user(
        "project::package_links::tests::a_link_names_a_package_of_the_library_the_same_on_every_computer",
    ) {
        return;
    }
    let dir = project_dir("link-add-library");
    let package = renium_global_packages_dir().join("tools/pkg.renium");
    fs::create_dir_all(package.parent().unwrap()).unwrap();
    settings_document(vec![settings_instance("pkg:0", "Pkg", "Folder", None)])
        .write_file(&package)
        .unwrap();
    link_add(LinkAddArgs {
        project: ProjectSourceArgs {
            project_root: dir.clone(),
            src_root: PathBuf::from("src"),
        },
        manifest: PathBuf::from("renium-link.json"),
        id: Some("pkg".into()),
        source_type: "local".into(),
        source: Some(package.to_string_lossy().into_owned()),
        source_ref: None,
        source_subpath: None,
        target: link_target_args("ReplicatedStorage", r#"["ReplicatedStorage","Pkg"]"#),
        pretty: false,
    })
    .unwrap();
    let manifest = read_link_manifest(&dir.join("renium-link.json")).unwrap();
    assert_eq!(
        manifest.links[0].source.summary(),
        "local:~global/tools/pkg.renium"
    );
}

#[test]
fn a_changed_copy_of_a_shared_folder_is_told_with_what_differs() {
    let fixture = shared_fixture("shared-link-drift");
    share_public(&fixture, false);
    let differs = || {
        let status = shared_status(&fixture.root);
        let drift = status["drift"]["race"].as_str().map(str::to_string);
        assert_eq!(drift.is_some(), status["places"]["race"] == "drift");
        drift
    };
    assert_eq!(differs(), None);
    let theme = |theme: &'static str| {
        SharedFixture::edit_public_child(&fixture.race, "Panel", |panel| {
            panel.attributes.insert("Theme".into(), json!(theme));
        });
    };
    theme("light");
    let panel = differs().unwrap();
    assert!(panel.contains("Panel"), "{panel}");
    theme("dark");
    let loose = fixture.race.join("src/ReplicatedStorage/Public/Loose.luau");
    fs::write(&loose, "return 0").unwrap();
    let stray = differs().unwrap();
    assert!(
        stray.starts_with("stray file ") && stray.ends_with("Loose.luau"),
        "{stray}"
    );
    fs::remove_file(loose).unwrap();
    SharedFixture::edit_public_child(&fixture.race, "Config", |config| {
        config.properties.insert("Source".into(), json!("return 1"));
    });
    let inside = differs().unwrap();
    assert!(inside.contains("inside the store"), "{inside}");
}

#[test]
fn a_shared_folder_renamed_in_its_place_is_told_with_what_names_it_anew() {
    let fixture = shared_fixture("shared-link-renamed");
    share_public(&fixture, true);
    let status = shared_status(&fixture.root);
    assert_eq!(status["src"], "lobby", "{status}");
    assert_eq!(status["path"], json!(["Public"]), "{status}");
    for empty in ["drift", "errors"] {
        assert!(status.get(empty).is_none(), "{status}");
    }
    let (mut document, public) = SharedFixture::public(&fixture.lobby);
    document.instances[public].name = "Common".into();
    document
        .write_file(&SharedFixture::store(&fixture.lobby))
        .unwrap();
    let told = shared_status(&fixture.root).to_string();
    assert!(
        told.contains("is not in lobby any more") && told.contains("rbx --place lobby lkp --share"),
        "{told}"
    );
}

#[test]
fn a_shared_link_needs_a_name_and_a_place_that_files_can_have() {
    let fixture = shared_fixture("shared-link-names");
    let args = |id: &str| LinkPackArgs {
        project: ProjectSourceArgs {
            project_root: fixture.lobby.clone(),
            src_root: PathBuf::from("src"),
        },
        manifest: PathBuf::from("renium-link.json"),
        link_folder: None,
        id: Some(id.into()),
        target: link_target_args("ReplicatedStorage", r#"["ReplicatedStorage","Public"]"#),
        share: true,
        all_places: false,
        pretty: false,
    };
    let refused = capture_json_output(|| link_pack(args("../public"))).unwrap_err();
    assert!(format!("{refused:#}").contains("link id"), "{refused:#}");
    capture_json_output(|| link_pack(args("public"))).unwrap();
    let file = fixture.root.join("renium.experience.json");
    let mut experience: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    experience["sharedLinks"][0]["path"] = json!(["ReplicatedStorage"]);
    fs::write(&file, experience.to_string()).unwrap();
    let refused = behind_shared_note(&fixture.race).unwrap_err();
    assert!(
        format!("{refused:#}").contains("Invalid shared link public"),
        "{refused:#}"
    );
}

#[test]
fn a_reference_is_to_what_its_path_or_its_own_store_has() {
    let store = |service: &str| service_settings_path(&Path::new("src").join(service));
    let held = |reference: Value| {
        let mut holder = settings_instance("holder", "Holder", "ObjectValue", Some(0));
        holder.properties.insert("Value".into(), reference);
        let workspace = settings_document(vec![
            settings_instance("root", "Workspace", "Workspace", None),
            holder,
            settings_instance("x", "Other", "Folder", Some(0)),
        ]);
        let storage = settings_instance("root", "ServerStorage", "ServerStorage", None);
        let mut documents = HashMap::from([
            (store("Workspace"), workspace),
            (store("ServerStorage"), settings_document(vec![storage])),
        ]);
        super::canonicalize_loaded_settings_documents(&mut documents).unwrap();
        documents[&store("Workspace")].instances[1].properties["Value"].clone()
    };
    let elsewhere = json!({
        "_type": "Ref", "settingsId": "x", "pathSegments": ["ServerStorage", "Gone"],
        "pathOrdinals": [1, 1],
    });
    assert_eq!(held(elsewhere)["pathSegments"][1], "Gone");
    let here = json!({
        "_type": "Ref", "instanceIndex": 3, "pathSegments": ["Workspace", "Gone"],
        "pathOrdinals": [1, 1],
    });
    assert_eq!(held(here)["settingsId"], "x");
}

#[test]
fn a_model_moved_over_and_over_keeps_a_proper_rotation() {
    let (sin, cos) = 0.7f64.sin_cos();
    let noisy = 0.99998;
    let saved = json!([
        1.0,
        2.0,
        3.0,
        cos * noisy,
        0.0,
        sin * noisy,
        0.0,
        noisy,
        0.0,
        -sin * noisy,
        0.0,
        cos * noisy
    ]);
    let mut place = LinkCFrame::from_json(&saved).unwrap();
    for _ in 0..50 {
        place = place.then(LinkCFrame::from_json(&saved).unwrap().inverse());
        place = place.then(LinkCFrame::from_json(&saved).unwrap());
    }
    for axis in 0..3 {
        let length = (0..3)
            .map(|row| place.rotation[row][axis].powi(2))
            .sum::<f64>();
        assert!((length - 1.0).abs() < 1e-9, "axis {axis}: {length}");
    }
    assert!((place.position[0] - 1.0).abs() < 1e-9);
    // What is compared is rounded, what is stored is not.
    let exact = json!([
        0.123_456_f32,
        2.0,
        3.0,
        1.0,
        0.0,
        0.0,
        0.0,
        1.0,
        0.0,
        0.0,
        0.0,
        1.0
    ]);
    let place = LinkCFrame::from_json(&exact).unwrap();
    for (rounded, told) in [(true, json!(0.1235)), (false, exact[0].clone())] {
        assert_eq!(place.to_json(rounded)["components"][0], told);
    }
}

/// A folder of the project that stands below a service as a store of its own.
#[test]
fn a_renamed_copy_in_a_mapped_folder_is_followed() {
    let dir = temp_dir("link-mapped-rename");
    let kit = dir.join("kit");
    fs::create_dir_all(&kit).unwrap();
    let mapped = r#"{"schemaVersion": 1, "mounts": [{"source": "kit", "target": "ReplicatedStorage.Kit.Inner"}]}"#;
    let project = dir.join("renium.project.jsonc");
    fs::write(&project, mapped).unwrap();
    config::load_project(Some(&project), None).unwrap();
    write_link_test_service(&dir.join("src/ReplicatedStorage"));
    let store = service_settings_path(&kit);
    settings_document(vec![settings_instance("inner", "Inner", "Folder", None)])
        .write_file(&store)
        .unwrap();
    let manifest_path = dir.join("renium-link.json");
    let path = |name: &str| ["ReplicatedStorage", "Kit", "Inner", name].map(str::to_string);
    write_package_link_manifest(&dir, "ReplicatedStorage", true, &["Pkg"]);
    let mut manifest = read_link_manifest(&manifest_path).unwrap();
    manifest.links[0].targets[0].path = path("Pkg").to_vec();
    write_link_manifest(&manifest_path, &manifest).unwrap();
    write_code_package(&dir, "return 1");
    let rename = |to: &str, before: Option<&str>| {
        link_apply(test_link_apply_args(&dir)).unwrap();
        let mut document = SettingsBytecode::read_file(&store).unwrap();
        let mut rows = document.instances.iter_mut();
        rows.find(|row| row.name.starts_with("Pkg")).unwrap().name = to.into();
        if let Some(name) = before {
            let other = settings_instance("other", name, "Folder", Some(0));
            document.instances.push(other);
            let last = document.instances.len() - 1;
            document.instances.swap(1, last);
            for row in &mut document.instances {
                row.parent_index = row.parent_index.map(|at| if at == 1 { last } else { at });
            }
        }
        document.write_file(&store).unwrap();
        link_apply(test_link_apply_args(&dir)).unwrap();
        let manifest = read_link_manifest(&manifest_path).unwrap();
        assert!(manifest.broken.is_empty());
        let target = &manifest.links[0].targets[0];
        (target.path.clone(), target.ords.clone())
    };
    assert_eq!(rename("Pkg2", None), (path("Pkg2").to_vec(), vec![]));
    let second = rename("Same", Some("Same"));
    assert_eq!(second, (path("Same").to_vec(), vec![1, 1, 1, 2]));
}

#[test]
fn links_that_lead_where_they_did_leave_their_file_as_it_is() {
    let dir = project_dir("link-untouched");
    write_link_test_service(&dir.join("src/ReplicatedStorage"));
    write_package_link_manifest(&dir, "ReplicatedStorage", true, &["Pkg"]);
    write_code_package(&dir, "return 1");
    link_apply(test_link_apply_args(&dir)).unwrap();
    let path = dir.join("renium-link.json");
    let written = fs::read_to_string(&path).unwrap() + "\n\n";
    fs::write(&path, &written).unwrap();
    write_code_package(&dir, "return 2");
    link_apply(test_link_apply_args(&dir)).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), written);

    let merged = format!("<<<<<<< ours\n{written}=======\n{written}>>>>>>> theirs\n");
    fs::write(&path, merged).unwrap();
    let told = read_link_manifest(&path).err().unwrap().to_string();
    let says = "renium-link.json holds a merge conflict; `rbx vcm --staged renium-link.json`";
    assert!(told.starts_with(says), "{told}");
}

#[test]
fn sharing_again_brings_a_place_the_copy_it_lost() {
    let fixture = shared_fixture("shared-link-again");
    share_public(&fixture, true);
    let path = fixture.race.join("renium-link.json");
    let mut manifest = read_link_manifest(&path).unwrap();
    let public = manifest.links[0].targets[0].path.clone();
    *manifest.links[0].targets[0].path.last_mut().unwrap() = "Elsewhere".into();
    write_link_manifest(&path, &manifest).unwrap();
    share_public(&fixture, true);
    let manifest = read_link_manifest(&path).unwrap();
    let targets = manifest.links[0].targets.iter();
    assert!(
        targets
            .map(|target| &target.path)
            .any(|path| *path == public)
    );
}

#[test]
fn shared_link_all_places_creates_missing_roots() {
    let fixture = shared_fixture("shared-link-all-places");
    let scripts = fixture.menu.join("code/ReplicatedStorage");
    fs::create_dir_all(scripts.parent().unwrap()).unwrap();
    fs::rename(fixture.menu.join("src/ReplicatedStorage"), &scripts).unwrap();
    let project = r#"{"schemaVersion":1,"sourceRoot":"code"}"#;
    fs::write(fixture.menu.join("renium.project.jsonc"), project).unwrap();
    let status = |experience| {
        link_status(LinkStatusArgs {
            project: ProjectSourceArgs::at(&fixture.root),
            manifest: PathBuf::from("renium-link.json"),
            cache_dir: None,
            experience,
            pretty: false,
        })
    };
    let nothing_shared = status(false).unwrap_err().to_string();
    assert!(
        nothing_shared.contains("Choose a place with --place"),
        "{nothing_shared}"
    );
    let result = share_public(&fixture, true);
    assert!(status(false).is_ok());
    assert_eq!(result["linked"], json!(["menu", "race"]));
    assert!(result.get("skipped").is_none());
    assert!(scripts.join("Public/Config.luau").is_file());
    let next = result["next"].as_str().unwrap();
    assert!(
        next.contains("`rbx --place lobby upl ReplicatedStorage -i ReplicatedStorage.Public`"),
        "{next}"
    );
    let (menu, public) = SharedFixture::public(&fixture.menu);
    assert_eq!(
        SharedFixture::child_names(&menu, public),
        ["Config", "Panel", "TopbarPlus"]
    );
    assert_eq!(
        shared_status(&fixture.root)["places"],
        json!({ "menu": "ok", "race": "ok" })
    );
    let mut args = test_link_apply_args(&fixture.root);
    args.experience = true;
    let applied = capture_json_output(|| link_apply(args)).unwrap();
    assert!(
        applied["shared"][0].to_string().contains("lobby"),
        "{applied}"
    );
    let _ = fs::remove_dir_all(&fixture.root);
}

#[test]
fn link_apply_strict_fails_on_warnings() {
    let dir = project_dir("apply-strict");
    let src_root = dir.join("src");
    write_link_test_service(&src_root.join("ReplicatedStorage"));
    write_link_manifest(
        &dir.join("renium-link.json"),
        &LinkManifest {
            version: LINK_MANIFEST_VERSION,
            cache_dir: None,
            links: vec![LinkEntry {
                id: "missing".into(),
                read_only: true,
                source: LinkSource::Local {
                    path: "links/DoesNotExist.luau".into(),
                },
                targets: vec![LinkTargetRef {
                    service: "ReplicatedStorage".into(),
                    path: vec!["ReplicatedStorage".into(), "Missing".into()],
                    ords: Vec::new(),
                }],
            }],
            broken: Vec::new(),
        },
    )
    .unwrap();

    link_apply(test_link_apply_args(&dir)).unwrap();
    let mut strict_args = test_link_apply_args(&dir);
    strict_args.strict = true;
    let error = link_apply(strict_args).unwrap_err();
    assert!(error.to_string().contains("--strict"));
}

#[test]
fn consumer_commands_leave_the_shared_package_alone() {
    let fixture = shared_fixture("shared-link-consumer");
    let refused = share_public_from(&fixture.lobby, Some("../out"), false).unwrap_err();
    assert!(format!("{refused:#}").contains("link id"), "{refused:#}");
    share_public(&fixture, false);
    let package = fixture.root.join("links").join("public.renium");
    let again = share_public_from(&fixture.race, Some("mine"), false).unwrap_err();
    assert!(
        format!("{again:#}").starts_with("ReplicatedStorage.Public overlaps link \"public\""),
        "{again:#}"
    );

    assert!(
        local_project_package_paths(&fixture.race)
            .unwrap()
            .is_empty()
    );
    let resave = link_pack(LinkPackArgs {
        project: ProjectSourceArgs {
            project_root: fixture.race.clone(),
            src_root: PathBuf::from("src"),
        },
        manifest: PathBuf::from("renium-link.json"),
        link_folder: None,
        id: None,
        target: link_target_args("ReplicatedStorage", r#"["ReplicatedStorage","Public"]"#),
        share: false,
        all_places: false,
        pretty: false,
    })
    .unwrap_err();
    assert!(format!("{resave:#}").contains("shared from another place"));

    let deleted = capture_json_output(|| {
        link_delete_package(LinkDeletePackageArgs {
            project: ProjectSourceArgs {
                project_root: fixture.race.clone(),
                src_root: PathBuf::from("src"),
            },
            manifest: PathBuf::from("renium-link.json"),
            id: "public".into(),
            action: "unlink-uses".into(),
            pretty: false,
        })
    })
    .unwrap();
    assert_eq!(deleted["deletedPackage"], Value::Null);
    assert!(package.is_file());
    assert!(shared_status(&fixture.root).get("places").is_none());
    let _ = fs::remove_dir_all(&fixture.root);
}

#[test]
fn link_apply_file_target_respects_write_policy() {
    for read_only in [false, true] {
        let dir = project_dir(if read_only {
            "apply-readonly-file"
        } else {
            "apply-writable-file"
        });
        let service_dir = dir.join("src/ReplicatedStorage");
        write_link_test_service(&service_dir);
        let canonical = dir.join("links/Logger.luau");
        fs::create_dir_all(canonical.parent().unwrap()).unwrap();
        fs::write(&canonical, "return 1\n").unwrap();
        write_single_file_link_manifest(&dir, read_only);
        link_apply(test_link_apply_args(&dir)).unwrap();

        let mirror = service_dir.join("Logger.luau");
        set_path_readonly(&mirror, false).unwrap();
        fs::write(&mirror, "return 2\n").unwrap();
        link_apply(test_link_apply_args(&dir)).unwrap();
        assert_eq!(
            fs::read_to_string(&mirror).unwrap(),
            if read_only {
                "return 1\n"
            } else {
                "return 2\n"
            }
        );
        if !read_only {
            fs::write(&canonical, "return 3\n").unwrap();
            link_apply(test_link_apply_args(&dir)).unwrap();
            assert_eq!(fs::read_to_string(&mirror).unwrap(), "return 2\n");
        }
        set_path_readonly(&mirror, false).unwrap();
    }
}

/// Such an instance is found without reading the whole store.
#[test]
fn a_new_text_of_a_linked_file_names_the_instance_it_has() {
    let dir = project_dir("link-file-text");
    let service_dir = dir.join("src/ReplicatedStorage");
    write_link_test_service(&service_dir);
    let canonical = dir.join("links/Logger.luau");
    fs::create_dir_all(canonical.parent().unwrap()).unwrap();
    write_single_file_link_manifest(&dir, true);
    let apply = |text: &str| {
        fs::write(&canonical, text).unwrap();
        capture_json_output(|| link_apply(test_link_apply_args(&dir))).unwrap()
    };
    let made = apply("return 1\n");
    let id = (made["links"][0]["rootSettingsId"].as_str().unwrap()).to_owned();
    let named = json!([format!("ReplicatedStorage/{id}")]);
    for told in [made, apply("return 2\n")] {
        assert_eq!(told["changedSettingsIds"], named, "{told}");
    }

    let store = service_settings_path(&service_dir);
    let holds = |file: &str| {
        let bytes = fs::read(&store).unwrap();
        let structure = crate::settings::bytecode::blocks::BlockStore::open(&bytes)
            .and_then(|store| store.structure())
            .unwrap();
        let path = service_dir.join(file);
        let spec = crate::editor::paths::infer_editor_source_path_spec_in_service(
            &service_dir,
            "ReplicatedStorage",
            &path,
        );
        commands::mirror_structure_matches_spec(&bytes, &structure, &spec.unwrap()).unwrap()
    };
    assert_eq!(holds("Logger.luau"), Some(id));
    assert_eq!(holds("Logger.client.luau"), None);
    assert_eq!(holds("Other.luau"), None);
    let mut document = SettingsBytecode::read_file(&store).unwrap();
    let logger = document
        .instances
        .iter_mut()
        .find(|row| row.name == "Logger");
    let client = crate::editor::paths::editor_run_context_value("Client");
    (logger.unwrap().properties).insert("RunContext".into(), client);
    document.write_file(&store).unwrap();
    assert_eq!(holds("Logger.luau"), None, "what it was before stays there");
}

fn write_single_file_link_manifest(dir: &Path, read_only: bool) {
    write_link_manifest(
        &dir.join("renium-link.json"),
        &LinkManifest {
            version: LINK_MANIFEST_VERSION,
            cache_dir: None,
            links: vec![LinkEntry {
                id: "logger".into(),
                read_only,
                source: LinkSource::Local {
                    path: "links/Logger.luau".into(),
                },
                targets: vec![LinkTargetRef {
                    service: "ReplicatedStorage".into(),
                    path: vec!["ReplicatedStorage".into(), "Logger".into()],
                    ords: Vec::new(),
                }],
            }],
            broken: Vec::new(),
        },
    )
    .unwrap();
}

#[test]
fn a_clone_that_holds_commands_is_none_of_ours() {
    let dir = crate::tests::support::temp_dir("plain-clone");
    fs::create_dir_all(dir.join(".git")).unwrap();
    let made = "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n[remote \"origin\"]\n\turl = https://example.com/a.git\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n[branch \"main\"]\n\tremote = origin\n";
    for (added, plain) in [
        ("", true),
        ("[lfs]\n\trepositoryformatversion = 0\n", true),
        ("[core]\n\tfsmonitor = a\n", false),
        ("[core] fsmonitor = a\n", false),
        ("[remote \"origin\"]\n\tuploadpack = a\n", false),
        ("[include]\n\tpath = a\n", false),
    ] {
        fs::write(dir.join(".git/config"), format!("{made}{added}")).unwrap();
        assert_eq!(is_plain_clone(&dir), plain, "{added}");
    }
}

#[test]
fn a_git_source_is_no_option_of_git() {
    let manifest = |url: &str, git_ref: &str| {
        let source = json!({"type": "git", "url": url, "ref": git_ref});
        let link = json!({"id": "a", "source": source, "targets": []});
        parse_link_manifest(&json!({"version": 1, "links": [link], "broken": []}).to_string())
    };
    manifest("https://example.com/a.git", "main").unwrap();
    for (url, git_ref) in [("--upload-pack=a", "main"), ("../a", "--upload-pack=a")] {
        let error = format!("{:#}", manifest(url, git_ref).err().unwrap());
        assert!(error.contains("no Git address or ref"), "{error}");
    }
}

/// Only the services that hold an instance of a read-only package are read
/// whole for it.
#[test]
fn a_read_only_package_touches_the_service_it_stands_in() {
    let of = |services: &[&str]| {
        let services = services.iter().map(|name| name.to_string());
        services.collect::<Vec<_>>()
    };
    let mut links = LinkEnforcement::default();
    assert!(!links.touches_services(&of(&["Workspace"])));
    links.read_only_packages.push(ReadOnlyPackageEnforcement {
        link_id: "kit".into(),
        service: "ServerStorage".into(),
        target_segments: vec!["Kit".into()],
        target_ordinals: vec![1],
        expected_fingerprint: String::new(),
        package: None,
    });
    assert!(links.touches_services(&of(&["Workspace", "ServerStorage"])));
    assert!(!links.touches_services(&of(&["Workspace"])));
}
