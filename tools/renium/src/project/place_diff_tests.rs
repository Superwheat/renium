use super::*;
use clap::Parser;
use rbx_dom_weak::{
    InstanceBuilder,
    types::{Attributes, BinaryString, CFrame, Matrix3, Vector3},
};

#[test]
fn changed_field_scan_knows_class_defaults_and_asset_spellings() {
    let saved = serde_json::from_value::<Map<String, Value>>(json!({
        "Gravity": 196.2,
        "StreamingEnabled": false,
        "FallenPartsDestroyHeight": -500.0,
    }))
    .unwrap();
    let project =
        serde_json::from_value::<Map<String, Value>>(json!({"FallenPartsDestroyHeight": -500.0}))
            .unwrap();
    assert!(
        changed_fields_of(Some("Workspace"), &saved, &project, false).is_empty(),
        "a saved place spells every field, a project only the ones off their default"
    );
    let mut lighter = saved.clone();
    lighter["Gravity"] = json!(50.0);
    assert_eq!(
        changed_fields_of(Some("Workspace"), &lighter, &project, false),
        json!([{"name":"Gravity"}]).as_array().unwrap().clone()
    );
    assert_eq!(
        changed_fields(&saved, &project, false).len(),
        2,
        "without a class nothing is a default"
    );
    let icon = serde_json::from_value::<Map<String, Value>>(json!({"ExplorerIconContent": ""}));
    let (icon, none) = (icon.unwrap(), Map::new());
    assert!(changed_fields_of(Some("Folder"), &icon, &none, false).is_empty());
    assert_eq!(changed_fields(&icon, &none, false).len(), 1);
    let players = |count| Map::from_iter([("PreferredPlayers".to_string(), json!(count))]);
    let differ = |other: &Map<String, Value>| {
        !changed_fields_of(Some("Players"), &players(1), other, false).is_empty()
    };
    assert!(!differ(&none) && differ(&players(8)));
    let turned = |x| {
        let angle = json!({"_type": "Vector3", "x": x, "y": 0.0, "z": 0.0});
        Map::from_iter([("Orientation".to_string(), angle)])
    };
    for (class, other, differs) in [
        ("DragDetector", -22.326841, 0),
        ("DragDetector", -22.33, 1),
        ("Attachment", -22.326841, 1),
    ] {
        let changed = changed_fields_of(Some(class), &turned(-22.326818), &turned(other), false);
        assert_eq!(changed.len(), differs, "{class} {other}");
    }

    let named = |wanted| known_name("class", wanted, ["Part", "MeshPart"].into_iter());
    assert_eq!(named("part").unwrap(), "Part");
    let unknown = named("Prat").unwrap_err().to_string();
    assert_eq!(unknown, "No class is named Prat; nearest: Part");

    let mut place = WeakDom::new(InstanceBuilder::new("DataModel"));
    place.insert(
        place.root_ref(),
        InstanceBuilder::new("Workspace")
            .with_property("Gravity", 50.0f32)
            .with_property(
                "CSGAsyncDynamicCollision",
                rbx_dom_weak::types::Enum::from_u32(0),
            )
            .with_property("SignalBehavior", rbx_dom_weak::types::Enum::from_u32(2))
            .with_property(
                "CollisionGroupData",
                rbx_dom_weak::types::BinaryString::new(),
            )
            .with_property(
                "WorldPivotData",
                CFrame::new(Vector3::new(0.0, 0.0, 0.0), Matrix3::identity()),
            ),
    );
    place.insert(
        place.root_ref(),
        InstanceBuilder::new("Lighting")
            .with_property("Technology", rbx_dom_weak::types::Enum::from_u32(3)),
    );
    place.insert(
        place.root_ref(),
        InstanceBuilder::new("StarterPlayer")
            .with_property("GameSettingsAssetIDFace", 0i64)
            .with_property("CharacterWalkSpeed", 16.0f32),
    );
    let materials = place.insert(
        place.root_ref(),
        InstanceBuilder::new("MaterialService").with_property("Use2022MaterialsXml", true),
    );
    let omitted = omit_unsaved_service_properties(&mut place).unwrap();
    let materials = place.get_by_ref(materials).unwrap();
    assert_eq!(
        materials.properties.len(),
        1,
        "a project holds Use2022Materials"
    );
    assert_eq!(
        omitted,
        BTreeMap::from([
            ("CSGAsyncDynamicCollision".to_string(), 1),
            ("GameSettingsAssetIDFace".to_string(), 1),
            ("SignalBehavior".to_string(), 1),
            ("WorldPivotData".to_string(), 1),
        ]),
        "Studio's own service state the project never carries"
    );
    let workspace = place.get_by_ref(place.root().children()[0]).unwrap();
    for (name, kept) in [
        ("Gravity", true),
        ("CollisionGroupData", true),
        ("SignalBehavior", false),
        ("WorldPivotData", false),
    ] {
        let held = workspace.properties.contains_key(&name.into());
        assert_eq!(held, kept, "{name}");
    }
    let groups = |base64: &str| {
        let value = json!({"_type": "BinaryString", "base64": base64});
        Map::from_iter([("CollisionGroupData".to_string(), value)])
    };
    for (encoded, changed) in [
        ("AQEABP////8HRGVmYXVsdA==", 0),
        ("AQIABP////8HRGVmYXVsdAEE/////wRDYXJz", 1),
    ] {
        let changes = changed_fields_of(Some("Workspace"), &groups(encoded), &Map::new(), false);
        assert_eq!(changes.len(), changed, "{encoded}");
    }
    let attribute =
        serde_json::from_value::<Map<String, Value>>(json!({"Anchored": false})).unwrap();
    assert_eq!(
        changed_fields(&attribute, &Map::new(), false),
        json!([{"name":"Anchored"}]).as_array().unwrap().clone(),
        "an attribute named like a property is still a deletion"
    );
    let placeholder = serde_json::from_value::<Map<String, Value>>(json!({
        "PhysicalConfigData": {"_type": "BinaryString", "base64": "Q1NHUEhTAAAAAEJMT0NL"},
    }))
    .unwrap();
    // A box placeholder is reported even if a default happened to match, but
    // stands for nothing where there is no mesh.
    for (mesh, changed) in [("MeshContent", 1), ("CanCollide", 0)] {
        let bare = Map::from_iter([(mesh.to_string(), json!("rbxassetid://1"))]);
        let mut saved = placeholder.clone();
        saved.extend(bare.clone());
        let changes = changed_fields_of(Some("MeshPart"), &saved, &bare, false);
        assert_eq!(changes.len(), changed, "{mesh}");
    }
    for (fidelity, changed) in [("Box", 0), ("Hull", 1)] {
        let mut pulled = placeholder.clone();
        let fidelity =
            json!({"_type": "EnumItem", "enumType": "CollisionFidelity", "name": fidelity});
        pulled.insert("CollisionFidelity".into(), fidelity);
        assert_eq!(
            changed_fields_of(Some("MeshPart"), &placeholder, &pulled, false).len(),
            changed
        );
    }
    let state = |state: i32| Map::from_iter([("ModifiedState".to_string(), json!(state))]);
    assert!(changed_fields_of(Some("PackageLink"), &state(1), &state(-1), false).is_empty());

    let url = serde_json::from_value::<Map<String, Value>>(
        json!({"TextureContent": "http://www.roblox.com/asset/?id=13125202269"}),
    )
    .unwrap();
    let uri = serde_json::from_value::<Map<String, Value>>(
        json!({"TextureContent": "rbxassetid://13125202269"}),
    )
    .unwrap();
    assert!(changed_fields_of(Some("Decal"), &url, &uri, false).is_empty());
    let other = serde_json::from_value::<Map<String, Value>>(
        json!({"TextureContent": "rbxassetid://13125202270"}),
    )
    .unwrap();
    assert_eq!(
        changed_fields_of(Some("Decal"), &url, &other, false).len(),
        1
    );
}

#[test]
fn a_text_a_hull_and_a_turn_are_no_noise_of_a_save() {
    let url = |id: &str| {
        let text = format!("http://www.roblox.com/asset/?id={id}");
        Map::from_iter([("Value".to_string(), json!(text))])
    };
    let uri = Map::from_iter([("Value".to_string(), json!("rbxassetid://5"))]);
    assert_eq!(
        changed_fields_of(Some("StringValue"), &url("5"), &uri, false).len(),
        1,
        "a text is no asset"
    );
    let hull = crate::settings::equivalence::reflection_default_settings_value(
        rbx_reflection_database::get().unwrap(),
        "MeshPart",
        "PhysicalConfigData",
    );
    let mesh = Map::from_iter([("MeshId".to_string(), json!("rbxassetid://5"))]);
    let mut cooked = mesh.clone();
    cooked.extend(hull.map(|hull| ("PhysicalConfigData".to_string(), hull)));
    assert_eq!(cooked.len(), 2);
    let changed = changed_fields_of(Some("MeshPart"), &cooked, &mesh, false);
    assert_eq!(changed.len(), 1, "a hull is none that is left out");
    let placed = |at: usize, by: f64| {
        let mut own = [0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
        own[at] += by;
        json!({"_type": "CFrame", "components": own})
    };
    for (at, by, noise) in [(0, 5e-4, true), (0, 2e-3, false), (4, 5e-4, false)] {
        let same = field_noise(Some(&placed(at, 0.0)), Some(&placed(at, by)));
        assert_eq!(same, noise, "{at} by {by}");
    }
}

/// `compare` of DOMs at hand.
fn compare(
    before: impl ComparedDom,
    after: impl ComparedDom,
    services: &BTreeSet<String>,
    args: &ComparePlaceArgs,
) -> Result<Value> {
    if let Ok(Some(result)) = compare_by_rows(before.borrow(), after.borrow(), services, args) {
        return Ok(result);
    }
    compare_whole(before, after, services, args)
}

fn args(extra: &[&str]) -> ComparePlaceArgs {
    ComparePlaceArgs::try_parse_from(
        ["cmp", "Before.rbxl", "--full"]
            .into_iter()
            .chain(extra.iter().copied()),
    )
    .unwrap()
}

#[test]
fn subtree_bounds_include_unchanged_parts_and_exclude_siblings() {
    fn place() -> Result<WeakDom> {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let workspace = dom.insert(dom.root_ref(), InstanceBuilder::new("Workspace"));
        let area = dom.insert(workspace, InstanceBuilder::new("Folder").with_name("Area"));
        dom.insert(
            area,
            InstanceBuilder::new("Part")
                .with_name("Origin")
                .with_property("size", Vector3::new(8., 4., 8.))
                .with_property(
                    "CFrame",
                    CFrame::new(Vector3::new(0., 0., 0.), Matrix3::identity()),
                ),
        );
        for (parent, x) in [(area, 10.), (workspace, 100.)] {
            dom.insert(
                parent,
                InstanceBuilder::new("Part")
                    .with_property("size", Vector3::new(6., 4., 8.))
                    .with_property(
                        "CFrame",
                        CFrame::new(Vector3::new(x, 2., 5.), Matrix3::identity()),
                    ),
            );
        }
        Ok(dom)
    }
    let result = super::compare(
        &place,
        &place,
        None,
        &args(&["--path", "Workspace.Area", "--bounds"]),
        false,
    )
    .unwrap();
    assert_eq!(result["subtrees"]["after"]["count"], 3, "{result}");
    assert_eq!(
        result["subtrees"]["after"]["bounds"]["min"],
        json!([-4., -2., -4.]),
        "{result}"
    );
    assert_eq!(
        result["subtrees"]["before"]["bounds"]["max"],
        json!([13., 4., 9.]),
        "{result}"
    );
}

#[test]
fn subtree_selectors_cover_moves_literal_names_ordinals_and_descendant_values() -> Result<()> {
    let door_id = rbx_dom_weak::types::UniqueId::now().unwrap();
    let place = |moved: bool| {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let workspace = dom.insert(dom.root_ref(), InstanceBuilder::new("Workspace"));
        let map = dom.insert(
            workspace,
            InstanceBuilder::new("Folder").with_name("Map.v1"),
        );
        dom.insert(map, InstanceBuilder::new("Folder").with_name("Pad"));
        let pad = dom.insert(map, InstanceBuilder::new("Folder").with_name("Pad"));
        dom.insert(
            if moved { workspace } else { pad },
            InstanceBuilder::new("Part")
                .with_name("Door")
                .with_property("UniqueId", door_id),
        );
        if !moved {
            let removed = dom.insert(pad, InstanceBuilder::new("Folder").with_name("Removed"));
            dom.insert(
                removed,
                InstanceBuilder::new("StringValue").with_property("Value", "kept"),
            );
        }
        dom
    };
    let services = BTreeSet::from(["Workspace".to_owned()]);
    let path = r#"["Workspace","Map.v1","Pad[2]"]"#;
    let compared = |path| {
        let args = args(&["--path", path, "--values"]);
        compare(place(false), place(true), &services, &args)
    };
    let result = compared(path)?;
    for same in ["Workspace.Map.v1.Pad[2]", "map.v1/Pad[2]"] {
        let mut other = compared(same)?;
        other["subtrees"]["paths"] = json!([path]);
        assert_eq!(other, result, "{same}");
    }
    assert_eq!(result["subtrees"]["before"]["count"], 4, "{result}");
    assert_eq!(result["subtrees"]["after"]["count"], 1);
    assert_eq!(result["matches"], false);
    let door = &result["differences"][1];
    assert_eq!(door["kind"], "moved", "{result}");
    assert_eq!(door["after"]["path"], json!(["Workspace", "Door"]));
    assert!(
        result["differences"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["descendantValues"][0]["properties"]["Value"] == "kept"),
        "{result}"
    );
    let missing = compare(
        place(false),
        place(true),
        &services,
        &args(&["--path", path, "--path", "Workspace.Typo"]),
    )
    .unwrap_err();
    assert!(missing.to_string().contains("Workspace.Typo"));
    Ok(())
}

#[test]
fn a_reference_to_another_twin_is_the_difference() {
    let place = |light: [f32; 5], target: usize| {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let workspace = dom.insert(dom.root_ref(), InstanceBuilder::new("Workspace"));
        let bricks = light.map(|light| {
            let brick = InstanceBuilder::new("Part").with_name("Brick");
            dom.insert(workspace, brick.with_property("Transparency", light))
        });
        let near = InstanceBuilder::new("ObjectValue").with_name("Near");
        dom.insert(workspace, near.with_property("Value", bricks[target]));
        dom
    };
    let services = BTreeSet::from(["Workspace".to_owned()]);
    let (before, after) = (
        place([0.1, 0.9, 0.9, 0.4, 0.5], 4),
        place([0.1, 0.7, 0.7, 0.4, 0.5], 3),
    );
    let args = args(&["--values"]);
    let by_rows = compare_by_rows(&before, &after, &services, &args).unwrap();
    let whole = compare_whole(&before, &after, &services, &args).unwrap();
    assert_eq!(by_rows.as_ref(), Some(&whole));
    let differences = whole["differences"].as_array().unwrap();
    let told = (differences.iter())
        .map(|one| one["after"]["path"][1].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(told, ["Brick[2]", "Brick[3]", "Near"], "{whole}");
}

#[test]
fn failed_place_encoding_preserves_the_existing_file() {
    let root =
        crate::system::files::create_unique_directory(&std::env::temp_dir(), "renium-place-diff-")
            .unwrap();
    let _cleanup = crate::system::files::OnDrop::new(|| {
        let _ = std::fs::remove_dir_all(&root);
    });
    let mut invalid = WeakDom::new(InstanceBuilder::new("DataModel"));
    invalid.insert(
        invalid.root_ref(),
        InstanceBuilder::new("Part").with_property(
            "Unencodable",
            rbx_dom_weak::types::Region3::new(
                rbx_dom_weak::types::Vector3::new(0.0, 0.0, 0.0),
                rbx_dom_weak::types::Vector3::new(1.0, 1.0, 1.0),
            ),
        ),
    );
    for extension in ["rbxl", "rbxlx"] {
        let path = root.join(format!("existing.{extension}"));
        std::fs::write(&path, b"existing place").unwrap();
        assert!(
            crate::rbx::model::RbxPlaceFormat::from_path(&path)
                .unwrap()
                .write(&path, &invalid, invalid.root().children())
                .is_err()
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"existing place");
    }
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 2);
}

fn lighting_fixture(state: i32, technology: u32, marker: bool, original: Option<i32>) -> WeakDom {
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.insert(dom.root_ref(), InstanceBuilder::new("Workspace"));
    dom.insert(
        root,
        InstanceBuilder::new("WeldConstraint").with_property("State", state),
    );
    dom.insert(
        root,
        InstanceBuilder::new("MeshPart").with_property(
            "PhysicalConfigData",
            rbx_dom_weak::types::SharedString::new(vec![state as u8, 7]),
        ),
    );
    let mut attributes = Attributes::new();
    if marker {
        attributes.insert(
            "RBX_LightingTechnologyUnifiedMigration".to_string(),
            Variant::Bool(true),
        );
    }
    if let Some(original) = original {
        attributes.insert(
            "RBX_OriginalTechnologyOnFileLoad".to_string(),
            Variant::Int32(original),
        );
    }
    dom.insert(
        dom.root_ref(),
        InstanceBuilder::new("Lighting")
            .with_property(
                "Technology",
                rbx_dom_weak::types::Enum::from_u32(technology),
            )
            .with_property("Attributes", attributes),
    );
    dom
}

#[test]
fn full_diff_skips_engine_managed_values_and_migration_markers() {
    let services = BTreeSet::from(["Workspace".to_string(), "Lighting".to_string()]);
    let result = compare(
        lighting_fixture(1, 4, true, Some(4)),
        lighting_fixture(2, 5, true, None),
        &services,
        &args(&[]),
    )
    .unwrap();
    assert_eq!(result["matches"], true, "{result}");
    assert_eq!(result["engineManagedProperties"]["State"], 2);
    assert_eq!(result["engineManagedProperties"]["PhysicalConfigData"], 2);
    assert_eq!(result["engineManagedProperties"]["Technology"], 1);
    assert_eq!(
        result["engineManagedProperties"]["RBX_OriginalTechnologyOnFileLoad"],
        1
    );
    let off = compare(
        lighting_fixture(1, 4, true, Some(4)),
        lighting_fixture(0, 5, true, None),
        &services,
        &args(&[]),
    )
    .unwrap();
    assert_eq!(off["changed"], 1, "a weld that is off: {off}");
    for absent in ["oneSidedProperties", "notCapturedProjectProperties"] {
        assert!(off.get(absent).is_none(), "{off}");
    }
    for (before, after) in [(true, false), (false, true)] {
        let unified = compare(
            lighting_fixture(1, 4, before, None),
            lighting_fixture(1, 5, after, None),
            &services,
            &args(&[]),
        )
        .unwrap();
        let managed = &unified["engineManagedProperties"]["Technology"];
        assert_eq!(managed, 1, "{before} {after}: {unified}");
    }
    let legacy = compare(
        lighting_fixture(1, 4, false, None),
        lighting_fixture(1, 5, false, None),
        &services,
        &args(&["--values"]),
    )
    .unwrap();
    assert_eq!(legacy["changed"], 1, "{legacy}");
    assert_eq!(
        legacy["differences"][0]["properties"][0]["name"],
        "Technology"
    );
    assert!(
        legacy["engineManagedProperties"]
            .get("Technology")
            .is_none()
    );
}

#[test]
fn a_comparison_of_named_properties_tells_no_attribute() {
    let place = |seen: f32, wave: i32| {
        let attributes = [("Wave".to_string(), Variant::Int32(wave))];
        let part = InstanceBuilder::new("Part")
            .with_property("Transparency", seen)
            .with_property("Reflectance", seen)
            .with_property("Attributes", Attributes::from_iter(attributes));
        let workspace = InstanceBuilder::new("Workspace").with_child(part);
        WeakDom::new(InstanceBuilder::new("DataModel").with_child(workspace))
    };
    let services = BTreeSet::from(["Workspace".to_string()]);
    for (extra, told) in [
        (&[][..], "Reflectance, Transparency, @Wave"),
        (&["--props", "Transparency"], "Transparency"),
    ] {
        let result = compare(place(0.0, 1), place(0.5, 2), &services, &args(extra)).unwrap();
        let expected = format!("changed Part Workspace.Part: {told}");
        assert_eq!(result["differences"][0], expected, "{result}");
    }
}

/// One store was written again since Studio knows a member, another was not.
#[test]
fn a_member_older_stores_lack_is_no_difference() {
    let place = |older: &[usize], rate: f32| {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        for (row, service) in ["Workspace", "ReplicatedStorage"].into_iter().enumerate() {
            let service = dom.insert(dom.root_ref(), InstanceBuilder::new(service));
            for name in ["Smoke", "Smoke", "Fire"] {
                let mut emitter = InstanceBuilder::new("ParticleEmitter")
                    .with_name(name)
                    .with_property("Rate", rate);
                if !older.contains(&row) {
                    emitter = emitter.with_property("AlphaErosionOfTests", 0.5f32);
                }
                dom.insert(service, emitter);
            }
        }
        dom
    };
    let services = BTreeSet::from(["Workspace".to_string(), "ReplicatedStorage".to_string()]);
    for older in [&[1][..], &[0, 1]] {
        let same = compare(place(&[], 5.0), place(older, 5.0), &services, &args(&[])).unwrap();
        assert_eq!(same["matches"], true, "{same}");
        assert_eq!(
            same["oneSidedProperties"]["AlphaErosionOfTests"],
            3 * older.len()
        );
        let sides = crate::project::place_diff_words::Sides {
            before: "Live.rbxl",
            after: "Mine.rbxl",
        };
        assert_eq!(
            crate::project::place_diff_words::text(&same, &sides, None),
            "Live.rbxl and Mine.rbxl hold the same; not compared: AlphaErosionOfTests"
        );
    }
    // One that is new says it as little as those that were there.
    let mut more = place(&[], 5.0);
    let workspace = more.root().children()[0];
    let sparks = InstanceBuilder::new("ParticleEmitter")
        .with_name("Sparks")
        .with_property("Rate", 7.0f32)
        .with_property("AlphaErosionOfTests", 0.5f32);
    more.insert(workspace, sparks);
    let values = args(&["--values"]);
    let more = compare(place(&[0, 1], 5.0), more, &services, &values).unwrap();
    assert_eq!(more["added"], 1, "{more}");
    assert_eq!(more["oneSidedProperties"]["AlphaErosionOfTests"], 7);
    let told = more["differences"].to_string();
    assert!(
        told.contains("Rate") && !told.contains("AlphaErosion"),
        "{told}"
    );

    let edited = compare(place(&[], 5.0), place(&[1], 9.0), &services, &args(&[])).unwrap();
    assert_eq!(edited["changed"], 6, "{edited}");
    let mut tagged = place(&[1], 5.0);
    let smoke = (tagged.descendants().find(|node| node.name == "Smoke")).unwrap();
    let smoke = smoke.referent();
    let tags = rbx_dom_weak::types::Tags::from(vec!["Hot".to_string()]);
    let properties = &mut tagged.get_by_ref_mut(smoke).unwrap().properties;
    properties.insert(rbx_dom_weak::ustr("Tags"), tags.into());
    let tagged = compare(place(&[], 5.0), tagged, &services, &args(&[])).unwrap();
    assert_eq!(tagged["changed"], 1, "{tagged}");

    let ground = |cells: Option<u8>| {
        let mut terrain = InstanceBuilder::new("Terrain");
        if let Some(material) = cells {
            let grid = [&[1, 5][..], &[0; 12], &[material | 128, 255].repeat(128)].concat();
            terrain = terrain.with_property("SmoothGrid", Variant::BinaryString(grid.into()));
        }
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let workspace = InstanceBuilder::new("Workspace").with_child(terrain);
        dom.insert(dom.root_ref(), workspace);
        dom
    };
    for (cells, changed) in [(0, 0), (1, 1)] {
        let bare = compare(ground(Some(cells)), ground(None), &services, &args(&[])).unwrap();
        assert_eq!(bare["changed"], changed, "{bare}");
    }
    let mut grouped = ground(None);
    let workspace = grouped.root().children()[0];
    let groups = b"\x01\x02\x00\x04\xff\xff\xff\xff\x07Default\x01\x04\xff\xff\xff\xff\x04Cars";
    let groups = Variant::BinaryString(groups.to_vec().into());
    let workspace = grouped.get_by_ref_mut(workspace).unwrap();
    (workspace.properties).insert("CollisionGroupData".into(), groups);
    let grouped = compare(grouped, ground(None), &services, &args(&[])).unwrap();
    assert_eq!(grouped["changed"], 1, "{grouped}");
}

#[test]
fn modern_content_uri_aliases_match_legacy_and_dual_serialized_properties() {
    use rbx_dom_weak::types::{Content, ContentId};

    let services = BTreeSet::from(["Workspace".to_string()]);
    let pairs = [
        (
            "Union",
            "UnionOperation",
            "Content",
            "AssetId",
            "https://www.roblox.com//asset/?id=5882279398",
        ),
        (
            "Inter",
            "IntersectOperation",
            "Content",
            "AssetId",
            "rbxassetid://123456",
        ),
        (
            "Top",
            "Shirt",
            "ShirtTemplateContent",
            "ShirtTemplate",
            "http://www.roblox.com/asset/?id=6494025780",
        ),
        (
            "Bottom",
            "Pants",
            "PantsTemplateContent",
            "PantsTemplate",
            "http://www.roblox.com/asset/?id=6494081391",
        ),
        (
            "Print",
            "ShirtGraphic",
            "TextureContent",
            "Graphic",
            "http://www.roblox.com/asset/?id=6494081392",
        ),
        (
            "Cage",
            "WrapTarget",
            "HSRContent",
            "HSRAssetId",
            "https://assetdelivery.roblox.com/v1/asset?id=6494081393",
        ),
        (
            "Coat",
            "WrapLayer",
            "HSRContent",
            "HSRAssetId",
            "rbxassetid://6494081394",
        ),
    ];
    let build = |mode: &str| {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let workspace = dom.insert(dom.root_ref(), InstanceBuilder::new("Workspace"));
        for &(name, class, modern, legacy, uri) in &pairs {
            let mut builder = InstanceBuilder::new(class).with_name(name);
            match mode {
                "modern" => {
                    builder = builder.with_property(modern, Content::from_uri(uri));
                }
                "legacy" => {
                    builder = builder.with_property(legacy, ContentId::from(uri));
                }
                "dual" => {
                    builder = builder
                        .with_property(modern, Content::from_uri(uri))
                        .with_property(legacy, ContentId::from(uri));
                }
                "empty_modern_with_legacy" => {
                    builder = builder
                        .with_property(modern, Content::none())
                        .with_property(legacy, ContentId::from(uri));
                }
                "edited_modern" => {
                    let value = if name == "Union" {
                        "rbxassetid://999999"
                    } else {
                        uri
                    };
                    builder = builder.with_property(modern, Content::from_uri(value));
                }
                _ => unreachable!(),
            }
            dom.insert(workspace, builder);
        }
        dom
    };

    let modern = build("modern");
    for (label, other) in [
        ("dual", build("dual")),
        ("legacy", build("legacy")),
        (
            "empty_modern_with_legacy",
            build("empty_modern_with_legacy"),
        ),
    ] {
        for extra in [&[][..], &["--against", "Other.rbxl"][..]] {
            let args = args(extra);
            let by_rows = compare_by_rows(&modern, &other, &services, &args).unwrap();
            let whole = compare_whole(&modern, &other, &services, &args).unwrap();
            assert_eq!(by_rows.as_ref(), Some(&whole), "{label}: {extra:?}");
            assert_eq!(whole["changed"].as_u64(), Some(0), "{label}: {whole}");
            assert_eq!(whole["matches"], json!(true), "{label}: {whole}");
        }
    }

    let edited = build("edited_modern");
    let diff = compare_whole(&modern, &edited, &services, &args(&[])).unwrap();
    assert_eq!(diff["changed"].as_u64(), Some(1), "{diff}");

    let mut conflicting = WeakDom::new(InstanceBuilder::new("DataModel"));
    let workspace = conflicting.insert(conflicting.root_ref(), InstanceBuilder::new("Workspace"));
    conflicting.insert(
        workspace,
        InstanceBuilder::new("UnionOperation")
            .with_name("Conflict")
            .with_property("Content", Content::from_uri("rbxassetid://1"))
            .with_property("AssetId", ContentId::from("rbxassetid://2")),
    );
    let err = compare_whole(&conflicting, &conflicting, &services, &args(&[]))
        .expect_err("conflicting Content and AssetId URIs must error");
    assert!(
        err.to_string().contains("conflicting aliases"),
        "unexpected error: {err:#}"
    );

    let with_object_content = |target_name: &str| {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let workspace = dom.insert(dom.root_ref(), InstanceBuilder::new("Workspace"));
        let target = dom.insert(
            workspace,
            InstanceBuilder::new("Folder").with_name(target_name),
        );
        dom.insert(
            workspace,
            InstanceBuilder::new("UnionOperation")
                .with_name("ObjUnion")
                .with_property("Content", Content::from_referent(target))
                .with_property("AssetId", ContentId::from("rbxassetid://1")),
        );
        dom
    };
    let obj_a = with_object_content("TargetA");
    let obj_b = with_object_content("TargetB");
    let obj_diff = compare_whole(&obj_a, &obj_b, &services, &args(&[])).unwrap();
    assert!(
        obj_diff["changed"].as_u64().unwrap_or(0) >= 1,
        "object-backed Content must remain distinct from AssetId: {obj_diff}"
    );
    let mut without = with_object_content("TargetA");
    let union = (without.descendants())
        .find(|node| node.name == "ObjUnion")
        .map(|node| node.referent())
        .unwrap();
    let properties = &mut without.get_by_ref_mut(union).unwrap().properties;
    properties.remove(&rbx_dom_weak::ustr("Content")).unwrap();
    let against = args(&["--against", "Other.rbxl"]);
    let by_rows = compare_by_rows(&obj_a, &without, &services, &against).unwrap();
    let whole = compare_whole(&obj_a, &without, &services, &against).unwrap();
    assert_eq!(by_rows.as_ref(), Some(&whole));
    assert_eq!(whole["changed"], 1, "a reference taken away: {whole}");
}

/// Beside a project of scripts alone, the open place differs in what somebody
/// changed there and not in what Studio makes itself.
#[test]
fn studio_beside_scripts_differs_in_what_was_changed_there() {
    let services = crate::roblox::services::DEFAULT_SYNC_SERVICES
        .map(str::to_string)
        .into();
    let mut args = args(&["--against", "Mine.rbxl"]);
    args.words = true;
    let sides = crate::project::place_diff_words::Sides {
        before: "Studio (Shop.rbxl)",
        after: "files",
    };
    let sheet = |rule: InstanceBuilder| {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let service = InstanceBuilder::new("StarterGui").with_child(rule);
        dom.insert(dom.root_ref(), service);
        dom
    };
    let [rule, written] = [(); 2].map(|()| InstanceBuilder::new("StyleRule"));
    let written = written.with_property("Properties", BinaryString::from(vec![0; 4]));
    let result = compare(sheet(rule), sheet(written), &services, &args).unwrap();
    assert_eq!(result["matches"], true, "{result}");
    let words = |gravity: f32, brightness: f32| {
        let view = CFrame::new(Vector3::new(1.0, 2.0, 3.0), Matrix3::identity());
        let camera = InstanceBuilder::new("Camera").with_property("CFrame", view);
        let workspace = InstanceBuilder::new("Workspace")
            .with_property("CurrentCamera", Variant::Ref(camera.referent()))
            .with_property("Gravity", Variant::Float32(gravity))
            .with_child(camera)
            .with_child(InstanceBuilder::new("Terrain"));
        let lighting = InstanceBuilder::new("Lighting")
            .with_property("PrioritizeLightingQuality", Variant::Bool(true))
            .with_property("Brightness", Variant::Float32(brightness));
        let studio =
            WeakDom::new(InstanceBuilder::new("DataModel").with_children([workspace, lighting]));
        let scripts = InstanceBuilder::new("ServerScriptService");
        let files = WeakDom::new(InstanceBuilder::new("DataModel").with_child(scripts));
        let [studio, files] = [studio, files].map(|mut dom| {
            crate::rbx::model::add_what_studio_adds(&mut dom, &services);
            dom
        });
        let result = compare(studio, files, &services, &args).unwrap();
        crate::project::place_diff_words::text(&result, &sides, None)
    };
    assert_eq!(
        words(196.2, 1.0),
        "Studio (Shop.rbxl) and files hold the same"
    );
    // Rojo writes the hour as the number, Studio as the text.
    let hour = |name: &str, value: Variant| {
        let lighting = InstanceBuilder::new("Lighting").with_property(name, value);
        WeakDom::new(InstanceBuilder::new("DataModel").with_child(lighting))
    };
    for (text, same) in [("14:30:00", true), ("10:00:00", false)] {
        let studio = hour("TimeOfDay", Variant::String(text.into()));
        let files = hour("ClockTime", Variant::Float32(14.5));
        let result = compare(studio, files, &services, &args).unwrap();
        assert_eq!(result["matches"], same, "{result}");
    }
    assert_eq!(
        words(100.0, 3.0),
        "- Studio (Shop.rbxl)  + files
Lighting: Brightness 3 -> 1
Workspace: Gravity 100 -> 196.2 (default)
Everything else is the same"
    );
    // The place's name stands in the first line alone.
    let [studio, files] = [true, false].map(|has_fog| {
        let fog = has_fog.then(|| InstanceBuilder::new("Folder").with_name("Fog"));
        let lighting = InstanceBuilder::new("Lighting").with_children(fog);
        WeakDom::new(InstanceBuilder::new("DataModel").with_child(lighting))
    });
    let result = compare(studio, files, &services, &args).unwrap();
    let text = crate::project::place_diff_words::text(&result, &sides, None);
    assert!(text.contains("\nonly in Studio: "), "{text}");
}

/// The answer in words names every difference on a line and prints the
/// changed lines of scripts, so that nothing has to be asked again.
#[test]
fn differences_in_words_hold_the_changed_lines_and_values() {
    let script = |name: &str, source: &str| {
        InstanceBuilder::new("Script")
            .with_name(name)
            .with_property("Source", Variant::String(source.into()))
    };
    let part = |name: &str, x: f32| {
        InstanceBuilder::new("Part").with_name(name).with_property(
            "CFrame",
            CFrame::new(Vector3::new(x, 2.0, 5.0), Matrix3::identity()),
        )
    };
    let place = |live: bool| {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let by = if live { 0.0 } else { 10.0 };
        let seen = if live { 0.0f32 } else { 0.5 };
        let mut workspace = InstanceBuilder::new("Workspace").with_child(
            InstanceBuilder::new("Folder")
                .with_name("Tree")
                .with_child(part("Trunk", by))
                .with_child(part("Top", 1.0 + by).with_property("Transparency", seen)),
        );
        let seconds = if live { 6.0 } else { 7.5 };
        let mut server = InstanceBuilder::new("ServerScriptService").with_child(script(
            "Waves",
            &format!("local a = 1\nlocal b = 2\nlocal HORDE = {seconds}\nreturn a\n"),
        ));
        if live {
            server = server.with_child(script("LiveOps", "return true"));
        } else {
            workspace = workspace.with_child(
                InstanceBuilder::new("Model")
                    .with_name("Boss")
                    .with_child(part("Arm", 1.0))
                    .with_child(part("Leg", 2.0))
                    .with_child(script("Brain", "print('hi')\nreturn nil")),
            );
        }
        let mut lighting = InstanceBuilder::new("Lighting");
        if live {
            lighting = lighting.with_property("TimeOfDay", Variant::String("03:00:00".into()));
        }
        dom.insert(root, workspace);
        dom.insert(root, server);
        dom.insert(root, lighting);
        dom
    };
    let edited = |live: bool| {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let block = |name: &str, seen: f32| {
            let part = part(name, 1.0);
            match seen == 0.0 || live {
                true => part,
                false => part.with_property("Transparency", seen),
            }
        };
        let folder = |name: &str| InstanceBuilder::new("Folder").with_name(name);
        let mut shop = InstanceBuilder::new("Model").with_name("Shop");
        let counter = block("Counter", 0.0);
        if !live {
            shop = shop.with_property("PrimaryPart", counter.referent());
        }
        let mut workspace = InstanceBuilder::new("Workspace")
            .with_child(folder("Walls").with_children([0.7, 0.0, 0.3].map(|to| block("Part", to))))
            .with_child(
                folder("Zombies")
                    .with_children((1..=8).map(|number| block(&format!("Z{number}"), 0.25))),
            )
            .with_child(shop.with_child(counter));
        if live {
            workspace = workspace.with_child(folder("Gone"));
        }
        let logger = InstanceBuilder::new("ModuleScript")
            .with_name(if live { "Logger" } else { "Log" })
            .with_property("Source", Variant::String("local a = 1\nreturn a".into()));
        dom.insert(root, workspace);
        dom.insert(
            root,
            InstanceBuilder::new("ServerScriptService")
                .with_child(folder("Core").with_child(logger)),
        );
        dom
    };
    let services = ["Workspace", "ServerScriptService", "Lighting"]
        .map(str::to_string)
        .into();
    let mut args = args(&["--against", "Mine.rbxl"]);
    args.words = true;
    let sides = crate::project::place_diff_words::Sides {
        before: "Live.rbxl",
        after: "Mine.rbxl",
    };
    let words = |before, after, limit| {
        let result = compare(before, after, &services, &args).unwrap();
        crate::project::place_diff_words::text(&result, &sides, limit)
    };
    assert_eq!(
        words(place(true), place(false), Some(50)),
        "- Live.rbxl  + Mine.rbxl
ServerScriptService.Waves (Script)
@@ -2,3 +2,3 @@
 local b = 2
-local HORDE = 6
+local HORDE = 7.5
 return a
only in Live.rbxl: ServerScriptService.LiveOps (Script, 1 line)
only in Mine.rbxl: Workspace.Boss (Model, 3 inside: 2 Part, 1 Script, 2 lines): scripts Brain
Workspace.Tree.Trunk, Workspace.Tree.Top moved by 10,0,0
Lighting: TimeOfDay 03:00:00 -> 14:00:00 (default)
Workspace.Tree.Top (Part): Transparency 0 (default) -> .5
--all prints the text of the scripts only one side has
Everything else is the same"
    );
    let first = "- Live.rbxl  + Mine.rbxl
only in Live.rbxl: Workspace.Gone (Folder)
ServerScriptService.Core.Log (ModuleScript): was ServerScriptService.Core.Logger
";
    let same = "Everything else is the same";
    assert_eq!(
        words(edited(true), edited(false), Some(2)),
        format!("{first}… more instances: 11 changed; --all prints them\n{same}")
    );
    assert_eq!(
        words(edited(true), edited(false), Some(50)),
        format!(
            "{first}Workspace.Walls.Part[1] (Part): Transparency 0 (default) -> .7
Workspace.Walls.Part[3] (Part): Transparency 0 (default) -> .3
8 under Workspace.Zombies (Part): Transparency 0 (default) -> .25: Z1, Z2, Z3, Z4, Z5, Z6 and 2 more
Workspace.Shop (Model): PrimaryPart none -> Workspace.Shop.Counter
{same}"
        )
    );
    assert_eq!(
        words(place(true), place(true), None),
        "Live.rbxl and Mine.rbxl hold the same"
    );
    let run = |empty: &[&str]| {
        let mut dom = place(true);
        for service in empty {
            dom.insert(dom.root_ref(), InstanceBuilder::new(*service));
        }
        dom
    };
    for (empty, told) in [
        (&["Debris"][..], "Debris (empty service)"),
        (
            &["Debris", "HttpService", "TweenService"],
            "3 empty services: Debris, HttpService, TweenService",
        ),
    ] {
        let services = (services.iter().cloned())
            .chain(empty.iter().map(|service| service.to_string()))
            .collect();
        let result = compare(place(true), run(empty), &services, &args).unwrap();
        assert_eq!(
            crate::project::place_diff_words::text(&result, &sides, None),
            format!("- Live.rbxl  + Mine.rbxl\nonly in Mine.rbxl: {told}\n{same}")
        );
    }
    let swept = |source: fn(usize) -> String| {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let scripts = (1..=7).map(|number| {
            let script = InstanceBuilder::new("Script").with_name(format!("Old{number}"));
            script.with_property("Source", Variant::String(source(number)))
        });
        let service = InstanceBuilder::new("ServerScriptService").with_children(scripts);
        dom.insert(dom.root_ref(), service);
        dom
    };
    let before = swept(|number| format!("local n = {number}\nwhile wait() do\n\tspawn(n)\nend"));
    let after = swept(|number| {
        let own = if number == 7 { "own" } else { "n" };
        format!("--!strict\nlocal n = {number}\nwhile task.wait(1/30) do\n\ttask.defer({own})\nend")
    });
    assert_eq!(
        words(before, after, Some(50)),
        "- Live.rbxl  + Mine.rbxl
+--!strict: 6 times in 6 scripts
spawn -> task.defer: 6 times in 6 scripts
wait() -> task.wait(1/30): 6 times in 6 scripts
ServerScriptService.Old7 (Script)
@@ -1,4 +1,5 @@
+--!strict
 local n = 7
-while wait() do
-\tspawn(n)
+while task.wait(1/30) do
+\ttask.defer(own)
 end
Everything else is the same"
    );
    // A grove that goes up and fades is one line for each of the two.
    let grove = |up: f32, seen: f32| {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let trees = (1..=4).map(|number| {
            let tree = part(&format!("Tree{number}"), number as f32 * 7.0 + up);
            tree.with_property("Transparency", seen)
        });
        let service = InstanceBuilder::new("Workspace").with_children(trees);
        dom.insert(dom.root_ref(), service);
        dom
    };
    assert_eq!(
        words(grove(0.0, 0.0), grove(2.0, 0.5), Some(50)),
        format!(
            "- Live.rbxl  + Mine.rbxl
Workspace.Tree1, Workspace.Tree2, Workspace.Tree3, Workspace.Tree4 moved by 2,0,0
4 under Workspace (Part): Transparency 0 (default) -> .5: Tree1, Tree2, Tree3, Tree4
{same}"
        )
    );
    let before = swept(|number| format!("print('a door, {number}')"));
    let after = swept(|number| format!("print('a door here, {number}')"));
    assert_eq!(
        words(before, after, Some(50)),
        format!("- Live.rbxl  + Mine.rbxl\ndoor -> door here: 7 times in 7 scripts\n{same}")
    );
    let asked = |extra: &[&str]| {
        let mut args = self::args(extra);
        args.words = true;
        let result = compare(place(true), place(false), &services, &args);
        let result = result.map_err(|error| error.to_string())?;
        let text = crate::project::place_diff_words::text(&result, &sides, Some(50));
        let lines = text.lines().skip(1).filter(|line| *line != same);
        Ok::<_, String>(lines.collect::<Vec<_>>().join("\n"))
    };
    let waves = "ServerScriptService.Waves (Script)
@@ -2,3 +2,3 @@
 local b = 2
-local HORDE = 6
+local HORDE = 7.5
 return a";
    let hours = "Lighting: ClockTime 3 -> 14";
    let trunk = "Workspace.Tree.Trunk (Part): Position 0,2,5 -> 10,2,5";
    for (extra, words) in [
        (&["--props", "ClockTime", "--path", "Lighting"][..], hours),
        (&["--props", "Position", "--path", "Trunk"], trunk),
        (
            &["--class", "PVInstance", "--path", "Trunk"],
            "Workspace.Tree.Trunk moved by 10,0,0",
        ),
        (&["--path", "Waves"], waves),
        (
            &["--path", "src/ServerScriptService/Waves.server.luau"],
            waves,
        ),
    ] {
        assert_eq!(asked(extra).as_deref(), Ok(words), "{extra:?}");
    }
    let of_scripts = asked(&["--class", "LuaSourceContainer"]).unwrap();
    assert!(of_scripts.starts_with(waves), "{of_scripts}");
    assert!(
        of_scripts.contains("Workspace.Boss.Brain (Script, 2 lines)"),
        "{of_scripts}"
    );
    assert!(
        !of_scripts.contains("(Model") && !of_scripts.contains("Trunk"),
        "{of_scripts}"
    );
    assert_eq!(
        asked(&["--path", "Trnk"]).unwrap_err(),
        "Trnk was not found on either side; the closest is Workspace.Tree.Trunk"
    );
    let kept = |class: &str, x: f32| {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let logic = InstanceBuilder::new(class)
            .with_name("Logic")
            .with_property("Source", Variant::String("return 1".into()));
        let lamp = part("Lamp", x).with_property("Reflectance", x);
        let workspace = InstanceBuilder::new("Workspace").with_children([logic, lamp]);
        dom.insert(dom.root_ref(), workspace);
        dom
    };
    assert_eq!(
        words(kept("ModuleScript", 1.0), kept("Script", 1.0004), Some(50)),
        format!(
            "- Live.rbxl  + Mine.rbxl
Workspace.Logic (Script): was a ModuleScript
Workspace.Lamp (Part): Reflectance 1 -> 1.0004
{same}"
        )
    );
}

#[test]
fn renamed_moved_and_grouped_instances_are_told_as_what_they_were() {
    let part = |name: &str, x: f32| {
        let at = CFrame::new(Vector3::new(x, 2.0, 5.0), Matrix3::identity());
        InstanceBuilder::new("Part")
            .with_name(name)
            .with_property("CFrame", at)
            .with_property("Reflectance", 0.5f32)
            .with_property("Anchored", true)
    };
    let named = |class: &str, name: &str| InstanceBuilder::new(class).with_name(name);
    let text = |name: &str, text: &str| {
        named("StringValue", name).with_property("Value", Variant::String(text.into()))
    };
    let place = |map: InstanceBuilder| {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let workspace = InstanceBuilder::new("Workspace").with_child(map);
        dom.insert(dom.root_ref(), workspace);
        dom
    };
    let house = |name: &str, seen: f32| {
        let door = part("Door", 1.0).with_property("Transparency", seen);
        let house = named("Model", name).with_child(door);
        house.with_children([part("Wall", 2.0), part("Roof", 3.0)])
    };
    let before = named("Folder", "Map").with_children([
        house("House", 0.5),
        part("Lamp", 40.0),
        part("Bench", 50.0),
        text("Old", "a"),
    ]);
    let grouped = named("Model", "Park").with_children([part("Lamp", 40.0), part("Bench", 50.0)]);
    let after = named("Folder", "Map").with_children([
        house("Castle", 0.25).with_child(part("Flag", 9.0)),
        grouped,
        text("New", "b"),
    ]);
    let mut args = args(&["--against", "Mine.rbxl"]);
    args.words = true;
    let services = BTreeSet::from(["Workspace".to_string()]);
    let result = compare(place(before), place(after), &services, &args).unwrap();
    let sides = crate::project::place_diff_words::Sides {
        before: "A",
        after: "B",
    };
    assert_eq!(
        crate::project::place_diff_words::text(&result, &sides, Some(50)),
        "- A  + B
only in A: Workspace.Map.Old (StringValue)
Workspace.Map.Castle (Model): was Workspace.Map.House
Workspace.Map.Park.Lamp (Part): was Workspace.Map.Lamp
Workspace.Map.Park.Bench (Part): was Workspace.Map.Bench
only in B: Workspace.Map.Castle.Flag (Part)
only in B: Workspace.Map.Park (Model)
only in B: Workspace.Map.New (StringValue)
Workspace.Map.Castle.Door (Part): Transparency .5 -> .25
Everything else is the same"
    );
}

/// Numbers that round to the same text are told with all their digits.
#[test]
fn differences_in_words_name_the_tags_and_the_number_that_changed() {
    let services = ["Workspace".to_string()].into();
    let mut args = args(&["--against", "Mine.rbxl"]);
    args.words = true;
    let sides = crate::project::place_diff_words::Sides {
        before: "Live.rbxl",
        after: "Mine.rbxl",
    };
    let place = |tags: [&str; 2], height: f32| {
        let tags = rbx_dom_weak::types::Tags::from(tags.map(String::from).to_vec());
        let lamp = InstanceBuilder::new("Part")
            .with_name("Lamp")
            .with_property("Tags", tags)
            .with_property("Size", Vector3::new(4.0, height, 1.0));
        let workspace = InstanceBuilder::new("Workspace").with_child(lamp);
        WeakDom::new(InstanceBuilder::new("DataModel").with_child(workspace))
    };
    let (before, after) = (
        place(["Lit", "Old"], 12.34561),
        place(["Lit", "New"], 12.34562),
    );
    let result = compare(before, after, &services, &args).unwrap();
    let text = crate::project::place_diff_words::text(&result, &sides, None);
    assert!(text.contains("Size.y 12.34561 -> 12.34562"), "{text}");
    assert!(text.contains("tags -#Old +#New"), "{text}");
}

/// Rows of a place: the id, the name, the class, the row above and a value.
type PlaceRow<'a> = (&'a str, &'a str, &'a str, usize, i32);

/// The ids the rows of `after` have once what moved since `before` is paired.
fn paired_ids(before: &[PlaceRow<'_>], after: &[PlaceRow<'_>]) -> Vec<String> {
    paired_ids_beside(before, after, 0)
}

/// Those ids where each row holds so many values more, the same everywhere.
fn paired_ids_beside(before: &[PlaceRow<'_>], after: &[PlaceRow<'_>], alike: usize) -> Vec<String> {
    let [before, mut after] = [before, after].map(|rows| {
        use crate::tests::support::{settings_document, settings_instance};
        let root = settings_instance("root", "Workspace", "Workspace", None);
        let rows = rows.iter().map(|(id, name, class, above, value)| {
            let mut row = settings_instance(*id, *name, *class, Some(*above));
            row.properties.insert("Value".into(), json!(value));
            let alike = (0..alike).map(|at| (format!("Same{at}"), json!(at)));
            row.properties.extend(alike);
            row
        });
        settings_document(std::iter::once(root).chain(rows).collect())
    });
    moves::pair_moved(&before, &mut after);
    let rows = after.instances.into_iter().skip(1);
    rows.map(|row| row.settings_id).collect()
}

#[test]
fn of_folders_alike_each_is_the_one_with_the_same_in_it() {
    let before = [
        ("a", "A", "Folder", 0, 0),
        ("a1", "One", "Folder", 1, 1),
        ("b", "B", "Folder", 0, 0),
        ("b1", "One", "Folder", 3, 2),
    ];
    let after = [
        ("x", "X", "Folder", 0, 0),
        ("x1", "One", "Folder", 1, 2),
        ("y", "Y", "Folder", 0, 0),
        ("y1", "One", "Folder", 3, 1),
    ];
    assert_eq!(paired_ids(&before, &after), ["b", "b1", "a", "a1"]);
}

#[test]
fn one_is_told_as_moved_only_where_most_of_it_and_what_holds_it_is_known() {
    let renamed = |class| {
        let [before, after] = [("a", "Old", class, 0, 1), ("x", "New", class, 0, 2)];
        paired_ids_beside(&[before], &[after], 4)
    };
    assert_eq!(renamed("Folder"), ["a"]);
    assert_eq!(renamed("ModuleScript"), ["x"], "scripts go by their texts");

    let filled = |id: &'static str, name: &'static str, inside: [&'static str; 4], from: i32| {
        let rows = inside.into_iter().zip(from..);
        let rows = rows.map(|(name, value)| (name, name, "Folder", 1, value));
        let mut all = vec![(id, name, "Folder", 0, 0)];
        all.extend(rows);
        all
    };
    let before = filled("a", "A", ["Lamp", "a1", "a2", "a3"], 1);
    let after = filled("x", "X", ["Lamp", "x1", "x2", "x3"], 11);
    let ids = |rows: &[PlaceRow<'_>]| {
        let ids = rows.iter().map(|row| row.0.to_string());
        ids.collect::<Vec<_>>()
    };
    let mut after_ids = after.clone();
    after_ids[1].0 = "other";
    let found = paired_ids_beside(&before, &after_ids, 4);
    assert_eq!(
        found,
        ids(&after_ids),
        "a folder with others in it is a new one"
    );
    assert_eq!(paired_ids(&before, &after_ids), ids(&after_ids));
}

#[test]
fn many_renamed_folders_are_found_whatever_the_order_in_them() {
    let side = |id: &str, flipped: bool| {
        let rows = (0..60).flat_map(|folder| {
            let above = folder as usize * 3 + 1;
            let mut inside = [("One", folder), ("Two", folder + 100)];
            if flipped {
                inside.reverse();
            }
            let own = (format!("{id}{folder}"), format!("{id} {folder}"), 0, 0);
            let inside = inside.map(|(name, value)| {
                (
                    format!("{id}{folder}{name}"),
                    name.to_string(),
                    above,
                    value,
                )
            });
            std::iter::once(own).chain(inside)
        });
        rows.collect::<Vec<_>>()
    };
    let [before, after] = [side("a", false), side("b", true)];
    let [before, after] = [&before, &after].map(|rows| {
        let rows = rows
            .iter()
            .map(|(id, name, above, value)| (id.as_str(), name.as_str(), "Folder", *above, *value));
        rows.collect::<Vec<_>>()
    });
    let expected =
        (0..60).flat_map(|at| [format!("a{at}"), format!("a{at}Two"), format!("a{at}One")]);
    assert_eq!(paired_ids(&before, &after), expected.collect::<Vec<_>>());
}

#[test]
fn a_folder_with_other_things_in_it_is_another_one() {
    for (names, class) in [
        (["V", "W", "X", "Y", "Z"], "Folder"),
        (["A", "B", "C", "D", "E"], "Model"),
    ] {
        let inside = ["A", "B", "C", "D", "E"];
        let mut before = vec![("old", "Old", "Folder", 0, 0)];
        before.extend(inside.map(|name| (name, name, "Folder", 1, 7)));
        let mut after = vec![("new", "New", "Folder", 0, 0)];
        let ids = ["n1", "n2", "n3", "n4", "n5"];
        after.extend(
            ids.iter()
                .zip(names)
                .map(|(id, name)| (*id, name, class, 1, 7)),
        );
        assert_eq!(paired_ids(&before, &after)[0], "new", "{names:?} {class}");
    }
}

#[test]
fn an_instance_is_only_one_of_two_that_are_like_it() {
    let before = [("a", "A", "Folder", 0, 1)];
    let after = [("x", "X", "Folder", 0, 1), ("y", "Y", "Folder", 0, 1)];
    assert_eq!(paired_ids(&before, &after), ["a", "y"]);
    // So is one in a folder that was found.
    let before = [("a", "A", "Folder", 0, 1), ("a1", "In", "Folder", 1, 2)];
    let after = [
        ("x", "X", "Folder", 0, 1),
        ("x1", "In", "Folder", 1, 2),
        ("x2", "In", "Folder", 1, 3),
    ];
    assert_eq!(paired_ids(&before, &after), ["a", "a1", "x2"]);
    // And it stays that one where another like it stood elsewhere.
    let before = [
        ("a", "A", "Folder", 0, 1),
        ("a1", "In", "Folder", 1, 2),
        ("b", "In", "Folder", 0, 2),
    ];
    let after = [("x", "X", "Folder", 0, 1), ("x1", "In", "Folder", 1, 2)];
    assert_eq!(paired_ids(&before, &after), ["a", "a1"]);
}
