use super::*;

fn mirror_twins(studio: bool, shared_uids: bool) -> SettingsBytecode {
    let mut document = twin_document();
    for model_number in if studio { [2, 1] } else { [1, 2] } {
        let model = twin_add(&mut document, 0, "Model", "Model", json!({}));
        document.instances[model]
            .attributes
            .insert("Marker".into(), json!(model_number));
        let mut identified = vec![(model, model_number * 100)];
        for number in 1..=model_number {
            let part = twin_add(
                &mut document,
                model,
                "Part",
                "Part",
                json!({"Transparency":number as f64 / 10.0}),
            );
            identified.push((part, model_number * 100 + number));
        }
        if !studio && model_number == 2 {
            let added = twin_add(&mut document, model, "OnlyInFiles", "Folder", json!({}));
            identified.push((added, 299));
        }
        for (index, number) in identified {
            let instance = &mut document.instances[index];
            instance.settings_id = if studio && index != model {
                format!("editor:{number}")
            } else {
                format!("debug:1_{number}")
            };
            let uid = number + if studio && !shared_uids { 10000 } else { 0 };
            instance.properties.insert(
                "UniqueId".into(),
                json!({"_type":"UniqueId", "value":format!("{uid:032x}")}),
            );
        }
        let reference = twin_ref(&document, model + 1);
        let pointer = twin_add(
            &mut document,
            model,
            "Pointer",
            "ObjectValue",
            json!({"Value":reference}),
        );
        let number = model_number * 100 + 50;
        document.instances[pointer].settings_id = if studio {
            format!("editor:{number}")
        } else {
            format!("debug:1_{number}")
        };
        let uid = number + if studio && !shared_uids { 10000 } else { 0 };
        document.instances[pointer].properties.insert(
            "UniqueId".into(),
            json!({"_type":"UniqueId", "value":format!("{uid:032x}")}),
        );
    }
    document
}

#[test]
fn first_pairing_twins_package_mirror_ids_and_descendants_survive_reordering() {
    // A package mirror may carry the package source's UniqueIds, not the
    // destination's. Cover both that case and shared persistent identities.
    for shared_uids in [true, false] {
        let mut editor = mirror_twins(false, shared_uids);
        let mut studio = mirror_twins(true, shared_uids);
        let expected_ids = studio
            .instances
            .iter()
            .map(|instance| {
                persistent_identity(instance).map_or_else(
                    || "root".to_string(),
                    |id| {
                        let uid = usize::from_str_radix(id, 16).unwrap();
                        let uid = uid - if shared_uids { 0 } else { 10000 };
                        format!("debug:1_{uid}")
                    },
                )
            })
            .collect::<Vec<_>>();
        let conflicts = twin_align(&mut editor, &mut studio);
        assert!(
            conflicts.is_empty(),
            "shared_uids={shared_uids}: {conflicts:?}"
        );
        assert_eq!(editor.instances.len(), studio.instances.len() + 1);
        assert_twin_ids_unique(&studio);
        for (index, instance) in studio.instances.iter().enumerate() {
            assert_eq!(instance.settings_id, expected_ids[index]);
            let target = editor
                .instances
                .iter()
                .position(|i| i.settings_id == instance.settings_id)
                .unwrap();
            assert!(settings_instances_equal(&editor, target, &studio, index));
        }
    }
}

fn subset_twins(order: &[usize]) -> SettingsBytecode {
    let mut document = twin_document();
    for &number in order {
        let model = twin_add(&mut document, 0, "Twin", "Model", json!({}));
        let part = twin_add(
            &mut document,
            model,
            "Part",
            "Part",
            json!({"Transparency":number as f64 / 10.0}),
        );
        let reference = twin_ref(&document, part);
        twin_add(
            &mut document,
            model,
            "Pointer",
            "ObjectValue",
            json!({"Value":reference}),
        );
    }
    document
}

#[test]
fn first_pairing_twins_unequal_groups_preserve_additions_and_references() {
    let snapshot = |document: &SettingsBytecode| ProjectSnapshot {
        entries: [(
            PathBuf::from("instances/Workspace.renium"),
            SnapshotEntry::file(encode_settings_bytecode(document).unwrap()),
        )]
        .into_iter()
        .collect(),
    };
    for added_order in [[3, 2, 1], [2, 3, 1], [2, 1, 3]] {
        for added_in_editor in [false, true] {
            let smaller = subset_twins(&[1, 2]);
            let larger = subset_twins(&added_order);
            let (editor, studio) = if added_in_editor {
                (larger, smaller)
            } else {
                (smaller, larger)
            };
            let studio = twin_observation(&studio);
            let (merged, conflicts) = merge_snapshots(
                None,
                &snapshot(&editor),
                &snapshot(&studio),
                ConflictPreference::None,
            )
            .unwrap();
            assert!(
                conflicts.is_empty(),
                "{added_order:?}, added_in_editor={added_in_editor}: {conflicts:?}"
            );
            let document = settings_document(merged.entries.values().next()).unwrap();
            assert_eq!(document.instances.len(), 10);
            assert_twin_ids_unique(&document);
            for pointer in document.instances.iter().filter(|i| i.name == "Pointer") {
                let part = document
                    .instances
                    .iter()
                    .find(|i| i.name == "Part" && i.parent_index == pointer.parent_index)
                    .unwrap();
                assert_eq!(pointer.properties["Value"]["settingsId"], part.settings_id);
            }
        }
    }
}

#[test]
fn first_pairing_twins_unequal_groups_reject_changed_values_and_references() {
    for changed_reference in [false, true] {
        for added_in_editor in [false, true] {
            let smaller = subset_twins(&[1, 2]);
            let mut larger = subset_twins(&[3, 2, 1]);
            if changed_reference {
                // The second model now points outside its own subtree, to
                // the newly added model's distinguishable Part.
                let reference = twin_ref(&larger, 2);
                larger.instances[6]
                    .properties
                    .insert("Value".into(), reference);
            } else {
                larger.instances[5]
                    .properties
                    .insert("Transparency".into(), json!(0.9));
            }
            let (mut editor, studio) = if added_in_editor {
                (larger, smaller)
            } else {
                (smaller, larger)
            };
            let mut studio = twin_observation(&studio);
            let conflicts = twin_align(&mut editor, &mut studio);
            assert!(
                !conflicts.is_empty(),
                "changed_reference={changed_reference}, added_in_editor={added_in_editor}"
            );
            assert_twin_ids_unique(&studio);
            assert_eq!(editor.instances.len() + studio.instances.len(), 17);
        }
    }
}

#[test]
fn first_pairing_twins_pivot_noise_preserves_real_edit_detection() {
    let mut editor = twin_document();
    let model = twin_add(
        &mut editor,
        0,
        "Model",
        "Model",
        json!({"WorldPivot":{"_type":"CFrame", "components":[100.0, 10.0, 500.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]}}),
    );
    for (rotation, conflict) in [(8.940696716308594e-6, false), (1e-5, true)] {
        let mut studio = twin_observation(&editor);
        studio.instances[model].properties["WorldPivot"]["components"][0] = json!(100.000061);
        studio.instances[model].properties["WorldPivot"]["components"][11] = json!(1.0 + rotation);
        let conflicts = twin_align(&mut editor.clone(), &mut studio);
        assert_eq!(!conflicts.is_empty(), conflict, "{conflicts:?}");
    }
}

fn partners_by_id(editor: &SettingsBytecode, studio: &SettingsBytecode) -> Vec<(String, String)> {
    let partners = pairing::twins::resolve(editor, studio).partners;
    let named = (studio.instances.iter().zip(partners)).map(|(row, partner)| {
        let partner = partner.map(|at| editor.instances[at].settings_id.clone());
        (row.settings_id.clone(), partner.unwrap_or_default())
    });
    named.collect()
}

/// A value may differ by what a float keeps and be another twin's all the same.
#[test]
fn a_twin_with_the_very_same_value_comes_before_one_with_nearly_the_same() {
    let mut editor = twin_document();
    for value in [0.5, 0.500_000_1, 0.9] {
        let part = json!({"Transparency": value});
        twin_add(&mut editor, 0, "Pad", "Part", part);
    }
    let mut studio = editor.clone();
    for row in &mut studio.instances {
        row.settings_id = format!("studio-{}", row.settings_id);
    }
    studio.instances[1..].rotate_left(1);
    for (own, partner) in partners_by_id(&editor, &studio) {
        assert_eq!(own, format!("studio-{partner}"));
    }
}

/// Twins that refer to other twins, which refer to them: only all of them
/// together say which is which.
#[test]
fn twins_that_refer_to_each_other_pair_together() {
    let mut editor = twin_document();
    for _ in 0..2 {
        twin_add(&mut editor, 0, "Ask", "ObjectValue", json!({}));
    }
    for number in 0..2 {
        let answer = twin_add(&mut editor, 0, "Answer", "ObjectValue", json!({}));
        let tell = json!({"Value": number});
        twin_add(&mut editor, answer, "Number", "IntValue", tell);
    }
    for (from, to) in [(1, 3), (2, 5), (3, 1), (5, 2)] {
        let to = twin_ref(&editor, to);
        editor.instances[from].properties.insert("Value".into(), to);
    }
    let studio = twin_observation(&editor);
    for (own, partner) in partners_by_id(&editor, &studio) {
        assert_eq!(own, format!("studio-{partner}"));
    }
}

/// Studio writes a reference in its own way, which is no change.
#[test]
fn a_reference_to_the_same_target_is_taken_as_the_files_write_it() {
    let mut editor = twin_document();
    let target = twin_add(&mut editor, 0, "Target", "Part", json!({}));
    let holder = twin_add(&mut editor, 0, "Holder", "ObjectValue", json!({}));
    let value = twin_ref(&editor, target);
    let holder_values = &mut editor.instances[holder];
    (holder_values.properties).insert("Value".into(), value.clone());
    (holder_values.attributes).insert("Kept".into(), value);
    let mut studio = twin_observation(&editor);
    let at = |document: &SettingsBytecode, name: &str| {
        (document.instances.iter())
            .position(|row| row.name == name)
            .unwrap()
    };
    let (target, holder) = (at(&studio, "Target"), at(&studio, "Holder"));
    let written = json!({"_type": "Ref", "instanceIndex": target + 1});
    let values = &mut studio.instances[holder];
    (values.properties).insert("Value".into(), written.clone());
    (values.attributes).insert("Kept".into(), written);
    assert!(twin_align(&mut editor, &mut studio).is_empty());
    let (files, there) = (&editor.instances[2], &studio.instances[holder]);
    assert_eq!(files.properties["Value"], there.properties["Value"]);
    assert_eq!(files.attributes["Kept"], there.attributes["Kept"]);
}
