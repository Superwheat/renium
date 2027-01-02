//! What the changelog announced of the store commands, where no other test
//! says that it broke.

use std::collections::BTreeMap;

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
    // The property is a word of its own too, after any kind of target.
    for target in [
        &["-n", "Target", "-c", "Part"][..],
        &["-i", "twin"],
        &["Workspace.Target[2]"],
    ] {
        let word = [&["bg", "-f", &store][..], target, &["Anchored"]].concat();
        assert_eq!(fx.text(&word).ok(), json!(true), "{target:?}");
    }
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
    let place = fx.path("place.rbxl");
    let counted = |folder: &str, project: &str| {
        let root = fx.root.join(folder);
        let project_file = root.join("renium.project.jsonc");
        fs::write(&project_file, project).unwrap();
        let (root, file) = (root.to_string_lossy(), project_file.to_string_lossy());
        let built = fx.text(&["bep", "-r", &root, "-o", &place]).ok();
        fx.text(&["sm", "--project", &file]).ok();
        let map = fs::read_to_string(fx.root.join(folder).join("sourcemap.json")).unwrap();
        let count = built["instances"].as_u64().unwrap();
        (count, map.contains("Generated"))
    };
    // Where a project maps folders, one is an instance without any file too.
    for (folder, kind) in [
        ("", r#""schemaVersion": 1"#),
        (
            "mapped",
            r#""name": "lobby", "tree": {"$className": "DataModel", "ReplicatedStorage": {"Kit": {"$path": "src"}}}"#,
        ),
    ] {
        let generated = fx.root.join(folder).join("src/Workspace/Generated");
        fs::create_dir_all(&generated).unwrap();
        fs::write(generated.join("Made.luau"), "return 1\n").unwrap();
        let project = |ignored: &str| format!(r#"{{{kind}, "globIgnorePaths": [{ignored}]}}"#);
        let whole = counted(folder, &project(""));
        let left = counted(folder, &project(r#""src/Workspace/Generated/**""#));
        assert_eq!([whole.1, left.1], [true, false], "{kind}");
        assert_eq!(whole.0, left.0 + 2, "{kind}");
    }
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
    fx.text(&[&icon[..], &["Image=rbxassetid://911"]].concat())
        .ok();
    let held = stored(&fx, "StarterGui", "Icon");
    assert_eq!(held.keys().collect::<Vec<_>>(), ["ImageContent"]);
    let read = fx
        .text(&["bg", "-f", &gui, "Icon", "-p", "Image"])
        .ok()
        .to_string();
    assert!(read.contains("911"), "{read}");
    let (root, place) = (fx.path(""), fx.path("place.rbxl"));
    fx.text(&["bep", "-r", &root, "-o", &place]).ok();
    let found = fx
        .json(&["q", &place, "-n", "Icon", "--props", "Image"])
        .ok()
        .to_string();
    assert!(found.contains("911"), "{found}");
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

/// What the Explorer and agents search stays below the instance they chose,
/// and comes from the top down in the same order every time.
#[test]
fn a_search_below_an_instance_stays_there() {
    let fx = Fixture::new("search-below");
    let store = fx.store_arg("Workspace");
    let search = |op: Value| {
        let ops = json!([op]).to_string();
        let found = fx.json(&["bb", "-f", &store, "-j", &ops]).ok();
        (found.get("results").or(found.get("rs")).unwrap())[0].clone()
    };
    let ids = |found: &Value, key: &str| {
        let listed = found[key].as_array().unwrap().iter();
        listed
            .map(|id| id.as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    let whole = search(json!({"type": "search", "query": "er", "limit": 0}));
    assert_eq!(
        ids(&whole, "m"),
        ["spawner", "border1", "border2", "helper"]
    );
    let below = search(json!({"type": "search", "id": "lobby", "query": "er", "limit": 0}));
    assert_eq!(ids(&below, "m"), ["border1", "border2", "helper"]);
    assert_eq!(ids(&below, "v"), ["lobby", "border1", "border2", "helper"]);
    assert_eq!(below["tr"], json!(false));
    let first = search(json!({"type": "search", "id": "lobby", "query": "er", "limit": 1}));
    assert_eq!(ids(&first, "m"), ["border1"]);
    assert_eq!(first["tr"], json!(true));
}

/// What Studio 0.740 brought is known by its name.
#[test]
fn the_database_knows_the_classes_and_enums_studio_added() {
    let database = rbx_reflection_database::get().unwrap();
    for class in ["Path3D", "ViewportCamera", "MemoryStoreDistributedCounter"] {
        assert!(database.classes.contains_key(class), "{class}");
    }
    assert!(database.enums.contains_key("DistanceAttenuationMode"));
    let fx = Fixture::new("enum-number");
    let store = fx.store_arg("Workspace");
    let door = ["bs", "-f", &store, "Lobby.Door", "-p"];
    fx.text(&[&door[..], &["Material=512"]].concat()).ok();
    let held = stored(&fx, "Workspace", "Door")["Material"].clone();
    assert_eq!(held["name"], json!("Wood"), "{held}");
}

#[test]
fn a_word_may_begin_with_a_hyphen() {
    let fx = Fixture::new("hyphens");
    let store = fx.store_arg("Workspace");
    let word = ["ba", "-f", &store, "-n", "Word", "-c", "StringValue", "-p"];
    fx.text(&[&word[..], &["Value=-5 left"]].concat()).ok();
    let held = || stored(&fx, "Workspace", "Word")["Value"].clone();
    assert_eq!(held(), json!("-5 left"));
    fx.text(&["bs", "-f", &store, "Word", "-p", "Value", "--str", "-x"])
        .ok();
    assert_eq!(held(), json!("-x"));
    fx.text(&["bss", "-f", &store, "Spawner", "--str", "-- a comment"])
        .ok();
    let script = fx.source_path("Workspace", 5);
    assert_eq!(fs::read_to_string(script).unwrap(), "-- a comment");
}

#[test]
fn a_property_nobody_knows_is_refused_unless_it_is_called_one() {
    let fx = Fixture::new("unknown-property");
    let store = fx.store_arg("Workspace");
    let set = ["bs", "-f", &store, "Lobby.Door", "-p"];
    let refused = fx.text(&[&set[..], &["Transparancy=1"]].concat()).err();
    assert_eq!(
        refused,
        "Property \"Transparancy\" does not exist on Part, nearest: Transparency; an attribute is written @Transparancy"
    );
    let named = ["BrandNew=1", "--scope", "property"];
    fx.text(&[&set[..], &named].concat()).ok();
    assert_eq!(stored(&fx, "Workspace", "Door")["BrandNew"], json!(1));
}

/// The first script of a service is read, found and searched before the
/// service has a store.
#[test]
fn a_script_is_read_where_its_service_has_no_store() {
    let fx = Fixture::new("script-first");
    let (root, project) = (fx.path(""), fx.path("renium.project.jsonc"));
    let source = fx.path("src/Workspace/Spawner.server.luau");
    let to = ["--path-json", "Teams.Copy", "-r", &root];
    let taken = fx.text(&[&["ip", &source], &to[..]].concat()).ok();
    assert_eq!(taken["create"], json!(["src/Teams/Copy.server.luau"]));
    assert!(!fx.exists("instances/Teams.renium"));
    let read = fx.text(&["in", "Teams", "Copy", "-r", &root]).ok();
    assert_eq!([&read["n"], &read["c"]], ["Copy", "Script"], "{read}");
    let tree = fx.json(&["tr", "Teams", "-r", &root]).ok().to_string();
    assert!(tree.contains("Copy"), "{tree}");
    let found = fx.text(&["sg", "print", "--project", &project]).stdout;
    assert!(found.contains("src/Teams"), "{found}");
}

#[test]
fn a_read_of_several_scripts_prints_those_it_finds_and_names_the_others() {
    let fx = Fixture::new("some-scripts");
    let project = fx.path("renium.project.jsonc");
    for name in ["First", "Second"] {
        let file = fx.root.join(format!("src/Workspace/{name}.luau"));
        fs::write(file, format!("return \"{name} text\"\n")).unwrap();
    }
    let read = fx.text(&["sr", "First", "Nowhere", "Second", "--project", &project]);
    for told in ["First text", "Nowhere", "Second text"] {
        assert!(read.stdout.contains(told), "{told}: {}", read.stdout);
    }
}

/// A link makes the store of a service that has none, tells every instance it
/// made, writes nothing where nothing changed, and once it is taken off its
/// copy is the project's own.
#[test]
fn a_link_comes_into_an_empty_service_and_leaves_its_copy_behind() {
    let fx = Fixture::new("link-and-off");
    crate::tests::support::write_packed_link_project(&fx.root);
    fs::remove_file(fx.store("ReplicatedStorage")).unwrap();
    let root = fx.path("");
    let apply = || fx.json(&["lk", "-r", &root]).ok();
    let first = apply();
    assert_eq!(
        fx.names("ReplicatedStorage"),
        ["ReplicatedStorage", "Shared", "Util"]
    );
    let ids = (fx.read_store("ReplicatedStorage").instances.iter().skip(1))
        .map(|instance| instance.settings_id.clone())
        .collect::<Vec<_>>();
    assert_eq!(first["links"][0]["settingsIds"], json!(ids));
    let files = [
        "instances/ReplicatedStorage.renium",
        "src/ReplicatedStorage/Shared/Util.luau",
        "links/shared.renium",
        "renium-link.json",
    ]
    .map(|file| fx.root.join(file));
    let state = || {
        files.clone().map(|file| {
            let written = fs::metadata(&file).unwrap().modified().unwrap();
            (fs::read(file).unwrap(), written)
        })
    };
    let before = state();
    let again = apply();
    assert_eq!(again["changedPaths"], json!([]));
    assert_eq!(state(), before);

    let store = fx.store_arg("ReplicatedStorage");
    let edit = ["bss", "-f", &store, "Shared.Util", "--str", "return 2"];
    assert!(fx.text(&edit).err().contains("read-only link"));
    let off = ["lkb", "--link", "shared", "--remove", "-r", &root];
    let off = fx.json(&off).ok();
    assert_eq!(
        [&off["manifestRemoved"], &off["lockRemoved"]],
        [&json!(true), &json!(true)]
    );
    assert!(!fx.exists("renium-link.json"));
    assert_eq!(
        fs::read_to_string(&files[1]).unwrap(),
        "return { version = 1 }"
    );
    fx.text(&edit).ok();
    assert_eq!(fs::read_to_string(&files[1]).unwrap(), "return 2");
    assert_eq!(fx.names("ReplicatedStorage").len(), 3);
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
    crate::daemon::TEST_DAEMON.set(Some(
        |_, _| json!({ "daemonRefuses": crate::studio::diagnosis::NOT_OPEN }),
    ));
    assert_eq!(unlink("Shared.Util").err(), refusal);
    assert_eq!(links(), ["editor:8", "editor:9"]);
    unlink("Shared").ok();
    assert_eq!(links(), ["editor:9"]);
    assert_eq!(unlink("Shared").err(), refusal);
    crate::daemon::TEST_DAEMON.set(None);
}

/// An edit that cannot be made says why, and leaves every file as it was.
#[test]
fn what_an_edit_cannot_do_says_why_and_changes_nothing() {
    let fx = Fixture::new("refused-edits");
    fx.write_store(
        "Lighting",
        &settings_document(vec![settings_instance("l", "Lighting", "Lighting", None)]),
    );
    let mut document = fx.read_store("Workspace");
    let service = settings_instance("named", "ReplicatedStorage", "Folder", Some(0));
    document.instances.push(service);
    fx.write_store("Workspace", &document);
    let (store, light) = (fx.store_arg("Workspace"), fx.store_arg("Lighting"));
    let text = fx.path("given.luau");
    fs::write(&text, "return 1\n").unwrap();
    let files = || {
        let mut held = BTreeMap::new();
        for folder in ["src", "instances"] {
            for entry in walkdir::WalkDir::new(fx.root.join(folder)) {
                let entry = entry.unwrap();
                if entry.file_type().is_file() {
                    held.insert(entry.path().to_path_buf(), fs::read(entry.path()).unwrap());
                }
            }
        }
        held
    };
    let before = files();
    let root = fx.path("");
    let door = ["bs", "-f", &store, "Lobby.Door"];
    let several = ["bs", "-f", &store, "Lobby", "Café ☕"];
    let add = ["ba", "-f", &store];
    let source = ["bss", "-f", &store];
    let refusals: &[(&[&str], &[&str], &str)] = &[
        (
            &door,
            &["-p", "Transparency"],
            "Give Transparency one value: `-p 'Transparency=VALUE'`, or --null to remove it",
        ),
        (
            &door,
            &["-p", "Transparency", "--num", "1", "--str", "a"],
            "Give Transparency one value",
        ),
        (
            &door,
            &["-p", "Transparency", "--num", "inf"],
            "--num must be finite",
        ),
        (
            &door,
            &["-p", "Anchored", "-p", "Transparency", "--num", "1"],
            "Give one -p NAME with a value flag, or -p NAME=VALUE for each property",
        ),
        (
            &door,
            &["-p", "Transparency=1", "--num", "1"],
            "Give values as -p NAME=VALUE or with one -p NAME and a value flag, not both",
        ),
        (
            &door,
            &["-p", "Color.r=2"],
            "Color.r goes from 0 to 1, got 2; a whole color is `-p 'Color=[255,136,0]'`",
        ),
        (
            &door,
            &["-p", "Size=[5000,1,0]"],
            "A part is 0.001 to 2048 studs long on each axis, and Size would be 5000,1,0; the nearest is `-p 'Size=",
        ),
        (&door, &["-p", "Orientation=[1,2]"], "x, y and z in degrees"),
        (
            &["bs", "-f", &light],
            &["-p", "ClockTime=25"],
            "ClockTime must be between 0 and 24 hours, got 25",
        ),
        (
            &several,
            &["--where", "Border", "-p", "Transparency=1"],
            "--where edits what matches under one target; give one",
        ),
        (
            &["bs", "-f", &store],
            &["--where", "Nowhere", "-p", "Transparency=1"],
            "No instance under Workspace matches 'Nowhere'",
        ),
        (
            &["bs", "-f", &store, "Lobby"],
            &["--where", "Border", "-p", "Parent=Workspace.Lobby"],
            "Parent takes a settings ID; `rbx mv SERVICE PATH -I Workspace.Lobby` moves an instance by path",
        ),
        (
            &["bs", "-f", &store, "Lobby"],
            &["--where", "Border", "-p", "Parent=lobby"],
            "Everything under Workspace.Lobby that matches 'Border' is in Workspace.Lobby already",
        ),
        (
            &["rm", "Workspace", "-r", &root],
            &["Lobby", "Café ☕", "--where", "Border"],
            "--where takes what matches under one target; give one",
        ),
        (
            &source,
            &["Lobby.Door", "--str", "return 2"],
            "Part is not a Lua source container",
        ),
        (
            &source,
            &["Spawner"],
            "Provide exactly one source value: --value-json/--json or --str",
        ),
        (
            &source,
            &["Spawner", "--source-file", &text, "--str", "return 2"],
            "Provide either --source-file or --str/--value-json, not both",
        ),
        (
            &add,
            &["Lobby", "-n", "A", "-c", "Part", "-p", "Name=B"],
            "The Name of a new instance is `-n`, in a batch `name`, not a property",
        ),
        (
            &add,
            &["Lobby", "-n", "A", "-c", "Part", "-p", "Parent=B"],
            "The Parent of a new instance is the path before `-n`, in a batch `parent`, not a property",
        ),
        (
            &["ba", &store],
            &["Lobby", "--batch", "[]"],
            "--batch takes the service alone; put the rest of the path in each op",
        ),
    ];
    let batches = [
        ("[1]", "an op must be a JSON object"),
        (r#"[{"op":5}]"#, "op must be a string, got 5"),
        ("\n", "Batch input changes nothing"),
        (
            r#""Lobby" one two Anchored=true"#,
            "a class and its fields follow a quoted name",
        ),
        (
            r#"[{"op":"set","path":"Workspace.Lobby"}]"#,
            "set needs props, class, attrs, tags, source or sourceFile",
        ),
        (
            r#"[{"op":"set","path":"Workspace.Lobby.Door","source":"x"}]"#,
            "Part is not a Lua source container",
        ),
        (
            r#"[{"op":"set","path":"Workspace.Spawner","props":{"Source":5}}]"#,
            "Source must be a string",
        ),
        (
            r#"[{"op":"set","path":"Workspace.Lobby","tags":["a"],"props":{"Tags":["b"]}}]"#,
            "give tags or props.Tags, not both",
        ),
        (
            r#"[{"op":"upsert","parent":"Workspace.None[2]","name":"A","class":"Folder"}]"#,
            "No matching instance path: Workspace.None[2]; an upsert adds the parents its path lacks, but none with a number",
        ),
        (
            r#"[{"parent":"Workspace","name":"A","class":"Folder","settingsId":"door"}]"#,
            "settingsId already exists: door",
        ),
        (
            r#"[{"op":"remove","path":"Workspace.Lobby.Door"},{"parent":"Workspace","name":"A","class":"Folder","settingsId":"door"}]"#,
            "settingsId door belonged to an instance this batch removed",
        ),
        (
            r#"[{"op":"move","service":"Workspace","path":"Lobby.Door","parent":"ReplicatedStorage"}]"#,
            "parent ReplicatedStorage is in Workspace and ReplicatedStorage is a service too; give Workspace.ReplicatedStorage or game.ReplicatedStorage",
        ),
        (
            r#"[{"op":"upsert","parent":"ReplicatedStorage","name":"Walk","class":"KeyframeSequence","keyframes":{"0":{"Head":{"at":[0,1]}}}}]"#,
            "[0,1] is no place; give the studs from where it rests as [x,y,z]",
        ),
    ];
    let mut wrong = Vec::new();
    let mut judge = |given: String, told: Option<String>, said: &str| {
        if !told.as_ref().is_some_and(|told| told.contains(said)) {
            wrong.push(format!("{given}\n  said {told:?}\n  not  {said}"));
        }
        if files() != before {
            wrong.push(format!("{given} changed a file"));
        }
    };
    for (command, given, said) in refusals {
        let told = fx.text(&[*command, *given].concat()).error;
        judge(given.join(" "), told, said);
    }
    let file = fx.path("ops.txt");
    for (ops, said) in batches {
        fs::write(&file, ops).unwrap();
        let told = super::edits::run_batch(&fx, &file).err();
        judge(ops.to_string(), told, said);
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A script file that stands where another instance or another file of its own
/// script is names both, and no build leaves one of them out.
#[test]
fn a_script_file_never_takes_the_place_of_something_else() {
    let (two, place) = (
        "are files of the same instance; rename or remove one of them",
        "A script file has the place of the Part `Workspace.Lobby.Door` and would replace it. Name the file differently, or `Door/NAME.luau` for a script inside the Part",
    );
    for (file, said) in [
        ("src/Workspace/Spawner.server.lua", two),
        ("src/Workspace/Lobby/Door.server.luau", place),
    ] {
        let fx = Fixture::new("taken-place");
        let (root, built) = (fx.path(""), fx.path("built.rbxl"));
        fx.text(&["bep", "-r", &root, "-o", &built]).ok();
        let before = (
            fs::read(&built).unwrap(),
            fs::read(fx.store("Workspace")).unwrap(),
        );
        fs::create_dir_all(fx.root.join(file).parent().unwrap()).unwrap();
        fs::write(fx.root.join(file), "return 1\n").unwrap();
        let refused = fx.text(&["bep", "-r", &root, "-o", &built]).err();
        assert!(refused.contains(said), "{file}: {refused}");
        let after = (
            fs::read(&built).unwrap(),
            fs::read(fx.store("Workspace")).unwrap(),
        );
        assert!(after == before, "{file}");
    }
}
