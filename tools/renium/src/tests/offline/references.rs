//! References between stores: how commands complete them, keep them on
//! their targets, lock the stores they read, and build them into a place.

use rbx_dom_weak::types::Variant as RbxVariant;

use super::edits::run_batch;
use super::*;

const UTIL: [&str; 3] = ["ServerScriptService", "Tools", "Util"];

fn set_reference(fx: &Fixture, service: &str, holder: &str, path: &str) {
    fx.text(&[
        "bs",
        "-f",
        &fx.store_arg(service),
        holder,
        "-p",
        "Value",
        "--str",
        path,
    ])
    .ok();
}

fn stored_reference(fx: &Fixture, service: &str, holder: &str) -> Value {
    fx.both(&["bg", "-f", &fx.store_arg(service), holder, "Value"])
}

#[test]
fn a_partial_place_build_names_a_reference_into_a_service_it_leaves_out() {
    let fx = outside_reference_fixture("partial-build");
    let store = fx.store_arg("Workspace");
    fx.text(&["ba", "-f", &store, "-n", "Target", "-c", "ObjectValue"])
        .ok();
    set_reference(&fx, "Workspace", "Target[2]", &UTIL.join("."));
    // Workspace.Clash has Util's id and is the only instance with it in a
    // build of Workspace alone.
    let place = fx.path("partial.rbxl");
    let build = ["bep", "-r", &fx.path(""), "-s", "Workspace", "-o", &place];
    for names in ["settingsId", "instanceIndex"] {
        let mut workspace = fx.read_store("Workspace");
        let target = workspace.instances.last_mut().unwrap();
        let held = target.properties["Value"].as_object_mut().unwrap();
        for name in ["settingsId", "instanceIndex"] {
            held.remove(name);
        }
        let given = [
            ("settingsId", json!("editor:2")),
            ("instanceIndex", json!(2)),
        ];
        held.extend(
            (given.into_iter())
                .filter_map(|(name, value)| (name == names).then(|| (name.to_string(), value))),
        );
        fx.write_store("Workspace", &workspace);
        assert_eq!(
            fx.text(&build).ok()["warning"],
            json!(
                "Left empty, as the file does not hold what they refer to: Workspace.Target[2].Value (to ServerScriptService.Tools.Util)"
            )
        );
    }
}

#[test]
fn a_place_build_finds_a_reference_by_its_service_and_id_before_its_path() {
    let fx = outside_reference_fixture("stale-path-build");
    // As a pull of ServerScriptService alone leaves the project: Studio
    // renamed Util to Helper and a new Util took its place, and the
    // Workspace store still carries Util's old path.
    let mut server = fx.read_store("ServerScriptService");
    server.instances[2].name = "Helper".to_string();
    server
        .instances
        .push(settings_instance("editor:9", "Util", "Folder", Some(1)));
    fx.write_store("ServerScriptService", &server);
    let mut workspace = fx.read_store("Workspace");
    workspace.instances[6].properties.insert(
        "Value".to_string(),
        outside_reference(&UTIL, &[1, 1, 1], "editor:2"),
    );
    fx.write_store("Workspace", &workspace);
    assert_eq!(
        built_reference_target(&fx, "Workspace.Target").as_deref(),
        Some("ServerScriptService.Tools.Helper")
    );
}

#[test]
fn a_pulled_reference_into_another_service_builds_in_a_mapped_project() {
    let fx = outside_reference_fixture("mapped-session-id");
    let mut workspace = fx.read_store("Workspace");
    workspace.instances[6].properties.insert(
        "Value".to_string(),
        json!({"_type": "Ref", "debugId": "0_34523", "pathSegments": UTIL, "pathOrdinals": [1, 1, 1]}),
    );
    fx.write_store("Workspace", &workspace);
    fs::create_dir(fx.path("kits")).unwrap();
    fs::write(fx.path("kits/Kit.luau"), "return {}\n").unwrap();
    let project = json!({"tree": {"ServerStorage": {"Kits": {"$path": "kits"}}}});
    fs::write(fx.path("renium.project.jsonc"), project.to_string()).unwrap();
    assert_eq!(
        built_reference_target(&fx, "Workspace.Target").as_deref(),
        Some("ServerScriptService.Tools.Util")
    );
}

#[test]
fn a_batch_finds_the_target_of_an_id_in_whichever_store_has_it() {
    let fx = super::outside_reference_fixture("batch-id");
    let point = |id: &str| {
        let value = json!({ "_type": "Ref", "settingsId": id });
        let op = json!([{ "op": "set", "path": "Workspace.Target", "props": { "Value": value } }]);
        run_batch(&fx, &op.to_string())
    };
    point("config").unwrap();
    assert_eq!(
        stored_reference(&fx, "Workspace", "Target"),
        outside_reference(
            &["ReplicatedStorage", "Shared", "Config"],
            &[1, 1, 1],
            "config"
        )
    );
    let twice = point("editor:2").unwrap_err();
    assert!(
        twice.contains("editor:2 exists in ServerScriptService, Workspace"),
        "{twice}"
    );
    let nowhere = point("nobody").unwrap_err();
    assert!(nowhere.contains("was not found: nobody"), "{nowhere}");
}

#[test]
fn a_batch_resolves_references_against_what_it_leaves() {
    let fx = Fixture::new("batch-forward");
    let result = run_batch(
        &fx,
        r#"[
            {"parent":"Workspace","name":"Early","class":"ObjectValue","props":{"Value":"Workspace.Late"}},
            {"parent":"ReplicatedStorage","name":"Across","class":"ObjectValue","props":{"Value":"Workspace.Late"}},
            {"parent":"Workspace","name":"Self","class":"ObjectValue","props":{"Value":"Workspace.Self"}},
            {"op":"set","path":"ReplicatedStorage.Link","props":{"Value":{"_type":"Ref","pathSegments":["Workspace","Late"]}}},
            {"parent":"Workspace","name":"Late","class":"Folder"}
        ]"#,
    )
    .unwrap();
    let id = |op: usize| result["ops"][op]["id"].as_str().unwrap().to_string();
    let late = outside_reference(&["Workspace", "Late"], &[1, 1], &id(4));
    assert_eq!(stored_reference(&fx, "Workspace", "Early"), late);
    assert_eq!(stored_reference(&fx, "ReplicatedStorage", "Across"), late);
    assert_eq!(stored_reference(&fx, "ReplicatedStorage", "Link"), late);
    assert_eq!(
        stored_reference(&fx, "Workspace", "Self"),
        outside_reference(&["Workspace", "Self"], &[1, 1], &id(2))
    );
    assert_eq!(
        built_reference_target(&fx, "ReplicatedStorage.Across").as_deref(),
        Some("Workspace.Late")
    );
    let stores =
        || ["Workspace", "ReplicatedStorage"].map(|service| fs::read(fx.store(service)).unwrap());
    let before = stores();
    // The path names nothing when the batch ends: never added, or added and
    // renamed away.
    for (batch, op) in [
        (
            r#"[
                {"parent":"Workspace","name":"Other","class":"Folder"},
                {"op":"set","path":"ReplicatedStorage.Across","props":{"Value":"Workspace.Never"}}
            ]"#,
            "Batch op 1 (set)",
        ),
        (
            r#"[
                {"parent":"Workspace","name":"Lost","class":"ObjectValue","props":{"Value":"Workspace.Never"}},
                {"parent":"Workspace","name":"Never","class":"Folder"},
                {"op":"rename","path":"Workspace.Never","name":"Renamed"}
            ]"#,
            "Batch op 0 (add)",
        ),
    ] {
        assert_eq!(
            run_batch(&fx, batch).unwrap_err(),
            format!(
                "{op}: Reference target was not found: Workspace.Never is not in the Workspace store; add it first or in the same `rbx ba --batch` (`rbx f Workspace NAME` finds a path, `rbx pl` refreshes the store from Studio)"
            )
        );
        assert_eq!(stores(), before);
    }
}

#[test]
fn a_batch_checks_the_unresolved_references_its_copies_carry() {
    let fx = Fixture::new("batch-copy-pending");
    let stores =
        || ["Workspace", "ReplicatedStorage"].map(|service| fs::read(fx.store(service)).unwrap());
    let before = stores();
    // The copy keeps the path its original wrote, and outlives the original.
    for (batch, op) in [
        (
            r#"[
                {"parent":"Workspace","name":"Deferred","class":"ObjectValue","props":{"Value":"Workspace.Never"}},
                {"op":"clone","path":"Workspace.Deferred","name":"DeferredCopy"},
                {"op":"remove","path":"Workspace.Deferred"}
            ]"#,
            "Batch op 1 (clone)",
        ),
        (
            r#"[
                {"parent":"Workspace","name":"Kit","class":"Folder"},
                {"parent":"Workspace.Kit","name":"Deferred","class":"ObjectValue","props":{"Value":"Workspace.Never"}},
                {"op":"clone","path":"Workspace.Kit","name":"KitCopy","ref":"copy"},
                {"op":"remove","path":"Workspace.Kit"}
            ]"#,
            "Batch op 2 (clone #copy)",
        ),
    ] {
        assert_eq!(
            run_batch(&fx, batch).unwrap_err(),
            format!(
                "{op}: Reference target was not found: Workspace.Never is not in the Workspace store; add it first or in the same `rbx ba --batch` (`rbx f Workspace NAME` finds a path, `rbx pl` refreshes the store from Studio)"
            )
        );
        assert_eq!(stores(), before);
    }
    let result = run_batch(
        &fx,
        r#"[
            {"parent":"Workspace","name":"Deferred","class":"ObjectValue","props":{"Value":"Workspace.Late"}},
            {"op":"clone","path":"Workspace.Deferred","name":"DeferredCopy"},
            {"op":"clone","path":"Workspace.Deferred","name":"Retargeted","props":{"Value":"Workspace.Lobby"}},
            {"op":"remove","path":"Workspace.Deferred"},
            {"parent":"Workspace","name":"Late","class":"Folder"}
        ]"#,
    )
    .unwrap();
    let late = result["ops"][4]["id"].as_str().unwrap().to_string();
    assert_eq!(
        stored_reference(&fx, "Workspace", "DeferredCopy"),
        outside_reference(&["Workspace", "Late"], &[1, 1], &late)
    );
    assert_eq!(
        stored_reference(&fx, "Workspace", "Retargeted")["pathSegments"],
        json!(["Workspace", "Lobby"])
    );
    assert_eq!(
        built_reference_target(&fx, "Workspace.DeferredCopy").as_deref(),
        Some("Workspace.Late")
    );
    // A reference takes the `#ref` of any op of the batch, also below it, and
    // a copy of what holds both ends points at its own.
    run_batch(
        &fx,
        r##"[
            {"parent":"Workspace","name":"Lamp","class":"Model","ref":"lamp","props":{"PrimaryPart":"#lamp.Pole"}},
            {"parent":"#lamp","name":"Weld","class":"WeldConstraint","props":{"Part0":"#pole","Part1":"Lobby.Border[2]"}},
            {"parent":"#lamp","name":"Pole","class":"Part","ref":"pole"},
            {"op":"clone","path":"#lamp","name":"Lamp2"}
        ]"##,
    )
    .unwrap();
    let store = fx.store_arg("Workspace");
    for lamp in ["Lamp", "Lamp2"] {
        let target = |path: &str, name: &str| {
            let read = ["bg", "-f", &store, &format!("{lamp}{path}"), name];
            fx.both(&read)["pathSegments"].clone()
        };
        let pole = json!(["Workspace", lamp, "Pole"]);
        assert_eq!(target("", "PrimaryPart"), pole);
        assert_eq!(target(".Weld", "Part0"), pole);
        assert_eq!(
            target(".Weld", "Part1"),
            json!(["Workspace", "Lobby", "Border"])
        );
    }
    // A name starts at the instance that gets the reference, so each match
    // takes its own part, and a target Roblox would drop is refused.
    let set = |given: &str, query: &str| {
        let args = ["bs", "-f", &store, "-p", given, "--where", query];
        fx.text(&args)
    };
    set("PrimaryPart=nil", "is:Model").ok();
    set("PrimaryPart=Pole", "is:Model").ok();
    set("Part1=Pole", "is:WeldConstraint").ok();
    for lamp in ["Lamp", "Lamp2"] {
        for (path, name) in [("", "PrimaryPart"), (".Weld", "Part1")] {
            let read = ["bg", "-f", &store, &format!("{lamp}{path}"), name];
            let segments = &fx.both(&read)["pathSegments"];
            assert_eq!(*segments, json!(["Workspace", lamp, "Pole"]));
        }
    }
    for (given, query, refusal) in [
        (
            "PrimaryPart=Workspace.Lobby",
            "is:Model",
            "Workspace.Lamp and 1 more: PrimaryPart takes a part inside the Model, and Workspace.Lobby is a Folder; for example `-p 'PrimaryPart=Pole'`",
        ),
        (
            "PrimaryPart=Workspace.Lobby.Door",
            "is:Model Lamp2",
            "PrimaryPart takes a part inside the Model, and Workspace.Lobby.Door is outside it; for example `-p 'PrimaryPart=Pole'`",
        ),
        (
            "PrimaryPart=Door",
            "is:Model Lamp2",
            "PrimaryPart takes a part inside the Model, and it holds no Door; for example `-p 'PrimaryPart=Pole'`",
        ),
        (
            "Part0=Lamp2",
            "is:WeldConstraint",
            "Workspace.Lamp.Weld: Part0 takes a BasePart, and Workspace.Lamp2 is a Model; for example `-p 'Part0=Workspace.Lamp.Pole'`\nWorkspace.Lamp2.Weld: Part0 takes a BasePart, and Workspace.Lamp2 is a Model; for example `-p 'Part0=Workspace.Lamp2.Pole'`",
        ),
    ] {
        assert_eq!(set(given, query).err(), refusal);
    }
    for lamp in ["Lamp", "Lamp2"] {
        fx.text(&["ba", "-f", &store, lamp, "-n", "Pole", "-c", "Part"])
            .ok();
    }
    assert_eq!(
        set("PrimaryPart=Pole", "is:Model").err(),
        "Workspace.Lamp and 1 more: Pole names 2 instances: Pole[1], Pole[2]. Give one of these paths"
    );
    set("PrimaryPart=Pole[2]", "is:Model").ok();
    let refused = r##"[{"parent":"Workspace","name":"Rack","class":"Model","ref":"rack","props":{"PrimaryPart":"Pole"}}]"##;
    assert_eq!(
        run_batch(&fx, refused).unwrap_err(),
        "Batch op 0 (add #rack): PrimaryPart takes a part inside the Model, and it holds no Pole and no other part"
    );
    // A place holds welded parts where they stand, also after one was moved.
    // Studio takes the offset of one that is off once it is turned on.
    let place = fx.path("welds.rbxl");
    let bolt = r##"[
        {"parent":"Workspace","name":"Bolt","class":"Part","ref":"bolt","props":{"CFrame":"4,2,0;0,90,0"}},
        {"parent":"#bolt","name":"Nut","class":"Part","ref":"nut","props":{"Position":[4,3,0]}},
        {"parent":"#bolt","name":"Weld","class":"WeldConstraint","props":{"Part0":"#bolt","Part1":"#nut"}}
    ]"##;
    run_batch(&fx, bolt).unwrap();
    for (height, enabled) in [(3, true), (7, false), (6, true)] {
        let moved = format!("Position.Y={height}");
        fx.text(&["bs", "-f", &store, "Bolt.Nut", "-p", &moved])
            .ok();
        let on = format!("Enabled={enabled}");
        fx.text(&["bs", "-f", &store, "Bolt.Weld", "-p", &on]).ok();
        fx.text(&["bep", "-r", &fx.path(""), "-o", &place]).ok();
        let bytes = std::fs::read(&place).unwrap();
        let dom = rbx_binary::from_reader(bytes.as_slice()).unwrap();
        let weld = (dom.descendants())
            .find(|item| {
                item.name == "Weld" && dom.get_by_ref(item.parent()).unwrap().name == "Bolt"
            })
            .unwrap();
        let held = |name: &str| weld.properties.get(&name.into()).cloned();
        let Some(RbxVariant::CFrame(offset)) = held("CFrame0") else {
            panic!("the weld holds no offset");
        };
        let (up, turn) = (offset.position.y, offset.orientation.x.z);
        let stands = (up - (height - 2) as f32).abs() < 1e-3 && (turn + 1.0).abs() < 1e-3;
        assert!(stands || !enabled, "{height}: {offset:?}");
        let state = if enabled { 3 } else { 0 };
        assert_eq!(held("State"), Some(RbxVariant::Int32(state)));
        // As Studio saves it, and as an import brings it.
        fx.text(&["pi", &place, "-r", &fx.path("")]).ok();
    }
}

#[test]
fn a_reference_follows_its_target_by_what_it_names_it_with() {
    let fx = Fixture::new("follow-by-name");
    let mut store = fx.read_store("ReplicatedStorage");
    let by_names = json!({"_type": "Ref", "pathSegments": ["Workspace", "Lobby", "Door"]});
    store.instances[3].properties["Value"] = by_names;
    // The id counts where a place on the way has another name by now.
    let mut older = store.instances[3].clone();
    (older.settings_id, older.name) = ("older".into(), "Older".into());
    let stale = outside_reference(&["Workspace", "Hall", "Door"], &[1, 1, 1], "door");
    older.properties["Value"] = stale.clone();
    store.instances.push(older);
    fx.write_store("ReplicatedStorage", &store);
    let value =
        |row: usize| fx.read_store("ReplicatedStorage").instances[row].properties["Value"].clone();
    let root = fx.path("");
    let rename = |from: &str, to: &str| fx.text(&["rn", "Workspace", from, to, "-r", &root]).ok();
    rename("Spawner", "Maker");
    assert_eq!(value(4), stale);
    rename("Lobby.Door", "Gate");
    for row in [3, 4] {
        let path = &value(row)["pathSegments"];
        assert_eq!(path, &json!(["Workspace", "Lobby", "Gate"]), "{row}");
    }
}

#[test]
fn a_reference_to_what_a_batch_made_and_removed_again_goes() {
    let fx = Fixture::new("short-lived");
    let ops = json!([
        {"parent": "Workspace", "name": "Spot", "class": "Part"},
        {"op": "set", "path": "ReplicatedStorage.Link", "props": {"Value": "Workspace.Spot"}},
        {"op": "remove", "path": "Workspace.Spot"},
    ]);
    run_batch(&fx, &ops.to_string()).unwrap();
    let link = &fx.read_store("ReplicatedStorage").instances[3];
    let value = link.properties.get("Value");
    assert_eq!(value, Some(&json!({"_type": "Ref"})));
}
