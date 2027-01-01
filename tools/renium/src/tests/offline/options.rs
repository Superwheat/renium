//! Each option of the commands that read and write a project's files does what
//! its help says.

use super::*;

const SECOND_BORDER: &[&[&str]] = &[
    &["--settings-id", "border2"],
    &["--index", "4"],
    &["--path", "Lobby.Border[2]"],
    &[
        "--path",
        "[\"Workspace\",\"Lobby\",\"Border\"]",
        "--ords",
        "[1,1,2]",
    ],
];

#[test]
fn an_instance_is_selected_by_id_index_path_name_or_class() {
    let fx = Fixture::new("selected");
    let root = fx.path("");
    let run = |parts: &[&[&str]]| fx.text(&[&parts.concat()[..], &["-r", &root]].concat());
    for by in SECOND_BORDER {
        let read = run(&[&["in", "Workspace"], by, &["-F", "id"]]).ok();
        assert_eq!(read, json!({"id": "border2"}), "in {by:?}");
        let shown = run(&[&["tr", "Workspace"], by, &["-F", "id"]]).ok();
        assert!(shown.to_string().contains("border2"), "tr {by:?}: {shown}");
    }
    for (by, id) in [
        (&["--name", "Door"][..], "door"),
        (&["--class-name", "Script"], "spawner"),
        (&["--service", "Workspace", "--name", "Door"], "door"),
    ] {
        let service = if by[0] == "--service" {
            &[][..]
        } else {
            &["Workspace"]
        };
        let read = run(&[&["in"], service, by, &["-F", "id"]]).ok();
        assert_eq!(read, json!({ "id": id }), "in {by:?}");
        let shown = run(&[&["tr"], service, by, &["-F", "id"]]).ok();
        assert!(shown.to_string().contains(id), "tr {by:?}: {shown}");
    }
    // The commands on a store file take the same.
    let store = fx.store_arg("Workspace");
    let on_store = |parts: &[&[&str]]| fx.text(&parts.concat());
    for by in SECOND_BORDER {
        let read = [
            &["bg", "--settings-file", &store],
            *by,
            &["-p", "Transparency"],
        ];
        assert_eq!(on_store(&read).ok(), json!(0.75), "bg {by:?}");
    }
    let read = [
        &["bg", "--settings-file", &store][..],
        &["--name", "Door", "-p", "Anchored"],
    ];
    assert_eq!(on_store(&read).ok(), json!(true));
    let read = [
        &["bg", "--settings-file", &store][..],
        &["--class-name", "ObjectValue", "-p", "Name"],
    ];
    assert_eq!(on_store(&read).ok(), json!("Target"));
    let partial = [
        &["bg", "--settings-file", &store, "--name", "Door"],
        &["--partial", "-p", "Anchored,Nope"][..],
    ];
    let partial = on_store(&partial).ok();
    assert_eq!(
        partial,
        json!({"missing": ["Nope"], "values": {"Anchored": true}})
    );
    for (at, by) in SECOND_BORDER.iter().enumerate() {
        let value = format!("Transparency=0.{}", at + 1);
        on_store(&[&["bs", "--settings-file", &store], by, &["-p", &value]]).ok();
        let read = [
            &["bg", "--settings-file", &store],
            *by,
            &["-p", "Transparency"],
        ];
        assert_eq!(
            on_store(&read).ok(),
            json!((at + 1) as f64 / 10.0),
            "bs {by:?}"
        );
    }
    on_store(&[&[
        "bs",
        "--settings-file",
        &store,
        "--name",
        "Door",
        "-p",
        "Transparency=0.9",
    ]])
    .ok();
    on_store(&[&[
        "bs",
        "--settings-file",
        &store,
        "--class-name",
        "ObjectValue",
        "-p",
        "@Seen=true",
    ]])
    .ok();
    let document = fx.read_store("Workspace");
    assert_eq!(document.instances[2].properties["Transparency"], json!(0.9));
    assert_eq!(document.instances[6].attributes["Seen"], json!(true));
}

#[test]
fn a_part_of_a_store_leaves_it_by_each_way_to_select_it() {
    for (at, by) in SECOND_BORDER.iter().enumerate() {
        let fx = Fixture::new("selected-out");
        let store = fx.store_arg("Workspace");
        let model = fx.path("border.rbxmx");
        fx.text(&[&["bem", "--settings-file", &store, "-o", &model], *by].concat())
            .ok();
        let text = fs::read_to_string(&model).unwrap();
        assert!(
            text.contains(">0.75<") && !text.contains(">0.25<"),
            "bem {by:?}: {text}"
        );
        fx.text(&[&["br", "--settings-file", &store], *by].concat())
            .ok();
        let left = fx.read_store("Workspace");
        let borders = (left.instances.iter()).filter(|one| one.name == "Border");
        let borders = borders
            .map(|one| one.settings_id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(borders, ["border1"], "br {at} {by:?}");
    }
    let fx = Fixture::new("selected-class");
    let store = fx.store_arg("Workspace");
    let model = fx.path("target.rbxm");
    let by = ["--service", "Workspace", "--class-name", "ObjectValue"];
    fx.text(&[&["bem", "--settings-file", &store, "-o", &model], &by[..]].concat())
        .ok();
    assert!(fx.text(&["v", &model]).stdout.contains("Target"));
    fx.text(&[
        "br",
        "--settings-file",
        &store,
        "--class-name",
        "ObjectValue",
    ])
    .ok();
    let query = ["--where", "is:Part Transparency>0.4"];
    fx.text(&[&["br", "--settings-file", &store, "Lobby"], &query[..]].concat())
        .ok();
    assert_eq!(
        fx.names("Workspace"),
        [
            "Workspace",
            "Lobby",
            "Border",
            "Spawner",
            "Café ☕",
            "Helper"
        ]
    );
}

#[test]
fn a_new_instance_goes_under_the_parent_that_is_named() {
    let fx = Fixture::new("parents");
    let store = fx.store_arg("Workspace");
    for (name, parent) in [
        ("ByIndex", &["--parent-index", "1"][..]),
        ("ById", &["--parent", "lobby"]),
        ("ByName", &["--parent-name", "Lobby"]),
        (
            "ByClass",
            &["--parent-class-name", "Folder", "--parent-name", "Lobby"],
        ),
        ("AtRoot", &["--no-parent"]),
    ] {
        let line = [
            &["ba", "--settings-file", &store, "-n", name, "-c", "Part"],
            parent,
        ]
        .concat();
        fx.text(&line).ok();
        let document = fx.read_store("Workspace");
        let new = document
            .instances
            .iter()
            .find(|one| one.name == name)
            .unwrap();
        let expected = if name == "AtRoot" { 0 } else { 1 };
        assert_eq!(new.parent_index, Some(expected), "{parent:?}");
    }
    fx.text(&[
        "ba",
        "--settings-file",
        &store,
        "Lobby",
        "-n",
        "Lamp",
        "-c",
        "PointLight",
        "--settings-id",
        "lamp",
        "-p",
        "Brightness=3",
        "--attribute",
        "Kind=\"wall\"",
    ])
    .ok();
    let document = fx.read_store("Workspace");
    let lamp = document
        .instances
        .iter()
        .find(|one| one.settings_id == "lamp")
        .unwrap();
    assert_eq!(lamp.properties["Brightness"].as_f64(), Some(3.0));
    assert_eq!(lamp.attributes["Kind"], json!("wall"));
    fx.text(&["bs", "-f", &store, "Lamp", "-p", "@Kind=nil"])
        .ok();
    let document = fx.read_store("Workspace");
    let lamp = document
        .instances
        .iter()
        .find(|one| one.settings_id == "lamp")
        .unwrap();
    assert!(!lamp.attributes.contains_key("Kind"));
}

#[test]
fn a_source_is_set_from_a_text_a_json_value_or_a_file() {
    let fx = Fixture::new("sources");
    let store = fx.store_arg("Workspace");
    let text = fx.path("new.luau");
    fs::write(&text, "print('from a file')\n").unwrap();
    let file = fx.source_path("Workspace", 5);
    for (by, value, expected) in [
        (
            &["--settings-id", "spawner"][..],
            &["--str", "print(1)"][..],
            "print(1)",
        ),
        (
            &["--index", "5"],
            &["--value-json", "\"print(2)\\n\""],
            "print(2)\n",
        ),
        (
            &["--name", "Spawner"],
            &["--source-file", &text],
            "print('from a file')\n",
        ),
        (
            &["--class-name", "Script"],
            &["--str", "print(4)"],
            "print(4)",
        ),
        (
            &["--path", "Workspace.Spawner", "--ords", "[1,1]"],
            &["--str", "print(5)"],
            "print(5)",
        ),
        (
            &["--service", "Workspace", "--name", "Spawner"],
            &["--str", "print(6)"],
            "print(6)",
        ),
    ] {
        fx.text(&[&["bss", "--settings-file", &store], by, value].concat())
            .ok();
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            expected,
            "{by:?} {value:?}"
        );
    }
}

#[test]
fn a_batch_of_reads_answers_in_the_fields_and_the_project_it_is_given() {
    let fx = Fixture::new("read-batch");
    let root = fx.path("");
    let ops = "[{\"type\":\"search\",\"query\":\"Door\"}]";
    let answer = fx.text(&[
        "bb",
        "Workspace",
        "-j",
        ops,
        "--fields",
        "id,n",
        "--project-root",
        &root,
    ]);
    let answer = answer.ok().to_string();
    assert!(answer.contains(r#"{"id":"door","n":"Door"}"#), "{answer}");
}

#[test]
fn a_find_asks_all_stores_one_folder_of_scripts_and_each_level_of_detail() {
    let fx = Fixture::new("find-more");
    let root = fx.path("");
    let run = |args: &[&str]| fx.both(&[args, &["-r", &root]].concat());
    assert_eq!(
        run(&["f", "--tag", "Interactive", "-F", "id"]),
        json!([{"id": "door"}])
    );
    assert_eq!(
        run(&[
            "f",
            "--path",
            "[\"Workspace\",\"Lobby\"]",
            "--ords",
            "[1,1]",
            "-n",
            "Helper",
            "-F",
            "id"
        ]),
        json!([{"id": "helper"}])
    );
    let sizes = ["compact", "summary", "detail", "full"].map(|level| {
        let size = |args: &[&str]| {
            let line = [args, &["--output", level, "-r", &root]].concat();
            fx.json(&line).ok().to_string().len()
        };
        let found = size(&["f", "Workspace", "-n", "Door"]);
        let shown = size(&["in", "Workspace", "Door"]);
        let tree = size(&["tr", "Workspace"]);
        (found, shown, tree)
    });
    assert!(
        sizes[0].0 <= sizes[1].0 && sizes[1].0 < sizes[3].0,
        "{sizes:?}"
    );
    assert!(
        sizes[0].1 <= sizes[1].1 && sizes[1].1 < sizes[3].1,
        "{sizes:?}"
    );
    assert!(
        sizes[0].2 <= sizes[1].2 && sizes[1].2 < sizes[3].2,
        "{sizes:?}"
    );
}
