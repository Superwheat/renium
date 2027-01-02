//! What a pull of the instances Studio named values of takes from their
//! capture, on stores encoded as a pull writes them.

use super::*;
use crate::roblox::schema::{
    PropertySchemaEntry, PropertySchemaMap, TYPE_ID_BOOL, TYPE_ID_CFRAME, TYPE_ID_NUMBER,
    TYPE_ID_REF,
};
use crate::snapshot::types::{ExportedSnapshotParts, SnapshotInstance};
use crate::tests::support::{settings_document, settings_instance, temp_dir};

fn row(
    id: &str,
    name: &str,
    class: &str,
    parent: Option<usize>,
    values: Value,
) -> SettingsBytecodeInstance {
    let mut row = settings_instance(id, name, class, parent);
    row.properties = values.as_object().cloned().unwrap_or_default();
    row
}

fn unique_id(value: &str) -> Value {
    json!({"_type": "UniqueId", "value": value})
}

/// A Workspace with its viewport camera, two parts under a folder, values
/// under the first, a decal under the second, and an animation.
fn place() -> SettingsBytecode {
    settings_document(vec![
        row(
            "ws",
            "Workspace",
            "Workspace",
            None,
            json!({"CurrentCamera": {"_type": "Ref", "settingsId": "cam"}}),
        ),
        row(
            "cam",
            "Camera",
            "Camera",
            Some(0),
            json!({"FieldOfView": 70.0}),
        ),
        row("model", "Model", "Folder", Some(0), json!({})),
        row(
            "p1",
            "P1",
            "Part",
            Some(2),
            json!({"Transparency": 0.0, "Anchored": true, "Size": [4.0, 1.0, 2.0], "UniqueId": unique_id("u1")}),
        ),
        row("tag", "Tag", "StringValue", Some(3), json!({"Value": "a"})),
        row(
            "link",
            "Link",
            "ObjectValue",
            Some(3),
            json!({"Value": {"_type": "Ref", "settingsId": "p2"}}),
        ),
        row(
            "p2",
            "P2",
            "Part",
            Some(2),
            json!({"Transparency": 0.0, "UniqueId": unique_id("u2")}),
        ),
        row(
            "anim",
            "Anim",
            "Animation",
            Some(2),
            json!({"AnimationContent": "rbxassetid://1"}),
        ),
        row(
            "decal",
            "Decal",
            "Decal",
            Some(6),
            json!({"TextureContent": "rbxassetid://2", "ColorMapContent": "rbxassetid://2", "Transparency": 0.0}),
        ),
    ])
}

fn edited(edit: impl FnOnce(&mut SettingsBytecode)) -> SettingsBytecode {
    let mut place = place();
    edit(&mut place);
    place
}

fn instance<'d>(document: &'d mut SettingsBytecode, id: &str) -> &'d mut SettingsBytecodeInstance {
    (document.instances.iter_mut())
        .find(|instance| instance.settings_id == id)
        .unwrap()
}

fn set(document: &mut SettingsBytecode, id: &str, name: &str, value: Value) {
    instance(document, id).properties.insert(name.into(), value);
}

fn encoded(document: &SettingsBytecode) -> Vec<u8> {
    encode_settings_bytecode(document).unwrap()
}

/// Studio's touch of the values `properties` of the instance `id` at `path`.
fn touched(id: &str, path: &[&str], properties: &[&str]) -> TouchedInstance {
    TouchedInstance {
        path_segments: path.iter().map(|name| name.to_string()).collect(),
        path_ordinals: vec![1; path.len()],
        kind: "values".into(),
        fields: Some(TouchedFields {
            debug_id: id.into(),
            properties: properties.iter().map(|name| name.to_string()).collect(),
            attributes: false,
            tags: false,
        }),
        ..Default::default()
    }
}

const P1: [&str; 3] = ["Workspace", "Model", "P1"];
const P2: [&str; 3] = ["Workspace", "Model", "P2"];
const TAG: [&str; 4] = ["Workspace", "Model", "P1", "Tag"];
/// The plugin's schema of `classes`, each with its properties and types.
fn plugin_schema(classes: &[(&str, &[(&str, u8)])]) -> PropertySchemaMap {
    (classes.iter())
        .map(|(class, properties)| {
            let entries = (properties.iter())
                .map(|(name, type_id)| PropertySchemaEntry {
                    name: name.to_string(),
                    type_id: *type_id,
                    enum_type: None,
                })
                .collect();
            (class.to_string(), entries)
        })
        .collect()
}

/// The plugin reads every reference, and a model's pivot.
fn schemas() -> PropertySchemaMap {
    plugin_schema(&[
        ("ObjectValue", &[("Value", TYPE_ID_REF)]),
        ("Model", &[("WorldPivot", TYPE_ID_CFRAME)]),
        (
            "Part",
            &[("Transparency", TYPE_ID_NUMBER), ("Anchored", TYPE_ID_BOOL)],
        ),
    ])
}

/// What a capture of Studio as `studio` holds takes at the instance `id`
/// where the plugin's schema is `schemas`: it and the instances under it,
/// breadth first, without the references and `Archivable`, which a native
/// capture leaves out.
fn captured_with(
    studio: &SettingsBytecode,
    id: &str,
    schemas: &PropertySchemaMap,
) -> Vec<CapturedInstance> {
    let rows = &studio.instances;
    let top = (0..rows.len())
        .find(|row| rows[*row].settings_id == id)
        .unwrap();
    let mut order = vec![(top, None)];
    let mut at = 0;
    while let Some(&(row, _)) = order.get(at) {
        let children = (0..rows.len()).filter(|child| rows[*child].parent_index == Some(row));
        order.extend(children.map(|child| (child, Some(at))));
        at += 1;
    }
    let database = rbx_reflection_database::get().unwrap();
    let classes = order.iter().map(|(row, _)| rows[*row].class_name.as_str());
    let conversions = class_conversions(database, schemas, classes);
    (order.into_iter())
        .map(|(row, parent)| {
            let row = &rows[row];
            let mut properties = row.properties.clone();
            properties.retain(|name, value| {
                name != "Archivable"
                    && !crate::settings::equivalence::reconciliation_value_contains_reference(value)
            });
            CapturedInstance {
                name: row.name.clone(),
                class_name: row.class_name.clone(),
                parent,
                values: CapturedValues {
                    properties,
                    attributes: row.attributes.clone(),
                    overlaid: conversions[&row.class_name].overlaid.clone(),
                },
            }
        })
        .collect()
}

fn pull_with(
    held: &SettingsBytecode,
    studio: &SettingsBytecode,
    entries: &[TouchedInstance],
    schemas: &PropertySchemaMap,
) -> std::result::Result<Option<Vec<u8>>, String> {
    let mut plan = StoreInstancePull::plan(&["Workspace".into()], &encoded(held), entries)?;
    let captured = (plan.roots.iter())
        .map(|root| captured_with(studio, &root.debug_id, schemas))
        .collect::<Vec<_>>();
    plan.apply(&captured, &UnlikeValues::new())
}

fn pull_over(
    held: &SettingsBytecode,
    studio: &SettingsBytecode,
    entries: &[TouchedInstance],
) -> std::result::Result<Option<Vec<u8>>, String> {
    pull_with(held, studio, entries, &schemas())
}

fn pull(
    studio: &SettingsBytecode,
    entries: &[TouchedInstance],
) -> std::result::Result<Option<Vec<u8>>, String> {
    pull_over(&place(), studio, entries)
}

#[test]
fn a_part_moved_outside_the_world_names_the_state_of_its_weld() {
    let end = |id: &str| json!({"_type": "Ref", "settingsId": id});
    let at = |y: f64| json!({"_type": "CFrame", "components": [0.0, y, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]});
    // Two parts and the weld between them, whose offset is 5.
    let model = |y: f64, weld: Value| {
        let mut values = json!({"Part0": end("p1"), "Part1": end("p2"), "CFrame0": at(5.0)});
        for (name, value) in weld.as_object().unwrap() {
            match value.is_null() {
                true => values.as_object_mut().unwrap().remove(name),
                false => values
                    .as_object_mut()
                    .unwrap()
                    .insert(name.clone(), value.clone()),
            };
        }
        encoded(&settings_document(vec![
            row("rs", "Store", "Folder", None, json!({})),
            row("p1", "P1", "Part", Some(0), json!({})),
            row("p2", "P2", "Part", Some(0), json!({"CFrame": at(y)})),
            row("weld", "Weld", "WeldConstraint", Some(1), values),
        ]))
    };
    let settled = |service: &str, before: Vec<u8>, now: Vec<u8>| {
        let mut store = TouchedStore {
            service: service.into(),
            path: PathBuf::new(),
            now: Some(now.into()),
            restructured: None,
            refers_out: false,
        };
        settles_weld_states(&before, &mut store)
            .unwrap()
            .then(|| store.now.unwrap().to_vec())
    };
    let storage = |before, now| settled("ReplicatedStorage", before, now);
    let (none, apart) = (json!({}), json!({"State": 3}));
    let moved = model(8.0, none.clone());
    assert_eq!(
        storage(model(5.0, none.clone()), moved.clone()),
        Some(model(8.0, apart.clone()))
    );
    assert_eq!(
        settled("Workspace", model(5.0, none.clone()), moved.clone()),
        Some(moved.clone())
    );
    // The part went back, or on.
    assert_eq!(
        storage(model(8.0, apart.clone()), model(5.0, apart.clone())),
        Some(model(5.0, none.clone()))
    );
    let further = model(9.0, apart.clone());
    assert_eq!(storage(model(8.0, apart), further.clone()), Some(further));
    // Studio takes the offset of a new weld from where its parts stand.
    let new = model(8.0, json!({"State": 1}));
    assert_eq!(
        storage(model(5.0, json!({"State": 1})), new.clone()),
        Some(new)
    );
    // The files moved the part, or never held the offset: Studio's is unknown.
    assert_eq!(storage(moved.clone(), model(9.0, none.clone())), None);
    assert_eq!(storage(moved.clone(), moved.clone()), Some(moved));
    let without = json!({"CFrame0": null});
    assert_eq!(
        storage(model(5.0, without.clone()), model(8.0, without)),
        None
    );
}

#[test]
fn named_values_are_written_as_a_whole_pull_writes_them() {
    let studio = edited(|place| {
        set(place, "p1", "Transparency", json!(0.5));
        set(place, "p2", "Transparency", json!(0.25));
    });
    let entries = [
        touched("p1", &P1, &["Transparency"]),
        touched("p2", &P2, &["Transparency"]),
    ];
    assert_eq!(pull(&studio, &entries), Ok(Some(encoded(&studio))));
    assert_eq!(pull(&place(), &entries), Ok(None));
    // A touched instance under another is captured with it.
    let studio = edited(|place| {
        set(place, "p1", "Transparency", json!(0.5));
        set(place, "tag", "Value", json!("b"));
    });
    let entries = [
        touched("tag", &TAG, &["Value"]),
        touched("p1", &P1, &["Transparency"]),
    ];
    let plan =
        StoreInstancePull::plan(&["Workspace".into()], &encoded(&place()), &entries).unwrap();
    assert_eq!(plan.roots.len(), 1);
    assert_eq!(plan.roots[0].debug_id, "p1");
    assert_eq!(pull(&studio, &entries), Ok(Some(encoded(&studio))));
    // What is not Archivable stays so.
    let hidden = |place: &mut SettingsBytecode| {
        set(place, "p1", "Archivable", json!(false));
        set(place, "tag", "Archivable", json!(false));
    };
    let held = edited(hidden);
    let studio = edited(|place| {
        hidden(place);
        set(place, "p1", "Transparency", json!(0.5));
    });
    let entries = [touched("p1", &P1, &["Transparency"])];
    assert_eq!(
        pull_over(&held, &studio, &entries),
        Ok(Some(encoded(&studio)))
    );
    // A value a push sent stays as the files spell it.
    let pushed = |spelled: f64, transparency: f64| {
        edited(|place| {
            set(place, "p1", "Reflectance", json!(spelled));
            set(place, "p1", "Transparency", json!(transparency));
            let attributes = &mut instance(place, "p1").attributes;
            attributes.insert("Level".into(), json!(1));
        })
    };
    let mut studio = pushed(0.123_f32.into(), 0.5);
    let attributes = &mut instance(&mut studio, "p1").attributes;
    attributes.insert("Level".into(), json!(1.0));
    let mut held = pushed(0.123, 0.0);
    set(&mut held, "p1", "Locked", json!(false));
    let mut now = pushed(0.123, 0.5);
    set(&mut now, "p1", "Locked", json!(false));
    assert_eq!(pull_over(&held, &studio, &entries), Ok(Some(encoded(&now))));
}

#[test]
fn a_push_since_the_last_pull_is_read_with_what_studio_named() {
    let entries = [touched("p1", &P1, &["Transparency"])];
    let studio = edited(|place| set(place, "p1", "Transparency", json!(0.5)));
    for (row, name, taken) in [
        (3, "Anchored", Ok(Some(encoded(&studio)))),
        (6, "Anchored", Err(SENT_ELSEWHERE.to_string())),
        (
            5,
            "Value",
            Err("the capture does not hold Value, and a push sent it".into()),
        ),
    ] {
        let mut plan =
            StoreInstancePull::plan(&["Workspace".into()], &encoded(&place()), &entries).unwrap();
        let captured = [captured_with(&studio, "p1", &schemas())];
        let sent = UnlikeValues::from([(row, [name.to_string()].into())]);
        assert_eq!(plan.apply(&captured, &sent), taken, "{name} of row {row}");
    }
    // Where a push sent what no instance tells, the services are captured.
    let file = |text: &str| Some(SnapshotEntry::file(text));
    let script = PathBuf::from("src/Workspace/Run.server.luau");
    let now = ProjectSnapshot {
        entries: PathMap::from([(script.clone(), file("return 2").unwrap())]),
    };
    let then = HeldEntries::from([(script.clone(), file("return 1"))]);
    let sent = |service: Option<&str>| {
        let of = |_: &Path| service.map(String::from);
        Sent::since(&then, &now, &mut HeldEntries::new(), of).unwrap()
    };
    assert_eq!(sent(None).files, [script.clone()].into());
    // Of a script, the pull has to have read the text.
    let sent = sent(Some("Workspace"));
    assert!(sent.files.is_empty());
    let told = |scripts: &[&PathBuf]| {
        sent.scripts_told(
            "Workspace",
            &scripts.iter().copied().cloned().collect(),
            &now,
        )
    };
    assert_eq!(told(&[&script]), Ok(()));
    assert_eq!(told(&[]), Err(SENT_ELSEWHERE.to_string()));
}

/// A place opened again gives its instances other ids, and Studio spells some
/// values as no file does.
#[test]
fn a_captured_store_that_a_pull_leaves_alone_is_not_read_again() {
    let files = edited(|place| {
        for row in &mut place.instances {
            let id = unique_id(&format!("u-{}", row.settings_id));
            row.properties.insert("UniqueId".into(), id);
        }
        set(place, "p1", "Transparency", json!(0.123));
    });
    let mut opened = files.clone();
    for row in &mut opened.instances {
        row.settings_id = format!("new-{}", row.settings_id);
    }
    for (id, name, target) in [
        ("new-ws", "CurrentCamera", "new-cam"),
        ("new-link", "Value", "new-p2"),
    ] {
        let target = json!({"_type": "Ref", "settingsId": target});
        set(&mut opened, id, name, target);
    }
    set(&mut opened, "new-p1", "Transparency", json!(0.123_f32));
    let mut edited = opened.clone();
    set(&mut edited, "new-p1", "Transparency", json!(0.5));
    let mut removed = opened.clone();
    removed.instances.pop();
    let mut reordered = opened.clone();
    let anim = reordered.instances.remove(7);
    reordered.instances.insert(3, anim);
    for row in &mut reordered.instances {
        row.parent_index = row.parent_index.map(|at| at + usize::from(at >= 3));
    }
    let cases = [
        (&opened, true),
        (&reordered, true),
        (&edited, false),
        (&removed, false),
    ];
    // A folder that the project maps has a store of its own.
    for store in [
        "instances/Workspace.renium",
        "instances/Workspace/Map.renium",
    ] {
        let store = PathBuf::from(store);
        let holds = |place: &SettingsBytecode| ProjectSnapshot {
            entries: [(store.clone(), SnapshotEntry::file(encoded(place)))].into(),
        };
        for (studio, is_left) in cases {
            let mut pulled = types::Pulled::captured(&holds(studio), &holds(&files));
            assert!(pulled.files.contains_key(&store));
            pulled.leave_alike(&holds(&files));
            assert_eq!(pulled.files.is_empty(), is_left);
        }
    }
}

/// What a pull changes in a captured store is what the alignment of the two
/// says, whatever the order and the ids Studio gives its instances.
#[test]
fn a_captured_store_is_left_alone_where_its_alignment_changes_nothing() {
    use crate::settings::equivalence::{
        SettingsAlignment, a_pull_changes, align_pulled_settings_bytes_to_reference,
    };
    type Edit = fn(&mut SettingsBytecode);
    let files = edited(|place| {
        for (at, row) in place.instances.iter_mut().enumerate() {
            if row.settings_id.len() > 3 {
                let id = unique_id(&format!("{:032x}", at + 1));
                row.properties.insert("UniqueId".into(), id);
            }
        }
        set(place, "p1", "Transparency", json!(0.123));
        let attributes = &mut instance(place, "p2").attributes;
        attributes.insert("Speed".into(), json!(3.5));
        for name in ["Twin", "Twin", "Last"] {
            let id = format!("{name}{}", place.instances.len());
            let row = row(&id, name, "Part", Some(2), json!({"Transparency": 0.25}));
            place.instances.push(row);
        }
    });
    let edits: [(&str, Edit); 15] = [
        ("nothing", |_| ()),
        ("a rounded number", |place| {
            set(place, "p1", "Transparency", json!(0.123_f32));
        }),
        ("a number", |place| {
            set(place, "p1", "Transparency", json!(0.5))
        }),
        ("the camera", |place| {
            set(place, "cam", "FieldOfView", json!(40.0))
        }),
        ("the camera's attribute", |place| {
            let camera = instance(place, "cam");
            camera.attributes.insert("Of".into(), json!("mine"));
        }),
        ("a default", |place| {
            set(place, "p2", "CastShadow", json!(true));
        }),
        ("another than the default", |place| {
            set(place, "p2", "CastShadow", json!(false));
        }),
        ("a value less", |place| {
            instance(place, "p1").properties.remove("Transparency");
        }),
        ("a reference", |place| {
            let target = json!({"_type": "Ref", "settingsId": "p1"});
            set(place, "link", "Value", target);
        }),
        ("an attribute", |place| {
            let attributes = &mut instance(place, "p2").attributes;
            attributes.insert("Speed".into(), json!(4.5));
        }),
        ("another attribute", |place| {
            let attributes = &mut instance(place, "p2").attributes;
            attributes.insert("Slow".into(), json!(true));
        }),
        ("a UniqueId", |place| {
            set(place, "model", "UniqueId", unique_id(&"b".repeat(32)));
        }),
        ("a name", |place| instance(place, "p2").name = "P3".into()),
        ("a twin", |place| {
            let twin = (place.instances.iter()).position(|row| row.name == "Twin");
            let values = &mut place.instances[twin.unwrap()].properties;
            values.insert("Transparency".into(), json!(0.75));
        }),
        ("a parent", |place| {
            instance(place, "tag").parent_index = Some(0);
        }),
    ];
    let mut left = Vec::new();
    for (what, edit) in edits {
        let mut edited = files.clone();
        edit(&mut edited);
        let last = edited.instances.len() - 1;
        for (order, moved) in [
            ("same", None),
            ("other", Some(3)),
            ("twins", Some(last - 1)),
        ] {
            let mut studio = edited.clone();
            if let Some(at) = moved {
                let row = studio.instances.pop().unwrap();
                studio.instances.insert(at, row);
                for row in &mut studio.instances {
                    row.parent_index = row.parent_index.map(|to| to + usize::from(to >= at));
                }
            }
            for ids in ["same", "other"] {
                if ids == "other" {
                    let given = |id: &str| format!("new-{id}");
                    for row in &mut studio.instances {
                        row.settings_id = given(&row.settings_id);
                        for value in row.properties.values_mut() {
                            if let Some(id) = value.get("settingsId").and_then(Value::as_str) {
                                *value = json!({"_type": "Ref", "settingsId": given(id)});
                            }
                        }
                    }
                }
                let [files, studio] = [&files, &studio].map(encoded);
                let changes = a_pull_changes("Workspace", &files, &studio).unwrap();
                let aligned = align_pulled_settings_bytes_to_reference(&files, &studio).unwrap();
                assert_eq!(
                    changes.is_none(),
                    matches!(aligned, SettingsAlignment::Equivalent),
                    "{what}, {order} order, {ids} ids: {changes:?}"
                );
                if changes.is_none() && !left.contains(&what) {
                    left.push(what);
                }
            }
        }
    }
    let alike = [
        "nothing",
        "a rounded number",
        "the camera",
        "the camera's attribute",
        "a default",
    ];
    assert_eq!(left, alike);
}

/// A Workspace with `count` parts of one name.
fn namesakes(count: usize, values: impl Fn(usize) -> Value) -> SettingsBytecode {
    let mut rows = vec![row("ws", "Workspace", "Workspace", None, json!({}))];
    rows.extend((0..count).map(|at| row(&format!("p{at}"), "P", "Part", Some(0), values(at))));
    settings_document(rows)
}

/// As a place opened anew has it: its instances under other ids.
fn opened(place: &SettingsBytecode) -> SettingsBytecode {
    let mut opened = place.clone();
    for row in &mut opened.instances {
        row.settings_id = format!("new-{}", row.settings_id);
    }
    opened
}

/// Studio fills values in while it opens a place, so its store has other
/// blocks than the files' with the same instances at the same places.
#[test]
fn a_store_with_values_studio_filled_in_takes_the_files_ids() {
    let files = namesakes(
        3_000,
        |at| json!({"UniqueId": unique_id(&format!("{at:032x}"))}),
    );
    let mut studio = opened(&files);
    for (at, row) in studio.instances.iter_mut().enumerate().skip(1) {
        let filled = json!(format!("{at:0>64}").repeat(4));
        row.properties.insert("CollisionGroup".into(), filled);
    }
    let store = PathBuf::from("instances/Workspace.renium");
    let holds = |place: &SettingsBytecode| ProjectSnapshot {
        entries: [(store.clone(), SnapshotEntry::file(encoded(place)))].into(),
    };
    let none = (|_: &Path| None, |_: &Path| None);
    let aligned = unlike_rows::with_the_files_ids(&holds(&files), &holds(&studio), none);
    let aligned = merge::settings_document(aligned.entries.get(&store)).unwrap();
    let ids = |place: &SettingsBytecode| unlike_rows::ids_of(place);
    assert!(ids(&aligned) == ids(&files));
}

/// Same-named siblings without a UniqueId are told by what they hold.
#[test]
fn siblings_told_by_their_values_alone_have_an_order() {
    let files = namesakes(3, |at| json!({"Transparency": at as f64 / 4.0}));
    let same = opened(&files);
    let mut turned = same.clone();
    turned.instances.swap(1, 2);
    let order = |studio: &SettingsBytecode| {
        studio_order::order_of_copies(&encoded(&files), &encoded(studio)).unwrap()
    };
    assert!(order(&same).is_none());
    assert!(order(&turned).is_some());
}

/// What Studio removed is left alone where siblings of other names stand in
/// another order there, as after a push that put one between others.
#[test]
fn a_removal_beside_siblings_of_other_names_in_another_order_is_left_alone() {
    let is_left = |of_one_name: bool| {
        let mut files = namesakes(6, |at| json!({"Transparency": at as f64 / 8.0}));
        if !of_one_name {
            // The two behind them stand as they did.
            for (at, row) in files.instances.iter_mut().enumerate().take(5).skip(1) {
                row.name = format!("Part{at}");
            }
        }
        let mut studio = files.clone();
        studio.instances.remove(4);
        studio.instances.swap(1, 2);
        let store = PathBuf::from("instances/Workspace.renium");
        let file = |place: &SettingsBytecode| SnapshotEntry::file(encoded(place));
        let moved = HeldEntries::from([(store.clone(), Some(file(&files)))]);
        let mut studio = ProjectSnapshot {
            entries: [(store, file(&studio))].into(),
        };
        let left = LeftAlone::default().since(&moved, &mut studio, |_| false, |_, _| true);
        left.unwrap().is_some()
    };
    assert!(is_left(false) && !is_left(true));
}

/// Studio may fill a value in that the files hold for a namesake, may leave
/// one out, and may have the namesakes in another order: one is never taken
/// for another whose value it lacks and a third shows, nor two for edited ones.
#[test]
fn namesakes_with_filled_in_values_are_told_apart() {
    use crate::settings::equivalence::ids_told_in_order;

    let value = |held: Option<usize>| match held {
        Some(held) => json!({"Transparency": held as f64 / 4.0}),
        None => json!({}),
    };
    let orders = [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ];
    for case in 0..6 * 6 * 6 {
        let sides = [1, 6, 36].map(|step| {
            let held = (case / step % 3 > 0).then_some(case / step % 3);
            match (case / step % 6 > 2, held) {
                (true, None) => (None, Some(1)),
                (true, _) => (held, None),
                (false, _) => (held, held),
            }
        });
        let (held, filled) = (sides.map(|(held, _)| held), sides.map(|(_, filled)| filled));
        let fills = sides.contains(&(None, Some(1)));
        let leaves_out = held
            .iter()
            .zip(filled)
            .any(|(held, now)| held.is_some() && now.is_none());
        let files = namesakes(3, |at| value(held[at]));
        for order in orders {
            let studio = opened(&namesakes(3, |at| value(filled[order[at]])));
            let ids = ids_told_in_order(&encoded(&files), &encoded(&studio)).unwrap();
            let told = ids.is_some() || order != orders[0] || fills && leaves_out;
            assert!(told, "{held:?} {filled:?}");
            let pairs = ids.iter().flatten().skip(1).enumerate();
            let pairs = pairs.map(|(at, id)| {
                let of_files = held[id[1..].parse::<usize>().unwrap()];
                (of_files, filled[order[at]])
            });
            let pairs = pairs.collect::<Vec<_>>();
            let unlike = pairs.iter().filter(|(of_files, now)| of_files != now);
            let unlike = unlike.collect::<Vec<_>>();
            let edited =
                |pair: &&(Option<usize>, Option<usize>)| pair.0.is_some() && pair.1.is_some();
            let swapped = |pair: &&(Option<usize>, Option<usize>)| {
                pair.0.is_some() && pairs.contains(&(None, pair.0))
            };
            assert!(
                unlike.len() < 2 || !unlike.iter().any(|pair| edited(pair) || swapped(pair)),
                "{held:?} {filled:?} {order:?} {ids:?}"
            );
        }
    }
}

/// A place just opened lacks a value that the files state for several of one
/// name, as they do of a default: their order still pairs them.
#[test]
fn a_value_studio_leaves_out_of_all_namesakes_tells_none_apart() {
    use crate::settings::equivalence::ids_told_in_order;

    let files = namesakes(
        4,
        |at| json!({"Anchored": false, "Transparency": at as f64 / 8.0}),
    );
    let mut studio = opened(&files);
    for row in &mut studio.instances[1..] {
        row.properties.remove("Anchored");
        row.properties.insert("CastShadow".into(), json!(true));
    }
    let ids = ids_told_in_order(&encoded(&files), &encoded(&studio)).unwrap();
    assert_eq!(ids.unwrap(), ["ws", "p0", "p1", "p2", "p3"]);
    studio.instances[2].properties["Transparency"] = json!(0.9);
    let ids = ids_told_in_order(&encoded(&files), &encoded(&studio)).unwrap();
    assert_eq!(ids.unwrap(), ["ws", "p0", "p1", "p2", "p3"]);
    studio.instances[3].properties["Transparency"] = json!(0.8);
    let ids = ids_told_in_order(&encoded(&files), &encoded(&studio)).unwrap();
    assert_eq!(ids, None);
}

/// What names one of two namesakes that hold the same tells which it is.
#[test]
fn a_reference_tells_namesakes_of_an_opened_place() {
    let named = |id: &str| json!({"Value": {"_type": "Ref", "settingsId": id}});
    let mut files = namesakes(2, |_| json!({}));
    files
        .instances
        .push(row("v", "V", "ObjectValue", Some(0), named("p1")));
    let mut studio = opened(&files);
    studio.instances[3].properties = named("new-p0").as_object().unwrap().clone();
    let ids = unlike_rows::ids_under(&encoded(&files), &encoded(&studio)).unwrap();
    assert_eq!(ids.unwrap(), ["ws", "p1", "p0", "v"]);
}

/// A capture has a folder for every service, and Git keeps no empty one. It
/// also gives the scripts of a project on Windows other line ends.
#[test]
fn an_empty_folder_or_other_line_ends_have_no_service_read_again() {
    let text = |text: &str| Some(SnapshotEntry::file(text.as_bytes().to_vec()));
    let folder = || Some(SnapshotEntry::Directory);
    let script = "src/ServerStorage/Own.luau";
    for (path, studio, files, is_left) in [
        ("src/ServerStorage", folder(), None, true),
        ("src/ServerStorage", None, folder(), true),
        (script, text("return 1\n"), text("return 1\r\n"), true),
        (script, text("return 1\n"), text("return 2\r\n"), false),
        (script, text("return 1"), text("return 1\n"), false),
        (script, text("return 1\n"), None, false),
        (script, None, text("return 1\n"), false),
    ] {
        let holds = |entry: Option<SnapshotEntry>| ProjectSnapshot {
            entries: entry
                .map(|entry| (PathBuf::from(path), entry))
                .into_iter()
                .collect(),
        };
        let files = holds(files);
        let mut pulled = types::Pulled::captured(&holds(studio), &files);
        assert_eq!(pulled.files.len(), 1);
        pulled.leave_alike(&files);
        assert_eq!(pulled.files.is_empty(), is_left, "{path}");
    }
}

#[test]
fn a_difference_studio_did_not_name_falls_back() {
    let p1 = [touched("p1", &P1, &["Transparency"])];
    let studio = edited(|place| {
        set(place, "p1", "Transparency", json!(0.5));
        set(place, "p1", "Anchored", json!(false));
    });
    assert_eq!(
        pull(&studio, &p1),
        Err("Anchored differs where Studio named no change".into())
    );
    let studio = edited(|place| {
        set(place, "p1", "Transparency", json!(0.5));
        set(place, "tag", "Value", json!("b"));
    });
    assert_eq!(
        pull(&studio, &p1),
        Err("Value differs where Studio named no change".into())
    );
    // The bounds of the meshes in a model are Studio's to keep up to date.
    let studio = edited(|place| {
        set(place, "p1", "Transparency", json!(0.5));
        set(place, "p1", "ModelMeshSize", json!([4.0, 1.0, 2.0]));
    });
    assert_eq!(pull(&studio, &p1), Ok(Some(encoded(&studio))));
    // A UniqueId is never Studio's to change.
    let studio = edited(|place| set(place, "p1", "UniqueId", unique_id("u9")));
    assert_eq!(
        pull(&studio, &[touched("p1", &P1, &["UniqueId"])]),
        Err("UniqueId differs where Studio named no change".into())
    );
    // An instance Studio added under a touched one.
    let studio = edited(|place| {
        set(place, "p1", "Transparency", json!(0.5));
        (place.instances).push(row("new", "New", "Folder", Some(3), json!({})));
    });
    assert_eq!(
        pull(&studio, &p1),
        Err("a captured instance holds other children than stored".into())
    );
    // An instance Studio removed from under a touched one.
    let studio = edited(|place| {
        set(place, "p1", "Transparency", json!(0.5));
        place.instances.remove(4);
        for instance in &mut place.instances {
            if let Some(parent) = instance.parent_index.filter(|parent| *parent > 4) {
                instance.parent_index = Some(parent - 1);
            }
        }
    });
    assert_eq!(
        pull(&studio, &p1),
        Err("a captured instance holds other children than stored".into())
    );
}

#[test]
fn voxels_are_pulled_with_the_shapes_studio_makes_of_them() {
    let with_terrain = |voxels: &str, shapes: &str| {
        edited(|place| {
            let grid = |bytes: &str| json!({"_type": "BinaryString", "base64": bytes});
            let grids = json!({"SmoothGrid": grid(voxels), "PhysicsGrid": grid(shapes)});
            (place.instances).push(row("terrain", "Terrain", "Terrain", Some(0), grids));
        })
    };
    let held = with_terrain("AQU=", "AgM=");
    let of_terrain =
        |properties: &[&str]| [touched("terrain", &["Workspace", "Terrain"], properties)];
    let dug = with_terrain("AQUB", "AgMB");
    let pulled = pull_over(&held, &dug, &of_terrain(&["SmoothGrid"]));
    assert_eq!(pulled, Ok(Some(encoded(&dug))));
    let shapes_alone = with_terrain("AQU=", "AgMB");
    assert_eq!(
        pull_over(&held, &shapes_alone, &of_terrain(&["WaterColor"])),
        Err("PhysicsGrid differs where Studio named no change".into())
    );
}

#[test]
fn a_touch_a_pull_of_instances_cannot_take_falls_back() {
    let roots = |held: &SettingsBytecode, entries: &[TouchedInstance]| {
        StoreInstancePull::plan(&["Workspace".into()], &encoded(held), entries)
            .map(|plan| plan.roots.len())
    };
    let place = place();
    // A pull keeps the stored viewport camera, and so does this one.
    let camera = touched("cam", &["Workspace", "Camera"], &["FieldOfView"]);
    assert_eq!(roots(&place, &[camera]), Ok(0));
    assert_eq!(pull(&place, &[]), Ok(None));
    for (entry, reason) in [
        (touched("p1", &P1, &["Name"]), "Name changed"),
        (touched("p1", &P1, &["source"]), "source changed"),
        (touched("p1", &P1, &["Archivable"]), "Archivable changed"),
        (
            touched("lock", &["Workspace", "__Renium_SessionLock"], &[]),
            "the session lock changed",
        ),
        (
            touched("ws", &["Workspace"], &["Gravity"]),
            "the instance of a store itself changed",
        ),
        (
            touched("x", &["Workspace", "Gone"], &["Value"]),
            "a touched instance is none the store holds",
        ),
    ] {
        assert_eq!(roots(&place, &[entry]), Err(reason.into()));
    }
    let mut unnamed = touched("p1", &P1, &[]);
    unnamed.fields = None;
    assert_eq!(
        roots(&place, &[unnamed]),
        Err("an instance changed that Studio named nothing of".into())
    );
    assert_eq!(
        roots(&place, &[touched("p1", &P1, &[]), touched("p1", &P1, &[])]),
        Err("two touched instances stand at one path".into())
    );
    assert_eq!(
        StoreInstancePull::plan(&["MaterialService".into()], &encoded(&place), &[]).err(),
        Some("MaterialService keeps a stored value no capture holds".into())
    );
    let model = [touched("model", &["Workspace", "Model"], &[])];
    let camera_inside = edited(|place| {
        set(
            place,
            "ws",
            "CurrentCamera",
            json!({"_type": "Ref", "settingsId": "view"}),
        );
        (place.instances).push(row("view", "View", "Camera", Some(2), json!({})));
    });
    assert_eq!(
        roots(&camera_inside, &model),
        Err("a Camera stands under a touched instance".into())
    );
    // One of two of a name that stands above more than the limit; one alone is
    // read by itself.
    let crowded = |extra: usize| {
        edited(|place| {
            for index in 0..extra {
                let name = format!("V{index}");
                (place.instances).push(row(&name, &name, "Folder", Some(2), json!({})));
            }
        })
    };
    let limit = most_captured(0);
    let twin = |extra: usize| {
        let mut crowded = crowded(extra);
        (crowded.instances).push(row("twin", "Model", "Model", Some(0), json!({})));
        crowded
    };
    assert_eq!(roots(&twin(limit - 7), &model), Ok(1));
    assert_eq!(
        roots(&twin(limit - 6), &model),
        Err(format!(
            "more than {limit} stored instances stand under the touched ones"
        ))
    );
    assert_eq!(roots(&crowded(limit), &model), Ok(1));
    // Its namesakes are not captured with it.
    let mut many = crowded(1);
    for index in 0..limit {
        let model = many.instances.len();
        let (id, inside) = (format!("m{index}"), format!("i{index}"));
        (many.instances).push(row(&id, "Model", "Model", Some(0), json!({})));
        (many.instances).push(row(&inside, "Inside", "Folder", Some(model), json!({})));
    }
    assert_eq!(roots(&many, &model), Ok(1));
}

#[test]
fn an_instance_above_many_others_is_read_by_itself() {
    let many = |edit: &dyn Fn(&mut SettingsBytecode)| {
        edited(|place| {
            set(place, "model", "UniqueId", unique_id("u3"));
            set(place, "model", "HistoryId", unique_id("h3"));
            for index in 0..TAKEN_WITH {
                let name = format!("V{index}");
                (place.instances).push(row(&name, &name, "Folder", Some(2), json!({})));
            }
            edit(place);
        })
    };
    const MODEL: [&str; 2] = ["Workspace", "Model"];
    let held = many(&|_| {});
    let with_attributes = |id: &str, path: &[&str], properties: &[&str]| {
        let mut entry = touched(id, path, properties);
        entry.fields.as_mut().unwrap().attributes = true;
        entry
    };
    let entries = [
        with_attributes("model", &MODEL, &[]),
        touched("p1", &P1, &["Transparency"]),
        touched("tag", &TAG, &["Value"]),
    ];
    let pull = |studio: &SettingsBytecode| {
        let mut plan = StoreInstancePull::plan(&["Workspace".into()], &encoded(&held), &entries)?;
        let roots = (plan.roots.iter())
            .map(|root| (root.debug_id.as_str(), root.alone))
            .collect::<Vec<_>>();
        assert_eq!(roots, [("model", true), ("p1", false)]);
        assert_eq!(plan.classes_alone().collect::<Vec<_>>(), ["Folder"]);
        let mut captured = (plan.roots.iter())
            .map(|root| captured_with(studio, &root.debug_id, &schemas()))
            .collect::<Vec<_>>();
        captured[0].truncate(1);
        let ids = json!({"UniqueId": unique_id("u9"), "HistoryId": unique_id("h9")});
        let copy = &mut captured[0][0];
        (copy.values.properties).extend(ids.as_object().cloned().unwrap());
        copy.name = "1".into();
        copy.is_copy_of("Model");
        plan.apply(&captured, &UnlikeValues::new())
    };
    let studio = many(&|place| {
        (instance(place, "model").attributes).insert("Kind".into(), json!("a"));
        set(place, "p1", "Transparency", json!(0.5));
        set(place, "tag", "Value", json!("b"));
    });
    assert_eq!(pull(&studio), Ok(Some(encoded(&studio))));
    assert_eq!(pull(&held), Ok(None));
    let unnamed = many(&|place| set(place, "model", "Capabilities", json!(3)));
    assert_eq!(
        pull(&unnamed),
        Err("Capabilities differs where Studio named no change".into())
    );

    // What changed since the proof below it is in no capture.
    let plan = StoreInstancePull::plan(&["Workspace".into()], &encoded(&held), &entries).unwrap();
    assert!(plan.holds(&with_attributes("model", &MODEL, &[])));
    assert!(plan.holds(&touched("tag", &TAG, &["Value"])));
    assert!(!plan.holds(&touched("p2", &P2, &["Transparency"])));

    // A link to a package is no part of what a copy holds.
    let packaged = many(&|place| {
        (place.instances).push(row("pl", "PackageLink", "PackageLink", Some(2), json!({})));
    });
    let planned = StoreInstancePull::plan(&["Workspace".into()], &encoded(&packaged), &entries);
    assert_eq!(
        planned.err(),
        Some("a PackageLink stands under a touched instance".into())
    );
}

#[test]
fn a_script_edited_in_studio_writes_its_file_alone() {
    const CODE: [&str; 3] = ["Workspace", "Model", "Code"];
    let scripted = |class: &str, values: Value| {
        let place = edited(|place| {
            (place.instances).push(row("code", "Code", class, Some(2), values));
        });
        decode_settings_bytecode(&encoded(&place)).unwrap()
    };
    let store = Path::new("src/Workspace").join("__roblox_sync_settings.renium");
    let files = |file: &str, text: &str, document: &SettingsBytecode| ProjectSnapshot {
        entries: PathMap::from([
            (store.clone(), SnapshotEntry::file(encoded(document))),
            (file.into(), SnapshotEntry::file(text)),
        ]),
    };
    let edit = || touched("code", &CODE, &["Source"]);
    let written_by = |held: &ProjectSnapshot,
                      document: &SettingsBytecode,
                      (entry, roots): (TouchedInstance, usize),
                      text: Option<&str>| {
        let mut plan =
            StoreInstancePull::plan(&["Workspace".into()], &encoded(document), &[entry])?;
        assert_eq!(plan.roots.len(), roots);
        let captured = (plan.roots.iter())
            .map(|root| captured_with(document, &root.debug_id, &schemas()))
            .collect::<Vec<_>>();
        let texts = vec![text.map(str::to_string)];
        let mut told = BTreeSet::new();
        let sent = (&UnlikeValues::new(), &mut told);
        plan.files((held, &store), (&captured, texts), sent)
            .map(|files| {
                (files.into_iter())
                    .map(|file| {
                        (
                            file.path,
                            String::from_utf8(file.now.unwrap().into()).unwrap(),
                        )
                    })
                    .collect::<Vec<_>>()
            })
    };
    let written = |held: &ProjectSnapshot, document: &SettingsBytecode, text: Option<&str>| {
        let written = written_by(held, document, (edit(), 0), text);
        let mut entry = edit();
        entry.fields.as_mut().unwrap().attributes = true;
        assert_eq!(written_by(held, document, (entry, 1), text), written);
        written
    };
    let client = json!({"RunContext": {"_type": "EnumItem", "enumType": "Enum.RunContext", "name": "Client"}});
    for (class, values, file) in [
        ("ModuleScript", json!({}), "src/Workspace/Model/Code.luau"),
        (
            "ModuleScript",
            json!({}),
            "src/Workspace/Model/Code/init.luau",
        ),
        ("Script", client, "src/Workspace/Model/Code.run-client.luau"),
    ] {
        let document = scripted(class, values);
        let held = files(file, "return 1\r\n", &document);
        let now = written(&held, &document, Some("return 2\n"));
        assert_eq!(now, Ok(vec![(file.into(), "return 2\n".into())]));
        assert_eq!(written(&held, &document, Some("return 1\n")), Ok(vec![]));
        assert_eq!(
            written(&held, &document, None),
            Err("the text of a script did not read".into())
        );
    }
    let module = scripted("ModuleScript", json!({}));
    assert_eq!(
        written(&files("src/Other.luau", "", &module), &module, Some("")),
        Err("a script has no file".into())
    );
    // Of two of one name the capture says which it is.
    let mut twins = scripted("ModuleScript", json!({"UniqueId": unique_id("u3")}));
    let twin = json!({"UniqueId": unique_id("u4")});
    (twins.instances).push(row("twin", "Code", "ModuleScript", Some(2), twin));
    let held = files("src/Workspace/Model/Code_2.luau", "", &twins);
    let twin = || touched("twin", &CODE, &["Source"]);
    let file = PathBuf::from("src/Workspace/Model/Code_2.luau");
    assert_eq!(
        written_by(&held, &twins, (twin(), 1), Some("return 2")),
        Ok(vec![(file, "return 2".into())])
    );

    // What changed since the proof is in a text read after it.
    let holds = |known: TouchedInstance, since: TouchedInstance| {
        let mut plan =
            StoreInstancePull::plan(&["Workspace".into()], &encoded(&module), &[known]).unwrap();
        plan.holds(&since) && plan.name_since(&[since]).is_ok()
    };
    let attribute = || {
        let mut entry = touched("code", &CODE, &[]);
        entry.fields.as_mut().unwrap().attributes = true;
        entry
    };
    assert!(holds(edit(), edit()));
    assert!(!holds(edit(), attribute()));
    assert!(!holds(attribute(), edit()));
    assert!(!holds(edit(), touched("code", &CODE, &[])));
}

#[test]
fn a_change_since_the_proof_is_inside_only_under_what_the_pull_captures() {
    let plan = StoreInstancePull::plan(
        &["Workspace".into()],
        &encoded(&place()),
        &[touched("p1", &P1, &["Transparency"])],
    )
    .unwrap();
    let pulls = [&plan];
    let premise = |services: &[&str], entries: Option<Vec<TouchedInstance>>| {
        let now = ProofScope::Services {
            services: services.iter().map(|service| service.to_string()).collect(),
            touched: BTreeMap::from([("Workspace".to_string(), entries)]),
            values_only: BTreeSet::new(),
        };
        instance_premise(&now, &pulls)
    };
    let inside = |entry: TouchedInstance| premise(&["Workspace"], Some(vec![entry]));
    assert_eq!(
        inside(touched("p1", &P1, &["Anchored"])),
        ScopedPremise::Inside
    );
    assert_eq!(
        inside(touched("tag", &TAG, &["Value"])),
        ScopedPremise::Inside
    );
    let camera = touched("cam", &["Workspace", "Camera"], &["CFrame"]);
    assert_eq!(inside(camera), ScopedPremise::Inside);
    assert_eq!(
        inside(touched("p2", &P2, &["Transparency"])),
        ScopedPremise::False
    );
    assert_eq!(
        inside(touched("tag", &TAG, &["Name"])),
        ScopedPremise::False
    );
    let mut elsewhere = touched("tag", &TAG, &["Value"]);
    elsewhere.path_ordinals[2] = 2;
    assert_eq!(inside(elsewhere), ScopedPremise::False);
    let mut children = touched("p1", &P1, &[]);
    children.kind = "children".into();
    assert_eq!(inside(children), ScopedPremise::False);
    let mut unnamed = touched("tag", &TAG, &["Value"]);
    unnamed.fields = None;
    assert_eq!(inside(unnamed), ScopedPremise::False);
    assert_eq!(premise(&["Workspace"], None), ScopedPremise::False);
    let tag = Some(vec![touched("tag", &TAG, &["Value"])]);
    assert_eq!(
        premise(&["Lighting", "Workspace"], tag),
        ScopedPremise::False
    );
    assert_eq!(
        instance_premise(&ProofScope::Unknown("ended".into()), &pulls),
        ScopedPremise::False
    );
}

/// Y leaves the folder A, the first of the two X leaves it and comes back,
/// and N comes to it.
#[test]
fn what_came_or_moved_disturbs_no_other_row() {
    use crate::automation::reconcile::structure_pull::{CapturedRows, StructurePull};
    let instance = |number: usize, name: &str, class: &str, parent, mut values: Value| {
        values["UniqueId"] = unique_id(&format!("u{number}"));
        row(&number.to_string(), name, class, parent, values)
    };
    let part = |number, name, parent| instance(number, name, "Part", parent, json!({}));
    let elsewhere = json!({"_type": "Ref", "pathSegments": ["Lighting", "Sky"]});
    let held = encoded(&settings_document(vec![
        instance(1, "Workspace", "Workspace", None, json!({})),
        instance(2, "A", "Folder", Some(0), json!({})),
        part(3, "X", Some(1)),
        part(4, "X", Some(1)),
        part(5, "Y", Some(1)),
        instance(6, "B", "Folder", Some(0), json!({"Value": elsewhere})),
        part(7, "Z", Some(5)),
    ]));
    let entry = |kind: &str, path: &[&str]| TouchedInstance {
        kind: kind.into(),
        fields: None,
        ..touched("", path, &[])
    };
    let debug_ids = |kind, number: u64| TouchedInstance {
        debug_ids: vec![format!("0_{number}")],
        ..entry(kind, &["Workspace"])
    };
    let arrived = |name, number: u64, arrived| TouchedInstance {
        place: Some(TouchedPlace {
            debug_id: format!("0_{number}"),
            parent_debug_id: "0_2".into(),
            arrived: Some(arrived),
        }),
        ..entry("subtree", &["Workspace", "A", name])
    };
    let known = |numbers: &[u64]| numbers.iter().map(|n| Some(format!("u{n}"))).collect();
    let target = ["Workspace".to_string()];
    let refers_out = std::cell::Cell::new(false);
    let pull_of = |entries: &[TouchedInstance], rows, for_files| {
        let mut plan = StructurePull::plan(&target, &held, entries, &known).unwrap();
        let references = plan.references().unwrap();
        let captured = CapturedRows {
            rows,
            outside: vec![7],
            texts: Vec::new(),
            alone: Vec::new(),
        };
        let taken = plan.apply(captured, &known, (&references, None, for_files), None)?;
        refers_out.set(taken.refers_out);
        let (bytes, _) = taken.store.unwrap();
        let rows = decode_settings_bytecode(&bytes).unwrap().instances;
        let ids = rows.iter().map(|row| row.settings_id.as_str());
        Ok(ids.collect::<Vec<_>>().join(" "))
    };
    let pull_told = |told: TouchedInstance, new: SettingsBytecodeInstance, for_files| {
        let entries = [
            debug_ids("came", 8),
            debug_ids("gone", 5),
            told,
            arrived("X", 3, 1),
        ];
        let rows = vec![(8, None, new), (3, None, part(3, "X", None))];
        pull_of(&entries, rows, for_files)
    };
    let pull = |new, for_files| pull_told(arrived("N", 8, 2), new, for_files);
    for (value, out) in [
        (json!({"_type": "Ref", "instanceIndex": 2}), false),
        (elsewhere, true),
    ] {
        let new = instance(8, "N", "ObjectValue", None, json!({"Value": value}));
        pull(new, true).unwrap();
        assert_eq!(refers_out.get(), out);
    }
    for for_files in [true, false] {
        let pulled = pull(part(8, "N", None), for_files);
        assert_eq!(pulled, Ok("1 2 8 4 6 7 3".into()));
    }
    let beside = json!({"Part1": {"_type": "Ref", "instanceIndex": 4}});
    assert_eq!(
        pull(instance(8, "N", "Weld", None, beside), true),
        Err("a new joint holds instances beside the captured ones".to_string())
    );
    let out_of_the_removed = [debug_ids("gone", 6), arrived("Z", 7, 1)];
    for for_files in [true, false] {
        let rows = vec![(7, None, part(7, "Z", None))];
        let pulled = pull_of(&out_of_the_removed, rows, for_files);
        assert_eq!(pulled, Ok("1 2 3 4 5 7".into()));
    }
    let values = touched("0_8", &["Workspace", "A", "N"], &["Transparency"]);
    assert_eq!(
        pull_told(values, part(8, "N", None), true),
        Err("Studio does not say where a captured instance stands".to_string())
    );

    let refers = |name: &str, id: &str| {
        let mut properties = Map::new();
        let path = ["Workspace", "other"];
        properties.insert(
            name.into(),
            json!({"_type": "Ref", "debugId": id, "pathSegments": path}),
        );
        properties
    };
    let exported = |at, class: &str, properties| SnapshotInstance {
        name: class.into(),
        class_name: class.into(),
        properties,
        debug_id: Some(format!("0_{at}")),
        instance_index: Some(at),
        parent_index: (at > 1).then_some(1),
        ..Default::default()
    };
    let captured = CapturedRows::of(
        "Workspace",
        ExportedSnapshotParts {
            class_defaults: json!({}),
            instances: vec![
                exported(1, "Workspace", refers("CurrentCamera", "0_9")),
                exported(2, "ObjectValue", refers("Value", "0_7")),
            ],
            native_properties_by_instance: None,
            unread_root_fields: Vec::new(),
            open_root_fields: Vec::new(),
        },
    )
    .unwrap();
    assert_eq!((captured.rows.len(), captured.outside), (1, vec![7]));
}

/// A pull reads of the scripts beside a new one only the run context, by which
/// the sourcemap names their files. What an instance read by itself refers to
/// stays that as the rows before it go.
#[test]
fn what_stands_beside_keeps_its_file_and_what_it_refers_to() {
    use crate::automation::reconcile::structure_pull::{CapturedRows, StructurePull};
    let instance = |number: usize, name: &str, class: &str, parent, mut values: Value| {
        values["UniqueId"] = unique_id(&format!("u{number}"));
        row(&number.to_string(), name, class, parent, values)
    };
    let client = json!({"_type": "EnumItem", "enumType": "Enum.RunContext", "name": "Client"});
    let last = 6 + TAKEN_WITH;
    let wheel = json!({"_type": "Ref", "instanceIndex": last});
    let mut rows = vec![
        instance(1, "Workspace", "Workspace", None, json!({})),
        instance(2, "Old", "Part", Some(0), json!({})),
        instance(3, "A", "Folder", Some(0), json!({})),
        instance(4, "Run", "Script", Some(2), json!({"RunContext": client})),
        instance(5, "Car", "Model", Some(0), json!({"PrimaryPart": wheel})),
    ];
    rows.extend((6..=last).map(|at| instance(at, "Wheel", "Part", Some(4), json!({}))));
    let bytes = encoded(&settings_document(rows));
    let known = |numbers: &[u64]| numbers.iter().map(|n| Some(format!("u{n}"))).collect();
    let told = |kind: &str, number: u64| TouchedInstance {
        kind: kind.into(),
        fields: None,
        debug_ids: vec![format!("0_{number}")],
        ..touched("", &["Workspace"], &[])
    };
    let target = ["Workspace".to_string()];

    let store = Path::new("src/Workspace").join("__roblox_sync_settings.renium");
    let held = ProjectSnapshot {
        entries: PathMap::from([
            (store.clone(), SnapshotEntry::file(bytes.clone())),
            ("src/Workspace/A".into(), SnapshotEntry::Directory),
            (
                "src/Workspace/A/Run.run-client.luau".into(),
                SnapshotEntry::file("return 1\n"),
            ),
        ]),
    };
    let stands = TouchedInstance {
        kind: "subtree".into(),
        fields: None,
        place: Some(TouchedPlace {
            debug_id: "0_90".into(),
            parent_debug_id: "0_3".into(),
            arrived: Some(2),
        }),
        ..touched("", &["Workspace", "A", "Run"], &[])
    };
    let entries = [told("came", 90), stands];
    let mut plan = StructurePull::plan(&target, &bytes, &entries, &known).unwrap();
    let references = plan.references().unwrap();
    let captured = CapturedRows {
        rows: vec![(90, None, instance(90, "Run", "Script", None, json!({})))],
        outside: Vec::new(),
        texts: vec![(0, "return 2\n".to_string())],
        alone: Vec::new(),
    };
    let as_pulled = (&*references, None, true);
    let told_of = &mut BTreeSet::new();
    let files = plan.files((&held, &store), captured, &known, as_pulled, None, told_of);
    let (files, _) = files.unwrap();
    let paths = files.iter().map(|file| &*file.path).collect::<Vec<_>>();
    assert_eq!(
        paths,
        [&*store, Path::new("src/Workspace/A/Run_2.server.luau")]
    );
    let now = files[0].restructured.as_ref().unwrap();
    let paths = crate::editor::paths::named_source_paths_by_index(now, "Workspace", Path::new(""));
    let held = now.instances.iter().position(|row| row.settings_id == "4");
    assert_eq!(
        paths[held.unwrap()].as_deref(),
        Some(Path::new("A/Run.run-client.luau"))
    );

    let mut car = touched("0_5", &["Workspace", "Car"], &[]);
    car.fields.as_mut().unwrap().attributes = true;
    let entries = [told("gone", 2), car];
    let mut plan = StructurePull::plan(&target, &bytes, &entries, &known).unwrap();
    let references = plan.references().unwrap();
    let price = Map::from_iter([("Price".to_string(), json!(5))]);
    let captured = CapturedRows {
        rows: Vec::new(),
        outside: Vec::new(),
        texts: Vec::new(),
        alone: vec![CapturedInstance {
            name: "Car".into(),
            class_name: "Model".into(),
            parent: None,
            values: CapturedValues {
                properties: Map::from_iter([("UniqueId".to_string(), unique_id("u5"))]),
                attributes: price.clone(),
                overlaid: Arc::default(),
            },
        }],
    };
    let taken = plan.apply(captured, &known, (&references, None, true), None);
    let (now, _) = taken.unwrap().store.unwrap();
    let now = decode_settings_bytecode(&now).unwrap().instances;
    let car = now.iter().find(|row| row.settings_id == "5").unwrap();
    assert_eq!(car.attributes, price);
    let at = car.properties["PrimaryPart"]["instanceIndex"].as_u64();
    let at = at.unwrap() as usize;
    assert_ne!(at, last, "no row went before it");
    assert_eq!(now[at - 1].settings_id, last.to_string());
}

/// Studio has the last of many children take the place of one that leaves: the
/// store takes the order it tells of those that share their names, wherever
/// its rows stand, and says that their numbers changed.
#[test]
fn same_named_siblings_take_the_order_studio_tells() {
    use crate::automation::reconcile::structure_pull::{CapturedRows, ChildOrder, StructurePull};
    let instance = |number: usize, name: &str, parent| {
        let class = if parent == Some(0) || number == 1 {
            "Folder"
        } else {
            "Part"
        };
        let class = if number == 1 { "Workspace" } else { class };
        let values = json!({"UniqueId": unique_id(&format!("u{number}"))});
        row(&number.to_string(), name, class, parent, values)
    };
    let mut rows = vec![instance(1, "Workspace", None), instance(2, "Box", Some(0))];
    rows.extend((3..=30).map(|number| instance(number, "Car", Some(1))));
    rows.extend([instance(31, "Lamp", Some(1)), instance(32, "Lid", Some(0))]);
    let held = encoded(&settings_document(rows));
    let known = |numbers: &[u64]| numbers.iter().map(|n| Some(format!("u{n}"))).collect();
    let gone = TouchedInstance {
        kind: "gone".into(),
        fields: None,
        debug_ids: vec!["0_5".into()],
        ..touched("", &["Workspace"], &[])
    };
    let renamed = TouchedInstance {
        kind: "subtree".into(),
        fields: None,
        place: Some(TouchedPlace {
            debug_id: "0_7".into(),
            parent_debug_id: "0_2".into(),
            arrived: None,
        }),
        ..touched("", &["Workspace", "Box", "Bus"], &[])
    };
    let target = ["Workspace".to_string()];
    let pull = |entries: &[TouchedInstance], told: Option<Vec<u64>>, for_files| {
        let mut plan = StructurePull::plan(&target, &held, entries, &known)?;
        assert_eq!(
            plan.unordered(None),
            [1].into(),
            "the box lost one of its cars"
        );
        let place = (vec!["Workspace".to_string(), "Box".into()], Some("u2"));
        let (names, id) = plan.place_of(1);
        assert_eq!((names, id), place);
        let orders = told.map(|children| ChildOrder {
            parent: 1,
            children,
        });
        plan.take_orders(orders.into_iter().collect());
        let references = plan.references().unwrap();
        let captured = CapturedRows {
            rows: (entries.iter().any(|entry| entry.place.is_some()))
                .then(|| (7, None, instance(7, "Bus", None)))
                .into_iter()
                .collect(),
            outside: Vec::new(),
            texts: Vec::new(),
            alone: Vec::new(),
        };
        let taken = plan.apply(captured, &known, (&references, None, for_files), None)?;
        let (bytes, changes) = taken.store.unwrap();
        let rows = decode_settings_bytecode(&bytes).unwrap().instances;
        let cars = rows.iter().filter(|row| row.name == "Car");
        let cars = cars.map(|row| row.settings_id.parse().unwrap());
        let renumbers = changes.iter().any(|change| {
            matches!(change, StructuralPathChange::Children { parent, child_names: Some(names) }
                if parent.len() == 2 && names.iter().any(|name| name == "Car"))
        });
        assert!(renumbers);
        Ok::<_, String>(cars.collect::<Vec<u64>>())
    };
    let files = (3..=30).filter(|number| *number != 5).collect::<Vec<_>>();
    let mut stands = files.clone();
    stands.pop();
    stands.insert(2, 30);
    for for_files in [true, false] {
        let gone = std::slice::from_ref(&gone);
        assert_eq!(pull(gone, None, for_files), Ok(files.clone()));
        assert_eq!(
            pull(gone, Some(stands.clone()), for_files),
            Ok(stands.clone())
        );
        let refused = Err("Studio does not say where a same-named instance stands".into());
        assert_eq!(pull(gone, Some(stands[1..].to_vec()), for_files), refused);
        let without = |of: &[u64]| {
            of.iter()
                .copied()
                .filter(|car| *car != 7)
                .collect::<Vec<_>>()
        };
        let both = [gone, std::slice::from_ref(&renamed)].concat();
        let told = pull(&both, Some(without(&stands)), for_files);
        assert_eq!(told, Ok(without(&stands)));
    }
}

/// A pull of one instance that came or took another name copies nearly every
/// block of the store, also those that hold scripts.
#[test]
fn a_new_or_renamed_instance_copies_the_other_blocks() {
    use crate::automation::reconcile::structure_pull::{CapturedRows, StructurePull};
    use crate::settings::bytecode::blocks::sim::{blocks_of_both, in_blocks};
    const BLOCK: usize = 32;
    const PARTS: usize = 40 * BLOCK;
    let instance = |number: usize, name: &str, class: &str, parent| {
        let id = unique_id(&format!("u{number}"));
        row(
            &number.to_string(),
            name,
            class,
            parent,
            json!({"UniqueId": id}),
        )
    };
    let mut rows = vec![
        instance(1, "Workspace", "Workspace", None),
        instance(2, "A", "Folder", Some(0)),
        instance(3, "B", "Folder", Some(0)),
    ];
    rows.extend((4..PARTS).map(|number| {
        let folder = 1 + (number / 100) % 2;
        match number % 5 {
            0 => instance(number, &format!("Part{number}"), "Part", Some(folder)),
            1 => instance(number, &format!("Code{number}"), "Script", Some(folder)),
            _ => instance(number, "Part", "Part", Some(folder)),
        }
    }));
    rows[700].properties.insert(
        "Value".into(),
        json!({"_type": "Ref", "instanceIndex": 720}),
    );
    let held = in_blocks(&settings_document(rows), BLOCK).unwrap();
    let known = |numbers: &[u64]| numbers.iter().map(|n| Some(format!("u{n}"))).collect();
    let told = |kind: &str, number: usize| TouchedInstance {
        kind: kind.into(),
        fields: None,
        debug_ids: vec![format!("0_{number}")],
        ..touched("", &["Workspace"], &[])
    };
    let stands = |name: &str, number: usize, folder: usize, arrived| TouchedInstance {
        kind: "subtree".into(),
        fields: None,
        place: Some(TouchedPlace {
            debug_id: format!("0_{number}"),
            parent_debug_id: format!("0_{folder}"),
            arrived,
        }),
        ..touched("", &["Workspace", ["A", "B"][folder - 2], name], &[])
    };
    let target = ["Workspace".to_string()];
    let copied = |entries: &[TouchedInstance], (number, name): (usize, &str)| {
        let mut plan = StructurePull::plan(&target, &held, entries, &known).unwrap();
        let references = plan.references().unwrap();
        let captured = CapturedRows {
            rows: vec![(number as u64, None, instance(number, name, "Part", None))],
            outside: Vec::new(),
            texts: Vec::new(),
            alone: Vec::new(),
        };
        let taken = plan.apply(captured, &known, (&references, None, true), None);
        blocks_of_both(&held, &taken.unwrap().store.unwrap().0)
    };
    let came = [told("came", 5000), stands("New", 5000, 2, Some(1))];
    let named = stands("Other", 410, 2, None);
    assert_eq!(
        [
            copied(&came, (5000, "New")),
            copied(&[named], (410, "Other")),
        ],
        [39, 39]
    );
}

/// The stores of a project can be of an older version, or text, until
/// something in them changes: what was there keeps its values beside an
/// instance that came, went or took another name.
#[test]
fn a_store_of_any_version_keeps_its_values_as_instances_come_and_go() {
    use crate::automation::reconcile::structure_pull::{CapturedRows, StructurePull};
    use crate::settings::bytecode::{decode_settings_bytecode, encode_settings_bytecode_v11};
    let instance = |number: usize, name: &str, class: &str, values: Value| {
        let mut values = values;
        values["UniqueId"] = unique_id(&format!("u{number}"));
        let parent = (number > 1).then_some(0);
        row(&number.to_string(), name, class, parent, values)
    };
    let place = json!({"_type": "Vector3", "x": 1.5, "y": 2.0, "z": -3.0});
    let rows = [
        instance(
            1,
            "Workspace",
            "Workspace",
            json!({"Gravity": 55.5, "GlobalWind": place}),
        ),
        instance(2, "Sign", "StringValue", json!({"Value": "hello"})),
        instance(3, "Old", "Part", json!({"Anchored": true, "Size": place})),
        instance(4, "Last", "IntValue", json!({"Value": 7})),
    ];
    let document = settings_document(rows.to_vec());
    let stored = encoded(&document);
    let text = crate::settings::text::text_of_store(&stored).unwrap();
    let known = |numbers: &[u64]| numbers.iter().map(|n| Some(format!("u{n}"))).collect();
    let told = |kind: &str, number: usize| TouchedInstance {
        kind: kind.into(),
        fields: None,
        debug_ids: vec![format!("0_{number}")],
        ..touched("", &["Workspace"], &[])
    };
    let stands = |name: &str, number: usize, arrived| TouchedInstance {
        kind: "subtree".into(),
        fields: None,
        place: Some(TouchedPlace {
            debug_id: format!("0_{number}"),
            parent_debug_id: "0_1".into(),
            arrived,
        }),
        ..touched("", &["Workspace", name], &[])
    };
    let target = ["Workspace".to_string()];
    for held in [
        stored,
        encode_settings_bytecode_v11(&document).unwrap(),
        text.into_bytes(),
    ] {
        for (entries, captured) in [
            (
                vec![told("came", 9), stands("New", 9, Some(1))],
                Some((9, "New")),
            ),
            (vec![told("gone", 3)], None),
            (vec![stands("Other", 3, None)], Some((3, "Other"))),
        ] {
            let mut plan = StructurePull::plan(&target, &held, &entries, &known).unwrap();
            let references = plan.references().unwrap();
            let captured = CapturedRows {
                rows: (captured.into_iter())
                    .map(|(number, name)| {
                        (
                            number as u64,
                            None,
                            instance(number, name, "Part", json!({})),
                        )
                    })
                    .collect(),
                outside: Vec::new(),
                texts: Vec::new(),
                alone: Vec::new(),
            };
            let taken = plan.apply(captured, &known, (&references, None, true), None);
            let now = decode_settings_bytecode(&taken.unwrap().store.unwrap().0).unwrap();
            for was in rows.iter().filter(|row| row.name != "Old") {
                let kept = (now.instances.iter()).find(|row| row.settings_id == was.settings_id);
                assert_eq!(kept.unwrap().properties, was.properties, "{}", was.name);
            }
        }
    }
}

/// Studio says of a script that took a new place only where it stands, also
/// where that is the place it had.
#[test]
fn the_text_of_a_script_back_in_its_place_is_pulled_with_it() {
    use crate::automation::reconcile::structure_pull::{CapturedRows, StructurePull};
    type Row = (u64, Option<usize>, SettingsBytecodeInstance);
    let instance = |number: usize, name: &str, class: &str, parent| {
        let values = json!({"UniqueId": unique_id(&format!("u{number}"))});
        row(&number.to_string(), name, class, parent, values)
    };
    let folder = |parent| instance(2, "A", "Folder", parent);
    let code = |parent| instance(3, "Code", "ModuleScript", parent);
    let other = |parent| instance(4, "Other", "ModuleScript", parent);
    let part = || instance(5, "P", "Part", None);
    let store = Path::new("src/Workspace").join("__roblox_sync_settings.renium");
    let of_code = PathBuf::from("src/Workspace/A/Code.luau");
    let bytes = encoded(&settings_document(vec![
        instance(1, "Workspace", "Workspace", None),
        folder(Some(0)),
        code(Some(1)),
        other(Some(1)),
    ]));
    let file = |text: &str| SnapshotEntry::file(text);
    let held = ProjectSnapshot {
        entries: PathMap::from([
            (store.clone(), SnapshotEntry::file(bytes.clone())),
            (of_code.clone(), file("return 1\r\n")),
            ("src/Workspace/A/Other.luau".into(), file("return 1\n")),
            ("src/Workspace/A".into(), SnapshotEntry::Directory),
        ]),
    };
    let stands = |number: u64, parent: u64, path: &[&str], arrived| TouchedInstance {
        kind: "subtree".into(),
        fields: None,
        place: Some(TouchedPlace {
            debug_id: format!("0_{number}"),
            parent_debug_id: format!("0_{parent}"),
            arrived,
        }),
        ..touched("", path, &[])
    };
    let came = TouchedInstance {
        kind: "came".into(),
        fields: None,
        debug_ids: vec!["0_5".into()],
        ..touched("", &["Workspace"], &[])
    };
    let known = |numbers: &[u64]| numbers.iter().map(|n| Some(format!("u{n}"))).collect();
    let target = ["Workspace".to_string()];
    let pull = |entries: &[TouchedInstance], rows: Vec<Row>, text: &str, for_files| {
        let mut plan = StructurePull::plan(&target, &bytes, entries, &known)?;
        let references = plan.references().unwrap();
        let texts = (rows.iter().enumerate())
            .filter(|(_, (.., row))| row.class_name == "ModuleScript")
            .map(|(at, (.., row))| match row.name.as_str() {
                "Code" => (at, text.to_string()),
                _ => (at, "return 1\n".to_string()),
            })
            .collect();
        let captured = CapturedRows {
            rows,
            outside: Vec::new(),
            texts,
            alone: Vec::new(),
        };
        let as_pulled = (&*references, None, for_files);
        let (files, _) = plan.files(
            (&held, &store),
            captured,
            &known,
            as_pulled,
            None,
            &mut BTreeSet::new(),
        )?;
        Ok::<_, String>(
            (files.into_iter())
                .map(|file| (file.path, file.now.map_or_else(Vec::new, Into::into)))
                .collect(),
        )
    };
    let (at_a, at_code) = (["Workspace", "A"], ["Workspace", "A", "Code"]);
    let back = || stands(3, 2, &at_code, Some(1));
    let mut above = touched("0_2", &at_a, &[]);
    above.fields.as_mut().unwrap().attributes = true;
    let alone = || vec![(3, None, code(None))];
    let in_folder = || {
        let below = [(3, Some(0), code(None)), (4, Some(0), other(None))];
        [vec![(2, None, folder(None))], below.to_vec()].concat()
    };
    for for_files in [true, false] {
        for (entries, rows) in [
            (vec![back()], alone()),
            (vec![stands(2, 1, &at_a, None)], in_folder()),
            (vec![above.clone(), back()], in_folder()),
            (vec![touched("0_3", &at_code, &["Source"])], alone()),
        ] {
            let now = pull(&entries, rows.clone(), "return 2\n", for_files);
            assert_eq!(now, Ok(vec![(of_code.clone(), b"return 2\n".to_vec())]));
            assert_eq!(pull(&entries, rows, "return 1\n", for_files), Ok(vec![]));
        }
        let entries = [
            back(),
            came.clone(),
            stands(5, 2, &["Workspace", "A", "P"], Some(2)),
        ];
        let rows = vec![(3, None, code(None)), (5, None, part())];
        let now = pull(&entries, rows, "return 2\n", for_files).unwrap();
        let paths = now.iter().map(|(path, _)| path).collect::<Vec<_>>();
        assert_eq!(paths, [&store, &of_code]);
    }

    // The file of a script goes with it: what is empty here left.
    let moved = |entries: &[TouchedInstance], rows: Vec<Row>, for_files| {
        let now = pull(entries, rows, "return 1\n", for_files)?;
        let mut now = (now.into_iter())
            .filter(|(path, _)| *path != store)
            .map(|(path, now)| (path, String::from_utf8(now).unwrap()))
            .collect::<Vec<_>>();
        now.sort();
        Ok::<Vec<(PathBuf, String)>, String>(now)
    };
    let at = |name: &str| Path::new("src/Workspace/A").join(format!("{name}.luau"));
    let named = |name: &str| instance(3, name, "ModuleScript", None);
    let new = || instance(5, "New", "ModuleScript", None);
    let at_new = || stands(5, 2, &["Workspace", "A", "New"], Some(2));
    let gone = || TouchedInstance {
        kind: "gone".into(),
        fields: None,
        debug_ids: vec!["0_3".into()],
        ..touched("", &["Workspace"], &[])
    };
    let text = || "return 1\n".to_string();
    let none = String::new;
    for (entries, rows, files) in [
        (
            vec![came.clone(), at_new()],
            vec![(5, None, new())],
            vec![(at("New"), text())],
        ),
        (vec![gone()], vec![], vec![(at("Code"), none())]),
        (
            vec![stands(3, 2, &["Workspace", "A", "Renamed"], None)],
            vec![(3, None, named("Renamed"))],
            vec![(at("Code"), none()), (at("Renamed"), text())],
        ),
        (
            vec![gone(), came.clone(), stands(5, 2, &at_code, Some(2))],
            vec![(5, None, instance(5, "Code", "ModuleScript", None))],
            vec![],
        ),
    ] {
        assert_eq!(moved(&entries, rows.clone(), true), Ok(files));
        let refused = moved(&entries, rows, false);
        assert!(refused.is_err() || refused == Ok(vec![]), "{refused:?}");
    }
    let first = stands(5, 1, &["Workspace", "New"], Some(2));
    assert_eq!(
        moved(&[came.clone(), first], vec![(5, None, new())], true),
        Err("a script has no place for its file".into())
    );

    let export = |properties: Value| {
        let exported = |at, class: &str, properties: Value| SnapshotInstance {
            name: class.into(),
            class_name: class.into(),
            properties: properties.as_object().cloned().unwrap(),
            debug_id: Some(format!("0_{at}")),
            instance_index: Some(at),
            parent_index: (at > 1).then_some(at - 1),
            ..Default::default()
        };
        let instances = vec![
            exported(1, "Workspace", json!({})),
            exported(2, "Folder", json!({})),
            exported(3, "ModuleScript", properties),
        ];
        let parts = ExportedSnapshotParts {
            class_defaults: json!({}),
            instances,
            native_properties_by_instance: None,
            unread_root_fields: Vec::new(),
            open_root_fields: Vec::new(),
        };
        CapturedRows::of("Workspace", parts).map(|captured| captured.texts)
    };
    let given = export(json!({"Source": "return 2"})).unwrap();
    assert_eq!(given, [(1, "return 2".to_string())]);
    assert!(export(json!({})).is_err());
}

#[test]
fn namesakes_are_told_apart_by_their_unique_ids() {
    let twin = |place: &mut SettingsBytecode| {
        (place.instances).push(row(
            "twin",
            "P1",
            "Part",
            Some(2),
            json!({"Transparency": 0.0, "UniqueId": unique_id("u3")}),
        ));
    };
    let held = edited(twin);
    let studio = edited(|place| {
        twin(place);
        set(place, "twin", "Transparency", json!(0.5));
    });
    let entries = [touched("twin", &P1, &["Transparency"])];
    assert_eq!(
        pull_over(&held, &studio, &entries),
        Ok(Some(encoded(&studio)))
    );
    let without = |document: &SettingsBytecode| {
        let mut document = document.clone();
        for instance in &mut document.instances {
            instance.properties.remove("UniqueId");
        }
        document
    };
    assert_eq!(
        pull_over(&without(&held), &without(&studio), &entries),
        Err("a captured root is none of the stored instances at its path".into())
    );
    let second = || {
        let mut entry = touched("twin", &P1, &["Transparency"]);
        entry.path_ordinals[2] = 2;
        entry
    };
    // Both namesakes, each captured by itself.
    let mut both = studio.clone();
    set(&mut both, "p1", "Transparency", json!(0.75));
    let first = touched("p1", &P1, &["Transparency"]);
    assert_eq!(
        pull_over(&held, &both, &[first, second()]),
        Ok(Some(encoded(&both)))
    );
    // Two touched namesakes Studio holds as one instance.
    let first = touched("twin", &P1, &["Transparency"]);
    let mut plan =
        StoreInstancePull::plan(&["Workspace".into()], &encoded(&held), &[first, second()])
            .unwrap();
    let captured = [captured_of(&studio, "twin"), captured_of(&studio, "twin")];
    assert_eq!(
        plan.apply(&captured, &UnlikeValues::new()),
        Err("two captured instances are one stored instance".into())
    );
    // Captured under a touched folder, both namesakes stand at the path, and
    // the names do not say which one changed.
    let entries = [
        touched("model", &["Workspace", "Model"], &[]),
        touched("twin", &P1, &["Transparency"]),
    ];
    assert_eq!(
        pull_over(&held, &studio, &entries),
        Err("a touched instance is not told from its namesakes".into())
    );
}

fn captured_of(studio: &SettingsBytecode, id: &str) -> Vec<CapturedInstance> {
    captured_with(studio, id, &schemas())
}

#[test]
fn a_pull_of_chosen_services_takes_no_half_of_a_move() {
    let pulled = |entries: [(&str, &str, &str); 2]| {
        let mut moved = StudioMoved::default();
        for (service, kind, id) in entries {
            let entry = TouchedInstance {
                path_segments: vec![service.into()],
                kind: kind.into(),
                debug_ids: vec![id.into()],
                ..Default::default()
            };
            moved.services.insert(service.into());
            moved.paths_moved.insert(service.into());
            moved.touched.insert(service.into(), Some(vec![entry]));
        }
        let chosen = BTreeSet::from(["Workspace".to_string()]);
        let pulled = moved.only_in(&chosen, &ProjectSnapshot::default());
        (pulled.unwrap()).map(|moved| (moved.services, moved.beside))
    };
    let of = |service: &str| BTreeSet::from([service.to_string()]);
    assert_eq!(
        pulled([
            ("Workspace", "came", "0_1"),
            ("ServerStorage", "gone", "0_2")
        ]),
        Ok((of("Workspace"), of("ServerStorage")))
    );
    for halves in [
        [
            ("Workspace", "came", "0_1"),
            ("ServerStorage", "gone", "0_1"),
        ],
        [
            ("Workspace", "gone", "0_1"),
            ("ServerStorage", "came", "0_1"),
        ],
        [
            ("Workspace", "left", "0_1"),
            ("ServerStorage", "came", "0_2"),
        ],
    ] {
        assert!(pulled(halves).is_err(), "{halves:?}");
    }
}

#[test]
fn a_service_the_tree_fills_is_pulled_by_what_its_stores_tell() {
    const SERVICE: &str = "ReplicatedStorage";
    let told = |tree: &Value, files: &[&str], (path, kind): (&[&str], &str)| {
        let root = temp_dir("pull-of-a-mapped-service");
        fs::create_dir_all(root.join("src").join(SERVICE)).unwrap();
        for file in files {
            let file = root.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "{}").unwrap();
        }
        let note = format!("{SERVICE}/*.txt");
        let rules = json!([{"pattern": note, "suffix": ".txt", "use": "txt"}]);
        let project = json!({"schemaVersion": 1, "tree": {SERVICE: tree}, "syncRules": rules});
        fs::write(root.join("renium.project.jsonc"), project.to_string()).unwrap();
        let mut entry = touched("one", path, &["Value"]);
        entry.kind = kind.into();
        let moved = StudioMoved {
            touched: BTreeMap::from([
                (SERVICE.to_string(), Some(vec![entry])),
                ("Workspace".to_string(), Some(Vec::new())),
            ]),
            ..Default::default()
        };
        let moved = moved.mapped_whole(&root).unwrap();
        assert!(moved.touched["Workspace"].is_some());
        // What goes from the stores is looked up in these.
        let is_told = moved.touched[SERVICE].is_some();
        assert!(!is_told || moved.told.contains_key(SERVICE));
        is_told
    };
    let folder = json!({"Shared": {"$path": "code/shared"}});
    let script = ["code/shared/Main.luau"];
    let (at, below) = ([SERVICE, "Shared"], [SERVICE, "Shared", "Main"]);
    assert!(told(&folder, &script, (&below, "values")));
    assert!(told(&folder, &script, (&[SERVICE, "Other"], "values")));
    assert!(told(&folder, &script, (&at, "values")));
    let more = json!({"Shared": {"$path": "code/shared", "$attributes": {"Level": 1}}});
    assert!(!told(&more, &script, (&at, "values")));
    assert!(told(&folder, &script, (&below, "subtree")));
    assert!(!told(&folder, &script, (&at, "subtree")));
    assert!(told(&folder, &script, (&[SERVICE], "gone")));
    let nested = json!({"Kit": {"$className": "Folder", "Shared": {"$path": "code/shared"}}});
    assert!(!told(&nested, &script, (&[SERVICE, "Kit"], "subtree")));
    assert!(told(
        &nested,
        &script,
        (&[SERVICE, "Kit", "Other"], "subtree")
    ));
    let bare = json!({"Kit": {}});
    assert!(!told(&bare, &[], (&[SERVICE, "Kit"], "values")));
    let unknown = json!({"Shared": {"$path": "code/shared", "$ignoreUnknownInstances": true}});
    assert!(!told(&unknown, &script, (&below, "subtree")));
    let described = ["code/shared/Main.luau", "code/shared/init.meta.json"];
    assert!(told(&folder, &described, (&below, "values")));
    assert!(!told(&folder, &described, (&at, "values")));
    let values = json!({"$attributes": {"Level": 1}});
    assert!(told(&values, &[], (&[SERVICE, "Other"], "subtree")));
    assert!(told(&values, &[], (&[SERVICE], "children")));
    assert!(!told(&values, &[], (&[SERVICE], "values")));
    let note = ["src/ReplicatedStorage/Note.txt"];
    assert!(!told(&values, &note, (&[SERVICE, "Note"], "values")));
    assert!(told(&values, &note, (&[SERVICE, "Other"], "values")));
    let beside = json!({"$ignoreUnknownInstances": true});
    assert!(told(&beside, &[], (&[SERVICE, "Other"], "values")));
    assert!(!told(&beside, &[], (&[SERVICE, "Other"], "subtree")));
}

/// Of a Rojo project, whose files may be instances of many kinds and whose
/// folders may be projects of their own.
#[test]
fn a_service_of_a_converted_project_is_pulled_by_what_its_files_tell() {
    const SERVICE: &str = "ReplicatedStorage";
    let root = temp_dir("pull-of-a-converted-service");
    let node = |path: &str| json!({"$path": path});
    let put = |file: &str, content: String| {
        let file = root.join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, content).unwrap();
    };
    let folders = json!({
        "Shared": node("shared"), "Lib": node("lib"), "One": node("One.luau"),
        "Told": node("told"), "Bare": node("bare"), "File": node("file"),
    });
    let tree = json!({"$className": "DataModel", SERVICE: folders});
    let ignored = ["**/*.spec.luau"];
    let place = json!({"name": "Place", "tree": tree, "globIgnorePaths": ignored});
    put("default.project.json", place.to_string());
    let library = json!({"$path": "src", "Extra": {"$className": "Folder"}});
    let library = json!({"name": "Named", "tree": library});
    put("lib/default.project.json", library.to_string());
    let told = json!({"$path": "src", "$attributes": {"Level": 1}});
    let bare = json!({"$className": "Folder", "In": {"$path": "in"}});
    for (library, tree) in [("told", told), ("bare", bare), ("file", node("Only.luau"))] {
        let text = json!({"name": library, "tree": tree}).to_string();
        put(&format!("{library}/default.project.json"), text);
    }
    for file in [
        "One.luau",
        "lib/src/Main.luau",
        "lib/src/Words.txt",
        "file/Only.luau",
        "told/src/Main.luau",
        "bare/in/Main.luau",
        "shared/Main.luau",
        "shared/Main.spec.luau",
        "shared/Deep/init.luau",
        "shared/Told/init.meta.json",
        "shared/Words.txt",
        "shared/Kit.model.json",
        "shared/README.md",
    ] {
        put(file, "{}".into());
    }
    for (path, kind, told) in [
        ("", "children", true),
        ("", "values", false),
        ("Shared", "values", true),
        ("Shared", "subtree", false),
        ("Shared.New", "subtree", true),
        ("Shared.Main", "values", true),
        ("Shared.Main.spec", "values", false),
        ("Shared.Deep", "values", true),
        ("Shared.Deep.New", "subtree", true),
        ("Shared.Told", "values", false),
        ("Shared.Told.Below", "values", true),
        ("Shared.Words", "values", false),
        ("Shared.README", "values", true),
        ("Shared.Kit", "values", false),
        ("Shared.Kit.Part", "values", false),
        ("Shared.Kit.New", "subtree", false),
        ("Lib", "values", true),
        ("Lib", "subtree", false),
        ("Lib.New", "subtree", true),
        ("Lib.Main", "values", true),
        ("Lib.Words", "values", false),
        ("Lib.Extra", "values", false),
        ("Lib.Extra", "subtree", false),
        ("Lib.Extra.New", "subtree", true),
        ("Told", "values", false),
        ("Told.Main", "values", true),
        ("File", "values", true),
        ("File.New", "subtree", true),
        ("Bare", "values", false),
        ("Bare.In.Main", "values", true),
        ("One", "values", false),
        ("One.New", "subtree", false),
    ] {
        let below = path.strip_suffix(".spec").unwrap_or(path);
        let mut segments = vec![SERVICE];
        segments.extend(below.split('.').filter(|name| !name.is_empty()));
        let spec = format!("{}.spec", segments[segments.len() - 1]);
        if below != path {
            segments.pop();
            segments.push(&spec);
        }
        let mut entry = touched("one", &segments, &["Value"]);
        entry.kind = kind.into();
        let moved = StudioMoved {
            touched: BTreeMap::from([(SERVICE.to_string(), Some(vec![entry]))]),
            ..Default::default()
        };
        let moved = moved.mapped_whole(&root).unwrap();
        assert_eq!(moved.touched[SERVICE].is_some(), told, "{path} {kind}");
    }
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_store_that_loses_what_a_file_tells_of_is_not_taken() {
    let held = |rows: &[(&str, Option<usize>)]| {
        let row = |(name, parent): &(&str, Option<usize>)| {
            row(
                &format!("{name} {parent:?}"),
                name,
                "Folder",
                *parent,
                json!({}),
            )
        };
        settings_document(rows.iter().map(row).collect())
    };
    let kit = [
        ("Shared", None),
        ("Kit", Some(0)),
        ("Told", Some(1)),
        ("Other", Some(0)),
    ];
    let loses = |told: &str, now: &[(&str, Option<usize>)]| {
        let mut target = vec!["ReplicatedStorage".to_string()];
        target.extend(told.split('.').map(str::to_string));
        let told = vec![config::ToldPlace {
            target,
            with_values: true,
            with_below: true,
            ignores_unknown: false,
        }];
        let now = held(now);
        let store = TouchedStore {
            service: "ReplicatedStorage".into(),
            path: "instances/ReplicatedStorage/Shared.renium".into(),
            now: Some(encoded(&now).into()),
            restructured: Some(now),
            refers_out: false,
        };
        loses_told(Some(&told), &encoded(&held(&kit)), &store).unwrap()
    };
    let without = [("Shared", None), ("Kit", Some(0)), ("Other", Some(0))];
    assert!(!loses("Shared.Kit.Told", &kit));
    assert!(loses("Shared.Kit.Told", &without));
    assert!(!loses("Shared.Kit", &without));
    assert!(!loses("Shared.Kit.File", &without));
    assert!(!loses("Beside.Kit.Told", &without));
    // The folder of a file that no store holds.
    assert!(loses("Shared.Kit.File", &kit[..1]));
    // It has another name now.
    let renamed = [
        ("Shared", None),
        ("Kit", Some(0)),
        ("New", Some(1)),
        ("Other", Some(0)),
    ];
    assert!(loses("Shared.Kit.Told", &renamed));
}

#[test]
fn each_touched_instance_goes_to_the_store_that_holds_it() {
    let store = |root: &str, class: &str, name: &str| {
        let ids = match root {
            "Shared" => ["u1", "u2"],
            _ => ["u3", "u4"],
        };
        let [top, one] = ids.map(|id| json!({"UniqueId": unique_id(id)}));
        SnapshotEntry::file(encoded(&settings_document(vec![
            row("root", root, class, None, top),
            row("one", name, "Folder", Some(0), one),
        ])))
    };
    let paths = ["", "/Shared"].map(|at| PathBuf::from(format!("instances/Workspace{at}.renium")));
    let split = |beside: &str, entries: &[TouchedInstance]| {
        let held = [
            store("Workspace", "Workspace", beside),
            store("Shared", "Folder", "Main"),
        ];
        let stores = (paths.iter().zip(&held))
            .map(|(path, held)| ("Workspace".to_string(), path, held))
            .collect::<Vec<_>>();
        let sent = Sent::default();
        let known = |ids: &[u64]| ids.iter().map(|id| Some(format!("u{id}"))).collect();
        let of_stores = by_stores("Workspace", &stores, (entries, &sent), &known)?;
        let names = |entries: &[TouchedInstance]| {
            let ids = |entry: &TouchedInstance| match entry.debug_ids.is_empty() {
                true => String::new(),
                false => format!(" {} {}", entry.kind, entry.debug_ids.join(" ")),
            };
            let names = (entries.iter())
                .map(|entry| format!("{}{}", entry.path_segments.join("."), ids(entry)));
            names.collect::<Vec<_>>()
        };
        Ok::<_, String>(
            (of_stores.iter())
                .map(|(target, path, _, entries)| {
                    (target.len(), path.to_path_buf(), names(entries))
                })
                .collect::<Vec<_>>(),
        )
    };
    let entries = [
        ["Workspace", "Shared", "Main"],
        ["Workspace", "Model", "P1"],
    ]
    .map(|path| touched("one", &path, &["Value"]));
    let [main, mapped] = &paths;
    assert_eq!(
        split("Model", &entries),
        Ok(vec![
            (1, main.clone(), vec!["Workspace.Model.P1".into()]),
            (2, mapped.clone(), vec!["Workspace.Shared.Main".into()]),
        ])
    );
    assert_eq!(
        split("Shared", &entries),
        Err("two stores hold an instance of one name".into())
    );
    assert_eq!(
        split("Shared", &entries[1..]).map(|split| split.len()),
        Ok(1)
    );
    // What left goes to the store that held it, and what came to those with
    // something else.
    let of_service = |kind: &str, ids: &[u64]| TouchedInstance {
        kind: kind.into(),
        fields: None,
        debug_ids: ids.iter().map(|id| format!("0_{id}")).collect(),
        ..touched("", &["Workspace"], &[])
    };
    let entries = [of_service("came", &[7]), of_service("gone", &[2, 4])];
    let of_store = |id| {
        let kinds = [("gone", id), ("came", 7)];
        kinds.map(|(kind, id)| format!("Workspace {kind} 0_{id}"))
    };
    assert_eq!(
        split("Model", &entries),
        Ok(vec![
            (1, main.clone(), of_store(4).to_vec()),
            (2, mapped.clone(), of_store(2).to_vec()),
        ])
    );
}

/// The store of a service that holds nothing any more goes, also where the
/// files of its scripts are written anew with it.
#[test]
fn a_store_that_studio_emptied_goes_with_the_scripts_beside_it() -> Result<()> {
    use super::instance_pull::stage_instance_stores;
    use clap::Parser;
    let root = temp_dir("store-that-goes");
    let [script, store] = ["src/ServerStorage/F.luau", "instances/ServerStorage.renium"];
    let project = r#"{"schemaVersion":1,"sourceRoot":"src"}"#;
    let held = encoded(&settings_document(vec![
        row("ss", "ServerStorage", "ServerStorage", None, json!({})),
        row("f", "F", "ModuleScript", Some(0), json!({})),
    ]));
    for (path, bytes) in [
        ("renium.project.jsonc", project.as_bytes()),
        (script, b"return 0"),
        (store, &held),
    ] {
        let path = root.join(path);
        fs::create_dir_all(path.parent().context("a file has a folder")?)?;
        fs::write(path, bytes)?;
    }
    for is_edited in [false, true] {
        fs::write(root.join(store), &held)?;
        let mut args = crate::cli::PullArgs::try_parse_from(["pull"])?;
        (args.project_root, args.src_dir) = (root.clone(), "src".into());
        let mut stage = ExportProjectStage::create(&root, &args.src_dir, &["Lighting".into()])?;
        let files = capture_snapshot(&root, &[script, store].map(PathBuf::from))?;
        let gone = TouchedStore {
            service: "ServerStorage".into(),
            path: store.into(),
            now: None,
            restructured: None,
            refers_out: false,
        };
        let edited = is_edited.then(|| "ServerStorage".to_string());
        let edited = edited.into_iter().collect::<BTreeSet<_>>();
        stage_instance_stores(&args, &files, (&[gone], &edited), &mut stage)?;
        stage.finish_projection(false)?;
        stage.publish(&root, false)?;
        assert!(!root.join(store).exists(), "{is_edited}");
        assert_eq!(fs::read(root.join(script))?, b"return 0", "{is_edited}");
    }
    Ok(())
}

#[test]
fn files_of_a_service_are_written_beside_one_the_project_maps() -> Result<()> {
    use super::instance_pull::stage_instance_stores;
    use clap::Parser;
    let mount = r#""mounts":[{"source":"lib","target":"ReplicatedStorage.Lib"}]"#;
    let tree = r#""tree":{"ReplicatedStorage":{"Lib":{"$path":"lib"}},"Lighting":{"$properties":{"ClockTime":3}}}"#;
    let [kit, own] = ["lib/Kit.luau", "src/ReplicatedStorage/Own.luau"];
    let [script, store] = ["src/ServerStorage/F.luau", "instances/ServerStorage.renium"];
    let [held, moved] = [0.0, 0.5].map(|transparency| {
        encoded(&settings_document(vec![
            row("ss", "ServerStorage", "ServerStorage", None, json!({})),
            row("f", "F", "ModuleScript", Some(0), json!({})),
            row(
                "p",
                "P",
                "Part",
                Some(0),
                json!({"Transparency": transparency}),
            ),
        ]))
    });
    for mapping in [mount, tree] {
        let root = crate::tests::support::temp_dir("beside-mapped");
        let _cleanup = OnDrop::new(|| {
            let _ = fs::remove_dir_all(&root);
        });
        let write = |path: &str, bytes: &[u8]| -> Result<()> {
            let path = root.join(path);
            fs::create_dir_all(path.parent().context("a file has a folder")?)?;
            Ok(fs::write(path, bytes)?)
        };
        let project = format!(r#"{{"schemaVersion":1,"sourceRoot":"src",{mapping}}}"#);
        write("renium.project.jsonc", project.as_bytes())?;
        write(store, &held)?;
        for path in [kit, own, script] {
            write(path, b"return 0")?;
        }
        let mut args = crate::cli::PullArgs::try_parse_from(["pull"])?;
        (args.project_root, args.src_dir) = (root.clone(), "src".into());
        let mut stage =
            ExportProjectStage::create(&root, &args.src_dir, &["ReplicatedStorage".into()])?;
        for path in [
            "ReplicatedStorage/Lib/Kit.luau",
            "ReplicatedStorage/Own.luau",
        ] {
            let captured = stage.import_project_root.join(path);
            assert!(captured.is_file(), "{}", captured.display());
            fs::write(captured, "return 1")?;
        }
        let touched = |path: &str, now: &[u8]| TouchedStore {
            service: "ServerStorage".into(),
            path: path.into(),
            now: Some(now.into()),
            restructured: None,
            refers_out: false,
        };
        let written = [touched(script, b"return 1"), touched(store, &moved)];
        let paths = written.iter().map(|file| file.path.clone());
        let files = capture_snapshot(&root, &paths.collect::<Vec<_>>())?;
        stage_instance_stores(&args, &files, (&written, &BTreeSet::new()), &mut stage)?;
        stage.finish_projection(false)?;
        stage.publish(&root, false)?;
        for path in [kit, own, script] {
            assert_eq!(
                fs::read_to_string(root.join(path))?,
                "return 1",
                "{mapping} {path}"
            );
        }
        assert_eq!(fs::read(root.join(store))?, moved, "{mapping}");
        assert_eq!(
            fs::read(root.join("renium.project.jsonc"))?,
            project.as_bytes()
        );
    }
    Ok(())
}

/// What one instance changed in Studio goes into the store by itself, unless a
/// filter may keep some of it from the files.
#[test]
fn a_change_a_filter_names_is_left_to_the_whole_service() {
    let store = PathBuf::from("instances/Workspace.renium");
    let script = PathBuf::from("src/Workspace/Model/Main.server.luau");
    let of = |id: &str, name: &str, class: &str, parent| row(id, name, class, parent, json!({}));
    let held = || {
        edited(|place| {
            for (id, name) in [("aside", "Aside"), ("main", "Main")] {
                place.instances.push(of(id, name, "Script", Some(2)));
            }
            instance(place, "p2").attributes = json!({"Price": 1}).as_object().unwrap().clone();
        })
    };
    let quick = |filter: Value, edit: &dyn Fn(&mut SettingsBytecode), edited: Option<&Path>| {
        let root = temp_dir("pull-beside-a-filter");
        let project = json!({"schemaVersion": 1, "filters": [filter]});
        let project_file = root.join("renium.project.jsonc");
        fs::write(&project_file, project.to_string()).unwrap();
        let _project = crate::app::context::select_automation_for_thread(None, project_file, None);
        let mut now = held();
        edit(&mut now);
        let files = ProjectSnapshot {
            entries: [
                (store.clone(), SnapshotEntry::file(encoded(&held()))),
                (script.clone(), SnapshotEntry::file(b"return 1".to_vec())),
            ]
            .into_iter()
            .collect(),
        };
        let moved = StudioMoved {
            services: BTreeSet::from(["Workspace".to_string()]),
            touched: BTreeMap::from([("Workspace".into(), Some(vec![touched("one", &P1, &[])]))]),
            ..Default::default()
        };
        let moved = moved.mapped_whole(&root).unwrap();
        let (path, now) = match edited {
            Some(script) => (script, b"return 2".to_vec()),
            None => (&*store, encoded(&now)),
        };
        let taken = taken_in_parts((&files, &Sent::default()), &moved, |_| {
            Ok(Ok(TouchedStores {
                stores: vec![TouchedStore {
                    service: "Workspace".into(),
                    path: path.to_path_buf(),
                    now: Some(now.clone().into()),
                    restructured: None,
                    refers_out: false,
                }],
                premise: ScopedPremise::Held,
                kept: None,
                whole: BTreeSet::new(),
            }))
        });
        let taken = taken.unwrap();
        assert_ne!(taken.stores.is_empty(), taken.whole.is_empty());
        !taken.stores.is_empty()
    };
    let seen = |place: &mut SettingsBytecode| set(place, "p1", "Transparency", json!(0.5));
    let priced = |place: &mut SettingsBytecode| {
        instance(place, "p2").attributes["Price"] = json!(2);
    };
    let came = |place: &mut SettingsBytecode| {
        place
            .instances
            .push(of("fire", "Fire", "Sparkles", Some(3)));
    };
    let left = |place: &mut SettingsBytecode| _ = place.instances.pop();
    let tagged = |place: &mut SettingsBytecode| set(place, "p1", "Tags", json!(["Draft"]));
    let went = |place: &mut SettingsBytecode| instance(place, "p1").parent_index = Some(0);
    let nothing = |_: &mut SettingsBytecode| {};
    for (filter, edit, is_script, is_quick) in [
        (
            json!({"class": "Sparkles"}),
            &seen as &dyn Fn(&mut _),
            false,
            true,
        ),
        (json!({"class": "Sparkles"}), &came, false, false),
        (json!({"class": "Decal"}), &seen, false, true),
        (json!({"class": "Part"}), &seen, false, false),
        (
            json!({"class": "Part", "action": "include"}),
            &seen,
            false,
            true,
        ),
        (
            json!({"class": "Part", "direction": "files-to-studio"}),
            &seen,
            false,
            true,
        ),
        (
            json!({"class": "Part", "direction": "studio-to-files"}),
            &seen,
            false,
            false,
        ),
        (json!({"isA": "Folder"}), &seen, false, false),
        (json!({"glob": "Workspace/Model/P1"}), &seen, false, false),
        (json!({"glob": "Workspace/Model/P1"}), &went, false, false),
        (json!({"glob": "Workspace/P1"}), &went, false, false),
        (json!({"glob": "Workspace/Other/**"}), &went, false, true),
        (json!({"property": "Transparency"}), &seen, false, false),
        (json!({"property": "Anchored"}), &seen, false, true),
        (json!({"attribute": "Price"}), &priced, false, false),
        (json!({"attribute": "Price"}), &seen, false, true),
        (json!({"tag": "Draft"}), &tagged, false, false),
        (json!({"tag": "Draft"}), &seen, false, true),
        (json!({"class": "Script"}), &left, false, false),
        (json!({"class": "Script"}), &nothing, true, false),
        (json!({"property": "Source"}), &nothing, true, false),
        (json!({"class": "Part"}), &nothing, true, true),
        // What the filter names is another value, another script or elsewhere.
        (json!({"property": "Disabled"}), &nothing, true, true),
        (json!({"attribute": "Source"}), &nothing, true, true),
        (
            json!({"property": "Source", "glob": "Workspace/Model/Aside"}),
            &nothing,
            true,
            true,
        ),
        (
            json!({"property": "Source", "glob": "Workspace/Model/Main"}),
            &nothing,
            true,
            false,
        ),
        (
            json!({"property": "Transparency", "glob": "Workspace/Other/**"}),
            &seen,
            false,
            true,
        ),
        (json!({"glob": "Workspace/Model"}), &seen, false, false),
    ] {
        let edited = is_script.then_some(&*script);
        assert_eq!(quick(filter.clone(), edit, edited), is_quick, "{filter}");
    }
    // The file of a script that got something below it.
    let with_folder = Path::new("src/Workspace/Model/Main/init.server.luau");
    let filter = json!({"property": "Source"});
    assert!(!quick(filter, &nothing, Some(with_folder)));
}

/// Studio names what a push wrote by its place, which says nothing of one that
/// shares it.
#[test]
fn a_push_is_known_by_the_values_it_sent_where_one_instance_has_the_place() -> Result<()> {
    let twin = |place: &mut SettingsBytecode| {
        (place.instances).push(row("twin", "P1", "Part", Some(2), json!({})));
    };
    let store = PathBuf::from("instances/Workspace.renium");
    let of_push = |with_twin: bool, entry: TouchedInstance| {
        let side = |shown: f64| {
            let mut place = edited(|place| set(place, "p1", "Transparency", json!(shown)));
            if with_twin {
                twin(&mut place);
            }
            SnapshotEntry::file(encoded(&place))
        };
        let scope = ProofScope::Services {
            services: ["Workspace".to_string()].into(),
            touched: BTreeMap::from([("Workspace".to_string(), Some(vec![entry]))]),
            values_only: BTreeSet::new(),
        };
        is_of_push(&scope, &[(store.clone(), [side(0.25), side(0.5)])])
    };
    let sent = || touched("p1", &P1, &["Transparency"]);
    assert!(of_push(false, sent())?);
    assert!(!of_push(true, sent())?);
    assert!(!of_push(false, touched("p1", &P1, &["Reflectance"]))?);
    assert!(!of_push(false, touched("p2", &P2, &["Transparency"]))?);
    Ok(())
}

/// A capture of one instance alone holds no reference: where a push gave it
/// another one since the last pull, all of its service is captured.
#[test]
fn an_instance_above_many_is_not_pulled_alone_after_a_push_of_its_reference() {
    use crate::automation::reconcile::structure_pull::{CapturedRows, PushedStore, StructurePull};
    let store = |target: usize| {
        let named = |number: usize| json!({"UniqueId": unique_id(&format!("u{number}"))});
        let mut holder = named(2);
        holder["Value"] = json!({"_type": "Ref", "instanceIndex": target});
        let mut rows = vec![
            row("1", "Workspace", "Workspace", None, named(1)),
            row("2", "Box", "ObjectValue", Some(0), holder),
        ];
        rows.extend((3..20).map(|number: usize| {
            let (id, name) = (number.to_string(), format!("Part{number}"));
            row(&id, &name, "Part", Some(1), named(number))
        }));
        encoded(&settings_document(rows))
    };
    let (held, files) = (store(3), store(4));
    let known = |numbers: &[u64]| numbers.iter().map(|n| Some(format!("u{n}"))).collect();
    let target = ["Workspace".to_string()];
    let mut changed = touched("0_2", &["Workspace", "Box"], &[]);
    changed.fields.as_mut().unwrap().attributes = true;
    let changed = [changed];
    let attributes = Map::from_iter([("Mine".to_string(), json!(7))]);
    let pull = |pushed: Option<&PushedStore<'_>>| {
        let mut plan = StructurePull::plan(&target, &held, &changed, &known)?;
        assert_eq!((plan.alone.len(), plan.roots.len()), (1, 0));
        let references = plan.references().unwrap();
        let values = Map::from_iter([("UniqueId".to_string(), unique_id("u2"))]);
        let captured = CapturedRows {
            alone: vec![CapturedInstance {
                name: "Box".into(),
                class_name: "ObjectValue".into(),
                parent: None,
                values: CapturedValues {
                    properties: values,
                    attributes: attributes.clone(),
                    overlaid: Default::default(),
                },
            }],
            ..CapturedRows::default()
        };
        let taken = plan.apply(captured, &known, (&references, None, true), pushed)?;
        let now = decode_settings_bytecode(&taken.store.unwrap().0).unwrap();
        Ok::<_, String>(now.instances[1].attributes.clone())
    };
    assert_eq!(pull(None), Ok(attributes.clone()));
    let pushed = PushedStore::of(&held, &files).unwrap();
    assert!(pushed.is_some());
    assert!(
        pull(pushed.as_ref())
            .unwrap_err()
            .contains("a push sent it")
    );
}
