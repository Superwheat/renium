use super::*;

mod offline;
mod shipped;
pub(crate) mod support;
pub(crate) mod web;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter};
use std::path::{Path, PathBuf};

use crate::bytecode::add_batch::{apply_store_batch, moves_between};
use crate::bytecode::bytecode_set_property;
use crate::bytecode::edit::{
    bytecode_desync_package_link, bytecode_remove_instance, clone_stored_instance,
};
use crate::cli::{
    BridgeConnectionArgs, BytecodeDesyncPackageLinkArgs, BytecodeExportModelArgs,
    BytecodeExportPlaceArgs, BytecodeFileArgs, BytecodeInstanceSelectorArgs,
    BytecodeRemoveInstanceArgs, BytecodeSetPropertyArgs, ProjectSourceArgs, PushEditorChangesArgs,
};
use crate::editor::diff::append_editor_property_changes;
use crate::editor::paths::build_editor_source_paths_by_index;
use crate::editor::review::{
    editor_review_payload, is_externally_managed_editor_property,
    is_externally_managed_protected_write, normalize_editor_bridge_value,
    patch_place_protected_writes, protected_write_matches_previous,
    protected_write_rows_with_previous_values,
};
use crate::editor::sync::{EditorSettingsTransaction, collect_editor_changes};
use crate::editor::types::{
    EditorChangeSet, EditorInstanceChange, EditorInstanceDescriptor, EditorInstancePath,
    EditorPropertyFilter,
};
use crate::rbx::decode::rbx_variant_to_persisted_settings_json;
use crate::rbx::encode::{
    collect_rbx_subtree_preorder, json_to_rbx_axes, json_to_rbx_faces,
    json_to_rbx_property_variant, json_to_rbx_ray, rbx_model_top_level_refs,
    synthesized_mesh_initial_size_for_rbx_export_class,
};
use crate::rbx::model::{
    BytecodeModelExportRefs, BytecodeModelImportRefs, bytecode_export_model, bytecode_export_place,
};
use crate::roblox::schema::{
    EnumValueNameMap, MESH_INITIAL_SIZE_PROPERTY, MESH_SIZE_TRANSPORT_PROPERTY, TYPE_ID_AXES,
    TYPE_ID_FACES, TYPE_ID_RAY,
};
use crate::settings::bytecode::{
    SettingsBytecode, SettingsBytecodeInstance, is_default_property_value,
    write_fresh_service_settings_binary_file,
};
use crate::snapshot::codec::decode_compact_v5_value;
use crate::snapshot::export::{fetch_text_chunks, parse_bridge_chunk};
use crate::snapshot::types::{ServiceState, SnapshotInstance};
use crate::studio::bridge::MAX_BRIDGE_REASSEMBLY_BYTES;
use crate::studio::native::editor::rbx_dom_service_root_property_values;
use crate::system::files::{
    SERVICE_SETTINGS_FILE_NAME, service_settings_path, write_json_streaming,
};
use crate::tests::support::{settings_document, settings_instance, temp_dir};
use clap::Parser;
use rbx_dom_weak::types::{Content as RbxContent, Variant as RbxVariant, Vector3 as RbxVector3};
use rbx_dom_weak::{InstanceBuilder as RbxInstanceBuilder, WeakDom as RbxWeakDom};
use rbx_reflection::ReflectionDatabase;
use serde::Serialize;
use serde_json::{Map, Value};

fn apply_editor_settings_writes(changes: &mut EditorChangeSet, root: &Path) -> Result<()> {
    let transaction = EditorSettingsTransaction::apply(changes, (root, root))?;
    transaction.commit();
    Ok(())
}

fn collect_and_apply_editor_changes(
    project_root: &Path,
    changed_paths: Vec<PathBuf>,
    bridge: BridgeConnectionArgs,
) -> EditorChangeSet {
    let mut changes = collect_editor_changes(&PushEditorChangesArgs {
        changed_paths,
        ..PushEditorChangesArgs::new(
            ProjectSourceArgs {
                project_root: project_root.to_path_buf(),
                src_root: PathBuf::from("src"),
            },
            bridge,
        )
    })
    .unwrap();
    apply_editor_settings_writes(&mut changes, project_root).unwrap();
    changes
}

/// A folder of the project that links to another of its folders is sent where
/// the link stands, as a push of everything sends it.
#[test]
fn a_push_of_named_files_sends_what_is_behind_a_link() {
    let root = temp_dir("push-behind-a-link");
    let storage = root.join("src/ServerStorage");
    fs::create_dir_all(&storage).unwrap();
    fs::create_dir_all(root.join("ext/Mods")).unwrap();
    fs::write(root.join("ext/Mods/Mod.luau"), "return 217").unwrap();
    fs::write(root.join("renium.project.jsonc"), "{}").unwrap();
    settings_document(vec![settings_instance(
        "storage",
        "ServerStorage",
        "ServerStorage",
        None,
    )])
    .write_file(&service_settings_path(&storage))
    .unwrap();
    let link = storage.join("Mods");
    crate::automation::reconcile::create_symlink(&root.join("ext/Mods"), &link, true).unwrap();
    for path in [
        "src/ServerStorage/Mods/Mod.luau",
        "src/ServerStorage",
        "src",
    ] {
        let changes = collect_editor_changes(&PushEditorChangesArgs {
            changed_paths: vec![path.into()],
            ..PushEditorChangesArgs::new(
                ProjectSourceArgs {
                    project_root: root.clone(),
                    src_root: "src".into(),
                },
                BridgeConnectionArgs::local(0.0),
            )
        })
        .unwrap();
        let sent = changes.source_changes.iter();
        let sent = sent.map(|change| change.path_segments.join("."));
        let sent = sent.collect::<Vec<_>>();
        assert_eq!(sent, ["ServerStorage.Mods.Mod"], "{path}");
    }
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_pushed_reference_into_another_service_carries_its_targets_current_path() {
    let project_root = temp_dir("push-outside-reference");
    let workspace_dir = project_root.join("src/Workspace");
    let replicated_dir = project_root.join("src/ReplicatedStorage");
    fs::create_dir_all(&workspace_dir).unwrap();
    fs::create_dir_all(&replicated_dir).unwrap();
    // As a pull of ReplicatedStorage alone leaves the project: the target
    // was renamed, another instance has its old name, and the Workspace
    // store still carries the old path.
    settings_document(vec![
        settings_instance("rs", "ReplicatedStorage", "ReplicatedStorage", None),
        settings_instance("a", "Renamed", "Folder", Some(0)),
        settings_instance("b", "A", "Folder", Some(0)),
    ])
    .write_file(&service_settings_path(&replicated_dir))
    .unwrap();
    let mut holder = settings_instance("holder", "Holder", "ObjectValue", Some(0));
    holder.properties.insert(
        "Value".to_string(),
        json!({
            "_type": "Ref",
            "settingsId": "a",
            "pathSegments": ["ReplicatedStorage", "A"],
            "pathOrdinals": [1, 1],
        }),
    );
    settings_document(vec![
        settings_instance("ws", "Workspace", "Workspace", None),
        holder,
    ])
    .write_file(&service_settings_path(&workspace_dir))
    .unwrap();
    let changes = collect_editor_changes(&PushEditorChangesArgs {
        changed_paths: vec![service_settings_path(&workspace_dir)],
        ..PushEditorChangesArgs::new(
            ProjectSourceArgs {
                project_root: project_root.clone(),
                src_root: PathBuf::from("src"),
            },
            BridgeConnectionArgs::local(0.0),
        )
    })
    .unwrap();
    let sent = changes
        .property_changes
        .iter()
        .find(|change| change.settings_id.as_deref() == Some("holder"))
        .map(|change| change.properties["Value"].clone());
    assert_eq!(
        sent,
        Some(json!({
            "_type": "Ref",
            "settingsId": "a",
            "pathSegments": ["ReplicatedStorage", "Renamed"],
            "pathOrdinals": [1, 1],
        }))
    );
    let _ = fs::remove_dir_all(project_root);
}

fn synthesized_mesh_initial_size_for_rbx_export(
    document: &SettingsBytecode,
    index: usize,
    database: &ReflectionDatabase<'_>,
) -> Option<RbxVector3> {
    let instance = document.instances.get(index)?;
    synthesized_mesh_initial_size_for_rbx_export_class(
        document,
        index,
        rbx_class_is_a(database, &instance.class_name, "TriangleMeshPart"),
    )
}

fn rbx_class_is_a(
    database: &ReflectionDatabase<'_>,
    class_name: &str,
    superclass_name: &str,
) -> bool {
    let Some(class_descriptor) = database.classes.get(class_name) else {
        return class_name == superclass_name;
    };
    database
        .superclasses_iter(class_descriptor)
        .any(|class| class.name == superclass_name)
}

#[test]
fn binary_roundtrip_keeps_parent_sensitive_instance_classes() {
    let mut dom = RbxWeakDom::new(RbxInstanceBuilder::new("DataModel"));
    let workspace = dom.insert(dom.root_ref(), RbxInstanceBuilder::new("Workspace"));
    let part = dom.insert(
        workspace,
        RbxInstanceBuilder::new("Part").with_name("RigPart"),
    );
    dom.insert(
        part,
        RbxInstanceBuilder::new("Attachment").with_name("Socket"),
    );
    dom.insert(part, RbxInstanceBuilder::new("Bone").with_name("Joint"));
    let model = dom.insert(
        workspace,
        RbxInstanceBuilder::new("Model").with_name("Character"),
    );
    let humanoid = dom.insert(model, RbxInstanceBuilder::new("Humanoid"));
    dom.insert(humanoid, RbxInstanceBuilder::new("Animator"));
    let mesh = dom.insert(
        workspace,
        RbxInstanceBuilder::new("MeshPart").with_name("Clothing"),
    );
    dom.insert(mesh, RbxInstanceBuilder::new("WrapLayer"));
    dom.insert(mesh, RbxInstanceBuilder::new("WrapTarget"));

    let mut bytes = Vec::new();
    rbx_binary::to_writer(&mut bytes, &dom, &[workspace]).unwrap();
    let decoded = rbx_binary::from_reader(bytes.as_slice()).unwrap();
    let classes = decoded
        .descendants()
        .map(|instance| instance.class.to_string())
        .collect::<HashSet<_>>();
    for expected in ["Attachment", "Bone", "Animator", "WrapLayer", "WrapTarget"] {
        assert!(classes.contains(expected), "missing {expected}");
    }
}

#[test]
fn cloning_a_script_keeps_a_file_of_the_copys_name() {
    let root = temp_dir("clone-source-collision");
    let dir = root.join("src/Workspace");
    fs::create_dir_all(&dir).unwrap();
    let store = service_settings_path(&dir);
    settings_document(vec![
        settings_instance("root", "Workspace", "Workspace", None),
        settings_instance("script", "Script", "ModuleScript", Some(0)),
        settings_instance("kit", "Kit", "Folder", Some(0)),
        settings_instance("inner", "Inner", "ModuleScript", Some(2)),
    ])
    .write_file(&store)
    .unwrap();
    fs::write(dir.join("Script.luau"), "return 1").unwrap();
    fs::create_dir_all(dir.join("Kit")).unwrap();
    fs::write(dir.join("Kit/Inner.luau"), "return 3").unwrap();
    let destination = dir.join("Script Copy.luau");
    fs::write(&destination, "return 2").unwrap();
    let (copy, _) = clone_stored_instance(
        (&store, "Workspace"),
        "script",
        (&store, "Workspace"),
        "root",
        None,
    )
    .unwrap();
    assert_eq!(copy["name"], "Script Copy 2");
    assert_eq!(fs::read_to_string(destination).unwrap(), "return 2");
    let workspace = (store.as_path(), "Workspace");
    let (copy, _) = clone_stored_instance(workspace, "kit", workspace, "root", None).unwrap();
    let copied = copy["rootSettingsId"].as_str().unwrap().to_string();
    let push =
        crate::bytecode::edit::stored_instances_push(store.clone(), None, vec![copied], Vec::new());
    assert_eq!(
        push.changed_paths,
        [store, dir.join("Kit Copy/Inner.luau")],
        "the text of a script in the copy goes along"
    );
}

#[test]
fn importing_a_model_leaves_out_defaults_and_keeps_a_file_of_its_scripts_name() {
    let root = temp_dir("model-source-collision");
    let dir = root.join("src/Workspace");
    fs::create_dir_all(&dir).unwrap();
    let store = service_settings_path(&dir);
    let mut held = settings_instance("held", "Held", "Folder", Some(0));
    let unique = |number: u32| rbx_dom_weak::types::UniqueId::new(number, 17, 23);
    let stored_id = |number| json!({"_type": "UniqueId", "value": unique(number).to_string()});
    (held.properties).insert("UniqueId".into(), stored_id(1));
    settings_document(vec![
        settings_instance("root", "Workspace", "Workspace", None),
        held,
    ])
    .write_file(&store)
    .unwrap();
    let model = root.join("model.rbxm");
    let number = RbxInstanceBuilder::new("NumberValue")
        .with_property("SourceAssetId", -1i64)
        .with_property("UniqueId", unique(1))
        .with_property("Value", 2.0);
    let dom = RbxWeakDom::new(
        RbxInstanceBuilder::new("DataModel").with_children([
            RbxInstanceBuilder::new("ModuleScript")
                .with_name("Existing")
                .with_property("Source", "return 1"),
            RbxInstanceBuilder::new("ObjectValue")
                .with_property("UniqueId", unique(2))
                .with_property("Value", number.referent()),
            number,
        ]),
    );
    rbx_binary::to_writer(File::create(&model).unwrap(), &dom, dom.root().children()).unwrap();
    let source = dir.join("Existing.luau");
    fs::write(&source, "return 2").unwrap();
    let args = crate::cli::BytecodeImportModelArgs::try_parse_from([
        "bim",
        "--settings-file",
        store.to_str().unwrap(),
        "--model",
        model.to_str().unwrap(),
    ])
    .unwrap();
    crate::rbx::model::bytecode_import_model(args).unwrap();
    let sources = fs::read_dir(&dir).unwrap().flatten();
    let mut sources = sources
        .filter_map(|file| fs::read_to_string(file.path()).ok())
        .filter(|text| text.starts_with("return"))
        .collect::<Vec<_>>();
    sources.sort();
    assert_eq!(sources, ["return 1", "return 2"]);
    assert_eq!(fs::read_to_string(source).unwrap(), "return 2");
    let document = SettingsBytecode::read_file(&store).unwrap();
    let mut rows = document.instances.iter();
    let number = rows.find(|row| row.class_name == "NumberValue").unwrap();
    assert_eq!(
        json!(number.properties),
        json!({"Value": 2.0}),
        "stored as a pull stores it, without the UniqueId of another instance"
    );
    let mut rows = document.instances.iter();
    let object = rows.find(|row| row.class_name == "ObjectValue").unwrap();
    assert_eq!(object.properties["UniqueId"], stored_id(2));
    let named = object.properties["Value"]["instanceIndex"].as_u64();
    let named = &document.instances[named.unwrap() as usize - 1];
    assert_eq!(named.settings_id, number.settings_id);
}

#[test]
fn set_property_rejects_an_ambiguous_cross_service_reference() {
    let dir = temp_dir("set-ambiguous-reference");
    let src = dir.join("src");
    for service in ["ReplicatedStorage", "Workspace"] {
        let settings_file = service_settings_path(&src.join(service));
        fs::create_dir_all(settings_file.parent().unwrap()).unwrap();
        settings_document(vec![
            settings_instance(format!("{service}-root"), service, service, None),
            settings_instance("duplicate", "Target", "Folder", Some(0)),
        ])
        .write_file(&settings_file)
        .unwrap();
    }
    let server_file = service_settings_path(&src.join("ServerStorage"));
    fs::create_dir_all(server_file.parent().unwrap()).unwrap();
    settings_document(vec![
        settings_instance("server-root", "ServerStorage", "ServerStorage", None),
        settings_instance("holder", "Holder", "ObjectValue", Some(0)),
    ])
    .write_file(&server_file)
    .unwrap();

    let args = BytecodeSetPropertyArgs::try_parse_from([
        "bytecode-set-property",
        server_file.to_str().unwrap(),
        "-i",
        "holder",
        "-p",
        "Value",
        "-j",
        r#"{"_type":"Ref","settingsId":"duplicate"}"#,
    ])
    .unwrap();
    let error = bytecode_set_property(args).unwrap_err();
    assert!(error.to_string().contains("ambiguous"), "{error}");

    let document = SettingsBytecode::read_file(&server_file).unwrap();
    assert!(!document.instances[1].properties.contains_key("Value"));
}

#[test]
fn fetch_text_chunks_decompresses_negotiated_payload() {
    let expected = r#"{"items":[1,"two",{"three":3}]}"#;
    let compressed = zstd::bulk::compress(expected.as_bytes(), 1).unwrap();
    let encoded = base64::encode(compressed);
    let total = encoded.len();
    let mut fetched = false;
    let (text, _) = fetch_text_chunks(total, |start, _| {
        assert_eq!(start, 1);
        assert!(!fetched);
        fetched = true;
        Ok(crate::studio::bridge::BridgeChunk {
            start: 1,
            next_start: total + 1,
            total,
            chunk: encoded.clone(),
            plugin_server_ms: None,
            plugin_encode_ms: None,
            serialization_complete: true,
            payload_hash: None,
            payload_cache_hit: false,
            compression: Some("zstd-base64-v1".to_string()),
            uncompressed_bytes: Some(expected.len()),
        })
    })
    .unwrap();

    assert_eq!(text, expected);
}

#[test]
fn bridge_chunk_rejects_invalid_cursor_and_oversize_payload() {
    assert!(
        parse_bridge_chunk(json!({
            "start": 1,
            "nextStart": 1,
            "total": 4,
            "chunk": "x",
        }))
        .is_err()
    );
    assert!(
        parse_bridge_chunk(json!({
            "start": 1,
            "nextStart": 2,
            "total": MAX_BRIDGE_REASSEMBLY_BYTES + 1,
            "chunk": "x",
        }))
        .is_err()
    );
}

fn assert_rbx_vector3_close(value: RbxVector3, expected_x: f32, expected_y: f32, expected_z: f32) {
    let epsilon = 0.0001_f32;
    assert!(
        (value.x - expected_x).abs() <= epsilon,
        "x: {} != {}",
        value.x,
        expected_x
    );
    assert!(
        (value.y - expected_y).abs() <= epsilon,
        "y: {} != {}",
        value.y,
        expected_y
    );
    assert!(
        (value.z - expected_z).abs() <= epsilon,
        "z: {} != {}",
        value.z,
        expected_z
    );
}

#[test]
fn service_settings_preserve_package_link_instances_and_package_id() {
    let project_root = temp_dir("package-link");
    let settings_path = project_root
        .join("Workspace")
        .join(SERVICE_SETTINGS_FILE_NAME);

    let state = ServiceState {
        instances: vec![
            SnapshotInstance {
                path: "Workspace".to_string(),
                path_segments: vec!["Workspace".to_string()],
                name: "Workspace".to_string(),
                class_name: "Workspace".into(),
                instance_index: Some(1),
                ..Default::default()
            },
            SnapshotInstance {
                path: "Workspace.PackagedModel".to_string(),
                path_segments: vec!["Workspace".to_string(), "PackagedModel".to_string()],
                name: "PackagedModel".to_string(),
                class_name: "Model".into(),
                parent_path: Some("Workspace".to_string()),
                instance_index: Some(2),
                parent_index: Some(1),
                ..Default::default()
            },
            SnapshotInstance {
                path: "Workspace.PackagedModel.PackageLink".to_string(),
                path_segments: vec![
                    "Workspace".to_string(),
                    "PackagedModel".to_string(),
                    "PackageLink".to_string(),
                ],
                name: "PackageLink".to_string(),
                class_name: "PackageLink".into(),
                properties: Map::from_iter([(
                    "PackageId".to_string(),
                    json!("rbxassetid://123456789"),
                )]),
                parent_path: Some("Workspace.PackagedModel".to_string()),
                instance_index: Some(3),
                parent_index: Some(2),
                ..Default::default()
            },
        ],
        native_properties_by_instance: None,
        children_by_index: vec![vec![1], vec![2], Vec::new()],
        source_in_subtree: vec![false, false, false],
        service_root_index: 0,
        class_defaults_by_class: HashMap::new(),
        properties_default_elided: false,
        dense_index_topology: true,
    };

    write_fresh_service_settings_binary_file(&settings_path, &state).unwrap();
    let decoded = SettingsBytecode::read_file(&settings_path).unwrap();

    let package_link = decoded
        .instances
        .iter()
        .find(|instance| instance.class_name == "PackageLink")
        .expect("PackageLink instance should survive settings sync");
    assert_eq!(package_link.name, "PackageLink");
    assert_eq!(package_link.parent_index, Some(1));
    assert_eq!(
        package_link.properties.get("PackageId"),
        Some(&json!("rbxassetid://123456789"))
    );

    let _ = fs::remove_dir_all(project_root);
}

#[test]
fn cross_service_move_preserves_package_link_sources_and_references() {
    check_cross_service_move(false);
    check_cross_service_move(true);
}

fn check_cross_service_move(separate_stores: bool) {
    let project_root = temp_dir("cross-service-move");
    if separate_stores {
        fs::write(
            project_root.join("renium.project.jsonc"),
            br#"{"schemaVersion":1}"#,
        )
        .unwrap();
        crate::project::config::load_project(
            Some(&project_root.join("renium.project.jsonc")),
            None,
        )
        .unwrap();
    }
    let src_root = project_root.join("src");
    let source_dir = src_root.join("StarterGui");
    let target_dir = src_root.join("ReplicatedStorage");
    fs::create_dir_all(&source_dir).unwrap();
    fs::create_dir_all(&target_dir).unwrap();
    let source_file = service_settings_path(&source_dir);
    let target_file = service_settings_path(&target_dir);

    let mut script = settings_instance("script", "Handler", "LocalScript", Some(1));
    script.properties.insert(
        "Adornee".to_string(),
        json!({"_type":"Ref", "instanceIndex":4}),
    );
    let source = settings_document(vec![
        settings_instance("starter-root", "StarterGui", "StarterGui", None),
        settings_instance("widget", "Widget", "ScreenGui", Some(0)),
        script,
        settings_instance("part", "Target", "Part", Some(1)),
        {
            let mut holder =
                settings_instance("external-holder", "ExternalHolder", "ObjectValue", Some(0));
            holder.properties.insert(
                "Value".to_string(),
                json!({"_type":"Ref", "instanceIndex":2}),
            );
            holder
        },
    ]);
    source.write_file(&source_file).unwrap();
    let source_paths = build_editor_source_paths_by_index(&source, "StarterGui", &source_dir);
    let script_path = source_paths[2].as_ref().unwrap();
    fs::create_dir_all(script_path.parent().unwrap()).unwrap();
    fs::write(script_path, "return 1\n").unwrap();

    let mut public = settings_instance("public", "Public", "Folder", Some(0));
    public.properties.insert(
        "MovedRef".to_string(),
        json!({
            "_type":"Ref",
            "pathSegments":["StarterGui", "Widget"],
            "pathOrdinals":[1, 1]
        }),
    );
    settings_document(vec![
        settings_instance(
            "replicated-root",
            "ReplicatedStorage",
            "ReplicatedStorage",
            None,
        ),
        public,
        SettingsBytecodeInstance {
            settings_id: "package-link".to_string(),
            name: "PackageLink".to_string(),
            class_name: "PackageLink".to_string(),
            parent_index: Some(1),
            properties: Map::from_iter([(
                "PackageId".to_string(),
                json!("rbxassetid://123456789"),
            )]),
            attributes: Map::new(),
        },
        settings_instance("widget", "Existing", "Folder", Some(0)),
    ])
    .write_file(&target_file)
    .unwrap();

    let ops = moves_between(
        (&source_file.to_string_lossy(), &["widget".to_string()]),
        (&target_file.to_string_lossy(), "public"),
    );
    let store = |file: &str| {
        let service = crate::project::storage::store_service_name(Path::new(file));
        Ok((PathBuf::from(file), service.unwrap_or_default()))
    };
    let files = crate::bytecode::ScriptFiles::TakenIn;
    apply_store_batch(ops, &store, files, &Default::default(), false, false).unwrap();

    let remaining = SettingsBytecode::read_file(&source_file).unwrap();
    let moved = SettingsBytecode::read_file(&target_file).unwrap();
    let package_link = moved
        .instances
        .iter()
        .find(|instance| instance.class_name == "PackageLink")
        .unwrap();
    assert_eq!(package_link.parent_index, Some(1));
    assert_eq!(
        package_link.properties.get("PackageId"),
        Some(&json!("rbxassetid://123456789"))
    );
    let widget_index = moved
        .instances
        .iter()
        .position(|instance| instance.name == "Widget")
        .unwrap();
    assert_eq!(moved.instances[widget_index].parent_index, Some(1));
    assert_ne!(moved.instances[widget_index].settings_id, "widget");
    let external_ref = remaining
        .instances
        .iter()
        .find(|instance| instance.settings_id == "external-holder")
        .unwrap()
        .properties["Value"]
        .as_object()
        .unwrap();
    assert_eq!(
        external_ref.get("settingsId"),
        Some(&json!(moved.instances[widget_index].settings_id))
    );
    assert_eq!(
        external_ref.get("pathSegments"),
        Some(&json!(["ReplicatedStorage", "Public", "Widget"]))
    );
    assert!(!external_ref.contains_key("instanceIndex"));
    let moved_ref = moved.instances[1].properties["MovedRef"]
        .as_object()
        .unwrap();
    assert_eq!(
        moved_ref.get("instanceIndex"),
        Some(&json!(widget_index + 1))
    );
    let moved_paths = build_editor_source_paths_by_index(&moved, "ReplicatedStorage", &target_dir);
    let moved_script_index = moved
        .instances
        .iter()
        .position(|instance| instance.settings_id == "script")
        .unwrap();
    let moved_script_path = moved_paths[moved_script_index].as_ref().unwrap();
    assert_eq!(fs::read_to_string(moved_script_path).unwrap(), "return 1\n");
    let internal_ref = moved.instances[moved_script_index].properties["Adornee"]
        .as_object()
        .unwrap();
    let target_index = moved
        .instances
        .iter()
        .position(|instance| instance.settings_id == "part")
        .unwrap();
    assert_eq!(
        internal_ref.get("instanceIndex"),
        Some(&json!(target_index + 1))
    );

    fs::write(moved_script_path, "return 2\n").unwrap();
    let changes = collect_and_apply_editor_changes(
        &project_root,
        vec![moved_script_path.clone()],
        BridgeConnectionArgs::local(1.0),
    );
    assert!(changes.instance_changes.iter().all(|change| {
        change
            .instances
            .iter()
            .all(|instance| instance.class_name != "PackageLink")
    }));
    let updated = SettingsBytecode::read_file(&target_file).unwrap();
    assert!(
        updated
            .instances
            .iter()
            .any(|instance| instance.class_name == "PackageLink")
    );

    crate::project::storage::forget(&project_root);
    let _ = fs::remove_dir_all(project_root);
}

#[test]
fn unlink_package_preserves_script_source_when_last_child_is_removed() {
    for class in ["ModuleScript", "Script", "LocalScript"] {
        for retain_child in [false, true] {
            let root = temp_dir("unlink-script-source");
            let service_dir = root.join("src").join("ReplicatedStorage");
            fs::create_dir_all(&service_dir).unwrap();
            let settings_path = service_settings_path(&service_dir);
            let mut instances = vec![
                settings_instance("root", "ReplicatedStorage", "ReplicatedStorage", None),
                settings_instance("script", "Controller", class, Some(0)),
                settings_instance("link", "PackageLink", "PackageLink", Some(1)),
            ];
            instances[1].properties.insert(
                "Source".into(),
                json!(crate::settings::EXTERNAL_SOURCE_MARKER),
            );
            if retain_child {
                instances.push(settings_instance("child", "Config", "Folder", Some(1)));
            }
            let document = settings_document(instances);
            document.write_file(&settings_path).unwrap();
            let paths = crate::editor::paths::build_editor_source_paths_by_index(
                &document,
                "ReplicatedStorage",
                &service_dir,
            );
            let before_path = paths[1].as_ref().unwrap();
            fs::create_dir_all(before_path.parent().unwrap()).unwrap();
            let source = b"-- preserved bytes\r\nreturn 123\r\n";
            fs::write(before_path, source).unwrap();
            bytecode_desync_package_link(BytecodeDesyncPackageLinkArgs {
                input: BytecodeFileArgs::settings_file(settings_path.clone()),
                service: "ReplicatedStorage".into(),
                selector: BytecodeInstanceSelectorArgs::by_settings_id(Some(
                    if retain_child { "script" } else { "link" }.into(),
                )),
                pretty: false,
            })
            .unwrap();
            let after = SettingsBytecode::read_file(&settings_path).unwrap();
            assert_eq!(after.instances.len(), document.instances.len() - 1);
            assert!(
                after
                    .instances
                    .iter()
                    .all(|node| node.class_name != "PackageLink")
            );
            assert_eq!(
                after.instances[1].properties,
                document.instances[1].properties
            );
            let paths = crate::editor::paths::build_editor_source_paths_by_index(
                &after,
                "ReplicatedStorage",
                &service_dir,
            );
            let after_path = paths[1].as_ref().unwrap();
            assert_eq!(fs::read(after_path).unwrap(), source);
            assert_eq!(before_path == after_path, retain_child);
            if !retain_child {
                assert!(!before_path.exists());
            }
        }
    }
}

#[test]
fn ordinary_remove_rejects_package_bearing_instances_and_links() {
    let project_root = temp_dir("remove-package-link");
    let service_dir = project_root.join("src").join("Workspace");
    fs::create_dir_all(&service_dir).unwrap();
    let settings_path = service_settings_path(&service_dir);
    settings_document(vec![
        settings_instance("root", "Workspace", "Workspace", None),
        settings_instance("garage", "Garage", "Model", Some(0)),
        settings_instance("package-link", "PackageLink", "PackageLink", Some(1)),
        settings_instance("door", "Door", "Part", Some(1)),
    ])
    .write_file(&settings_path)
    .unwrap();

    let error = bytecode_set_property(BytecodeSetPropertyArgs {
        more_targets: Vec::new(),
        ground: false,
        slow_import: false,
        where_query: None,
        input: BytecodeFileArgs::settings_file(settings_path.clone()),
        selector: BytecodeInstanceSelectorArgs::by_settings_id(Some("package-link".into())),
        property: vec!["AutoUpdate".to_string()],
        push: false,
        value_json: Some("true".to_string()),
        value_str: None,
        value_num: None,
        value_bool: None,
        value_null: false,
        scope: "property".to_string(),
        override_packages: false,
        pretty: false,
    })
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("PackageLink instances cannot be edited; use upl"),
        "{error}"
    );

    let error = bytecode_remove_instance(BytecodeRemoveInstanceArgs {
        where_query: None,
        push: false,
        more_targets: Vec::new(),
        input: BytecodeFileArgs::settings_file(settings_path.clone()),
        selector: BytecodeInstanceSelectorArgs::by_settings_id(Some("garage".into())),
        no_recursive: false,
        override_packages: false,
        pretty: false,
    })
    .unwrap_err();
    assert!(
        error.to_string().contains("use upl on the package root"),
        "{error}"
    );

    let error = bytecode_remove_instance(BytecodeRemoveInstanceArgs {
        where_query: None,
        push: false,
        more_targets: Vec::new(),
        input: BytecodeFileArgs::settings_file(settings_path.clone()),
        selector: BytecodeInstanceSelectorArgs::by_settings_id(Some("package-link".into())),
        no_recursive: false,
        override_packages: false,
        pretty: false,
    })
    .unwrap_err();
    assert!(
        error.to_string().contains("use upl on the package root"),
        "{error}"
    );

    let decoded = SettingsBytecode::read_file(&settings_path).unwrap();
    assert!(
        decoded
            .instances
            .iter()
            .any(|instance| instance.class_name == "PackageLink")
    );
    assert!(
        decoded
            .instances
            .iter()
            .any(|instance| instance.settings_id == "door")
    );

    let _ = fs::remove_dir_all(project_root);
}

#[test]
fn synthesized_mesh_initial_size_uses_cumulative_model_scale() {
    let mut outer_model_properties = Map::new();
    outer_model_properties.insert("Scale".to_string(), json!(0.25));
    let mut inner_model_properties = Map::new();
    inner_model_properties.insert("Scale".to_string(), json!(0.5));
    let mut mesh_properties = Map::new();
    mesh_properties.insert("MeshId".to_string(), json!("rbxassetid://1"));
    mesh_properties.insert(
        "Size".to_string(),
        json!({ "_type": "Vector3", "x": 2.0, "y": 4.0, "z": 6.0 }),
    );

    let document = settings_document(vec![
        settings_instance("root", "Workspace", "Workspace", None),
        SettingsBytecodeInstance {
            settings_id: "outer".to_string(),
            name: "Outer".to_string(),
            class_name: "Model".to_string(),
            parent_index: Some(0),
            properties: outer_model_properties,
            attributes: Map::new(),
        },
        SettingsBytecodeInstance {
            settings_id: "inner".to_string(),
            name: "Inner".to_string(),
            class_name: "Model".to_string(),
            parent_index: Some(1),
            properties: inner_model_properties,
            attributes: Map::new(),
        },
        SettingsBytecodeInstance {
            settings_id: "mesh".to_string(),
            name: "Mesh".to_string(),
            class_name: "MeshPart".to_string(),
            parent_index: Some(2),
            properties: mesh_properties,
            attributes: Map::new(),
        },
    ]);
    let database = rbx_reflection_database::get().unwrap();

    let initial_size =
        synthesized_mesh_initial_size_for_rbx_export(&document, 3, database).unwrap();

    assert_rbx_vector3_close(initial_size, 16.0, 32.0, 48.0);
}

#[test]
fn clone_instance_rebinds_internal_ref_properties() {
    let project_root = temp_dir("clone-ref");
    let service_dir = project_root.join("src").join("Workspace");
    fs::create_dir_all(&service_dir).unwrap();
    let settings_path = service_settings_path(&service_dir);

    let mut model_properties = Map::new();
    model_properties.insert(
        "PrimaryPart".to_string(),
        json!({ "_type": "Ref", "instanceIndex": 3 }),
    );
    model_properties.insert(
        "ExternalRef".to_string(),
        json!({ "_type": "Ref", "instanceIndex": 6 }),
    );
    model_properties.insert(
        "UniqueId".to_string(),
        json!({ "_type": "UniqueId", "value": format!("{:032x}", 7) }),
    );
    let mut weld_properties = Map::new();
    weld_properties.insert(
        "Part0".to_string(),
        json!({ "_type": "Ref", "instanceIndex": 3 }),
    );
    weld_properties.insert(
        "Part1".to_string(),
        json!({ "_type": "Ref", "instanceIndex": 4 }),
    );

    let document = settings_document(vec![
        settings_instance("root", "Workspace", "Workspace", None),
        SettingsBytecodeInstance {
            settings_id: "model".to_string(),
            name: "Model".to_string(),
            class_name: "Model".to_string(),
            parent_index: Some(0),
            properties: model_properties,
            attributes: Map::new(),
        },
        settings_instance("part-a", "PartA", "Part", Some(1)),
        settings_instance("part-b", "PartB", "Part", Some(1)),
        SettingsBytecodeInstance {
            settings_id: "weld".to_string(),
            name: "Weld".to_string(),
            class_name: "WeldConstraint".to_string(),
            parent_index: Some(1),
            properties: weld_properties,
            attributes: Map::new(),
        },
        settings_instance("outside", "Outside", "Part", Some(0)),
    ]);
    document.write_file(&settings_path).unwrap();

    clone_stored_instance(
        (&settings_path, "Workspace"),
        "model",
        (&settings_path, "Workspace"),
        "root",
        None,
    )
    .unwrap();

    let cloned = SettingsBytecode::read_file(&settings_path).unwrap();
    let cloned_model_index = cloned
        .instances
        .iter()
        .position(|instance| instance.name == "Model Copy")
        .unwrap();
    let cloned_part_a_index = cloned
        .instances
        .iter()
        .position(|instance| {
            instance.parent_index == Some(cloned_model_index) && instance.name == "PartA"
        })
        .unwrap();
    let cloned_part_b_index = cloned
        .instances
        .iter()
        .position(|instance| {
            instance.parent_index == Some(cloned_model_index) && instance.name == "PartB"
        })
        .unwrap();
    let cloned_weld_index = cloned
        .instances
        .iter()
        .position(|instance| {
            instance.parent_index == Some(cloned_model_index) && instance.name == "Weld"
        })
        .unwrap();

    // The copy is another instance than its original.
    assert!(cloned.instances[1].properties.contains_key("UniqueId"));
    assert!(
        !cloned.instances[cloned_model_index]
            .properties
            .contains_key("UniqueId")
    );
    assert_ref_index(
        cloned.instances[cloned_model_index]
            .properties
            .get("PrimaryPart"),
        cloned_part_a_index + 1,
    );
    assert_ref_index(
        cloned.instances[cloned_model_index]
            .properties
            .get("ExternalRef"),
        6,
    );
    assert_ref_index(
        cloned.instances[cloned_weld_index].properties.get("Part0"),
        cloned_part_a_index + 1,
    );
    assert_ref_index(
        cloned.instances[cloned_weld_index].properties.get("Part1"),
        cloned_part_b_index + 1,
    );

    let _ = fs::remove_dir_all(project_root);
}

fn assert_ref_index(value: Option<&Value>, expected_one_based_index: usize) {
    let object = value
        .and_then(Value::as_object)
        .expect("expected Ref object");
    assert_eq!(object.get("_type").and_then(Value::as_str), Some("Ref"));
    assert_eq!(
        object.get("instanceIndex").and_then(Value::as_u64),
        Some(expected_one_based_index as u64)
    );
}

#[test]
fn editor_ref_transport_preserves_duplicate_path_ordinals() {
    let paths = vec![
        Some(EditorInstancePath {
            path_segments: vec!["Workspace".to_string()],
            path_ordinals: vec![1],
            ..Default::default()
        }),
        Some(EditorInstancePath {
            path_segments: vec!["Workspace".to_string(), "Ads".to_string()],
            path_ordinals: vec![1, 1],
            ..Default::default()
        }),
        Some(EditorInstancePath {
            path_segments: vec!["Workspace".to_string(), "Ads".to_string(), "Ad".to_string()],
            path_ordinals: vec![1, 1, 1],
            ..Default::default()
        }),
        Some(EditorInstancePath {
            path_segments: vec!["Workspace".to_string(), "Ads".to_string(), "Ad".to_string()],
            path_ordinals: vec![1, 1, 2],
            ..Default::default()
        }),
    ];
    for reference in [
        json!({
            "_type": "Ref",
            "instanceIndex": 4,
            "pathSegments": ["Workspace", "Wrong"],
        }),
        json!({"_type":"Ref", "settingsId":"second-ad"}),
        json!({"_type":"Ref", "instanceId":"second-ad", "instanceIndex":1}),
    ] {
        let normalized = normalize_editor_bridge_value(
            &reference,
            &paths,
            &crate::editor::review::EditorReferenceIds::new([
                "root",
                "ads",
                "first-ad",
                "second-ad",
            ]),
        );

        assert_eq!(
            normalized.get("pathSegments"),
            Some(&json!(["Workspace", "Ads", "Ad"]))
        );
        assert_eq!(normalized.get("pathOrdinals"), Some(&json!([1, 1, 2])));
        assert_eq!(normalized.get("settingsId"), Some(&json!("second-ad")));
    }
}

#[test]
fn place_export_parallel_chunks_preserve_order_references_and_source() {
    let root = temp_dir("place-parallel-conversion");
    let count = 8195;
    let mut documents = HashMap::new();
    for (service, other) in [
        ("Workspace", "ServerStorage"),
        ("ServerStorage", "Workspace"),
    ] {
        fs::create_dir_all(root.join(service)).unwrap();
        let mut rows = vec![settings_instance("root", service, service, None)];
        for index in 1..=count {
            let id = if index == count {
                format!("{service}:last")
            } else {
                format!("item{index}")
            };
            let mut instance = settings_instance(id, "Same", "ObjectValue", Some(0));
            let reference = if index == 1 {
                // A valid global ID wins even when its path and index are stale.
                json!({"_type":"Ref", "settingsId":format!("{other}:last"),
                    "pathSegments":[other,"Missing"], "instanceIndex":2})
            } else if index % 2 == 0 {
                json!({"Ref":{"settingsId":"missing", "pathSegments":[other,"Same"],
                    "pathOrdinals":[1,count+1-index], "instanceIndex":2}})
            } else {
                json!({"_type":"Ref", "settingsId":"missing", "pathSegments":[other,"Same"],
                    "pathOrdinals":[1,count+1-index], "instanceIndex":2})
            };
            instance.properties.insert("Value".into(), reference);
            instance.attributes.insert("Ordinal".into(), json!(index));
            rows.push(instance);
        }
        rows.push(settings_instance(
            "script",
            "Controller",
            "ModuleScript",
            Some(0),
        ));
        fs::write(root.join(service).join("Controller.luau"), "return 42\n").unwrap();
        documents.insert(service.to_string(), settings_document(rows));
    }
    let mut expected = None;
    for (workers, transfer) in [(1, false), (4, false), (1, true), (4, true)] {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(workers)
            .build()
            .unwrap();
        let build = pool
            .install(|| {
                let inputs = documents
                    .iter()
                    .map(|(service, document)| {
                        let input = if transfer {
                            crate::rbx::model::RbxPlaceDocument::Owned(document.clone())
                        } else {
                            crate::rbx::model::RbxPlaceDocument::Borrowed(document)
                        };
                        (service.clone(), input)
                    })
                    .collect();
                crate::rbx::model::build_rbx_place_with_documents(
                    &root,
                    vec!["Workspace".into(), "ServerStorage".into()],
                    inputs,
                    true,
                    true,
                    false,
                )
            })
            .unwrap();
        assert_eq!(build.total_instances, (count + 2) * 2);
        let roots = build
            .service_roots
            .iter()
            .map(|(_, root)| *root)
            .collect::<Vec<_>>();
        for (root_index, root_ref) in roots.iter().enumerate() {
            let children = build.dom.get_by_ref(*root_ref).unwrap().children();
            let other = build
                .dom
                .get_by_ref(roots[1 - root_index])
                .unwrap()
                .children();
            assert_eq!(children.len(), count + 1);
            for index in 0..count {
                let instance = build.dom.get_by_ref(children[index]).unwrap();
                assert_eq!(
                    instance.properties.get(&"Value".into()),
                    Some(&RbxVariant::Ref(other[count - 1 - index]))
                );
            }
            assert_eq!(
                build.dom.get_by_ref(children[count]).unwrap().properties[&"Source".into()],
                RbxVariant::String("return 42\n".into())
            );
        }
        let mut bytes = Vec::new();
        rbx_binary::to_writer(&mut bytes, &build.dom, &roots).unwrap();
        if let Some(expected) = &expected {
            assert!(
                &bytes == expected,
                "Worker count or ownership transfer changed the serialized place"
            );
        } else {
            expected = Some(bytes);
        }
    }
}

#[test]
fn place_export_prevents_legacy_pivot_migration_without_dropping_primary_part_pivots() {
    let root = temp_dir("place-pivot-migration");
    fs::create_dir_all(root.join("Workspace")).unwrap();
    for (explicit_migration, has_pivot) in [
        (None, true),
        (Some(false), true),
        (Some(true), true),
        (None, false),
    ] {
        let mut workspace = settings_instance("root", "Workspace", "Workspace", None);
        if let Some(value) = explicit_migration {
            workspace
                .properties
                .insert("NeedsPivotMigration".into(), json!(value));
        }
        let mut model = settings_instance("model", "Car", "Model", Some(0));
        model.properties.insert(
            "PrimaryPart".into(),
            json!({"_type":"Ref","settingsId":"part"}),
        );
        if has_pivot {
            model.properties.insert(
                "WorldPivot".into(),
                json!({"_type":"CFrame","components":[1,2,3,1,0,0,0,1,0,0,0,1]}),
            );
        }
        let part = settings_instance("part", "Primary", "Part", Some(1));
        let mut solid = settings_instance("solid", "Solid", "IntersectOperation", Some(0));
        (solid.properties).insert("UnscaledVolume".into(), json!(8.0));
        settings_document(vec![workspace, model, part, solid])
            .write_file(&service_settings_path(&root.join("Workspace")))
            .unwrap();
        let build = crate::rbx::model::build_rbx_place(
            &root,
            vec!["Workspace".into()],
            None,
            false,
            false,
            false,
        )
        .unwrap();
        for extension in ["rbxl", "rbxlx"] {
            let path = root.join(format!("Pivots.{extension}"));
            let format = crate::rbx::model::RbxPlaceFormat::from_path(&path).unwrap();
            format
                .write(&path, &build.dom, &[build.service_roots[0].1])
                .unwrap();
            let decoded = format.read(&path).unwrap();
            let workspace = decoded.get_by_ref(decoded.root().children()[0]).unwrap();
            assert_eq!(
                workspace.properties.get(&"NeedsPivotMigration".into()),
                Some(&RbxVariant::Bool(explicit_migration.unwrap_or(false))),
                "{extension}"
            );
            assert_eq!(
                workspace.properties.get(&"ExplicitAutoJoints".into()),
                Some(&RbxVariant::Bool(true)),
                "{extension}"
            );
            let model = decoded.get_by_ref(workspace.children()[0]).unwrap();
            assert_eq!(
                model.properties.get(&"NeedsPivotMigration".into()),
                Some(&RbxVariant::Bool(false)),
                "{extension} must not migrate an already-captured model"
            );
            assert!(matches!(
                model.properties.get(&"PrimaryPart".into()),
                Some(RbxVariant::Ref(_))
            ));
            let pivot = match model.properties.get(&"WorldPivotData".into()) {
                Some(RbxVariant::OptionalCFrame(pivot)) => pivot.map(|pivot| pivot.position),
                _ => None,
            };
            assert_eq!(
                pivot,
                has_pivot.then(|| RbxVector3::new(1.0, 2.0, 3.0)),
                "{extension} must keep a saved model pivot and make none"
            );
            let solid = decoded.get_by_ref(workspace.children()[1]).unwrap();
            assert_eq!(
                solid.properties.get(&"UnscaledCofm".into()),
                Some(&RbxVariant::Vector3(RbxVector3::new(0.0, 0.0, 0.0))),
                "{extension} must not leave a union without a center of mass"
            );
        }
    }
}

/// Studio converts the lighting of an opened place unless the place says that
/// it is of today, each row with what the store holds and what the place says.
#[test]
fn a_built_place_keeps_its_lighting() {
    let root = temp_dir("place-lighting");
    fs::create_dir_all(root.join("Lighting")).unwrap();
    let technology = |name: &str| json!({"_type":"EnumItem","enumType":"Technology","name":name});
    let style = json!({"_type":"EnumItem","enumType":"LightingStyle","name":"Soft"});
    for (held, technology, marked) in [
        (vec![("Brightness", json!(2))], 5, true),
        (vec![("LightingStyle", style.clone())], 5, true),
        (
            vec![
                ("Technology", technology("Future")),
                ("LightingStyle", style),
            ],
            4,
            true,
        ),
        (vec![("Technology", technology("ShadowMap"))], 3, false),
    ] {
        let mut lighting = settings_instance("root", "Lighting", "Lighting", None);
        for (name, value) in held {
            lighting.properties.insert(name.into(), value);
        }
        settings_document(vec![lighting])
            .write_file(&service_settings_path(&root.join("Lighting")))
            .unwrap();
        let services = vec!["Lighting".into()];
        let build =
            crate::rbx::model::build_rbx_place(&root, services, None, false, false, false).unwrap();
        let built = build.dom.get_by_ref(build.service_roots[0].1).unwrap();
        let said = match built.properties.get(&"Technology".into()) {
            Some(RbxVariant::Enum(value)) => value.to_u32(),
            Some(RbxVariant::EnumItem(item)) => item.value,
            other => panic!("{other:?}"),
        };
        assert_eq!(said, technology);
        let marker = match built.properties.get(&"Attributes".into()) {
            Some(RbxVariant::Attributes(attributes)) => attributes
                .get("RBX_LightingTechnologyUnifiedMigration")
                .cloned(),
            _ => None,
        };
        assert_eq!(marker, marked.then_some(RbxVariant::Bool(true)));
    }
}

/// A place is built from the script files as they stand: a push would add
/// the ones the store has no script for, and take out the ones whose file is
/// gone.
#[test]
fn a_built_place_has_the_script_files_as_they_stand() {
    let root = temp_dir("build-loose-scripts");
    let service_dir = root.join("ServerScriptService");
    settings_document(vec![
        settings_instance("root", "ServerScriptService", "ServerScriptService", None),
        settings_instance("kept", "Kept", "Script", Some(0)),
        settings_instance("gone", "Gone", "Script", Some(0)),
        settings_instance("held", "Held", "Script", Some(0)),
        settings_instance("part", "Handle", "Part", Some(3)),
        settings_instance("turned", "Turned", "Script", Some(0)),
    ])
    .write_file(&service_settings_path(&service_dir))
    .unwrap();
    for (file, source) in [
        ("Kept.server.luau", "return 'kept'"),
        ("Turned.client.luau", "return 'turned'"),
        ("New.server.luau", "return 'new'"),
        ("Systems/Queue.luau", "return 'queue'"),
    ] {
        let file = service_dir.join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, source).unwrap();
    }
    let build = crate::rbx::model::build_rbx_place(
        &root,
        vec!["ServerScriptService".into()],
        None,
        false,
        false,
        true,
    )
    .unwrap();
    let dom = &build.dom;
    let mut built = (dom.descendants_of(build.service_roots[0].1))
        .skip(1)
        .map(|instance| {
            let source = match instance.properties.get(&"Source".into()) {
                Some(RbxVariant::String(source)) => source.as_str(),
                _ => "",
            };
            format!("{} {} {source}", instance.name, instance.class)
        })
        .collect::<Vec<_>>();
    built.sort();
    assert_eq!(
        built,
        [
            "Handle Part ",
            "Held Folder ",
            "Kept Script return 'kept'",
            "New Script return 'new'",
            "Queue ModuleScript return 'queue'",
            "Systems Folder ",
            "Turned LocalScript return 'turned'",
        ]
    );
}

#[test]
fn deleted_source_file_removes_leaf_but_demotes_init_script() {
    let project_root = temp_dir("deleted-source");
    let service_dir = project_root.join("src").join("ReplicatedFirst");
    fs::create_dir_all(service_dir.join("LoadingScreen")).unwrap();

    let document = settings_document(vec![
        settings_instance("root", "ReplicatedFirst", "ReplicatedFirst", None),
        settings_instance("script", "LoadingScreen", "LocalScript", Some(0)),
        settings_instance("frame", "Frame", "Frame", Some(1)),
        SettingsBytecodeInstance {
            settings_id: "reference".to_string(),
            name: "Reference".to_string(),
            class_name: "ObjectValue".to_string(),
            parent_index: Some(0),
            properties: Map::from_iter([(
                "Value".to_string(),
                json!({ "_type": "Ref", "instanceIndex": 2 }),
            )]),
            attributes: Map::new(),
        },
        SettingsBytecodeInstance {
            settings_id: "unrelated".to_string(),
            name: "Unrelated".to_string(),
            class_name: "Texture".to_string(),
            parent_index: Some(0),
            properties: Map::from_iter([(
                "EmissiveTint".to_string(),
                json!({ "_type": "Color3", "r": 1, "g": 1, "b": 1 }),
            )]),
            attributes: Map::new(),
        },
    ]);
    let settings_path = service_settings_path(&service_dir);
    document.write_file(&settings_path).unwrap();
    let changes = collect_and_apply_editor_changes(
        &project_root,
        vec![PathBuf::from(
            "src/ReplicatedFirst/LoadingScreen/init.client.luau",
        )],
        BridgeConnectionArgs::local(1.0),
    );

    assert_eq!(changes.instance_changes.len(), 1);
    assert_eq!(changes.instance_changes[0].mode, "replaceInstances");
    assert_eq!(
        changes.instance_changes[0].instances[0].settings_id,
        "script"
    );
    assert_eq!(
        changes.instance_changes[0].instances[0].class_name,
        "Folder"
    );
    assert!(changes.source_changes.is_empty());
    assert_eq!(changes.history_entries.len(), 1);
    assert_eq!(
        changes.history_entries[0].settings_id.as_deref(),
        Some("script")
    );
    let reference_change = changes
        .property_changes
        .iter()
        .find(|change| change.settings_id.as_deref() == Some("reference"))
        .unwrap();
    assert_eq!(
        reference_change
            .properties
            .get("Value")
            .and_then(Value::as_object)
            .and_then(|value| value.get("settingsId")),
        Some(&json!("script"))
    );
    let after = SettingsBytecode::read_file(&settings_path).unwrap();
    assert_eq!(after.instances.len(), 5);
    assert_eq!(after.instances[1].name, "LoadingScreen");
    assert_eq!(after.instances[1].class_name, "Folder");
    assert_eq!(after.instances[2].name, "Frame");
    assert_eq!(after.instances[2].parent_index, Some(1));
    assert!(
        changes
            .property_changes
            .iter()
            .all(|change| change.settings_id.as_deref() != Some("unrelated"))
    );

    let service_dir = project_root.join("src").join("ServerScriptService");
    fs::create_dir_all(&service_dir).unwrap();
    let document = settings_document(vec![
        settings_instance("root", "ServerScriptService", "ServerScriptService", None),
        settings_instance("script", "Harness", "Script", Some(0)),
    ]);
    let settings_path = service_settings_path(&service_dir);
    document.write_file(&settings_path).unwrap();
    let changes = collect_and_apply_editor_changes(
        &project_root,
        vec![PathBuf::from("src/ServerScriptService/Harness.server.luau")],
        BridgeConnectionArgs::local(1.0),
    );

    assert_eq!(changes.instance_changes.len(), 1);
    assert_eq!(changes.instance_changes[0].mode, "deleteInstances");
    assert_eq!(
        changes.instance_changes[0].instances[0].settings_id,
        "script"
    );
    let after = SettingsBytecode::read_file(&settings_path).unwrap();
    assert_eq!(after.instances.len(), 1);

    let _ = fs::remove_dir_all(project_root);
}

#[test]
fn compact_v5_axes_faces_ray_round_trip() {
    let strings: Vec<String> = Vec::new();
    let enum_names = EnumValueNameMap::new();

    let axes =
        decode_compact_v5_value(TYPE_ID_AXES, None, json!(5), &strings, &enum_names).unwrap();
    assert_eq!(axes, json!({"_type": "Axes", "axes": ["X", "Z"]}));
    assert_eq!(json_to_rbx_axes(&axes).unwrap().bits(), 5);

    let faces =
        decode_compact_v5_value(TYPE_ID_FACES, None, json!(63), &strings, &enum_names).unwrap();
    assert_eq!(
        faces,
        json!({"_type": "Faces", "faces": ["Right", "Top", "Back", "Left", "Bottom", "Front"]})
    );
    assert_eq!(json_to_rbx_faces(&faces).unwrap().bits(), 63);

    let ray = decode_compact_v5_value(
        TYPE_ID_RAY,
        None,
        json!([1.0, 2.0, 3.0, 4.0, 5.0, 6.0]),
        &strings,
        &enum_names,
    )
    .unwrap();
    assert_eq!(
        ray,
        json!({
            "_type": "Ray",
            "origin": {"x": 1.0, "y": 2.0, "z": 3.0},
            "direction": {"x": 4.0, "y": 5.0, "z": 6.0},
        })
    );
    let rbx_ray = json_to_rbx_ray(&ray).unwrap();
    assert_eq!(rbx_ray.origin, RbxVector3::new(1.0, 2.0, 3.0));
    assert_eq!(rbx_ray.direction, RbxVector3::new(4.0, 5.0, 6.0));
}

fn vc_test_instance(
    id: &str,
    name: &str,
    class: &str,
    parent: Option<usize>,
    props: &[(&str, Value)],
) -> SettingsBytecodeInstance {
    let mut properties = Map::new();
    for (key, value) in props {
        properties.insert((*key).to_string(), value.clone());
    }
    SettingsBytecodeInstance {
        settings_id: id.into(),
        name: name.into(),
        class_name: class.into(),
        parent_index: parent,
        properties,
        attributes: Map::new(),
    }
}

fn merge_settings_documents(
    base: &SettingsBytecode,
    ours: &SettingsBytecode,
    theirs: &SettingsBytecode,
    prefer: Option<bool>,
) -> (
    SettingsBytecode,
    Vec<crate::project::version_control::VcMergeConflict>,
) {
    let mut sides = crate::project::version_control::VcSides {
        rest: prefer,
        ..Default::default()
    };
    crate::project::version_control::merge_settings_documents(base, ours, theirs, &mut sides)
}

#[test]
fn vc_merge_conflicts_on_same_property_and_prefer_resolves() {
    let base = settings_document(vec![
        vc_test_instance("root", "S", "Folder", None, &[]),
        vc_test_instance("c", "Part", "Part", Some(0), &[("A", json!(1))]),
    ]);
    let side = |value: i64| {
        let mut part = vc_test_instance("c", "Part", "Part", Some(0), &[("A", json!(value))]);
        (part.attributes).insert("RBX_OnlyStudios".into(), json!(value));
        settings_document(vec![
            vc_test_instance("root", "S", "Folder", None, &[]),
            part,
        ])
    };
    let (ours, theirs) = (side(2), side(3));
    let (_, conflicts) = merge_settings_documents(&base, &ours, &theirs, None);
    assert_eq!(conflicts.len(), 1);
    assert_eq!(
        crate::project::version_control::conflict_lines(
            &conflicts,
            &[ours.clone(), theirs.clone()]
        ),
        [format!(
            "S.Part (Part): [{}] property A: ours=2 theirs=3 (base=1)",
            crate::project::version_control::vc_conflict_id(&conflicts[0])
        )]
    );

    let (merged, conflicts) = merge_settings_documents(&base, &ours, &theirs, Some(false));
    assert!(conflicts.is_empty());
    let child = merged
        .instances
        .iter()
        .find(|instance| instance.settings_id == "c")
        .unwrap();
    assert_eq!(child.properties.get("A"), Some(&json!(3)));
}

#[test]
fn vc_merge_keeps_parallel_additions_with_colliding_ids() {
    let base = settings_document(vec![vc_test_instance("root", "S", "Folder", None, &[])]);
    let ours = settings_document(vec![
        vc_test_instance("root", "S", "Folder", None, &[]),
        vc_test_instance("editor:1", "OursChild", "Folder", Some(0), &[]),
    ]);
    let theirs = settings_document(vec![
        vc_test_instance("root", "S", "Folder", None, &[]),
        vc_test_instance("editor:1", "TheirsChild", "Folder", Some(0), &[]),
    ]);
    let (merged, conflicts) = merge_settings_documents(&base, &ours, &theirs, None);
    assert!(conflicts.is_empty());
    assert_eq!(merged.instances.len(), 3);
    let names: Vec<&str> = merged
        .instances
        .iter()
        .map(|instance| instance.name.as_str())
        .collect();
    assert!(names.contains(&"OursChild"));
    assert!(names.contains(&"TheirsChild"));
    let ids: HashSet<&str> = merged
        .instances
        .iter()
        .map(|instance| instance.settings_id.as_str())
        .collect();
    assert_eq!(ids.len(), 3, "colliding additions must get distinct ids");

    // Two sessions of Studio number what they make alike.
    let pulled = |unique: &str, size: i64| {
        let own = [("UniqueId", json!(unique)), ("Size", json!(size))];
        settings_document(vec![
            vc_test_instance("root", "S", "Folder", None, &[]),
            vc_test_instance("debug:1_7", "Part", "Part", Some(0), &own),
        ])
    };
    for (theirs, instances, conflicts) in [("a", 2, 1), ("b", 3, 0)] {
        let merged = merge_settings_documents(&base, &pulled("a", 1), &pulled(theirs, 2), None);
        assert_eq!(
            (merged.0.instances.len(), merged.1.len()),
            (instances, conflicts)
        );
    }
}

/// Both branches saved in a Studio that computed these anew.
#[test]
fn vc_merge_asks_nothing_over_what_the_engine_computes() {
    let saved = |number: i64, size: i64| {
        let of_part = [
            ("Size", json!(size)),
            ("VertexCount", json!(number)),
            ("UnscaledVolume", json!(number)),
            ("UnscaledCofm", json!([number, 0, 0])),
        ];
        let of_weld = [("CFrame0", json!([number]))];
        let mut part = vc_test_instance("part", "Part", "MeshPart", Some(0), &of_part);
        part.attributes.insert("RBX_Version".into(), json!(number));
        settings_document(vec![
            vc_test_instance("root", "Workspace", "Workspace", None, &[]),
            part,
            vc_test_instance("weld", "Weld", "WeldConstraint", Some(1), &of_weld),
        ])
    };
    let merge = |sizes: [i64; 2]| {
        let sides = [saved(2, sizes[0]), saved(3, sizes[1])];
        merge_settings_documents(&saved(1, 1), &sides[0], &sides[1], None)
    };
    let (merged, conflicts) = merge([1, 5]);
    let conflicts = conflicts.iter().map(|one| &one.detail).collect::<Vec<_>>();
    assert!(conflicts.is_empty(), "{conflicts:?}");
    assert_eq!(merged.instances[1].properties["Size"], json!(5));
    assert_eq!(merge([4, 5]).1.len(), 1);
}

#[test]
fn vc_merge_applies_clean_deletions_and_flags_delete_modify() {
    let base = settings_document(vec![
        vc_test_instance("root", "S", "Folder", None, &[]),
        vc_test_instance("c", "Part", "Part", Some(0), &[("A", json!(1))]),
    ]);
    let ours = base.clone();
    let theirs = settings_document(vec![vc_test_instance("root", "S", "Folder", None, &[])]);
    let (merged, conflicts) = merge_settings_documents(&base, &ours, &theirs, None);
    assert!(conflicts.is_empty());
    assert_eq!(merged.instances.len(), 1);

    let ours_modified = settings_document(vec![
        vc_test_instance("root", "S", "Folder", None, &[]),
        vc_test_instance("c", "Part", "Part", Some(0), &[("A", json!(9))]),
    ]);
    let (_, conflicts) = merge_settings_documents(&base, &ours_modified, &theirs, None);
    assert_eq!(conflicts.len(), 1);
    let (merged, conflicts) = merge_settings_documents(&base, &ours_modified, &theirs, Some(false));
    assert!(conflicts.is_empty());
    assert_eq!(merged.instances.len(), 1, "prefer theirs applies deletion");
    let (merged, conflicts) = merge_settings_documents(&base, &ours_modified, &theirs, Some(true));
    assert!(conflicts.is_empty());
    assert_eq!(merged.instances.len(), 2, "prefer ours keeps modification");
}

/// A store of a StarterPlayer whose ids are `root` and `scripts`, with one
/// property of the service and one script.
fn starter_player(root: &str, scripts: &str, speed: (&str, f64), script: &str) -> SettingsBytecode {
    let class = "StarterPlayerScripts";
    settings_document(vec![
        vc_test_instance(
            root,
            "StarterPlayer",
            "StarterPlayer",
            None,
            &[(speed.0, json!(speed.1))],
        ),
        vc_test_instance(scripts, class, class, Some(0), &[]),
        vc_test_instance(script, script, "LocalScript", Some(1), &[]),
    ])
}

fn vcm(staged: PathBuf, prefer: Option<&str>, resolve: &[String]) -> Result<()> {
    crate::project::version_control::vc_merge(crate::cli::args::VcMergeArgs {
        base: None,
        ours: None,
        theirs: None,
        staged: Some(staged),
        path: None,
        output: None,
        prefer: prefer.map(str::to_string),
        resolve: resolve.to_vec(),
        pretty: false,
    })
}

/// A project of Git with a stopped merge of `theirs` into `ours`.
fn stopped_store_merge(
    name: &str,
    [base, ours, theirs]: [Option<&SettingsBytecode>; 3],
) -> Result<(crate::system::files::OnDrop<impl FnOnce()>, PathBuf)> {
    let dir = support::project_dir(name);
    let store = dir.join("StarterPlayer.renium");
    let git = |args: &[&str]| {
        let mut command = crate::system::tools::hidden_command("git");
        command.args(["-c", "user.name=Test", "-c", "user.email=test@example.com"]);
        command.args(args).current_dir(&dir).output().unwrap()
    };
    git(&["init", "-b", "base"]);
    for (branch, document) in [("base", base), ("ours", ours), ("theirs", theirs)] {
        git(&["checkout", "-b", branch, "base"]);
        if let Some(document) = document {
            document.write_file(&store)?;
        }
        git(&["add", "-A"]);
        git(&["commit", "--allow-empty", "-m", branch]);
    }
    git(&["checkout", "ours"]);
    assert!(!git(&["merge", "theirs"]).status.success());
    let clean = dir.clone();
    let clean = crate::system::files::OnDrop::new(move || {
        let _ = fs::remove_dir_all(clean);
    });
    Ok((clean, store))
}

#[test]
fn stores_both_branches_added_merge_into_one_service() -> Result<()> {
    let ours = starter_player("1", "debug:1_1", ("CharacterWalkSpeed", 20.0), "Ours");
    let theirs = starter_player("editor:0", "1", ("CharacterJumpHeight", 9.0), "Theirs");
    let (_clean, store) =
        stopped_store_merge("vcm-both-added", [None, Some(&ours), Some(&theirs)])?;
    vcm(store.clone(), None, &[])?;
    let merged = SettingsBytecode::read_file(&store)?;
    let held = (merged.instances.iter())
        .map(|row| (row.name.as_str(), row.parent_index))
        .collect::<Vec<_>>();
    assert_eq!(
        held,
        [
            ("StarterPlayer", None),
            ("StarterPlayerScripts", Some(0)),
            ("Ours", Some(1)),
            ("Theirs", Some(1)),
        ]
    );
    let service = &merged.instances[0].properties;
    assert_eq!(service["CharacterWalkSpeed"], json!(20.0));
    assert_eq!(service["CharacterJumpHeight"], json!(9.0));

    // Two models are two, also where both begin with a folder.
    let none = settings_document(Vec::new());
    let model = |id: &str| settings_document(vec![vc_test_instance(id, id, "Folder", None, &[])]);
    let (merged, _) = merge_settings_documents(&none, &model("Left"), &model("Right"), None);
    assert_eq!(merged.instances.len(), 2);

    // It is one service under another name too.
    let mut renamed = theirs.clone();
    renamed.instances[0].name = "Spieler".into();
    let (merged, _) = merge_settings_documents(&none, &ours, &renamed, Some(true));
    let held = (merged.instances.iter())
        .map(|row| (row.name.as_str(), row.parent_index))
        .collect::<Vec<_>>();
    assert_eq!(
        held,
        [
            ("StarterPlayer", None),
            ("StarterPlayerScripts", Some(0)),
            ("Ours", Some(1)),
            ("Theirs", Some(1)),
        ]
    );
    Ok(())
}

#[test]
fn each_conflict_of_a_store_takes_the_side_given_for_its_id() -> Result<()> {
    let speeds = |walk: f64, jump: f64| {
        let mut store = starter_player("1", "2", ("CharacterWalkSpeed", walk), "Main");
        let service = &mut store.instances[0].properties;
        service.insert("CharacterJumpHeight".into(), json!(jump));
        store
    };
    let [base, ours, theirs] = [speeds(16.0, 7.0), speeds(20.0, 8.0), speeds(24.0, 9.0)];
    let (_, conflicts) = merge_settings_documents(&base, &ours, &theirs, None);
    let walk = (conflicts.iter())
        .find(|conflict| conflict.field.as_deref() == Some("CharacterWalkSpeed"))
        .map(crate::project::version_control::vc_conflict_id)
        .unwrap();
    let (_clean, store) =
        stopped_store_merge("vcm-resolve", [Some(&base), Some(&ours), Some(&theirs)])?;
    let before = fs::read(&store)?;
    assert!(vcm(store.clone(), Some("theirs"), &["deadbeef=ours".into()]).is_err());
    assert!(vcm(store.clone(), None, &[format!("{walk}=ours")]).is_err());
    assert_eq!(fs::read(&store)?, before);
    vcm(store.clone(), Some("theirs"), &[format!("{walk}=ours")])?;
    let merged = SettingsBytecode::read_file(&store)?;
    let service = &merged.instances[0].properties;
    assert_eq!(service["CharacterWalkSpeed"], json!(20.0));
    assert_eq!(service["CharacterJumpHeight"], json!(9.0));
    Ok(())
}

#[test]
fn a_git_command_that_stopped_for_a_conflict_holds_live_sync() -> Result<()> {
    use crate::project::version_control::{git_folder, git_work};
    let dir = support::project_dir("git-work");
    let _clean = crate::system::files::OnDrop::new(|| {
        let _ = fs::remove_dir_all(&dir);
    });
    let (worktree, folder) = (dir.join("shop"), dir.join("main/.git/worktrees/shop"));
    fs::create_dir_all(&worktree)?;
    fs::create_dir_all(&folder)?;
    fs::write(
        worktree.join(".git"),
        format!("gitdir: {}\n", folder.display()),
    )?;
    assert_eq!(git_folder(&worktree).as_ref(), Some(&folder));
    // An older Git leaves this one after a rebase that ended.
    fs::write(folder.join("REBASE_HEAD"), "")?;
    assert_eq!(git_work(&folder), None);
    fs::create_dir(folder.join("rebase-merge"))?;
    assert!(git_work(&folder).unwrap().contains("`git rebase --abort`"));
    Ok(())
}

#[test]
fn targeted_service_root_properties_survive_descendant_only_upsert_selection() {
    let mut document = settings_document(vec![
        settings_instance("root", "Lighting", "Lighting", None),
        settings_instance("child", "Atmosphere", "Atmosphere", Some(0)),
    ]);
    document.instances[0]
        .properties
        .insert("Brightness".into(), json!(3));
    document.instances[0]
        .attributes
        .insert("Environment".into(), json!("night"));
    let mut changes = EditorChangeSet::default();
    crate::editor::diff::append_editor_target_changes(
        &mut changes,
        &document,
        "Lighting",
        &EditorPropertyFilter {
            settings_ids: HashSet::from(["root".into()]),
            ..Default::default()
        },
        crate::editor::diff::EditorTargetChangeOptions {
            upsert_instances: true,
            properties: true,
            property_scope: crate::editor::diff::EditorPropertyScope::All,
            database: rbx_reflection_database::get().unwrap(),
            outside_references: None,
            created: None,
            untold: &[],
        },
    );
    assert!(
        changes.instance_changes.is_empty(),
        "engine service must not be recreated"
    );
    assert_eq!(changes.property_changes.len(), 1);
    let root = &changes.property_changes[0];
    assert_eq!(root.path_segments, ["Lighting"]);
    assert_eq!(root.properties["Brightness"], 3);
    assert_eq!(root.attributes["Environment"], "night");
}

/// A write clears the temporary files a process that no longer runs left in
/// the directory, whichever file they were for, and in the local state of the
/// project, and leaves the ones of this process. The directory is listed once for the files written into it.
#[test]
fn a_write_clears_the_stale_temporary_files_of_its_directory() {
    let root = temp_dir("stale-temps");
    let state = root.join(".renium");
    fs::create_dir(&state).unwrap();
    fs::write(state.join(".gitignore"), "/*").unwrap();
    let [stale, own] = [
        "other.luau.2000000000-3.renium-tmp".to_string(),
        format!("other.luau.{}-900000.renium-tmp", std::process::id()),
    ]
    .map(|name| [&root, &state].map(|folder| folder.join(&name)));
    for temp in stale.iter().chain(&own) {
        fs::write(temp, "half written").unwrap();
    }
    crate::system::files::write_bytes_if_changed_in_existing_dir(
        &root.join("a.luau"),
        b"return 1
",
    )
    .unwrap();
    assert_eq!(stale.map(|temp| temp.exists()), [false; 2]);
    assert_eq!(own.map(|temp| temp.exists()), [true; 2]);
    assert_eq!(
        fs::read_to_string(root.join("a.luau")).unwrap(),
        "return 1
"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_folder_is_made_while_another_command_removes_the_empty_parent() {
    let root = temp_dir("shared-parent");
    let parent = root.join("shared");
    let command = || {
        (0..200).find_map(|_| {
            let made = crate::system::files::create_unique_directory(&parent, "");
            let ended = made.and_then(|own| Ok(fs::remove_dir(own)?));
            let _ = fs::remove_dir(&parent);
            ended.err()
        })
    };
    let failed = std::thread::scope(|scope| {
        [(); 4]
            .map(|()| scope.spawn(command))
            .map(|command| command.join().unwrap())
    });
    assert!(failed.iter().all(Option::is_none), "{failed:?}");
    let _ = fs::remove_dir_all(&root);
}

/// A background thread removes the folder while nothing is in it.
#[test]
fn the_first_command_of_a_project_has_its_folder_though_another_clears_it() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let root = temp_dir("folder-cleared");
    let folder = root.join(".renium");
    let ends = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !ends.load(Ordering::Relaxed) {
                let _ = fs::remove_dir(&folder);
                std::thread::sleep(std::time::Duration::from_micros(500));
            }
        });
        let made = (0..300).try_for_each(|_| {
            crate::project::version_control::ensure_renium_local_state_ignored(&root)?;
            // A scanner that has it open keeps it there, which is fine for the next round.
            let _ = fs::remove_file(folder.join(".gitignore"));
            Ok::<_, anyhow::Error>(())
        });
        ends.store(true, Ordering::Relaxed);
        made.unwrap();
    });
}

#[test]
fn git_gets_the_settings_of_a_project_and_nothing_of_one_machines_sync() -> anyhow::Result<()> {
    let root = temp_dir("local-state-ignored");
    let git = |args: &[&str]| {
        let args = args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
        crate::system::tools::run_git_checked("git", &args, &root)
    };
    git(&["init", "-q"])?;
    let state = root.join(".renium");
    fs::create_dir(&state)?;
    fs::write(state.join(".gitignore"), "/cache/\n")?;
    crate::project::version_control::ensure_renium_local_state_ignored(&root)?;
    for local in [
        "cache/a",
        "reconcile/a",
        "import-settlement/a",
        "store-migration/a",
        "reports/a",
        "editor-history/a",
        "import-base.json",
        "map-cache.json",
        "studio-target.json",
        "config.json",
        "link.lock.json",
        "uploads.json",
    ] {
        let file = state.join(local);
        fs::create_dir_all(file.parent().unwrap())?;
        fs::write(file, "{}")?;
    }
    git(&["add", "-A"])?;
    let held = git(&["ls-files"])?;
    assert_eq!(
        held.lines().collect::<Vec<_>>(),
        [
            ".renium/.gitignore",
            ".renium/config.json",
            ".renium/link.lock.json",
            ".renium/uploads.json"
        ]
    );
    Ok(())
}

/// Whoever reads a file of a project while Renium replaces it finds the old
/// one or the new one, and whoever lists its folder, as Git does, no other.
/// NTFS itself takes the old name away for up to 200 ms where its log is full
/// at that instant, in every rename it has: in up to 6 of 1,000 replacements
/// on a volume with a log of 2 MB. A gap between two steps of Renium is met
/// in 380 to 996 of 1,000.
#[test]
fn a_file_is_never_missing_while_it_is_replaced() {
    let root = temp_dir("replaced-while-read");
    crate::project::version_control::ensure_renium_local_state_ignored(&root).unwrap();
    let file = root.join("pair.rmp");
    fs::write(&file, "0").unwrap();
    let done = std::sync::atomic::AtomicBool::new(false);
    let writing = std::sync::atomic::AtomicU32::new(0);
    let (missing, others) = std::thread::scope(|scope| {
        let lister = scope.spawn(|| {
            let mut others = std::collections::BTreeSet::new();
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                let listed = fs::read_dir(&root).unwrap().flatten();
                others.extend(listed.map(|entry| entry.file_name()));
            }
            others
        });
        let reader = scope.spawn(|| {
            let mut missing = std::collections::BTreeSet::new();
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                let read = fs::read(&file);
                if read.is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound) {
                    missing.insert(writing.load(std::sync::atomic::Ordering::Relaxed));
                }
            }
            missing
        });
        let written = (0..2000u32).try_for_each(|write| {
            writing.store(write, std::sync::atomic::Ordering::Relaxed);
            crate::system::files::atomic_write_note(&file, write.to_string().as_bytes())
        });
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        written.unwrap();
        (reader.join().unwrap(), lister.join().unwrap())
    });
    let of_windows = if cfg!(windows) { 100 } else { 0 };
    assert!(missing.len() <= of_windows, "missing in {missing:?}");
    assert_eq!(Vec::from_iter(others), [".renium", "pair.rmp"]);
    assert_eq!(fs::read(&file).unwrap(), b"1999");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn streaming_json_failure_preserves_the_existing_file() {
    struct BrokenJson;

    impl Serialize for BrokenJson {
        fn serialize<S>(&self, _serializer: S) -> std::result::Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            Err(serde::ser::Error::custom(
                "intentional serialization failure",
            ))
        }
    }

    let root = temp_dir("atomic-json");
    let path = root.join("cache.json");
    fs::write(&path, "existing\n").unwrap();

    assert!(write_json_streaming(&path, &BrokenJson).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "existing\n");
    assert!(fs::read_dir(&root).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".renium-tmp")
    }));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn protected_place_writes_patch_binary_properties_and_attributes() {
    let dir = temp_dir("protected-place-writes");
    let path = dir.join("place.rbxl");
    let mut dom = RbxWeakDom::new(RbxInstanceBuilder::new("DataModel"));
    let mut builder = RbxInstanceBuilder::new("MaterialService").with_name("MaterialService");
    builder.add_property("Use2022Materials", RbxVariant::Bool(false));
    let service = dom.insert(dom.root_ref(), builder);
    let output = File::create(&path).unwrap();
    rbx_binary::to_writer(BufWriter::new(output), &dom, &[service]).unwrap();
    let rows = vec![
        json!({
            "kind": "property",
            "pathSegments": ["MaterialService"],
            "pathOrdinals": [1],
            "name": "Use2022Materials",
            "value": true,
        }),
        json!({
            "kind": "attribute",
            "pathSegments": ["MaterialService"],
            "pathOrdinals": [1],
            "name": "ReniumTest",
            "value": 4,
        }),
    ];
    let review_rows = protected_write_rows_with_previous_values(&path, &rows).unwrap();
    assert_eq!(review_rows[0].get("oldValueKnown"), Some(&json!(true)));
    assert_eq!(review_rows[0].get("oldValue"), Some(&json!(false)));
    assert_eq!(review_rows[1].get("oldValueKnown"), Some(&json!(true)));
    assert_eq!(review_rows[1].get("oldValueMissing"), Some(&json!(true)));
    assert_eq!(patch_place_protected_writes(&path, &rows).unwrap(), 2);
    let input = File::open(&path).unwrap();
    let output_dom = rbx_binary::from_reader(BufReader::new(input)).unwrap();
    let output_service = output_dom
        .get_by_ref(output_dom.root().children()[0])
        .unwrap();
    assert_eq!(
        output_service.properties.get(&"Use2022Materials".into()),
        Some(&RbxVariant::Bool(true))
    );
    let attributes = match output_service.properties.get(&"Attributes".into()) {
        Some(RbxVariant::Attributes(attributes)) => attributes,
        other => panic!("unexpected attributes: {other:?}"),
    };
    assert_eq!(
        attributes.get("ReniumTest"),
        Some(&RbxVariant::Float64(4.0))
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn unknown_property_types_survive_settings_and_binary_round_trips() {
    let database = rbx_reflection_database::get().unwrap();
    let import_refs = BytecodeModelImportRefs::default();
    let export_refs = BytecodeModelExportRefs::default();
    let content = RbxVariant::Content(RbxContent::from_uri("rbxassetid://123"));
    let float = RbxVariant::Float32(0.75);

    let content_json =
        rbx_variant_to_persisted_settings_json(&content, None, database, &import_refs).unwrap();
    let float_json =
        rbx_variant_to_persisted_settings_json(&float, None, database, &import_refs).unwrap();
    assert_eq!(content_json.get("_type"), Some(&json!("Content")));
    assert_eq!(float_json.get("_type"), Some(&json!("Float32")));

    let content_round_trip =
        json_to_rbx_property_variant(&content_json, None, database, &export_refs).unwrap();
    let float_round_trip =
        json_to_rbx_property_variant(&float_json, None, database, &export_refs).unwrap();
    assert_eq!(content_round_trip, content);
    assert_eq!(float_round_trip, float);

    let root = RbxInstanceBuilder::new("Decal")
        .with_property("EmissiveMaskContent", content_round_trip)
        .with_property("EmissiveStrength", float_round_trip);
    let mut dom = RbxWeakDom::new(RbxInstanceBuilder::new("DataModel"));
    let root = dom.insert(dom.root_ref(), root);
    let mut bytes = Vec::new();
    rbx_binary::to_writer(&mut bytes, &dom, &[root]).unwrap();
    let decoded = rbx_binary::from_reader(std::io::Cursor::new(bytes)).unwrap();
    let decoded_root = decoded.get_by_ref(decoded.root().children()[0]).unwrap();
    assert_eq!(
        decoded_root.properties.get(&"EmissiveMaskContent".into()),
        Some(&content),
        "{:?}",
        decoded_root.properties
    );
    assert_eq!(
        decoded_root.properties.get(&"EmissiveStrength".into()),
        Some(&float)
    );
}

#[test]
fn game_settings_properties_are_not_sent_or_patched() {
    let path = vec!["Players".to_string()];
    assert!(is_externally_managed_editor_property(
        "Players",
        "Players",
        &path,
        "MaxPlayers"
    ));
    assert!(is_externally_managed_protected_write(&json!({
        "service": "Players",
        "className": "Players",
        "pathSegments": ["Players"],
        "name": "PreferredPlayers",
    })));
    assert!(!is_externally_managed_editor_property(
        "Players",
        "Players",
        &path,
        "CharacterAutoLoads"
    ));
    assert!(protected_write_matches_previous(&json!({
        "oldValueKnown": true,
        "oldValue": {"_type": "EnumItem", "name": "Improved", "value": 1},
        "value": {"_type": "EnumItem", "name": "Improved"},
    })));
    assert!(!protected_write_matches_previous(&json!({
        "oldValueKnown": true,
        "oldValueMissing": true,
        "value": false,
    })));
}

#[test]
fn editor_review_payload_keeps_every_instance_row() {
    let instances = (0..5002)
        .map(|index| EditorInstanceDescriptor {
            settings_id: format!("editor:{index}"),
            path_segments: vec!["Workspace".to_string(), format!("Part{index}")],
            path_ordinals: Vec::new(),
            class_name: if index == 0 { "Terrain" } else { "Part" }.to_string(),
            previous_path_segments: match index {
                5001 => vec!["Workspace".to_string(), "Old".to_string()],
                _ => Vec::new(),
            },
            ..EditorInstanceDescriptor::default()
        })
        .collect();
    let changes = EditorChangeSet {
        instance_changes: vec![EditorInstanceChange {
            mode: "reconcileService".to_string(),
            service: "Workspace".to_string(),
            allow_deletes: true,
            instances,
            preserve_instances: Vec::new(),
        }],
        ..EditorChangeSet::default()
    };

    let review = editor_review_payload(&changes, false);
    let (change_count, rows) = (review.change_count, review.rows);

    assert_eq!(change_count, 5001);
    assert_eq!(rows.len(), 5001);
    assert_eq!(rows[0].get("previousPathSegments"), None);
    assert_eq!(
        rows[5000]["previousPathSegments"],
        json!(["Workspace", "Old"])
    );
    assert!(rows.iter().all(|row| {
        row.get("entries")
            .and_then(Value::as_array)
            .and_then(|entries| entries.first())
            .and_then(|entry| entry.get("kind"))
            == Some(&json!("instanceReconcile"))
    }));
}

#[test]
fn base_place_numbers_take_the_declared_width_before_writing() {
    let mut dom = RbxWeakDom::new(RbxInstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    let workspace = dom.insert(
        root,
        RbxInstanceBuilder::new("Workspace")
            .with_property("SimulationRate", RbxVariant::Float64(1.0))
            .with_property("FallenPartsDestroyHeight", RbxVariant::Float64(-500.0))
            .with_property("Gravity", RbxVariant::Float32(196.2)),
    );
    crate::rbx::model::coerce_numeric_property_widths(&mut dom);
    let properties = &dom.get_by_ref(workspace).unwrap().properties;
    assert_eq!(
        properties.get(&"SimulationRate".into()),
        Some(&RbxVariant::Float32(1.0))
    );
    assert_eq!(
        properties.get(&"FallenPartsDestroyHeight".into()),
        Some(&RbxVariant::Float32(-500.0))
    );
    assert_eq!(
        properties.get(&"Gravity".into()),
        Some(&RbxVariant::Float32(196.2))
    );
    let mut output = Vec::new();
    rbx_binary::to_writer(&mut output, &dom, &[workspace]).unwrap();
}

#[test]
fn bytecode_export_uses_size_for_file_created_meshes_in_all_formats() {
    let mut properties = Map::new();
    properties.insert("MeshId".to_string(), json!("rbxassetid://1"));
    properties.insert("Size".to_string(), vector3_json(4.0, 5.0, 6.0));
    let (project_root, settings_path) =
        write_mesh_export_fixture("file-created-mesh", None, properties);
    assert_mesh_exports(&project_root, &settings_path, (4.0, 5.0, 6.0));
    let _ = fs::remove_dir_all(project_root);
}

#[test]
fn bytecode_export_uses_transport_mesh_size_in_all_formats() {
    let mut properties = Map::new();
    properties.insert("Size".to_string(), vector3_json(2.0, 4.0, 6.0));
    properties.insert(
        MESH_INITIAL_SIZE_PROPERTY.to_string(),
        vector3_json(0.0, 0.0, 0.0),
    );
    properties.insert(
        MESH_SIZE_TRANSPORT_PROPERTY.to_string(),
        vector3_json(7.0, 8.0, 9.0),
    );
    let (project_root, settings_path) =
        write_mesh_export_fixture("transport-mesh-size", Some(0.25), properties);
    assert_mesh_exports(&project_root, &settings_path, (7.0, 8.0, 9.0));
    let _ = fs::remove_dir_all(project_root);
}

#[test]
fn synthesized_mesh_initial_size_prefers_mesh_size_over_scale_fallback() {
    let mut model_properties = Map::new();
    model_properties.insert("Scale".to_string(), json!(0.25));
    let mut mesh_properties = Map::new();
    mesh_properties.insert("Size".to_string(), vector3_json(2.0, 4.0, 6.0));
    mesh_properties.insert(
        MESH_SIZE_TRANSPORT_PROPERTY.to_string(),
        vector3_json(7.0, 8.0, 9.0),
    );

    let document = settings_document(vec![
        settings_instance("root", "Workspace", "Workspace", None),
        SettingsBytecodeInstance {
            settings_id: "model".to_string(),
            name: "ScaledModel".to_string(),
            class_name: "Model".to_string(),
            parent_index: Some(0),
            properties: model_properties,
            attributes: Map::new(),
        },
        SettingsBytecodeInstance {
            settings_id: "union".to_string(),
            name: "Union".to_string(),
            class_name: "UnionOperation".to_string(),
            parent_index: Some(1),
            properties: mesh_properties,
            attributes: Map::new(),
        },
    ]);
    let database = rbx_reflection_database::get().unwrap();

    let initial_size =
        synthesized_mesh_initial_size_for_rbx_export(&document, 2, database).unwrap();

    assert_rbx_vector3_close(initial_size, 7.0, 8.0, 9.0);
}

#[test]
fn synthesized_mesh_initial_size_handles_metadata_states() {
    let database = rbx_reflection_database::get().unwrap();
    for (class_name, properties, expected) in [
        (
            "PartOperation",
            Map::from_iter([
                (
                    MESH_INITIAL_SIZE_PROPERTY.to_string(),
                    vector3_json(0.0, 0.0, 0.0),
                ),
                (
                    MESH_SIZE_TRANSPORT_PROPERTY.to_string(),
                    vector3_json(3.0, 6.0, 9.0),
                ),
            ]),
            Some((3.0, 6.0, 9.0)),
        ),
        (
            "MeshPart",
            Map::from_iter([
                (
                    MESH_INITIAL_SIZE_PROPERTY.to_string(),
                    vector3_json(1.0, 2.0, 3.0),
                ),
                (
                    MESH_SIZE_TRANSPORT_PROPERTY.to_string(),
                    vector3_json(7.0, 8.0, 9.0),
                ),
            ]),
            None,
        ),
        (
            "MeshPart",
            Map::from_iter([
                ("Size".to_string(), vector3_json(4.0, 5.0, 6.0)),
                ("MeshId".to_string(), json!("rbxassetid://1")),
            ]),
            Some((4.0, 5.0, 6.0)),
        ),
        (
            "MeshPart",
            Map::from_iter([("Size".to_string(), vector3_json(4.0, 5.0, 6.0))]),
            None,
        ),
    ] {
        let document = single_mesh_document(class_name, properties);
        let actual = synthesized_mesh_initial_size_for_rbx_export(&document, 1, database);
        match expected {
            Some((x, y, z)) => assert_rbx_vector3_close(actual.unwrap(), x, y, z),
            None => assert!(actual.is_none()),
        }
    }
}

#[test]
fn a_whole_part_goes_with_its_mesh_size_and_its_legacy_fields() {
    let mut mesh_properties = Map::new();
    mesh_properties.insert("meshSize".to_string(), vector3_json(7.0, 8.0, 9.0));
    mesh_properties.insert("Size".to_string(), vector3_json(1.0, 2.0, 3.0));
    mesh_properties.insert("BackParamA".to_string(), json!(0));
    mesh_properties.insert("Velocity".to_string(), vector3_json(0.0, 1.0, 0.0));

    let document = settings_document(vec![
        settings_instance("root", "Workspace", "Workspace", None),
        SettingsBytecodeInstance {
            settings_id: "mesh".to_string(),
            name: "Mesh".to_string(),
            class_name: "MeshPart".to_string(),
            parent_index: Some(0),
            properties: mesh_properties,
            attributes: Map::new(),
        },
    ]);

    let mut changes = EditorChangeSet::default();
    append_editor_property_changes(
        &mut changes,
        &document,
        "Workspace",
        &EditorPropertyFilter::default(),
        rbx_reflection_database::get().unwrap(),
    );

    assert_eq!(changes.property_changes.len(), 1);
    let properties = &changes.property_changes[0].properties;
    for sent in ["Size", "BackParamA", "Velocity"] {
        assert!(properties.contains_key(sent), "{sent} was left out");
    }
    assert_eq!(
        properties.get("MeshSize"),
        Some(&vector3_json(7.0, 8.0, 9.0))
    );
}

#[test]
fn default_property_elision_never_skips_mesh_size_transport_property() {
    let mesh_size = vector3_json(7.0, 8.0, 9.0);
    let mut mesh_defaults = Map::new();
    mesh_defaults.insert(MESH_SIZE_TRANSPORT_PROPERTY.to_string(), mesh_size.clone());
    let mut class_defaults_by_class = HashMap::new();
    class_defaults_by_class.insert("MeshPart".to_string(), mesh_defaults);

    let state = ServiceState {
        instances: Vec::new(),
        native_properties_by_instance: None,
        children_by_index: Vec::new(),
        source_in_subtree: Vec::new(),
        service_root_index: 0,
        class_defaults_by_class,
        properties_default_elided: false,
        dense_index_topology: false,
    };

    assert!(
        !is_default_property_value(&state, "MeshPart", "meshSize", &mesh_size),
        "MeshSize transport metadata should never be default-elided"
    );
}

/// A model exported from a store and imported into it again is other
/// instances than the ones it was made from: none keeps a UniqueId the store
/// holds. In another store the instances keep theirs.
#[test]
fn a_model_imported_into_its_own_store_keeps_no_unique_id_of_it() {
    let mut properties = Map::new();
    properties.insert("Size".to_string(), vector3_json(4.0, 5.0, 6.0));
    properties.insert(
        "UniqueId".to_string(),
        json!({ "_type": "UniqueId", "value": format!("{:032x}", 9) }),
    );
    let (project_root, settings_path) =
        write_mesh_export_fixture("model-own-store", None, properties);
    let model = project_root.join("model.rbxm");
    bytecode_export_model(BytecodeExportModelArgs {
        input: BytecodeFileArgs::settings_file(settings_path.clone()),
        service: "Workspace".to_string(),
        selector: BytecodeInstanceSelectorArgs::by_settings_id(Some("model".to_string())),
        output: model.clone(),
        format: Some("rbxm".to_string()),
        pretty: false,
    })
    .unwrap();
    let unique_ids = |document: &SettingsBytecode| {
        document
            .instances
            .iter()
            .map(|instance| instance.properties.contains_key("UniqueId"))
            .collect::<Vec<_>>()
    };
    let dom = crate::rbx::model::read_model_to_import(&model).unwrap();
    let import = |document: &mut SettingsBytecode| {
        let place = (Some(settings_path.as_path()), "Workspace");
        let held = ahash::AHashSet::new();
        crate::rbx::model::import_rbx_dom_into_document(document, place, &dom, Some(0), held)
            .unwrap();
    };
    let mut own = SettingsBytecode::read_file(&settings_path).unwrap();
    import(&mut own);
    assert_eq!(unique_ids(&own), [false, false, true, false, false]);
    let mut other = settings_document(vec![settings_instance(
        "root",
        "Workspace",
        "Workspace",
        None,
    )]);
    import(&mut other);
    assert_eq!(unique_ids(&other), [false, false, true]);
    let _ = fs::remove_dir_all(project_root);
}

#[test]
fn prepared_dom_leaves_preserve_values_order_references_and_unique_ids() {
    use rbx_dom_weak::types::{Ref, UniqueId};
    let root_id = Ref::new();
    let first = Ref::new();
    let second = Ref::new();
    let unique = UniqueId::now().unwrap();
    let mut dom = RbxWeakDom::new(
        RbxInstanceBuilder::new("Folder")
            .with_referent(root_id)
            .with_property("UniqueId", unique),
    );
    for (id, target) in [(first, second), (second, first)] {
        let prepared = RbxInstanceBuilder::new("ObjectValue")
            .with_referent(id)
            .with_name("Duplicate")
            .with_property("Value", target)
            .with_property("UniqueId", unique)
            .with_property("Archivable", true)
            .with_property("Archivable", false)
            .build_leaf(0);
        dom.insert_leaf(root_id, prepared);
    }
    assert_eq!(dom.root().children(), &[first, second]);
    let ids = [root_id, first, second].map(|id| dom.get_unique_id(id).unwrap());
    assert_eq!(ids[0], unique);
    assert_ne!(ids[0], ids[1]);
    assert_ne!(ids[1], ids[2]);
    for (id, target) in [(first, second), (second, first)] {
        let node = dom.get_by_ref(id).unwrap();
        assert_eq!(node.parent(), root_id);
        assert_eq!(node.properties[&"Value".into()], RbxVariant::Ref(target));
        assert_eq!(
            node.properties[&"Archivable".into()],
            RbxVariant::Bool(false)
        );
    }
}

#[test]
fn renamed_service_root_properties_do_not_come_from_a_namesake_folder() {
    let mut dom = support::renamed_service_place();
    let service_names = HashSet::from(["Workspace".to_string(), "ServerStorage".to_string()]);
    let database = rbx_reflection_database::get().unwrap();
    let values = rbx_dom_service_root_property_values(&dom, &service_names, database);
    assert_eq!(values["ServerStorage"]["SourceAssetId"], json!(42));
    assert_eq!(values.len(), 2);
    let service = dom
        .descendants()
        .find(|node| node.class == "ServerStorage")
        .unwrap()
        .referent();
    dom.destroy(service);
    let values = rbx_dom_service_root_property_values(&dom, &service_names, database);
    assert!(
        !values.contains_key("ServerStorage"),
        "a namesake cannot supply an absent service's fields"
    );
}

fn assert_mesh_exports(project_root: &Path, settings_path: &Path, expected: (f32, f32, f32)) {
    for format in ["rbxmx", "rbxm"] {
        let output_path = project_root.join(format!("mesh-model.{format}"));
        bytecode_export_model(BytecodeExportModelArgs {
            input: BytecodeFileArgs::settings_file(settings_path.to_path_buf()),
            service: "Workspace".to_string(),
            selector: BytecodeInstanceSelectorArgs::by_settings_id(Some("model".to_string())),
            output: output_path.clone(),
            format: Some(format.to_string()),
            pretty: false,
        })
        .unwrap();
        let dom = read_exported_rbx_dom(&output_path, format);
        assert_exported_mesh_initial_size_without_mesh_size(
            &dom, expected.0, expected.1, expected.2,
        );
    }
    for format in ["rbxlx", "rbxl"] {
        let output_path = project_root.join(format!("mesh-place.{format}"));
        bytecode_export_place(BytecodeExportPlaceArgs {
            project: ProjectSourceArgs {
                project_root: project_root.to_path_buf(),
                src_root: PathBuf::from("src"),
            },
            services: vec!["Workspace".to_string()],
            output: output_path.clone(),
            format: Some(format.to_string()),
            base: None,
            pretty: false,
        })
        .unwrap();
        let dom = read_exported_rbx_dom(&output_path, format);
        assert_exported_mesh_initial_size_without_mesh_size(
            &dom, expected.0, expected.1, expected.2,
        );
    }
}

fn single_mesh_document(class_name: &str, properties: Map<String, Value>) -> SettingsBytecode {
    let mut mesh = settings_instance("mesh", class_name, class_name, Some(0));
    mesh.properties = properties;
    settings_document(vec![
        settings_instance("root", "Workspace", "Workspace", None),
        mesh,
    ])
}

fn vector3_json(x: f32, y: f32, z: f32) -> Value {
    json!({ "_type": "Vector3", "x": x, "y": y, "z": z })
}

fn write_mesh_export_fixture(
    tag: &str,
    model_scale: Option<f64>,
    mesh_properties: Map<String, Value>,
) -> (PathBuf, PathBuf) {
    let project_root = support::project_dir(tag);
    let service_dir = project_root.join("src").join("Workspace");
    fs::create_dir_all(&service_dir).unwrap();
    let settings_path = service_settings_path(&service_dir);
    let mut model_properties = Map::new();
    if let Some(scale) = model_scale {
        model_properties.insert("Scale".to_string(), json!(scale));
    }
    settings_document(vec![
        settings_instance("root", "Workspace", "Workspace", None),
        SettingsBytecodeInstance {
            settings_id: "model".to_string(),
            name: "Model".to_string(),
            class_name: "Model".to_string(),
            parent_index: Some(0),
            properties: model_properties,
            attributes: Map::new(),
        },
        SettingsBytecodeInstance {
            settings_id: "mesh".to_string(),
            name: "Mesh".to_string(),
            class_name: "MeshPart".to_string(),
            parent_index: Some(1),
            properties: mesh_properties,
            attributes: Map::new(),
        },
    ])
    .write_file(&settings_path)
    .unwrap();
    (project_root, settings_path)
}

fn read_exported_rbx_dom(output_path: &Path, format: &str) -> RbxWeakDom {
    let file = File::open(output_path).unwrap();
    let reader = BufReader::new(file);
    match format {
        "rbxm" | "rbxl" => rbx_binary::from_reader(reader).unwrap(),
        "rbxmx" | "rbxlx" => rbx_xml::from_reader_default(reader).unwrap(),
        other => panic!("unsupported test format {other}"),
    }
}

fn exported_mesh_instance(dom: &RbxWeakDom) -> &rbx_dom_weak::Instance {
    let mut refs = Vec::new();
    for root_ref in rbx_model_top_level_refs(dom) {
        collect_rbx_subtree_preorder(dom, root_ref, &mut refs);
    }
    refs.iter()
        .filter_map(|referent| dom.get_by_ref(*referent))
        .find(|instance| instance.class.as_str() == "MeshPart")
        .expect("exported MeshPart should exist")
}

fn assert_exported_mesh_initial_size_without_mesh_size(
    dom: &RbxWeakDom,
    expected_x: f32,
    expected_y: f32,
    expected_z: f32,
) {
    let mesh = exported_mesh_instance(dom);
    let initial_size = mesh
        .properties
        .iter()
        .find_map(|(name, value)| (name.as_str() == MESH_INITIAL_SIZE_PROPERTY).then_some(value))
        .expect("exported MeshPart should include InitialSize");
    match initial_size {
        RbxVariant::Vector3(value) => {
            assert_rbx_vector3_close(*value, expected_x, expected_y, expected_z)
        }
        other => panic!("InitialSize should be Vector3, got {:?}", other.ty()),
    }
    assert!(
        mesh.properties
            .iter()
            .all(|(name, _)| name.as_str() != MESH_SIZE_TRANSPORT_PROPERTY),
        "exported MeshPart should not serialize MeshSize"
    );
}

/// A store may leave out that the text of a script is in a file.
#[test]
fn vc_merge_takes_a_script_without_its_marker_as_one_with_it() {
    let marker = json!(crate::settings::EXTERNAL_SOURCE_MARKER);
    let held = |marked: bool, on: bool| {
        let values = [("Enabled", json!(on)), ("Source", marker.clone())];
        let values = &values[..1 + usize::from(marked)];
        settings_document(vec![
            vc_test_instance("root", "S", "Folder", None, &[]),
            vc_test_instance("main", "Main", "Script", Some(0), values),
        ])
    };
    for marked in [
        [true, false, true],
        [false, true, true],
        [true, true, false],
    ] {
        let [base, ours, theirs] = marked;
        let sides = (held(base, true), held(ours, false), held(theirs, true));
        let (merged, conflicts) = merge_settings_documents(&sides.0, &sides.1, &sides.2, None);
        assert!(conflicts.is_empty(), "{marked:?}");
        let script = &merged.instances[1].properties;
        assert_eq!(script.get("Source"), Some(&marker), "{marked:?}");
        assert_eq!(script.get("Enabled"), Some(&json!(false)), "{marked:?}");
    }
}
