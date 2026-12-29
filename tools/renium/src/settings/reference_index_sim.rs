use super::*;
use crate::tests::support::{SimRng, settings_document, settings_instance};

fn generated(seed: u64) -> SettingsBytecode {
    let mut rng = SimRng(seed);
    let count = if seed < 2 { 2_052 } else { 4 + rng.below(35) };
    let root_name = ["Workspace", "Service", "", "Unicode-root"][rng.below(4)];
    let mut instances = vec![settings_instance("root", root_name, "Folder", None)];
    for index in 1..count {
        let id = format!("id:{index}");
        let name = if rng.below(3) == 0 {
            "duplicate".into()
        } else {
            format!("child-{index}")
        };
        let mut instance = settings_instance(&id, &name, "Part", Some(rng.below(index)));
        instance
            .properties
            .insert("Value".into(), json!(rng.below(500)));
        instances.push(instance);
    }
    if seed.is_multiple_of(2) {
        instances[1].parent_index = Some(2);
        instances[2].parent_index = Some(0);
    }
    settings_document(instances)
}

/// The path of an instance and the place of each name among its namesakes,
/// worked out from every other instance.
fn path_of(document: &SettingsBytecode, index: usize) -> (Vec<String>, Vec<usize>) {
    let rows = &document.instances;
    let above = std::iter::successors(Some(index), |row| rows[*row].parent_index);
    let mut steps = (above.map(|row| {
        let of = |row: usize| (rows[row].parent_index, &rows[row].name);
        let namesakes = (0..=row).filter(|other| of(*other) == of(row)).count();
        (rows[row].name.clone(), namesakes)
    }))
    .collect::<Vec<_>>();
    steps.reverse();
    steps.into_iter().unzip()
}

#[test]
fn a_reference_finds_the_instance_each_of_its_selectors_names() {
    for seed in 0..48 {
        let document = generated(seed);
        let lookup = document_reference_lookup(&document, true);
        let resolve = |reference: &Value| {
            resolve_ref_index(reference.as_object().unwrap(), &lookup)
                .map_err(|error| format!("{error:#}"))
        };
        let count = document.instances.len();
        let step = (count / 40).max(1);
        let paths = (0..count)
            .step_by(step)
            .map(|row| (row, path_of(&document, row)));
        for (row, (names, ordinals)) in paths.collect::<Vec<_>>() {
            let id = &document.instances[row].settings_id;
            let exact = json!({"pathSegments": names, "pathOrdinals": ordinals});
            let anew =
                json!({"settingsId": "gone", "pathSegments": names, "pathOrdinals": ordinals});
            let captured = json!({"debugId": "0_1", "settingsId": id});
            let captured_at =
                json!({"debugId": "0_1", "pathSegments": names, "pathOrdinals": ordinals});
            let earlier = json!({"settingsId": id, "pathSegments": [names[0], "renamed since"], "pathOrdinals": [1, 1]});
            let all = json!({"instanceIndex": row + 1, "settingsId": id, "pathSegments": names, "pathOrdinals": ordinals});
            for reference in [
                json!({ "settingsId": id }),
                json!({ "ref": id }),
                exact,
                anew,
                captured,
                captured_at,
                earlier,
                all,
            ] {
                assert_eq!(
                    resolve(&reference),
                    Ok(Some(row)),
                    "seed {seed}: {reference}"
                );
            }
            let mut past = ordinals.clone();
            *past.last_mut().unwrap() = count;
            let past = json!({"pathSegments": names, "pathOrdinals": past});
            assert_eq!(resolve(&past), Ok(None), "seed {seed}: {past}");
            let alike = (0..count).filter(|other| {
                document.instances[*other].name == document.instances[row].name
                    && path_of(&document, *other).0 == names
            });
            let by_names = json!({ "pathSegments": names });
            match alike.count() {
                1 => assert_eq!(resolve(&by_names), Ok(Some(row)), "seed {seed}"),
                _ => assert!(resolve(&by_names).unwrap_err().contains("ambiguous")),
            }
            let other = (row + 1) % count;
            let wrong = json!({"instanceIndex": other + 1, "settingsId": id});
            assert!(resolve(&wrong).unwrap_err().contains("disagree"));
            let gone = json!({"instanceIndex": row + 1, "settingsId": "gone"});
            assert!(resolve(&gone).unwrap_err().contains("mix"));
            let outside = json!({"pathSegments": ["Elsewhere"], "settingsId": id});
            assert_eq!(resolve(&outside), Ok(None));
        }
    }
}

#[test]
fn a_lookup_indexes_the_instances_only_for_a_reference_that_needs_it() {
    let mut document = generated(2);
    let root = document.instances[0].name.clone();
    let encoded_with = |document: &SettingsBytecode| {
        let lookup = document_reference_lookup(document, true);
        blocks::encode_with_lookup(document, &lookup, None, blocks::BLOCK_ROWS).unwrap();
        let ids = lookup.by_settings_id.get().is_some();
        (ids, lookup.named_children.get().is_some())
    };
    let mut refer = |reference: Value| {
        let target = json!({"list": [0, reference]});
        document.instances[1]
            .properties
            .insert("Target".into(), target);
        encoded_with(&document)
    };
    let by_position = json!({"_type": "Ref", "instanceIndex": 2, "settingsId": "id:1"});
    assert_eq!(refer(by_position), (false, false));
    let outside =
        json!({"_type": "Ref", "pathSegments": [format!("{root}-outside")], "settingsId": "root"});
    assert_eq!(refer(outside), (false, false));
    assert_eq!(
        refer(json!({"_type": "Ref", "settingsId": "id:1"})),
        (true, false)
    );
    assert_eq!(
        refer(json!({"_type": "Ref", "pathSegments": [root]})),
        (false, true)
    );
}
