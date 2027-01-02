use super::*;
use crate::bytecode::explorer::UI_PROPERTIES;
use crate::bytecode::search::part_of;
use crate::bytecode::value_text::{Place, value_text};

fn door_lookup() -> Value {
    json!({"c": "Part", "id": "door", "n": "Door", "path": "Workspace.Lobby.Door"})
}

fn border_lookups() -> Value {
    json!([
        {"c": "Part", "id": "border1", "n": "Border", "path": "Workspace.Lobby.Border[1]"},
        {"c": "Part", "id": "border2", "n": "Border", "path": "Workspace.Lobby.Border[2]"},
    ])
}

fn assert_counts_and_references(fx: &Fixture, root: &str) {
    for (args, json, text) in [
        (
            &["-n", "Border", "--count-by", "anchored"][..],
            json!({"false":2}),
            "anchored: 1 different\n2 false",
        ),
        (
            &["--contains", "transparency=0.5", "--count-by", "className"],
            json!({"Part":1}),
            "className: 1 different\n1 Part",
        ),
        (
            &[
                "is:Part",
                "--count-by",
                "Transparency,Parent.Name",
                "-l",
                "1",
            ],
            json!({"Transparency": {".25":1, ".5":1, ".75":1}, "Parent.Name": {"Lobby":3}}),
            "Transparency: 3 different\n1 .25\n2 more; --all or -l N shows more\nParent.Name: 1 different\n3 Lobby",
        ),
    ] {
        let args = [&["f", "Workspace"], args, &["-r", root]].concat();
        assert_eq!(fx.json(&args).ok(), json, "{args:?}");
        assert_eq!(fx.text(&args).stdout.trim_end(), text, "{args:?}");
    }
    for (query, holds) in [
        ("Value.Anchored=true", true),
        ("Value.Anchored=true Value.Material=Wood", true),
        ("Value.@Owner=Ada Value.Parent.Name=Lobby", true),
        ("Value.Size.Y>8", false),
        ("is:ObjectValue not Value.Transparency=0.5", false),
    ] {
        let found = fx.both(&[
            "f",
            "Workspace",
            "is:ObjectValue",
            "--where",
            query,
            "-F",
            "id",
            "-r",
            root,
        ]);
        let expected = if holds {
            json!([{"id": "target"}])
        } else {
            json!([])
        };
        assert_eq!(found, expected, "{query}");
    }
}

#[test]
fn find_filters_by_name_class_tag_property_attribute_and_fields() {
    let fx = Fixture::new("find-filters");
    let root = fx.path("");
    let run = |args: &[&str]| fx.both(&[&["f", "Workspace"], args, &["-r", &root]].concat());
    assert_eq!(run(&["-n", "Border"]), border_lookups());
    assert_counts_and_references(&fx, &root);
    assert!(
        fx.text(&["f", "--contains", "Source=buy", "-r", &root])
            .err()
            .contains("rbx sg")
    );
    assert_eq!(
        fx.both(&["f", "--contains", "@owner=DA", "-r", &root]),
        json!([door_lookup()])
    );
    assert_eq!(
        fx.json(&[
            "f",
            "*",
            "--contains",
            "Name=ord",
            "--count-by",
            "Name",
            "--limit",
            "1",
            "-r",
            &root
        ])
        .ok(),
        json!({"Border":2})
    );
    assert_eq!(
        fx.both(&["f", "--contains", "Name=ord", "--limit", "1", "-r", &root]),
        json!([border_lookups()[0]])
    );
    let named = |rest: &[&str]| {
        let args = [&["f", "-n", "Config", "-r", &root][..], rest].concat();
        assert_eq!(fx.both(&args), json!([{"id": "config", "n": "Config"}]));
    };
    named(&["-s", "Workspace,ReplicatedStorage", "-F", "id,n"]);
    named(&[
        "-s",
        "Workspace",
        "-s",
        "ReplicatedStorage",
        "-F",
        "id",
        "-F",
        "n",
    ]);
    assert_eq!(
        run(&["-c", "Script"]),
        json!([
            {"c": "Script", "id": "spawner", "n": "Spawner", "path": "Workspace.Spawner"},
            {"c": "LocalScript", "id": "helper", "n": "Helper", "path": "Workspace.Lobby.Helper"},
        ])
    );
    assert_eq!(run(&["-t", "Interactive"]), json!([door_lookup()]));
    assert_eq!(run(&["-p", "Anchored=true"]), json!([door_lookup()]));
    assert_eq!(run(&["-p", "Anchored"]), json!([door_lookup()]));
    assert_eq!(run(&["-a", "Reviewed=true"]), json!([door_lookup()]));
    assert_eq!(run(&["-a", "Owner=\"Bob\""]), json!([]));
    assert_eq!(run(&["Nope"]), json!([]));
    for query in [
        "Lobby.Door",
        "\"Door\" is:PVInstance",
        "D*r and not is:Folder",
        "is:BasePart !Border",
        "(Door or Nope) is:Part",
        "tag:Interactive",
        "Size.Y>5",
        "Size=4,8,1",
        "is:Part Position.Y=4",
        "Color=#ff8000",
        "Color=255,128,0",
        "Color=Color3.fromRGB(255, 128, 0)",
        "Material=wood",
        "Material=Enum.Material.Wood",
        "Transparency=0.50 CanCollide=true",
        "Owner=A*",
        "Owner='Ada'",
        "Owner=ada",
        "Tags=Interactive",
        "@Owner Weight>=2.5",
        "Parent.Name=Lobby Anchored=true",
        "Parent.Parent.Gravity=120 @Owner",
    ] {
        let found = run(&["--where", query]);
        assert_eq!(found, json!([door_lookup()]), "{query}");
    }
    for (query, error) in [
        ("Bogus=1", "has the property or attribute Bogus"),
        ("is:Part Materail=Wood", "nearest: Material"),
        ("Material=Wod", "Material has no item Wod; nearest: Wood"),
        ("Anchored=maybe", "Anchored cannot be maybe"),
        (
            "is:BasePrt",
            "Roblox has no class BasePrt; nearest: BasePart",
        ),
        ("is:Part,is:Folder", "write is:Part or is:Folder"),
        ("Part", "is:Part finds instances of that class"),
        ("Lighting", "`rbx tr Lighting` shows the service itself"),
        ("Locked", "Locked=VALUE"),
        ("is:Part !Locked", "Locked=VALUE"),
        ("Doorway|Window", "`Doorway or Window`"),
        ("Size>5", "such as Size.X>5"),
        ("Size.W=5", "its parts are Size.X, Size.Y, Size.Z"),
        (
            "Owner=Ada Lovelace",
            "goes in quotes: Owner=\"Ada Lovelace\"",
        ),
        ("Owner=", "Owner= needs a value"),
        ("(Door", "parenthesis of the query is not closed"),
    ] {
        let run = ["f", "Workspace", "--where", query, "-r", &root];
        let found = fx.text(&run).error.unwrap_or_default();
        assert!(found.contains(error), "{query}: {found}");
    }
    assert_eq!(
        run(&["Door", "-F", "id,n"]),
        json!([{"id": "door", "n": "Door"}])
    );
    assert_eq!(
        run(&["Border", "--limit", "1"]),
        json!([border_lookups()[0]])
    );
    assert_eq!(run(&["Border", "--limit", "1", "--all"]), border_lookups());
    assert_eq!(
        run(&["Door", "-F", "lookup,prop:Transparency,attr:Owner"]),
        json!([{"attrs": {"Owner": "Ada"}, "c": "Part", "id": "door", "n": "Door", "path": "Workspace.Lobby.Door", "props": {"Transparency": 0.5}}])
    );
}

#[test]
fn a_find_goes_on_with_what_is_left_out() {
    let fx = Fixture::new("left-out");
    let root = fx.path("");
    for found in [
        &["f", "Door"][..],
        &["f", "Door", "--path", "Workspace"],
        &["f", "Door", "--path", "Workspace.Lobby"],
        &["f", "Workspace.Lobby", "Door"],
        &["f", "Workspace", "-a", "Owner=Ada"],
        &["f", "--where", "Owner=Ada"],
        &[
            "f",
            "Workspace",
            "Lobby",
            "--where",
            "is:Part Anchored=true",
        ],
        &["f", "Workspace.Lobby", "--where", "Transparency=0.5"],
        &[
            "f",
            "Workspace",
            "Lobby",
            "-c",
            "Part",
            "-p",
            "Anchored=true",
        ],
        &["f", "replicatedstorage,Workspace", "-p", "Material=Wood"],
        &["f", "Lobby", "-n", "Door"],
        &["f", "lobby/door"],
        &["f", "workspace", "-n", "Door"],
        &["f", "workspace/lobby", "-c", "Part", "-a", "Owner"],
        &["f", "src/Workspace/Lobby/Door"],
        &["f", "src/Workspace/Lobby", "Anchored=true"],
        &["f", "--parent", "src/Workspace/Lobby", "-n", "Door"],
        &["in", "Door", "-F", "lookup"],
        &["in", "Workspace.Lobby", "Door", "-F", "lookup"],
        &["in", "workspace", "lobby/door", "-F", "lookup"],
        &["in", "src/Workspace/Lobby/Door", "-F", "lookup"],
    ] {
        let run = [found, &["-r", &root]].concat();
        let door = match found[0] {
            "in" => door_lookup(),
            _ => json!([door_lookup()]),
        };
        assert_eq!(fx.both(&run), door, "{found:?}");
    }
    let tree = |targets: &[&str]| fx.text(&[&["tr"], targets, &["-r", &root]].concat());
    let lobby = tree(&["Workspace.Lobby"]).ok();
    for target in ["Lobby", "workspace/lobby", "src/Workspace/Lobby"] {
        assert_eq!(tree(&[target]).ok(), lobby, "{target}");
    }
    let services = tree(&[]).ok();
    let mut services = services.as_array().unwrap().iter();
    let workspace = services.find(|service| service["path"] == "Workspace");
    assert_eq!(workspace.unwrap()["nodes"], tree(&["Workspace"]).ok());
    let nowhere = json!({"path": "Loby", "error": "No service or instance is named Loby; nearest: Workspace.Lobby"});
    let several = tree(&["Lobby", "Loby"]);
    assert!(several.error.is_some());
    let lobby = json!({"path": "Workspace.Lobby", "nodes": lobby});
    assert_eq!(several.value, json!([lobby, nowhere]));
    for (lost, error) in [
        (
            &["tr", "Worksapce"][..],
            "No service or instance is named Worksapce; nearest: Workspace",
        ),
        (
            &["f", "Workspace.Loby", "-n", "Door"],
            "Workspace.Loby is not in Workspace; the closest is Workspace.Lobby.",
        ),
        (
            &["in", "Workspace.Lobby.Dor.Size"],
            "Workspace.Lobby.Dor.Size is not in Workspace: Workspace.Lobby has no Dor.Size; the closest is Workspace.Lobby.Door.",
        ),
        (
            &["f", "--parent", "Loby", "-n", "Door"],
            "Nothing is at Loby; nearest: Workspace.Lobby",
        ),
        (&["f", "Workspace", "Color=Bogus"], "Color cannot be Bogus"),
    ] {
        let found = fx.text(&[lost, &["-r", &root]].concat()).err();
        assert!(found.starts_with(error), "{lost:?}: {found}");
    }
    let empty = fx.text(&["f", "Workspace", "-r", &root]).err();
    assert!(
        empty.starts_with("Say what to find: rbx f Workspace NAME"),
        "{empty}"
    );
    let lists_all = |line: &[&str]| match Cli::try_parse_from(line).unwrap().command {
        crate::cli::Commands::BytecodeGetProperty(args) => {
            crate::bytecode::stored_properties_request(&args).is_some()
        }
        _ => false,
    };
    assert!(lists_all(&["rbx", "bg", "Workspace"]));
    assert!(lists_all(&["rbx", "bg", "Workspace", "Lobby.Door"]));
    assert!(lists_all(&[
        "rbx",
        "bg",
        "Workspace",
        "Lobby.Door",
        "-S",
        "attribute"
    ]));
    assert!(!lists_all(&["rbx", "bg", "Workspace", "-p", "Gravity"]));
}

#[test]
fn inspect_reads_properties_attributes_sources_and_references() {
    let fx = Fixture::new("inspect-fields");
    let root = fx.path("");
    assert_eq!(
        fx.both(&["in", "Workspace", "Door", "-F", "props", "-r", &root]),
        json!({"props": door_props()})
    );
    assert_eq!(
        fx.text(&["in", "Workspace", "Door", "-F", "attrs,props", "-r", &root])
            .ok(),
        json!({"attrs": door_attrs(false), "props": door_props()})
    );
    assert_eq!(
        fx.json(&["in", "Workspace", "Door", "-F", "attrs,props", "-r", &root])
            .ok(),
        json!({"attrs": door_attrs(true), "props": door_props()})
    );
    assert_eq!(
        fx.both(&[
            "in",
            "Workspace",
            "Door",
            "-F",
            "prop:Anchored,attr:Owner,size.y",
            "-r",
            &root
        ]),
        json!({"attrs": {"Owner": "Ada"}, "props": {"Anchored": true, "Size.Y": 8.0}})
    );
    assert_eq!(
        fx.both(&[
            "in",
            "Workspace",
            "Spawner",
            "-F",
            "prop:Source",
            "-r",
            &root
        ]),
        json!({"props": {"Source": SPAWNER_SOURCE}})
    );
    assert_eq!(
        fx.both(&[
            "in",
            "Workspace",
            "Lobby.Helper",
            "-F",
            "prop:Source",
            "-r",
            &root
        ]),
        json!({"props": {"Source": HELPER_SOURCE}})
    );
    let door_ref = json!({"_type": "Ref", "pathOrdinals": [1, 1, 1], "pathSegments": ["Workspace", "Lobby", "Door"], "settingsId": "door"});
    assert_eq!(
        fx.both(&["in", "Workspace", "Target", "-F", "props", "-r", &root]),
        json!({"props": {"Value": door_ref}})
    );
    assert_eq!(
        fx.both(&[
            "in",
            "ReplicatedStorage",
            "Link",
            "-F",
            "props",
            "-r",
            &root
        ]),
        json!({"props": {"Value": door_ref}})
    );
    assert_eq!(
        fx.both(&["in", "Workspace", "Café ☕", "-r", &root]),
        json!({"c": "Folder", "cc": 0, "id": "cafe", "n": "Café ☕", "path": "Workspace.Café ☕"})
    );
    assert_eq!(
        fx.both(&[
            "in",
            "Workspace",
            "--path",
            "[\"Workspace\",\"Lobby\",\"Border\"]",
            "--ords",
            "[1,1,2]",
            "-r",
            &root
        ]),
        json!({"c": "Part", "cc": 0, "id": "border2", "n": "Border", "path": "Workspace.Lobby.Border[2]"})
    );
    assert_eq!(
        fx.both(&["in", "-s", "Workspace", "Door", "-r", &root]),
        json!({"c": "Part", "cc": 0, "id": "door", "n": "Door", "path": "Workspace.Lobby.Door"})
    );
    assert_eq!(
        fx.both(&["in", "Workspace", "-x", "0", "-F", "brief,hpl", "-r", &root]),
        json!({"c": "Workspace", "cc": 4, "hpl": false, "id": "ws", "n": "Workspace", "path": "Workspace"})
    );
    let shown = |words: &str, props: Value, attrs: Value| {
        let of =
            |(name, value): (&str, Value)| (!value.is_null()).then(|| (name.to_string(), value));
        let path = ("path", json!("Workspace.Lobby.Door"));
        let record = [path, ("props", props), ("attrs", attrs)].into_iter();
        let record = Value::Object(record.filter_map(of).collect());
        let words = words.split(' ').collect::<Vec<_>>();
        let run = [&["in"], &words[..], &["-r", &root]].concat();
        assert_eq!(fx.both(&run), record, "{words:?}");
    };
    let size = json!({"_type": "Vector3", "x": 4.0, "y": 8.0, "z": 1.0});
    let none = Value::Null;
    let owner = json!({"Owner": "Ada"});
    shown(
        "Workspace.Lobby.Door.Size",
        json!({ "Size": &size }),
        none.clone(),
    );
    shown("Lobby.Door.Size.Y", json!({"Size.Y": 8.0}), none);
    shown(
        "Workspace Lobby.Door Size Owner",
        json!({ "Size": &size }),
        owner.clone(),
    );
    shown("Door Size Owner", json!({ "Size": &size }), owner);
    assert_eq!(
        fx.text(&["in", "Workspace.Lobby.Border.Size", "-r", &root])
            .err(),
        "Workspace.Lobby.Border names 2 instances: Workspace.Lobby.Border[1], Workspace.Lobby.Border[2]. Give one of these paths"
    );
    let store = fx.store_arg("Workspace");
    for (path, value) in [
        ("Lobby.Door.Anchored", json!(true)),
        ("Lobby.Door.className", json!("Part")),
        ("Lobby.Door.Size.Y", json!(8.0)),
        ("Lobby.Door.Owner", json!("Ada")),
    ] {
        assert_eq!(fx.both(&["bg", &store, path]), value, "{path}");
    }
    assert_eq!(
        fx.text(&["br", "-f", &store, "Lobby.Door.Anchored"]).err(),
        "Lobby.Door.Anchored is no instance but a property of the Part: `rbx bg Workspace.Lobby.Door Anchored` reads it, `rbx bs Workspace.Lobby.Door Anchored=VALUE` sets it"
    );
}

fn set_result(property: &str) -> Value {
    json!({
        "changedPaths": ["<root>/instances/Workspace.renium"],
        "ok": true,
        "property": property,
        "settingsFile": "<root>/instances/Workspace.renium",
    })
}

#[test]
fn one_call_reads_several_saved_values() {
    let fx = Fixture::new("several");
    let root = fx.path("");
    let names = |found: &Value| {
        let found = found.as_array().unwrap().iter();
        let named = found.map(|one| {
            one["n"]
                .as_str()
                .or(one["name"].as_str())
                .unwrap()
                .to_string()
        });
        named.collect::<Vec<_>>()
    };
    assert_eq!(
        fx.both(&[
            "bg",
            &fx.store_arg("Workspace"),
            "Lobby.Door",
            "Anchored",
            "Transparency",
            "Owner",
        ]),
        json!({ "Anchored": true, "Transparency": 0.5, "Owner": "Ada" })
    );
    let both = fx.both(&["in", "Workspace", "Lobby.Door", "Target", "-r", &root]);
    assert_eq!(names(&both), ["Door", "Target"], "{both}");
    let place = fx.path("several.rbxl");
    fx.text(&["bep", "-r", &root, "-o", &place]).ok();
    // Selectors of one kind are alternatives, those of two kinds narrow each other.
    for (selectors, expected) in [
        (&["-n", "Door", "-n", "Target"][..], &["Door", "Target"][..]),
        (
            &["-c", "ModuleScript", "-c", "ObjectValue"],
            &["Config", "Link", "Target"],
        ),
        (
            &["-s", "print('spawn')", "-s", "rounds"],
            &["Config", "Spawner"],
        ),
        (&["-n", "Door", "-n", "Target", "-c", "Part"], &["Door"]),
    ] {
        let found = fx.json(&[&["q", &place], selectors].concat()).ok();
        let mut found = names(&found["matches"]);
        found.sort();
        assert_eq!(found, expected, "{selectors:?}");
    }
}

#[test]
fn set_property_writes_every_value_form() {
    let fx = Fixture::new("set-values");
    let store = fx.store_arg("Workspace");
    let set = |args: &[&str]| {
        fx.text(&[&["bs", "-f", &store, "Lobby.Door", "-p"], args].concat())
            .ok()
    };
    let get = |property: &str| fx.both(&["bg", "-f", &store, "Door", property]);
    assert_eq!(
        set(&["Transparency", "--num", "0.25"]),
        set_result("Transparency")
    );
    assert_eq!(get("Transparency"), json!(0.25));
    assert_eq!(
        set(&["Anchored", "--bool", "false"]),
        set_result("Anchored")
    );
    assert_eq!(
        get("Anchored,Transparency"),
        json!({"Anchored": false, "Transparency": 0.25})
    );
    assert_eq!(set(&["Transparency", "--null"]), set_result("Transparency"));
    assert_eq!(get("Transparency"), json!(0.0));
    assert!(
        !fx.read_store("Workspace").instances[2]
            .properties
            .contains_key("Transparency")
    );
    assert_eq!(
        set(&["Size", "-j", r#"{"_type":"Vector3","x":1,"y":2,"z":3}"#]),
        set_result("Size")
    );
    assert_eq!(
        get("Size"),
        json!({"_type": "Vector3", "x": 1.0, "y": 2.0, "z": 3.0})
    );
    let unchanged = fx
        .text(&["bs", "-f", &store, "Door", "-p", "Size", "-j", "[1,2,3]"])
        .ok();
    assert_eq!(unchanged["changedPaths"], json!([]));
    assert_eq!(set(&["Size", "-j", "[2,2,2]"]), set_result("Size"));
    assert_eq!(
        get("Size"),
        json!({"_type": "Vector3", "x": 2.0, "y": 2.0, "z": 2.0})
    );
    assert_eq!(
        set(&["Color", "-j", r#"{"_type":"Color3","r":0,"g":0,"b":1}"#]),
        set_result("Color")
    );
    assert_eq!(
        get("Color"),
        json!({"_type": "Color3", "b": 1.0, "g": 0.0, "r": 0.0})
    );
    assert_eq!(
        set(&["Material", "--str", "Plastic"]),
        set_result("Material")
    );
    assert_eq!(
        get("Material"),
        json!({"_type": "EnumItem", "name": "Plastic"})
    );
    assert_eq!(
        set(&[
            "Material",
            "-j",
            r#"{"_type":"EnumItem","enumType":"Material","name":"Grass"}"#
        ]),
        set_result("Material")
    );
    assert_eq!(
        get("Material"),
        json!({"_type": "EnumItem", "name": "Grass"})
    );
    assert_eq!(set(&["Tags", "-j", r#"["A","B"]"#]), set_result("Tags"));
    assert_eq!(get("Tags"), json!(["A", "B"]));
    assert_eq!(
        set(&["Name", "--str", "VIP Door"]).get("name"),
        Some(&json!("VIP Door"))
    );
    assert_eq!(
        fx.json(&[
            "bs",
            "-f",
            &store,
            "VIP Door",
            "-p",
            "Transparency",
            "--num",
            "0.75"
        ])
        .ok(),
        set_result("Transparency")
    );
    let typed = fx
        .text(&["bs", "-f", &store, "VIP Door", "-p", "Size", "--str", "big"])
        .err();
    assert!(
        typed.contains("Size needs a Vector3, got \"big\"; for example `-p 'Size=[1,2,3]'`"),
        "{typed}"
    );
}

#[test]
fn edits_refuse_an_attribute_name_roblox_refuses() {
    let fx = Fixture::new("set-attribute-names");
    let store = fx.store_arg("Workspace");
    let mut document = fx.read_store("Workspace");
    for name in ["has space", "RBX_Seen"] {
        document.instances[2]
            .attributes
            .insert(name.to_string(), json!(1));
    }
    fx.write_store("Workspace", &document);
    let before = fs::read(fx.store("Workspace")).unwrap();
    let set = |scope: &str, name: &str, value: &[&str]| {
        fx.text(
            &[
                &["bs", "-f", &store, "Door", "-S", scope, "-p", name],
                value,
            ]
            .concat(),
        )
    };
    let spaced = "Attribute name \"has space\" holds ' '; Roblox takes letters, digits, `_`, `.`, `-` and `/`";
    let too_long = "a".repeat(101);
    for (name, refusal) in [
        ("has space", spaced),
        ("", "An attribute name cannot be empty"),
        (
            "Café",
            "Attribute name \"Café\" holds 'é'; Roblox takes letters, digits, `_`, `.`, `-` and `/`",
        ),
        (
            "RBX_Seen",
            "Attribute name \"RBX_Seen\" starts with RBX, which Roblox reserves for its own attributes",
        ),
        (
            too_long.as_str(),
            "An attribute name holds at most 100 characters, got 101",
        ),
    ] {
        assert_eq!(set("attribute", name, &["--num", "2"]).err(), refusal);
    }
    assert_eq!(set("auto", "has space", &["--num", "2"]).err(), spaced);
    let batch = fx.root.join("panel-edit.json");
    let panel_edit = |name: &str| {
        fs::write(
            &batch,
            json!([{
                "service": "Workspace",
                "settingsId": "door",
                "className": "Part",
                "pathSegments": ["Workspace", "Lobby", "Door"],
                "pathOrdinals": [1, 1, 1],
                "scope": "attribute",
                "property": name,
                "value": 2,
            }])
            .to_string(),
        )
        .unwrap();
        fx.text(&[
            "bytecode-apply-property-batch",
            "--project-root",
            &fx.path(""),
            "--input",
            &batch.to_string_lossy(),
            "--direction",
            "files-to-studio",
        ])
    };
    assert_eq!(panel_edit("has space").err(), spaced);
    assert_eq!(fs::read(fx.store("Workspace")).unwrap(), before);

    let longest = "a".repeat(100);
    set("attribute", "Stage.Boss-1/hp_max", &["--num", "2"]).ok();
    set("attribute", &longest, &["--num", "2"]).ok();
    assert_eq!(panel_edit("Kind").ok()["applied"], json!(1));
    set("attribute", "has space", &["--null"]).ok();
    let attributes = fx.read_store("Workspace").instances[2].attributes.clone();
    for name in ["Stage.Boss-1/hp_max", longest.as_str(), "Kind", "RBX_Seen"] {
        assert!(attributes.contains_key(name), "{name}");
    }
    assert!(!attributes.contains_key("has space"));
}

#[test]
fn set_property_renames_scripts_moves_source_files_and_writes_source() {
    let fx = Fixture::new("set-name-source");
    let store = fx.store_arg("Workspace");
    let renamed = fx
        .text(&[
            "bs", "-f", &store, "Spawner", "-p", "Name", "--str", "Launcher",
        ])
        .ok();
    assert_eq!(
        renamed,
        json!({
            "changedPaths": ["<root>/instances/Workspace.renium", "<root>/src/Workspace/Launcher.server.luau", "<root>/src/Workspace/Spawner.server.luau"],
            "className": "Script",
            "name": "Launcher",
            "ok": true,
            "pathOrdinals": [1, 1],
            "pathSegments": ["Workspace", "Launcher"],
            "property": "Name",
            "settingsFile": "<root>/instances/Workspace.renium",
            "settingsId": "spawner",
        })
    );
    assert!(!fx.exists("src/Workspace/Spawner.server.luau"));
    assert_eq!(
        fs::read_to_string(fx.root.join("src/Workspace/Launcher.server.luau")).unwrap(),
        SPAWNER_SOURCE
    );
    let source = fx
        .text(&[
            "bs",
            "-f",
            &store,
            "Launcher",
            "-p",
            "Source",
            "--str",
            "print('launch')",
        ])
        .ok();
    assert_eq!(
        source,
        json!({
            "changedPaths": ["<root>/src/Workspace/Launcher.server.luau"],
            "ok": true,
            "property": "Source",
            "settingsFile": "<root>/instances/Workspace.renium",
            "sourcePath": "<root>/src/Workspace/Launcher.server.luau",
        })
    );
    assert_eq!(
        fx.both(&["bg", "-f", &store, "Launcher", "Source"]),
        json!("print('launch')")
    );
    let same = fx
        .json(&[
            "bs",
            "-f",
            &store,
            "Launcher",
            "-p",
            "Source",
            "--str",
            "print('launch')",
        ])
        .ok();
    assert_eq!(same["changedPaths"], json!([]));
    assert_eq!(
        fx.text(&["bs", "-f", &store, "-p", "Name", "--str", "World"])
            .err(),
        "The Workspace service root cannot be renamed"
    );
}

#[test]
fn set_property_reparents_and_rewrites_cross_service_references() {
    let fx = Fixture::new("set-parent");
    let store = fx.store_arg("Workspace");
    let replicated = fx.store_arg("ReplicatedStorage");
    let moved = fx
        .text(&["bs", "-f", &store, "Door", "-p", "Parent", "--str", "cafe"])
        .ok();
    assert_eq!(
        moved,
        json!({
            "changedPaths": ["<root>/instances/ReplicatedStorage.renium", "<root>/instances/Workspace.renium"],
            "className": "Part",
            "name": "Door",
            "ok": true,
            "pathOrdinals": [1, 1, 1],
            "pathSegments": ["Workspace", "Café ☕", "Door"],
            "property": "Parent",
            "settingsFile": "<root>/instances/Workspace.renium",
            "settingsId": "door",
        })
    );
    assert_eq!(
        fx.both(&["bg", "-f", &store, "Door", "Parent"]),
        json!("cafe")
    );
    let moved_ref = json!({"_type": "Ref", "pathOrdinals": [1, 1, 1], "pathSegments": ["Workspace", "Café ☕", "Door"], "settingsId": "door"});
    assert_eq!(
        fx.both(&["bg", "-f", &replicated, "Link", "Value"]),
        moved_ref
    );
    assert_eq!(fx.both(&["bg", "-f", &store, "Target", "Value"]), moved_ref);
    let err = |args: &[&str]| fx.text(&[&["bs", "-f", &store], args].concat()).err();
    assert_eq!(
        err(&["Lobby", "-p", "Parent", "--str", "helper"]),
        "Cannot set Parent to the instance itself or one of its descendants"
    );
    assert_eq!(
        err(&["Lobby", "-p", "Parent", "--str", "nope"]),
        "Parent takes a settings ID; `rbx mv SERVICE PATH -I nope` moves an instance by path"
    );
    assert_eq!(
        err(&["-p", "Parent", "--str", "lobby"]),
        "The service root cannot be moved under another instance"
    );
    assert_eq!(
        err(&["Lobby", "-p", "Parent", "--null"]),
        "Only the service root can have no parent"
    );
    assert_eq!(
        err(&["Lobby", "-p", "Parent", "-j", "99"]),
        "Parent index is out of range"
    );
    assert_eq!(
        err(&["Lobby", "-p", "Parent", "--num", "7"]),
        "Parent index is out of range"
    );
    assert_eq!(
        err(&["Lobby", "-p", "Parent", "--bool", "true"]),
        "Parent must be null, an index, or a settings id"
    );
    let by_index = fx
        .text(&["bs", "-f", &store, "Lobby", "-p", "Parent", "-j", "6"])
        .ok();
    assert_eq!(
        by_index["pathSegments"],
        json!(["Workspace", "Café ☕", "Lobby"])
    );
}

#[test]
fn references_into_another_service_follow_renames_and_moves_and_clear_on_removal() {
    let fx = outside_reference_fixture("outside-refs");
    let workspace = fx.store_arg("Workspace");
    let server = fx.store_arg("ServerScriptService");
    let both_stores = json!([
        "<root>/instances/ServerScriptService.renium",
        "<root>/instances/Workspace.renium"
    ]);
    let value = || fx.both(&["bg", "-f", &workspace, "Target", "Value"]);
    let edit = |target: &str, property: &str, text: &str| {
        fx.text(&["bs", "-f", &server, target, "-p", property, "--str", text])
            .ok()
    };
    fx.text(&[
        "bs",
        "-f",
        &workspace,
        "Target",
        "-p",
        "Value",
        "--str",
        "ServerScriptService.Tools.Util",
    ])
    .ok();
    assert_eq!(edit("Util", "Name", "Helper")["changedPaths"], both_stores);
    assert_eq!(
        value(),
        outside_reference(
            &["ServerScriptService", "Tools", "Helper"],
            &[1, 1, 1],
            "editor:2"
        )
    );
    edit("Tools", "Name", "Kit");
    assert_eq!(
        value(),
        outside_reference(
            &["ServerScriptService", "Kit", "Helper"],
            &[1, 1, 1],
            "editor:2"
        )
    );
    edit("Helper", "Parent", "sss");
    assert_eq!(
        value(),
        outside_reference(&["ServerScriptService", "Helper"], &[1, 1], "editor:2")
    );
    assert_eq!(
        built_reference_target(&fx, "Workspace.Target").as_deref(),
        Some("ServerScriptService.Helper")
    );
    let compared = fx
        .text(&[
            "cmp",
            &fx.path("references.rbxl"),
            "--full",
            "--project",
            &fx.path("renium.project.jsonc"),
        ])
        .ok();
    assert_eq!(compared["matches"], json!(true), "{compared}");
    // Renaming the Workspace instance that shares the target's id leaves the
    // reference alone, and so it does one that names nothing in its service.
    let dangling = outside_reference(
        &["ReplicatedStorage", "Shared", "Gone"],
        &[1, 1, 1],
        "editor:2",
    );
    let mut with_dangling = fx.read_store("Workspace");
    with_dangling.instances.push(with_values(
        settings_instance("stale", "Stale", "ObjectValue", Some(0)),
        &[("Value", dangling.clone())],
        &[],
    ));
    fx.write_store("Workspace", &with_dangling);
    fx.text(&[
        "bs", "-f", &workspace, "Clash", "-p", "Name", "--str", "Other",
    ])
    .ok();
    assert_eq!(
        value(),
        outside_reference(&["ServerScriptService", "Helper"], &[1, 1], "editor:2")
    );
    assert_eq!(
        fx.both(&["bg", "-f", &workspace, "Stale", "Value"]),
        dangling
    );
    fx.text(&["br", "-f", &workspace, "Stale"]).ok();
    edit("Helper", "Parent", "editor:1");
    let removed = fx.text(&["br", "-f", &server, "Kit"]).ok();
    assert_eq!(removed["changedPaths"], both_stores);
    assert_eq!(value(), json!({"_type": "Ref"}));
    assert_eq!(built_reference_target(&fx, "Workspace.Target"), None);
}

#[test]
fn set_property_where_writes_every_match_or_none() {
    use crate::bytecode::answer::{listed_paths, unshared};
    use crate::editor::types::EditorInstancePath;
    let fx = Fixture::new("set-where");
    let store = fx.store_arg("Workspace");
    let set = |args: &[&str]| fx.text(&[&["bs", "-f", &store, "--where"], args].concat());
    let before = fs::read(fx.store("Workspace")).unwrap();
    let mixed = set(&["Border or Target", "-p", "Anchored=false"]).err();
    assert!(
        mixed.contains("Property \"Anchored\" does not exist on ObjectValue"),
        "{mixed}"
    );
    assert_eq!(fs::read(fx.store("Workspace")).unwrap(), before);
    assert_eq!(
        set(&["Border", "-p", "Anchored=true", "-p", "Transparency=0.1"]).ok(),
        json!({
            "changedPaths": ["<root>/instances/Workspace.renium"],
            "instances": ["Workspace.Lobby.Border[1-2]"],
            "matched": 2,
            "ok": true,
            "scope": "Workspace",
            "set": ["Anchored", "Transparency"],
            "settingsFile": "<root>/instances/Workspace.renium",
            "where": "Border",
        })
    );
    let several = ["Lobby.Border[1]", "Lobby.Border[2]", "-p", "Anchored=true"];
    let several = fx
        .text(&[&["bs", "-f", &store], &several[..]].concat())
        .ok();
    assert_eq!(several["instances"], json!(["Workspace.Lobby.Border[1-2]"]));
    let first = ["Lobby.Border[1]", "Lobby.Door", "-p", "Transparency=0.1"];
    let first = fx.text(&[&["bs", "-f", &store], &first[..]].concat()).ok();
    assert_eq!(
        first["instances"],
        json!(["Workspace.Lobby.Border[1]", "Workspace.Lobby.Door"])
    );
    let absent = ["Lobby.Border[1]", "Lobby.Rail", "-p", "Anchored=false"];
    fx.text(&[&["bs", "-f", &store], &absent[..]].concat())
        .err();
    let instances = fx.read_store("Workspace").instances;
    for border in [&instances[3], &instances[4]] {
        assert_eq!(border.properties["Anchored"], json!(true));
        assert_eq!(border.properties["Transparency"], json!(0.1));
    }
    let every_other = (1..60).step_by(2).map(|number| EditorInstancePath {
        path_segments: vec!["Workspace".into(), "Tile".into()],
        path_ordinals: vec![1, number],
        ..Default::default()
    });
    let every_other = every_other.collect::<Vec<_>>();
    assert_eq!(
        listed_paths(&every_other, 5, unshared).0,
        ["Workspace.Tile[1,3,5,7,9,11,13,15,17,19 and 20 more]"]
    );
    for name in ["A B", "A B", "Car"] {
        fx.text(&["ba", "-f", &store, "-n", name, "-c", "Model"])
            .ok();
    }
    let scaled = set(&["is:Model", "-p", "Scale=2"]).err();
    assert!(
        scaled.contains(
            "for n = 1, 2 do at(game.Workspace, \"A B\", n):ScaleTo(2) end game.Workspace.Car:ScaleTo(2)'`, then `rbx pl -s Workspace`"
        ),
        "{scaled}"
    );
    // Each match moves once, also below a folder that is one itself.
    set(&["Border or Door", "-p", "CFrame=[1,2,3]"]).ok();
    let raised = set(&["Lobby or Border", "-p", "Position.Y+=2"]).ok();
    assert_eq!(
        (&raised["matched"], &raised["moved"], &raised["set"]),
        (&json!(3), &json!(3), &json!(["Position.Y"]))
    );
    let instances = fx.read_store("Workspace").instances;
    for part in &instances[2..5] {
        assert_eq!(part.properties["CFrame"]["components"][1], json!(4.0));
    }
    crate::daemon::TEST_DAEMON.set(Some(|operation, params| {
        assert_eq!(operation, crate::automation::op::GROUND_MOVES);
        let goes = |path: &str, by: f64, parts: Value| json!({"p": path, "by": by, "parts": parts, "on": "Workspace.Floor"});
        match params["found"] == true {
            true => json!({"ok": true, "moves": [], "stands": 1, "left": ["Workspace.Lobby.Border[2]: 9.0 studs up, but not anchored"]}),
            false if params["paths"] == json!(["Workspace.Lobby"]) => json!({"ok": true, "stands": 0, "left": [], "moves": [goes("Workspace.Lobby", -1.0, json!([[1, 2.5, 3], [1, 4, 3], [1, 9, 3]]))]}),
            false => json!({"ok": true, "stands": 0, "left": [], "moves": [goes("Workspace.Lobby.Door", -1.5, json!([[1, 4, 3]])), goes("Workspace.Lobby.Border[2]", 0.25, json!([[1, 4, 3]]))]}),
        }
    }));
    let ground = |args: &[&str]| fx.text(&[&["bs", "-f", &store, "--ground"], args].concat());
    assert_eq!(
        ground(&["Lobby.Door"]).ok(),
        json!({
            "changedPaths": ["<root>/instances/Workspace.renium"],
            "moved": ["Workspace.Lobby.Door -1.5 onto Workspace.Floor", "Workspace.Lobby.Border[2] +0.2 onto Workspace.Floor"],
            "ok": true,
            "settingsFile": "<root>/instances/Workspace.renium",
        })
    );
    let instances = fx.read_store("Workspace").instances;
    let heights = [2, 3, 4].map(|row| instances[row].properties["CFrame"]["components"][1].clone());
    assert_eq!(json!(heights), json!([2.5, 4.0, 4.25]));
    assert_eq!(
        ground(&["--where", "Border"]).ok(),
        json!({"left": ["Workspace.Lobby.Border[2]: 9.0 studs up, but not anchored"], "matched": 2, "ok": true, "scope": "Workspace", "standAlready": 1, "where": "Border"})
    );
    assert_eq!(
        ground(&["Lobby"]).err(),
        "Workspace.Lobby has parts that stand elsewhere in the files than in Studio; push or pull that first, then set it down"
    );
    let nothing = ground(&[]).err();
    assert!(
        nothing.starts_with("--ground takes what to set down"),
        "{nothing}"
    );
    crate::daemon::TEST_DAEMON.set(None);
    assert_eq!(
        set(&["Border", "-p", "Transparency", "--num", "0.2"]).ok()["set"],
        json!(["Transparency"])
    );
    assert_eq!(
        fx.read_store("Workspace").instances[4].properties["Transparency"],
        json!(0.2)
    );
    let read_as = |given: &[&str]| {
        let line = [&["bs", "-f", &store, "Door", "-p"], given].concat();
        fx.text(&line).ok()["attributeTypes"].clone()
    };
    assert_eq!(
        read_as(&[
            "@Id=007", "-p", "@Level=3", "-p", "@On=true", "-p", "@By=Ada"
        ]),
        json!({"Id": "string", "Level": "number", "On": "boolean"})
    );
    assert_eq!(read_as(&["@Level=4"]), Value::Null);
}

fn project_node(id: &str, name: &str, class: &str, child_count: usize) -> Value {
    json!({
        "c": class,
        "canonicalSettingsId": id,
        "cc": child_count,
        "hpl": false,
        "id": id,
        "n": name,
        "settingsFile": "<root>/instances/Workspace.renium",
    })
}

#[test]
fn batch_runs_every_op_type_with_every_scope_selector() {
    let fx = Fixture::new("batch-ops");
    let store = fx.store_arg("Workspace");
    let run = |ops: &str| fx.both(&["bb", "-f", &store, "-j", ops])["rs"].clone();
    assert_eq!(
        run(
            r#"[{"type":"counts","id":"lobby"},{"type":"counts","path":"Lobby"},{"type":"counts","index":1},{"type":"counts","name":"Lobby"},{"type":"counts","className":"Folder","name":"Lobby"}]"#
        ),
        json!([
            {"d": 4, "n": 9, "r": "lobby", "rc": 4, "t": "counts"},
            {"d": 4, "n": 9, "r": "lobby", "rc": 4, "t": "counts"},
            {"d": 4, "n": 9, "r": "lobby", "rc": 4, "t": "counts"},
            {"d": 4, "n": 9, "r": "lobby", "rc": 4, "t": "counts"},
            {"d": 4, "n": 9, "r": "lobby", "rc": 4, "t": "counts"},
        ])
    );
    let below = r#"[{"type":"counts"},{"type":"counts","path":"Lobby.Door"}]"#;
    assert_eq!(
        fx.both(&["bb", "-f", &store, "Lobby", "-j", below])["rs"],
        json!([
            {"d": 4, "n": 9, "r": "lobby", "rc": 4, "t": "counts"},
            {"d": 0, "n": 9, "r": "door", "rc": 0, "t": "counts"},
        ])
    );
    let missing = "nope is not in Workspace. `rbx pl -s Workspace` pulls what only Studio has";
    assert_eq!(
        run(r#"[{"type":"counts","id":"nope"}]"#),
        json!([{"e": missing, "found": false, "t": "counts"}])
    );
    let children = run(r#"[{"type":"children","id":"lobby"}]"#);
    assert_eq!(
        children,
        json!([{
            "ch": [
                project_node("door", "Door", "Part", 0),
                project_node("border1", "Border", "Part", 0),
                project_node("border2", "Border", "Part", 0),
                project_node("helper", "Helper", "LocalScript", 0),
            ],
            "p": {"c": "Folder", "canonicalSettingsId": "lobby", "cc": 4, "ch": ["door", "border1", "border2", "helper"], "hpl": false, "id": "lobby", "n": "Lobby", "settingsFile": "<root>/instances/Workspace.renium"},
            "t": "children",
        }])
    );
    assert_eq!(
        run(r#"[{"type":"children","path":["Workspace","Lobby"]}]"#),
        children
    );
    assert_eq!(
        run(r#"[{"type":"children","id":"nope"}]"#),
        json!([{"e": missing, "found": false, "t": "children"}])
    );
    assert_eq!(
        run(r#"[{"type":"search","id":"lobby","limit":2}]"#),
        json!([{
            "m": ["lobby", "door"],
            "ns": [
                {"c": "Folder", "canonicalSettingsId": "lobby", "cc": 4, "ch": ["door"], "hpl": false, "id": "lobby", "n": "Lobby", "settingsFile": "<root>/instances/Workspace.renium"},
                project_node("door", "Door", "Part", 0),
            ],
            "r": ["lobby"],
            "t": "search",
            "tr": true,
            "v": ["lobby", "door"],
        }])
    );
    assert_eq!(
        run(r#"[{"type":"search","path":["Workspace","Lobby"],"q":"Border","fields":"id"}]"#),
        json!([{"m": ["border1", "border2"], "ns": [{"id": "lobby"}, {"id": "border1"}, {"id": "border2"}], "r": ["lobby"], "t": "search", "tr": false, "v": ["lobby", "border1", "border2"]}])
    );
    assert_eq!(
        run(r#"[{"type":"search","id":"nope","q":"Door"}]"#),
        json!([{"e": missing, "found": false, "t": "search"}])
    );
    let instance_ops = r#"[{"type":"instance","id":"door","fields":"props,attrs"}]"#;
    assert_eq!(
        fx.text(&["bb", "-f", &store, "-j", instance_ops]).ok()["rs"],
        json!([{"attrs": door_attrs(false), "props": door_props(), "t": "instance"}])
    );
    assert_eq!(
        fx.json(&["bb", "-f", &store, "-j", instance_ops]).ok()["rs"],
        json!([{"attrs": door_attrs(true), "props": door_props(), "t": "instance"}])
    );
    assert_eq!(
        run(r#"[{"type":"instance","path":"Lobby.Border","ords":[1,1,2],"fields":"lookup"}]"#),
        json!([{"c": "Part", "id": "border2", "n": "Border", "path": "Workspace.Lobby.Border[2]", "t": "instance"}])
    );
    assert_eq!(
        run(r#"[{"type":"instance","id":"nope"}]"#),
        json!([{"e": missing, "found": false, "t": "instance"}])
    );
    assert_eq!(
        run(
            r#"[{"type":"find","name":"Border"},{"type":"find","className":"Part","props":["Transparency=0.75"]},{"type":"find","tag":"Interactive","limit":1},{"type":"find","attrs":["Owner=\"Ada\""],"fields":"id"},{"type":"find","parentId":"lobby","className":"LocalScript","fields":"id"},{"type":"find","name":"Nope"}]"#
        ),
        json!([
            {"m": [{"c": "Part", "cc": 0, "hpl": false, "id": "border1", "n": "Border"}, {"c": "Part", "cc": 0, "hpl": false, "id": "border2", "n": "Border"}], "t": "find", "tr": false},
            {"m": [{"c": "Part", "cc": 0, "hpl": false, "id": "border2", "n": "Border"}], "t": "find", "tr": false},
            {"m": [{"c": "Part", "cc": 0, "hpl": false, "id": "door", "n": "Door"}], "t": "find", "tr": false},
            {"m": [{"id": "door"}], "t": "find", "tr": false},
            {"m": [{"id": "helper"}], "t": "find", "tr": false},
            {"m": [], "t": "find", "tr": false},
        ])
    );
    assert_eq!(
        run(r#"[{"type":"find","className":"Part","limit":2}]"#)[0]["tr"],
        json!(true)
    );
    assert_eq!(
        run(
            r#"[{"type":"sources"},{"type":"sources","id":"lobby"},{"type":"sources","id":"nope"}]"#
        ),
        json!([
            {"found": true, "sourcePaths": ["<root>/src/Workspace/Lobby/Helper.client.luau", "<root>/src/Workspace/Spawner.server.luau"], "t": "sources"},
            {"found": true, "sourcePaths": ["<root>/src/Workspace/Lobby/Helper.client.luau"], "t": "sources"},
            {"e": missing, "found": false, "sourcePaths": [], "t": "sources"},
        ])
    );
    assert_eq!(
        run(r#"[{"type":"service","fields":["id","n"]}]"#),
        json!([{
            "ns": [
                {"id": "ws", "n": "Workspace"}, {"id": "lobby", "n": "Lobby"}, {"id": "door", "n": "Door"},
                {"id": "border1", "n": "Border"}, {"id": "border2", "n": "Border"}, {"id": "spawner", "n": "Spawner"},
                {"id": "target", "n": "Target"}, {"id": "cafe", "n": "Café ☕"}, {"id": "helper", "n": "Helper"},
            ],
            "r": ["ws"],
            "t": "service",
        }])
    );
    assert_eq!(
        run(r#"[{"type":"search","q":"Spawner","fields":"lookup,prop:Source,src"}]"#)[0]["ns"][1],
        json!({"c": "Script", "id": "spawner", "n": "Spawner", "path": "Workspace.Spawner", "props": {"Source": SPAWNER_SOURCE}, "src": "<root>/src/Workspace/Spawner.server.luau"})
    );
    assert_eq!(
        run(r#"[{"op":"bq","q":"is:LocalScript","fields":"id"},{"kind":"bc","id":"cafe"}]"#),
        json!([
            {"m": ["helper"], "ns": [{"id": "ws"}, {"id": "lobby"}, {"id": "helper"}], "r": ["ws"], "t": "search", "tr": false, "v": ["ws", "lobby", "helper"]},
            {"d": 0, "n": 9, "r": "cafe", "rc": 0, "t": "counts"},
        ])
    );
}

#[test]
fn a_read_batch_names_every_op_it_refuses() {
    let fx = Fixture::new("batch-refusals");
    let ops = r#"[{"type":"search","q":"is:Prat"},{"type":"counts"},{"type":"search","q":"Anchored=maybe"}]"#;
    let store = fx.store_arg("Workspace");
    let refused = fx.text(&["bb", "-f", &store, "-j", ops]).err();
    let starts = (refused.lines())
        .map(|line| line.split(':').next().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(starts, ["Batch op 0", "Batch op 2"], "{refused}");
}

#[test]
fn a_model_moves_every_part_it_holds() {
    let fx = Fixture::new("model-move");
    let mut document = workspace_document();
    let cart = document.instances.len();
    document.instances.extend([
        settings_instance("cart", "Cart", "Model", Some(0)),
        settings_instance("body", "Body", "Part", Some(cart)),
        settings_instance("wheel", "Wheel", "Part", Some(cart)),
    ]);
    fx.write_store("Workspace", &document);
    let store = fx.store_arg("Workspace");
    let place = |part: &str| {
        let place = fx.both(&["bg", "-f", &store, part, "Position"]);
        ["x", "y", "z"].map(|axis| place[axis].as_f64().unwrap())
    };
    // A part that saves no place stands at the origin.
    for (moved, body, wheel) in [
        ("Cart.Wheel", [0.0, 0.0, 0.0], [4.0, 0.0, 0.0]),
        ("Cart", [2.0, 0.0, 0.0], [6.0, 0.0, 0.0]),
    ] {
        fx.text(&["bs", "-f", &store, moved, "-p", "Position=4,0,0"])
            .ok();
        assert_eq!([place("Cart.Body"), place("Cart.Wheel")], [body, wheel]);
    }
}

#[test]
fn set_property_refuses_the_workspace_viewport_camera() {
    let fx = Fixture::new("viewport-camera");
    let mut document = workspace_document();
    document
        .instances
        .push(settings_instance("viewport", "Camera", "Camera", Some(0)));
    document
        .instances
        .push(settings_instance("rig", "Camera", "Camera", Some(1)));
    fx.write_store("Workspace", &document);
    let store = fx.store_arg("Workspace");
    let refused = "Camera is the Workspace viewport camera, which Studio owns; Renium does not sync it, so its properties cannot be set in the store";
    assert_eq!(
        fx.text(&[
            "bs",
            "-f",
            &store,
            "-i",
            "viewport",
            "-p",
            "FieldOfView",
            "--num",
            "80"
        ])
        .err(),
        refused
    );
    fx.text(&[
        "bs",
        "-f",
        &store,
        "-i",
        "rig",
        "-p",
        "FieldOfView",
        "--num",
        "80",
    ])
    .ok();
    assert_eq!(
        fx.json(&["bg", "-f", &store, "-i", "rig", "FieldOfView"])
            .ok(),
        json!(80.0)
    );
    document.instances[0].properties.insert(
        "CurrentCamera".into(),
        json!({"_type": "Ref", "settingsId": "viewport"}),
    );
    fx.write_store("Workspace", &document);
    assert_eq!(
        fx.text(&[
            "bs",
            "-f",
            &store,
            "-i",
            "viewport",
            "-p",
            "FieldOfView",
            "--num",
            "80"
        ])
        .err(),
        refused
    );
}

#[test]
fn set_property_refuses_an_enum_number_that_is_no_item() {
    let fx = Fixture::new("set-enum-number");
    let store = fx.store_arg("Workspace");
    let before = fs::read(fx.store("Workspace")).unwrap();
    let set = |value: &str| fx.text(&["bs", "-f", &store, "Door", "-p", "Material", "-j", value]);
    assert_eq!(
        set("99999").err(),
        "Material needs an Enum.Material item, got 99999; for example `-p Material=Plastic`"
    );
    assert_eq!(
        set(r#"{"_type":"EnumItem","value":99999}"#).err(),
        r#"Material needs an Enum.Material item, got {"_type":"EnumItem","value":99999}; for example `-p Material=Plastic`"#
    );
    let added = fx
        .text(&[
            "ba",
            "-f",
            &store,
            "-n",
            "Slab",
            "-c",
            "Part",
            "-p",
            "Material=99999",
        ])
        .err();
    assert!(
        added.contains("Material needs an Enum.Material item, got 99999"),
        "{added}"
    );
    assert_eq!(fs::read(fx.store("Workspace")).unwrap(), before);
    set("256").ok();
    assert_eq!(
        fx.both(&["bg", "-f", &store, "Door", "Material"]),
        json!({"_type": "EnumItem", "name": "Plastic"})
    );
}

#[test]
fn set_property_refuses_an_item_of_another_enum() {
    let fx = Fixture::new("set-enum-other");
    let store = fx.store_arg("Workspace");
    let before = fs::read(fx.store("Workspace")).unwrap();
    let set = |value: &str| fx.text(&["bs", "-f", &store, "Door", "-p", "Material", "-j", value]);
    for value in [
        r#"{"_type":"EnumItem","enumType":"Enum.Axis","value":0}"#,
        r#"{"_type":"EnumItem","enumType":"Axis","name":"X"}"#,
        // KeyCode.World96 has the number of Material.Plastic.
        r#"{"_type":"EnumItem","enumType":"KeyCode","value":256}"#,
    ] {
        assert_eq!(
            set(value).err(),
            format!(
                "Material needs an Enum.Material item, got {value}; for example `-p Material=Plastic`"
            )
        );
    }
    assert_eq!(fs::read(fx.store("Workspace")).unwrap(), before);
    set(r#"{"_type":"EnumItem","enumType":"Enum.Material","value":256}"#).ok();
    assert_eq!(
        fx.both(&["bg", "-f", &store, "Door", "Material"]),
        json!({"_type": "EnumItem", "name": "Plastic"})
    );
}

#[test]
fn set_property_stores_a_value_in_the_property_type_or_refuses_it() {
    let fx = Fixture::new("set-values");
    let store = fx.store_arg("Workspace");
    for (name, class) in [
        ("Sign", "StringValue"),
        ("Count", "IntValue"),
        ("Icon", "ImageButton"),
        ("Fade", "UIGradient"),
        ("Title", "TextLabel"),
        ("Corner", "UICorner"),
        ("Spark", "ParticleEmitter"),
        ("Shade", "ImageLabel"),
        ("Voice", "AudioEmitter"),
    ] {
        fx.text(&["ba", "-f", &store, "-n", name, "-c", class]).ok();
    }
    let mut document = fx.read_store("Workspace");
    document.instances.push(with_values(
        settings_instance("terrain", "Ground", "Terrain", Some(0)),
        &[(
            "SmoothGrid",
            json!({"_type": "BinaryString", "base64": "AQU="}),
        )],
        &[],
    ));
    fx.write_store("Workspace", &document);
    let set = |target: &str, args: &[&str]| {
        fx.text(&[&["bs", "-f", &store, target, "-p"], args].concat())
    };
    let stored = |name: &str, property: &str| {
        let document = fx.read_store("Workspace");
        let instance = document.instances.iter().find(|i| i.name == name).unwrap();
        instance.properties[property].clone()
    };
    set("Door", &["Transparency", "--str", "0.25"]).ok();
    assert_eq!(stored("Door", "Transparency"), json!(0.25));
    set("Sign", &["Value=5"]).ok();
    assert_eq!(stored("Sign", "Value"), json!("5"));
    set("Sign", &["Value", "--num", "0.5"]).ok();
    assert_eq!(stored("Sign", "Value"), json!("0.5"));
    set("Count", &["Value", "--num", "3"]).ok();
    assert_eq!(stored("Count", "Value"), json!(3));

    let printed = |name: &str, field: &str| {
        let document = fx.read_store("Workspace");
        let instance = document.instances.iter().find(|i| i.name == name).unwrap();
        let (field, parts) = field.split_once('.').unwrap_or((field, ""));
        let value = match field.strip_prefix('@') {
            Some(attribute) => &instance.attributes[attribute],
            None => &instance.properties[field],
        };
        let parts = parts.split_terminator('.');
        let value = parts.fold(value.clone(), |value, part| part_of(&value, part).unwrap());
        value_text(&value, Place::Line)
    };
    let assign = |target: &str, assignment: &str| set(target, &[assignment]);
    for (target, given, saved) in [
        ("Door", "Color=#ff8800", "Color=#ff8800"),
        ("Door", "BrickColor=Bright red", "Color=#c4281c"),
        ("Door", "Size=1,2,3", "Size=1,2,3"),
        ("Door", "Size*=2", "Size=2,4,6"),
        ("Door", "Size/=[2,1,3]", "Size=1,4,2"),
        ("Door", "CFrame=[1,2,3]", "CFrame=1,2,3;0,0,0"),
        ("Door", "CFrame=1,2,3;0,90,0", "CFrame=1,2,3;0,90,0"),
        ("Door", "Material=Grass", "Material=Grass"),
        ("Door", "Color=Color3.fromRGB(0, 0, 255)", "Color=#0000ff"),
        ("Door", "Color*=0.2", "Color=#000033"),
        ("Door", "Color+=#ff0000", "Color=#ff0033"),
        ("Door", "Color=#f80", "Color=#ff8800"),
        ("Door", "Color.B=1", "Color=#ff88ff"),
        ("Door", "Size=Vector3.new(2, 4, 6)", "Size=2,4,6"),
        ("Door", "size.X=3", "Size=3,4,6"),
        ("Door", "Size.X=1", "Size=1,4,6"),
        (
            "Door",
            "CFrame=CFrame.new(1, 2, 3) * CFrame.Angles(0, math.rad(90), 0)",
            "CFrame=1,2,3;0,90,0",
        ),
        ("Door", "Position.Y=9", "CFrame=1,9,3;0,90,0"),
        ("Door", "Orientation.Y=45", "CFrame=1,9,3;0,45,0"),
        ("Door", "Position.Y+=2", "CFrame=1,11,3;0,45,0"),
        ("Door", "Position-=1,2,3", "CFrame=0,9,0;0,45,0"),
        ("Door", "Orientation+=0,45,0", "CFrame=0,9,0;0,90,0"),
        ("Door", "CFrame*=CFrame.new(0, 0, 5)", "CFrame=5,9,0;0,90,0"),
        ("Door", "CFrame+=[0,1,0]", "CFrame=5,10,0;0,90,0"),
        ("Door", "Material=Enum.Material.Neon", "Material=Neon"),
        ("Door", "Tags=Spawn, Safe", r#"Tags=["Spawn","Safe"]"#),
        ("Door", "Tags+=Safe,Red", r#"Tags=["Spawn","Safe","Red"]"#),
        ("Door", "Tags-=Safe,Blue", r#"Tags=["Spawn","Red"]"#),
        ("Door", r##"Tags=#Spawn #"A,B""##, r#"Tags=["Spawn","A,B"]"#),
        (
            "Door",
            "CustomPhysicalProperties=[1,0.3,0.5]",
            "CustomPhysicalProperties=[1,.3,.5,1,1]",
        ),
        ("Icon", "Image=901", "ImageContent=rbxassetid://911"),
        ("Icon", "Image=1818", "ImageContent=rbxassetid://1818"),
        ("Icon", "SliceCenter=[8,8,24,24]", "SliceCenter=[8,8,24,24]"),
        ("Icon", "Size={.5,0},{1,-8}", "Size={.5,0},{1,-8}"),
        ("Icon", "Size=[[0.5,0],[0.5,0]]", "Size={.5,0},{.5,0}"),
        (
            "Icon",
            "Size=UDim2.fromScale(1, 0.25)",
            "Size={1,0},{.25,0}",
        ),
        ("Icon", "Size.X.Offset=-8", "Size={1,-8},{.25,0}"),
        ("Icon", "Size.X.Offset-=1", "Size={1,-9},{.25,0}"),
        ("Icon", "Size*=0.5", "Size={.5,-5},{.125,0}"),
        ("Icon", "ScaleType=Fit", "ScaleType=Fit"),
        (
            "Fade",
            "Color=[[255,0,0],[0,0,255]]",
            "Color=[#ff0000,#0000ff]",
        ),
        (
            "Fade",
            "Color=[[0,[255,0,0]],[0.25,#00ff00],[1,[0,0,255]]]",
            "Color=[[0,#ff0000],[.25,#00ff00],[1,#0000ff]]",
        ),
        ("Fade", "Transparency=[0,1]", "Transparency=[0,1]"),
        ("Fade", "Transparency=0.50", "Transparency=[.5,.5]"),
        ("Spark", "Size=[[0,1,0.5],[1,0]]", "Size=[[0,1,.5],[1,0]]"),
        ("Spark", "Size*=2", "Size=[[0,2,1],[1,0]]"),
        ("Spark", "Lifetime=[1,2]", "Lifetime=[1,2]"),
        ("Spark", "Lifetime=1.50", "Lifetime=[1.5,1.5]"),
        ("Title", "text=1.50", "Text=\"1.50\""),
        ("Title", "Text=Buy now", "Text=Buy now"),
        ("Title", r"Text=One\nTwo", r#"Text="One\nTwo""#),
        ("Title", r#"Text="C:\\new""#, r#"Text="C:\\new""#),
        ("Title", r#"Text=["a\nb"]"#, r#"Text="[\"a\\nb\"]""#),
        ("Title", "Text=UDim.new(0, 1)", r#"Text="UDim.new(0, 1)""#),
        ("Title", "Font=GothamBold", "FontFace=GothamSSm,Bold"),
        (
            "Title",
            "FontFace=fredoka one",
            "FontFace=FredokaOne,Regular",
        ),
        (
            "Title",
            "FontFace=Montserrat,Bold",
            "FontFace=Montserrat,Bold",
        ),
        (
            "Voice",
            "DistanceAttenuation=[[0,1],[80,0],[20,0.5]]",
            "DistanceAttenuation=[[0,1],[20,0.5],[80,0]]",
        ),
        ("Corner", "CornerRadius=0,12", "TopLeftRadius=0,12"),
        ("Corner", "CornerRadius=8", "TopLeftRadius=0,8"),
        ("Door", "@Mode=Hard", "@Mode=Hard"),
        ("Door", "@At=1,2,3", "@At=1,2,3"),
        ("Door", "@At=[4,5,6]", "@At=4,5,6"),
        ("Door", "@At.Y=9", "@At=4,9,6"),
        ("Door", "@At+=[1,1,1]", "@At=5,10,7"),
        ("Door", "@Count=5", "@Count=5"),
        ("Door", "@Count=6", "@Count=6"),
        ("Door", "Attributes.Count+=2", "@Count=8"),
        ("Door", r#"@Count={"String":"six"}"#, "@Count=six"),
        ("Door", "@Count=7", r#"@Count="7""#),
        ("Door", r#"@Zip="5""#, "@Zip=\"5\""),
        ("Door", "@Code=007", r#"@Code="007""#),
        ("Door", "@Phone=+49123", r#"@Phone="+49123""#),
        ("Door", "@Tint=#ff8800", "@Tint=#ff8800"),
        ("Door", "@Area={.5,0},{1,-8}", "@Area={.5,0},{1,-8}"),
        (
            "Door",
            r#"@Spot={"_type":"CFrame","position":[1,2,3],"orientation":[0,90,0]}"#,
            "@Spot=1,2,3;0,90,0",
        ),
        (
            "Door",
            r#"@Glow={"_type":"ColorSequence","keypoints":[{"time":0,"value":[255,0,0]},{"time":1,"value":[0,0,255]}]}"#,
            "@Glow=[#ff0000,#0000ff]",
        ),
        ("Door", r#"@Range={"NumberRange":[1,2]}"#, "@Range=[1,2]"),
        ("Door", "@Limits=NumberRange.new(1, 2)", "@Limits=[1,2]"),
        (
            "Ground",
            "MaterialColors.grass=#00ff00",
            "MaterialColors.Grass=#00ff00",
        ),
        (
            "Ground",
            r##"MaterialColors={"Rock":"#102030"}"##,
            "MaterialColors.Rock=#102030",
        ),
        (
            "Ground",
            "MaterialColors.Grass.R=1",
            "MaterialColors.Grass=#ffff00",
        ),
    ] {
        let prior = fs::read(fx.store("Workspace")).unwrap();
        assign(target, given).ok();
        let (field, text) = saved.split_once('=').unwrap();
        assert_eq!(printed(target, field), text, "{given}");
        let once = fs::read(fx.store("Workspace")).unwrap();
        assign(target, saved).ok();
        assert_eq!(fs::read(fx.store("Workspace")).unwrap(), once, "{saved}");
        if given.contains('\\') {
            continue;
        }
        fs::write(fx.store("Workspace"), &prior).unwrap();
        let (name, value) = given.split_once('=').unwrap();
        let text_value = json!(value);
        let value = match name.starts_with('@') {
            true => serde_json::from_str(value).unwrap_or(text_value),
            false => text_value,
        };
        let path = match target {
            "Door" => "Workspace.Lobby.Door".to_string(),
            target => format!("Workspace.{target}"),
        };
        let batch = json!([{"op": "set", "path": path, "props": {name: value}}]);
        super::edits::run_batch(&fx, &batch.to_string()).unwrap();
        assert_eq!(printed(target, field), text, "{batch}");
    }
    let root = fx.path("");
    let [grid, colors] =
        ["SmoothGrid", "MaterialColors"].map(|name| fx.both(&["bg", "-f", &store, "Ground", name]));
    assert_eq!(
        (grid, &colors["Rock"]),
        (
            json!({"_type": "BinaryString", "bytes": 2}),
            &json!("#102030")
        )
    );
    for (flag, query, name) in [
        ("--where", "Color=[255,136,255]", "Door"),
        ("--where", "Color=#f8f", "Door"),
        ("--where", "Size=1,4,6", "Door"),
        ("--where", "Image=rbxassetid*", "Icon"),
        ("-p", "Image=rbxassetid://1818", "Icon"),
        ("-p", "Material=Neon", "Door"),
        ("-p", "ScaleType=Stretch", "Shade"),
    ] {
        let found = fx.both(&["f", "Workspace", flag, query, "-F", "n", "-r", &root]);
        assert_eq!(found, json!([{"n": name}]), "{query}");
    }

    let before = fs::read(fx.store("Workspace")).unwrap();
    for (target, given) in [
        ("Door", "Size=1,2"),
        ("Door", "Color=red"),
        ("Door", "Material=Gras"),
        ("Icon", "SliceCenter=[8]"),
        ("Icon", "Image=[1]"),
        ("Icon", "Size=[0.5,0]"),
        ("Fade", "Color=[1]"),
        ("Fade", "Transparency=clear"),
        ("Corner", "CornerRadius=round"),
        ("Voice", "DistanceAttenuation=80"),
        ("Voice", "AngleAttenuation=[[0,2]]"),
        ("Door", "@New={\"_type\":"),
        ("Door", "@New={\"a\":1}"),
        ("Door", "@New=[1,2,3]"),
        ("Door", "@At=near"),
        ("Door", "@At.Y=high"),
        ("Door", "Position.Y=high"),
        ("Icon", "Size.X.Scale=wide"),
        ("Door", "Size=1,0,3000"),
        ("Door", "Size.Y*=-1"),
        ("Door", "Position+=high"),
        ("Door", "Position.Y+=high"),
        ("Ground", "MaterialColors=red"),
        ("Ground", "MaterialColors.Grass=shiny"),
    ] {
        let refusal = assign(target, given).err();
        assert_eq!(fs::read(fx.store("Workspace")).unwrap(), before, "{given}");
        let example = refusal.split('`').nth(1).unwrap();
        let example = example.strip_prefix("-p ").unwrap();
        assign(target, example.trim_matches('\'')).ok();
        fs::write(fx.store("Workspace"), &before).unwrap();
    }
    assert_eq!(
        assign("Icon", "Image=903").err(),
        "Image takes an asset of type Image, and 903 is of type Model (\"Trees\"); `rbx as \"TEXT\" --type Decal` finds pictures"
    );
    let audit = fx.text(&[
        "iu",
        "--audit",
        "--project",
        &fx.path("renium.project.jsonc"),
    ]);
    assert_eq!(audit.ok()["references"], json!([]));
    let several = set("Door", &["Size=big", "-p", "Material=Gras"]).err();
    assert!(
        several.contains("Size needs") && several.contains("Material needs"),
        "{several}"
    );
    for (target, args, refusal) in [
        (
            "Title",
            &["TextColour3=#fff"][..],
            "Property \"TextColour3\" does not exist on TextLabel, nearest: TextColor3",
        ),
        (
            "Title",
            &["FontFace=Comic Neue,Bold"],
            "nearest: ComicNeueAngular",
        ),
        ("Door", &["Size.Q=1"], "Size is 1,4,6 and has no part Q"),
        ("Door", &["Attributes={}"], "as in `-p @Price=5`"),
        (
            "Title",
            &["Text+=5"],
            "Text has no number for += to change; set it whole with `-p 'Text=VALUE'`",
        ),
        ("Door", &["@Nope+=5"], "Nope has no value here yet"),
        ("Ground", &["SmoothGrid=text"], "SmoothGrid is binary data"),
        (
            "Door",
            &["Color=Color3.new(255, 0, 0)"],
            "from 0 to 1, got 255; write Color3.fromRGB(255, 0, 0)",
        ),
        (
            "Door",
            &["Size=Vector3.new(width, 2, 3)"],
            "width has no value here",
        ),
        ("Door", &["Material=Enum.Axis.X"], "an Enum.Material item"),
        (
            "Door",
            &["Anchored", "--str", "yes"],
            "Anchored needs true or false, got \"yes\"; for example `-p Anchored=true`",
        ),
        (
            "Door",
            &["Transparency", "--str", "half"],
            "Transparency needs a number, got \"half\"; for example `-p Transparency=0.5`",
        ),
        (
            "Door",
            &["Position", "--str", "inf,0,0"],
            "Position needs a Vector3, got \"inf,0,0\"; for example `-p 'Position=[1,2,3]'`",
        ),
        (
            "Door",
            &["CFrame", "--str", "nan,0,0"],
            "got \"nan,0,0\"; for example `-p 'CFrame=[[1,2,3],[0,90,0]]'`",
        ),
        (
            "Door",
            &["Size", "--str", "nan,1,1"],
            "Size needs a Vector3, got \"nan,1,1\"; for example `-p 'Size=[1,2,3]'`",
        ),
        (
            "Door",
            &["Name", "--str", ""],
            "Instance name cannot be empty",
        ),
        (
            "Count",
            &["Value", "--num", "2.5"],
            "Value needs a whole number, got 2.5; for example `-p Value=5`",
        ),
        (
            "Sign",
            &["Value", "--bool", "true"],
            "Value needs a string, got true; for example `-p 'Value=\"text\"'`",
        ),
    ] {
        let refused = set(target, args).err();
        assert!(refused.contains(refusal), "{refused}");
    }
    assert_eq!(fs::read(fx.store("Workspace")).unwrap(), before);

    let place = fx.path("typed.rbxl");
    fx.text(&["bep", "-r", &fx.path(""), "-o", &place]).ok();
    let project = fx.path("renium.project.jsonc");
    assert_eq!(
        fx.text(&["cmp", &place, "--full", "--all", "--project", &project])
            .ok()["differences"],
        json!([])
    );
}

#[test]
fn an_edit_of_the_explorer_follows_the_filters_of_the_project() {
    let fx = Fixture::new("property-batch-filters");
    let project = json!({ "schemaVersion": 1, "filters": [
        { "action": "ignore", "property": "Transparency" },
        { "action": "ignore", "attribute": "Secret" },
        { "action": "ignore", "name": "Target" },
    ] });
    fs::write(fx.root.join("renium.project.jsonc"), project.to_string()).unwrap();
    let entry = |id: &str, path: &[&str], scope: &str, property: &str, value: Value| {
        json!({
            "service": "Workspace", "settingsId": id, "pathSegments": path,
            "scope": scope, "property": property, "value": value,
        })
    };
    let door = &["Workspace", "Lobby", "Door"][..];
    let edits = json!([
        entry("door", door, "property", "Transparency", json!(0.9)),
        entry("door", door, "property", "Anchored", json!(false)),
        entry("door", door, "attribute", "Secret", json!(1)),
        entry("door", door, "attribute", "Owner", json!("Bob")),
        entry(
            "target",
            &["Workspace", "Target"],
            "attribute",
            "Owner",
            json!("Bob")
        ),
    ]);
    let batch = fx.path("panel-edit.json");
    fs::write(&batch, edits.to_string()).unwrap();
    let root = fx.path("");
    let words = ["bytecode-apply-property-batch", "--project-root", &root];
    let told = fx.text(&[&words[..], &["--input", &batch]].concat()).ok();
    assert_eq!(
        (&told["applied"], &told["filtered"]),
        (&json!(2), &json!(3))
    );
    let stored = fx.read_store("Workspace").instances;
    let (door, target) = (&stored[2], &stored[6]);
    assert_eq!(door.properties["Transparency"], json!(0.5));
    assert_eq!(door.properties["Anchored"], json!(false));
    assert_eq!(door.attributes["Owner"], json!("Bob"));
    assert!(!door.attributes.contains_key("Secret"));
    assert!(target.attributes.is_empty());
}

#[test]
fn a_child_the_session_lacks_is_found_in_the_project() {
    let fx = Fixture::new("saved-child");
    let told = |error: &str| {
        crate::bytecode::saved_children_line_in(&fx.root, std::path::Path::new("src"), error)
    };
    let lacks = |name: &str, path: &str| {
        told(&format!(
            "a:1: {name} is not a valid member of Folder \"{path}\""
        ))
    };
    let found = lacks("Door", "Workspace.Lobby").unwrap();
    assert!(
        found.starts_with("the project has Door in Workspace.Lobby"),
        "{found}"
    );
    for (name, path) in [
        ("Window", "Workspace.Lobby"),
        ("Door", "Workspace.Hall"),
        ("Door", "Players.Ann"),
    ] {
        assert_eq!(lacks(name, path), None, "{name} in {path}");
    }
    assert_eq!(told("a:1: attempt to index nil"), None);
}

#[test]
fn property_batches_store_values_in_the_form_of_the_property() {
    let fx = Fixture::new("property-batch-values");
    let root = fx.path("");
    let batch = fx.path("panel-edit.json");
    let panel_edit = |entries: Value| {
        fs::write(&batch, entries.to_string()).unwrap();
        fx.text(&[
            "bytecode-apply-property-batch",
            "--project-root",
            &root,
            "--input",
            &batch,
            "--direction",
            "files-to-studio",
        ])
    };
    let door = |property: &str, value: Value| {
        json!({
            "service": "Workspace",
            "settingsId": "door",
            "className": "Part",
            "pathSegments": ["Workspace", "Lobby", "Door"],
            "pathOrdinals": [1, 1, 1],
            "scope": "property",
            "property": property,
            "value": value,
        })
    };
    let before = fs::read(fx.store("Workspace")).unwrap();
    assert_eq!(
        panel_edit(json!([
            door("Anchored", json!(false)),
            door("Transparency", json!("half")),
        ]))
        .err(),
        "Transparency needs a number, got \"half\"; for example `-p Transparency=0.5`"
    );
    assert_eq!(
        panel_edit(json!([door("Material", json!("NoSuchMaterial"))])).err(),
        "Material needs an Enum.Material item, got \"NoSuchMaterial\"; for example `-p Material=Plastic`"
    );
    assert_eq!(fs::read(fx.store("Workspace")).unwrap(), before);

    assert_eq!(
        panel_edit(json!([
            door("Transparency", json!("0.25")),
            door("Material", json!("Neon")),
            door("Size", json!({"x": 1, "y": 2, "z": 3})),
            door("anchored", json!(false)),
        ]))
        .ok()["applied"],
        json!(4)
    );
    let stored = fx.read_store("Workspace").instances[2].properties.clone();
    assert_eq!(stored["Transparency"], json!(0.25));
    assert_eq!(
        stored["Material"],
        json!({"_type": "EnumItem", "name": "Neon"})
    );
    assert_eq!(
        stored["Size"],
        json!({"_type": "Vector3", "x": 1.0, "y": 2.0, "z": 3.0})
    );
    assert_eq!(stored["Anchored"], json!(false));
    assert!(!stored.contains_key("anchored"));
    fx.text(&["bep", "-r", &root, "-o", &fx.path("panel.rbxl")])
        .ok();
}

#[test]
fn a_name_in_another_case_sets_what_the_store_holds() {
    let fx = Fixture::new("other-case");
    let store = fx.store_arg("Workspace");
    let add = ["ba", "-f", &store, "-n", "Gate", "-c", "Part"];
    let values = ["-p", "Transparency=0.5", "-a", "Coins=1"];
    fx.text(&[&add[..], &values].concat()).ok();
    for (given, value, stored, asked) in [
        ("transparency", "0.25", "Transparency", Some("transparency")),
        ("Transparency", "0.25", "Transparency", None),
        ("coins", "5", "Coins", None),
        ("Coins", "5", "Coins", None),
    ] {
        let told = fx.text(&["bs", "-f", &store, "Gate", "-p", given, "--num", value]);
        let told = told.ok();
        assert_eq!(told["property"], stored, "{told}");
        assert_eq!(told["requestedProperty"].as_str(), asked, "{told}");
    }
    let mut instances = fx.read_store("Workspace").instances.into_iter();
    let gate = instances.find(|it| it.name == "Gate").unwrap();
    assert_eq!(gate.properties["Transparency"], json!(0.25));
    assert!(!gate.properties.contains_key("transparency"));
    assert_eq!(Value::Object(gate.attributes), json!({ "Coins": 5.0 }));
}

#[test]
fn set_property_edits_the_service_root_and_references() {
    let fx = Fixture::new("set-refs");
    let store = fx.store_arg("Workspace");
    assert_eq!(
        fx.text(&["bs", "-f", &store, "-p", "Gravity", "--num", "100"])
            .ok(),
        set_result("Gravity")
    );
    assert_eq!(
        fx.both(&["bg", "-f", &store, "-p", "Gravity"]),
        json!(100.0)
    );
    fx.text(&["bs", "-f", &store, ".", "-p", "Gravity=90"]).ok();
    assert_eq!(fx.both(&["bg", "-f", &store, ".", "Gravity"]), json!(90));
    fx.text(&["br", "-f", &store, "."]).err();
    let mut lighting = settings_instance("lt", "Lighting", "Lighting", None);
    let style = json!({"_type": "EnumItem", "name": "Soft"});
    lighting.properties.insert("LightingStyle".into(), style);
    fx.write_store("Lighting", &settings_document(vec![lighting]));
    let lighting = fx.store_arg("Lighting");
    let refused = fx.text(&["bs", "-f", &lighting, "-p", "Technology=Voxel"]);
    let refused = refused.err();
    assert!(
        refused.contains("`rbx bs Lighting LightingStyle=Realistic`"),
        "{refused}"
    );
    let has_time = || {
        let lighting = &fx.read_store("Lighting").instances[0];
        lighting.properties.contains_key("TimeOfDay")
    };
    let clock = |value: &[&str]| {
        fx.text(&[&["bs", "-f", &lighting, "-p", "ClockTime"], value].concat())
            .ok()
    };
    clock(&["--num", "18"]);
    assert!(has_time());
    clock(&["--null"]);
    assert!(!has_time());
    let set_value =
        |value: &str| fx.text(&["bs", "-f", &store, "Target", "-p", "Value", "-j", value]);
    assert_eq!(
        set_value(r#"{"_type":"Ref","settingsId":"lobby"}"#).ok(),
        set_result("Value")
    );
    assert_eq!(
        fx.both(&["bg", "-f", &store, "Target", "Value"]),
        json!({"_type": "Ref", "pathOrdinals": [1, 1], "pathSegments": ["Workspace", "Lobby"], "settingsId": "lobby"})
    );
    assert_eq!(
        set_value(r#"{"_type":"Ref","settingsId":"config"}"#).ok(),
        set_result("Value")
    );
    assert_eq!(
        fx.both(&["bg", "-f", &store, "Target", "Value"]),
        json!({"_type": "Ref", "pathOrdinals": [1, 1, 1], "pathSegments": ["ReplicatedStorage", "Shared", "Config"], "settingsId": "config"})
    );
    assert_eq!(
        set_value(r#"{"_type":"Ref","settingsId":"nope"}"#).err(),
        "Reference target was not found: nope"
    );
    // A target of the same service goes with or without the service, or by a
    // name one instance has.
    for (path, segments, ordinals) in [
        (
            r#""Lobby.Border[2]""#,
            json!(["Workspace", "Lobby", "Border"]),
            json!([1, 1, 2]),
        ),
        (
            r#""game.Workspace.Lobby""#,
            json!(["Workspace", "Lobby"]),
            json!([1, 1]),
        ),
        (
            r#""Door""#,
            json!(["Workspace", "Lobby", "Door"]),
            json!([1, 1, 1]),
        ),
    ] {
        assert_eq!(set_value(path).ok(), set_result("Value"));
        let stored = fx.both(&["bg", "-f", &store, "Target", "Value"]);
        assert_eq!(
            (&stored["pathSegments"], &stored["pathOrdinals"]),
            (&segments, &ordinals)
        );
    }
    for missing in ["Nowhere.Nope", "Lobby.Border[3]", "hello"] {
        assert_eq!(
            set_value(&format!("{missing:?}")).err(),
            format!(
                "Reference target was not found: {missing} is not in the Workspace store; add it first or in the same `rbx ba --batch` (`rbx f Workspace NAME` finds a path, `rbx pl` refreshes the store from Studio)"
            )
        );
    }
    assert_eq!(
        set_value("12").err(),
        "Value needs the path of an instance, or null for none, got 12; for example `-p 'Value=\"Workspace.Lobby.Pad\"'`"
    );
    fx.write_store(
        "StarterGui",
        &settings_document(vec![
            settings_instance("sg", "StarterGui", "StarterGui", None),
            settings_instance("config", "Config", "Folder", Some(0)),
        ]),
    );
    let ambiguous = set_value(r#"{"_type":"Ref","settingsId":"config"}"#).err();
    assert!(
        ambiguous.contains(
            "Reference target is ambiguous: config exists in ReplicatedStorage, StarterGui"
        ),
        "{ambiguous}"
    );
    assert_eq!(
        fx.text(&["bs", "-f", &store, "Target", "-p", "Value", "--null"])
            .ok(),
        set_result("Value")
    );
    assert_eq!(
        fx.both(&["bg", "-f", &store, "Target", "Value"]),
        Value::Null
    );
}

fn shop_document() -> SettingsBytecode {
    let udim2 = |scale: f64, offset: f64| json!({"_type": "UDim2", "xScale": scale, "xOffset": offset, "yScale": scale, "yOffset": offset});
    let radius = json!({"_type": "UDim", "scale": 0.0, "offset": 12.0});
    settings_document(vec![
        settings_instance("sg", "StarterGui", "StarterGui", None),
        with_values(
            settings_instance("shop", "Shop", "ScreenGui", Some(0)),
            &[("DisplayOrder", json!(0)), ("ResetOnSpawn", json!(false))],
            &[],
        ),
        with_values(
            settings_instance("window", "Window", "Frame", Some(1)),
            &[
                ("Size", udim2(0.0, 480.0)),
                ("Position", udim2(0.5, 0.0)),
                ("BackgroundTransparency", json!(0.0)),
                ("Visible", json!(true)),
            ],
            &[],
        ),
        with_values(
            settings_instance("corner", "Corner", "UICorner", Some(2)),
            &[
                ("TopLeftRadius", radius.clone()),
                ("TopRightRadius", radius.clone()),
                ("BottomLeftRadius", radius.clone()),
                ("BottomRightRadius", radius),
            ],
            &[],
        ),
        with_values(
            settings_instance("title", "Title", "TextLabel", Some(2)),
            &[
                ("Text", json!("Buy pets")),
                ("TextSize", json!(20.0)),
                (
                    "TextXAlignment",
                    json!({"_type": "EnumItem", "enumType": "TextXAlignment", "name": "Left"}),
                ),
            ],
            &[],
        ),
        settings_instance("preview", "Preview", "ViewportFrame", Some(2)),
        settings_instance("pet", "Pet", "Model", Some(5)),
        script("handler", "Handler", "LocalScript", 1),
    ])
}

#[test]
fn ui_reads_a_saved_ui_with_its_layout_and_text_and_without_defaults() {
    let fx = Fixture::new("ui-saved");
    let root = fx.path("");
    fx.write_store("StarterGui", &shop_document());
    fx.write_source("StarterGui", 7, "print(1)\n");
    let listed = |args: &[&str]| {
        let mut command = vec!["ui"];
        command.extend(args);
        command.extend(["-r", root.as_str()]);
        fx.text(&command)
            .ok()
            .as_array()
            .unwrap()
            .iter()
            .map(|node| {
                let values = node["props"]
                    .as_object()
                    .map_or_else(String::new, |values| {
                        values.keys().cloned().collect::<Vec<_>>().join(",")
                    });
                format!("{} {values}", node["n"].as_str().unwrap())
            })
            .collect::<Vec<_>>()
    };
    for target in [
        &["Shop"][..],
        &["StarterGui.Shop"][..],
        &["StarterGui", "Shop"][..],
    ] {
        assert_eq!(
            listed(target),
            [
                "Shop ResetOnSpawn",
                "Window Position,Size",
                "Corner BottomLeftRadius,BottomRightRadius,TopLeftRadius,TopRightRadius",
                "Title Text,TextSize,TextXAlignment",
                "Preview ",
                "Handler ",
            ],
            "{target:?}"
        );
    }
    assert_eq!(listed(&["Shop.Window.Preview"]), ["Preview ", "Pet "]);
    assert_eq!(
        listed(&["Workspace.Lobby", "--depth", "1"]).len(),
        5,
        "a target in another service"
    );
    let nearest = [
        "StarterGui ",
        "Shop ResetOnSpawn",
        "Window Position,Size",
        "Handler ",
    ];
    assert_eq!(listed(&["StarterGui", "-l", "4"]), nearest);
    assert_eq!(listed(&["StarterGui", "--depth", "2"]), nearest);
    let missing = fx.text(&["ui", "Nope", "-r", &root]).err();
    assert!(missing.contains("with -p 1"), "{missing}");

    let database = rbx_reflection_database::get().unwrap();
    for class in database.classes.values() {
        let bases = database.superclasses_iter(class);
        let shown = bases
            .into_iter()
            .any(|base| matches!(base.name, "GuiBase2d" | "UIBase"))
            && class.name != "UIDragDetector";
        for property in class.properties.values().filter(|_| shown) {
            use rbx_dom_weak::types::VariantType as Type;
            let drawn = matches!(
                &property.data_type,
                rbx_reflection::DataType::Value(
                    Type::Color3
                        | Type::ColorSequence
                        | Type::Content
                        | Type::Font
                        | Type::NumberSequence
                        | Type::Rect
                        | Type::UDim
                        | Type::UDim2
                        | Type::Vector2
                )
            );
            let saved = matches!(
                &property.kind,
                rbx_reflection::PropertyKind::Canonical {
                    serialization: rbx_reflection::PropertySerialization::Serializes
                }
            );
            if drawn && saved && property.name != "CanvasPosition" {
                let name = property.name;
                assert!(UI_PROPERTIES.contains(&name), "{}.{name}", class.name);
            }
        }
    }
}

#[test]
fn inspect_with_a_depth_keeps_the_requested_fields() {
    let fx = Fixture::new("inspect-depth");
    let root = fx.path("");
    let below = fx
        .text(&[
            "in",
            "Workspace",
            "Lobby",
            "-F",
            "props",
            "--depth",
            "1",
            "-r",
            &root,
        ])
        .ok();
    let door = below
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["n"] == "Door")
        .unwrap();
    assert_eq!(door["props"], door_props(), "{below}");
}

#[test]
fn set_property_takes_a_place_back_to_its_default() {
    let fx = Fixture::new("set-place-null");
    let store = fx.store_arg("Workspace");
    let set = |args: &[&str]| {
        fx.text(&[&["bs", "-f", &store, "Lobby.Door", "-p"], args].concat())
            .ok()
    };
    let get = |property: &str| fx.both(&["bg", "-f", &store, "Door", property]);
    set(&["Position", "-j", "[1,2,3]"]);
    set(&["Orientation", "-j", "[0,90,0]"]);
    set(&["Position", "--null"]);
    assert_eq!(
        get("Position"),
        json!({"_type": "Vector3", "x": 0.0, "y": 0.0, "z": 0.0})
    );
    assert_eq!(
        get("Orientation"),
        json!({"_type": "Vector3", "x": 0.0, "y": 90.0, "z": 0.0})
    );
}

#[test]
fn commands_without_studio_leave_its_sound_alone() {
    for (line, resumes) in [
        (&["rbx", "ck"][..], false),
        (&["rbx", "report"], false),
        (&["rbx", "some-plugin"], false),
        (&["rbx", "status"], true),
    ] {
        let command = Cli::try_parse_from(line).unwrap().command;
        assert_eq!(
            crate::resumes_global_studio_controls(&command),
            resumes,
            "{line:?}"
        );
    }
}
