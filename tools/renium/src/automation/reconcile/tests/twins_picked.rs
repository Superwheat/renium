//! Which of its same-named siblings an instance pairs with the first time.
use super::*;
use crate::settings::tree::DUPLICATE_REPAIR_GROUP_LIMIT;

/// A Workspace with a part of this name for each `(color, UniqueId)`.
fn twins(ids: &str, parts: &[(&str, &str, u8)]) -> SettingsBytecode {
    let mut document = twin_document();
    for (name, value, unique_id) in parts {
        let at = twin_add(
            &mut document,
            0,
            name,
            "StringValue",
            json!({"Value": value}),
        );
        document.instances[at].settings_id = format!("{ids}{at}");
        if *unique_id > 0 {
            document.instances[at].properties.insert(
                "UniqueId".into(),
                json!({"_type": "UniqueId", "value": format!("{unique_id:032x}")}),
            );
        }
    }
    document
}

/// One that is known to be another instance of the files takes no twin away
/// from a sibling that is as it, whatever both hold.
#[test]
fn a_twin_known_elsewhere_leaves_the_others_their_own() {
    let editor = twins("e", &[("Old", "x", 1), ("Twin", "x", 0), ("Twin", "y", 0)]);
    let studio = twins("s", &[("Twin", "x", 1), ("Twin", "y", 0), ("Twin", "x", 0)]);
    let resolved = pairing::twins::resolve(&editor, &studio);
    assert_eq!(resolved.partners[1..], [Some(1), Some(3), Some(2)]);
}

/// What tells two folders apart is which one of many same-named children of
/// theirs holds: a whole group of more than are searched is compared in order.
#[test]
fn twins_with_many_same_named_children_are_told_apart_by_those() {
    let document = |ids: &str, values: [&str; 2]| {
        let mut document = twin_document();
        for value in values {
            let folder = twin_add(&mut document, 0, "Box", "Folder", json!({}));
            for _ in 0..=DUPLICATE_REPAIR_GROUP_LIMIT {
                let value = json!({"Value": value});
                twin_add(&mut document, folder, "Item", "StringValue", value);
            }
        }
        for (at, row) in document.instances.iter_mut().enumerate() {
            row.settings_id = format!("{ids}{at}");
        }
        document
    };
    let editor = document("e", ["one", "two"]);
    let studio = document("s", ["two", "one"]);
    let resolved = pairing::twins::resolve(&editor, &studio);
    let second = 1 + DUPLICATE_REPAIR_GROUP_LIMIT + 2;
    assert_eq!(resolved.partners[1], Some(second));
    assert_eq!(resolved.partners[second], Some(1));
}

/// Places that differ by less than Studio saves them all match, and the one
/// that is the same to the last digit is taken, also where a sibling that
/// matches less well stands in its place.
#[test]
fn of_twins_that_all_match_the_exact_one_is_taken() {
    let place = |x: f64| {
        json!({"WorldPivot": {
            "_type": "CFrame",
            "components": [x, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
        }})
    };
    let [at, near, nearer] = [500.0, 500.000_03, 500.000_06];
    let document = |ids: &str, places: [f64; 4], marks: [&str; 2]| {
        let mut document = twin_document();
        for x in places {
            twin_add(&mut document, 0, "Twin", "Model", place(x));
        }
        // These alone keep the group from being taken in order.
        for mark in marks {
            let row = twin_add(&mut document, 0, "Twin", "Model", place(at));
            (document.instances[row].attributes).insert("Mark".into(), json!(mark));
        }
        for (at, row) in document.instances.iter_mut().enumerate() {
            row.settings_id = format!("{ids}{at}");
        }
        document
    };
    let editor = document("e", [near, at, near, at], ["a", "b"]);
    let studio = document("s", [at, nearer, nearer, nearer], ["b", "a"]);
    let resolved = pairing::twins::resolve(&editor, &studio);
    let partner = resolved.partners[1].unwrap();
    assert_eq!(
        editor.instances[partner].properties,
        studio.instances[1].properties
    );
    assert_eq!(resolved.partners[5..], [Some(6), Some(5)]);
}

/// Two groups that refer to each other are settled together, whichever of them
/// holds what tells its members apart.
#[test]
fn groups_that_refer_to_each_other_are_told_apart_by_either() {
    for marked in ["A", "B"] {
        let mut editor = twin_document();
        let groups = ["A", "B"].map(|name| {
            ["one", "two"].map(|mark| {
                let at = twin_add(&mut editor, 0, name, "ObjectValue", json!({}));
                if name == marked {
                    (editor.instances[at].attributes).insert("Mark".into(), json!(mark));
                }
                at
            })
        });
        for (from, to) in [(0, 1), (1, 0)] {
            for (from, to) in groups[from].into_iter().zip(groups[to]) {
                let reference = twin_ref(&editor, to);
                (editor.instances[from].properties).insert("Value".into(), reference);
            }
        }
        let studio = twin_observation(&editor);
        let resolved = pairing::twins::resolve(&editor, &studio);
        for (row, instance) in studio.instances.iter().enumerate() {
            let partner = resolved.partners[row].unwrap();
            let partner = &editor.instances[partner].settings_id;
            assert_eq!(
                instance.settings_id,
                format!("studio-{partner}"),
                "{marked}"
            );
            assert!(resolved.proven[row] || row == 0, "{marked}");
        }
    }
}

/// Studio may name the other one of two parts that nothing tells apart.
#[test]
fn a_reference_to_either_of_two_equal_twins_is_no_difference() {
    let document = |ids: &str, target: usize| {
        let mut document = twin_document();
        for _ in 0..2 {
            twin_add(&mut document, 0, "Twin", "Part", json!({}));
        }
        twin_add(&mut document, 0, "Pointer", "ObjectValue", json!({}));
        for (at, row) in document.instances.iter_mut().enumerate() {
            row.settings_id = format!("{ids}{at}");
        }
        let reference = twin_ref(&document, target);
        (document.instances[3].properties).insert("Value".into(), reference);
        document
    };
    let (mut editor, mut studio) = (document("e", 1), document("s", 2));
    let conflicts = twin_align(&mut editor, &mut studio);
    assert!(conflicts.is_empty(), "{conflicts:?}");
    assert_eq!(studio.instances[3].properties["Value"]["settingsId"], "e1");
}

/// Twins that only a circle of references between two groups tells apart are
/// resolved with the whole circle.
#[test]
fn a_circle_of_references_is_resolved_as_a_whole() {
    let mut editor = twin_document();
    let rows = [
        ("A", Some(0), None),
        ("A", None, Some(5)),
        ("A", None, Some(6)),
        ("A", Some(2), Some(5)),
        ("B", None, Some(5)),
        ("B", None, Some(4)),
        ("B", Some(1), Some(4)),
        ("B", None, Some(2)),
    ];
    for (name, mark, _) in rows {
        let at = twin_add(&mut editor, 0, name, "ObjectValue", json!({}));
        if let Some(mark) = mark {
            (editor.instances[at].attributes).insert("Mark".into(), json!(mark));
        }
    }
    for (at, (_, _, to)) in rows.into_iter().enumerate() {
        if let Some(to) = to {
            let reference = twin_ref(&editor, to);
            (editor.instances[at + 1].properties).insert("Value".into(), reference);
        }
    }
    let studio = twin_observation(&editor);
    let resolved = pairing::twins::resolve(&editor, &studio);
    for (row, instance) in studio.instances.iter().enumerate().skip(1) {
        let partner = &editor.instances[resolved.partners[row].unwrap()];
        assert_eq!(
            instance.settings_id,
            format!("studio-{}", partner.settings_id)
        );
        assert!(resolved.proven[row], "{}", partner.settings_id);
    }
}
