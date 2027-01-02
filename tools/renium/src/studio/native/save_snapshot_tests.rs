use super::*;
use crate::rbx::model::{
    PATH_SIBLING_VISITS, rbx_dom_instance_path_parts, rbx_dom_path_import_refs,
};
use rbx_dom_weak::{
    InstanceBuilder as Builder,
    types::{ContentId, SharedString, UniqueId},
};

fn add(dom: &mut RbxWeakDom, parent: RbxRef, class: &str, name: &str) -> RbxRef {
    dom.insert(parent, Builder::new(class).with_name(name))
}

fn encode(dom: &RbxWeakDom, roots: &[RbxRef]) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    rbx_binary::to_writer(&mut bytes, dom, roots)?;
    Ok(bytes)
}

fn fixture() -> Result<(Vec<u8>, EditorBinaryExport)> {
    let mut dom = RbxWeakDom::new(Builder::new("DataModel"));
    let root = dom.root_ref();
    let workspace = add(&mut dom, root, "Workspace", "Workspace");
    let storage = add(&mut dom, root, "ReplicatedStorage", "ReplicatedStorage");
    let lighting = add(&mut dom, root, "Lighting", "Lighting");
    let mut parts = Vec::new();
    for value in [0.25_f32, 0.75] {
        let folder = add(&mut dom, workspace, "Folder", "same");
        let builder = Builder::new("Part")
            .with_property("Transparency", value)
            .with_property("Anchored", false)
            .with_property("UniqueId", UniqueId::new(parts.len() as u32, 0, 0))
            .with_property("Reflectance", if value > 0.5 { -0.0_f32 } else { 0.0 });
        parts.push(dom.insert(folder, builder));
    }
    let camera = add(&mut dom, workspace, "Camera", "camera");
    let target = dom.insert(
        storage,
        Builder::new("MeshPart")
            .with_property("MeshId", ContentId::from("rbxassetid://1"))
            .with_property("PhysicalConfigData", SharedString::new(vec![1, 2, 3])),
    );
    for (parent, class, value) in [
        (workspace, "ObjectValue", RbxVariant::Ref(target)),
        (storage, "ObjectValue", parts[0].into()),
        (lighting, "BoolValue", true.into()),
    ] {
        dom.insert(parent, Builder::new(class).with_property("Value", value));
    }
    let properties = &mut dom.get_by_ref_mut(workspace).unwrap().properties;
    properties.insert("CurrentCamera".into(), camera.into());
    properties.insert("Gravity".into(), 196.2_f32.into());
    let legacy = rbx_dom_weak::types::Enum::from_u32(1);
    properties.insert("ModelStreamingBehavior".into(), legacy.into());
    let base = encode(&dom, dom.root().children())?;
    let target_properties = &mut dom.get_by_ref_mut(target).unwrap().properties;
    target_properties.remove(&"PhysicalConfigData".into());
    let mut groups = Vec::new();
    let mut roots = Vec::new();
    for (referent, service) in [(workspace, "Workspace"), (storage, "ReplicatedStorage")] {
        let count = dom.descendants_of(referent).count();
        let children = dom.get_by_ref(referent).unwrap().children().to_vec();
        let marker = dom.get_by_ref_mut(referent).unwrap();
        marker.class = "Folder".into();
        marker.properties.clear();
        for child in &children {
            dom.transfer_within(*child, root);
        }
        roots.push(referent);
        roots.extend(&children);
        roots.push(add(&mut dom, root, "Folder", "carrier:1"));
        groups.push(serde_json::from_value(json!({
            "service": service, "targetPath": [service], "count": children.len(),
            "instanceCount": count, "classNames": [], "identityCarrierClass": "Folder",
            "identityCarrierPrefix": "carrier:", "identityCarrierCount": 1,
            "identityCarrierSlots": (0..16).map(|i| format!("slot{i}")).collect::<Vec<_>>(),
            "rootProperties": if service == "Workspace" { json!({"Gravity": 99}) } else { json!({}) }
        }))?);
    }
    Ok((
        base,
        EditorBinaryExport {
            #[cfg(not(target_os = "macos"))]
            attribute_guard: None,
            bytes: encode(&dom, &roots)?,
            groups,
            native_capture: false,
            serialization_batches: Vec::new(),
            export_id: None,
            property_schema_by_class: Default::default(),
            enum_value_names_by_type: Default::default(),
        },
    ))
}

fn check_indexes(dom: &RbxWeakDom) -> Result<()> {
    let mut wide = RbxWeakDom::new(Builder::new("DataModel"));
    let parent = wide.root_ref();
    for _ in 0..64 {
        add(&mut wide, parent, "Folder", "same");
    }
    for dom in [dom, &wide] {
        PATH_SIBLING_VISITS.set(0);
        let actual = rbx_dom_path_export_refs(dom);
        assert!(PATH_SIBLING_VISITS.get() <= dom.descendants().count());
        let mut expected = BytecodeModelExportRefs::default();
        for instance in dom.descendants().skip(1) {
            let referent = instance.referent();
            let (segments, ordinals) = rbx_dom_instance_path_parts(dom, referent);
            insert_unique_rbx_path(
                &mut expected.by_path_segments_key,
                instance_path_key(&segments),
                referent,
            );
            expected
                .by_path_key
                .insert(instance_path_parts_key(&segments, &ordinals), referent);
        }
        assert_eq!(actual.by_path_key, expected.by_path_key);
        assert_eq!(actual.by_path_segments_key, expected.by_path_segments_key);
    }
    let database = rbx_reflection_database::get()?;
    let refs = rbx_dom_path_import_refs(dom, true);
    let mut expected = HashMap::new();
    for root in dom.root().children() {
        let instance = dom.get_by_ref(*root).unwrap();
        let mut values = Map::new();
        for (name, value) in &instance.properties {
            if matches!(name.as_str(), "Attributes" | "Tags") {
                continue;
            }
            let descriptor =
                rbx_model_property_descriptor(database, instance.class.as_str(), name.as_str());
            if let Some(value) = rbx_variant_to_settings_json(value, descriptor, database, &refs) {
                values.insert(name.to_string(), value);
            }
        }
        expected.insert(instance.class.to_string(), values);
    }
    let services = expected.keys().cloned().collect();
    assert_eq!(
        rbx_dom_service_root_property_values(dom, &services, database),
        expected
    );
    Ok(())
}

fn corrupt(export: &mut EditorBinaryExport, case: usize) -> Result<()> {
    match case {
        0 => export.groups[0].instance_count += 1,
        1 => export.groups[0].count += 1,
        2 => export.groups[0].identity_carrier_prefix.push('x'),
        3 => export.groups[1] = export.groups[0].clone(),
        4 => export.bytes.truncate(export.bytes.len() / 2),
        5 => export.groups[0].identity_carrier_slots.push("slot0".into()),
        6 => export.groups[0].count = usize::MAX,
        7 => export.groups.clear(),
        8 => export.groups[0].target_path.clear(),
        9 => export.groups[0].instance_count = 0,
        10 => export.groups[0].identity_carrier_class.clear(),
        11 => export.groups[0].identity_carrier_slots.clear(),
        12 => export.groups[0].identity_carrier_count += 1,
        18 => export.groups[0].service.clear(),
        19 => export.groups[0].identity_carrier_slots[0].clear(),
        _ => {
            let mut dom = rbx_binary::from_reader(export.bytes.as_slice())?;
            let marker = dom.root().children()[0];
            let carrier = dom.root().children()[1 + export.groups[0].count];
            match case {
                13 => dom.get_by_ref_mut(marker).unwrap().class = "Model".into(),
                14 => dom.get_by_ref_mut(marker).unwrap().name = "changed".into(),
                15 => {
                    add(&mut dom, marker, "Folder", "child");
                }
                16 => dom.get_by_ref_mut(carrier).unwrap().class = "Model".into(),
                _ => {
                    add(&mut dom, carrier, "Folder", "child");
                }
            }
            export.bytes = encode(&dom, dom.root().children())?;
        }
    }
    Ok(())
}

#[test]
fn saved_snapshot_checks_contract_references_and_order() -> Result<()> {
    let root = crate::tests::support::temp_dir("save-snapshot");
    let file = root.join("base.rbxl");
    let (base, _) = fixture()?;
    fs::write(&file, &base)?;
    let dom = rbx_binary::from_reader(base.as_slice())?;
    check_indexes(&dom)?;
    for case in 0..20 {
        let (_, mut malformed) = fixture()?;
        corrupt(&mut malformed, case)?;
        assert!(
            write_editor_export_snapshot(malformed, None, (&file, Some(&file)), None).is_err(),
            "case {case}"
        );
        assert_eq!(fs::read(&file)?, base, "case {case} changed the original");
    }
    // A place saved after the last sync holds the newer value.
    for (extension, saved_later, expected) in [("rbxl", 0, 2), ("rbxlx", 20, 1)] {
        let file = root.join(format!("saved.{extension}"));
        let (_, export) = fixture()?;
        fs::write(&file, &base)?;
        let state = crate::snapshot::export::sync_workspace_root(&root, "Improved")?;
        let since = std::time::SystemTime::now() - Duration::from_secs(10);
        let saved = since + Duration::from_secs(saved_later);
        (fs::File::options().write(true).open(&file)?).set_modified(saved)?;
        write_editor_export_snapshot(export, None, (&file, Some(&file)), Some(&state))?;
        let saved = RbxPlaceFormat::Binary.read(&file)?;
        assert_eq!(saved.descendants().count(), dom.descendants().count());
        let get = |referent| saved.get_by_ref(referent).unwrap();
        let value =
            |referent, name: &str| &get(referent).properties[&rbx_dom_weak::Ustr::from(name)];
        let roots = saved.root().children();
        let classes: Vec<_> = roots.iter().map(|r| get(*r).class.as_str()).collect();
        assert_eq!(classes, ["Lighting", "Workspace", "ReplicatedStorage"]);
        let lighting = get(roots[0]).children();
        assert_eq!(lighting.len(), 1);
        assert_eq!(value(lighting[0], "Value"), &RbxVariant::Bool(true));
        let children = get(roots[1]).children();
        let names: Vec<_> = children.iter().map(|r| get(*r).name.as_str()).collect();
        assert_eq!(names, ["same", "same", "camera", "ObjectValue"]);
        let part = |index| get(children[index]).children()[0];
        for (index, number) in [0.25_f32, 0.75].into_iter().enumerate() {
            assert_eq!(value(part(index), "Transparency"), &number.into());
            assert_eq!(
                value(part(index), "UniqueId"),
                &UniqueId::new(index as u32, 0, 0).into()
            );
        }
        assert_eq!(value(roots[1], "Gravity"), &RbxVariant::Float32(99.0));
        let behavior = value(roots[1], "ModelStreamingBehavior");
        let expected = rbx_dom_weak::types::Enum::from_u32(expected);
        assert_eq!(behavior, &expected.into());
        assert_eq!(value(roots[1], "CurrentCamera"), &children[2].into());
        let storage = get(roots[2]).children();
        assert_eq!(storage.len(), 2);
        assert_eq!(get(storage[0]).class.as_str(), "MeshPart");
        assert_eq!(
            value(storage[0], "PhysicalConfigData"),
            &SharedString::new(vec![1, 2, 3]).into()
        );
        assert_eq!(value(part(1), "Anchored"), &RbxVariant::Bool(false));
        assert!(
            matches!(value(part(1), "Reflectance"), RbxVariant::Float32(v) if v.to_bits() == (-0.0_f32).to_bits())
        );
        assert_eq!(value(children[3], "Value"), &RbxVariant::Ref(storage[0]));
        assert_eq!(value(storage[1], "Value"), &RbxVariant::Ref(part(0)));
    }
    Ok(())
}

/// Elsewhere a save begins with what only a real Studio answers.
#[cfg(target_os = "linux")]
#[test]
fn a_place_studio_does_not_write_itself_is_saved_from_what_the_plugin_sends() -> Result<()> {
    use crate::cli::{BridgeConnectionArgs, ProjectSourceArgs};
    use crate::studio::bridge::routing_tests::{connect, edit_info, fixture as bridge};
    use tungstenite::{Message, WebSocket, protocol::Role};

    let root = crate::tests::support::temp_dir("save-plugin");
    let args = PushEditorChangesArgs::new(
        ProjectSourceArgs {
            project_root: root.clone(),
            src_root: "src".into(),
        },
        BridgeConnectionArgs::local(0.1),
    );
    for named in [false, true] {
        let (_, export) = fixture()?;
        let bridge = bridge();
        let stream = connect(&bridge, 0, edit_info("saved", 21));
        let groups = (export.groups.iter())
            .map(|group| {
                json!({
                    "service": group.service, "targetPath": group.target_path,
                    "count": group.count, "instanceCount": group.instance_count,
                    "classNames": [], "rootProperties": group.root_properties,
                    "identityCarrierClass": group.identity_carrier_class,
                    "identityCarrierPrefix": group.identity_carrier_prefix,
                    "identityCarrierSlots": group.identity_carrier_slots,
                    "identityCarrierCount": group.identity_carrier_count,
                })
            })
            .collect::<Vec<_>>();
        let studio = thread::spawn(move || {
            let mut socket = WebSocket::from_raw_socket(stream, Role::Client, None);
            let mut asked = Vec::new();
            while let Ok(Message::Text(text)) = socket.read() {
                let request: Value = serde_json::from_str(&text).unwrap();
                let (method, params) = (&request["method"], &request["params"]);
                asked.push(method.as_str().unwrap().to_string());
                let length = export.bytes.len();
                let result = match asked.last().unwrap().as_str() {
                    "beginEditorBinaryExport" => {
                        assert_eq!(params["serviceFilter"], Value::Null);
                        json!({ "groups": groups, "propertySchemaByClass": { "Folder": [["Archivable", 1]] } })
                    }
                    "readEditorBinaryExport" => json!({
                        "start": 1, "nextStart": length + 1, "total": length,
                        "chunk": base64::encode(&export.bytes),
                    }),
                    "finishEditorBinaryExport" => {
                        json!({ "found": params["exportId"].is_string() })
                    }
                    other => panic!("unexpected request {other}"),
                };
                let answer = json!({ "id": request["id"], "ok": true, "result": result });
                let answer = Message::Text(answer.to_string().into());
                socket.send(answer).unwrap();
            }
            asked
        });
        let file = root.join(format!("{named}.rbxl"));
        // This process is no Studio, so none writes the place.
        let count = match named {
            true => write_edit_place_snapshot(&bridge, "saved", &file, None, None)?,
            false => write_live_editor_place_snapshot(&bridge, &args, &file, None)?,
        };
        drop(bridge);
        assert_eq!(
            studio.join().unwrap(),
            ["begin", "read", "finish"].map(|step| format!("{step}EditorBinaryExport"))
        );
        let saved = RbxPlaceFormat::Binary.read(&file)?;
        assert_eq!(saved.descendants().count(), count);
        let roots = saved.root().children().iter();
        let roots = roots.map(|root| saved.get_by_ref(*root).unwrap());
        let roots = roots.map(|root| (root.class.as_str(), root.children().len()));
        assert_eq!(
            roots.collect::<Vec<_>>(),
            [("Workspace", 4), ("ReplicatedStorage", 2)]
        );
        let services = HashSet::from(["Workspace".to_string()]);
        let database = rbx_reflection_database::get()?;
        let own = read_place_service_root_property_values(&file, &services, database)?;
        assert_eq!(own.keys().collect::<Vec<_>>(), ["Workspace"]);
        assert_eq!(own["Workspace"]["Gravity"], 99.0);
    }
    Ok(())
}

/// The values of a service itself come from the file that Studio writes of it.
#[cfg(target_os = "linux")]
#[test]
fn what_a_service_itself_has_is_read_from_studios_own_file() -> Result<()> {
    use crate::studio::bridge::routing_tests::{connect, edit_info, fixture as bridge};

    if !crate::tests::support::runs_in_its_own_process(
        "studio::native::editor::save_snapshot_tests::what_a_service_itself_has_is_read_from_studios_own_file",
    ) {
        return Ok(());
    }
    let folder = crate::tests::support::temp_dir("service-root");
    let _helper =
        serializer::stand_in(
            std::process::id(),
            &folder,
            fixture()?.0,
            |name, _, _| match name {
                "studio_window_title" => json!("Place - Roblox Studio"),
                "write_snapshot" => json!({
                    "instance_count": 3, "output_size": 7, "trace_ms": 0.0, "discover_ms": 0.0,
                    "helper_ms": 0.0, "invoke_ms": 0.0, "validate_ms": 0.0, "context_ms": 0.0,
                    "collect_ms": 0.0, "serialize_ms": 0.0, "write_ms": 0.0, "elapsed_ms": 0.0,
                }),
                _ => Value::Null,
            },
        );
    let bridge = bridge();
    let _studio = connect(&bridge, 0, edit_info("edit", 21));
    let database = rbx_reflection_database::get()?;
    let own = read_live_service_root_property_values(&bridge, "Workspace", database)?;
    assert_eq!(own["Gravity"], json!(196.2_f32));
    let none = read_live_service_root_property_values(&bridge, "Players", database).unwrap_err();
    assert_eq!(
        none.to_string(),
        "Native snapshot omitted Players root properties"
    );
    let left = |folder: &Path| fs::read_dir(folder).map_or(0, |files| files.count());
    assert_eq!(left(&folder), 0);
    assert_eq!(left(&std::env::temp_dir().join("renium-native")), 0);
    Ok(())
}

#[test]
fn a_place_saved_without_the_native_part_keeps_its_unique_ids() -> Result<()> {
    let root = crate::tests::support::temp_dir("save-unique-ids");
    let _cleanup = OnDrop::new(|| {
        let _ = fs::remove_dir_all(&root);
    });
    let file = root.join("saved.rbxl");
    let (base, mut export) = fixture()?;
    let unique_id = rbx_dom_weak::Ustr::from("UniqueId");
    // The place has one for the service itself.
    let mut base = rbx_binary::from_reader(base.as_slice())?;
    let workspace = (base.root().children().iter().copied())
        .find(|child| base.get_by_ref(*child).unwrap().class == "Workspace")
        .unwrap();
    let id = format!("{:032x}", 9).parse::<rbx_dom_weak::types::UniqueId>()?;
    (base.get_by_ref_mut(workspace).unwrap().properties).insert(unique_id, id.into());
    fs::write(&file, encode(&base, base.root().children())?)?;
    let mut bare = rbx_binary::from_reader(export.bytes.as_slice())?;
    for referent in (bare.descendants().map(|instance| instance.referent())).collect::<Vec<_>>() {
        let instance = bare.get_by_ref_mut(referent).unwrap();
        instance.properties.remove(&unique_id);
    }
    let (top, mut roots) = (bare.root_ref(), bare.root().children().to_vec());
    let synced = [("Door", 1), ("Twin", 2), ("Twin", 3)];
    for (name, _) in synced {
        export.groups[0].count += 1;
        export.groups[0].instance_count += 1;
        let place = export.groups[0].count;
        roots.insert(place, add(&mut bare, top, "Part", name));
    }
    export.bytes = encode(&bare, &roots)?;
    let state = crate::snapshot::export::sync_workspace_root(&root, "Improved")?;
    write_editor_export_snapshot(export, None, (&file, Some(&file)), Some(&state))?;
    let saved = RbxPlaceFormat::Binary.read(&file)?;
    let named = |name: &str| synced.iter().any(|(synced, _)| *synced == name);
    let parts = saved.descendants().filter(|part| named(&part.name));
    let ids = parts.map(|part| match part.properties.get(&unique_id) {
        Some(RbxVariant::UniqueId(id)) => (part.name.clone(), id.to_string()),
        _ => (part.name.clone(), String::new()),
    });
    let expected = synced.map(|(name, id)| (name.to_string(), format!("{id:032x}")));
    assert_eq!(ids.collect::<Vec<_>>(), expected);
    Ok(())
}

#[test]
fn validate_native_snapshot_rejects_corrupt_prop_chunk() -> Result<()> {
    use crate::studio::native::snapshot::{NativeSnapshotRoots, validate_native_snapshot};
    let root = crate::tests::support::temp_dir("save-snapshot-prop");
    let (base, _) = fixture()?;
    let prop_pos = base
        .windows(4)
        .position(|window| window == b"PROP")
        .context("fixture must contain a PROP chunk")?;
    let comp_len = u32::from_le_bytes(base[prop_pos + 4..prop_pos + 8].try_into()?) as usize;
    let payload_start = prop_pos + 16;
    let roots = NativeSnapshotRoots {
        exact_service: None,
        containing_service: None,
    };

    let mut wrong_len = base.clone();
    let declared = u32::from_le_bytes(wrong_len[prop_pos + 8..prop_pos + 12].try_into()?);
    wrong_len[prop_pos + 8..prop_pos + 12].copy_from_slice(&(declared + 17).to_le_bytes());
    let wrong_len_path = root.join("wrong-len.rbxl");
    fs::write(&wrong_len_path, &wrong_len)?;
    assert!(
        validate_native_snapshot(&wrong_len_path, roots).is_err(),
        "mismatched PROP declared length must fail validation"
    );

    if comp_len > 0 {
        let mut corrupt = base.clone();
        corrupt[payload_start] ^= 0xff;
        corrupt[payload_start + comp_len - 1] ^= 0xff;
        let corrupt_path = root.join("corrupt-prop.rbxl");
        fs::write(&corrupt_path, &corrupt)?;
        assert!(
            validate_native_snapshot(&corrupt_path, roots).is_err(),
            "corrupt compressed PROP payload must fail validation"
        );
    }

    let mut invalid_type_payload = Vec::new();
    invalid_type_payload.extend_from_slice(&999_u32.to_le_bytes());
    invalid_type_payload.extend_from_slice(&4_u32.to_le_bytes());
    invalid_type_payload.extend_from_slice(b"Name");
    invalid_type_payload.push(0x01);
    let mut bad_prop_chunk = Vec::new();
    bad_prop_chunk.extend_from_slice(b"PROP");
    bad_prop_chunk.extend_from_slice(&0_u32.to_le_bytes());
    bad_prop_chunk.extend_from_slice(&(invalid_type_payload.len() as u32).to_le_bytes());
    bad_prop_chunk.extend_from_slice(&0_u32.to_le_bytes());
    bad_prop_chunk.extend_from_slice(&invalid_type_payload);
    let end_pos = base
        .windows(4)
        .rposition(|window| window == b"END\0")
        .context("fixture must contain an END chunk")?;
    let mut bad_type = Vec::with_capacity(base.len() + bad_prop_chunk.len());
    bad_type.extend_from_slice(&base[..end_pos]);
    bad_type.extend_from_slice(&bad_prop_chunk);
    bad_type.extend_from_slice(&base[end_pos..]);
    let bad_type_path = root.join("bad-prop-type.rbxl");
    fs::write(&bad_type_path, &bad_type)?;
    let err = validate_native_snapshot(&bad_type_path, roots)
        .err()
        .context("PROP chunk with unknown type id must fail validation")?;
    assert!(
        format!("{err:#}").contains("invalid type ID") || format!("{err:#}").contains("999"),
        "unexpected error for unknown PROP type id: {err:#}"
    );
    Ok(())
}
