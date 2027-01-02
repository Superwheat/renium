use super::*;
use crate::cli::{BridgeConnectionArgs, ProjectSourceArgs};
use crate::editor::types::EditorInstanceChange;
use crate::rbx::model::build_rbx_place_with_documents;
use crate::settings::bytecode::blocks::sim::{FORMATS, Format};
use crate::studio::bridge::routing_tests::{connect, edit_info, fixture};
use tungstenite::{Message, WebSocket, protocol::Role};

#[test]
fn additive_existence_errors_do_not_take_the_ordinary_route() {
    for failed in [false, true] {
        let args = PushEditorChangesArgs::new(
            ProjectSourceArgs {
                project_root: ".".into(),
                src_root: "src".into(),
            },
            BridgeConnectionArgs::local(0.1),
        );
        let changes = EditorChangeSet {
            instance_changes: vec![EditorInstanceChange {
                service: "Workspace".into(),
                mode: "upsertInstances".into(),
                allow_deletes: false,
                instances: vec![crate::editor::types::EditorInstanceDescriptor {
                    settings_id: "new".into(),
                    class_name: "Folder".into(),
                    path_segments: vec!["Workspace".into(), "New".into()],
                    path_ordinals: vec![1, 1],
                    ..Default::default()
                }],
                preserve_instances: vec![],
            }],
            ..Default::default()
        };
        let bridge = fixture();
        let stream = connect(&bridge, 0, edit_info("additive-error", 21));
        let peer = std::thread::spawn(move || {
            let mut socket = WebSocket::from_raw_socket(stream, Role::Client, None);
            let Message::Text(text) = socket.read().unwrap() else {
                panic!("missing request")
            };
            let request: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(request["method"], "getEditorServiceChangeGenerations");
            socket.send(Message::Text(json!({"id":request["id"],"ok":!failed,"error":"existence timed out","result":{"generations":{"Workspace":7}}}).to_string().into())).unwrap();
        });
        let result =
            select_editor_binary_import(&args, &changes, Some(&missing_of(&changes)), &bridge);
        assert!(result.err().unwrap().to_string().contains("retry the sync"));
        drop(bridge);
        peer.join().unwrap();
    }
}

/// As if Studio had none of the instances a push sends.
fn missing_of(changes: &EditorChangeSet) -> MissingPlaces {
    (changes.instance_changes.iter())
        .filter(|change| change.mode == "upsertInstances")
        .flat_map(|change| &change.instances)
        .map(|row| (row.path_segments.clone(), row.path_ordinals.clone()))
        .collect()
}

/// The new roots of these names and ids below `path`.
fn new_roots(path: &[&str], ordinals: &[usize], roots: &[(&str, &str)]) -> NewRoots {
    let mut names = BTreeMap::<_, Vec<_>>::new();
    for (name, id) in roots {
        let ids = names.entry((*name).to_string()).or_default();
        ids.push((*id).to_string());
    }
    NewRoots {
        service: path[0].into(),
        path_segments: path.iter().map(ToString::to_string).collect(),
        path_ordinals: ordinals.to_vec(),
        settings_id: None,
        roots: names,
        behind: BTreeMap::new(),
    }
}

fn preflight_peer(
    bridge: &BridgeServer,
    service: &'static str,
    package: bool,
) -> Result<std::thread::JoinHandle<()>> {
    let stream = connect(bridge, 0, edit_info("builder-fixture", 21));
    // Marker, retained package and its identity carrier, in export order.
    let dom = RbxWeakDom::new(
        RbxInstanceBuilder::new("DataModel").with_children([
            RbxInstanceBuilder::new("Folder").with_name("Marker"),
            RbxInstanceBuilder::new("Folder")
                .with_name("Linked")
                .with_child(RbxInstanceBuilder::new("PackageLink")),
            RbxInstanceBuilder::new("Folder").with_name("Identity1"),
        ]),
    );
    let mut bytes = Vec::new();
    rbx_binary::to_writer(&mut bytes, &dom, dom.root().children())?;
    Ok(std::thread::spawn(move || {
        let mut socket = WebSocket::from_raw_socket(stream, Role::Client, None);
        while let Ok(Message::Text(text)) = socket.read() {
            let req: Value = serde_json::from_str(&text).unwrap();
            let result = match req["method"].as_str().unwrap() {
                "getEditorServiceChangeGenerations" => {
                    let services = req["params"]["services"].as_array().unwrap();
                    let generations = services
                        .iter()
                        .map(|name| (name.as_str().unwrap().to_string(), json!(0)))
                        .collect::<Map<_, _>>();
                    let packages = services
                        .iter()
                        .map(|name| {
                            (
                                name.as_str().unwrap().to_string(),
                                json!(package && name == service),
                            )
                        })
                        .collect::<Map<_, _>>();
                    json!({"generations":generations,"hasPackageLinks":packages,"absentRoots":[["Clouds","Terrain"]]})
                }
                "beginEditorBinaryExport" => {
                    json!({"groups":[{"service":service,"targetPath":[service],"count":1,"instanceCount":3,"classNames":["Folder","PackageLink"],"identityCarrierClass":"Folder","identityCarrierPrefix":"Identity","identityCarrierSlots":["A","B"],"identityCarrierCount":1}],"propertySchemaByClass":{"Folder":[["Archivable",1]]}})
                }
                "readEditorBinaryExport" => {
                    json!({"start":1,"nextStart":bytes.len()+1,"total":bytes.len(),"chunk":base64::encode(&bytes)})
                }
                "finishEditorBinaryExport" => json!({"found":true}),
                other => panic!("unexpected preflight request {other}"),
            };
            socket
                .send(Message::Text(
                    json!({"id":req["id"], "ok":true, "result":result})
                        .to_string()
                        .into(),
                ))
                .unwrap();
        }
    }))
}

#[test]
fn package_preflight_scopes_and_validates_snapshot_services() -> Result<()> {
    const SERVICE: &str = "ReplicatedStorage";
    const REFERENCE: &str = "ServerStorage";
    const UNRELATED: &str = "ReplicatedFirst";
    for case in [
        "single",
        "mixed",
        "reference",
        "full",
        "unknown",
        "extra",
        "missing",
        "duplicate",
        "count",
    ] {
        let services = if matches!(case, "mixed" | "reference" | "missing") {
            vec![SERVICE.to_string(), REFERENCE.to_string()]
        } else {
            vec![SERVICE.to_string()]
        };
        let required =
            matches!(case, "reference" | "missing").then(|| HashSet::from([REFERENCE.to_string()]));
        let expected_filter = match case {
            "full" | "unknown" => Value::Null,
            "reference" | "missing" => json!([SERVICE, REFERENCE]),
            _ => json!([SERVICE]),
        };
        let returned = match case {
            "full" | "unknown" => vec![SERVICE, REFERENCE, UNRELATED],
            "reference" | "extra" => vec![SERVICE, REFERENCE],
            "duplicate" => vec![SERVICE, SERVICE],
            _ => vec![SERVICE],
        };
        let mut dom = RbxWeakDom::new(RbxInstanceBuilder::new("DataModel"));
        let mut groups = Vec::new();
        for service in &returned {
            for root in [
                RbxInstanceBuilder::new("Folder"),
                RbxInstanceBuilder::new("Folder")
                    .with_child(RbxInstanceBuilder::new("PackageLink")),
                RbxInstanceBuilder::new("Folder").with_name("Identity1"),
            ] {
                dom.insert(dom.root_ref(), root);
            }
            groups.push(json!({
                "service":service,"targetPath":[service],"count":1,
                "classNames":["Folder","PackageLink"],
                "instanceCount":if case == "count" { 2 } else { 3 },
                "identityCarrierClass":"Folder","identityCarrierPrefix":"Identity",
                "identityCarrierSlots":["A","B"],"identityCarrierCount":1
            }));
        }
        let mut bytes = Vec::new();
        rbx_binary::to_writer(&mut bytes, &dom, dom.root().children())?;
        let bridge = fixture();
        let stream = connect(&bridge, 0, edit_info("preflight-scope", 21));
        let peer = std::thread::spawn(move || {
            let mut socket = WebSocket::from_raw_socket(stream, Role::Client, None);
            let mut filters = Vec::new();
            let mut reads = 0;
            let mut finishes = 0;
            while let Ok(Message::Text(text)) = socket.read() {
                let req: Value = serde_json::from_str(&text).unwrap();
                let result = match req["method"].as_str().unwrap() {
                    "getEditorServiceChangeGenerations" => {
                        let names = req["params"]["services"].as_array().unwrap();
                        let generations = names
                            .iter()
                            .map(|name| (name.as_str().unwrap().to_string(), json!(7)))
                            .collect::<Map<_, _>>();
                        let states = names
                            .iter()
                            .map(|name| {
                                (name.as_str().unwrap().to_string(), json!(name == SERVICE))
                            })
                            .collect::<Map<_, _>>();
                        json!({"generations":generations,"hasPackageLinks":
                            if case == "unknown" { Value::Null } else { json!(states) }})
                    }
                    "beginEditorBinaryExport" => {
                        filters.push(req["params"]["serviceFilter"].clone());
                        json!({"groups":groups,"propertySchemaByClass":{"Folder":[["Archivable",1]]}})
                    }
                    "readEditorBinaryExport" => {
                        reads += 1;
                        json!({"start":1,"nextStart":bytes.len()+1,"total":bytes.len(),"chunk":base64::encode(&bytes)})
                    }
                    "finishEditorBinaryExport" => {
                        finishes += 1;
                        json!({"found":true})
                    }
                    other => panic!("unexpected preflight request {other}"),
                };
                socket
                    .send(Message::Text(
                        json!({"id":req["id"],"ok":true,"result":result})
                            .to_string()
                            .into(),
                    ))
                    .unwrap();
            }
            (filters, reads, finishes)
        });
        let rejected = matches!(case, "extra" | "missing" | "duplicate");
        match capture_editor_package_preflight_live(
            &bridge,
            &services,
            required.as_ref(),
            case == "full",
            &[],
            PackagePreflightAttempt::default(),
        ) {
            Err(error) => assert!(
                error.to_string().contains(if rejected {
                    "different services than requested"
                } else {
                    assert_eq!(case, "count", "{error:#}");
                    "contains 3 instances; expected 2"
                }),
                "{case}: {error:#}"
            ),
            Ok(live) => {
                assert!(!rejected && case != "count", "{case} must fail closed");
                assert_eq!(
                    live.captured_services,
                    returned.iter().map(|s| s.to_string()).collect()
                );
                assert_eq!(live.generations.len(), services.len());
                assert_eq!(
                    live.dom.as_ref().unwrap().root().children().len(),
                    returned.len()
                );
                assert!(
                    required
                        .as_ref()
                        .is_none_or(|r| r.is_subset(&live.captured_services))
                );
            }
        }
        drop(bridge);
        let (filters, reads, finishes) = peer.join().unwrap();
        let captures = if case == "count" { 3 } else { 1 };
        assert_eq!(filters, vec![expected_filter; captures], "{case}");
        assert_eq!(finishes, captures, "{case}: export cleanup");
        assert_eq!(reads, if rejected { 0 } else { captures }, "{case}");
    }
    Ok(())
}

#[test]
fn what_the_file_of_a_package_leaves_out_is_read_from_its_instance_in_studio() -> Result<()> {
    use crate::roblox::schema::{PropertySchemaEntry, TYPE_ID_NUMBER};

    let named = |class: &str, name: &str| RbxInstanceBuilder::new(class).with_name(name);
    let kit = named("Folder", "Kit").with_child(named("Part", "Door"));
    let live = RbxWeakDom::new(named("DataModel", "Game").with_children([
        named("Workspace", "Workspace").with_child(named("Part", "Other")),
        named("ReplicatedStorage", "ReplicatedStorage").with_child(kit),
    ]));
    let door = (live.descendants())
        .find(|instance| instance.name == "Door")
        .unwrap()
        .referent();
    let group = |service: &str, count: usize| {
        serde_json::from_value(json!({
            "service": service, "targetPath": [service], "count": 1,
            "instanceCount": count, "classNames": ["Folder", "Part"],
        }))
    };
    let mut export = EditorBinaryExport {
        #[cfg(not(target_os = "macos"))]
        attribute_guard: None,
        bytes: Vec::new(),
        groups: vec![group("Workspace", 2)?, group("ReplicatedStorage", 3)?],
        native_capture: false,
        serialization_batches: Vec::new(),
        export_id: Some("preflight".into()),
        property_schema_by_class: Default::default(),
        enum_value_names_by_type: Default::default(),
    };
    let schema = PropertySchemaMap::from([(
        "Part".to_string(),
        vec![PropertySchemaEntry {
            name: "Transparency".into(),
            type_id: TYPE_ID_NUMBER,
            enum_type: None,
        }],
    )]);
    let bridge = fixture();
    let stream = connect(&bridge, 0, edit_info("package-values", 21));
    let studio = std::thread::spawn(move || {
        let mut socket = WebSocket::from_raw_socket(stream, Role::Client, None);
        let mut asked = Vec::new();
        while let Ok(Message::Text(text)) = socket.read() {
            let request: Value = serde_json::from_str(&text).unwrap();
            let params = &request["params"];
            asked.push((
                params["service"].clone(),
                params["overlayPropertiesByClass"].clone(),
            ));
            let text = json!({
                "format": crate::rbx::decode::NATIVE_OVERLAY_PROTOCOL_VERSION,
                "codecVersion": "compact-v5-schema-9", "total": 3, "strings": [],
                "items": [[0, [[2, false]]], [1, [[3, false, 1, [0.5]]]]],
            })
            .to_string();
            let result = json!({
                "start": 1, "nextStart": text.len() + 1, "total": text.len(), "chunk": text,
            });
            let answer = json!({ "id": request["id"], "ok": true, "result": result });
            let answer = Message::Text(answer.to_string().into());
            socket.send(answer).unwrap();
        }
        asked
    });
    let packages = HashSet::from(["ReplicatedStorage".to_string()]);
    let read = |export: &EditorBinaryExport| {
        fetch_package_preflight_overlay_properties(&bridge, export, &live, &schema, &packages)
    };
    let value = Map::from_iter([("Transparency".to_string(), json!(0.5))]);
    assert_eq!(read(&export)?, HashMap::from([(door, value)]));
    export.groups[1].instance_count = 4;
    let error = read(&export).unwrap_err().to_string();
    assert!(
        error.contains("contains 3 instances; expected 4"),
        "{error}"
    );
    drop(bridge);
    let names = json!({ "Part": ["Transparency"] });
    assert_eq!(
        studio.join().unwrap(),
        [(json!("ReplicatedStorage"), names)]
    );
    Ok(())
}

#[test]
fn import_builder_preserves_reader_routes_packages_and_additive_identity() -> Result<()> {
    let root = crate::tests::support::temp_dir("import-builder-route");
    let _cleanup = crate::system::files::OnDrop::new(|| {
        let _ = std::fs::remove_dir_all(&root);
    });
    let mut args = PushEditorChangesArgs::new(
        ProjectSourceArgs {
            project_root: root.clone(),
            src_root: "src".into(),
        },
        BridgeConnectionArgs::local(0.1),
    );
    for service in ["Workspace", "ReplicatedStorage"] {
        std::fs::create_dir_all(root.join("src").join(service))?;
    }
    args.disable_service_reader = true;
    let mut document = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: Vec::new(),
    };
    for (id, name, class, parent) in [
        ("root", "Workspace", "Workspace", None),
        ("terrain", "Terrain", "Terrain", Some(0)),
        ("nested", "Clouds", "Clouds", Some(1)),
        ("new", "Clouds", "Model", Some(0)),
        ("folder", "Terrain", "Folder", Some(0)),
        ("part", "External", "Part", Some(0)),
        ("twin", "Clouds", "Model", Some(0)),
    ] {
        document.instances.push(SettingsBytecodeInstance::new(
            id.into(),
            name.into(),
            class.into(),
            parent,
        ));
    }
    document.instances[3].properties.insert(
        "PrimaryPart".into(),
        json!({"_type":"Ref", "settingsId":"part"}),
    );
    let mut sparse = document.clone();
    for row in &mut sparse.instances {
        row.properties.clear();
        crate::settings::held::stand_unchanged(&mut row.properties);
    }
    let mut changes = EditorChangeSet {
        instance_changes: vec![EditorInstanceChange {
            service: "Workspace".into(),
            mode: "upsertInstances".into(),
            instances: [6, 3, 4]
                .map(|index| crate::editor::types::EditorInstanceDescriptor {
                    settings_id: document.instances[index].settings_id.clone(),
                    path_segments: vec!["Workspace".into(), document.instances[index].name.clone()],
                    path_ordinals: vec![1, if index == 3 { 1 } else { 2 }],
                    class_name: document.instances[index].class_name.clone(),
                    ..Default::default()
                })
                .into(),
            allow_deletes: false,
            preserve_instances: Vec::new(),
        }],
        ..Default::default()
    };
    for (package, failed, additive) in [
        (false, false, false),
        (false, true, false),
        (true, false, false),
        (true, true, false),
        (false, false, true),
    ] {
        let service = if additive {
            "Workspace"
        } else {
            "ReplicatedStorage"
        };
        document.instances[0].name = service.into();
        document.instances[0].class_name = service.into();
        changes.instance_changes[0].service = service.into();
        changes.instance_changes[0].allow_deletes = !additive;
        let (mode, desired) = if additive {
            ("upsertInstances", &sparse)
        } else {
            ("reconcileService", &document)
        };
        changes.instance_changes[0].mode = mode.into();
        changes
            .native_property_documents
            .insert(service.into(), std::sync::Arc::new(desired.clone()));
        let bridge = fixture();
        let peer = preflight_peer(&bridge, service, package)?;
        let missing = missing_of(&changes);
        let mut selected =
            select_editor_binary_import(&args, &changes, Some(&missing), &bridge)?.unwrap();
        if failed {
            selected.fallback_reason = Some(ServiceReaderFallback::DiscoveryFailed(
                "missing reader".into(),
            ));
        }
        if additive {
            // Reconciliation removes stale Studio identities before upserting files.
            for mode in ["replaceInstances", "deleteInstances"] {
                let mut removed = changes.instance_changes[0].clone();
                removed.mode = mode.into();
                removed.instances.truncate(1);
                removed.instances[0].settings_id = "not-in-store".into();
                changes.instance_changes.insert(0, removed);
            }
            let mut added = new_roots(
                &[service],
                &[1],
                &[("Clouds", "twin"), ("Clouds", "new"), ("Terrain", "folder")],
            );
            added.behind.insert("Terrain".into(), 1);
            assert_eq!(selected.additive_roots, [added]);
            let check_uncertain = |duplicate, whole_service| -> Result<()> {
                let mut uncertain_document = document.clone();
                let mut uncertain = EditorChangeSet {
                    instance_changes: changes.instance_changes.clone(),
                    ..Default::default()
                };
                let id = if duplicate { "twin" } else { "missing" };
                uncertain.instance_changes[2].instances[1].settings_id = id.into();
                if duplicate {
                    // Two new same-named roots really carry the same ID in the store.
                    uncertain_document.instances[3].settings_id = id.into();
                }
                uncertain.native_property_documents.insert(
                    service.into(),
                    std::sync::Arc::new(uncertain_document.clone()),
                );
                let replacement_service = "ReplicatedStorage";
                let mut replacement = document.clone();
                replacement.instances[0].name = replacement_service.into();
                replacement.instances[0].class_name = replacement_service.into();
                let mut inputs = HashMap::from([(
                    service.into(),
                    RbxPlaceDocument::Borrowed(&uncertain_document),
                )]);
                if whole_service {
                    uncertain.instance_changes.push(EditorInstanceChange {
                        service: replacement_service.into(),
                        mode: "reconcileService".into(),
                        allow_deletes: true,
                        instances: vec![],
                        preserve_instances: vec![],
                    });
                    uncertain.native_property_documents.insert(
                        replacement_service.into(),
                        std::sync::Arc::new(replacement.clone()),
                    );
                    inputs.insert(
                        replacement_service.into(),
                        RbxPlaceDocument::Borrowed(&replacement),
                    );
                }
                let selection =
                    select_editor_binary_import(&args, &uncertain, Some(&missing), &bridge)?
                        .unwrap();
                let import = build_editor_binary_import_with_documents(
                    &args, &uncertain, &bridge, selection, inputs,
                )?;
                if whole_service {
                    let import = import
                        .context("uncertain additive roots discarded the whole-service import")?;
                    assert_eq!(import.groups.len(), 1);
                    assert_eq!(import.groups[0].service, replacement_service);
                    assert!(!import.groups[0].additive && !import.bytes.is_empty());
                } else {
                    assert!(
                        import.is_none(),
                        "uncertain identities must take the ordinary route (duplicate={duplicate})"
                    );
                }
                Ok(())
            };
            for (duplicate, whole_service) in
                [(false, false), (true, false), (false, true), (true, true)]
            {
                check_uncertain(duplicate, whole_service)?;
            }
        }
        let import = build_editor_binary_import_with_documents(
            &args,
            &changes,
            &bridge,
            selected,
            HashMap::from([(service.into(), RbxPlaceDocument::Borrowed(&document))]),
        )?
        .context("import missing")?;
        if additive {
            assert!(
                import.kept_rows.is_empty(),
                "additive services have no supplemental reader"
            );
            assert_eq!(import.groups.len(), 1);
            assert_eq!(import.groups[0].target_path, [service]);
            assert_eq!(
                import.groups[0].root_settings_ids,
                ["new", "folder", "twin"]
            );
        }
        match (import.fallback_reason.unwrap(), package, failed) {
            (ServiceReaderFallback::PackageRoots, true, _) => {
                assert_eq!(import.groups[0].package_roots.len(), 1);
                assert_eq!(
                    import.groups[0].package_roots[0].path_segments,
                    [service, "Linked"]
                );
            }
            (ServiceReaderFallback::DiscoveryFailed(message), false, true) => {
                assert_eq!(message, "missing reader")
            }
            (ServiceReaderFallback::Disabled, false, false) if cfg!(not(target_os = "macos")) => {}
            (ServiceReaderFallback::Platform, false, false) if !cfg!(not(target_os = "macos")) => {}
            other => panic!("unexpected route {other:?}"),
        }
        assert!(import.native_replacement.is_none() && !import.bytes.is_empty());
        drop(bridge);
        peer.join().unwrap();
    }
    Ok(())
}

#[test]
fn failed_unread_preparation_stops_before_snapshot_export() -> Result<()> {
    let root = crate::tests::support::temp_dir("failed-import-preparation");
    let _cleanup = crate::system::files::OnDrop::new(|| {
        let _ = std::fs::remove_dir_all(&root);
    });
    let service = "ReplicatedStorage";
    let dir = root.join("src").join(service);
    std::fs::create_dir_all(&dir)?;
    std::fs::write(service_settings_path(&dir), b"invalid store")?;
    let mut row =
        SettingsBytecodeInstance::new("root".into(), service.into(), service.into(), None);
    crate::settings::held::stand_unchanged(&mut row.properties);
    let changes = EditorChangeSet {
        native_property_documents: HashMap::from([(
            service.into(),
            std::sync::Arc::new(SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances: vec![row],
            }),
        )]),
        ..Default::default()
    };
    let args = PushEditorChangesArgs::new(
        ProjectSourceArgs {
            project_root: root.clone(),
            src_root: "src".into(),
        },
        BridgeConnectionArgs::local(0.1),
    );
    let bridge = fixture();
    let stream = connect(&bridge, 0, edit_info("failed-preparation", 21));
    let peer = std::thread::spawn(move || {
        let mut socket = WebSocket::from_raw_socket(stream, Role::Client, None);
        let mut requests = 0;
        while let Ok(Message::Text(text)) = socket.read() {
            let req: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(
                req["method"], "getEditorServiceChangeGenerations",
                "preparation failure must prevent export"
            );
            requests += 1;
            socket
                .send(Message::Text(
                    json!({"id":req["id"],"ok":true,"result":{
                        "generations":{(service):0},"hasPackageLinks":{(service):true}
                    }})
                    .to_string()
                    .into(),
                ))
                .unwrap();
        }
        assert_eq!(requests, 1);
    });
    let result = build_editor_binary_import_with_documents(
        &args,
        &changes,
        &bridge,
        BinaryImportSelection {
            services: HashSet::from([service.into()]),
            additive_roots: Vec::new(),
            fallback_reason: Some(ServiceReaderFallback::Disabled),
            first_generation: None,
            beside: None,
        },
        HashMap::new(),
    );
    drop(bridge);
    peer.join().unwrap();
    assert!(format!("{:#}", result.err().context("invalid store accepted")?).contains("decode"));
    Ok(())
}

/// How the added value of `check_scoped_additive_route` names the added part.
static INSIDE: std::sync::LazyLock<Value> =
    std::sync::LazyLock::new(|| json!({"_type":"Ref","instanceIndex":4}));

#[test]
fn existing_additive_root_reads_no_store_and_builds_nothing() -> Result<()> {
    FORMATS
        .iter()
        .try_for_each(|format| check_scoped_additive_route(format, false, &INSIDE, Prepared::Not))
}

#[test]
fn absent_additive_root_materializes_its_subtree_with_internal_references() -> Result<()> {
    FORMATS.iter().try_for_each(|format| {
        [
            Prepared::Not,
            Prepared::Whole,
            Prepared::InPart,
            Prepared::LeftInFile,
        ]
        .into_iter()
        .try_for_each(|prepared| check_scoped_additive_route(format, true, &INSIDE, prepared))
    })
}

#[test]
fn an_added_instance_that_refers_outside_reads_no_other_rows() -> Result<()> {
    for reference in [
        json!({"_type":"Ref","settingsId":"old"}),
        json!({"_type":"Ref","instanceIndex":2}),
        json!({"_type":"Ref","pathSegments":["Workspace","Unrelated"],"pathOrdinals":[1,7]}),
    ] {
        for format in FORMATS {
            for prepared in [Prepared::Not, Prepared::InPart, Prepared::LeftInFile] {
                check_scoped_additive_route(&format, true, &reference, prepared)?;
            }
        }
    }
    Ok(())
}

#[test]
fn additive_invalid_reference_is_not_retried_as_a_store_decode() -> Result<()> {
    FORMATS.iter().try_for_each(check_invalid_reference)
}

#[test]
fn a_new_root_among_namesakes_keeps_its_place_and_that_of_its_parent() {
    let row = |id: &str, name: &str, parent| {
        SettingsBytecodeInstance::new(id.into(), name.into(), "Folder".into(), parent)
    };
    let document = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![
            SettingsBytecodeInstance::new(
                "service".into(),
                "Workspace".into(),
                "Workspace".into(),
                None,
            ),
            row("first", "Map", Some(0)),
            row("held", "Row", Some(1)),
            row("other", "Lamps", Some(0)),
            row("second", "Map", Some(0)),
            row("beside", "Row", Some(4)),
            row("new", "Row", Some(4)),
            row("below", "Leaf", Some(6)),
        ],
    };
    let above = new_roots(&["Workspace", "Map"], &[1, 2], &[("Row", "new")]);
    let rows = additive_subtree(&document, "Workspace", &[&above]).unwrap();
    assert_eq!(rows.selected, [0, 1, 4, 5, 6, 7]);
    assert_eq!(rows.anchors, HashSet::from([0, 1, 4, 5]));
    // A new one before the parent of another comes with its values.
    let first = new_roots(&["Workspace"], &[1], &[("Map", "first")]);
    let rows = additive_subtree(&document, "Workspace", &[&first, &above]).unwrap();
    assert_eq!(rows.selected, [0, 1, 2, 4, 5, 6, 7]);
    assert_eq!(rows.anchors, HashSet::from([0, 4, 5]));
}

#[test]
fn new_roots_of_one_id_go_each_to_its_own_service() -> Result<()> {
    let root = crate::tests::support::temp_dir("import-one-id");
    let services = ["ServerScriptService", "StarterGui"];
    let mut documents = HashMap::new();
    for service in services {
        std::fs::create_dir_all(root.join(service))?;
        let row = |id: &str, name: &str, class: &str, parent| {
            SettingsBytecodeInstance::new(id.into(), name.into(), class.into(), parent)
        };
        let document = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![
                row("editor:0", service, service, None),
                row("new", "Main", "Folder", Some(0)),
            ],
        };
        documents.insert(service.to_string(), document);
    }
    let mut build = build_rbx_place(
        &root,
        services.map(String::from).to_vec(),
        Some(
            &(documents
                .iter()
                .map(|(service, document)| (service.clone(), document)))
            .collect(),
        ),
        true,
        true,
        false,
    )?;
    let absent = services.map(|service| new_roots(&[service], &[1], &[("Main", "new")]));
    let groups = prepare_import_groups(&mut build, &absent, &absent)?;
    let paths = (groups.iter())
        .map(|group| rbx_dom_instance_path_parts(&build.dom, group.roots[0]).0)
        .collect::<Vec<_>>();
    assert_eq!(paths, services.map(|service| [service, "Main"]));
    Ok(())
}

#[test]
fn the_plugin_of_an_older_renium_tells_of_roots_right_below_a_service_alone() {
    let asked = [
        new_roots(&["Workspace"], &[1], &[("New", "a"), ("Held", "b")]),
        new_roots(&["Workspace", "Map"], &[1, 1], &[("Row", "c")]),
    ];
    let new = HashSet::from(["New"]);
    let answer = json!({"absentRoots": [["New"], ["Row"]]});
    let absent = absent_names(&answer, &asked).unwrap();
    assert_eq!(absent, [new.clone(), HashSet::from(["Row"])]);
    let answer = json!({"absentRoots": {"Workspace": ["New"]}});
    assert_eq!(
        absent_names(&answer, &asked).unwrap(),
        [new, HashSet::new()]
    );
    let answer = json!({"absentRoots": []});
    assert!(absent_names(&answer, &asked).is_err());
    assert_eq!(
        absent_names(&answer, &asked[1..]).unwrap(),
        [HashSet::new()]
    );
}

#[test]
fn many_new_roots_are_asked_for_in_parts() {
    let ids = |from: usize, to: usize| (from..to).map(|id| id.to_string()).collect::<Vec<_>>();
    let mut part = new_roots(&["Workspace"], &[1], &[("Sign", "s")]);
    part.roots.insert("Part".into(), ids(0, 2 * ROOT_IDS_ASKED));
    part.behind.insert("Part".into(), 3);
    let mut row = new_roots(&["Lighting", "Map"], &[1, 1], &[]);
    row.roots = ids(0, ROOT_IDS_ASKED)
        .into_iter()
        .map(|id| (id.clone(), vec![id]))
        .collect();
    let bridge = fixture();
    let stream = connect(&bridge, 0, edit_info("roots-in-parts", 21));
    let peer = std::thread::spawn(move || {
        let mut socket = WebSocket::from_raw_socket(stream, Role::Client, None);
        let mut asked = Vec::new();
        while let Ok(message) = socket.read() {
            let Message::Text(text) = message else {
                continue;
            };
            let request: Value = serde_json::from_str(&text).unwrap();
            let params = &request["params"];
            // Studio has the instance of one id of the second part.
            let absent = params["roots"].as_array().unwrap().iter().map(|above| {
                let roots = above["roots"].as_object().unwrap().iter();
                let held = json!((ROOT_IDS_ASKED + 5).to_string());
                let absent = roots.filter(|(_, ids)| !ids.as_array().unwrap().contains(&held));
                absent.map(|(name, _)| name.clone()).collect::<Vec<_>>()
            });
            let absent = absent.collect::<Vec<_>>();
            let services = params["services"].as_array().unwrap().iter();
            let services = services
                .map(|name| name.as_str().unwrap().to_owned())
                .collect::<Vec<_>>();
            let generation = asked.len();
            let generations = services
                .iter()
                .map(|name| (name.clone(), json!(generation)));
            let result = json!({
                "generations": generations.collect::<Map<_, _>>(),
                "absentRoots": absent,
            });
            let by_service = &params["rootIds"]["Workspace"];
            match asked.is_empty() {
                true => assert_eq!(*by_service, params["roots"][0]["roots"]),
                false => assert!(by_service.is_null(), "this plugin needs it once"),
            }
            asked.push((services, params["roots"].clone()));
            let answer = json!({"id": request["id"], "ok": true, "result": result});
            socket
                .send(Message::Text(answer.to_string().into()))
                .unwrap();
        }
        asked
    });
    let services = ["Workspace", "Lighting"].map(String::from);
    let found =
        editor_service_change_generations(&bridge, &services, &[part, row.clone()], None).unwrap();
    drop(bridge);
    let asked = peer.join().unwrap();
    assert_eq!(
        found.generations.values().copied().collect::<Vec<_>>(),
        [0, 0],
        "the first answer counts"
    );
    let sign = new_roots(&["Workspace"], &[1], &[("Sign", "s")]);
    assert_eq!(
        found
            .absent_roots
            .iter()
            .map(|above| &above.roots)
            .collect::<Vec<_>>(),
        [&sign.roots, &row.roots]
    );
    assert_eq!(asked.len(), 4);
    assert_eq!(asked[1].0, ["Workspace"]);
    assert_eq!(asked[1].1[0]["behind"], json!({"Part": 3}));
}

#[test]
fn additive_subtree_payload_matches_the_whole_store_with_colliding_script_folders() -> Result<()> {
    for format in &FORMATS {
        let root = crate::tests::support::temp_dir("additive-source-oracle");
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = std::fs::remove_dir_all(&root);
        });
        for separated in [false, true] {
            for service in ["Workspace", "ServerStorage"] {
                check_additive_source_layout(format, &root, service, separated)?;
            }
        }
    }
    Ok(())
}

fn check_additive_source_layout(
    format: &Format,
    root: &std::path::Path,
    service: &str,
    separated: bool,
) -> Result<()> {
    let project = root.join(if separated { "project" } else { "legacy" });
    let src = project.join("src");
    std::fs::create_dir_all(&src)?;
    if separated {
        std::fs::write(
            project.join("renium.project.jsonc"),
            r#"{"schemaVersion":1,"sourceRoot":"src","tree":{}}"#,
        )?;
        crate::project::config::try_load_project(None, Some(&project))?
            .context("project not loaded")?;
    }

    let dir = src.join(service);
    std::fs::create_dir_all(&dir)?;
    let mut document = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![SettingsBytecodeInstance::new(
            "service".into(),
            service.into(),
            service.into(),
            None,
        )],
    };
    let long = "a".repeat(100);
    let pairs = [
        ("map".into(), "Map".into()),
        ("A:B".into(), "A_B".into()),
        ("Map.".into(), "Map ".into()),
        (format!("{long}1"), format!("{long}2")),
    ];
    let mut roots = BTreeMap::new();
    for (pair, (old, new)) in pairs.into_iter().enumerate() {
        roots.insert(new.clone(), vec![format!("new-{pair}")]);
        for (side, name) in [("old", old), ("new", new)] {
            let parent = document.instances.len();
            let id = format!("{side}-{pair}");
            document.instances.push(SettingsBytecodeInstance::new(
                id.clone(),
                name,
                "Model".into(),
                Some(0),
            ));
            for (child, class) in [("Main", "Script"), ("Same", "Part"), ("Same", "Part")] {
                let mut row = SettingsBytecodeInstance::new(
                    format!("{id}-{}", document.instances.len()),
                    child.into(),
                    class.into(),
                    Some(parent),
                );
                if class == "Script" {
                    row.properties.insert(
                        "Source".into(),
                        json!(crate::settings::EXTERNAL_SOURCE_MARKER),
                    );
                    row.properties.insert("RunContext".into(), json!({"_type":"EnumItem", "name":"Client", "enumType":"RunContext", "value":2}));
                }
                document.instances.push(row);
            }
            document.instances[parent].properties.insert(
                "PrimaryPart".into(),
                json!({"_type":"Ref", "instanceIndex":parent+4}),
            );
        }
    }
    let paths = crate::editor::paths::build_editor_source_paths_by_index(&document, service, &dir);
    for (index, path) in paths.iter().enumerate() {
        if let Some(path) = path {
            std::fs::create_dir_all(path.parent().unwrap())?;
            std::fs::write(path, format!("print({index})\n"))?;
        }
    }
    assert!(
        paths
            .iter()
            .flatten()
            .any(|path| path.to_string_lossy().contains("Map_2"))
    );
    let path = service_settings_path(&dir);
    std::fs::create_dir_all(path.parent().unwrap())?;
    assert_eq!(
        path.parent() == Some(project.join("instances").as_path()),
        separated
    );
    std::fs::write(&path, (format.encode)(&document)?)?;
    // Compare against the decoded store: the codec normalizes reference selectors.
    let document = SettingsBytecode::read_file(&path)?;
    let above = NewRoots {
        roots,
        ..new_roots(&[service], &[1], &[])
    };
    let rows = additive_subtree(&document, service, &[&above]).unwrap();
    assert!(additive_references_stand_alone(&document, service, &rows)?);
    let mut expected = None;
    for input in [
        RbxPlaceDocument::from_file_bytes(path.clone(), std::fs::read(&path)?)?,
        independent_additive_document(&document, service, &rows, &dir),
        additive_document_from_file(path.clone(), service, &[&above], &dir)?,
    ] {
        let mut build = build_rbx_place_with_documents(
            &src,
            vec![service.into()],
            HashMap::from([(service.into(), input)]),
            true,
            true,
            false,
        )?;
        for (&referent, id) in &build.settings_ids_by_ref {
            let instance = build.dom.get_by_ref(referent).unwrap();
            if instance.class.as_str() == "Script" {
                let original = document
                    .instances
                    .iter()
                    .position(|row| row.settings_id == *id)
                    .unwrap();
                assert_eq!(
                    instance.properties[&"Source".into()],
                    RbxVariant::String(format!("print({original})\n"))
                );
            }
        }
        let mut groups = pending_editor_binary_groups(&build.dom, &build.service_roots)?;
        groups.retain(|group| group.target_path.len() == 1);
        for group in &mut groups {
            group.additive = true;
            group.viewport_camera = None;
            group
                .roots
                .retain(|root| build.settings_ids_by_ref[root].starts_with("new-"));
            group.root_settings_ids = group
                .roots
                .iter()
                .map(|root| build.settings_ids_by_ref[root].clone())
                .collect();
        }
        let plans = groups
            .iter()
            .map(|_| EditorPackageGroupPlan {
                retained_roots: vec![],
                package_roots: vec![],
                mutation_package_roots: vec![],
                change_generation: Some(7),
            })
            .collect();
        clear_import_engine_identities(&mut build.dom);
        let (groups, pending) = payload::encode_services(
            build.dom,
            build.service_roots,
            &build.settings_ids_by_ref,
            groups,
            plans,
            &mut HashMap::new(),
        )?;
        let (bytes, _, _) = pending.finish()?;
        let actual = (bytes, serde_json::to_value(groups)?);
        assert_eq!(&actual, expected.get_or_insert_with(|| actual.clone()));
    }
    assert_eq!(
        ADDITIVE_STORE_READS.lock().unwrap().remove(&path).unwrap(),
        (1, rows.selected.len() - 1, false)
    );
    check_additive_legacy_fallbacks(format, &document, service, &above, &path, &dir)?;
    Ok(())
}

/// The document the collection of a push hands on to its import.
#[derive(PartialEq)]
enum Prepared {
    Not,
    Whole,
    /// The added instances and the root are read.
    InPart,
    /// The added root is read, and what it holds is left to the import.
    LeftInFile,
}

fn check_scoped_additive_route(
    format: &Format,
    absent: bool,
    reference: &Value,
    prepared: Prepared,
) -> Result<()> {
    let external = *reference != *INSIDE;
    let left = prepared == Prepared::LeftInFile;
    let service = "Workspace";
    let root = crate::tests::support::temp_dir("scoped-additive-route");
    let _cleanup = crate::system::files::OnDrop::new(|| {
        let _ = std::fs::remove_dir_all(&root);
    });
    std::fs::create_dir_all(root.join("src"))?;
    std::fs::write(
        root.join("renium.project.jsonc"),
        r#"{"schemaVersion":1,"sourceRoot":"src","tree":{}}"#,
    )?;
    crate::project::config::try_load_project(None, Some(&root))?.context("project not loaded")?;
    let mut args = PushEditorChangesArgs::new(
        ProjectSourceArgs {
            project_root: root.clone(),
            src_root: "src".into(),
        },
        BridgeConnectionArgs::local(0.1),
    );
    // Existing roots must not even attempt discovery. Absent roots use the
    // ordinary binary transport so this route test needs no live process.
    args.disable_service_reader = absent;
    let mut document = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: Vec::new(),
    };
    for (id, name, class, parent) in [
        ("root", service, service, None),
        ("old", "ExistingCamera", "Camera", Some(0)),
        ("new", "Incoming", "Model", Some(0)),
        ("part", "Part", "Part", Some(2)),
        ("value", "Target", "ObjectValue", Some(2)),
        ("script", "Main", "Script", Some(2)),
    ] {
        document.instances.push(SettingsBytecodeInstance::new(
            id.into(),
            name.into(),
            class.into(),
            parent,
        ));
    }
    document.instances[0].properties.insert(
        "CurrentCamera".into(),
        json!({"_type":"Ref","settingsId":"old"}),
    );
    document.instances[3]
        .properties
        .insert("Transparency".into(), json!(0.375));
    (document.instances[4].properties).insert("Value".into(), reference.clone());
    document.instances[5].properties.insert(
        "Source".into(),
        json!(crate::settings::EXTERNAL_SOURCE_MARKER),
    );
    let source = root.join("src/Workspace/Incoming/Main.server.luau");
    std::fs::create_dir_all(source.parent().unwrap())?;
    std::fs::write(source, "print('actual source folder')\n")?;
    for index in 0..256 {
        let mut row = SettingsBytecodeInstance::new(
            format!("unrelated:{index}"),
            "Unrelated".into(),
            "Folder".into(),
            Some(0),
        );
        row.attributes
            .insert("Payload".into(), json!("x".repeat(4096)));
        document.instances.push(row);
    }
    let path = service_settings_path(&root.join("src").join(service));
    assert_eq!(path, root.join("instances/Workspace.renium"));
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(&path, (format.encode)(&document)?)?;
    let mut changes = EditorChangeSet {
        instance_changes: vec![EditorInstanceChange {
            service: service.into(),
            mode: "upsertInstances".into(),
            allow_deletes: false,
            instances: vec![crate::editor::types::EditorInstanceDescriptor {
                settings_id: "new".into(),
                path_segments: vec![service.into(), "Incoming".into()],
                path_ordinals: vec![1, 1],
                class_name: "Model".into(),
                ..Default::default()
            }],
            preserve_instances: Vec::new(),
        }],
        ..Default::default()
    };
    let unread = match prepared {
        Prepared::Not | Prepared::Whole => vec![],
        Prepared::InPart => [1].into_iter().chain(6..document.instances.len()).collect(),
        Prepared::LeftInFile => {
            let added = document.instances[2..6].iter();
            let added = added.map(|row| row.settings_id.clone()).collect();
            changes.created.ids = std::sync::Arc::new([(service.into(), added)].into());
            vec![3, 4]
        }
    };
    for row in unread {
        crate::settings::held::stand_unchanged(&mut document.instances[row].properties);
    }
    let documents = match prepared {
        Prepared::Not => None,
        Prepared::Whole => Some(&mut changes.native_property_documents),
        Prepared::InPart | Prepared::LeftInFile => Some(&mut changes.partly_read),
    };
    if let Some(documents) = documents {
        documents.insert(service.into(), std::sync::Arc::new(document));
    }
    let bridge = fixture();
    let stream = connect(&bridge, 0, edit_info("scoped-additive", 21));
    let peer = std::thread::spawn(move || {
        let mut socket = WebSocket::from_raw_socket(stream, Role::Client, None);
        let mut requests = 0;
        while let Ok(Message::Text(text)) = socket.read() {
            let req: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(req["method"], "getEditorServiceChangeGenerations");
            assert_eq!(
                req["params"]["roots"],
                json!([{"service":service,"pathSegments":[service],"pathOrdinals":[1],
                    "roots":{"Incoming":["new"]}}])
            );
            requests += 1;
            let names = if absent { vec!["Incoming"] } else { Vec::new() };
            socket.send(Message::Text(json!({"id":req["id"],"ok":true,"result":{
                "generations":{(service):7},"hasPackageLinks":{(service):false},"absentRoots":[names]
            }}).to_string().into())).unwrap();
        }
        assert_eq!(requests, 1, "existence was requested twice");
    });
    READER_PREFLIGHTS.set(0);
    let selection =
        select_editor_binary_import(&args, &changes, Some(&missing_of(&changes)), &bridge)?;
    assert_eq!(selection.is_some(), absent);
    if !absent {
        assert_eq!(READER_PREFLIGHTS.get(), 0);
    }
    let import = crate::editor::sync::build_native_import(&args, &changes, &bridge, selection)?;
    let reads = ADDITIVE_STORE_READS
        .lock()
        .unwrap()
        .remove(&path)
        .unwrap_or_default();
    if absent {
        assert_eq!(
            reads,
            match prepared {
                Prepared::Not => (1, 4, false),
                _ => (0, 0, false),
            },
            "selected rows or a compressed-file streaming fallback"
        );
        let import = import.context("absent root was not imported")?;
        assert_eq!(import.groups.len(), 1);
        assert_eq!(import.groups[0].change_generation, Some(7));
        let dom = rbx_binary::from_reader(import.bytes.as_slice())?;
        let script = dom.descendants().find(|row| row.name == "Main").unwrap();
        assert_eq!(
            script.properties[&"Source".into()],
            RbxVariant::String("print('actual source folder')\n".into())
        );
        let part = dom.descendants().find(|row| row.name == "Part").unwrap();
        assert_eq!(
            part.properties[&"Transparency".into()],
            RbxVariant::Float32(0.375)
        );
        assert!(
            !dom.descendants()
                .any(|row| matches!(row.name.as_str(), "Unrelated" | "ExistingCamera"))
        );
        if external {
            assert!(
                import
                    .post_apply_properties_by_path
                    .get(&instance_path_parts_key(
                        &[service.into(), "Incoming".into(), "Target".into()],
                        &[1, 1, 1]
                    ))
                    .is_some_and(|names| names.contains("Value")),
                "outside reference must be applied after import"
            );
            let kept = import.kept_rows.get(service).map(|kept| &kept.rows);
            let kept = kept.map(|rows| rows.iter().map(|(row, _)| *row).collect());
            assert_eq!(kept, left.then(|| vec![4]));
        } else {
            let target = dom.descendants().find(|row| row.name == "Target").unwrap();
            assert_eq!(
                target.properties[&"Value".into()],
                RbxVariant::Ref(part.referent())
            );
        }
    } else {
        assert!(import.is_none());
    }
    drop(bridge);
    peer.join().unwrap();
    Ok(())
}

fn check_invalid_reference(format: &Format) -> Result<()> {
    let root = crate::tests::support::temp_dir("additive-invalid-reference");
    let _cleanup = crate::system::files::OnDrop::new(|| {
        let _ = std::fs::remove_dir_all(&root);
    });
    let service = "Workspace";
    let dir = root.join(service);
    std::fs::create_dir_all(&dir)?;
    let path = service_settings_path(&dir);
    let mut document = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![
            SettingsBytecodeInstance::new("service".into(), service.into(), service.into(), None),
            SettingsBytecodeInstance::new("new".into(), "New".into(), "Folder".into(), Some(0)),
        ],
    };
    document.instances[1].properties.insert(
        "Nested".into(),
        json!([{"ref":{"_type":"Ref", "settingsId":""}}]),
    );
    std::fs::write(&path, (format.encode)(&document)?)?;
    let error = additive_document_from_file(
        path.clone(),
        service,
        &[&new_roots(&[service], &[1], &[("New", "new")])],
        &dir,
    )
    .err()
    .context("invalid reference accepted")?;
    let message = format!("{error:#}");
    assert!(
        message.contains("Ref settingsId must be a non-empty string"),
        "{message}"
    );
    assert!(!message.contains("Failed to decode"), "{message}");
    assert_eq!(
        ADDITIVE_STORE_READS
            .lock()
            .unwrap()
            .remove(&path)
            .unwrap()
            .0,
        1
    );
    Ok(())
}

fn check_additive_legacy_fallbacks(
    format: &Format,
    document: &SettingsBytecode,
    service: &str,
    above: &NewRoots,
    path: &std::path::Path,
    dir: &std::path::Path,
) -> Result<()> {
    let elsewhere = json!({"_type":"Ref", "settingsId":"old-0",
        "pathSegments":[service, "Map"], "pathOrdinals":[1, 1]});
    let unnumbered = json!({"_type":"Ref", "pathSegments":[service, "Map"]});
    for reference in [elsewhere, unnumbered] {
        let mut ambiguous = (*document).clone();
        (ambiguous.instances[5].properties).insert("PrimaryPart".into(), reference);
        let rows = additive_subtree(&ambiguous, service, &[above]).unwrap();
        assert!(!additive_references_stand_alone(
            &ambiguous, service, &rows
        )?);
    }
    // Ambiguous legacy selectors must use the complete file-backed stream.
    for duplicate in [false, true] {
        let mut ambiguous = (*document).clone();
        if duplicate {
            ambiguous.instances[1].settings_id = ambiguous.instances[5].settings_id.clone();
        } else {
            ambiguous.instances[1].name = "old\0separator".into();
        }
        // Structural ambiguity remains even when the reference uses an index.
        let reference = json!({"_type":"Ref", "instanceIndex":8});
        ambiguous.instances[5]
            .properties
            .insert("PrimaryPart".into(), reference);
        let rows = additive_subtree(&ambiguous, service, &[above]).unwrap();
        assert!(!additive_references_stand_alone(
            &ambiguous, service, &rows
        )?);
        if duplicate {
            // Duplicate IDs can reach a prepared document, but the store codec refuses them.
            assert!(
                (format.encode)(&ambiguous)
                    .unwrap_err()
                    .to_string()
                    .contains("duplicate settings id")
            );
        } else {
            std::fs::write(path, (format.encode)(&ambiguous)?)?;
            assert!(matches!(
                additive_document_from_file(path.to_path_buf(), service, &[above], dir)?,
                RbxPlaceDocument::File { .. }
            ));
            assert_eq!(
                ADDITIVE_STORE_READS.lock().unwrap().remove(path).unwrap(),
                (1, 0, true)
            );
        }
    }

    Ok(())
}

#[test]
fn additive_import_with_outside_reference_skips_unstaged_sibling_script_sources() -> Result<()> {
    let dir = crate::tests::support::project_dir("additive-outside-ref-unstaged-script");
    let _cleanup = crate::system::files::OnDrop::new(|| {
        let _ = std::fs::remove_dir_all(&dir);
    });
    let service = "ReplicatedStorage";
    let service_dir = dir.join("src").join(service);
    std::fs::create_dir_all(&service_dir)?;
    let mut script = SettingsBytecodeInstance::new(
        "cfg".into(),
        "Config".into(),
        "ModuleScript".into(),
        Some(0),
    );
    script.properties.insert(
        "Source".into(),
        json!(crate::settings::EXTERNAL_SOURCE_MARKER),
    );
    let mut added = SettingsBytecodeInstance::new(
        "alt".into(),
        "AltSpawnRef".into(),
        "ObjectValue".into(),
        Some(0),
    );
    added.properties.insert(
        "Value".into(),
        json!({"_type": "Ref", "settingsId": "ws-spawn", "pathSegments": ["Workspace", "SpawnPad"], "pathOrdinals": [1, 1]}),
    );
    let document = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![
            SettingsBytecodeInstance::new("rs".into(), service.into(), service.into(), None),
            script,
            added,
        ],
    };
    let store_path = service_settings_path(&service_dir);
    std::fs::create_dir_all(store_path.parent().unwrap())?;
    document.write_file(&store_path)?;
    let mut args = PushEditorChangesArgs::new(
        ProjectSourceArgs {
            project_root: dir.clone(),
            src_root: "src".into(),
        },
        BridgeConnectionArgs::local(0.1),
    );
    args.disable_service_reader = true;
    args.changed_paths = vec![store_path];
    let changes = EditorChangeSet {
        instance_changes: vec![EditorInstanceChange {
            service: service.into(),
            mode: "upsertInstances".into(),
            allow_deletes: false,
            instances: vec![crate::editor::types::EditorInstanceDescriptor {
                settings_id: "alt".into(),
                class_name: "ObjectValue".into(),
                path_segments: vec![service.into(), "AltSpawnRef".into()],
                path_ordinals: vec![1, 1],
                ..Default::default()
            }],
            preserve_instances: Vec::new(),
        }],
        ..Default::default()
    };
    for use_file in [false, true] {
        let selection = BinaryImportSelection {
            services: HashSet::from([service.to_string()]),
            additive_roots: vec![new_roots(&[service], &[1], &[("AltSpawnRef", "alt")])],
            fallback_reason: Some(ServiceReaderFallback::Disabled),
            first_generation: None,
            beside: None,
        };
        let bridge = fixture();
        let stream = connect(&bridge, 0, edit_info("additive-outside-ref", 31));
        let peer = std::thread::spawn(move || {
            let mut socket = WebSocket::from_raw_socket(stream, Role::Client, None);
            while let Ok(Message::Text(text)) = socket.read() {
                let req: Value = serde_json::from_str(&text).unwrap();
                let res = json!({"generations": { "ReplicatedStorage": 1 }, "hasPackageLinks": { "ReplicatedStorage": false }, "absentRoots": [["AltSpawnRef"]]});
                let _ = socket.send(Message::Text(
                    json!({"id": req["id"], "ok": true, "result": res})
                        .to_string()
                        .into(),
                ));
            }
        });
        let inputs = if use_file {
            HashMap::new()
        } else {
            HashMap::from([(service.into(), RbxPlaceDocument::Borrowed(&document))])
        };
        let result =
            build_editor_binary_import_with_documents(&args, &changes, &bridge, selection, inputs);
        drop(bridge);
        let _ = peer.join();
        let import = result
            .with_context(|| format!("use_file={use_file}"))?
            .context("expected additive binary import")?;
        assert!(
            import.groups.len() == 1
                && import.groups[0].additive
                && import.groups[0].root_settings_ids == ["alt"]
        );
    }
    Ok(())
}

/// The import of a service with a weld of two parts 5 studs apart.
fn weld_import(service: &'static str, held: Value) -> Result<EditorBinaryImport> {
    let root = crate::tests::support::temp_dir("import-weld-offset");
    let _cleanup = crate::system::files::OnDrop::new(|| {
        let _ = std::fs::remove_dir_all(&root);
    });
    std::fs::create_dir_all(root.join("src").join(service))?;
    let args = PushEditorChangesArgs::new(
        ProjectSourceArgs {
            project_root: root.clone(),
            src_root: "src".into(),
        },
        BridgeConnectionArgs::local(0.1),
    );
    let part = |id: &str, name: &str, y: f64| {
        let mut row = SettingsBytecodeInstance::new(id.into(), name.into(), "Part".into(), Some(1));
        row.properties.insert(
            "CFrame".into(),
            json!({"_type":"CFrame","components":[0.0, y, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]}),
        );
        row
    };
    let mut weld =
        SettingsBytecodeInstance::new("w".into(), "Weld".into(), "WeldConstraint".into(), Some(1));
    weld.properties
        .insert("Part0".into(), json!({"_type":"Ref","settingsId":"a"}));
    weld.properties
        .insert("Part1".into(), json!({"_type":"Ref","settingsId":"b"}));
    weld.properties.extend(held.as_object().cloned().unwrap());
    let document = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![
            SettingsBytecodeInstance::new("ws".into(), service.into(), service.into(), None),
            SettingsBytecodeInstance::new("m".into(), "Rig".into(), "Model".into(), Some(0)),
            part("a", "PartA", 50.0),
            part("b", "PartB", 55.0),
            weld,
        ],
    };
    let mut changes = EditorChangeSet {
        instance_changes: vec![EditorInstanceChange {
            service: service.into(),
            mode: "reconcileService".into(),
            allow_deletes: true,
            instances: Vec::new(),
            preserve_instances: Vec::new(),
        }],
        ..Default::default()
    };
    changes
        .native_property_documents
        .insert(service.into(), std::sync::Arc::new(document.clone()));
    let bridge = fixture();
    let peer = preflight_peer(&bridge, service, false)?;
    let selected = BinaryImportSelection {
        services: HashSet::from([service.into()]),
        additive_roots: Vec::new(),
        fallback_reason: None,
        first_generation: None,
        beside: None,
    };
    let import = build_editor_binary_import_with_documents(
        &args,
        &changes,
        &bridge,
        selected,
        HashMap::from([(service.into(), RbxPlaceDocument::Borrowed(&document))]),
    )?
    .context("native service import missing");
    drop(bridge);
    peer.join().unwrap();
    import
}

#[test]
fn an_import_leaves_the_state_of_a_weld_to_a_later_write_with_its_parts() -> Result<()> {
    let place = json!({"_type":"CFrame","components":[0.0, 3.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]});
    let held = |state| json!({"CFrame0": place, "State": state});
    let elsewhere = json!({"_type":"Ref","pathSegments":["Lighting","Part"],"pathOrdinals":[1,1]});
    for (service, state, part, later) in [
        ("ServerStorage", 3, Some(&elsewhere), true),
        ("ServerStorage", 1, Some(&elsewhere), false),
        ("Workspace", 3, Some(&elsewhere), false),
        ("ServerStorage", 3, None, false),
    ] {
        let mut held = held(state);
        if let Some(part) = part {
            held["Part1"] = part.clone();
        }
        let import = weld_import(service, held)?;
        let mut names = import.post_apply_properties_by_path.values().flatten();
        assert_eq!(
            names.any(|name| name == "State"),
            later,
            "{service} {state}"
        );
    }
    Ok(())
}

#[test]
fn native_service_import_finishes_weld_offset_for_parts() -> Result<()> {
    let import = weld_import("Workspace", json!({}))?;
    let (bytes, _, _) = import
        .pending_encode
        .context("pending encode missing")?
        .finish()?;
    let (mut at, mut weld_class, mut weld_props) =
        (32usize, None, HashMap::<String, Vec<u8>>::new());
    while at + 16 <= bytes.len() {
        let tag = &bytes[at..at + 4];
        let comp = u32::from_le_bytes(bytes[at + 4..at + 8].try_into()?) as usize;
        let uncomp = u32::from_le_bytes(bytes[at + 8..at + 12].try_into()?) as usize;
        at += 16;
        let raw = if comp == 0 {
            bytes[at..at + uncomp].to_vec()
        } else {
            lz4_flex::block::decompress(&bytes[at..at + comp], uncomp)?
        };
        at += if comp == 0 { uncomp } else { comp };
        if tag == b"INST" {
            let id = u32::from_le_bytes(raw[0..4].try_into()?);
            let len = u32::from_le_bytes(raw[4..8].try_into()?) as usize;
            if &raw[8..8 + len] == b"WeldConstraint" {
                weld_class = Some(id);
            }
        } else if tag == b"PROP" && Some(u32::from_le_bytes(raw[0..4].try_into()?)) == weld_class {
            let len = u32::from_le_bytes(raw[4..8].try_into()?) as usize;
            let name = String::from_utf8(raw[8..8 + len].to_vec())?;
            weld_props.insert(name, raw[8 + len..].to_vec());
        }
    }
    assert!(
        weld_class.is_some(),
        "WeldConstraint missing from native payload"
    );
    let cframe0 = weld_props
        .get("CFrame0")
        .context("WeldConstraint.CFrame0 missing")?;
    let state = weld_props
        .get("State")
        .context("WeldConstraint.State missing")?;
    // CFrame0: type byte (0x10), rotation id (0x02 = identity), then 3 rotated f32s (x, y, z).
    assert_eq!(cframe0[0], 0x10);
    assert_eq!(cframe0[1], 0x02);
    let f32_be = |slice: &[u8]| {
        f32::from_bits(u32::from_be_bytes(slice.try_into().unwrap()).rotate_right(1))
    };
    assert_eq!(
        [
            f32_be(&cframe0[2..6]),
            f32_be(&cframe0[6..10]),
            f32_be(&cframe0[10..14])
        ],
        [0.0, 5.0, 0.0]
    );
    // State: type byte (0x03 = Int32), zigzag-encoded i32 (3 -> 6).
    assert_eq!(state, &[0x03, 0, 0, 0, 6]);
    Ok(())
}
