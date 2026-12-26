use super::*;

// Regression fixtures from the independent first-pairing review.

fn review_uid(document: &mut SettingsBytecode, index: usize, uid: usize) {
    document.instances[index].properties.insert(
        "UniqueId".into(),
        json!({"_type":"UniqueId", "value":format!("{uid:032x}")}),
    );
}

#[test]
fn review_renamed_unique_id_cannot_be_reassigned_by_content() {
    let mut editor = twin_document();
    let known = twin_add(
        &mut editor,
        0,
        "OldName",
        "StringValue",
        json!({"Value":"B"}),
    );
    review_uid(&mut editor, known, 1);
    twin_add(&mut editor, 0, "Twin", "StringValue", json!({"Value":"A"}));
    twin_add(&mut editor, 0, "Twin", "StringValue", json!({"Value":"B"}));
    let mut studio = twin_document();
    let renamed = twin_add(&mut studio, 0, "Twin", "StringValue", json!({"Value":"B"}));
    review_uid(&mut studio, renamed, 1);
    studio.instances[renamed].settings_id = "studio-known".into();
    let other = twin_add(&mut studio, 0, "Twin", "StringValue", json!({"Value":"A"}));
    studio.instances[other].settings_id = "studio-other".into();
    let conflicts = twin_align(&mut editor, &mut studio);
    std::eprintln!(
        "renamed identity: conflicts={conflicts:?}; expected_id={}, actual_id={}",
        editor.instances[known].settings_id,
        studio.instances[renamed].settings_id
    );
    assert!(
        conflicts.iter().any(|value| value
            == "Workspace/OldName (in Studio Workspace/Twin[1]): name: Studio has \"Twin\", the files have \"OldName\""),
        "known identity was silently reassigned: {conflicts:?}"
    );
    assert_eq!(
        studio.instances[renamed].settings_id,
        editor.instances[known].settings_id
    );
    assert_eq!(
        persistent_identity(&studio.instances[renamed]),
        persistent_identity(&editor.instances[known])
    );
}

#[test]
fn unpaired_settings_id_collision_cannot_steal_a_locked_identity() {
    let mut editor = twin_document();
    let mut studio = twin_document();
    for (document, ids) in [(&mut editor, &[1, 2][..]), (&mut studio, &[2, 3, 1][..])] {
        for &uid in ids {
            let index = twin_add(document, 0, "Twin", "Part", json!({}));
            review_uid(document, index, uid);
        }
    }
    // Even when raw settings IDs conflict, they must not normalize the added
    // UniqueId to the identity of a different sibling or create duplicate IDs.
    let _ = twin_align(&mut editor, &mut studio);
    assert_twin_ids_unique(&studio);
    assert_eq!(
        persistent_identity(&studio.instances[2]),
        Some("00000000000000000000000000000003")
    );
    assert!(
        editor
            .instances
            .iter()
            .all(|i| i.settings_id != studio.instances[2].settings_id)
    );
    assert_eq!(
        studio.instances[1].settings_id,
        editor.instances[2].settings_id
    );
    assert_eq!(
        studio.instances[3].settings_id,
        editor.instances[1].settings_id
    );
}

fn cyclic_garages() -> SettingsBytecode {
    let mut editor = twin_document();
    for marker in ["left", "right"] {
        let garage = twin_add(&mut editor, 0, "Garage", "Model", json!({}));
        editor.instances[garage]
            .attributes
            .insert("Marker".into(), json!(marker));
        let groups = ["A", "B", "C"].map(|name| {
            [0, 1].map(|side| {
                let index = twin_add(&mut editor, garage, name, "ObjectValue", json!({}));
                if name == "C" {
                    editor.instances[index]
                        .attributes
                        .insert("Marker".into(), json!(side));
                }
                index
            })
        });
        // A -> C -> B -> A. Reversed storage visits C, B, A; repairing A
        // invalidates B's tentative positional choice, requiring a revisit.
        for (group, target) in [(0, 2), (1, 0), (2, 1)] {
            for (source, target) in groups[group].into_iter().zip(groups[target]) {
                let reference = twin_ref(&editor, target);
                editor.instances[source]
                    .properties
                    .insert("Value".into(), reference);
            }
        }
    }
    editor
}

#[test]
fn invalid_nested_reference_cycle_rolls_back_without_blocking_a_valid_component() {
    let mut editor = cyclic_garages();
    let target = twin_add(&mut editor, 0, "Outside", "Part", json!({}));
    for value in ["one", "two"] {
        twin_add(
            &mut editor,
            0,
            "Independent",
            "StringValue",
            json!({"Value":value}),
        );
    }
    let mut studio = twin_observation(&editor);
    let target_id = format!("studio-{}", editor.instances[target].settings_id);
    for instance in &mut studio.instances {
        if instance.name == "C" {
            instance.properties.insert(
                "Value".into(),
                json!({"_type":"Ref", "settingsId":target_id}),
            );
        }
    }
    let resolved = pairing::twins::resolve(&editor, &studio);
    assert_eq!(
        resolved.partners.iter().flatten().count(),
        resolved
            .partners
            .iter()
            .flatten()
            .collect::<HashSet<_>>()
            .len()
    );
    for (source, instance) in studio
        .instances
        .iter()
        .enumerate()
        .filter(|(_, i)| i.name == "Independent")
    {
        assert_eq!(
            instance.properties,
            editor.instances[resolved.partners[source].unwrap()].properties
        );
    }
    let conflicts = twin_align(&mut editor, &mut studio);
    assert!(!conflicts.is_empty());
    assert_twin_ids_unique(&studio);
    assert!(
        studio
            .instances
            .iter()
            .filter(|i| i.name == "C")
            .all(|i| i.properties["Value"]["settingsId"] == editor.instances[target].settings_id)
    );
}

#[test]
fn protected_package_metadata_does_not_allow_a_package_link_rename() {
    let mut editor = twin_document();
    let package = twin_add(&mut editor, 0, "Package", "Model", json!({}));
    let link = twin_add(
        &mut editor,
        package,
        "PackageLink",
        "PackageLink",
        json!({"VersionNumber":1}),
    );
    review_uid(&mut editor, link, 1);
    let mut studio = editor.clone();
    studio.instances[link].name = "Renamed".into();
    studio.instances[link]
        .properties
        .insert("VersionNumber".into(), json!(2));
    let conflicts = twin_align(&mut editor, &mut studio);
    assert!(
        conflicts
            .iter()
            .any(|c| c.contains("directly renames or reparents PackageLink")),
        "{conflicts:?}"
    );
    assert_eq!(
        studio.instances[link].settings_id,
        editor.instances[link].settings_id
    );
}

#[test]
fn review_packages_with_different_package_ids_are_not_interchangeable() {
    let mut editor = twin_document();
    let mut models = Vec::new();
    for id in [100, 200] {
        let model = twin_add(&mut editor, 0, "Twin", "Model", json!({}));
        models.push(model);
        review_uid(&mut editor, model, id);
        twin_add(
            &mut editor,
            model,
            "PackageLink",
            "PackageLink",
            json!({"PackageId": format!("rbxassetid://{id}"), "VersionNumber": 1}),
        );
    }
    let reference = twin_ref(&editor, models[0]);
    let pointer = twin_add(
        &mut editor,
        0,
        "Pointer",
        "ObjectValue",
        json!({"Value": reference}),
    );
    let mut studio = editor.clone();
    let moved = twin_ref(&studio, models[1]);
    studio.instances[pointer]
        .properties
        .insert("Value".into(), moved);
    let conflicts = twin_align(&mut editor, &mut studio);
    assert!(
        conflicts
            .iter()
            .any(|conflict| conflict.contains("Pointer") && conflict.contains("Value")),
        "a reference moved between different packages must stay a difference: {conflicts:?}"
    );
}

#[test]
fn moved_unique_id_keeps_its_partner_and_reports_the_move() {
    let mut editor = twin_document();
    let left = twin_add(&mut editor, 0, "Left", "Folder", json!({}));
    let right = twin_add(&mut editor, 0, "Right", "Folder", json!({}));
    let known = twin_add(
        &mut editor,
        left,
        "Twin",
        "StringValue",
        json!({"Value":"known"}),
    );
    review_uid(&mut editor, known, 1);
    for value in ["A", "B"] {
        twin_add(
            &mut editor,
            0,
            "Repair",
            "StringValue",
            json!({"Value":value}),
        );
    }
    let mut studio = twin_observation(&editor);
    let moved = studio
        .instances
        .iter()
        .position(|i| persistent_identity(i).is_some())
        .unwrap();
    let destination = studio
        .instances
        .iter()
        .position(|i| i.name == "Right")
        .unwrap();
    studio.instances[moved].parent_index = Some(destination);
    let resolved = pairing::twins::resolve(&editor, &studio);
    assert_eq!(resolved.locked[moved], Some(known));
    assert_eq!(resolved.partners[moved], Some(known));
    assert_eq!(resolved.partners[destination], Some(right));
    let conflicts = twin_align(&mut editor, &mut studio);
    assert!(
        conflicts.iter().any(|c| c
            == "Workspace/Left/Twin (in Studio Workspace/Right/Twin): parent: Studio has \"Workspace/Right\", the files have \"Workspace/Left\""),
        "{conflicts:?}"
    );
    assert_eq!(
        studio.instances[moved].settings_id,
        editor.instances[known].settings_id
    );
    assert_eq!(studio.instances[moved].parent_index, Some(destination));
    assert_twin_ids_unique(&studio);
}

#[test]
fn a_moved_unique_id_is_decided_by_its_parent_record() {
    let mut editor = twin_document();
    let left = twin_add(&mut editor, 0, "Left", "Folder", json!({}));
    twin_add(&mut editor, 0, "Right", "Folder", json!({}));
    let known = twin_add(
        &mut editor,
        left,
        "Twin",
        "StringValue",
        json!({"Value":"known"}),
    );
    review_uid(&mut editor, known, 1);
    let mut studio = twin_observation(&editor);
    let moved = studio
        .instances
        .iter()
        .position(|i| persistent_identity(i).is_some())
        .unwrap();
    let right = studio
        .instances
        .iter()
        .position(|i| i.name == "Right")
        .unwrap();
    studio.instances[moved].parent_index = Some(right);
    let (files, live) = (review_snapshot(&editor), review_snapshot(&studio));
    let (_, open, _) =
        merge_snapshots_with_changes(None, &files, &live, ConflictPreference::None, None).unwrap();
    let [record] = open.as_slice() else {
        panic!("{open:#?}");
    };
    assert!(record.decidable);
    assert_eq!(record.kind, ConflictKind::Parent);
    assert_eq!(record.files, Some(json!("Workspace/Left")));
    assert_eq!(record.studio, Some(json!("Workspace/Right")));
    for (side, parent) in [
        (ConflictSide::Studio, "Right"),
        (ConflictSide::Editor, "Left"),
    ] {
        let decisions = ConflictDecisions {
            preference: ConflictPreference::None,
            by_id: BTreeMap::from([(record.id.clone(), side)]),
        };
        let (merged, open, _) =
            merge_snapshots_with_changes(None, &files, &live, decisions, None).unwrap();
        assert!(open.is_empty(), "{open:#?}");
        let merged = settings_document(
            merged
                .entries
                .get(Path::new("src/Workspace/__roblox_sync_settings.renium")),
        )
        .unwrap();
        let twins = merged
            .instances
            .iter()
            .filter(|instance| persistent_identity(instance).is_some())
            .collect::<Vec<_>>();
        let [twin] = twins.as_slice() else {
            panic!("{twins:#?}");
        };
        assert_eq!(
            merged.instances[twin.parent_index.unwrap()].name,
            parent,
            "{side:?}"
        );
    }
}

#[test]
fn reference_to_a_twin_with_a_changed_descendant_is_not_interchangeable() {
    let mut editor = twin_document();
    let mut models = Vec::new();
    let mut children = Vec::new();
    for uid in [1, 2] {
        let model = twin_add(&mut editor, 0, "Twin", "Model", json!({}));
        review_uid(&mut editor, model, uid);
        models.push(model);
        children.push(twin_add(
            &mut editor,
            model,
            "Child",
            "StringValue",
            json!({"Value":"same"}),
        ));
    }
    let reference = twin_ref(&editor, models[0]);
    let pointer = twin_add(
        &mut editor,
        0,
        "Outside",
        "ObjectValue",
        json!({"Value":reference}),
    );
    let mut studio = editor.clone();
    studio.instances[children[1]]
        .properties
        .insert("Value".into(), json!("changed"));
    studio.instances[pointer]
        .properties
        .insert("Value".into(), twin_ref(&editor, models[1]));
    let conflicts = twin_align(&mut editor, &mut studio);
    assert!(
        conflicts
            .iter()
            .any(|c| c.contains("Workspace/Outside: property Value")),
        "{conflicts:?}"
    );
    assert_eq!(
        studio.instances[pointer].properties["Value"],
        twin_ref(&editor, models[1])
    );
}

fn review_snapshot(document: &SettingsBytecode) -> ProjectSnapshot {
    ProjectSnapshot {
        entries: [(
            PathBuf::from("src/Workspace/__roblox_sync_settings.renium"),
            SnapshotEntry::File(encode_settings_bytecode(document).unwrap()),
        )]
        .into_iter()
        .collect(),
    }
}
