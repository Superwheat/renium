//! What the changelog announced of the store commands, where no other test
//! says that it broke.

use super::*;

/// The values of the instance of this name in a service's store.
fn stored(fx: &Fixture, service: &str, name: &str) -> Map<String, Value> {
    let document = fx.read_store(service);
    let held = (document.instances.iter()).find(|instance| instance.name == name);
    held.unwrap_or_else(|| panic!("{service} has no {name}"))
        .properties
        .clone()
}

#[test]
fn a_value_is_stored_as_studio_keeps_it_or_refused() {
    let fx = Fixture::new("kept-values");
    let service = |id: &str, name: &str| settings_instance(id, name, name, None);
    fx.write_store(
        "Lighting",
        &settings_document(vec![service("l", "Lighting")]),
    );
    let (store, light) = (fx.store_arg("Workspace"), fx.store_arg("Lighting"));
    fx.text(&["bs", "-f", &light, "-p", "ClockTime=18.25"]).ok();
    let lit = stored(&fx, "Lighting", "Lighting");
    assert_eq!(Value::Object(lit), json!({"TimeOfDay": "18:15:00"}));
    let wraps = ["-p", "TextScaled=true", "-p", "TextWrapped=false"];
    let label = ["ba", "-f", &store, "-n", "Price", "-c", "TextLabel"];
    fx.text(&[&label[..], &wraps].concat()).ok();
    let scaled = json!({"TextScaled": true, "TextWrapped": true});
    assert_eq!(
        Value::Object(stored(&fx, "Workspace", "Price")),
        scaled,
        "Studio wraps text that it scales"
    );
    let text = ["-f", &store, "Price", "-p"];
    for (value, name) in [
        ("ContentText=1", "ContentText"),
        ("TextBounds={\"x\":1,\"y\":2}", "TextBounds"),
    ] {
        let refused = format!(
            "TextLabel.{name} is hidden or engine-managed in Studio's API, so a push cannot set it"
        );
        let edit = [&["bs"], &text[..], &[value]].concat();
        assert_eq!(fx.text(&edit).err(), refused);
        let add = [
            "ba",
            "-f",
            &store,
            "-n",
            "Other",
            "-c",
            "TextLabel",
            "-p",
            value,
        ];
        assert_eq!(fx.text(&add).err(), refused);
    }
    // A store from before may hold one, which then can go.
    let mut document = fx.read_store("Workspace");
    let price = document.instances.last_mut().unwrap();
    price.properties.insert("ContentText".into(), json!("1"));
    fx.write_store("Workspace", &document);
    fx.text(&[&["bs"], &text[..], &["ContentText", "--null"]].concat())
        .ok();
    assert_eq!(Value::Object(stored(&fx, "Workspace", "Price")), scaled);
}

#[test]
fn a_new_instance_refers_to_itself_or_says_what_comes_first() {
    let fx = Fixture::new("own-reference");
    let store = fx.store_arg("Workspace");
    let add = |name: &str, value: &str| {
        fx.text(&[
            "ba",
            "-f",
            &store,
            "-n",
            name,
            "-c",
            "ObjectValue",
            "-p",
            value,
        ])
    };
    add("Own", "Value=Workspace.Own").ok();
    let own = fx.both(&["bg", "-f", &store, "Own", "Value"]);
    assert_eq!(own["pathSegments"], json!(["Workspace", "Own"]));
    let refused = add("Other", "Value=Workspace.Nowhere").err();
    assert!(
        refused.contains("Workspace.Nowhere is not in the Workspace store; add it first or in the same `rbx ba --batch`"),
        "{refused}"
    );
}

#[test]
fn a_store_that_was_missing_begins_with_its_service() {
    let fx = Fixture::new("first-store");
    let root = fx.path("");
    let (gui, first) = (fx.store_arg("StarterGui"), fx.store_arg("ReplicatedFirst"));
    let model = fx.path("lobby.rbxm");
    fx.text(&["ba", "-f", &gui, "-n", "Hud", "-c", "ScreenGui"])
        .ok();
    fx.text(&["mep", "Workspace", "Lobby", "-o", &model, "-r", &root])
        .ok();
    fx.text(&["bim", "-f", &first, "--model", &model, "--no-parent"])
        .ok();
    let to = ["--to-service", "ServerStorage", "-r", &root];
    fx.text(&[&["mv", "Workspace", "Target"], &to[..]].concat())
        .ok();
    for (service, held) in [
        ("StarterGui", "Hud"),
        ("ReplicatedFirst", "Lobby"),
        ("ServerStorage", "Target"),
    ] {
        let store = fx.read_store(service);
        let [top, below, ..] = &store.instances[..] else {
            panic!("{service} has {} instances", store.instances.len());
        };
        assert_eq!((&*top.name, &*top.class_name), (service, service));
        assert_eq!((top.parent_index, &*below.name), (None, held));
        assert_eq!(below.parent_index, Some(0));
    }
    let place = fx.path("place.rbxl");
    let built = fx.text(&["bep", "-r", &root, "-o", &place]).ok();
    assert_eq!(built["services"].as_array().unwrap().len(), 6, "{built}");
}

#[test]
fn a_name_and_a_class_are_one_selector() {
    let fx = Fixture::new("name-and-class");
    let mut document = fx.read_store("Workspace");
    let mut twin = settings_instance("twin", "Target", "Part", Some(0));
    twin.properties.insert("Anchored".into(), json!(true));
    document.instances.push(twin);
    fx.write_store("Workspace", &document);
    let store = fx.store_arg("Workspace");
    let read = |class: &str, property: &str| {
        fx.text(&[
            "bg", "-f", &store, "-n", "Target", "-c", class, "-p", property,
        ])
    };
    assert_eq!(read("Part", "Anchored").ok(), json!(true));
    assert_eq!(read("ObjectValue", "Value").ok()["settingsId"], "door");
    let missing = read("Part", "Anchord").err();
    assert!(
        missing.starts_with("Property not found: Anchord; stored properties include Anchored"),
        "{missing}"
    );
    assert!(read("Folder", "Anchored").err().contains("Target"));
}

#[test]
fn a_folder_that_a_pattern_names_whole_is_in_no_build_and_no_list() {
    let fx = Fixture::new("ignored-folder");
    let (root, place) = (fx.path(""), fx.path("place.rbxl"));
    let generated = fx.root.join("src/Workspace/Generated");
    fs::create_dir_all(&generated).unwrap();
    fs::write(generated.join("Made.luau"), "return 1\n").unwrap();
    let mut counts = [
        r#"{"schemaVersion": 1}"#,
        r#"{"schemaVersion": 1, "globIgnorePaths": ["src/Workspace/Generated/**"]}"#,
    ]
    .map(|project| {
        fs::write(fx.root.join("renium.project.jsonc"), project).unwrap();
        let built = fx.text(&["bep", "-r", &root, "-o", &place]).ok();
        let map = ["sm", "--project", &fx.path("renium.project.jsonc")];
        fx.text(&map).ok();
        let map = fs::read_to_string(fx.root.join("sourcemap.json")).unwrap();
        let listed = map.contains("Generated");
        (built["instances"].as_u64().unwrap(), listed)
    });
    assert_eq!([counts[0].1, counts[1].1], [true, false]);
    counts[1].0 += 2;
    assert_eq!(
        counts[0].0, counts[1].0,
        "the folder and its script are left out"
    );
}

#[test]
fn a_search_prints_a_script_once_and_cuts_its_long_lines() {
    let fx = Fixture::new("search-lines");
    let long = format!("    local a = '{}'\n\treturn a\n", "x".repeat(300));
    fs::write(fx.root.join("src/Workspace/Long.luau"), long).unwrap();
    let project = fx.path("renium.project.jsonc");
    let found = fx.text(&["sg", " a", "--project", &project]).stdout;
    let of_long = (found.split("src/Workspace/Long.luau\n").nth(1))
        .unwrap_or_else(|| panic!("{found}"))
        .lines()
        .collect::<Vec<_>>();
    assert_eq!(found.matches("Long.luau").count(), 1, "{found}");
    let cut = of_long[0].strip_prefix("1: local a = 'xxx").unwrap();
    assert!(cut.ends_with('…') && of_long[0].chars().count() < 250);
    assert_eq!(of_long[1], "2: return a");
}

#[test]
fn a_script_that_is_off_stays_off_through_a_place_and_a_model_file() {
    let fx = Fixture::new("script-off");
    let (root, store) = (fx.path(""), fx.store_arg("Workspace"));
    fx.text(&["bs", "-f", &store, "Spawner", "-p", "Enabled=false"])
        .ok();
    let (place, model) = (fx.path("place.rbxl"), fx.path("spawner.rbxmx"));
    fx.text(&["bep", "-r", &root, "-o", &place]).ok();
    fx.text(&["mep", "Workspace", "Spawner", "-o", &model, "-r", &root])
        .ok();
    let saved = fs::read_to_string(&model).unwrap();
    assert!(
        saved.contains("<bool name=\"Disabled\">true</bool>"),
        "{saved}"
    );
    let is_on = |file: &str, name: &str| {
        let found = fx.json(&["q", file, "-n", name, "--props", "Enabled"]).ok();
        found["matches"][0]["props"]["Enabled"].clone()
    };
    assert_eq!(is_on(&place, "Spawner"), json!(false));
    assert_ne!(is_on(&place, "Helper"), json!(false));
    let other = fx.root.join("taken");
    let other_root = other.to_string_lossy().into_owned();
    run_at(
        &fx.root,
        CaptureMode::Text,
        &["pi", &place, "-r", &other_root],
    )
    .ok();
    let taken = SettingsBytecode::read_file(&other.join("instances/Workspace.renium")).unwrap();
    let server = fx.store_arg("ServerScriptService");
    fx.text(&["bim", "-f", &server, "--model", &model, "--no-parent"])
        .ok();
    for (from, document) in [
        ("the place file", taken),
        ("the model file", fx.read_store("ServerScriptService")),
    ] {
        let spawner = (document.instances.iter())
            .find(|instance| instance.name == "Spawner")
            .unwrap();
        assert_eq!(
            spawner.properties.get("Enabled"),
            Some(&json!(false)),
            "{from}: {:?}",
            spawner.properties
        );
        assert_eq!(spawner.properties.get("Disabled"), None, "{from}");
    }
}

/// Studio saves an image under the name that followed Image; who asks for
/// the old one gets the asset all the same.
#[test]
fn a_property_answers_to_the_name_it_had_before() {
    let fx = Fixture::new("old-names");
    let gui = fx.store_arg("StarterGui");
    let icon = ["ba", "-f", &gui, "-n", "Icon", "-c", "ImageLabel", "-p"];
    fx.text(&[&icon[..], &["Image=rbxassetid://901"]].concat())
        .ok();
    let held = stored(&fx, "StarterGui", "Icon");
    assert_eq!(held.keys().collect::<Vec<_>>(), ["ImageContent"]);
    let read = fx
        .text(&["bg", "-f", &gui, "Icon", "-p", "Image"])
        .ok()
        .to_string();
    assert!(read.contains("901"), "{read}");
    let (root, place) = (fx.path(""), fx.path("place.rbxl"));
    fx.text(&["bep", "-r", &root, "-o", &place]).ok();
    for file in [&place, &gui] {
        let found = fx
            .json(&["q", file, "-n", "Icon", "--props", "Image"])
            .ok()
            .to_string();
        assert!(found.contains("901"), "{file}: {found}");
    }
}

#[test]
fn a_batch_takes_the_text_of_a_script_from_a_file_that_parses() {
    let fx = Fixture::new("batch-source-file");
    let text = "-- from a file\nreturn { wave = 1 }\n";
    fs::write(fx.root.join("wave.luau"), text).unwrap();
    fs::write(fx.root.join("broken.luau"), "return {\n").unwrap();
    let batch = |add: &str, set: &str| {
        let ops = json!([
            {"parent": "ServerScriptService", "name": "Wave", "class": "ModuleScript", "sourceFile": fx.path(add)},
            {"op": "set", "path": "ReplicatedStorage.Shared.Config", "sourceFile": fx.path(set)},
        ]);
        super::edits::run_batch(&fx, &ops.to_string())
    };
    let config = fx.source_path("ReplicatedStorage", 2);
    let before = fs::read(&config).unwrap();
    for (add, set, op) in [
        ("broken.luau", "wave.luau", "op 0"),
        ("wave.luau", "broken.luau", "op 1"),
        ("wave.luau", "gone.luau", "op 1"),
    ] {
        let refused = batch(add, set).unwrap_err();
        let file = if op == "op 0" { add } else { set };
        assert!(
            refused.contains(op) && refused.contains(file),
            "{add} {set}: {refused}"
        );
        assert_eq!(fx.names("ServerScriptService"), ["ServerScriptService"]);
        assert_eq!(fs::read(&config).unwrap(), before);
    }
    batch("wave.luau", "wave.luau").unwrap();
    assert_eq!(fs::read_to_string(&config).unwrap(), text);
    let wave = fx.source_path("ServerScriptService", 1);
    assert_eq!(fs::read_to_string(wave).unwrap(), text);
}

#[test]
fn two_places_whose_scripts_differ_in_line_ends_or_order_are_the_same() {
    use rbx_dom_weak::{InstanceBuilder, WeakDom};
    let fx = Fixture::new("script-line-ends");
    let save = |name: &str, texts: [&str; 2], end: &str| {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let service = dom.insert(dom.root_ref(), InstanceBuilder::new("ServerScriptService"));
        for text in texts {
            let script = InstanceBuilder::new("ModuleScript")
                .with_name("Twin")
                .with_property("Source", text.replace('\n', end));
            dom.insert(service, script);
        }
        let path = fx.root.join(name);
        write_place_file(&path, &dom);
        path.to_string_lossy().into_owned()
    };
    let (one, two) = ("local a = 1\nreturn a\n", "local b = 2\nreturn b\n");
    let first = save("first.rbxl", [one, two], "\n");
    let same = save("same.rbxl", [two, one], "\r\n");
    let other = save("other.rbxl", [two, "local a = 1\nreturn 4\n"], "\r\n");
    let scripts = |to: &str| {
        let class = ["--class", "LuaSourceContainer"];
        fx.text(&[&["cmp", &first, to, "--full"], &class[..]].concat())
            .ok()
    };
    assert_eq!(scripts(&same)["differenceCount"], 0, "{}", scripts(&same));
    assert_eq!(scripts(&other)["differenceCount"], 1, "{}", scripts(&other));
}

/// A place whose Workspace holds `cars`, each a Model of this name with a
/// wheel that it refers to, in this order.
fn place_of(cars: [f32; 2], beside: &[&str], blob: bool, drift: f32) -> rbx_dom_weak::WeakDom {
    use rbx_dom_weak::types::{BinaryString, CFrame, Matrix3, Vector3};
    use rbx_dom_weak::{InstanceBuilder, WeakDom};
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let workspace = dom.insert(dom.root_ref(), InstanceBuilder::new("Workspace"));
    for size in cars {
        let mut car = InstanceBuilder::new("Model").with_name("Car");
        if blob {
            car = car.with_property("SerializedOverrides", BinaryString::from(Vec::new()));
        }
        let car = dom.insert(workspace, car);
        let at = CFrame::new(Vector3::new(size + drift, 2.0, 3.0), Matrix3::identity());
        let wheel = InstanceBuilder::new("Part").with_name("Wheel");
        let wheel = (wheel.with_property("CFrame", at))
            .with_property("Size", Vector3::new(size, size, size));
        let wheel = dom.insert(car, wheel);
        (dom.get_by_ref_mut(car).unwrap().properties).insert("PrimaryPart".into(), wheel.into());
    }
    for service in beside {
        dom.insert(dom.root_ref(), InstanceBuilder::new(*service));
    }
    dom
}

#[test]
fn two_saves_of_one_place_differ_in_no_value() {
    let fx = Fixture::new("two-saves");
    let save = |name: &str, place: &rbx_dom_weak::WeakDom| {
        let path = fx.root.join(name);
        let format = crate::rbx::model::RbxPlaceFormat::from_path(&path).unwrap();
        format.write(&path, place, place.root().children()).unwrap();
        path.to_string_lossy().into_owned()
    };
    let first = save("first.rbxl", &place_of([4.0, 9.0], &[], false, 0.0));
    let internal = ["ConfigureServerService", "FilteredSelection"];
    let second = save("second.rbxl", &place_of([9.0, 4.0], &internal, true, 4e-4));
    let third = save("third.rbxl", &place_of([9.0, 4.5], &internal, true, 0.0));
    let same = fx.text(&["cmp", &first, &second, "--full"]).ok();
    assert_eq!(
        (&same["matches"], &same["differenceCount"]),
        (&json!(true), &json!(0)),
        "{same}"
    );
    assert_eq!(same["reorderedSiblings"], 2);
    assert_eq!(same["engineManagedServices"], json!(internal));
    let differ = fx.text(&["cmp", &first, &third, "--full"]).ok();
    assert_eq!(differ["matches"], json!(false), "{differ}");
}

/// `lkp --share` leaves the Roblox PackageLink out of the package it shares:
/// where a copy still has one, `upl` takes it off, and nothing inside the
/// copy becomes free with it.
#[test]
fn the_roblox_link_of_a_linked_copy_comes_off_and_nothing_else() {
    let fx = Fixture::new("upl-linked-copy");
    crate::tests::support::write_packed_link_project(&fx.root);
    let mut document = fx.read_store("ReplicatedStorage");
    for (id, parent) in [("editor:8", 1), ("editor:9", 2)] {
        document.instances.push(settings_instance(
            id,
            "PackageLink",
            "PackageLink",
            Some(parent),
        ));
    }
    fx.write_store("ReplicatedStorage", &document);
    let root = fx.path("");
    let unlink = |path: &str| fx.text(&["upl", "ReplicatedStorage", path, "-r", &root]);
    let refusal = "Cannot edit read-only link \"shared\" at ReplicatedStorage.Shared. Use --override-packages to replace it intentionally.";
    let links = || {
        (fx.read_store("ReplicatedStorage").instances.iter())
            .filter(|instance| instance.class_name == "PackageLink")
            .map(|instance| instance.settings_id.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(unlink("Shared.Util").err(), refusal);
    assert_eq!(links(), ["editor:8", "editor:9"]);
    unlink("Shared").ok();
    assert_eq!(links(), ["editor:9"]);
    assert_eq!(unlink("Shared").err(), refusal);
}
