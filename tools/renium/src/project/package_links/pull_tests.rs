use super::*;
use crate::automation::reconcile::SnapshotEntry;
use crate::snapshot::export::{
    ExportProjectStage, PublishedProjectChanges, finish_export_publication,
};

const SERVICE: &str = "ReplicatedStorage";

pub(in crate::project::package_links) fn prepare_pull(
    root: &Path,
    services: &[&str],
) -> ExportProjectStage {
    let services = services
        .iter()
        .map(|service| (*service).to_string())
        .collect::<Vec<_>>();
    let mut stage = ExportProjectStage::create(root, Path::new("src"), &services).unwrap();
    stage
        .prepare_read_only_links(root, Path::new("src"), &services)
        .unwrap();
    stage
}

fn finish_pull(root: &Path, stage: ExportProjectStage) -> Result<PublishedProjectChanges> {
    finish_export_publication(Some(stage), root, false, None, || Ok(()))
}

pub(in crate::project::package_links) fn local_package_fixture(name: &str) -> PathBuf {
    let root = temp_dir(name);
    fs::write(
        root.join("renium.project.jsonc"),
        r#"{"schemaVersion":1,"sourceRoot":"src"}"#,
    )
    .unwrap();
    config::load_project(Some(&root.join("renium.project.jsonc")), None).unwrap();
    write_link_test_service(&root.join("src/ReplicatedStorage"));
    fs::create_dir_all(root.join("links")).unwrap();
    let mut script = settings_instance("pkg:config", "Config", "ModuleScript", Some(0));
    script
        .properties
        .insert("Source".into(), json!("return 'package'"));
    settings_document(vec![
        settings_instance("pkg:root", "Pkg", "Folder", None),
        script,
    ])
    .write_file(&root.join("links/pkg.renium"))
    .unwrap();
    write_package_link_manifest(&root, SERVICE, true, &["Pkg"]);
    link_apply(test_link_apply_args(&root)).unwrap();
    root
}

fn local_studio_copy(root: &Path) -> PathBuf {
    let service = root.join("src/ReplicatedStorage");
    local_studio_copy_at(&service)
}

fn local_studio_copy_at(service: &Path) -> PathBuf {
    let store = service_settings_path(service);
    let mut document = SettingsBytecode::read_file(&store).unwrap();
    let index = document
        .instances
        .iter()
        .position(|instance| instance.name == "Config")
        .unwrap();
    document.instances[index]
        .properties
        .insert("Source".into(), json!(EXTERNAL_SOURCE_MARKER));
    let path = build_editor_source_paths_by_index(&document, SERVICE, service)[index]
        .clone()
        .unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    if path.exists() {
        set_path_readonly(&path, false).unwrap();
    }
    fs::write(&path, "return 'studio'").unwrap();
    document.write_file(&store).unwrap();
    path
}

#[test]
fn pull_recreates_missing_package_target_and_regenerates_sourcemap() {
    let root = local_package_fixture("pull-missing-package");
    fs::write(root.join("sourcemap.json"), r#"{"name":"game","className":"DataModel","children":[{"name":"ServerStorage","className":"ServerStorage","children":[{"name":"Untouched","className":"Folder"}]}]}"#).unwrap();
    let stage = prepare_pull(&root, &[SERVICE]);
    write_link_test_service(&stage.project_root.join("src/ReplicatedStorage"));
    let staged_pkg = stage.project_root.join("src/ReplicatedStorage/Pkg");
    if staged_pkg.exists() {
        set_path_readonly(&staged_pkg.join("Config.luau"), false).unwrap();
        fs::remove_dir_all(&staged_pkg).unwrap();
    }
    let result = finish_pull(&root, stage).unwrap();
    assert_eq!(result.read_only_links_restored.len(), 1);
    let map: Value =
        serde_json::from_slice(&fs::read(root.join("sourcemap.json")).unwrap()).unwrap();
    let text = map.to_string();
    assert!(text.contains("Config.luau"), "{text}");
    assert!(text.contains("Untouched"), "{text}");
    assert!(
        read_link_manifest(&root.join("renium-link.json"))
            .unwrap()
            .broken
            .is_empty()
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn pull_refuses_ordinary_unowned_files_before_publication_or_acknowledgement() {
    let root = local_package_fixture("pull-unowned");
    let store = service_settings_path(&root.join("src/ReplicatedStorage"));
    let before = fs::read(&store).unwrap();
    let lock = fs::read(link_lock_path(&root)).unwrap();
    let stage = prepare_pull(&root, &[SERVICE]);
    local_studio_copy(&stage.project_root);
    fs::write(
        stage
            .project_root
            .join("src/ReplicatedStorage/Pkg/Notes.txt"),
        "mine",
    )
    .unwrap();
    let error = finish_export_publication(Some(stage), &root, false, None, || Ok(()))
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("unowned file"), "{error:#}");
    assert_eq!(fs::read(store).unwrap(), before);
    assert_eq!(fs::read(link_lock_path(&root)).unwrap(), lock);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn pull_aborts_when_package_or_project_changes_during_export() {
    for change_package in [true, false] {
        let root = local_package_fixture("pull-concurrent");
        let stage = prepare_pull(&root, &[SERVICE]);
        local_studio_copy(&stage.project_root);
        let changed = if change_package {
            root.join("links/pkg.renium")
        } else {
            service_settings_path(&root.join("src/ReplicatedStorage"))
        };
        let mut document = SettingsBytecode::read_file(&changed).unwrap();
        document.instances[0]
            .attributes
            .insert("Outside".into(), json!(true));
        document.write_file(&changed).unwrap();
        let bytes = fs::read(&changed).unwrap();
        let error = finish_pull(&root, stage).err().unwrap();
        assert!(
            format!("{error:#}").contains("changed during")
                || format!("{error:#}").contains("Project files changed"),
            "{error:#}"
        );
        assert_eq!(fs::read(changed).unwrap(), bytes);
        let _ = fs::remove_dir_all(root);
    }
}

#[test]
fn what_changes_while_links_are_restored_aborts_the_pull() {
    for is_referrer in [true, false] {
        let root = local_package_fixture("pull-changed-input");
        let other = root.join("instances/ServerStorage.renium");
        let mut rows = vec![settings_instance(
            "ss",
            "ServerStorage",
            "ServerStorage",
            None,
        )];
        settings_document(rows.clone()).write_file(&other).unwrap();
        let staged = local_package_fixture("pull-changed-input-stage");
        if !is_referrer {
            // Restored in the project itself, its own lock is what changes.
            fs::remove_file(link_lock_path(&root)).unwrap();
        }
        let into = if is_referrer { &staged } else { &root };
        let services = [SERVICE.to_string()];
        let scratch = temp_dir("pull-changed-input-scratch");
        let restore = super::super::PullLinkRestore::prepare(
            &root,
            Path::new("src"),
            into,
            &scratch,
            &services,
        )
        .unwrap()
        .unwrap();
        if is_referrer {
            restore.policy.outside_references().unwrap();
            rows.push(settings_instance("new", "New", "Folder", Some(0)));
            settings_document(rows).write_file(&other).unwrap();
        } else {
            local_studio_copy(&root);
        }
        let error = restore.apply(into).err().expect("an input changed");
        let changed = match is_referrer {
            true => "ServerStorage.renium",
            false => "link.lock.json",
        };
        let error = format!("{error:#}");
        assert!(
            error.contains("Link input changed during pull") && error.contains(changed),
            "{error}"
        );
        for folder in [root, staged, scratch] {
            let _ = fs::remove_dir_all(folder);
        }
    }
}

#[test]
fn a_pull_has_the_lock_of_the_links_beside_its_copy() {
    let root = local_package_fixture("pull-staged-lock");
    let stage = prepare_pull(&root, &[SERVICE]);
    let locks = [&root, &stage.project_root].map(|root| fs::read(link_lock_path(root)).unwrap());
    assert_eq!(locks[0], locks[1]);
    drop(stage);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn only_an_empty_binary_string_is_no_part_of_a_package() {
    let empty = |kind: &str| json!({"_type": kind, "base64": ""});
    let ignored = |kind| fingerprint_ignored("Part", "Own", &empty(kind));
    assert_eq!(["BinaryString", "SharedString"].map(ignored), [true, false]);
}

#[test]
fn a_folder_made_for_a_restored_file_is_named_with_it() {
    use super::super::pull::{capture_restore_baseline, changed_restore_baseline};

    let root = temp_dir("restore-baseline");
    let file = root.join("src/Kit/New.luau");
    let writes = BTreeMap::from([(file.clone(), b"return 1".to_vec())]);
    let before = capture_restore_baseline(&root, &writes, &[]).unwrap();
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "return 1").unwrap();
    let changed = changed_restore_baseline(&root, before).unwrap();
    let changed = changed
        .iter()
        .map(|(path, entry)| (path.as_path(), entry.is_some()));
    let expected = ["src", "src/Kit", "src/Kit/New.luau"].map(|path| (Path::new(path), false));
    assert_eq!(changed.collect::<BTreeMap<_, _>>(), expected.into());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn pull_cannot_remove_an_identity_referenced_by_an_unpulled_service() {
    let root = local_package_fixture("pull-unpulled-reference");
    let store = service_settings_path(&root.join("src/ReplicatedStorage"));
    let mut document = SettingsBytecode::read_file(&store).unwrap();
    document.instances.push(settings_instance(
        "external-target",
        "StudioOnly",
        "Part",
        Some(1),
    ));
    document.write_file(&store).unwrap();
    let mut value = settings_instance("reference", "Reference", "ObjectValue", Some(0));
    value.properties.insert("Value".into(), json!({"_type":"Ref","settingsId":"external-target","pathSegments":["ReplicatedStorage","Pkg","StudioOnly"],"pathOrdinals":[1,1,1]}));
    settings_document(vec![
        settings_instance("ss", "ServerStorage", "ServerStorage", None),
        value,
    ])
    .write_file(&root.join("instances/ServerStorage.renium"))
    .unwrap();
    let before = fs::read(&store).unwrap();
    let stage = prepare_pull(&root, &[SERVICE]);
    let error = finish_pull(&root, stage)
        .err()
        .expect("a dangling external reference must abort the pull");
    let error = format!("{error:#}");
    assert!(
        error.contains("is still referenced by a store that is not loaded. "),
        "{error}"
    );
    assert_eq!(fs::read(store).unwrap(), before);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn pull_leaves_writable_and_broken_links_at_the_studio_version() {
    for broken in [false, true] {
        let root = local_package_fixture("pull-unprotected");
        let path = root.join("renium-link.json");
        let mut manifest = read_link_manifest(&path).unwrap();
        if broken {
            manifest.broken.push(manifest.links[0].targets[0].clone());
        } else {
            manifest.links[0].read_only = false;
        }
        write_link_manifest(&path, &manifest).unwrap();
        let stage = prepare_pull(&root, &[SERVICE]);
        let mirror = local_studio_copy(&stage.project_root);
        let relative = mirror
            .strip_prefix(&stage.project_root)
            .unwrap()
            .to_path_buf();
        let result = finish_pull(&root, stage).unwrap();
        assert!(result.read_only_links_restored.is_empty());
        assert!(result.studio_overrides.is_empty());
        assert_eq!(
            fs::read_to_string(root.join(relative)).unwrap(),
            "return 'studio'"
        );
        let _ = fs::remove_dir_all(root);
    }
}

#[test]
fn pull_restores_shared_stray_only_drift_without_overwriting_previous_replacements() {
    let fixture = shared_fixture("pull-shared-stray");
    share_public(&fixture, false);
    let old = fixture.race.join(".renium/link-replaced/public/Stray.luau");
    fs::write(&old, "return 'previous'").unwrap();
    let stage = prepare_pull(&fixture.race, &[SERVICE]);
    let stray = PathBuf::from("src/ReplicatedStorage/Public/Stray.luau");
    fs::write(stage.project_root.join(&stray), "return 'studio stray'").unwrap();
    let result = finish_pull(&fixture.race, stage).unwrap();
    assert_eq!(result.read_only_links_restored[0]["replaced"], 1);
    assert!(!fixture.race.join(&stray).exists());
    assert_eq!(fs::read_to_string(&old).unwrap(), "return 'previous'");
    let backups = WalkDir::new(fixture.race.join(".renium/link-replaced/public"))
        .into_iter()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_file())
        .filter_map(|entry| fs::read_to_string(entry.path()).ok())
        .collect::<Vec<_>>();
    assert!(backups.contains(&"return 'studio stray'".to_string()));
    assert!(result.studio_overrides[&stray] == Some(SnapshotEntry::file(b"return 'studio stray'")));
    // The folders above it stand as they did.
    assert!(!result.studio_overrides.contains_key(Path::new("src")));
    let _ = fs::remove_dir_all(fixture.root);
}

#[test]
fn pull_restores_into_custom_source_roots_and_projected_owners() {
    for (mapped, reached) in [(false, true), (true, true), (false, false), (true, false)] {
        let root = local_package_fixture("pull-layout");
        fs::create_dir_all(root.join("code")).unwrap();
        fs::rename(
            root.join("src/ReplicatedStorage"),
            root.join("code/ReplicatedStorage"),
        )
        .unwrap();
        let before_config = root.join("code/ReplicatedStorage/Pkg/Config.luau");
        set_path_readonly(&before_config, false).unwrap();
        fs::write(&before_config, "return 'before'").unwrap();
        let configuration = if mapped {
            json!({"schemaVersion":1,"sourceRoot":"src","tree":{"ReplicatedStorage":{"$path":"code/ReplicatedStorage"}}})
        } else {
            json!({"schemaVersion":1,"sourceRoot":"code"})
        };
        fs::write(
            root.join("renium.project.jsonc"),
            serde_json::to_vec(&configuration).unwrap(),
        )
        .unwrap();
        config::load_project(Some(&root.join("renium.project.jsonc")), None).unwrap();
        let source = Path::new(if mapped { "src" } else { "code" });
        let lock = fs::read(link_lock_path(&root)).unwrap();
        if !reached {
            fs::remove_file(root.join("links/pkg.renium")).unwrap();
            let links = build_package_enforcement(&root, source).unwrap();
            for (path, refused) in [("Pkg", true), ("Other", false)] {
                let path = [SERVICE.to_string(), path.to_string()];
                let edit = links.reject_read_only_package_path(SERVICE, &path, &[1, 1]);
                assert_eq!(edit.is_err(), refused, "{path:?}");
            }
        }
        let mut stage = ExportProjectStage::create(&root, source, &[SERVICE.into()]).unwrap();
        stage
            .prepare_read_only_links(&root, source, &[SERVICE.into()])
            .unwrap();
        local_studio_copy_at(
            &stage
                .import_project_root
                .join(&stage.import_src_dir)
                .join(SERVICE),
        );
        let result = finish_pull(&root, stage).unwrap();
        assert_eq!(result.read_only_links_restored.len(), 1);
        let restored = PathBuf::from("code/ReplicatedStorage/Pkg/Config.luau");
        assert_eq!(
            fs::read_to_string(root.join(&restored)).unwrap(),
            if reached {
                "return 'package'"
            } else {
                "return 'before'"
            }
        );
        assert_eq!(result.expected.contains_key(&restored), reached);
        if !reached {
            assert_eq!(fs::read(link_lock_path(&root)).unwrap(), lock);
            fs::remove_file(link_lock_path(&root)).unwrap();
            build_package_enforcement(&root, source).err().unwrap();
        }
        let map = fs::read_to_string(root.join("sourcemap.json")).unwrap();
        assert!(
            map.contains("code/ReplicatedStorage/Pkg/Config.luau"),
            "{map}"
        );
        assert!(!root.join("src/ReplicatedStorage/Pkg/Config.luau").exists());
        let _ = fs::remove_dir_all(root);
    }
}

#[test]
fn pull_scopes_each_link_target_and_skips_unresolved_unpulled_services() {
    let root = local_package_fixture("pull-service-scope");
    let unrelated = root.join("src/ServerStorage");
    fs::create_dir_all(&unrelated).unwrap();
    let document = settings_document(vec![
        settings_instance("ss", "ServerStorage", "ServerStorage", None),
        settings_instance("other", "Pkg", "Folder", Some(0)),
    ]);
    document
        .write_file(&service_settings_path(&unrelated))
        .unwrap();
    let before = fs::read(service_settings_path(&unrelated)).unwrap();
    let mut manifest = read_link_manifest(&root.join("renium-link.json")).unwrap();
    manifest.links[0].targets.push(LinkTargetRef {
        service: "ServerStorage".into(),
        path: vec!["Pkg".into()],
        ords: Vec::new(),
    });
    manifest.links.push(LinkEntry {
        id: "missing".into(),
        read_only: true,
        source: LinkSource::Local {
            path: "links/missing.renium".into(),
        },
        targets: vec![LinkTargetRef {
            service: "ServerStorage".into(),
            path: vec!["Missing".into()],
            ords: Vec::new(),
        }],
    });
    write_link_manifest(&root.join("renium-link.json"), &manifest).unwrap();
    let stage = prepare_pull(&root, &[SERVICE]);
    local_studio_copy(&stage.project_root);
    let result = finish_pull(&root, stage).unwrap();
    assert_eq!(result.read_only_links_restored.len(), 1);
    assert_eq!(fs::read(service_settings_path(&unrelated)).unwrap(), before);
    assert!(!unrelated.join("Missing").exists());
    let _ = fs::remove_dir_all(root);
}
