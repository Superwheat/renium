use super::*;
use crate::bytecode::add_batch::{ChangedStore, StudioPrep};
use crate::bytecode::edit::StudioChunk;
use crate::bytecode::value_text::{Place, value_text};
use crate::project::package_links::LinkCFrame;

const STORE: &str = "<root>/instances/Workspace.renium";

#[test]
fn add_instance_creates_scripts_adopts_files_and_refuses_conflicts() {
    let fx = Fixture::new("add-scripts");
    let store = fx.store_arg("Workspace");
    let fresh = fx
        .text(&[
            "ba",
            "-f",
            &store,
            "-n",
            "Fresh",
            "-c",
            "ModuleScript",
            "-p",
            "Source=\"return 7\"",
        ])
        .ok();
    assert_eq!(
        fresh["changedPaths"],
        json!([STORE, "<root>/src/Workspace/Fresh.luau"])
    );
    assert_eq!(
        fresh["sourceWrites"],
        json!(["<root>/src/Workspace/Fresh.luau"])
    );
    assert_eq!(
        fs::read_to_string(fx.root.join("src/Workspace/Fresh.luau")).unwrap(),
        "return 7"
    );
    assert_eq!(
        fx.read_store("Workspace").instances[9].properties["Source"],
        json!(EXTERNAL_SOURCE_MARKER)
    );
    let empty = fx
        .text(&["ba", "-f", &store, "-n", "Empty", "-c", "Script"])
        .ok();
    assert_eq!(
        empty["sourceWrites"],
        json!(["<root>/src/Workspace/Empty.server.luau"])
    );
    assert_eq!(
        fs::read_to_string(fx.root.join("src/Workspace/Empty.server.luau")).unwrap(),
        ""
    );
    let local = fx
        .text(&[
            "ba",
            "-f",
            &store,
            "-I",
            "Lobby",
            "-n",
            "Client",
            "-c",
            "LocalScript",
        ])
        .ok();
    assert_eq!(
        local["sourceWrites"],
        json!(["<root>/src/Workspace/Lobby/Client.client.luau"])
    );
    // A parent that only its file gives is no missing folder.
    let kit = fx.service_dir("Workspace").join("Kit/init.luau");
    fs::create_dir_all(kit.parent().unwrap()).unwrap();
    fs::write(&kit, "return 'kit'\n").unwrap();
    for (parent, name) in [("Kit", "Pad"), ("Kit.Deep", "Knob")] {
        fx.text(&["ba", "-f", &store, "-I", parent, "-n", name, "-c", "Part"])
            .ok();
    }
    let rows = fx.read_store("Workspace").instances;
    let kits = rows.iter().filter(|row| row.name == "Kit");
    let kits = kits.map(|row| &*row.class_name).collect::<Vec<_>>();
    assert_eq!(kits, ["ModuleScript"]);
    let above = |name: &str| {
        let row = rows.iter().find(|row| row.name == name).unwrap();
        &*rows[row.parent_index.unwrap()].name
    };
    assert_eq!(["Pad", "Knob", "Deep"].map(above), ["Kit", "Deep", "Kit"]);
    let adopted_file = fx.service_dir("Workspace").join("Adopted.luau");
    fs::write(&adopted_file, "return 'adopted'\n").unwrap();
    let adopted = fx
        .text(&["ba", "-f", &store, "-n", "Adopted", "-c", "ModuleScript"])
        .ok();
    assert_eq!(
        adopted["adoptedSource"],
        json!("<root>/src/Workspace/Adopted.luau")
    );
    assert_eq!(adopted["changedPaths"], json!([STORE]));
    assert_eq!(
        fs::read_to_string(&adopted_file).unwrap(),
        "return 'adopted'\n"
    );
    let conflict_file = fx.service_dir("Workspace").join("Conflict.luau");
    fs::write(&conflict_file, "return 'old'\n").unwrap();
    let before = fs::read(fx.store("Workspace")).unwrap();
    let refused = fx
        .text(&[
            "ba",
            "-f",
            &store,
            "-n",
            "Conflict",
            "-c",
            "ModuleScript",
            "-p",
            "Source=\"return 'new'\"",
        ])
        .err();
    assert!(
        refused.contains(
            "Conflict.luau already exists with different contents; omit the Source property"
        ),
        "{refused}"
    );
    assert_eq!(fs::read(fx.store("Workspace")).unwrap(), before);
    assert_eq!(
        fs::read_to_string(&conflict_file).unwrap(),
        "return 'old'\n"
    );
    let same = fx
        .text(&[
            "ba",
            "-f",
            &store,
            "-n",
            "Conflict",
            "-c",
            "ModuleScript",
            "-p",
            "Source=\"return 'old'\\n\"",
        ])
        .ok();
    assert_eq!(
        same["adoptedSource"],
        json!("<root>/src/Workspace/Conflict.luau")
    );
    let script_with_context = fx
        .text(&[
            "ba",
            "-f",
            &store,
            "-n",
            "Runner",
            "-c",
            "Script",
            "-p",
            "RunContext=\"Client\"",
        ])
        .ok();
    assert_eq!(
        script_with_context["sourceWrites"],
        json!(["<root>/src/Workspace/Runner.run-client.luau"])
    );
    assert_eq!(
        fx.read_store("Workspace").instances
            [script_with_context["index"].as_u64().unwrap() as usize]
            .properties["RunContext"],
        json!({"_type": "EnumItem", "name": "Client"})
    );
}

#[test]
fn structure_edits_take_the_files_as_other_tools_left_them() {
    let shared = "src/ReplicatedStorage/Shared";
    let rename =
        |name: &str, to: &str| ["rn", "ReplicatedStorage", "-i", name, to].map(String::from);
    let moves = |arguments: &[&str]| {
        let mv = ["mv", "ReplicatedStorage", "-i"].iter().chain(arguments);
        mv.map(ToString::to_string).collect::<Vec<_>>()
    };
    let batch = |op: &str| vec![format!(r#"{{"ops":[{op}]}}"#)];
    let kept = ["Kit/Deep.luau", "Made.lua", "Setup.luau", "notes.txt"];
    let below = |folder: &str| kept.map(|file| format!("{folder}/{file}")).to_vec();
    let but = |without: usize, with: &str| {
        let mut files = below("ReplicatedStorage/Shared");
        files[without] = format!("ReplicatedStorage/{with}");
        files.sort();
        files
    };
    let mut twice = below("ReplicatedStorage/Shared");
    twice.insert(2, "ReplicatedStorage/Shared/Made_2.luau".to_string());
    for (edit, files) in [
        (
            rename("Shared", "Common").to_vec(),
            below("ReplicatedStorage/Common"),
        ),
        (
            moves(&["Shared", "--to-service", "ServerScriptService"]),
            below("ServerScriptService/Shared"),
        ),
        (
            moves(&["Shared.Made", "--parent-settings-id", "Shared.Kit"]),
            but(1, "Shared/Kit/Made.lua"),
        ),
        (
            moves(&["Shared.Kit.Deep", "--parent-settings-id", "Shared"]),
            but(0, "Shared/Deep.luau"),
        ),
        (
            rename("Shared.Setup", "Config").to_vec(),
            but(2, "Shared/Config.luau"),
        ),
        (
            rename("Shared.Config", "Other").to_vec(),
            below("ReplicatedStorage/Shared"),
        ),
        (
            batch(r#"{"op":"rename","path":"ReplicatedStorage.Shared","name":"Common"}"#),
            below("ReplicatedStorage/Common"),
        ),
        (
            batch(
                r#"{"op":"move","path":"ReplicatedStorage.Shared.Kit.Deep","parent":"ReplicatedStorage.Shared"}"#,
            ),
            but(0, "Shared/Deep.luau"),
        ),
        (
            batch(r#"{"op":"remove","path":"ReplicatedStorage.Shared.Kit"}"#),
            below("ReplicatedStorage/Shared")[1..].to_vec(),
        ),
        (
            batch(
                r#"{"parent":"ReplicatedStorage.Shared","name":"Made","class":"ModuleScript"},
                {"parent":"ReplicatedStorage.Shared","name":"Made","class":"ModuleScript"}"#,
            ),
            twice,
        ),
    ] {
        for has_store in [true, false] {
            let fx = Fixture::new("files-of-others");
            fs::create_dir_all(fx.path(&format!("{shared}/Kit"))).unwrap();
            for file in kept {
                fs::write(fx.path(&format!("{shared}/{file}")), "return 1\n").unwrap();
            }
            // Renamed to Setup.luau by hand.
            fs::remove_file(fx.path(&format!("{shared}/Config.luau"))).unwrap();
            if !has_store {
                fs::remove_file(fx.store("ReplicatedStorage")).unwrap();
            }
            let error = match edit.as_slice() {
                [batch] => run_batch(&fx, batch).err(),
                edit => {
                    let root = fx.path("");
                    let edit = (edit.iter().map(String::as_str)).chain(["-r", &root]);
                    fx.text(&edit.collect::<Vec<_>>()).error
                }
            };
            let gone = edit.iter().any(|argument| argument == "Shared.Config");
            assert_eq!(error.is_some(), gone, "{edit:?}, {has_store}: {error:?}");
            assert_eq!(source_tree(&fx), files, "{edit:?}, {has_store}");
            let scripts = files.iter().filter(|file| !file.ends_with(".txt")).count();
            if !gone {
                let services = ["ReplicatedStorage", "ServerScriptService"].into_iter();
                let services = services.filter(|service| fx.store(service).exists());
                let stored = services.flat_map(|service| fx.read_store(service).instances);
                let stored = stored.filter(|one| one.class_name == "ModuleScript");
                assert_eq!(stored.count(), scripts, "{edit:?}, {has_store}");
            }
        }
    }
}

/// The files of ReplicatedStorage and ServerScriptService, and the folders of
/// theirs that hold none.
#[test]
fn a_script_in_a_folder_of_its_own_stays_there() {
    let fx = Fixture::new("own-folder");
    let store = fx.store_arg("Workspace");
    let dir = fx.service_dir("Workspace");
    let write = |file: &str| {
        let file = dir.join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, "return 1\n").unwrap();
    };
    write("Touch/init.luau");
    write("Tap/init.server.luau");
    let add = |name: &str, parent: &[&str]| {
        let words = ["ba", "-f", &store, "-n", name, "-c", "ModuleScript"];
        fx.text(&[&words, parent].concat()).ok()
    };
    let stands = |file: &str| dir.join(file).is_file();
    for name in ["New", "Newer"] {
        add(name, &[]);
        assert!(stands("Touch/init.luau") && !stands("Touch.luau"), "{name}");
        assert!(stands("Tap/init.server.luau") && !stands("Tap.server.luau"));
    }
    fx.text(&["bs", "-f", &store, "New", "-p", "Name=Old"]).ok();
    assert!(stands("Old.luau") && stands("Touch/init.luau") && !stands("Touch.luau"));
    // A new name gets a folder of that name.
    fx.text(&["bs", "-f", &store, "Touch", "-p", "Name=Hold"])
        .ok();
    assert!(stands("Hold/init.luau") && !stands("Hold.luau") && !dir.join("Touch").exists());
    // Its folder goes with what was in it.
    add("Part", &["-I", "Hold"]);
    assert!(stands("Hold/init.luau") && stands("Hold/Part.luau"));
    add("Inner", &["-I", "Old"]);
    assert!(stands("Old/init.luau") && !stands("Old.luau"));
    fx.text(&["br", "-f", &store, "Old.Inner"]).ok();
    assert!(stands("Old.luau") && !dir.join("Old").exists());
    // The folder of the first of two is not taken for the second's.
    add("Pair", &["-p", "Source=\"return 'one'\""]);
    add("Level", &["-I", "Pair"]);
    add("Pair", &["-p", "Source=\"return 'two'\""]);
    assert!(stands("Pair/init.luau") && stands("Pair_2.luau"));
    fx.text(&["br", "-f", &store, "Pair[1]"]).ok();
    assert!(!dir.join("Pair").exists() && !stands("Pair_2.luau"));
    let left = fs::read_to_string(dir.join("Pair.luau")).unwrap();
    assert_eq!(left, "return 'two'");
}

fn source_tree(fx: &Fixture) -> Vec<String> {
    let source = fx.root.join("src");
    let within = ["ReplicatedStorage", "ServerScriptService"]
        .into_iter()
        .flat_map(|service| walkdir::WalkDir::new(source.join(service)).min_depth(1))
        .flatten()
        .map(walkdir::DirEntry::into_path)
        .filter(|path| path.is_file() || fs::read_dir(path).unwrap().next().is_none());
    let mut files = within
        .map(|path| {
            path.strip_prefix(&source)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect::<Vec<_>>();
    files.sort();
    files
}

fn added_receipt(id: &str, path: &str) -> Value {
    json!({"id": id, "op": "add", "path": path})
}

/// `ba --batch` resolves services from the working directory, which a test
/// cannot change; the batch runs against the fixture's stores directly.
fn batch_outcome(
    fx: &Fixture,
    input: &str,
    push: bool,
) -> Result<crate::bytecode::add_batch::BatchOutcome, String> {
    use crate::bytecode::ScriptFiles;
    use crate::bytecode::add_batch::{apply_store_batch, parse_batch_ops, read_batch_input};
    let run = || {
        let ops = parse_batch_ops(&read_batch_input(Path::new(input))?)?;
        apply_store_batch(
            ops,
            &|service| Ok((fx.store(service), service.to_string())),
            ScriptFiles::TakenIn,
            &crate::bytecode::target::MappedStores::default(),
            push,
            false,
        )
    };
    run().map_err(|error| normalize_text(&format!("{error:#}"), &fx.root))
}

pub(super) fn run_batch(fx: &Fixture, input: &str) -> Result<Value, String> {
    batch_outcome(fx, input, false).map(|outcome| super::normalize(outcome.result, &fx.root))
}

#[test]
fn add_batch_creates_across_stores_with_references_and_sources() {
    let fx = Fixture::new("add-batch");
    let batch = fx.root.join("batch.json");
    fs::write(
        &batch,
        r##"{"ops":[
            {"parent":"ServerScriptService","name":"Battle","class":"Folder","ref":"battle"},
            {"parent":"#battle","name":"Abilities","class":"Folder","ref":"abilities"},
            {"parent":"#abilities","name":"CarMods","class":"ModuleScript","source":"return {}"},
            {"parent":"ReplicatedStorage.Shared","name":"Mode","class":"StringValue","props":{"Value":"ranked"},"attrs":{"Version":3}},
            {"parent":"#battle","name":"Main","class":"Script","source":"print('main')\n"},
            {"parent":"Workspace","name":"Store","class":"Folder","id":"custom:store","tags":["Shop"]},
            {"parent":"lobby","service":"Workspace","name":"Lamp","class":"PointLight","props":{"Brightness":2}}
        ]}"##,
    )
    .unwrap();
    let result = run_batch(&fx, &batch.to_string_lossy()).unwrap();
    assert_eq!(
        result["ops"],
        json!([
            {"id": "editor:1", "op": "add", "path": "ServerScriptService.Battle", "ref": "battle"},
            {"id": "editor:2", "op": "add", "path": "ServerScriptService.Battle.Abilities", "ref": "abilities"},
            {"id": "editor:3", "op": "add", "path": "ServerScriptService.Battle.Abilities.CarMods", "sourcePath": "<root>/src/ServerScriptService/Battle/Abilities/CarMods.luau"},
            added_receipt("editor:4", "ReplicatedStorage.Shared.Mode"),
            {"id": "editor:4", "op": "add", "path": "ServerScriptService.Battle.Main", "sourcePath": "<root>/src/ServerScriptService/Battle/Main.server.luau"},
            added_receipt("custom:store", "Workspace.Store"),
            added_receipt("editor:a", "Workspace.Lobby.Lamp"),
        ])
    );
    assert_eq!(result["stores"], 3);
    assert_eq!(result["ok"], true);
    assert_eq!(
        result["changedPaths"],
        json!([
            "<root>/instances/ServerScriptService.renium",
            "<root>/src/ServerScriptService/Battle/Abilities/CarMods.luau",
            "<root>/src/ServerScriptService/Battle/Main.server.luau",
            "<root>/instances/ReplicatedStorage.renium",
            "<root>/instances/Workspace.renium",
        ])
    );
    assert_eq!(
        fs::read_to_string(
            fx.root
                .join("src/ServerScriptService/Battle/Abilities/CarMods.luau")
        )
        .unwrap(),
        "return {}"
    );
    assert_eq!(
        fs::read_to_string(
            fx.root
                .join("src/ServerScriptService/Battle/Main.server.luau")
        )
        .unwrap(),
        "print('main')\n"
    );
    let replicated = fx.read_store("ReplicatedStorage");
    assert_eq!(replicated.instances[4].properties["Value"], json!("ranked"));
    assert_eq!(replicated.instances[4].attributes["Version"], json!(3));
    assert_eq!(
        fx.read_store("Workspace").instances[10].properties["Brightness"],
        json!(2)
    );
    assert_eq!(
        fx.read_store("Workspace").instances[10].parent_index,
        Some(1)
    );
    assert_eq!(
        fx.read_store("Workspace").instances[9].properties["Tags"],
        json!(["Shop"])
    );
    let parsed = crate::cli::BytecodeAddInstanceArgs::try_parse_from(["ba", "--batch"]).unwrap();
    assert_eq!(parsed.batch.as_deref(), Some(Path::new("-")));
    assert!(
        crate::cli::BytecodeAddInstanceArgs::try_parse_from([
            "ba", "-n", "X", "-c", "Folder", "--batch", "[]"
        ])
        .is_err()
    );
    assert!(
        crate::cli::BytecodeAddInstanceArgs::try_parse_from([
            "ba", "-f", "x.renium", "--batch", "[]"
        ])
        .is_err()
    );
}

#[test]
fn batches_and_single_adds_build_rigs_and_their_keyframes() {
    let fx = Fixture::new("add-rig");
    let rig = r##"[
        {"parent":"Workspace","name":"Crab","class":"Model","ref":"crab"},
        {"parent":"#crab","name":"Body","class":"Part","props":{"Position":[0,5,0]}},
        {"parent":"#crab","name":"LeftLeg","class":"Part","props":{"CFrame":[3,4,0,0,0,1,0,1,0,-1,0,0]}},
        {"parent":"#crab","name":"RightLeg","class":"Part","props":{"Position":[-3,4,0]}},
        {"parent":"#crab","name":"Left","class":"Motor6D","props":{"Part0":"#crab.Body","Part1":"#crab.LeftLeg"}},
        {"parent":"#crab","name":"Right","class":"Weld","props":{"Part0":"#crab.Body","Part1":"#crab.RightLeg","C0":[-1,0,0]}}
    ]"##;
    run_batch(&fx, rig).unwrap();
    let feet = r##"[
        {"parent":"Workspace.Crab","name":"Foot","class":"Part","props":{"Position":[1,2,0]}},
        {"parent":"Workspace.Crab","name":"Foot","class":"Part","props":{"Position":[9,2,0]}}
    ]"##;
    run_batch(&fx, feet).unwrap();
    let paw = r##"[{"parent":"Workspace.Crab","name":"Paw","class":"Motor6D","props":{"Part0":"Workspace.Crab.Body","Part1":"Workspace.Crab.Foot[1]"}}]"##;
    run_batch(&fx, paw).unwrap();
    let store = fx.store_arg("Workspace");
    let single = "ba -n Two -c Motor6D -I Workspace.Crab -p Part0=Workspace.Crab.Body -p Part1=Workspace.Crab.RightLeg";
    let single = single.split(' ').collect::<Vec<_>>();
    fx.text(&[&["ba", "-f", &store], &single[1..]].concat())
        .ok();
    let saved = |service: &str, name: &str, property: &str| {
        let document = fx.read_store(service);
        let found = document.instances.iter().find(|one| one.name == name);
        found.unwrap().properties[property]["components"].clone()
    };
    for (joint, property, place) in [
        ("Left", "C0", "[3,-1,0,0,0,1,0,1,0,-1,0,0]"),
        ("Right", "C1", "[2,1,0,1,0,0,0,1,0,0,0,1]"),
        ("Two", "C0", "[-3,-1,0,1,0,0,0,1,0,0,0,1]"),
        ("Paw", "C0", "[1,-3,0,1,0,0,0,1,0,0,0,1]"),
    ] {
        let place = serde_json::from_str::<Vec<f64>>(place).unwrap();
        assert_eq!(saved("Workspace", joint, property), json!(place), "{joint}");
    }

    let walk = |fields: &str| {
        let op = r#"[{"op":"upsert","parent":"ReplicatedStorage","name":"Walk","class":"KeyframeSequence""#;
        run_batch(&fx, &format!("{op},{fields}}}]"))
    };
    let made = walk(
        r#""mirror":1,"keyframes":{
            "0":{"LeftUpperLeg":[30,0,0],"RightUpperLeg":[-25,10,0],"markers":{"Step":"Left"}},
            "0.25":{"LeftUpperLeg":[0,0,0],"RightUpperLeg":[0,0,0],"Head":[0,1,0,10,0,0]}}"#,
    );
    assert_eq!(made.unwrap()["ops"][0]["keyframes"], 5);
    walk(r#""keyframes":{"0.75":{"Head":null},"0.5":{"LeftUpperLeg":{"CFrame":[-30,0,0],"EasingStyle":"Bounce"}}}"#).unwrap();
    let document = fx.read_store("ReplicatedStorage");
    let poses = |name: &str| {
        let named = document.instances.iter().filter(|one| one.name == name);
        let told = named.map(|one| {
            let above =
                |one: &SettingsBytecodeInstance| &document.instances[one.parent_index.unwrap()];
            let mut frame = above(one);
            while frame.class_name == "Pose" {
                frame = above(frame);
            }
            let value = |property: &str| one.properties.get(property).cloned().unwrap_or_default();
            let turn = LinkCFrame::from_json(&value("CFrame"))
                .map(|turn| turn.rotation[2][1].asin().to_degrees().round());
            let easing = ["EasingStyle", "EasingDirection"].map(|name| value(name)["name"].clone());
            json!([frame.properties["Time"], value("Weight"), turn, easing])
        });
        Value::Array(told.collect())
    };
    assert_eq!(
        poses("LeftUpperLeg"),
        json!([
            [0.0, 1, 30.0, ["CubicV2", "In"]],
            [0.25, 1, 0.0, ["CubicV2", "Out"]],
            [0.5, 1, -30.0, ["Bounce", "In"]],
            [0.75, 1, 0.0, ["CubicV2", "Out"]],
            [1.0, 1, 30.0, [null, null]],
        ])
    );
    assert_eq!(
        poses("Head"),
        json!([
            [0.25, 1, 10.0, ["CubicV2", "InOut"]],
            [0.75, 0, 10.0, [null, null]],
        ])
    );
    let step = document
        .instances
        .iter()
        .filter(|one| one.name == "Step")
        .map(|one| one.properties["Value"].clone())
        .collect::<Vec<_>>();
    assert_eq!(step, ["Left", "Right"]);

    for (fields, refusal) in [
        (
            r#""keyframes":{"0":{"LeftLeg":[1,0,0]}}"#,
            "LeftLeg is no joint of an R15 or R6 character; add \"rig\" with the path of the model it belongs to, or use Head, LeftFoot, LeftHand, LeftLowerArm, LeftLowerLeg, LeftUpperArm, LeftUpperLeg, LowerTorso, RightFoot, RightHand, RightLowerArm, RightLowerLeg, RightUpperArm, RightUpperLeg, UpperTorso",
        ),
        (
            r#""rig":"Workspace.Crab","keyframes":{"0":{"Leg":[1,0,0]}}"#,
            "Workspace.Crab has no joint Leg; it has Foot, LeftLeg, RightLeg",
        ),
        (
            r#""rig":"Workspace.Lobby","keyframes":{"0":{"Leg":[1,0,0]}}"#,
            "Workspace.Lobby has no Motor6D, AnimationConstraint or Bone, so no animation moves it; add its joints first",
        ),
        (
            r#""keyframes":{"0":{"Head":[1,0]}}"#,
            "Head at 0: [1,0] is no pose; give the turn in degrees as [30,0,0], or [x,y,z,30,0,0] to move the joint too",
        ),
        (
            r#""keyframes":{"0":{"Head":{"at":[0,1,0]}}}"#,
            "Head hangs from too few joints to be put at a place; turn it, as [30,0,0]",
        ),
        (
            r#""keyframes":{"start":{"Head":[1,0,0]}}"#,
            "keyframes go by their time in seconds, as \"0.25\", not \"start\"",
        ),
    ] {
        let refusal = format!("Batch op 0 (upsert): {refusal}");
        assert_eq!(walk(fields).unwrap_err(), refusal, "{fields}");
    }
    walk(r#""rig":"Workspace.Crab","keyframes":{"0":{"LeftLeg":[1,0,0]}}"#).unwrap();
    let stride = r#""mirror":1,"keyframes":{"0":{"LeftFoot":{"at":[0,0,-1]},"RightFoot":{"at":[0,0,1]}},"0.25":{"RightFoot":{"at":[0,0.5,0]}}}"#;
    let stride = &walk(stride).unwrap()["ops"][0];
    assert_eq!(stride["keyframes"], 17);
    assert_eq!(
        stride["outOfReach"],
        json!([
            "LeftFoot by 0.24 studs at 0 s",
            "RightFoot by 0.24 studs at 0 s"
        ])
    );
}

#[test]
fn add_batch_rejects_bad_items_without_writing_any_store() {
    let fx = Fixture::new("add-batch-errors");
    let before = fs::read(fx.store("Workspace")).unwrap();
    let err = |ops: &str| run_batch(&fx, ops).unwrap_err();
    for (ops, said) in [
        (
            r##"[{"parent":"Workspace","name":"A","class":"Folder","ref":"a"},{"parent":"#b","name":"B","class":"Folder"}]"##,
            "Batch op 1 (add): parent #b does not name an earlier op",
        ),
        (
            r##"[{"parent":"Workspace","name":"A","class":"Folder","ref":"a"},{"parent":"Workspace","name":"B","class":"Folder","ref":"a"}]"##,
            "Batch op 1 (add #a): ref #a is already used by an earlier op",
        ),
        (
            r##"[{"parent":"Workspace","name":"A","class":"Folder","ref":"#a"}]"##,
            "ref must be a non-empty name without a leading #",
        ),
        (
            r##"[{"parent":"Workspace","name":"A","class":"Folder","ref":"a"},{"parent":"#a","service":"ReplicatedStorage","name":"B","class":"Folder"}]"##,
            "Batch op 1 (add): parent #a lives in Workspace, not ReplicatedStorage",
        ),
        (
            r##"[{"op":"clone","path":"Workspace.Lobby","name":"Hall","ref":"hall"},{"op":"set","path":"#hall.Dor","props":{"Locked":true}}]"##,
            "Workspace.Hall has no Dor; the closest is Workspace.Hall.Door",
        ),
        (
            r#"[{"parent":"editor:1","name":"A","class":"Folder"}]"#,
            "parent editor:1 is a settings id; add \"service\" to say which store it is in",
        ),
        (
            r#"[{"parent":"Workspace.Loby","name":"A","class":"Folder"}]"#,
            "Batch op 0 (add): Workspace.Loby is not in Workspace; the closest is Workspace.Lobby",
        ),
        (
            r#"[{"op":"upsert","parent":"Workspace","name":"A","class":"Prat"}]"#,
            "Batch op 0 (upsert): Roblox has no class Prat; nearest: Part",
        ),
        (
            r#"[{"parent":"Workspace.Lobby.Border","name":"A","class":"Folder"}]"#,
            "Workspace.Lobby.Border names 2 instances: Workspace.Lobby.Border[1], Workspace.Lobby.Border[2]",
        ),
        (
            r#"[{"parent":"Workspace","name":"A","class":"Folder","source":"x"}]"#,
            "source is only accepted for Script, LocalScript and ModuleScript",
        ),
        (
            r#"[{"parent":"Workspace","name":"A","class":"ModuleScript","source":"x","props":{"Source":"y"}}]"#,
            "give one of source, sourceFile or props.Source",
        ),
        (
            r#"[{"parent":"Workspace","name":"A","class":"Folder","bogus":1}]"#,
            "unknown field `bogus`; for example `{\"op\":\"add\",\"parent\":",
        ),
        (
            r#"[{"parent":"Workspace","name":"A","class":"Part","props":{"Nope":1}}]"#,
            "Property \"Nope\" does not exist on Part, nearest: Name; an attribute is written @Nope",
        ),
        (
            r#"[{"parent":"Workspace","name":"A","class":"textlabel"}]"#,
            "TextLabel",
        ),
        (
            r#"[{"parent":"Workspace","name":"A","class":"Model","props":{"Scale":2}}]"#,
            ":ScaleTo(2)",
        ),
        (
            r#"[{"parent":"Workspace","name":"A","class":"PackageLink"}]"#,
            "PackageLink instances can only be created by Roblox package workflows",
        ),
        (r#"{"ops":[]}"#, "Batch input has no ops"),
        ("[]", "Batch input has no ops"),
        ("{bad", "Invalid batch input"),
        (r#"{"op":"remove","path":"Workspace"}"#, "is [OP, ...] or"),
        ("nope", "Failed to read nope"),
        (
            r#"[{"parent":"","name":"A","class":"Folder"}]"#,
            "names no service",
        ),
        (
            r##"[{"parent":"Workspace","name":"A","class":"Folder","ref":"a"},{"op":"remove","path":"#a"},{"parent":"#a","name":"B","class":"Part"}]"##,
            "Batch op 2 (add): parent #a was removed by an earlier op",
        ),
        (
            r##"[{"parent":"Workspace","name":"A","class":"Folder","ref":"a"},{"op":"remove","path":"#a"},{"op":"upsert","parent":"#a.B","name":"C","class":"Part"}]"##,
            "Batch op 2 (upsert): parent #a.B was removed by an earlier op",
        ),
    ] {
        let refused = err(ops);
        assert!(refused.contains(said), "{refused}");
    }
    let conflict = fx.service_dir("Workspace").join("Conflict.luau");
    fs::write(&conflict, "return 'old'\n").unwrap();
    let refused = run_batch(
        &fx,
        r#"[{"parent":"Workspace","name":"Fresh","class":"Folder"},{"parent":"Workspace","name":"Conflict","class":"ModuleScript","source":"zzz"}]"#,
    )
    .unwrap_err();
    assert!(
        refused.contains("Batch op 1 (add)")
            && refused.contains("already exists with different contents"),
        "{refused}"
    );
    assert_eq!(fs::read(fx.store("Workspace")).unwrap(), before);
    assert!(!fx.exists("src/Workspace/Orphan.luau"));
    // One answer names every refusal; an op that only builds on a refused one
    // is none, and the ops refused for one reason share a line.
    assert_eq!(
        err(r##"[
            {"parent":"Workspace.Loby","name":"A","class":"Folder","ref":"a"},
            {"parent":"#a","name":"B","class":"ObjectValue","ref":"b","props":{"Value":"#a.C"}},
            {"op":"set","path":"#b.C","props":{"Nope":1}},
            {"op":"set","path":"Workspace.Lobby.Door","props":{"Nope":1,"Position":"up"}},
            {"op":"paint","path":"Workspace"},
            {"op":"set","path":"Workspace.Lobby.Border[1]","props":{"Nope":1}},
            {"op":"set","path":"Workspace.Lobby.Border[3]","props":{"Transparency":1}},
            {"op":"remove","path":"Workspace.Lobby"},
            {"op":"set","path":"Workspace.Lobby.Door","props":{"Transparency":1}},
            {"parent":"Workspace","name":"Hit","class":"Sound","props":{"SoundId":903}}
        ]"##),
        "Batch op 0 (add #a): Workspace.Loby is not in Workspace; the closest is Workspace.Lobby. `rbx pl -s Workspace` pulls what only Studio has, and `rbx ba Workspace -n Loby -c Folder` makes a folder of that name\n\
         Batch op 3 (set) and 1 more: Property \"Nope\" does not exist on Part, nearest: Name; an attribute is written @Nope\n\
         Batch op 3 (set): Position needs a Vector3, got \"up\"; for example `-p 'Position=[1,2,3]'`\n\
         Batch op 4: unknown op \"paint\"; use add, upsert, set, clone, rename, move or remove\n\
         Batch op 6 (set): Workspace.Lobby.Border[3]: only 2 are named Border, Workspace.Lobby.Border[1], Workspace.Lobby.Border[2]\n\
         Batch op 8 (set): path Workspace.Lobby.Door was removed by an earlier op; the paths of a batch mean the place before it\n\
         Batch op 9: SoundId takes an asset of type Audio, and 903 is of type Model (\"Trees\"); `rbx as \"TEXT\" --type Audio` finds sounds"
    );
    assert_eq!(fs::read(fx.store("Workspace")).unwrap(), before);
}

/// The bytes of every file a command may change.
fn project_files(fx: &Fixture) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    ["src", "instances"]
        .iter()
        .flat_map(|folder| walkdir::WalkDir::new(fx.root.join(folder)))
        .map(|entry| entry.unwrap().into_path())
        .filter(|path| path.is_file())
        .map(|path| (path.clone(), fs::read(path).unwrap()))
        .collect()
}

fn undo(fx: &Fixture, args: &[&str]) -> Outcome {
    fx.json(&[&["rev", "--project-root", &fx.path("")], args].concat())
}

fn newest_entry(fx: &Fixture) -> String {
    let listed = undo(fx, &["--list", "--limit", "1"]).ok();
    listed["entries"][0]["id"].as_str().unwrap().to_string()
}

fn edit_script(fx: &Fixture, script: &str, from: &str, to: &str) {
    let _running = crate::app::context::run_as("se");
    let project = fx.path("renium.project.jsonc");
    let args = [script, "--project", &project, from, to];
    let pushed = |_: &Path, _: &crate::automation::script_edit::PushTarget| Ok(json!({"ok": true}));
    let edited = run_script_edit(&fx.root, CaptureMode::Text, &args, "", &pushed);
    assert_eq!(edited.error, None);
}

fn set_property(fx: &Fixture, service: &str, instance: &str, value: &str) {
    let store = fx.store_arg(service);
    fx.text(&["bs", "-f", &store, instance, "-p", value]).ok();
}

#[test]
fn every_command_goes_back_whole_and_alone() {
    let fx = Fixture::new("undo");
    let root = fx.path("");
    let batch = |fx: &Fixture, ops: &str| {
        let _running = crate::app::context::run_as("ba");
        run_batch(fx, ops).unwrap();
    };
    let commands: [&dyn Fn(); 8] = [
        &|| set_property(&fx, "Workspace", "Lobby.Door", "Transparency=0.9"),
        &|| edit_script(&fx, "Helper", "local a = 1", "local a = 2"),
        &|| {
            batch(
                &fx,
                r#"[
                    {"op":"set","path":"Workspace.Lobby.Door","props":{"Anchored":false}},
                    {"parent":"ReplicatedStorage.Shared","name":"Added","class":"ModuleScript","source":"return 1"},
                    {"op":"remove","path":"Workspace.Spawner"}
                ]"#,
            );
        },
        &|| {
            drop(
                fx.text(&["rn", "Workspace.Lobby", "lobby", "-r", &root])
                    .ok(),
            )
        },
        &|| {
            drop(
                fx.text(&["rn", "Workspace.lobby", "Hall", "-r", &root])
                    .ok(),
            )
        },
        &|| {
            let shared = "ReplicatedStorage.Shared";
            fx.text(&["mv", "Workspace.Hall.Helper", shared, "-r", &root])
                .ok();
        },
        &|| {
            let args = ["cp", "ReplicatedStorage.Shared", "-n", "Copy", "-r", &root];
            fx.text(&args).ok();
        },
        &|| {
            drop(
                fx.text(&["br", "-f", &fx.store_arg("ReplicatedStorage"), "Shared"])
                    .ok(),
            )
        },
    ];
    let mut states = Vec::new();
    let mut first = String::new();
    for command in commands {
        states.push(project_files(&fx));
        command();
        assert_ne!(states.last(), Some(&project_files(&fx)));
        if first.is_empty() {
            first = newest_entry(&fx);
        }
    }
    let (start, end) = (states[0].clone(), project_files(&fx));
    for state in states.iter().rev() {
        assert_eq!(undo(&fx, &["--sync", "latest"]).ok()["next"], "rbx ps");
        assert!(*state == project_files(&fx));
    }
    assert!(undo(&fx, &["--sync", "latest"]).err().contains("nothing"));
    // What an undo took back it gives again, and the commands then count again.
    for _ in &states {
        let listed = undo(&fx, &["--list", "--limit", "100"]).ok();
        let undos = listed["entries"].as_array().unwrap().iter();
        let undone = undos.filter(|row| row["undid"].is_array() && row["undone"].is_null());
        let undone = undone.filter(|row| {
            let id = &row["undid"][0];
            (listed["entries"].as_array().unwrap().iter())
                .any(|command| command["id"] == *id && command["command"] != "rev")
        });
        let id = undone
            .map(|row| row["id"].as_str().unwrap())
            .next()
            .unwrap();
        undo(&fx, &["--sync", id]).ok();
    }
    assert!(end == project_files(&fx));
    assert_eq!(undo(&fx, &["--preview", &first]).ok()["ok"], true);
    let through = undo(&fx, &["--through", &first]).ok();
    assert_eq!(
        (&through["applied"], &through["next"]),
        (&json!(true), &json!("rbx ps"))
    );
    assert!(start == project_files(&fx));
}

#[test]
fn one_instance_goes_back_alone_to_before_its_last_command() {
    let fx = Fixture::new("undo-instance");
    let row = |name: &str| {
        let rows = fx.read_store("Workspace").instances;
        rows.into_iter().find(|row| row.name == name).unwrap()
    };
    let helper = || fs::read_to_string(fx.path("src/Workspace/Lobby/Helper.client.luau")).unwrap();
    let back = |id: &str| undo(&fx, &["--settings-id", id]).ok();
    let (door, script) = (row("Door").settings_id, row("Helper").settings_id);

    // What a push of the script kept once is older than the commands.
    let kept = fx.root.join(".renium/editor-history/1-000000-Workspace");
    fs::create_dir_all(&kept).unwrap();
    let manifest = json!({
        "version": 1,
        "createdUnixMs": 1,
        "service": "Workspace",
        "sourcePath": "src/Workspace/Lobby/Helper.client.luau",
        "settingsId": script,
        "pathSegments": ["Workspace", "Lobby", "Helper"],
        "className": "LocalScript",
        "sourceBackup": "source.luau",
    });
    fs::write(kept.join("manifest.json"), manifest.to_string()).unwrap();
    fs::write(kept.join("source.luau"), "local a = 0").unwrap();
    edit_script(&fx, "Helper", "local a = 1", "local a = 2");
    let before = helper();
    edit_script(&fx, "Helper", "local a = 2", "local a = 3");
    set_property(&fx, "Workspace", "Lobby.Door", "Transparency=0.7");
    set_property(&fx, "Workspace", "Lobby.Door", "Transparency=0.8");
    set_property(&fx, "Workspace", "Spawner", "Archivable=false");
    back(&script);
    assert_eq!(helper(), before);

    let left = project_files(&fx);
    let restored = back(&door);
    assert_eq!(restored["store"], "instanceRestored");
    assert_eq!(row("Door").properties["Transparency"], json!(0.7));
    assert_eq!(row("Spawner").properties["Archivable"], json!(false));
    assert_eq!(helper(), before);
    let replaced = restored["undo"].as_str().unwrap();
    undo(&fx, &["--sync", replaced.rsplit_once(' ').unwrap().1]).ok();
    assert!(left == project_files(&fx));

    // A script that went comes back with its text.
    let store = fx.store_arg("Workspace");
    fx.text(&["br", "-f", &store, "Lobby.Helper"]).ok();
    back(&script);
    assert!(left == project_files(&fx));
}

#[test]
fn an_undo_reaches_studio_as_one_push_that_names_the_entry_it_takes_back() {
    use crate::automation::op;
    use std::cell::RefCell;

    thread_local! {
        static ASKED: RefCell<Vec<(u16, Value)>> = const { RefCell::new(Vec::new()) };
    }
    fn answer(operation: u16, asked: &Value) -> Value {
        ASKED.with_borrow_mut(|all| all.push((operation, asked.clone())));
        json!({"ok": true, "verified": true})
    }
    let fx = Fixture::new("undo-studio");
    let running = crate::app::context::run_as("ba");
    run_batch(
        &fx,
        r#"[
            {"op":"set","path":"Workspace.Lobby.Door","attrs":{"Owner":"Grace"}},
            {"op":"remove","path":"Workspace.Spawner"},
            {"op":"move","path":"Workspace.Lobby.Helper","parent":"ReplicatedStorage.Shared"},
            {"op":"set","path":"ReplicatedStorage.Shared.Config","source":"return 4"},
            {"parent":"ReplicatedStorage.Shared","name":"New","class":"Folder"}
        ]"#,
    )
    .unwrap();
    drop(running);
    undo(&fx, &["--preview", &newest_entry(&fx)]).ok();
    for way in ["--through", "--sync"] {
        let undone = newest_entry(&fx);
        crate::daemon::TEST_DAEMON.set(Some(answer));
        let output = undo(&fx, &[way, &undone, "--apply-studio"]).ok();
        crate::daemon::TEST_DAEMON.set(None);
        assert_eq!(
            (&output["ok"], &output["studio"]["ok"]),
            (&json!(true), &json!(true))
        );
        let asked = ASKED.take();
        let [(op::PUSH, push)] = asked.as_slice() else {
            panic!("{asked:?}");
        };
        assert_eq!(push["changedPaths"], json!([]));
        let edit = &push["sentEdit"];
        assert_eq!(
            (&edit["entry"], &edit["merged"]),
            (&json!(newest_entry(&fx)), &json!(true))
        );
    }
}

/// Where Studio changed itself what a command removes, the command goes there
/// the way of a plain push, which may refuse it.
#[test]
fn a_removal_of_what_studio_changed_is_merged_or_refused() {
    use crate::automation::{op, runtime::TAKEN_BY_A_MERGE};

    fn refusing(operation: u16, asked: &Value) -> Value {
        if operation == op::LUAU {
            return json!({"results": [{ TAKEN_BY_A_MERGE: true }]});
        }
        assert_eq!(
            (operation, &asked["sentEdit"]["merged"]),
            (op::PUSH, &json!(true))
        );
        json!({"ok": false, "conflicts": ["Workspace/Lobby/Door"], "next": "decide"})
    }
    fn taking(operation: u16, asked: &Value) -> Value {
        let mut answer = refusing(operation, asked);
        if operation == op::PUSH {
            answer = json!({"ok": true, "instances": {"deleted": 1}});
        }
        answer
    }
    let fx = Fixture::new("removal-merged");
    let store = fx.store_arg("Workspace");
    let whole = project_files(&fx);
    for (daemon, taken) in [
        (refusing as fn(u16, &Value) -> Value, false),
        (taking, true),
    ] {
        crate::daemon::TEST_DAEMON.set(Some(daemon));
        let removed = fx.json(&["br", "-f", &store, "Lobby.Door", "--push"]);
        crate::daemon::TEST_DAEMON.set(None);
        let answer = removed.value;
        assert_eq!(removed.error.is_none(), taken, "{:?}", removed.error);
        assert_eq!(answer["ok"], taken, "{:?}", removed.error);
        assert_eq!(answer["verified"], taken, "{answer}");
        assert_eq!(answer["studio"]["next"] == "decide", !taken, "{answer}");
        undo(&fx, &["--sync", "latest"]).ok();
        assert!(whole == project_files(&fx));
    }
}

#[test]
fn an_older_command_goes_back_from_under_later_edits_or_not_at_all() {
    let fx = Fixture::new("undo-older");
    let root = fx.path("");
    let set = |instance: &str, value: &str| set_property(&fx, "Workspace", instance, value);
    let helper = |fx: &Fixture, folder: &str| {
        let path = format!("src/Workspace/{folder}/Helper.client.luau");
        (fx.path(&path), fs::read_to_string(fx.path(&path)).unwrap())
    };
    set("Lobby.Door", "Transparency=0.9");
    let older = newest_entry(&fx);
    set("Lobby.Door", "Anchored=false");
    let taken = undo(&fx, &["--sync", &older]).ok();
    assert_eq!(
        taken["laterEditsKept"],
        json!(["instances/Workspace.renium"])
    );
    let door = fx.read_store("Workspace").instances[2].properties.clone();
    assert_eq!(
        (&door["Transparency"], &door["Anchored"]),
        (&json!(0.5), &json!(false))
    );
    set("Lobby.Door", "Transparency=0.7");
    let older = newest_entry(&fx);
    set("Lobby.Door", "Transparency=0.8");
    let before = project_files(&fx);
    let refused = undo(&fx, &["--sync", &older]).err();
    assert!(
        refused.contains("Workspace/Lobby/Door Transparency"),
        "{refused}"
    );
    assert!(before == project_files(&fx));

    edit_script(&fx, "Helper", "local a = 1", "local a = 2");
    let older = newest_entry(&fx);
    fx.text(&["rn", "Workspace.Lobby", "Hall", "-r", &root])
        .ok();
    let (path, text) = helper(&fx, "Hall");
    fs::write(&path, format!("{text}-- mine\r\n")).unwrap();
    let taken = undo(&fx, &["--sync", &older]).ok();
    let renamed = json!(["src/Workspace/Hall/Helper.client.luau"]);
    assert_eq!(taken["laterEditsKept"], renamed);
    assert_eq!(taken["changedPathCount"], 1);
    assert_eq!(helper(&fx, "Hall").1, format!("{HELPER_SOURCE}-- mine\r\n"));
    fx.text(&["rn", "Workspace.Hall.Helper", "Aide", "-r", &root])
        .ok();
    let aide = path.replace("Helper", "Aide");
    let text = fs::read_to_string(&aide).unwrap();
    fs::write(&aide, format!("{text}-- too\r\n")).unwrap();
    undo(&fx, &["--sync", "latest"]).ok();
    assert!(!Path::new(&aide).exists());
    assert_eq!(helper(&fx, "Hall").1, format!("{text}-- too\r\n"));
    fs::write(&path, text).unwrap();
    edit_script(&fx, "Helper", "local a = 1", "local a = 2");
    fs::write(&path, "local a = 3\r\n").unwrap();
    let refused = undo(&fx, &["--sync", "latest"]).err();
    assert!(
        refused.contains("--path src/Workspace/Hall/Helper.client.luau"),
        "{refused}"
    );
    let back = undo(&fx, &["--path", "Workspace.Hall.Helper"]).ok();
    assert!(
        back["note"].as_str().unwrap().contains("later edits"),
        "{back}"
    );
    assert_eq!(helper(&fx, "Hall").1, format!("{HELPER_SOURCE}-- mine\r\n"));
}

#[test]
fn a_store_its_service_and_a_removed_script_name_the_command_to_undo() {
    let fx = Fixture::new("undo-named");
    let store = fx.store_arg("Workspace");
    for named in [
        ["--service", "Workspace"],
        ["--path", "instances/Workspace.renium"],
    ] {
        let before = project_files(&fx);
        set_property(&fx, "Workspace", "Target", "Name=Aim");
        set_property(&fx, "ReplicatedStorage", "Link", "Name=Chain");
        undo(&fx, &named).ok();
        undo(&fx, &["--sync", "latest"]).ok();
        assert!(before == project_files(&fx));
    }
    let instance = undo(&fx, &["--path", "Workspace.Target"]).err();
    assert!(
        instance.contains("`rbx rev --service Workspace`"),
        "{instance}"
    );
    let before = project_files(&fx);
    fx.text(&["br", "-f", &store, "Spawner"]).ok();
    let removal = newest_entry(&fx);
    let back = undo(&fx, &["--path", "Spawner"]).ok();
    assert!(back["note"].as_str().unwrap().contains(&removal), "{back}");
    assert!(fx.exists("src/Workspace/Spawner.server.luau"));
    undo(&fx, &["--sync", &removal]).ok();
    assert!(before == project_files(&fx));
}

#[test]
fn batch_sets_clones_renames_moves_and_removes_in_order() {
    let fx = Fixture::new("batch-ops-edit");
    let result = run_batch(
        &fx,
        r##"{"ops":[
            {"parent":"Workspace","name":"Props","class":"Folder","ref":"props"},
            {"op":"set","path":"Workspace.Lobby.Door","props":{"Position":[0,10,0],"Transparency":0.25},"attrs":{"Owner":"Grace","Reviewed":null},"tags":["Door"]},
            {"op":"set","path":"Workspace","props":{"Gravity":50}},
            {"op":"clone","path":"Workspace.Lobby.Door","name":"Gate","parent":"#props","ref":"gate","props":{"Anchored":false}},
            {"op":"rename","path":"Workspace.Lobby.Door","name":"FrontDoor"},
            {"op":"move","path":"Workspace.Lobby.Border[2]","parent":"#props"},
            {"op":"remove","path":"Workspace.Lobby.Border[1]"},
            {"op":"set","path":"#props.Gate","attrs":{"Kind":"7"}},
            {"op":"move","path":"Workspace.Lobby.Helper","parent":"#props"},
            {"op":"clone","path":"ReplicatedStorage.Shared","name":"Config/v1.2","parent":"ServerScriptService"},
            {"op":"set","path":"ServerScriptService.Config/v1.2","attrs":{"Kind":"copy"}}
        ]}"##,
    )
    .unwrap();
    assert_eq!(
        result,
        json!({
            "changedPaths": [
                STORE,
                "<root>/src/Workspace/Lobby/Helper.client.luau",
                "<root>/src/Workspace/Props/Helper.client.luau",
                "<root>/instances/ReplicatedStorage.renium",
                "<root>/instances/ServerScriptService.renium",
                "<root>/src/ServerScriptService/Config_v1.2/Config.luau",
            ],
            "ok": true,
            "ops": [
                {"id": "editor:9", "op": "add", "path": "Workspace.Props", "ref": "props"},
                {"attrs": ["Owner", "Reviewed"], "op": "set", "path": "Workspace.Lobby.FrontDoor", "props": ["Position", "Tags", "Transparency"]},
                {"op": "set", "path": "Workspace", "props": ["Gravity"]},
                {"from": "Workspace.Lobby.Door", "id": "editor:a", "op": "clone", "path": "Workspace.Props.Gate", "props": ["Anchored"], "ref": "gate"},
                {"from": "Workspace.Lobby.Door", "op": "rename", "path": "Workspace.Lobby.FrontDoor"},
                {"from": "Workspace.Lobby.Border[2]", "op": "move", "path": "Workspace.Props.Border"},
                {"op": "remove", "path": "Workspace.Lobby.Border", "removed": 1},
                {"attrs": ["Kind"], "op": "set", "path": "Workspace.Props.Gate"},
                {"from": "Workspace.Lobby.Helper", "op": "move", "path": "Workspace.Props.Helper"},
                {"from": "ReplicatedStorage.Shared", "id": "editor:1", "op": "clone", "path": "ServerScriptService.Config/v1.2"},
                {"attrs": ["Kind"], "op": "set", "path": "ServerScriptService.Config/v1.2"},
            ],
            "stores": 3,
        })
    );
    assert_eq!(
        fx.names("Workspace"),
        [
            "Workspace",
            "Lobby",
            "FrontDoor",
            "Spawner",
            "Target",
            "Café ☕",
            "Props",
            "Border",
            "Helper",
            "Gate"
        ]
    );
    let workspace = fx.read_store("Workspace");
    let door = &workspace.instances[2];
    let position = door.properties["CFrame"]["components"].as_array().unwrap()[..3]
        .iter()
        .map(|component| component.as_f64().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(position, [0.0, 10.0, 0.0]);
    assert_eq!(door.properties["Transparency"], json!(0.25));
    assert_eq!(door.properties["Tags"], json!(["Door"]));
    assert_eq!(door.attributes["Owner"], json!("Grace"));
    assert!(!door.attributes.contains_key("Reviewed"));
    assert_eq!(workspace.instances[0].properties["Gravity"], json!(50));
    let gate = &workspace.instances[9];
    assert_eq!(
        (gate.class_name.as_str(), gate.parent_index),
        ("Part", Some(6))
    );
    assert_eq!(gate.properties["Anchored"], json!(false));
    assert_eq!(gate.properties["Tags"], json!(["Door"]));
    let attributes = ["Kind", "Owner"].map(|name| &gate.attributes[name]);
    assert_eq!(attributes, ["7", "Grace"]);
    assert_eq!(workspace.instances[7].parent_index, Some(6));
    assert_eq!(
        workspace.instances[7].properties["Transparency"],
        json!(0.75)
    );
    assert_eq!(workspace.instances[8].parent_index, Some(6));
    let moved_door = json!({"_type": "Ref", "pathOrdinals": [1, 1, 1], "pathSegments": ["Workspace", "Lobby", "FrontDoor"], "settingsId": "door"});
    assert_eq!(
        fx.both(&["bg", "-f", &fx.store_arg("Workspace"), "Target", "Value"]),
        moved_door
    );
    assert_eq!(
        fx.both(&[
            "bg",
            "-f",
            &fx.store_arg("ReplicatedStorage"),
            "Link",
            "Value"
        ]),
        moved_door
    );
    assert_eq!(
        fs::read_to_string(fx.root.join("src/Workspace/Props/Helper.client.luau")).unwrap(),
        HELPER_SOURCE
    );
    assert!(!fx.exists("src/Workspace/Lobby"));

    // The number of a sibling is the one it had before the batch, whatever
    // the earlier ops did to the others, and ops that did the same to alike
    // siblings are one receipt.
    let fx = Fixture::new("batch-ops-numbers");
    let added = run_batch(
        &fx,
        r#"[
            {"parent":"Workspace.Lobby","name":"Border","class":"Part"},
            {"parent":"Workspace.Lobby","name":"Border","class":"Part"},
            {"parent":"Workspace.Lobby","name":"Border","class":"Part"}
        ]"#,
    );
    assert_eq!(
        added.unwrap()["ops"],
        json!([{"op": "add", "path": "Workspace.Lobby.Border[3-5]", "count": 3}])
    );
    let result = run_batch(
        &fx,
        r#"[
            {"op":"remove","path":"Workspace.Lobby.Border[1]"},
            {"op":"rename","path":"Workspace.Lobby.Border[2]","name":"Rail"},
            {"op":"move","path":"Workspace.Lobby.Border[3]","parent":"Workspace"},
            {"op":"set","path":"Workspace.Lobby.Border[2]","props":{"Transparency":0.2}},
            {"op":"set","path":"Workspace.Lobby.Border[3]","props":{"Transparency":0.3}},
            {"op":"set","path":"Workspace.Lobby.Border[4]","props":{"Transparency":0.4}},
            {"op":"remove","path":"Workspace.Lobby.Border[5]"}
        ]"#,
    )
    .unwrap();
    assert_eq!(result["applied"], 7);
    assert_eq!(
        result["ops"],
        json!([
            {"op": "remove", "path": "Workspace.Lobby.Border[1,5]", "count": 2, "removed": 2},
            {"op": "rename", "path": "Workspace.Lobby.Rail", "from": "Workspace.Lobby.Border[2]"},
            {"op": "move", "path": "Workspace.Border", "from": "Workspace.Lobby.Border[3]"},
            {"op": "set", "path": "Workspace.Lobby.Rail", "props": ["Transparency"]},
            {"op": "set", "path": "Workspace.Border", "props": ["Transparency"]},
            {"op": "set", "path": "Workspace.Lobby.Border", "props": ["Transparency"]},
        ])
    );
    let walls = (8..=10).map(|number| {
        json!({"parent": "Workspace", "name": format!("Wall{number}"), "class": "Part", "ref": format!("w{number}")})
    });
    let walls = run_batch(&fx, &Value::from_iter(walls).to_string()).unwrap();
    assert_eq!(
        walls["ops"],
        json!([{"op": "add", "path": "Workspace.Wall8-10", "count": 3}])
    );
    let store = fx.store_arg("Workspace");
    let read = ["Lobby.Rail", "Border", "Lobby.Border"]
        .map(|path| fx.both(&["bg", "-f", &store, path, "Transparency"]));
    assert_eq!(read, [json!(0.2), json!(0.3), json!(0.4)]);
}

#[test]
fn another_class_keeps_the_children_and_the_values_it_has_too() {
    let fx = Fixture::new("batch-ops-class");
    let result = run_batch(
        &fx,
        r#"[
            {"op":"set","path":"Workspace.Lobby.Door","props":{"Shape":"Ball","Transparency":0.5}},
            {"parent":"Workspace.Lobby.Door","name":"Knob","class":"Part"},
            {"op":"set","path":"Workspace.Lobby.Door","class":"TrussPart","props":{"Style":"BridgeStyleSupports"}},
            {"op":"upsert","parent":"Workspace.Lobby.Door","name":"Knob","class":"WedgePart"}
        ]"#,
    )
    .unwrap();
    assert_eq!(
        result["ops"].as_array().unwrap()[2..],
        [
            json!({"op": "set", "path": "Workspace.Lobby.Door", "props": ["ClassName", "Style"]}),
            json!({"op": "upsert", "path": "Workspace.Lobby.Door.Knob", "props": ["ClassName"], "action": "updated", "id": "editor:9"}),
        ]
    );
    let workspace = fx.read_store("Workspace");
    let door = &workspace.instances[2];
    assert_eq!(door.class_name, "TrussPart");
    assert_eq!(door.properties["Transparency"], json!(0.5));
    assert!(!door.properties.contains_key("Shape"));
    let knob = workspace.instances.last().unwrap();
    assert_eq!(
        (knob.class_name.as_str(), knob.parent_index),
        ("WedgePart", Some(2))
    );
    let refused = |class: &str| {
        let op = json!([{"op": "set", "path": "Workspace.Lobby.Door", "class": class}]);
        run_batch(&fx, &op.to_string()).unwrap_err()
    };
    assert!(refused("Script").contains("Door is a TrussPart, which cannot become a Script"));
    assert!(refused("Sead").contains("Roblox has no class Sead; nearest: Seat"));

    let mut shared = fx.read_store("ReplicatedStorage");
    let icon = json!({"_type": "Content", "value": ""});
    (shared.instances[1].properties).insert("ExplorerIconContent".into(), icon);
    fx.write_store("ReplicatedStorage", &shared);
    let over_folder = |class: &str| {
        let op = json!([{"op": "upsert", "parent": "ReplicatedStorage", "name": "Shared", "class": class}]);
        run_batch(&fx, &op.to_string()).unwrap()["ops"][0]["action"].clone()
    };
    assert_eq!(over_folder("Model"), "updated");
    assert_eq!(over_folder("RemoteEvent"), "created");
    let shared = fx.read_store("ReplicatedStorage");
    let kept = shared.instances[1].properties.keys().collect::<Vec<_>>();
    assert_eq!(kept, ["ExplorerIconContent"]);
    let shared = (shared.instances.iter()).map(|item| (&*item.class_name, item.parent_index));
    let config = ("ModuleScript", Some(1));
    assert_eq!(
        shared.collect::<Vec<_>>()[1..3],
        [("Model", Some(0)), config]
    );
}

#[test]
fn an_older_property_name_sets_the_property_studio_saves() {
    let fx = Fixture::new("older-names");
    let stored = |name: &str| {
        let instances = fx.read_store("Workspace").instances;
        let found = instances.into_iter().find(|item| item.name == name);
        found.unwrap()
    };
    let properties = |name: &str| stored(name).properties;
    for (class, older, saved) in [
        (
            "TextLabel",
            json!({"Font": "GothamBold", "FontSize": "Size24", "TextWrap": true, "TextColor": "Bright red", "BorderColor": [0, 0, 255]}),
            json!({"FontFace": {"family": "rbxasset://fonts/families/GothamSSm.json", "weight": "Bold"}, "TextSize": 24, "TextWrapped": true, "TextColor3": [196, 40, 28], "BorderColor3": [0, 0, 255]}),
        ),
        (
            "TextButton",
            json!({"FontFace": "Enum.Font.BuilderSansMedium", "FontSize": 18}),
            json!({"FontFace": {"family": "rbxasset://fonts/families/BuilderSans.json", "weight": "Medium"}, "TextSize": 18}),
        ),
        (
            "TextBox",
            json!({"FontFace": {"_type": "EnumItem", "enumType": "Font", "name": "Arcade"}}),
            json!({"FontFace": {"family": "rbxasset://fonts/families/PressStart2P.json"}}),
        ),
        (
            "Frame",
            json!({"Transparency": 0.5, "BackgroundColor": "Bright red"}),
            json!({"BackgroundTransparency": 0.5, "BackgroundColor3": [196, 40, 28]}),
        ),
        (
            "Sound",
            json!({"Pitch": 2, "MaxDistance": 80, "MinDistance": 5}),
            json!({"PlaybackSpeed": 2, "RollOffMaxDistance": 80, "RollOffMinDistance": 5}),
        ),
        (
            "SelectionBox",
            json!({"Color": "Bright red", "SurfaceColor": "Bright red"}),
            json!({"Color3": [196, 40, 28], "SurfaceColor3": [196, 40, 28]}),
        ),
        (
            "Sparkles",
            json!({"Color": [255, 0, 0]}),
            json!({"SparkleColor": [255, 0, 0]}),
        ),
        (
            "Tool",
            json!({"GripPos": [0, -1, 2]}),
            json!({"Grip": {"position": [0, -1, 2]}}),
        ),
        (
            "Accessory",
            json!({"AttachmentPos": [0, 1, 0]}),
            json!({"AttachmentPoint": {"position": [0, 1, 0]}}),
        ),
        (
            "Part",
            json!({"Position": [1, 2, 3], "Rotation": [90, 90, 0]}),
            json!({"CFrame": {"components": [1, 2, 3, 0, 0, 1, 1, 0, 0, 0, 1, 0]}}),
        ),
        (
            "WedgePart",
            json!({"Position": [1, 2, 3], "Orientation": [90, 90, 0]}),
            json!({"CFrame": {"components": [1, 2, 3, 0, 1, 0, 0, 0, -1, -1, 0, 0]}}),
        ),
        (
            "Attachment",
            json!({"Position": [1, 0, 0], "Axis": [0, 2, 0]}),
            json!({"CFrame": {"components": [1, 0, 0, 0, -1, 0, 1, 0, 0, 0, 0, 1]}}),
        ),
        (
            "Bone",
            json!({"Axis": [0, 0, 1], "SecondaryAxis": [1, 0, 1]}),
            json!({"CFrame": {"components": [0, 0, 0, 0, 1, 0, 0, 0, 1, 1, 0, 0]}}),
        ),
        (
            "AlignPosition",
            json!({"MaxAxesForce": ["inf", 0, "inf"]}),
            json!({"MaxAxesForce": {"_type": "Vector3", "x": {"_type": "Float", "value": "inf"}, "y": 0, "z": {"_type": "Float", "value": "inf"}}}),
        ),
        (
            "HingeConstraint",
            json!({"MotorMaxTorque": "inf", "ServoMaxTorque": "math.huge", "AngularVelocity": "-inf"}),
            json!({"MotorMaxTorque": {"_type": "Float", "value": "inf"}, "ServoMaxTorque": {"_type": "Float", "value": "inf"}, "AngularVelocity": {"_type": "Float", "value": "-inf"}}),
        ),
    ] {
        let named = |kind: &str| format!("{class}{kind}");
        let set = format!("Workspace.{}", named("Set"));
        let ops = json!([
            {"parent": "Workspace", "name": named("Added"), "class": class, "props": older},
            {"parent": "Workspace", "name": named("Saved"), "class": class, "props": saved},
            {"parent": "Workspace", "name": named("Set"), "class": class},
            {"op": "set", "path": set, "props": older},
        ]);
        run_batch(&fx, &ops.to_string()).unwrap();
        let expected = properties(&named("Saved"));
        assert_eq!(expected.len(), saved.as_object().unwrap().len(), "{class}");
        assert_eq!(properties(&named("Added")), expected, "{class}");
        assert_eq!(properties(&named("Set")), expected, "{class}");
    }

    let label = json!([{"op": "set", "path": "Workspace.TextLabelSet", "props": {"Font": null}}]);
    run_batch(&fx, &label.to_string()).unwrap();
    assert!(!properties("TextLabelSet").contains_key("FontFace"));
    for (props, refusal) in [
        (
            json!({"Font": "Nope"}),
            "Font: Roblox has no font family Nope; for example `-p Font=Montserrat,Bold`",
        ),
        (
            json!({"Transparency": 1}),
            "set BackgroundTransparency, TextTransparency or ImageTransparency",
        ),
        (
            json!({"FontSize": "big"}),
            "TextSize needs a number, got \"big\"; for example `-p TextSize=0.5`",
        ),
    ] {
        let unknown = json!([{"op": "set", "path": "Workspace.TextLabelSet", "props": props}]);
        let refused = run_batch(&fx, &unknown.to_string()).unwrap_err();
        assert!(refused.ends_with(refusal), "{refused}");
    }
    let store = fx.store_arg("Workspace");
    let edit = ["bs", "-f", &store, "TextLabelSet", "-p", "Font", "--str"];
    let set = fx.text(&[&edit[..], &["Arial"]].concat()).ok();
    assert_eq!(set["property"], "FontFace");
    assert_eq!(set["requestedProperty"], "Font");
    let edit = ["bs", "-f", &store, "PartSet", "-S", "attribute", "-p"];
    fx.text(&[&edit[..], &["Position", "--str", "left"]].concat())
        .ok();
    assert_eq!(stored("PartSet").attributes["Position"], "left");

    // An Attachment takes its place in the world, also below another one.
    let ops = json!([
        {"parent": "Workspace", "name": "Car", "class": "Part", "ref": "car", "props": {"CFrame": "10,5,0;0,90,0"}},
        {"parent": "#car", "name": "Hub", "class": "Attachment", "ref": "hub", "props": {"WorldPosition": [10, 5, -3], "WorldAxis": [1, 0, 0]}},
        {"parent": "#hub", "name": "Tip", "class": "Attachment", "props": {"WorldCFrame": "10,6,-3"}},
    ]);
    run_batch(&fx, &ops.to_string()).unwrap();
    for given in ["WorldPosition.Y+=2", "WorldSecondaryAxis=0,1,0"] {
        fx.text(&["bs", "-f", &store, "Car.Hub", "-p", given]).ok();
    }
    let numbers = |name: &str| {
        let place = stored(name).properties["CFrame"]["components"].clone();
        let place = place.as_array().unwrap().iter();
        place
            .map(|number| number.as_f64().unwrap().round() as i64)
            .collect::<Vec<_>>()
    };
    assert_eq!(numbers("Hub"), [3, 2, 0, 0, 0, -1, 0, 1, 0, 1, 0, 0]);
    assert_eq!(numbers("Tip"), [0, 1, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1]);
    let loose = [
        "bs",
        "-f",
        &store,
        "AttachmentSet",
        "-p",
        "WorldPosition=1,2,3",
    ];
    assert_eq!(
        fx.text(&loose).err(),
        "WorldPosition needs a part above the Attachment; set Position, or put it in a part"
    );
    for given in [
        "Friction=1",
        "Density=1",
        "CustomPhysicalProperties.Friction=1",
    ] {
        let refused = fx.text(&["bs", "-f", &store, "Car", "-p", given]).err();
        let hint =
            "set density, friction and elasticity: `-p CustomPhysicalProperties=0.7,0.3,0.5`";
        assert!(refused.contains(hint), "{refused}");
    }
}

#[test]
fn an_older_property_name_replaces_the_values_studio_saved_for_it() {
    let fx = Fixture::new("older-names-saved");
    let radius = json!({"_type": "UDim", "scale": 0.0, "offset": 8.0});
    for (class, older, value, saved, expected) in [
        (
            "UICorner",
            "CornerRadius",
            json!([0, 8]),
            json!({"TopLeftRadius": [0, 4], "BottomRightRadius": [0, 4]}),
            json!({
                "BottomLeftRadius": radius,
                "BottomRightRadius": radius,
                "TopLeftRadius": radius,
                "TopRightRadius": radius,
            }),
        ),
        (
            "Part",
            "BrickColor",
            json!("Really black"),
            json!({"Color": [255, 0, 0]}),
            json!({"Color": {"_type": "Color3", "r": 17.0 / 255.0, "g": 17.0 / 255.0, "b": 17.0 / 255.0}}),
        ),
        (
            "ScreenGui",
            "IgnoreGuiInset",
            json!(true),
            json!({"ScreenInsets": "CoreUISafeInsets"}),
            json!({"ScreenInsets": {"_type": "EnumItem", "name": "DeviceSafeInsets"}}),
        ),
    ] {
        let ops = json!([
            {"parent": "Workspace", "name": class, "class": class, "props": saved},
            {"op": "set", "path": format!("Workspace.{class}"), "props": {older: value}},
        ]);
        run_batch(&fx, &ops.to_string()).unwrap();
        let store = fx.read_store("Workspace");
        let edited = store.instances.iter().find(|item| item.name == class);
        let texts = |properties: &Map<String, Value>| {
            (properties.iter())
                .map(|(name, value)| format!("{name}={}", value_text(value, Place::Line)))
                .collect::<Vec<_>>()
        };
        let edited = texts(&edited.unwrap().properties);
        assert_eq!(edited, texts(expected.as_object().unwrap()));
    }
}

#[test]
fn targets_in_several_services_change_in_one_call() {
    let fx = Fixture::new("across-services");
    let project = fx.path(".");
    let run = |args: &[&str]| fx.text(&[args, &["--project", &project]].concat()).ok();
    run(&["bs", "Door", "Helper", "Config", "-p", "@Price=5"]);
    let price =
        |service: &str, at: usize| fx.read_store(service).instances[at].attributes["Price"].clone();
    assert_eq!(
        [
            price("Workspace", 2),
            price("Workspace", 8),
            price("ReplicatedStorage", 2)
        ],
        [json!(5), json!(5), json!(5)]
    );
    run(&["mv", "Helper", "Config", "-I", "ServerScriptService.Kept"]);
    let held = fx.names("ServerScriptService");
    assert_eq!(held, ["ServerScriptService", "Kept", "Helper", "Config"]);
    run(&["br", "Helper", "Spawner"]);
    assert!(
        !fx.names("ServerScriptService")
            .contains(&"Helper".to_string())
    );
    assert!(!fx.names("Workspace").contains(&"Spawner".to_string()));
}

#[test]
fn every_font_item_names_a_font() {
    let database = rbx_reflection_database::get().unwrap();
    for name in database.enums["Font"].items.keys() {
        let saved = crate::rbx::encode::stored_property_values("TextLabel", "Font", json!(name));
        assert_eq!(saved.is_ok(), *name != "Unknown", "{name}");
    }
}

#[test]
fn batches_and_single_adds_reach_the_parents_a_store_lacks() {
    use super::project::{classes, studio_with_systems};
    let fx = Fixture::new("add-missing-parents");
    let player = settings_instance("sp", "StarterPlayer", "StarterPlayer", None);
    let player = settings_document(vec![player]);
    let hud = ["StarterPlayer", "StarterPlayerScripts", "LocalScript"];
    for op in ["add", "upsert"] {
        fx.write_store("StarterPlayer", &player);
        let batch = json!([{"op": op, "parent": "StarterPlayer.StarterPlayerScripts", "name": op, "class": "LocalScript"}]);
        run_batch(&fx, &batch.to_string()).unwrap();
        assert_eq!(classes(&fx, "StarterPlayer"), hud, "{op}");
        fs::remove_dir_all(fx.service_dir("StarterPlayer")).unwrap();
    }
    let add = |service: &str, parent: &str| {
        let store = fx.store_arg(service);
        let new = ["-n", "Hud", "-c", "LocalScript", "-I", parent];
        fx.text(&[&["ba", "-f", &store][..], &new].concat())
    };
    fx.write_store("StarterPlayer", &player);
    add("StarterPlayer", "StarterPlayer.StarterPlayerScripts").ok();
    assert_eq!(classes(&fx, "StarterPlayer"), hud);

    let gui = settings_instance("sg", "StarterGui", "StarterGui", None);
    fx.write_store("StarterGui", &settings_document(vec![gui]));
    let screens = r#"[
        {"op":"upsert","parent":"StarterGui.Shop.Body","name":"Buy","class":"TextButton"},
        {"op":"upsert","parent":"StarterGui.Screens","name":"Hud","class":"ScreenGui"}
    ]"#;
    let made = run_batch(&fx, screens).unwrap()["ops"].clone();
    let made = made.as_array().unwrap().iter();
    let made = made.filter(|receipt| receipt["op"] == "parent");
    let made = made.map(|receipt| json!([receipt["path"], receipt["class"]]));
    assert_eq!(
        made.collect::<Vec<_>>(),
        [
            json!(["StarterGui.Shop", "ScreenGui"]),
            json!(["StarterGui.Shop.Body", "Folder"]),
            json!(["StarterGui.Screens", "Folder"]),
        ]
    );

    let server = fs::read(fx.store("ServerScriptService")).unwrap();
    let in_systems =
        r#"[{"parent":"ServerScriptService.Systems","name":"Rounds","class":"Folder"}]"#;
    let made = ["ServerScriptService", "Folder", "Folder"];
    run_batch(&fx, in_systems).unwrap();
    assert_eq!(classes(&fx, "ServerScriptService"), made);
    fs::write(fx.store("ServerScriptService"), &server).unwrap();
    add("ServerScriptService", "ServerScriptService.Systems").ok();
    let made = ["ServerScriptService", "Folder", "LocalScript"];
    assert_eq!(classes(&fx, "ServerScriptService"), made);
    fs::write(fx.store("ServerScriptService"), &server).unwrap();
    fs::remove_dir_all(fx.service_dir("ServerScriptService").join("Systems")).unwrap();
    crate::daemon::TEST_DAEMON.set(Some(|_, _| Value::Null));
    let unread = run_batch(&fx, in_systems);
    crate::daemon::TEST_DAEMON.set(None);
    let unread = unread.unwrap_err();
    assert!(
        unread.contains("`rbx pl -s ServerScriptService` pulls the service"),
        "{unread}"
    );
    assert_eq!(fs::read(fx.store("ServerScriptService")).unwrap(), server);

    let project = fx.path("renium.project.jsonc");
    let insert = |answer: fn(u16, &Value) -> Value| {
        crate::daemon::TEST_DAEMON.set(Some(answer));
        let inserted = fx.text(&["ai", "903", "--project", &project]);
        crate::daemon::TEST_DAEMON.set(None);
        inserted.ok()
    };
    let twin = insert(|_, _| json!({"ok": true, "path": "ServerScriptService.Systems[2]"}));
    assert_eq!(twin["filesPulled"], false);
    let inserted = insert(|operation, parameters| match operation {
        crate::automation::op::ASSET_INSERT => {
            assert_eq!(parameters["assetType"], "Model");
            json!({"ok": true, "path": "ServerScriptService.Systems"})
        }
        _ => studio_with_systems(operation, parameters),
    });
    assert_eq!(inserted["filesPulled"], true, "{inserted}");
    assert!(classes(&fx, "ServerScriptService").contains(&"ModuleScript".to_string()));
    fs::remove_dir_all(fx.service_dir("ServerScriptService").join("Systems")).unwrap();
    fs::write(fx.store("ServerScriptService"), &server).unwrap();
    crate::daemon::TEST_DAEMON.set(Some(|_, parameters| {
        json!({"ok": true, "name": parameters["name"], "path": "ServerScriptService.Systems[2]"})
    }));
    let several = fx.text(&["ai", "903", "904", "--name", "Palm", "--project", &project]);
    crate::daemon::TEST_DAEMON.set(None);
    let several = several.ok();
    assert_eq!(several["inserted"][0]["name"], "Palm", "{several}");
    assert_eq!(several["inserted"][1]["name"], Value::Null, "{several}");

    run_batch(&fx, &in_systems.replace(".Systems", "")).unwrap();
    crate::daemon::TEST_DAEMON.set(Some(studio_with_systems));
    let outcome = batch_outcome(
        &fx,
        r#"[
            {"op":"remove","path":"Workspace.Target"},
            {"op":"move","path":"ServerScriptService.Rounds","parent":"ServerScriptService.Systems"},
            {"op":"set","path":"ServerScriptService.Systems.Queue","attrs":{"Size":4}},
            {"op":"upsert","parent":"ServerScriptService.Systems.Data","name":"Limit","class":"IntValue"}
        ]"#,
        true,
    );
    crate::daemon::TEST_DAEMON.set(None);
    let outcome = outcome.unwrap();
    let mut held = classes(&fx, "ServerScriptService");
    held.sort();
    assert_eq!(
        held,
        [
            "Folder",
            "Folder",
            "IntValue",
            "Model",
            "ModuleScript",
            "ServerScriptService"
        ]
    );
    let queue = fx.path("src/ServerScriptService/Systems/Queue.luau");
    assert_eq!(fs::read_to_string(queue).unwrap(), "return 'studio'\n");
    assert!(!fx.names("Workspace").contains(&"Target".to_string()));
    let store = fx.read_store("ServerScriptService");
    let id = |name: &str| {
        let found = store.instances.iter().find(|item| item.name == name);
        found.unwrap().settings_id.clone()
    };
    let mut pushes = outcome.pushes.iter();
    let pushed = pushes.find(|push| push.service == "ServerScriptService");
    let pushed = pushed.unwrap();
    assert!(pushed.settings_ids.contains(&id("Limit")));
    assert!(!pushed.settings_ids.contains(&id("Systems")));
    let edited = serde_json::to_value(&pushed.edited).unwrap();
    let edits = json!([
        {"names": ["@Size"], "ids": [id("Queue")]},
        {"names": ["Parent"], "ids": [id("Rounds")]}
    ]);
    assert_eq!(edited, edits);
}

#[test]
fn studio_gives_an_instance_whole_or_says_why_not() {
    use crate::bytecode::missing::serialize_luau;
    let place = mock_place();
    let run = |code: &str| place.load(code).exec().unwrap();
    run(r"
        game.GetService = function(_, name)
            return if name == 'EncodingService'
                then { Base64Encode = function(_, model) return buffer.fromstring(model) end }
                elseif name == 'ReflectionService'
                then { GetPropertiesOfClass = function() return { { Name = 'Parent' }, { Name = 'Value' } } end }
                else { SerializeInstancesAsync = function(_, roots)
                    local names = {}
                    for _, root in roots do table.insert(names, root:GetFullName()) end
                    return table.concat(names, ' ')
                end }
        end
        vault = game:FindService('ServerStorage')
        item = vault:FindFirstChild('Item')
        part = new('Part', item)
        attributes, cells, item.ClassName = {}, 0, 'Terrain'
        for _, inst in { vault, item, part } do
            inst.Archivable = true
            inst.IsA = function(self, class) return self.ClassName == class end
            inst.IsPropertyModified = function(self, name) return self[name] ~= nil end
            inst.CountCells = function() return cells end
            inst.GetDescendants = function(self) return self:GetChildren() end
            inst.GetAttributes = function() return attributes end
            inst.GetTags = function() return {} end
        end");
    let ask = |paths: &[&[&str]], container: bool| {
        let paths = paths
            .iter()
            .map(|names| names.iter().map(|name| name.to_string()).collect())
            .collect::<Vec<Vec<String>>>();
        let code = serialize_luau(&paths, &vec![container; paths.len()]).unwrap();
        let answer = place.load(code).eval::<mlua::Value>();
        answer
            .map(|value| {
                use mlua::LuaSerdeExt;
                place.from_value::<Value>(value).unwrap()
            })
            .map_err(|error| error.to_string())
            .and_then(|answer| match answer["refused"].as_str() {
                Some(refused) => Err(refused.to_string()),
                None => Ok(answer),
            })
    };
    let item: &[&str] = &["ServerStorage", "Item"];
    let several = [item, &["ServerStorage", "Nope"], &["Nowhere", "Item"]];
    assert_eq!(
        ask(&several, false).unwrap(),
        json!(["Vault.Item", false, false])
    );
    assert_eq!(ask(&[item], true).unwrap(), json!(["Vault.Item.Part"]));
    run("part.ClassName = 'Status' part.Archivable = false");
    assert_eq!(ask(&[item], false).unwrap(), json!(["Vault.Item"]));
    run("part.ClassName = 'ObjectValue' part.Archivable = true part.Value = item");
    assert_eq!(ask(&[item], false).unwrap(), json!(["Vault.Item"]));
    let whole = "Vault.Item.Part.Value leads outside it";
    assert!(ask(&[item], true).unwrap_err().contains(whole));
    for (change, container, reason) in [
        ("part.Value = vault", false, whole),
        (
            "part.Value = nil attributes.Size = 4",
            true,
            "Vault.Item has values of its own",
        ),
        (
            "attributes.Size = nil cells = 9",
            true,
            "Vault.Item has values of its own",
        ),
        (
            "cells = 0 item.Value = 2",
            true,
            "Vault.Item has values of its own",
        ),
        (
            "part.Archivable = false",
            false,
            "Vault.Item.Part is not Archivable",
        ),
        (
            "part.Archivable = true part.ClassName = 'PackageLink'",
            false,
            "Vault.Item is a package",
        ),
        (
            "new('Item', vault)",
            false,
            "Vault has several children named Item",
        ),
    ] {
        run(change);
        let refused = ask(&[item], container).unwrap_err();
        assert!(refused.contains(reason), "{refused}");
    }
}

/// Names with their parent's name, for the instances a merge test cares about.
fn merged_placements(path: &str, names: &[&str]) -> Vec<(String, String)> {
    let document = SettingsBytecode::read_file(Path::new(path)).unwrap();
    names
        .iter()
        .filter_map(|name| {
            let instance = document
                .instances
                .iter()
                .find(|instance| instance.name == *name)?;
            let parent = instance
                .parent_index
                .map(|index| document.instances[index].name.clone())
                .unwrap_or_default();
            Some((name.to_string(), parent))
        })
        .collect()
}

#[test]
fn a_preferred_merge_keeps_a_parent_that_breaking_a_cycle_needs() {
    let fx = Fixture::new("merge-cycle-orphans");
    run_batch(
        &fx,
        r##"[{"parent":"Workspace","name":"P","class":"Folder","ref":"p"},
            {"parent":"#p","name":"A","class":"Folder","ref":"a"},
            {"parent":"#a","name":"Leaf","class":"Folder"},
            {"parent":"Workspace","name":"B","class":"Folder"}]"##,
    )
    .unwrap();
    let store = fx.store("Workspace");
    let workspace = fx.store_arg("Workspace");
    let snapshot = |name: &str| {
        let path = fx.root.join(name);
        fs::copy(&store, &path).unwrap();
        path.to_string_lossy().into_owned()
    };
    let base = snapshot("base.renium");
    // Ours moves A under B and removes P; theirs moves B under A.
    run_batch(
        &fx,
        r##"[{"op":"move","path":"Workspace.P.A","parent":"Workspace.B"}]"##,
    )
    .unwrap();
    fx.text(&["br", "-f", &workspace, "P"]).ok();
    let ours = snapshot("ours.renium");
    fs::copy(&base, &store).unwrap();
    run_batch(
        &fx,
        r##"[{"op":"move","path":"Workspace.B","parent":"Workspace.P.A"}]"##,
    )
    .unwrap();
    let theirs = snapshot("theirs.renium");
    let merged = fx.path("merged.renium");
    let placed = |pairs: &[(&str, &str)]| {
        pairs
            .iter()
            .map(|(name, parent)| (name.to_string(), parent.to_string()))
            .collect::<Vec<_>>()
    };
    // Theirs wins: the cycle breaks toward their tree, which still has P.
    fx.text(&[
        "vcm", &base, &ours, &theirs, "-o", &merged, "--prefer", "theirs",
    ])
    .ok();
    assert_eq!(
        merged_placements(&merged, &["P", "A", "Leaf", "B"]),
        placed(&[("P", "Workspace"), ("A", "P"), ("Leaf", "A"), ("B", "A")])
    );
    // Ours wins: A sits under B and P stays removed.
    fx.text(&[
        "vcm", &base, &ours, &theirs, "-o", &merged, "--prefer", "ours",
    ])
    .ok();
    assert_eq!(
        merged_placements(&merged, &["P", "A", "Leaf", "B"]),
        placed(&[("A", "B"), ("Leaf", "A"), ("B", "Workspace")])
    );
}

fn cloned(
    id: &str,
    name: &str,
    class: &str,
    path: &[&str],
    ordinals: &[usize],
    ids: &[&str],
) -> Value {
    json!({
        "changedPaths": [STORE],
        "className": class,
        "instances": ids.len(),
        "name": name,
        "ok": true,
        "pathOrdinals": ordinals,
        "pathSegments": path,
        "rootSettingsId": id,
        "service": "Workspace",
        "settingsFile": STORE,
        "settingsIds": ids,
        "sourceCopies": [],
    })
}

#[test]
fn clone_command_copies_subtrees_with_unique_names_scripts_and_references() {
    let fx = Fixture::new("clone");
    let store = fx.store_arg("Workspace");
    let root = fx.path("");
    let copy = |source: &str, parent: &str| {
        fx.text(&["cp", "Workspace", "-i", source, "-I", parent, "-r", &root])
            .ok()
    };
    assert_eq!(
        copy("Lobby.Door", "Lobby"),
        cloned(
            "editor:9",
            "Door Copy",
            "Part",
            &["Workspace", "Lobby", "Door Copy"],
            &[1, 1, 1],
            &["editor:9"]
        )
    );
    assert_eq!(
        fx.json(&["cp", "Workspace", "-i", "door", "-I", "lobby", "-r", &root])
            .ok(),
        cloned(
            "editor:a",
            "Door Copy 2",
            "Part",
            &["Workspace", "Lobby", "Door Copy 2"],
            &[1, 1, 1],
            &["editor:a"]
        )
    );
    assert_eq!(
        copy("door", "cafe"),
        cloned(
            "editor:b",
            "Door",
            "Part",
            &["Workspace", "Café ☕", "Door"],
            &[1, 1, 1],
            &["editor:b"]
        )
    );
    assert_eq!(copy("door", "Café ☕")["name"], json!("Door Copy"));
    assert_eq!(
        copy("door", "Workspace")["pathSegments"],
        json!(["Workspace", "Door"])
    );
    assert_eq!(
        copy("door", "Lobby.Border[2]")["pathOrdinals"],
        json!([1, 1, 2, 1])
    );
    assert_eq!(
        fx.read_store("Workspace").instances[9].properties,
        fx.read_store("Workspace").instances[2].properties
    );
    assert_eq!(
        copy("Spawner", "Workspace"),
        json!({
            "changedPaths": [STORE, "<root>/src/Workspace/Spawner Copy.server.luau"],
            "className": "Script",
            "instances": 1,
            "name": "Spawner Copy",
            "ok": true,
            "pathOrdinals": [1, 1],
            "pathSegments": ["Workspace", "Spawner Copy"],
            "rootSettingsId": "editor:f",
            "service": "Workspace",
            "settingsFile": STORE,
            "settingsIds": ["editor:f"],
            "sourceCopies": [{"from": "<root>/src/Workspace/Spawner.server.luau", "to": "<root>/src/Workspace/Spawner Copy.server.luau"}],
        })
    );
    assert_eq!(
        fs::read_to_string(fx.root.join("src/Workspace/Spawner Copy.server.luau")).unwrap(),
        SPAWNER_SOURCE
    );
    let lobby = copy("Lobby", "Workspace");
    assert_eq!(lobby["name"], json!("Lobby Copy"));
    assert_eq!(lobby["settingsIds"].as_array().unwrap().len(), 8);
    assert_eq!(
        lobby["sourceCopies"],
        json!([{"from": "<root>/src/Workspace/Lobby/Helper.client.luau", "to": "<root>/src/Workspace/Lobby Copy/Helper.client.luau"}])
    );
    assert_eq!(
        fs::read_to_string(fx.root.join("src/Workspace/Lobby Copy/Helper.client.luau")).unwrap(),
        HELPER_SOURCE
    );
    let target = copy("Target", "Workspace");
    assert_eq!(
        fx.both(&["bg", "-f", &store, "Target Copy", "Value"]),
        json!({"_type": "Ref", "pathOrdinals": [1, 1, 1], "pathSegments": ["Workspace", "Lobby", "Door"], "settingsId": "door"})
    );
    assert_eq!(target["settingsIds"].as_array().unwrap().len(), 1);
    let with_holder = fx
        .text(&[
            "ba",
            "-f",
            &store,
            "-I",
            "Café ☕",
            "-n",
            "Holder",
            "-c",
            "ObjectValue",
            "-p",
            "Value={\"_type\":\"Ref\",\"settingsId\":\"editor:b\"}",
        ])
        .ok();
    assert_eq!(with_holder["ok"], true);
    let cafe_copy = copy("Café ☕", "Workspace");
    let copied_holder = fx.both(&["bg", "-f", &store, "Café ☕ Copy.Holder", "Value"]);
    assert_eq!(
        copied_holder["pathSegments"],
        json!(["Workspace", "Café ☕ Copy", "Door"])
    );
    assert_eq!(cafe_copy["name"], json!("Café ☕ Copy"));
    let beside = fx.text(&["cp", "Workspace.Lobby.Door", "-n", "Exit", "-r", &root]);
    assert_eq!(
        beside.ok()["pathSegments"],
        json!(["Workspace", "Lobby", "Exit"])
    );
    let across = ["cp", "Workspace", "Lobby", "-I", "ReplicatedStorage.Shared"];
    let across = fx.text(&[&across[..], &["-r", &root]].concat()).ok();
    assert_eq!(
        across["pathSegments"],
        json!(["ReplicatedStorage", "Shared", "Lobby"])
    );
    assert_eq!(across["instances"], json!(9));
    let helper = "src/ReplicatedStorage/Shared/Lobby/Helper.client.luau";
    assert_eq!(
        fs::read_to_string(fx.root.join(helper)).unwrap(),
        HELPER_SOURCE
    );
    assert!(fx.exists("src/Workspace/Lobby/Helper.client.luau"));
}

#[test]
fn remove_instance_deletes_subtrees_sources_and_keeps_descendants_on_request() {
    let fx = Fixture::new("remove");
    let store = fx.store_arg("Workspace");
    let replicated = fx.store_arg("ReplicatedStorage");
    assert_eq!(
        fx.text(&["br", "-f", &store, "Lobby.Door"]).ok(),
        json!({
            "changedPaths": ["<root>/instances/ReplicatedStorage.renium", STORE],
            "ok": true,
            "removed": ["Workspace.Lobby.Door"],
            "removedInstances": 1,
            "settingsFile": STORE,
            "storeRemoved": false,
        })
    );
    assert_eq!(
        fx.both(&["bg", "-f", &store, "Target", "Value"]),
        json!({"_type": "Ref"})
    );
    assert_eq!(
        fx.both(&["bg", "-f", &replicated, "Link", "Value"]),
        json!({"_type": "Ref"})
    );
    assert_eq!(
        fx.json(&["br", "-f", &store, "Lobby", "-R"]).ok(),
        json!({
            "changedPaths": [STORE, "<root>/src/Workspace/Helper.client.luau", "<root>/src/Workspace/Lobby/Helper.client.luau"],
            "ok": true,
            "removed": ["Workspace.Lobby"],
            "removedInstances": 1,
            "removedSourcePaths": ["<root>/src/Workspace/Lobby/Helper.client.luau"],
            "settingsFile": STORE,
            "storeRemoved": false,
        })
    );
    assert_eq!(
        fx.names("Workspace"),
        [
            "Workspace",
            "Spawner",
            "Target",
            "Café ☕",
            "Border",
            "Border",
            "Helper"
        ]
    );
    assert_eq!(
        fs::read_to_string(fx.root.join("src/Workspace/Helper.client.luau")).unwrap(),
        HELPER_SOURCE
    );
    assert!(!fx.exists("src/Workspace/Lobby"));
    assert_eq!(
        fx.text(&["br", "-f", &replicated, "Shared"]).ok(),
        json!({
            "changedPaths": ["<root>/instances/ReplicatedStorage.renium", "<root>/src/ReplicatedStorage/Shared/Config.luau"],
            "ok": true,
            "removed": ["ReplicatedStorage.Shared"],
            "removedInstances": 2,
            "removedSourcePaths": ["<root>/src/ReplicatedStorage/Shared/Config.luau"],
            "settingsFile": "<root>/instances/ReplicatedStorage.renium",
            "storeRemoved": false,
        })
    );
    assert!(!fx.exists("src/ReplicatedStorage/Shared"));
    assert_eq!(fx.names("ReplicatedStorage"), ["ReplicatedStorage", "Link"]);
    assert_eq!(
        fx.text(&["br", "-f", &store, "-i", "border2"]).ok()["removed"],
        json!(["Workspace.Border[2]"])
    );
    assert_eq!(
        fx.text(&["br", "-f", &store, "-x", "4"]).ok()["removed"],
        json!(["Workspace.Border"])
    );
    assert_eq!(
        fx.text(&["br", &store, "Nope", "Spawner", "Gone.Too"])
            .err(),
        "Nope is not in Workspace. `rbx pl -s Workspace` pulls what only Studio has\nGone.Too is not in Workspace. `rbx pl -s Workspace` pulls what only Studio has"
    );
    assert_eq!(
        fx.text(&["br", "-f", &store, "-n", "Spawner"]).ok()["removedSourcePaths"],
        json!(["<root>/src/Workspace/Spawner.server.luau"])
    );
    let root = fx.path("");
    fx.text(&["rm", "Workspace", "Target", "Helper", "-r", &root])
        .ok();
    assert_eq!(fx.names("Workspace"), ["Workspace", "Café ☕"]);
    fx.text(&["rm", "Workspace", "--where", "is:Folder", "-r", &root])
        .ok();
    assert_eq!(fx.names("Workspace"), ["Workspace"]);
}

fn protected_fixture(tag: &str) -> Fixture {
    let fx = Fixture::new(tag);
    let mut document = workspace_document();
    document
        .instances
        .push(settings_instance("terrain", "Terrain", "Terrain", Some(0)));
    document
        .instances
        .push(settings_instance("pkg", "Pkg", "Model", Some(0)));
    document.instances.push(settings_instance(
        "pkglink",
        "PackageLink",
        "PackageLink",
        Some(10),
    ));
    fx.write_store("Workspace", &document);
    fx
}

/// `upl` takes the link of a package out of the open Studio and out of the
/// files, each where it still has one, and leaves them to Live Sync where that
/// writes them.
#[test]
fn a_package_is_unlinked_where_it_still_has_its_link() {
    use crate::automation::op;
    use std::cell::RefCell;

    thread_local! {
        static STUDIO: RefCell<[Value; 2]> = const { RefCell::new([Value::Null, Value::Null]) };
    }
    let linked = |fx: &Fixture| fx.names("Workspace").contains(&"PackageLink".to_string());
    let unlink = |found: Value, live: Value, in_files: bool| {
        let fx = protected_fixture("unlink");
        if !in_files {
            let mut store = fx.read_store("Workspace");
            store.instances.retain(|one| one.name != "PackageLink");
            fx.write_store("Workspace", &store);
        }
        STUDIO.replace([found, live]);
        crate::daemon::TEST_DAEMON.set(Some(|operation, parameters| {
            let [found, live] = STUDIO.with_borrow(Clone::clone);
            match operation {
                op::LUAU => {
                    assert!(parameters["code"].as_str().unwrap().contains("Pkg"));
                    assert_eq!(parameters["changesPlace"], true);
                    found
                }
                op::STUDIO_STATUS => json!({ "liveSync": live }),
                op::LIVE_START => json!({ "ok": true }),
                other => panic!("nothing asks for {other}"),
            }
        }));
        let told = fx.json(&["upl", "Workspace.Pkg", "-r", &fx.path("")]);
        crate::daemon::TEST_DAEMON.set(None);
        (told, linked(&fx))
    };
    let found = |found: Value| json!({ "results": [found] });
    let gone =
        || found(json!({ "found": true, "link": true, "removed": true, "path": "Workspace.Pkg" }));
    let off = || json!({ "running": false });

    let (told, still) = unlink(gone(), off(), true);
    assert_eq!(told.ok()["studio"], "unlinked Workspace.Pkg");
    assert!(!still);
    let (told, still) = unlink(gone(), json!({ "running": true, "mode": "sync" }), true);
    let told = told.ok();
    assert!(
        told["files"]
            .as_str()
            .unwrap()
            .starts_with("Live Sync pulls"),
        "{told}"
    );
    assert!(still);
    let review = json!({ "running": true, "mode": "verify", "resolutionRequired": true });
    let (told, still) = unlink(gone(), review, true);
    let told = told.ok();
    assert!(
        told["liveSync"]
            .as_str()
            .unwrap()
            .starts_with("compared again"),
        "{told}"
    );
    assert!(!still);
    let (told, still) = unlink(gone(), json!({ "running": true, "mode": "verify" }), true);
    assert_eq!(told.ok().get("liveSync"), None);
    assert!(!still);

    // One of the two has no link, or does not have the package.
    let (told, _) = unlink(gone(), off(), false);
    assert_eq!(told.ok()["files"], "already unlinked");
    let (told, still) = unlink(found(json!({ "found": true, "link": false })), off(), true);
    assert_eq!(told.ok()["studio"], "already unlinked");
    assert!(!still);
    let absent = json!({ "found": false, "missing": "Workspace.Pkg" });
    for elsewhere in [
        found(absent.clone()),
        json!({ "daemonRefuses": format!("Shop {}", crate::studio::diagnosis::NOT_OPEN) }),
    ] {
        let (told, still) = unlink(elsewhere, off(), true);
        assert_eq!(told.ok().get("studio"), None);
        assert!(!still);
    }
    for (found, files, refusal) in [
        (found(absent), false, "Workspace.Pkg is missing in Studio"),
        (
            found(json!({ "found": true, "link": true, "removed": false })),
            true,
            "Studio kept",
        ),
        (
            json!({ "daemonRefuses": "The run failed" }),
            true,
            "The run failed",
        ),
    ] {
        let (told, still) = unlink(found, off(), files);
        let told = told.err();
        assert!(told.contains(refusal), "{told}");
        assert_eq!(still, files);
    }
}

#[test]
fn a_model_of_a_running_test_is_asked_from_the_side_that_was_named() {
    let fx = Fixture::new("model-of-play");
    crate::daemon::TEST_DAEMON.set(Some(
        |operation, parameters| json!({ "asked": [operation, parameters] }),
    ));
    let root = fx.path("");
    let asked = |side: &str, file: &str| {
        fx.json(&[
            "mep",
            "Workspace",
            "Map.Tower",
            "-r",
            &root,
            "-o",
            &fx.path(file),
            side,
        ])
    };
    for (side, client) in [("--server", false), ("--client", true)] {
        let asked = asked(side, "map.rbxm").ok();
        assert_eq!(
            asked["asked"],
            json!([
                crate::automation::op::PLAY_MODEL,
                { "path": "Workspace.Map.Tower", "client": client, "output": "<root>/map.rbxm" },
            ])
        );
    }
    assert!(asked("--server", "map.rbxmx").err().contains(".rbxm file"));
    crate::daemon::TEST_DAEMON.set(None);
}

#[test]
fn protected_containers_and_package_links_refuse_structural_edits() {
    let fx = protected_fixture("protected");
    let store = fx.store_arg("Workspace");
    let root = fx.path("");
    let before = fs::read(fx.store("Workspace")).unwrap();
    let err = |args: &[&str]| fx.text(&[&["bs", "-f", &store], args].concat()).err();
    assert_eq!(
        fx.text(&["br", "-f", &store, "Terrain"]).err(),
        "Terrain cannot be removed"
    );
    assert_eq!(
        err(&["Terrain", "-p", "Parent", "--str", "lobby"]),
        "Terrain metadata is read-only"
    );
    assert_eq!(
        err(&["Terrain", "-p", "Name", "--str", "Land"]),
        "Terrain metadata is read-only"
    );
    assert_eq!(
        err(&["Terrain", "-p", "ClassName", "--str", "Folder"]),
        "Terrain is Roblox's own Terrain and stays one"
    );
    assert_eq!(
        fx.text(&[
            "mv",
            "Workspace",
            "-i",
            "terrain",
            "--to-service",
            "ReplicatedStorage",
            "-r",
            &root
        ])
        .err(),
        "Terrain cannot be moved"
    );
    assert_eq!(
        fx.text(&["rm", "Workspace", "-i", "terrain", "-r", &root])
            .err(),
        "Terrain cannot be removed"
    );
    assert_eq!(
        fx.text(&["br", "-f", &store, "Pkg"]).err(),
        "Package-bearing instances cannot be removed; use upl on the package root first"
    );
    assert_eq!(
        fx.text(&["cp", "Workspace", "-i", "Pkg", "-I", "ws", "-r", &root])
            .err(),
        "Package-bearing instances cannot be copied; use upl on the package root first"
    );
    assert_eq!(
        fx.text(&["br", "-f", &store, "-i", "pkglink"]).err(),
        "Package-bearing instances cannot be removed; use upl on the package root first"
    );
    assert_eq!(
        err(&["-i", "pkglink", "-p", "Name", "--str", "X"]),
        "PackageLink instances cannot be edited; use upl on the package root to remove its link"
    );
    assert_eq!(fs::read(fx.store("Workspace")).unwrap(), before);
    assert_eq!(
        fx.both(&["in", "Workspace", "Pkg", "-F", "brief,hpl", "-r", &root]),
        json!({"c": "Model", "cc": 1, "hpl": true, "id": "pkg", "n": "Pkg", "path": "Workspace.Pkg"})
    );
    assert_eq!(
        fx.text(&["bs", "-f", &store, "Pkg", "-p", "Name", "--str", "Renamed"])
            .ok()["name"],
        json!("Renamed")
    );
    assert_eq!(
        fx.text(&["mv", "Workspace", "-i", "pkg", "-I", "lobby", "-r", &root])
            .ok()["pathSegments"],
        json!(["Workspace", "Lobby", "Renamed"])
    );
    assert_eq!(
        fx.text(&[
            "bs",
            "-f",
            &store,
            "Terrain",
            "-p",
            "Decoration",
            "--bool",
            "true"
        ])
        .ok()["property"],
        json!("Decoration")
    );
}

#[test]
fn move_command_reparents_within_and_across_services() {
    let fx = Fixture::new("move-command");
    let root = fx.path("");
    let replicated = fx.store_arg("ReplicatedStorage");
    let store = fx.store_arg("Workspace");
    assert_eq!(
        fx.text(&["mv", "Workspace", "-i", "door", "-I", "cafe", "-r", &root])
            .ok(),
        json!({
            "changedPaths": ["<root>/instances/ReplicatedStorage.renium", STORE],
            "className": "Part",
            "name": "Door",
            "ok": true,
            "pathOrdinals": [1, 1, 1],
            "pathSegments": ["Workspace", "Café ☕", "Door"],
            "property": "Parent",
            "settingsFile": STORE,
            "settingsId": "door",
        })
    );
    assert_eq!(
        fx.text(&["mv", "Workspace.Café ☕.Door", "Workspace", "-r", &root])
            .ok()["pathSegments"],
        json!(["Workspace", "Door"])
    );
    assert_eq!(
        fx.json(&["mv", "Workspace", "Door", "Lobby", "-r", &root])
            .ok()["pathSegments"],
        json!(["Workspace", "Lobby", "Door"])
    );
    let crossed = fx
        .text(&[
            "mv",
            "Workspace.Lobby",
            "-I",
            "ReplicatedStorage.Shared",
            "-r",
            &root,
        ])
        .ok();
    assert_eq!(
        crossed,
        json!({
            "changedPaths": [
                STORE,
                "<root>/src/Workspace/Lobby/Helper.client.luau",
                "<root>/instances/ReplicatedStorage.renium",
                "<root>/src/ReplicatedStorage/Shared/Lobby/Helper.client.luau",
            ],
            "ok": true,
            "path": "ReplicatedStorage.Shared.Lobby",
        })
    );
    assert_eq!(
        fs::read_to_string(
            fx.root
                .join("src/ReplicatedStorage/Shared/Lobby/Helper.client.luau")
        )
        .unwrap(),
        HELPER_SOURCE
    );
    assert!(!fx.exists("src/Workspace/Lobby"));
    let moved_ref = json!({"_type": "Ref", "pathOrdinals": [1, 1, 1, 1], "pathSegments": ["ReplicatedStorage", "Shared", "Lobby", "Door"], "settingsId": "door"});
    assert_eq!(fx.both(&["bg", "-f", &store, "Target", "Value"]), moved_ref);
    assert_eq!(
        fx.both(&["bg", "-f", &replicated, "Link", "Value"]),
        moved_ref
    );
    assert_eq!(
        fx.names("Workspace"),
        ["Workspace", "Spawner", "Target", "Café ☕"]
    );
    let back = fx
        .text(&[
            "mv",
            "ReplicatedStorage",
            "-i",
            "lobby",
            "--to-service",
            "Workspace",
            "-r",
            &root,
        ])
        .ok();
    assert_eq!(back["path"], json!("Workspace.Lobby"));
    assert_eq!(
        fx.both(&["bg", "-f", &replicated, "Link", "Value"]),
        json!({"_type": "Ref", "pathOrdinals": [1, 1, 1], "pathSegments": ["Workspace", "Lobby", "Door"], "settingsId": "door"})
    );
    let no_store = ["mv", "Workspace.Spawner", "-I", "StarterGui.Menu"];
    let no_store = fx.text(&[&no_store[..], &["-r", &root]].concat()).err();
    assert!(no_store.starts_with("StarterGui.Menu is not in StarterGui"));
    assert!(fx.exists("src/Workspace/Spawner.server.luau"));
    fx.text(&[
        "cr",
        "StarterGui",
        "-c",
        "ScreenGui",
        "-n",
        "Menu",
        "-r",
        &root,
    ])
    .ok();
    let into_new = fx
        .text(&[
            "mv",
            "Workspace",
            "-i",
            "spawner",
            "--to-service",
            "StarterGui",
            "-I",
            "Menu",
            "-r",
            &root,
        ])
        .ok();
    assert_eq!(into_new["path"], json!("StarterGui.Menu.Spawner"));
    assert_eq!(
        fs::read_to_string(fx.root.join("src/StarterGui/Menu/Spawner.server.luau")).unwrap(),
        SPAWNER_SOURCE
    );
    assert!(!fx.exists("src/Workspace/Spawner.server.luau"));
    assert_eq!(fx.names("StarterGui"), ["StarterGui", "Menu", "Spawner"]);
    let moves_once = |words: &[&str], now: &[&str]| {
        let line = [&["mv"], words, &["-r", &root]].concat();
        assert_eq!(fx.text(&line).ok()["instances"], json!(now));
        let before = fs::read(fx.store("Workspace")).unwrap();
        fx.text(&line).err();
        assert_eq!(fs::read(fx.store("Workspace")).unwrap(), before);
    };
    let shared = "ReplicatedStorage.Shared";
    for (words, now) in [
        (
            &["Workspace", "Lobby.Door", "Lobby.Border[2]", "Café ☕"][..],
            ["Workspace.Café ☕.Door", "Workspace.Café ☕.Border"],
        ),
        (
            &[
                "Workspace.Café ☕.Door",
                "Workspace.Café ☕.Border",
                "-I",
                shared,
            ],
            [
                "ReplicatedStorage.Shared.Door",
                "ReplicatedStorage.Shared.Border",
            ],
        ),
        (
            &[
                "ReplicatedStorage",
                "Shared.Door",
                "Shared.Border",
                "Workspace.Lobby",
            ],
            ["Workspace.Lobby.Door", "Workspace.Lobby.Border[2]"],
        ),
    ] {
        moves_once(words, &now);
    }
    let itself = "Cannot set Parent to the instance itself or one of its descendants";
    let to_service = "--to-service";
    for (args, told) in [
        (
            &["Lobby.Door"][..],
            "Say where it goes: rbx mv Workspace Lobby.Door -I PARENT",
        ),
        (
            &["Lobby.Dor", "Lobby"],
            "Lobby.Dor is not in Workspace: Workspace.Lobby has no Dor; the closest is Workspace.Lobby.Door",
        ),
        (&["-i", "door", "-I", "door"], itself),
        (&["Lobby", to_service, "Workspace", "-I", "Lobby"], itself),
        (
            &["-i", "ws", "-I", "cafe"],
            "The service root cannot be moved under another instance",
        ),
        (
            &["-i", "ws", to_service, "ReplicatedStorage"],
            "Service roots cannot be moved",
        ),
        (&["-i", "nope", "-I", "cafe"], "nope is not in Workspace"),
        (
            &["Lobby", to_service, "ReplicatedStorage", "-I", "nope"],
            "nope is not in ReplicatedStorage",
        ),
    ] {
        let line = [&["mv", "Workspace"], args, &["-r", &root]].concat();
        let error = fx.text(&line).err();
        assert!(error.starts_with(told), "{args:?}: {error}");
    }
    // What lies in another match goes along with it, and the new parent and
    // what it holds stay.
    let parts = "is:Part or is:Folder";
    for (words, now) in [
        (
            &["Workspace.Lobby", "--where", "is:Part", "-I", "cafe"][..],
            &["Workspace.Café ☕.Border[1-2]", "Workspace.Café ☕.Door"][..],
        ),
        (
            &["Workspace", "Lobby", "--where", parts],
            &["Workspace.Lobby.Café ☕"],
        ),
        (
            &[
                "Workspace.Lobby",
                "--where",
                "Helper or Café* or is:Part",
                "-I",
                shared,
            ],
            &[
                "ReplicatedStorage.Shared.Helper",
                "ReplicatedStorage.Shared.Café ☕",
            ],
        ),
    ] {
        moves_once(words, now);
    }
}

#[test]
fn project_commands_keep_references_from_other_services_current() {
    let fx = outside_reference_fixture("command-refs");
    let root = fx.path("");
    let workspace = fx.store_arg("Workspace");
    let replicated = fx.store_arg("ReplicatedStorage");
    for (store, holder) in [(&workspace, "Target"), (&replicated, "Link")] {
        fx.text(&[
            "bs",
            "-f",
            store,
            holder,
            "-p",
            "Value",
            "--str",
            "ServerScriptService.Tools.Util",
        ])
        .ok();
    }
    let run = |args: &[&str]| {
        fx.text(&[args, &["-r", &root]].concat()).ok();
    };
    // The holder goes into the Workspace folder that shares the target's
    // id; a copy of that folder must not take the reference for one to the
    // copied folder.
    run(&["mv", "Workspace", "-i", "target", "-I", "editor:2"]);
    run(&["cp", "Workspace", "-i", "editor:2", "-I", "lobby"]);
    let held = || {
        [
            fx.both(&["bg", "-f", &workspace, "Clash.Target", "Value"]),
            fx.both(&["bg", "-f", &workspace, "Lobby.Clash.Target", "Value"]),
            fx.both(&["bg", "-f", &replicated, "Link", "Value"]),
        ]
    };
    let all = |reference: Value| [reference.clone(), reference.clone(), reference];
    assert_eq!(
        held(),
        all(outside_reference(
            &["ServerScriptService", "Tools", "Util"],
            &[1, 1, 1],
            "editor:2"
        ))
    );
    run(&["rn", "ServerScriptService.Tools.Util", "Helper"]);
    assert_eq!(
        held(),
        all(outside_reference(
            &["ServerScriptService", "Tools", "Helper"],
            &[1, 1, 1],
            "editor:2"
        ))
    );
    run(&[
        "mv",
        "ServerScriptService",
        "Tools.Helper",
        "ServerScriptService",
    ]);
    assert_eq!(
        held(),
        all(outside_reference(
            &["ServerScriptService", "Helper"],
            &[1, 1],
            "editor:2"
        ))
    );
    // Workspace has an instance with the id editor:2, so the moved instance
    // takes a new one there.
    run(&[
        "mv",
        "ServerScriptService",
        "-i",
        "Helper",
        "--to-service",
        "Workspace",
        "-I",
        "lobby",
    ]);
    let moved = fx.read_store("Workspace");
    let helper = moved
        .instances
        .iter()
        .find(|instance| instance.name == "Helper" && instance.class_name == "Folder")
        .unwrap();
    assert_ne!(helper.settings_id, "editor:2");
    assert_eq!(
        held(),
        all(outside_reference(
            &["Workspace", "Lobby", "Helper"],
            &[1, 1, 2],
            &helper.settings_id
        ))
    );
    run(&["rm", "Workspace", "Lobby.Helper[2]"]);
    assert_eq!(held(), all(json!({"_type": "Ref"})));
}

#[test]
fn store_edits_refuse_changes_inside_a_read_only_link() {
    let fx = Fixture::new("store-read-only-link");
    crate::tests::support::write_packed_link_project(&fx.root);
    let store = fx.store_arg("ReplicatedStorage");
    let root = fx.path("");
    fx.text(&["ba", "-f", &store, "-n", "Other", "-c", "Folder"])
        .ok();
    let before = fs::read(fx.store("ReplicatedStorage")).unwrap();
    let refusal = "Cannot edit read-only link \"shared\" at ReplicatedStorage.Shared. Use --override-packages to replace it intentionally.";
    let edits: [&[&str]; 5] = [
        &["bss", "-f", &store, "Shared.Util", "--str", "return 2"],
        &[
            "ba", "-f", &store, "-n", "Extra", "-c", "Folder", "-I", "Shared",
        ],
        &[
            "cp",
            "ReplicatedStorage",
            "-i",
            "Shared.Util",
            "-I",
            "Shared",
            "-r",
            &root,
        ],
        &["br", "-f", &store, "Shared.Util"],
        &[
            "bs", "-f", &store, "Other", "-p", "Parent", "--str", "editor:1",
        ],
    ];
    for edit in edits {
        assert_eq!(fx.text(edit).err(), refusal, "{edit:?}");
    }
    for (label, op) in [
        (
            "add",
            r#"{"parent":"ReplicatedStorage.Shared","name":"Extra","class":"Folder"}"#,
        ),
        (
            "clone",
            r#"{"op":"clone","path":"ReplicatedStorage.Shared.Util","name":"Copy"}"#,
        ),
        (
            "remove",
            r#"{"op":"remove","path":"ReplicatedStorage.Shared.Util"}"#,
        ),
        (
            "move",
            r#"{"op":"move","path":"ReplicatedStorage.Other","parent":"ReplicatedStorage.Shared"}"#,
        ),
    ] {
        assert_eq!(
            run_batch(&fx, &format!("[{op}]")).unwrap_err(),
            format!("Batch op 0 ({label}): {refusal}")
        );
    }
    assert_eq!(fs::read(fx.store("ReplicatedStorage")).unwrap(), before);
    assert!(!fx.exists("src/ReplicatedStorage/Shared/Util.luau"));
    for edit in edits {
        fx.text(&[edit, &["--override-packages"]].concat()).ok();
    }
    assert_eq!(
        fx.names("ReplicatedStorage"),
        ["ReplicatedStorage", "Shared", "Extra", "Util Copy", "Other"]
    );
    let ops = crate::bytecode::add_batch::parse_batch_ops(
        r#"[{"op":"remove","path":"ReplicatedStorage.Shared.Other"}]"#,
    )
    .unwrap();
    crate::bytecode::add_batch::apply_store_batch(
        ops,
        &|service| Ok((fx.store(service), service.to_string())),
        crate::bytecode::ScriptFiles::TakenIn,
        &crate::bytecode::target::MappedStores::default(),
        false,
        true,
    )
    .unwrap();
    assert_eq!(
        fx.names("ReplicatedStorage"),
        ["ReplicatedStorage", "Shared", "Extra", "Util Copy"]
    );
}

#[test]
fn a_model_with_a_linked_package_comes_in_whole_without_the_link() {
    use rbx_dom_weak::{InstanceBuilder, WeakDom};

    let fx = Fixture::new("model-package-link");
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let named = |class: &str, name: &str| InstanceBuilder::new(class).with_name(name);
    let gear = named("Model", "Gear")
        .with_child(named("PackageLink", "PackageLink"))
        .with_child(named("Part", "Handle"));
    dom.insert(
        dom.root_ref(),
        named("Model", "Kit")
            .with_child(named("Part", "Base"))
            .with_child(gear),
    );
    let file = fx.root.join("kit.rbxm");
    write_model_file(&file, &dom);
    let file = file.to_string_lossy();
    let told = fx.json(&["mip", "Workspace", "-m", &file, "-r", &fx.path("")]);
    let told = told.ok().to_string();
    assert!(told.to_lowercase().contains("link"), "{told}");
    let document = fx.read_store("Workspace");
    let parent = |name: &str| {
        let mut held = document.instances.iter();
        let held = held.find(|instance| instance.name == name).unwrap();
        document.instances[held.parent_index.unwrap()].name.as_str()
    };
    assert_eq!(
        ["Base", "Gear", "Handle"].map(parent),
        ["Kit", "Kit", "Gear"]
    );
    let classes = document.instances.iter().map(|held| &*held.class_name);
    assert!(classes.into_iter().all(|class| class != "PackageLink"));
}

#[test]
fn an_imported_model_is_edited_under_one_name_per_value() {
    use rbx_dom_weak::types::{CFrame, Color3uint8, Matrix3, Variant, Vector3};
    use rbx_dom_weak::{InstanceBuilder, WeakDom};

    let fx = Fixture::new("model-names");
    let root = fx.path("");
    let at = |x, y| CFrame::new(Vector3::new(x, y, 0.0), Matrix3::identity());
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let tree = InstanceBuilder::new("Model").with_name("Tree");
    let tree = tree.with_property(
        "WorldPivotData",
        Variant::OptionalCFrame(Some(at(4.0, 1.0))),
    );
    let tree = dom.insert(dom.root_ref(), tree);
    let trunk = InstanceBuilder::new("Part").with_name("Trunk");
    let trunk = trunk.with_property("CFrame", at(4.0, 3.0));
    let trunk = trunk.with_property("Color3uint8", Color3uint8::new(1, 2, 3));
    dom.insert(
        tree,
        trunk.with_property("size", Vector3::new(1.0, 4.0, 1.0)),
    );
    let file = fx.root.join("tree.rbxm");
    write_model_file(&file, &dom);
    let file = file.to_string_lossy();
    fx.text(&["mip", "Workspace", "-m", &file, "-r", &root])
        .ok();
    let store = fx.store_arg("Workspace");
    let bs = |target: &str, values: &[&str]| {
        let values = values.iter().flat_map(|value| ["-p", *value]);
        let start = ["bs", store.as_str(), target];
        fx.json(&start.into_iter().chain(values).collect::<Vec<_>>())
            .ok()
    };
    bs("Tree", &["Position=0,30,0"]);
    bs("Tree.Trunk", &["Color=#ff8800", "Size=2,4,2"]);
    let mut document = fx.read_store("Workspace");
    crate::settings::equivalence::canonicalize_instances(&mut document.instances).unwrap();
    let place = |name: &str, property: &str| {
        let mut held = document.instances.iter();
        let held = held.find(|instance| instance.name == name).unwrap();
        held.properties[property]["components"].as_array().unwrap()[..2].to_vec()
    };
    assert_eq!(place("Tree", "WorldPivot"), [json!(0.0), json!(30.0)]);
    assert_eq!(place("Trunk", "CFrame"), [json!(0.0), json!(32.0)]);
}

#[test]
fn a_csv_file_fills_a_localization_table_and_the_rest_is_listed() {
    let fx = Fixture::new("localization");
    let (root, project) = (fx.path(""), fx.path("renium.project.jsonc"));
    let shown = |id: &str, class: &str, parent, text: &str| {
        let instance = settings_instance(id, id, class, Some(parent));
        with_values(instance, &[("Text", json!(text))], &[])
    };
    let off = settings_instance("Names", "Names", "Frame", Some(1));
    fx.write_store(
        "StarterGui",
        &settings_document(vec![
            settings_instance("gui", "StarterGui", "StarterGui", None),
            settings_instance("menu", "Menu", "ScreenGui", Some(0)),
            shown("Title", "TextLabel", 1, "Shop"),
            shown("Day1", "TextLabel", 1, "Day 1"),
            shown("Day2", "TextLabel", 1, "Day 2"),
            shown("Search", "TextBox", 1, "typed by the player"),
            with_values(off, &[("AutoLocalize", json!(false))], &[]),
            shown("Owner", "TextLabel", 6, "Wheat Farm"),
        ]),
    );
    let source = "label.Text = `You won {prize.Value} coins\\nand more`\n";
    fx.write_source("ReplicatedStorage", 2, source);
    let untranslated = || {
        let found = fx
            .json(&["sg", "--untranslated", "--project", &project])
            .ok();
        let hits = found["results"].as_array().unwrap().iter();
        let hits = hits.flat_map(|result| result["hits"].as_array().unwrap());
        let texts = hits.map(|hit| hit["text"].as_str().unwrap().to_string());
        let texts = texts.collect::<Vec<_>>();
        (texts, found["note"].as_str().unwrap().to_string())
    };
    let (texts, note) = untranslated();
    assert_eq!(
        texts,
        ["Shop", "Day {1}", "You won {prize} coins\\nand more"]
    );
    assert!(note.contains("1 left out: AutoLocalize is off"), "{note}");

    let file = fx.root.join("Texts.csv");
    let import = |csv: &str| {
        fs::write(&file, csv).unwrap();
        let file = file.to_string_lossy();
        fx.json(&["mip", "LocalizationService", "-m", &file, "-r", &root])
    };
    let first = import("Source,de,ar\nShop,Laden,متجر\nDay {n},Tag {n},\n").ok();
    assert_eq!(first["path"], "LocalizationService.Texts");
    assert_eq!(first["notes"], json!(["ar lacks 1: Day {n}"]));
    let second = import("Source,ar\nDay {n},اليوم {n}\n").ok();
    assert_eq!(
        (&second["texts"], &second["notes"]),
        (&json!(2), &json!([]))
    );
    assert_eq!(untranslated().0, ["You won {prize} coins\\nand more"]);
    let out = fx.path("out.csv");
    for (before, written) in [
        (
            "",
            "Key,Source,Context,Example,ar,de\n,Shop,,,متجر,Laden\n,Day {n},,,اليوم {n},Tag {n}\n",
        ),
        (
            "\u{feff}Source,de,Location\nDay {n},,Hud\nGone,Weg,\n",
            "\u{feff}Source,de,Location,ar\nDay {n},Tag {n},Hud,اليوم {n}\nShop,Laden,,متجر\n",
        ),
    ] {
        fs::write(&out, before).unwrap();
        fx.json(&["mep", "LocalizationService.Texts", "-o", &out, "-r", &root])
            .ok();
        assert_eq!(fs::read_to_string(&out).unwrap(), written);
    }
}

#[test]
fn model_import_and_export_commands_use_project_targets() {
    let fx = Fixture::new("model-commands");
    let root = fx.path("");
    let kit = fx.root.join("kit.rbxm");
    write_model_file(&kit, &sample_model_dom());
    let kit_xml = fx.root.join("kit.rbxmx");
    write_model_file(&kit_xml, &sample_model_dom());
    let imported = fx
        .text(&[
            "mip",
            "Workspace",
            "-I",
            "cafe",
            "--model",
            &kit.to_string_lossy(),
            "-r",
            &root,
        ])
        .ok();
    assert_eq!(
        imported,
        json!({
            "changedPaths": [STORE, "<root>/src/Workspace/Café ☕/Kit/Setup.luau"],
            "imported": ["Workspace.Café ☕.Kit"],
            "instances": 4,
            "model": "<root>/kit.rbxm",
            "ok": true,
            "rootSettingsIds": ["editor:9"],
            "service": "Workspace",
            "settingsFile": STORE,
            "settingsIds": ["editor:9", "editor:a", "editor:b", "editor:c"],
            "sourceWrites": [{"path": "<root>/src/Workspace/Café ☕/Kit/Setup.luau", "settingsId": "editor:b"}],
        })
    );
    assert_eq!(
        fs::read_to_string(fx.root.join("src/Workspace/Café ☕/Kit/Setup.luau")).unwrap(),
        "return { kit = true }\n"
    );
    assert_eq!(
        fx.both(&[
            "in",
            "Workspace",
            "Café ☕.Kit.Primary",
            "-F",
            "props",
            "-r",
            &root
        ]),
        json!({"props": {"Value": {"_type": "Ref", "pathOrdinals": [1, 1, 1, 1], "pathSegments": ["Workspace", "Café ☕", "Kit", "Base"], "settingsId": "editor:a"}}})
    );
    let xml = fx
        .json(&[
            "mip",
            "Workspace",
            "-I",
            "Café ☕",
            "--model",
            &kit_xml.to_string_lossy(),
            "-r",
            &root,
        ])
        .ok();
    assert_eq!(
        xml["sourceWrites"][0]["path"],
        json!("<root>/src/Workspace/Café ☕/Kit Copy/Setup.luau")
    );
    let out = fx.root.join("out.rbxm");
    assert_eq!(
        fx.text(&[
            "mep",
            "Workspace",
            "-i",
            "cafe",
            "-o",
            &out.to_string_lossy(),
            "-r",
            &root
        ])
        .ok(),
        json!({"format": "rbxm", "instances": 9, "ok": true, "output": "<root>/out.rbxm", "rootSettingsIds": ["cafe"], "service": "Workspace", "settingsFile": STORE})
    );
    let out_xml = fx.root.join("out.rbxmx");
    assert_eq!(
        fx.json(&[
            "mep",
            "Workspace",
            "-i",
            "Café ☕.Kit",
            "-o",
            &out_xml.to_string_lossy(),
            "-r",
            &root
        ])
        .ok(),
        json!({"format": "rbxmx", "instances": 4, "ok": true, "output": "<root>/out.rbxmx", "rootSettingsIds": ["editor:9"], "service": "Workspace", "settingsFile": STORE})
    );
    let view = run_at(
        &fx.root,
        CaptureMode::Json,
        &["v", &out_xml.to_string_lossy(), "--json"],
    )
    .ok();
    assert_eq!(view["roots"][0]["name"], json!("Kit"));
    assert_eq!(
        view["roots"][0]["children"][1]["source"],
        json!("return { kit = true }\n")
    );
    let out_txt = fx.root.join("out.txt");
    assert_eq!(
        fx.text(&[
            "mep",
            "Workspace",
            "-i",
            "cafe",
            "-o",
            &out_txt.to_string_lossy(),
            "--format",
            "rbxmx",
            "-r",
            &root
        ])
        .ok()["format"],
        json!("rbxmx")
    );
    let (out, kit_text) = (out.to_string_lossy(), kit.to_string_lossy());
    let (txt, no_file) = (out_txt.to_string_lossy(), fx.path("nope.rbxm"));
    let format = "Invalid model format \"txt\". Use rbxm or rbxmx.";
    for (args, told) in [
        (&["mep", "Workspace", "-i", "cafe", "-o", &txt][..], format),
        (
            &["mep", "Workspace", "-i", "nope", "-o", &out],
            "nope is not in Workspace",
        ),
        (
            &["mep", "Workspace", "Border", "-o", &out],
            "Border names 2 instances: Workspace.Lobby.Border[1], ",
        ),
        (
            &["mep", "StarterPack", "-i", "x", "-o", &out],
            "StarterPack has no instances in the project files",
        ),
        (
            &["mip", "Workspace", "-I", "nope", "--model", &kit_text],
            "nope is not in Workspace",
        ),
        (&["mip", "Workspace", "-I", "cafe", "--model", &txt], format),
        (
            &["mip", "Workspace", "-I", "cafe", "--model", &no_file],
            "Failed to read",
        ),
    ] {
        let error = fx.text(&[args, &["-r", &root]].concat()).err();
        assert!(error.starts_with(told), "{args:?}: {error}");
    }
    let menu = fx
        .text(&[
            "cr",
            "StarterGui",
            "-c",
            "ScreenGui",
            "-n",
            "Menu",
            "-r",
            &root,
        ])
        .ok();
    assert_eq!(menu["ok"], true);
    assert_eq!(
        fx.text(&["mip", "StarterGui.Menu", "--model", &kit_text, "-r", &root])
            .ok()["rootSettingsIds"],
        json!(["editor:2"])
    );
}

#[test]
fn pushed_edits_reach_the_same_named_sibling_the_store_names() {
    use crate::bytecode::edit::{
        LUAU_AT, ReadBack, destroy_luau, read_back_luau, read_back_verifies,
    };

    let which = ReadBack {
        attributes: vec!["Which".to_string()],
        ..ReadBack::default()
    };

    let place = mock_place();
    let removed = run_chunk(&place, destroy_luau(&[border(2)], None));
    assert_eq!(removed["destroyed"].as_f64(), Some(1.0), "{removed}");
    assert_eq!(
        children_in(&place, "Workspace.Borders"),
        "Border:first,Border:third"
    );

    let place = mock_place();
    run_chunk(&place, destroy_luau(&[border(1), border(2)], None));
    assert_eq!(children_in(&place, "Workspace.Borders"), "Border:third");

    let place = mock_place();
    let known = r#"function storedInstance(service, id) if id == "b1" then return at({{"Workspace", "Borders", "Border"}, {1, 1, 3}}) end end"#;
    place.load(format!("{LUAU_AT} {known}")).exec().unwrap();
    let mut first = border(1);
    first.settings_id = Some("b1".to_string());
    run_chunk(&place, destroy_luau(std::slice::from_ref(&first), None));
    assert_eq!(
        children_in(&place, "Workspace.Borders"),
        "Border:first,Border:second"
    );

    waits_for_what_studio_renamed(first, &which);

    let place = mock_place();
    let renames = StudioPrep {
        paths: vec![border(1), border(2)],
        renames: vec![(0, "Edge".to_string()), (1, "Mid".to_string())],
        ..Default::default()
    };
    let mut now = border(1);
    now.path_segments[2] = "Mid".to_string();
    let renames = StudioChunk {
        read_back: Some(read_back_luau(&[now], &which)),
        ..renames.luau()
    };
    let renamed = run_chunk(&place, renames);
    assert_eq!(renamed["renamed"].as_f64(), Some(2.0), "{renamed}");
    let read = &renamed["readBack"][0];
    assert_eq!(read["path"], json!("Workspace.Borders.Mid"), "{renamed}");
    assert_eq!(read["@Which"], json!("second"), "{renamed}");
    assert_eq!(
        children_in(&place, "Workspace.Borders"),
        "Edge:first,Mid:second,Border:third"
    );
    let absent = run_chunk(&place, destroy_luau(&[border(2)], None));
    assert_eq!(absent["destroyed"].as_f64(), Some(0.0), "{absent}");
    assert_eq!(absent["missing"], json!(["Workspace.Borders.Border[2]"]));
    assert_eq!(
        children_in(&place, "Workspace.Borders"),
        "Edge:first,Mid:second,Border:third"
    );

    let place = mock_place();
    let rows = run_in(&place, &read_back_luau(&[border(3), border(4)], &which));
    assert_eq!(rows[0]["@Which"], json!("third"), "{rows}");
    assert_eq!(rows[0]["path"], json!("Workspace.Borders.Border"));
    assert_eq!(
        rows[1],
        json!({"missing": true, "path": "Workspace.Borders.Border[4]"})
    );

    let stored = store_path(&["ServerStorage", "Item"], &[1, 1]);
    let rows = run_in(
        &place,
        &read_back_luau(std::slice::from_ref(&stored), &which),
    );
    assert_eq!(rows[0]["path"], json!("ServerStorage.Item"), "{rows}");
    let mut item = settings_instance("item", "Item", "Folder", Some(0));
    item.attributes.insert("Which".into(), json!("stored"));
    assert_eq!(
        read_back_verifies(&rows[0], (&stored.path_segments, [true; 2]), &item, &which),
        Some(true)
    );
    let removed = run_chunk(&place, destroy_luau(&[stored], None));
    assert_eq!(removed["destroyed"].as_f64(), Some(1.0), "{removed}");
    assert_eq!(children_in(&place, "Vault"), "");

    let place = mock_place();
    let borders = store_path(&["Workspace", "Borders"], &[1, 1]);
    let removed = run_chunk(&place, destroy_luau(&[borders], Some(&[])));
    assert_eq!(removed["destroyed"].as_f64(), Some(1.0), "{removed}");
    assert_eq!(
        children_in(&place, "Workspace"),
        "Spare:-,Border:first,Border:second,Border:third"
    );
}

/// Nothing changes before it is known where Studio, which renamed it, has the
/// instance `first` of the store.
fn waits_for_what_studio_renamed(
    first: crate::editor::types::EditorInstancePath,
    which: &crate::bytecode::edit::ReadBack,
) {
    use crate::bytecode::edit::{
        LUAU_AT, Standing, StudioChunk, destroy_luau, read_back_luau, read_back_verifies,
    };

    let place = mock_place();
    let renamed = r#"local third = at({{"Workspace", "Borders", "Border"}, {1, 1, 3}}) third.Name = "Own" function storedInstance(service, id) return if id == "b1" then third else nil end"#;
    place.load(format!("{LUAU_AT} {renamed}")).exec().unwrap();
    let renames = StudioPrep {
        paths: vec![border(1), first.clone()],
        renames: vec![(0, "Edge".to_string()), (1, "Mid".to_string())],
        ..Default::default()
    };
    for chunk in [
        destroy_luau(&[border(1), first.clone()], None),
        renames.luau(),
    ] {
        let placed = Standing::All;
        let answer = run_chunk(&place, StudioChunk { placed, ..chunk });
        assert_eq!(answer, json!({"lost": [["Workspace", "b1"]]}));
        assert_eq!(
            children_in(&place, "Workspace.Borders"),
            "Border:first,Border:second,Own:third"
        );
    }
    let rows = run_in(&place, &read_back_luau(&[first], which));
    assert_eq!(rows[0]["@Which"], json!("third"), "{rows}");
    assert_eq!(rows[0]["path"], json!("Workspace.Borders.Own"));
    let mut third = settings_instance("b1", "Border", "Folder", Some(1));
    third.attributes.insert("Which".into(), json!("third"));
    for (name, places, verified) in [
        ("Border", [false, false], Some(true)),
        ("Border", [true, false], Some(false)),
        ("Own", [true, false], Some(true)),
        ("Own", [true, true], None),
    ] {
        let path = ["Workspace", "Elsewhere", name].map(String::from);
        let told = read_back_verifies(&rows[0], (&path, places), &third, which);
        assert_eq!(told, verified, "{name} {places:?}");
    }
    // One found by its place of the last sync is known by its id afterwards.
    let place = mock_place();
    let known = "local known = {} function storedInstance(service, id, inst) known[id] = inst or known[id] return known[id] end";
    place.load(known).exec().unwrap();
    let mut third = border(3);
    third.settings_id = Some("b1".to_string());
    let renames = StudioPrep {
        paths: vec![third.clone()],
        renames: vec![(0, "Mid".to_string())],
        ..Default::default()
    };
    let placed = Standing::Of(["b1".to_string()].into());
    run_chunk(
        &place,
        StudioChunk {
            placed,
            ..renames.luau()
        },
    );
    let rows = run_in(&place, &read_back_luau(&[third], which));
    assert_eq!(rows[0]["path"], json!("Workspace.Borders.Mid"), "{rows}");
}

#[test]
fn pushed_moves_take_the_same_named_sibling_the_store_names() {
    let spare = store_path(&["Workspace", "Spare"], &[1, 1]);
    let item = store_path(&["ServerStorage", "Item"], &[1, 1]);
    let place = mock_place();
    let prep = StudioPrep {
        paths: vec![border(1), border(2), border(3), spare, item],
        renames: vec![(2, "Last".to_string())],
        moves: vec![(0, 3), (4, 3)],
        destroys: vec![1],
        ..Default::default()
    };
    let outcome = run_chunk(&place, prep.luau());
    assert_eq!(outcome["renamed"].as_f64(), Some(1.0), "{outcome}");
    assert_eq!(outcome["moved"].as_f64(), Some(2.0), "{outcome}");
    assert_eq!(outcome["destroyed"].as_f64(), Some(1.0), "{outcome}");
    assert_eq!(children_in(&place, "Workspace.Borders"), "Last:third");
    assert_eq!(
        children_in(&place, "Workspace.Spare"),
        "Border:first,Item:stored"
    );
    assert_eq!(children_in(&place, "Vault"), "");
    run_chunk(&place, StudioPrep::luau_putting_back(&[1]));
    assert_eq!(
        children_in(&place, "Workspace.Borders"),
        "Last:third,Border:second"
    );
    let kept = "local own = _G.reniumRemoved _G.reniumRemoved = {} later() \
                local others = _G.reniumRemoved ~= nil _G.reniumRemoved = own later() \
                return { others, _G.reniumRemoved ~= nil }";
    assert_eq!(run_in(&place, kept), json!([true, false]));
}

fn borders_document() -> SettingsBytecode {
    let mut instances = vec![
        settings_instance("ws", "Workspace", "Workspace", None),
        settings_instance("borders", "Borders", "Folder", Some(0)),
    ];
    for id in ["first", "second", "third"] {
        instances.push(settings_instance(id, "Border", "Folder", Some(1)));
    }
    instances.push(settings_instance("spare", "Spare", "Folder", Some(0)));
    settings_document(instances)
}

fn pushed_edit(edit: impl Fn(&mut SettingsBytecode)) -> (Value, mlua::Lua, SettingsBytecode) {
    let before = borders_document();
    let mut after = before.clone();
    edit(&mut after);
    crate::settings::instance::order_reparented_instances_last(&mut after, &before);
    let changed = ChangedStore::alone(Path::new("Workspace.renium"), &before, &after);
    let prep = StudioPrep::between(&[changed]);
    let place = mock_place();
    (run_chunk(&place, prep.luau()), place, after)
}

#[test]
fn a_store_edit_moves_and_renames_the_rows_it_changed() {
    let (outcome, place, after) = pushed_edit(|after| {
        after.instances[4].parent_index = Some(5);
        after.instances[2].parent_index = Some(5);
        after.instances[3].name = "Mid".to_string();
    });
    assert_eq!(outcome["moved"].as_f64(), Some(2.0), "{outcome}");
    assert_eq!(outcome["renamed"].as_f64(), Some(1.0), "{outcome}");
    assert_eq!(children_in(&place, "Workspace.Borders"), "Mid:second");
    assert_eq!(
        children_in(&place, "Workspace.Spare"),
        "Border:first,Border:third"
    );
    let under_spare = after
        .instances
        .iter()
        .filter(|instance| {
            instance
                .parent_index
                .is_some_and(|parent| after.instances[parent].settings_id == "spare")
        })
        .map(|instance| instance.settings_id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(under_spare, ["first", "third"]);

    let (outcome, place, _) = pushed_edit(|after| after.instances[1].parent_index = Some(5));
    assert_eq!(outcome["moved"].as_f64(), Some(1.0), "{outcome}");
    assert_eq!(children_in(&place, "Workspace"), "Spare:-");
    assert_eq!(
        children_in(&place, "Workspace.Spare.Borders"),
        "Border:first,Border:second,Border:third"
    );

    // A parent goes below its own child, and with it one that stood below
    // that parent goes below another.
    let (outcome, place, _) = pushed_edit(|after| {
        after.instances[1].parent_index = Some(3);
        after.instances[3].parent_index = Some(0);
        after.instances[2].parent_index = Some(5);
        after.instances[5].parent_index = Some(1);
        after.instances[3].name = "Mid".to_string();
    });
    assert_eq!(outcome["moved"].as_f64(), Some(4.0), "{outcome}");
    assert_eq!(children_in(&place, "Workspace"), "Mid:second");
    assert_eq!(children_in(&place, "Workspace.Mid"), "Borders:-");
    assert_eq!(
        children_in(&place, "Workspace.Mid.Borders"),
        "Border:third,Spare:-"
    );
    assert_eq!(
        children_in(&place, "Workspace.Mid.Borders.Spare"),
        "Border:first"
    );
}

#[test]
fn a_store_edit_moves_rows_into_parents_it_creates() {
    let (outcome, place, _) = pushed_edit(|after| {
        after.instances.extend([
            settings_instance("list", "Borders", "ScrollingFrame", Some(0)),
            settings_instance("inner", "Inner", "Model", Some(6)),
        ]);
        after.instances[2].parent_index = Some(6);
        after.instances[3].parent_index = Some(7);
        after.instances[4].parent_index = Some(6);
        crate::settings::instance::remove_instances_at_indices(after, &[1], true).unwrap();
    });
    for (count, expected) in [("created", 2.0), ("moved", 3.0), ("destroyed", 1.0)] {
        assert_eq!(outcome[count].as_f64(), Some(expected), "{outcome}");
    }
    assert_eq!(children_in(&place, "Workspace"), "Spare:-,Borders:-");
    assert_eq!(
        children_in(&place, "Workspace.Borders"),
        "Border:first,Border:third,Inner:-"
    );
    assert_eq!(
        children_in(&place, "Workspace.Borders.Inner"),
        "Border:second"
    );
    assert_eq!(
        run_in(
            &place,
            "return game:FindFirstChild('Workspace'):FindFirstChild('Borders').ClassName"
        ),
        json!("ScrollingFrame")
    );

    let (outcome, place, _) = pushed_edit(|after| {
        for id in ["empty row", "full row"] {
            let row = settings_instance(id, "Row", "Folder", Some(0));
            after.instances.push(row);
        }
        after.instances[2].parent_index = Some(7);
    });
    assert_eq!(outcome["created"].as_f64(), Some(2.0), "{outcome}");
    assert_eq!(
        run_in(
            &place,
            "local held = {} for _, child in game:FindFirstChild('Workspace'):GetChildren() do if child.Name == 'Row' then table.insert(held, #child:GetChildren()) end end return table.concat(held, ',')"
        ),
        json!("0,1")
    );
}

#[test]
fn a_move_studio_cannot_make_changes_nothing() {
    let place = mock_place();
    let nothing_to_move = StudioPrep {
        paths: vec![
            store_path(&["Workspace"], &[1]),
            border(4),
            store_path(&["Workspace", "List"], &[1, 1]),
        ],
        creates: vec![(2, "Folder".to_string())],
        moves: vec![(2, 0), (1, 2)],
        ..Default::default()
    };
    let outcome = run_chunk(&place, nothing_to_move.luau());
    assert_eq!(outcome["missing"], json!(["Workspace.Borders.Border[4]"]));
    assert_eq!(children_in(&place, "Workspace"), "Borders:-,Spare:-");

    for (class, refused) in [
        (
            "Folder",
            "Studio does not have Workspace.Absent, so push it first",
        ),
        ("Workspace", "Studio cannot create a Workspace"),
    ] {
        let place = mock_place();
        let prep = StudioPrep {
            paths: vec![
                border(1),
                store_path(&["Workspace", "Absent"], &[1, 1]),
                border(2),
                store_path(&["Workspace", "Absent", "List"], &[1, 1, 1]),
            ],
            creates: vec![(3, class.to_string())],
            renames: vec![(2, "Edge".to_string())],
            moves: vec![(3, 1), (0, 3)],
            ..Default::default()
        };
        assert_eq!(
            run_chunk(&place, prep.luau()),
            json!({ "refused": refused })
        );
        assert_eq!(
            children_in(&place, "Workspace.Borders"),
            "Border:first,Border:second,Border:third"
        );
    }
}

#[test]
fn a_pushed_removal_keeps_descendants_in_the_store_order() {
    let (stored, live) = removal_keeps(
        &[
            ("a", "A", 0),
            ("in-a", "Border", 1),
            ("b", "B", 0),
            ("in-b", "Border", 3),
        ],
        "local ws = game:FindFirstChild('Workspace') local a = new('A', ws) new('Border', a, 'in-a') local b = new('B', ws) new('Border', b, 'in-b')",
        &[3, 1],
    );
    assert_eq!(stored, ["in-a", "in-b"]);
    assert_eq!(live, "Borders:-,Spare:-,Border:in-a,Border:in-b");

    let (stored, live) = removal_keeps(
        &[
            ("p", "P", 0),
            ("c", "C", 1),
            ("deep", "Border", 2),
            ("shallow", "Border", 1),
        ],
        "local p = new('P', game:FindFirstChild('Workspace')) local c = new('C', p) new('Border', c, 'deep') new('Border', p, 'shallow') new('Extra', c, 'unknown')",
        &[1, 2],
    );
    assert_eq!(stored, ["deep", "shallow"]);
    assert_eq!(
        live,
        "Borders:-,Spare:-,Border:deep,Border:shallow,Extra:unknown"
    );
}

#[test]
fn a_store_edit_prepares_studio_for_its_own_renames_and_moves_only() {
    use crate::bytecode::set_property_outcome;
    use crate::cli::BytecodeSetPropertyArgs;

    let fx = Fixture::new("edit-studio-prep");
    fx.write_store("Workspace", &borders_document());
    let store = fx.store_arg("Workspace");
    let prep = |edit: &[&str]| {
        let args = [&["bs", "-f", &store], edit].concat();
        set_property_outcome(BytecodeSetPropertyArgs::try_parse_from(args).unwrap())
            .unwrap()
            .1
    };
    let paths = |prep: &crate::bytecode::add_batch::StudioPrep| {
        prep.paths
            .iter()
            .map(|path| (path.path_segments.join("."), path.path_ordinals.clone()))
            .collect::<Vec<_>>()
    };
    let place = mock_place();

    let moved = prep(&["-i", "second", "-p", "Parent", "--str", "spare"]);
    assert_eq!(
        paths(&moved),
        [
            ("Workspace.Borders.Border".to_string(), vec![1, 1, 2]),
            ("Workspace.Spare".to_string(), vec![1, 1]),
        ]
    );
    assert_eq!(moved.moves, [(0, 1)]);
    assert!(moved.renames.is_empty() && moved.destroys.is_empty());
    let outcome = run_chunk(&place, moved.luau());
    assert_eq!(outcome["moved"].as_f64(), Some(1.0), "{outcome}");

    let renamed = prep(&["-i", "third", "-p", "Name", "--str", "Last"]);
    assert_eq!(
        paths(&renamed),
        [("Workspace.Borders.Border".to_string(), vec![1, 1, 2])]
    );
    assert_eq!(renamed.renames, [(0, "Last".to_string())]);
    assert!(renamed.moves.is_empty() && renamed.destroys.is_empty());
    let outcome = run_chunk(&place, renamed.luau());
    assert_eq!(outcome["renamed"].as_f64(), Some(1.0), "{outcome}");
    assert_eq!(
        children_in(&place, "Workspace.Borders"),
        "Border:first,Last:third"
    );
    assert_eq!(children_in(&place, "Workspace.Spare"), "Border:second");

    assert!(prep(&["-i", "first", "-p", "Archivable", "-j", "false"]).is_empty());

    thread_local! {
        static SENT: std::cell::RefCell<Vec<Value>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    crate::daemon::TEST_DAEMON.set(Some(|_, parameters| {
        let done = run_chunk(&mock_place(), StudioChunk::of(parameters).unwrap());
        SENT.with_borrow_mut(|sent| sent.push(done["renamed"].clone()));
        json!({"results": [done]})
    }));
    for (target, name) in [("first", "Name=Gate"), ("Workspace.Spare", "Name=Hall")] {
        fx.text(&["bs", "-f", &store, "-i", target, "-p", name, "--push"]);
        assert_eq!(SENT.take(), [json!(1)], "{target}");
    }
    crate::daemon::TEST_DAEMON.set(None);
}

#[test]
fn a_push_of_an_instance_takes_the_files_of_the_scripts_it_holds() {
    let fx = Fixture::new("push-of-ids");
    let (root, store) = (fx.path("."), fx.store_arg("Workspace"));
    let list = fx.path("ids.txt");
    fs::write(&list, "# the lobby\nlobby\n").unwrap();
    crate::daemon::TEST_DAEMON.set(Some(|_, parameters| {
        json!({
            "unchanged": parameters["targetSettingsIds"] == json!(["gone"]),
            "sent": parameters["changedPaths"],
        })
    }));
    let push = |selected: &[&str]| fx.json(&[&["ps", "-r", &root, &store], selected].concat());
    let helper = "<root>/src/Workspace/Lobby/Helper.client.luau";
    for (selected, scripts) in [
        (&["-i", "lobby"][..], &[helper][..]),
        (&["-I", &list], &[helper]),
        (&["-i", "Workspace/lobby"], &[helper]),
        (&["-i", "door"], &[]),
        (&["-i", "lobby", "-t", "Name"], &[]),
    ] {
        let sent = push(selected).ok()["sent"].clone();
        let expected = [&["<root>/instances/Workspace.renium"], scripts].concat();
        assert_eq!(sent, json!(expected), "{selected:?}");
    }
    let refused = push(&["-i", "gone"]).err();
    assert!(refused.starts_with("No instance in the files has the ID `gone`"));
    crate::daemon::TEST_DAEMON.set(None);
}

#[test]
fn a_store_edit_notes_the_values_its_push_sends_and_reads_back() {
    use crate::cli::BytecodeSetPropertyArgs;

    let fx = Fixture::new("edit-notes");
    let mut document = borders_document();
    let pad = settings_instance("pad", "Pad", "Part", Some(5));
    document.instances.push(pad);
    fx.write_store("Workspace", &document);
    let store = fx.store_arg("Workspace");
    let edit = |target: &str, assignments: &[&str]| {
        let mut args = vec!["bs", "-f", &store, "--push", "-i", target];
        args.extend(assignments.iter().flat_map(|assignment| ["-p", assignment]));
        let args = BytecodeSetPropertyArgs::try_parse_from(args).unwrap();
        let edits = crate::bytecode::set_property_outcome(args).unwrap().2;
        let (edited, read) = edits.split();
        let read = json!([read.properties, read.attributes, read.places]);
        (serde_json::to_value(edited).unwrap(), read)
    };
    assert_eq!(
        edit("pad", &["position.Y+=2", "@Tier=1", "Name=Mat"]),
        (
            json!([{"names": ["@Tier", "CFrame", "Name"], "ids": ["pad"]}]),
            json!([["Position"], ["Tier"], {}])
        )
    );
    let (edited, _) = edit("pad", &["Disabled=true", "classname=Seat"]);
    assert_eq!(
        edited,
        json!([{"names": ["ClassName", "Disabled"], "ids": ["pad"]}])
    );
    {
        let _running = crate::app::context::run_as("bs");
        let (edited, _) = edit("pad", &["ClassName=TrussPart"]);
        let edited = serde_json::from_value(edited).unwrap();
        let mut push = crate::bytecode::edit::stored_instances_push(
            fx.store("Workspace"),
            None,
            vec![],
            edited,
        );
        push.project.project_root.clone_from(&fx.root);
        let sent = crate::editor::sync::collect_project_editor_changes(&push)
            .unwrap()
            .0;
        let rows = (sent.instance_changes.iter()).flat_map(|change| &change.instances);
        let rows = rows.filter(|row| row.settings_id == "pad");
        let classes = rows.map(|row| (row.previous_class_name.as_deref(), &*row.class_name));
        assert_eq!(classes.collect::<Vec<_>>(), [(Some("Seat"), "TrussPart")]);
    }
    let (edited, read) = edit("spare", &["Position=[1,2,3]"]);
    assert_eq!(
        edited,
        json!([{"names": [], "ids": ["spare"]}, {"names": ["CFrame"], "ids": ["pad"]}])
    );
    assert_eq!(read[0], json!(["Position"]));
    assert_eq!(read[2]["spare"]["components"][1], json!(2.0));
    let (_, read) = edit(
        "spare",
        &["Position=[1,2,3]", "Position.Y+=2", "Orientation.Y=90"],
    );
    assert_eq!(read[0], json!(["Position", "Orientation"]));
    assert_eq!(read[2]["spare"]["components"][1], json!(4.0));
}

#[test]
fn a_model_that_went_along_with_its_holder_is_not_read_back_where_it_was_put() {
    let document = settings_document(vec![
        settings_instance("root", "Workspace", "Workspace", None),
        settings_instance("car", "Car", "Model", Some(0)),
        settings_instance("door", "Door", "Model", Some(1)),
    ]);
    let mut edits = crate::bytecode::assign::Edits::new(true);
    edits.note_place(&document, 2, ("Position", &json!("the door's")), &[]);
    edits.note_place(&document, 1, ("Position", &json!("the car's")), &[2]);
    let read = edits.split().1;
    assert_eq!(json!(read.places), json!({ "car": "the car's" }));
}

#[test]
fn pushed_batch_finds_renamed_moved_and_removed_instances_by_their_old_paths() {
    let fx = Fixture::new("batch-ops-push");
    let outcome = batch_outcome(
        &fx,
        r##"{"ops":[
            {"op":"rename","path":"Workspace.Lobby","name":"Hall"},
            {"op":"move","path":"Workspace.Hall.Door","parent":"Workspace.Café ☕"},
            {"op":"remove","path":"Workspace.Target"},
            {"parent":"Workspace.Hall","name":"Fresh","class":"Folder","ref":"fresh"},
            {"op":"remove","path":"#fresh"},
            {"op":"set","path":"Workspace.Spawner","attrs":{"Mode":"fast"}}
        ]}"##,
        true,
    )
    .unwrap();
    let studio = &outcome.studio;
    let paths = studio
        .paths
        .iter()
        .map(|path| (path.path_segments.join("/"), path.path_ordinals.clone()))
        .collect::<Vec<_>>();
    assert_eq!(
        paths,
        [
            ("Workspace/Lobby".to_string(), vec![1, 1]),
            ("Workspace/Lobby/Door".to_string(), vec![1, 1, 1]),
            ("Workspace/Café ☕".to_string(), vec![1, 1]),
            ("Workspace/Target".to_string(), vec![1, 1]),
        ]
    );
    assert_eq!(studio.renames, [(0, "Hall".to_string())]);
    assert_eq!(studio.moves, [(1, 2)]);
    assert_eq!(studio.destroys, [3]);
    let luau = studio.luau();
    let id = &studio.paths[2].settings_id;
    assert_eq!(
        luau.given[0][2],
        json!([["Workspace", "Café ☕"], [1, 1], id])
    );
    assert_eq!(
        luau.given.as_array().unwrap()[1..],
        [
            json!([]),
            json!([[1, "Hall"]]),
            json!([[2, 3]]),
            json!([4]),
            json!([])
        ]
    );
    crate::studio::automation::validate_luau_syntax(&luau.text()).unwrap();
    let pushes = outcome
        .pushes
        .iter()
        .map(|push| {
            let edited = push.edited.iter().map(|edit| (&edit.names, &edit.ids));
            let edited = serde_json::to_value(edited.collect::<Vec<_>>()).unwrap();
            (push.service.as_str(), push.settings_ids.clone(), edited)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        pushes,
        [(
            "Workspace",
            Vec::new(),
            json!([
                [["@Mode"], ["spawner"]],
                [["Name"], ["lobby"]],
                [["Parent"], ["door"]]
            ])
        )]
    );
    assert_eq!(
        fx.both(&[
            "bg",
            "-f",
            &fx.store_arg("ReplicatedStorage"),
            "Link",
            "Value"
        ]),
        json!({"_type": "Ref", "pathOrdinals": [1, 1, 1], "pathSegments": ["Workspace", "Café ☕", "Door"], "settingsId": "door"})
    );
    let removal = r#"{"op":"remove","path":"Workspace.Hall"}"#;
    let removed = batch_outcome(&fx, &format!("[{removal}]"), true).unwrap();
    assert!(removed.pushes.is_empty());
    assert_eq!(removed.studio.store, Some(fx.store("Workspace")));
    let outcome = batch_outcome(
        &fx,
        r##"[
            {"parent":"Workspace","name":"Props","class":"Model","ref":"props"},
            {"parent":"#props","name":"Inner","class":"Folder","ref":"inner"},
            {"parent":"#props","name":"Empty","class":"Folder"},
            {"op":"move","path":"Workspace.Spawner","parent":"#inner"}
        ]"##,
        true,
    )
    .unwrap();
    let studio = &outcome.studio;
    let paths = studio
        .paths
        .iter()
        .map(|path| path.path_segments.join("/"))
        .collect::<Vec<_>>();
    assert_eq!(
        paths,
        [
            "Workspace",
            "Workspace/Spawner",
            "Workspace/Props",
            "Workspace/Props/Inner"
        ]
    );
    assert_eq!(
        studio.creates,
        [(2, "Model".to_string()), (3, "Folder".to_string())]
    );
    assert_eq!(studio.moves, [(2, 0), (3, 2), (1, 3)]);
    crate::studio::automation::validate_luau_syntax(&studio.luau().code).unwrap();
    assert_eq!(outcome.pushes.len(), 1);
    assert_eq!(outcome.pushes[0].settings_ids.len(), 3);
    assert_eq!(outcome.pushes[0].edited[0].ids, ["spawner"]);
    let into_new = r##"[{"parent":"Workspace","name":"More","class":"Folder","ref":"more"},{"op":"move","path":"Workspace.Props","parent":"#more"}]"##;
    assert!(
        batch_outcome(&fx, into_new, false)
            .unwrap()
            .studio
            .is_empty()
    );
}

#[test]
fn a_pushed_removal_clears_what_refers_to_it_in_studio_too() {
    let removal = json!({ "op": "remove", "path": "Workspace.Lobby" });
    let set = json!({ "op": "set", "path": "Workspace.Target", "props": { "@Read": 1 } });
    for (test, by_position, ops, names) in [
        ("cleared-path", false, json!([removal]), json!(["Value"])),
        ("cleared-unread", true, json!([removal]), json!(["Value"])),
        (
            "cleared-read",
            true,
            json!([set, removal]),
            json!(["@Read", "Value"]),
        ),
    ] {
        let fx = Fixture::new(test);
        if by_position {
            let mut document = workspace_document();
            let row = |id: &str| {
                let mut instances = document.instances.iter();
                instances
                    .position(|instance| instance.settings_id == id)
                    .unwrap()
            };
            let (door, target) = (row("door"), row("target"));
            let refers = json!({ "_type": "Ref", "instanceIndex": door + 1 });
            document.instances[target]
                .properties
                .insert("Value".into(), refers);
            document.write_file(&fx.store("Workspace")).unwrap();
        }
        let outcome = batch_outcome(&fx, &ops.to_string(), true).unwrap();
        let pushes = outcome.pushes.iter().map(|push| {
            let edited = push.edited.iter().map(|edit| {
                let mut instances = push.document.instances.iter();
                let sent = instances.find(|instance| instance.settings_id == edit.ids[0]);
                (&edit.names, &edit.ids, &sent.unwrap().properties["Value"])
            });
            json!([push.service, push.settings_ids, edited.collect::<Vec<_>>()])
        });
        let nothing = json!({ "_type": "Ref" });
        assert_eq!(
            json!(pushes.collect::<Vec<_>>()),
            json!([
                ["ReplicatedStorage", [], [[["Value"], ["link"], nothing]]],
                ["Workspace", [], [[names, ["target"], nothing]]],
            ])
        );
    }
}

#[test]
fn a_new_instance_is_pushed_before_what_refers_to_it() {
    let pushes = |test: &str, back: &str| {
        let fx = Fixture::new(test);
        let ops = json!([
            { "parent": "Workspace", "name": "Late", "class": "Part", "ref": "late" },
            { "parent": "ReplicatedStorage", "name": "New", "class": "Folder", "ref": "new" },
            { "parent": "Workspace", "name": "Back", "class": "ObjectValue", "props": { "Value": back } },
            { "op": "set", "path": "ReplicatedStorage.Link", "props": { "Value": "#late" } },
        ]);
        let outcome = batch_outcome(&fx, &ops.to_string(), true).unwrap();
        let pushes = outcome.pushes.iter().map(|push| {
            let late = push.late.iter().map(|edit| (&edit.names, &edit.ids));
            json!([push.service, late.collect::<Vec<_>>()])
        });
        json!(pushes.collect::<Vec<_>>())
    };
    assert_eq!(
        pushes("batch-ops-later", "ReplicatedStorage.Shared"),
        json!([["Workspace", []], ["ReplicatedStorage", []]])
    );
    // Each refers to what the other gets, so one takes its value at the end.
    assert_eq!(
        pushes("batch-ops-circle", "#new"),
        json!([
            ["ReplicatedStorage", [[["Value"], ["link"]]]],
            ["Workspace", []],
        ])
    );
}

#[test]
fn a_pushed_batch_moves_instances_between_services_and_back() {
    let fx = Fixture::new("batch-ops-across");
    let outcome = batch_outcome(
        &fx,
        r##"[
            {"op":"set","path":"Workspace.Lobby.Door","attrs":{"Owner":"Grace"}},
            {"op":"move","path":"Workspace.Lobby","parent":"ReplicatedStorage.Shared.Rooms"},
            {"op":"rename","path":"ReplicatedStorage.Shared.Rooms.Lobby.Helper","name":"Aid"},
            {"op":"move","path":"ReplicatedStorage.Shared.Rooms.Lobby.Door","parent":"Workspace"},
            {"op":"remove","path":"ReplicatedStorage.Shared.Rooms.Lobby.Border[2]"}
        ]"##,
        true,
    )
    .unwrap();
    let studio = &outcome.studio;
    let at = |slot: &usize| {
        let path = &studio.paths[*slot];
        format!("{} {:?}", path.path_segments.join("/"), path.path_ordinals)
    };
    let rooms = "ReplicatedStorage/Shared/Rooms [1, 1, 1]";
    let moves = studio.moves.iter().map(|(moved, to)| [at(moved), at(to)]);
    assert_eq!(
        moves.collect::<Vec<_>>(),
        [
            ["Workspace/Lobby/Door [1, 1, 1]", "Workspace [1]"],
            [rooms, "ReplicatedStorage/Shared [1, 1]"],
            ["Workspace/Lobby [1, 1]", rooms],
        ]
    );
    let (renamed, name) = &studio.renames[0];
    assert_eq!(at(renamed), "Workspace/Lobby/Helper [1, 1, 1]");
    assert_eq!((name.as_str(), studio.renames.len()), ("Aid", 1));
    assert_eq!(at(&studio.creates[0].0), rooms);
    let destroyed = studio.destroys.iter().map(at).collect::<Vec<_>>();
    assert_eq!(destroyed, ["Workspace/Lobby/Border [1, 1, 2]"]);
    crate::studio::automation::validate_luau_syntax(&studio.luau().code).unwrap();
    let pushes = outcome.pushes.iter().map(|push| {
        let edited = push.edited.iter().flat_map(|edit| &edit.names);
        (
            push.service.as_str(),
            push.settings_ids.len(),
            json!(edited.collect::<Vec<_>>()),
        )
    });
    assert_eq!(
        pushes.collect::<Vec<_>>(),
        [
            ("ReplicatedStorage", 1, json!(["Name", "Parent"])),
            ("Workspace", 0, json!(["@Owner", "Parent"])),
        ]
    );
    let link = &fx.store_arg("ReplicatedStorage");
    let link = fx.both(&["bg", "-f", link, "Link", "Value"]);
    assert_eq!(link["pathSegments"], json!(["Workspace", "Door"]));
    let door = fx.read_store("Workspace").instances.pop().unwrap();
    assert_eq!(
        (door.name.as_str(), &door.attributes["Owner"]),
        ("Door", &json!("Grace"))
    );
    assert_eq!(
        fx.names("ReplicatedStorage"),
        [
            "ReplicatedStorage",
            "Shared",
            "Config",
            "Link",
            "Rooms",
            "Lobby",
            "Border",
            "Aid"
        ]
    );
    assert!(!fx.exists("src/Workspace/Lobby"));
    let aid = "src/ReplicatedStorage/Shared/Rooms/Lobby/Aid.client.luau";
    assert_eq!(
        fs::read_to_string(fx.root.join(aid)).unwrap(),
        HELPER_SOURCE
    );
}

#[test]
fn a_move_studio_refuses_leaves_the_files_as_they_were() {
    use crate::bytecode::set_property_outcome;
    use crate::cli::BytecodeSetPropertyArgs;

    let fx = Fixture::new("refused-move");
    let files = || {
        ["src", "instances"]
            .iter()
            .flat_map(|folder| walkdir::WalkDir::new(fx.root.join(folder)))
            .map(|entry| entry.unwrap().into_path())
            .map(|path| (path.clone(), fs::read(&path).ok()))
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let refused = |studio: StudioPrep| {
        let answer = json!({ "refused": "Studio does not have Workspace.Absent" });
        studio.accept(answer).unwrap_err().to_string()
    };
    let batch = || {
        batch_outcome(
            &fx,
            r##"[
                {"parent":"Workspace","name":"Props","class":"Folder","ref":"props"},
                {"parent":"#props","name":"New","class":"Script","source":"return"},
                {"op":"move","path":"Workspace.Lobby","parent":"#props"}
            ]"##,
            true,
        )
        .unwrap()
        .studio
    };
    let store = fx.store_arg("Workspace");
    let reparent = || {
        let args = [
            "bs", "-f", &store, "-i", "lobby", "-p", "Parent", "--str", "cafe",
        ];
        let args = BytecodeSetPropertyArgs::try_parse_from(args).unwrap();
        set_property_outcome(args).unwrap().1
    };
    let before = files();
    let edits: [&dyn Fn() -> StudioPrep; 2] = [&batch, &reparent];
    for edit in edits {
        let studio = edit();
        assert_ne!(files(), before);
        assert_eq!(
            refused(studio),
            "Studio does not have Workspace.Absent; nothing changed, in Studio or in the files"
        );
        assert_eq!(files(), before);
    }

    let studio = batch();
    fs::write(fx.root.join("src/Workspace/Props/New.server.luau"), "later").unwrap();
    let edited = files();
    assert_ne!(edited, before);
    assert_eq!(
        refused(studio),
        "Studio does not have Workspace.Absent; the files changed again since, so they keep the edit"
    );
    assert_eq!(files(), edited);
}

#[test]
fn edits_refuse_removing_renaming_and_moving_what_holds_a_read_only_link() {
    let fx = nested_link_fixture("link-holder");
    let store = fx.store_arg("ReplicatedStorage");
    let root = fx.path("");
    let other = fx
        .text(&["ba", "-f", &store, "-n", "Other", "-c", "Folder"])
        .ok()["settingsId"]
        .as_str()
        .unwrap()
        .to_string();
    let before = fs::read(fx.store("ReplicatedStorage")).unwrap();
    let rename = [
        "rn",
        "ReplicatedStorage",
        "Renamed",
        "-i",
        "editor:3",
        "-r",
        &root,
    ];
    let edits: [&[&str]; 7] = [
        &["br", "-f", &store, "Outer"],
        &["br", "-f", &store, "Outer", "-R"],
        &[
            "bs", "-f", &store, "Outer", "-p", "Name", "--str", "Renamed",
        ],
        &["bs", "-f", &store, "Outer", "-p", "Parent", "--str", &other],
        &["rm", "ReplicatedStorage", "-i", "editor:3", "-r", &root],
        &rename,
        &[
            "mv",
            "ReplicatedStorage",
            "-i",
            "editor:3",
            "-I",
            &other,
            "-r",
            &root,
        ],
    ];
    for edit in edits {
        assert_eq!(fx.text(edit).err(), NESTED_LINK_REFUSAL, "{edit:?}");
    }
    for (label, op) in [
        (
            "remove",
            r#"{"op":"remove","path":"ReplicatedStorage.Outer"}"#,
        ),
        (
            "rename",
            r#"{"op":"rename","path":"ReplicatedStorage.Outer","name":"Renamed"}"#,
        ),
        (
            "move",
            r#"{"op":"move","path":"ReplicatedStorage.Outer","parent":"ReplicatedStorage.Other"}"#,
        ),
    ] {
        assert_eq!(
            run_batch(&fx, &format!("[{op}]")).unwrap_err(),
            format!("Batch op 0 ({label}): {NESTED_LINK_REFUSAL}")
        );
    }
    assert_eq!(fs::read(fx.store("ReplicatedStorage")).unwrap(), before);
    let mark = [
        "bs",
        "-f",
        &store,
        "Outer",
        "-p",
        "Mark",
        "-S",
        "attribute",
        "--str",
        "x",
    ];
    fx.text(&mark).ok();
    fx.text(&[&rename[..], &["--override-packages"]].concat())
        .ok();
    assert_eq!(fx.names("ReplicatedStorage")[1], "Renamed");
    fx.text(&["br", "-f", &store, "Renamed", "--override-packages"])
        .ok();
    assert_eq!(
        fx.names("ReplicatedStorage"),
        ["ReplicatedStorage", "Other"]
    );
}

#[test]
fn rename_where_refuses_a_match_that_changes_a_read_only_link() {
    let fx = nested_link_fixture("link-rename-where");
    let root = fx.path("");
    let before = fs::read(fx.store("ReplicatedStorage")).unwrap();
    let rename = |from: &str, to: &str, extra: &[&str]| {
        let args = [
            "rn",
            "ReplicatedStorage",
            "-i",
            "editor:3",
            "--where",
            "is:Folder",
            "--replace",
            from,
            to,
            "-r",
            &root,
        ];
        fx.text(&[&args[..], extra].concat())
    };
    assert_eq!(rename("Shared", "Changed", &[]).err(), NESTED_LINK_REFUSAL);
    assert_eq!(rename("S", "Z", &[]).err(), NESTED_LINK_REFUSAL);
    assert_eq!(fs::read(fx.store("ReplicatedStorage")).unwrap(), before);
    rename("Spare", "Free", &[]).ok();
    assert_eq!(fx.names("ReplicatedStorage")[2], "Free");
    rename("Shared", "Changed", &["--override-packages"]).ok();
    assert_eq!(fx.names("ReplicatedStorage")[3], "Changed");
}

#[test]
fn property_batches_refuse_renaming_and_moving_what_holds_a_read_only_link() {
    let fx = nested_link_fixture("link-property-batch");
    let store = fx.store_arg("ReplicatedStorage");
    let root = fx.path("");
    let other = fx
        .text(&["ba", "-f", &store, "-n", "Other", "-c", "Folder"])
        .ok()["settingsId"]
        .as_str()
        .unwrap()
        .to_string();
    let before = fs::read(fx.store("ReplicatedStorage")).unwrap();
    let batch = fx.path("panel-edit.json");
    let panel_edit = |scope: &str, property: &str, value: &str, extra: &[&str]| {
        fs::write(
            &batch,
            json!([{
                "service": "ReplicatedStorage",
                "settingsId": "editor:3",
                "className": "Folder",
                "pathSegments": ["ReplicatedStorage", "Outer"],
                "pathOrdinals": [1, 1],
                "scope": scope,
                "property": property,
                "value": value,
            }])
            .to_string(),
        )
        .unwrap();
        let args = [
            "bytecode-apply-property-batch",
            "--project-root",
            &root,
            "--input",
            &batch,
            "--direction",
            "files-to-studio",
        ];
        fx.text(&[&args[..], extra].concat())
    };
    for (scope, property, value) in [
        ("metadata", "Name", "Renamed"),
        ("auto", "Name", "Renamed"),
        ("metadata", "Parent", other.as_str()),
    ] {
        assert_eq!(
            panel_edit(scope, property, value, &[]).err(),
            NESTED_LINK_REFUSAL,
            "{scope} {property}"
        );
    }
    let into_the_link = json!([{
        "service": "ReplicatedStorage", "settingsId": other, "className": "Folder",
        "pathSegments": ["ReplicatedStorage", "Other"], "pathOrdinals": [1, 1],
        "scope": "metadata", "property": "Parent", "value": "editor:1",
    }]);
    fs::write(&batch, into_the_link.to_string()).unwrap();
    let args = ["--project-root", &root, "--input", &batch];
    let refused = fx.text(&[&["bytecode-apply-property-batch"], &args[..]].concat());
    assert_eq!(refused.err(), NESTED_LINK_REFUSAL);
    assert_eq!(fs::read(fx.store("ReplicatedStorage")).unwrap(), before);
    assert_eq!(
        panel_edit("attribute", "Mark", "x", &[]).ok()["applied"],
        json!(1)
    );
    panel_edit("metadata", "Name", "Renamed", &["--override-packages"]).ok();
    assert_eq!(fx.names("ReplicatedStorage")[1], "Renamed");
}

#[test]
fn set_property_refuses_an_edit_inside_a_read_only_link() {
    let fx = Fixture::new("bs-read-only-link");
    crate::tests::support::write_packed_link_project(&fx.root);
    let store = fx.store_arg("ReplicatedStorage");
    let root = fx.path("");
    let before = fs::read(fx.store("ReplicatedStorage")).unwrap();
    let mark = |target: &str, extra: &[&str]| {
        let edit = [
            "bs",
            store.as_str(),
            target,
            "-p",
            "Mark",
            "--scope",
            "attribute",
            "--str",
            "x",
        ];
        fx.text(&[&edit[..], extra].concat())
    };
    let refusal = "Cannot edit read-only link \"shared\" at ReplicatedStorage.Shared. Use --override-packages to replace it intentionally.";
    assert_eq!(mark("Shared", &[]).err(), refusal);
    assert_eq!(mark("Shared.Util", &[]).err(), refusal);
    assert_eq!(fs::read(fx.store("ReplicatedStorage")).unwrap(), before);
    mark("ReplicatedStorage", &[]).ok();
    mark("Shared", &["--override-packages"]).ok();
    assert_eq!(
        fx.read_store("ReplicatedStorage").instances[1].attributes["Mark"],
        json!("x")
    );
    let rename = [
        "rn",
        "ReplicatedStorage",
        "Other",
        "-i",
        "editor:1",
        "-r",
        &root,
    ];
    assert_eq!(fx.text(&rename).err(), refusal);
    fx.text(&[&rename[..], &["--override-packages"]].concat())
        .ok();
    assert_eq!(fx.names("ReplicatedStorage")[1], "Other");
}

#[test]
fn a_preferred_merge_keeps_instances_whose_parent_the_other_side_removed() {
    let fx = Fixture::new("merge-orphans");
    run_batch(
        &fx,
        r##"[{"parent":"Workspace","name":"Props","class":"Folder","ref":"props"},
            {"parent":"#props","name":"A","class":"Folder","ref":"a"},
            {"parent":"#a","name":"Leaf","class":"Folder"},
            {"parent":"#props","name":"B","class":"Folder"},
            {"parent":"#props","name":"Sign","class":"StringValue","props":{"Value":"hello"}}]"##,
    )
    .unwrap();
    let store = fx.store("Workspace");
    let workspace = fx.store_arg("Workspace");
    let snapshot = |name: &str| {
        let path = fx.root.join(name);
        fs::copy(&store, &path).unwrap();
        path.to_string_lossy().into_owned()
    };
    let base = snapshot("base.renium");
    let merged = fx.path("merged.renium");
    let merge = |ours: &str, theirs: &str, prefer: &str, names: &[&str]| {
        fx.text(&[
            "vcm", &base, ours, theirs, "-o", &merged, "--prefer", prefer,
        ])
        .ok();
        merged_placements(&merged, names)
    };
    let placed = |pairs: &[(&str, &str)]| {
        pairs
            .iter()
            .map(|(name, parent)| (name.to_string(), parent.to_string()))
            .collect::<Vec<_>>()
    };

    // One side removes B, the other moves A (with Leaf) into B.
    fx.text(&["br", "-f", &workspace, "Props.B"]).ok();
    let removed_b = snapshot("removed-b.renium");
    fs::copy(&base, &store).unwrap();
    run_batch(
        &fx,
        r##"[{"op":"move","path":"Workspace.Props.A","parent":"Workspace.Props.B"}]"##,
    )
    .unwrap();
    let moved_a = snapshot("moved-a.renium");
    assert!(
        fx.text(&["vcm", &base, &removed_b, &moved_a, "-o", &merged])
            .err()
            .contains("merge conflict"),
        "without a preference the move into a removed parent is a conflict"
    );
    // The side that removed B wins: A stays where that side has it.
    assert_eq!(
        merge(&removed_b, &moved_a, "ours", &["A", "Leaf", "B"]),
        placed(&[("A", "Props"), ("Leaf", "A")])
    );
    // The side that moved A wins: B comes back to hold it.
    assert_eq!(
        merge(&removed_b, &moved_a, "theirs", &["A", "Leaf", "B"]),
        placed(&[("A", "B"), ("Leaf", "A"), ("B", "Props")])
    );
    assert_eq!(
        merge(&moved_a, &removed_b, "ours", &["A", "Leaf", "B"]),
        placed(&[("A", "B"), ("Leaf", "A"), ("B", "Props")])
    );

    // One side removes Props, the other edits Sign inside it.
    fs::copy(&base, &store).unwrap();
    fx.text(&["br", "-f", &workspace, "Props"]).ok();
    let removed_props = snapshot("removed-props.renium");
    fs::copy(&base, &store).unwrap();
    fx.text(&[
        "bs",
        "-f",
        &workspace,
        "Props.Sign",
        "-p",
        "Value=\"edited\"",
    ])
    .ok();
    let edited_sign = snapshot("edited-sign.renium");
    // The edit wins: Props comes back for it; what nobody touched stays removed.
    assert_eq!(
        merge(
            &removed_props,
            &edited_sign,
            "theirs",
            &["Props", "Sign", "A", "B"]
        ),
        placed(&[("Props", "Workspace"), ("Sign", "Props")])
    );
    assert_eq!(
        SettingsBytecode::read_file(Path::new(&merged))
            .unwrap()
            .instances
            .iter()
            .find(|instance| instance.name == "Sign")
            .unwrap()
            .properties["Value"],
        json!("edited")
    );
    // The removal wins: nothing of Props is left.
    assert_eq!(
        merge(
            &removed_props,
            &edited_sign,
            "ours",
            &["Props", "Sign", "A", "B"]
        ),
        placed(&[])
    );
}

#[test]
fn remove_instance_refuses_roots_ambiguous_and_missing_targets() {
    let fx = Fixture::new("remove-errors");
    let store = fx.store_arg("Workspace");
    let before = fs::read(fx.store("Workspace")).unwrap();
    let err = |args: &[&str]| fx.text(&[&["br", "-f", &store], args].concat()).err();
    assert_eq!(err(&["-i", "ws"]), "Refusing to remove root instance");
    assert!(err(&["Nope"]).starts_with("Nope is not in Workspace"));
    assert!(err(&["Lobby.Door", "Lobby.Nope"]).contains("Workspace.Lobby has no Nope"));
    assert!(err(&["Border"]).starts_with("Border names 2 instances: "));
    assert!(err(&["-i", "nope"]).starts_with("nope is not in Workspace"));
    assert!(err(&[]).starts_with("Say which instance"));
    assert!(err(&["Lobby", "-i", "door"]).starts_with("Give the targets after the service or"));
    assert_eq!(fs::read(fx.store("Workspace")).unwrap(), before);
    let missing = fx.store_arg("StarterGui");
    assert!(
        fx.text(&["br", "-f", &missing, "-n", "X"])
            .err()
            .contains("StarterGui has no instances in the project files")
    );
}

#[test]
fn clone_command_refuses_roots_cycles_duplicates_and_missing_targets() {
    let fx = Fixture::new("clone-errors");
    let root = fx.path("");
    let before = fs::read(fx.store("Workspace")).unwrap();
    let err = |args: &[&str]| {
        fx.text(&[&["cp", "Workspace"], args, &["-r", &root]].concat())
            .err()
    };
    assert_eq!(
        err(&["-i", "ws", "-I", "cafe"]),
        "Service roots cannot be copied"
    );
    assert_eq!(
        err(&["-i", "lobby", "-I", "door"]),
        "Cannot copy an instance into itself or one of its descendants"
    );
    assert_eq!(
        err(&["-i", "lobby", "-I", "lobby"]),
        "Cannot copy an instance into itself or one of its descendants"
    );
    assert!(err(&["Border", "-I", "cafe"]).starts_with("Border names 2 instances: "));
    assert!(err(&["nope", "-I", "cafe"]).starts_with("nope is not in Workspace"));
    assert!(err(&["Lobby.Door", "-I", "nope"]).starts_with("nope is not in Workspace"));
    assert_eq!(fs::read(fx.store("Workspace")).unwrap(), before);
    let taken = fx.service_dir("Workspace").join("Spawner Copy.server.luau");
    fs::write(&taken, "return 2").unwrap();
    let copy = ["cp", "Workspace", "-i", "Spawner", "-I", "ws", "-r", &root];
    assert_eq!(fx.text(&copy).ok()["name"], "Spawner Copy 2");
    assert_eq!(fs::read_to_string(&taken).unwrap(), "return 2");
    assert!(
        fx.text(&["cp", "StarterGui", "-i", "x", "-I", "y", "-r", &root])
            .err()
            .contains("StarterGui")
    );
}

/// A project whose ReplicatedStorage.Shared holds Config and Util, which the
/// script ServerScriptService.Main requires in every way there is.
fn required_modules(tag: &str) -> Fixture {
    let fx = Fixture::new(tag);
    let (service, name) = ("ServerScriptService", "Main");
    fx.write_store(
        service,
        &settings_document(vec![
            settings_instance("sss", service, service, None),
            settings_instance("main", name, "Script", Some(0)),
        ]),
    );
    let mut shared = replicated_document();
    let util = settings_instance("util", "Util", "ModuleScript", Some(1));
    shared.instances.push(util);
    fx.write_store("ReplicatedStorage", &shared);
    let gone_before = "require(game.ServerStorage.Gone)\nreturn {}\n";
    fx.write_source("ReplicatedStorage", 2, gone_before);
    fx.write_source("ReplicatedStorage", 4, "return {}\n");
    let requires = "local Shared = game.ReplicatedStorage.Shared\nrequire(Shared.Config)\npcall(require, Shared.Config)\nrequire(Shared[name])\nrequire(Shared.Util)\n";
    fx.write_source(service, 1, requires);
    fx
}

#[test]
fn an_edit_takes_a_script_by_its_file_or_name_and_tells_what_it_does_to_requires() {
    let run = |line: &str| {
        let fx = required_modules("edit-names");
        let project = fx.path("renium.project.jsonc");
        let words = line.split(' ').chain(["--project", &project]);
        let words = words.collect::<Vec<_>>();
        fx.text(&words)
    };
    // The requires by path follow; the one whose name is worked out may not.
    let left: &[u64] = &[4];
    let none: &[u64] = &[];
    for (line, path, broken, ambiguous) in [
        (
            "rn Config Other",
            "ReplicatedStorage.Shared.Other",
            left,
            none,
        ),
        (
            "rn src/ReplicatedStorage/Shared/Config.luau -n Other.luau",
            "ReplicatedStorage.Shared.Other",
            left,
            none,
        ),
        (
            "rn ReplicatedStorage/Shared/Config.luau Util",
            "ReplicatedStorage.Shared.Util",
            left,
            &[2, 3, 5],
        ),
        (
            "cp Shared/Config.luau Util",
            "ReplicatedStorage.Shared.Util",
            &[],
            &[5],
        ),
        (
            "cp Config ServerScriptService.Main",
            "ServerScriptService.Main.Config",
            &[],
            none,
        ),
        (
            "cp Shared/Config.luau ServerScriptService Other",
            "ServerScriptService.Other",
            &[],
            none,
        ),
        (
            "cp ReplicatedStorage Shared.Config src/ServerScriptService",
            "ServerScriptService.Config",
            &[],
            none,
        ),
        (
            "mv Config ServerScriptService",
            "ServerScriptService.Config",
            left,
            none,
        ),
        (
            "mv Config instances/ServerScriptService.renium",
            "ServerScriptService.Config",
            left,
            none,
        ),
        (
            "mv Config -I ReplicatedStorage.Kits.Deep",
            "ReplicatedStorage.Kits.Deep.Config",
            left,
            none,
        ),
        (
            "cp Config -I ReplicatedStorage.Kits",
            "ReplicatedStorage.Kits.Config",
            &[],
            none,
        ),
        (
            "mv ReplicatedStorage Config.luau -I Main",
            "ServerScriptService.Main.Config",
            left,
            none,
        ),
        (
            "mv shared.config serverscriptservice",
            "ServerScriptService.Config",
            left,
            none,
        ),
        (
            "mv replicatedstorage Shared/config -I main",
            "ServerScriptService.Main.Config",
            left,
            none,
        ),
        (
            "br Config",
            "ReplicatedStorage.Shared.Config",
            &[2, 3, 4],
            none,
        ),
        (
            "rm src/ReplicatedStorage/Shared",
            "ReplicatedStorage.Shared",
            &[2, 3, 4, 5],
            none,
        ),
    ] {
        let answer = run(line).ok();
        let lines = |key: &str| {
            let lines = answer[key].as_array().into_iter().flatten();
            let number = |line: &Value| line.as_str()?.split(':').nth(1)?.parse::<u64>().ok();
            lines.filter_map(number).collect::<Vec<_>>()
        };
        let names = |path: &Value| {
            path.as_array().map(|names| {
                names
                    .iter()
                    .map(|name| name.as_str().unwrap())
                    .collect::<Vec<_>>()
                    .join(".")
            })
        };
        let placed = names(&answer["pathSegments"]).map(Value::String);
        let placed = placed.as_ref().or(answer.get("path"));
        let placed = placed.unwrap_or(&answer["removed"][0]);
        assert_eq!(placed, path, "{line}: {answer}");
        assert_eq!(lines("brokenRequires"), broken, "{line}: {answer}");
        let follows = line.starts_with("mv") || line.starts_with("rn");
        let rewritten: &[u64] = if follows { &[2, 3] } else { &[] };
        assert_eq!(lines("rewrittenRequires"), rewritten, "{line}: {answer}");
        assert_eq!(lines("ambiguousRequires"), ambiguous, "{line}");
        let same_name = "ReplicatedStorage.Shared has 2 children named Util now, and scripts find only the first";
        let told = (!ambiguous.is_empty()).then(|| json!([same_name]));
        assert_eq!(answer.get("sameName"), told.as_ref(), "{line}");
    }
    for (line, told) in [
        (
            "mv Border -I Cafe",
            "Border names 2 instances: Workspace.Lobby.Border[1], Workspace.Lobby.Border[2]. Give one",
        ),
        (
            "br Confg",
            "No service or instance is named Confg; nearest: ReplicatedStorage.Shared.Config",
        ),
        (
            "rn Workspce.Lobby Hall",
            "No service or instance is named Workspce.Lobby; nearest: Workspace.Lobby, Workspace",
        ),
        (
            "rm Shared/Confg.luau",
            "No script file is at Shared/Confg.luau; nearest: src/ReplicatedStorage/Shared/Config.luau",
        ),
        (
            "rn Config Config.client.luau",
            "Config.client.luau is the file name of a LocalScript, and this is a ModuleScript; give the name alone, Config",
        ),
        (
            "rn Config ServerScriptService.Main",
            "ServerScriptService.Main is a path, and the new name is one name alone",
        ),
        (
            "mv Config",
            "rbx mv ReplicatedStorage Shared.Config -I PARENT",
        ),
        ("mv Config -I ServerStorage.Kits", "ServerStorage"),
        (
            "cp Config -I ReplicatedStorage.Shard",
            "the closest is ReplicatedStorage.Shared. `rbx pl -s ReplicatedStorage` pulls what only Studio has, and `rbx ba ReplicatedStorage -n Shard -c Folder` makes a folder of that name",
        ),
    ] {
        let error = run(line).err();
        assert!(error.contains(told), "{line}: {error}");
    }
}

#[test]
fn a_word_names_the_scripts_of_a_service_without_a_store_and_of_a_mapped_folder() {
    let fx = Fixture::new("scripts-alone");
    let project = fx.path("renium.project.jsonc");
    let run = |line: &str| {
        let words = line.split(' ').chain(["--project", &project]);
        fx.text(&words.collect::<Vec<_>>())
    };
    for file in ["src/StarterPack/Tools/Axe.luau", "srv/Tray.luau"] {
        fs::create_dir_all(fx.root.join(file).parent().unwrap()).unwrap();
        fs::write(fx.root.join(file), "return 1\n").unwrap();
    }
    // What macOS puts beside a file on some drives is none of the project.
    for file in ["src/StarterPack/Tools/._Axe.luau", "._a.project.json"] {
        fs::write(fx.root.join(file), b"\0\x05\x16\x07\0\x02\0\0Mac OS X").unwrap();
    }
    let scripts = run("f StarterPack -c ModuleScript").ok();
    assert_eq!(scripts.as_array().map(Vec::len), Some(1), "{scripts}");
    let projects = crate::project::config::rojo_project_files(&fx.root).unwrap();
    assert!(projects.is_empty(), "{projects:?}");
    assert_eq!(run("f Axe").ok()[0]["path"], "StarterPack.Tools.Axe");
    let refused = run("bs Tools -p Nope=1").err();
    assert!(
        refused.contains("\"Nope\" does not exist on Folder"),
        "{refused}"
    );
    assert!(!fx.exists("instances/StarterPack.renium"));
    assert_eq!(run("rn Tools Gear").error, None);
    assert!(fx.exists("instances/StarterPack.renium"));
    assert!(fx.exists("src/StarterPack/Gear/Axe.luau"));
    let mapped = json!({
        "schemaVersion": 1,
        "tree": {"ServerStorage": {"Kits": {"$path": "srv"}}},
    });
    fs::write(&project, mapped.to_string()).unwrap();
    assert_eq!(run("f Tray").ok()[0]["path"], "ServerStorage.Kits.Tray");
    assert_eq!(run("ck Tray").ok()["checked"], 1);
}

const NESTED_LINK_REFUSAL: &str = "Cannot edit read-only link \"shared\" at ReplicatedStorage.Outer.Shared. Use --override-packages to replace it intentionally.";

fn border(ordinal: usize) -> crate::editor::types::EditorInstancePath {
    store_path(&["Workspace", "Borders", "Border"], &[1, 1, ordinal])
}

fn children_in(place: &mlua::Lua, path: &str) -> String {
    place
        .load(format!("return children({path:?})"))
        .eval()
        .unwrap()
}

fn mock_place() -> mlua::Lua {
    use mlua::LuaSerdeExt;
    let lua = mlua::Lua::new();
    let decode = |lua: &mlua::Lua, (_, text): (mlua::Value, String)| {
        lua.to_value(&serde_json::from_str::<Value>(&text).unwrap())
    };
    let decode = lua.create_function(decode).unwrap();
    lua.globals().set("decode", decode).unwrap();
    lua.load(MOCK_PLACE).exec().unwrap();
    lua
}

/// A project whose read-only link "shared" sits at
/// ReplicatedStorage.Outer.Shared, after an unlinked Spare folder.
fn nested_link_fixture(tag: &str) -> Fixture {
    let fx = Fixture::new(tag);
    crate::tests::support::write_packed_link_project(&fx.root);
    let mut util = settings_instance("editor:2", "Util", "ModuleScript", Some(3));
    util.properties
        .insert("Source".to_string(), json!("return { version = 1 }"));
    fx.write_store(
        "ReplicatedStorage",
        &settings_document(vec![
            settings_instance("editor:0", "ReplicatedStorage", "ReplicatedStorage", None),
            settings_instance("editor:3", "Outer", "Folder", Some(0)),
            settings_instance("editor:4", "Spare", "Folder", Some(1)),
            settings_instance("editor:1", "Shared", "Folder", Some(1)),
            util,
        ]),
    );
    fs::write(
        fx.root.join("renium-link.json"),
        br#"{"version":1,"links":[{"id":"shared","readOnly":true,"source":{"type":"local","path":"links/shared.renium"},"targets":[{"service":"ReplicatedStorage","path":["ReplicatedStorage","Outer","Shared"]}]}],"broken":[]}"#,
    )
    .unwrap();
    fx
}

/// Removes `targets` without their descendants from a store whose Workspace
/// holds `tree`, runs the destroy chunk in a place that holds the same tree,
/// and returns the same-named children the store and the place end up with
/// under Workspace.
fn removal_keeps(
    tree: &[(&str, &str, usize)],
    setup: &str,
    targets: &[usize],
) -> (Vec<String>, String) {
    use crate::bytecode::edit::{destroy_luau, kept_instance_moves};
    use crate::editor::paths::build_editor_instance_paths;
    use crate::settings::instance::{order_reparented_instances_last, remove_instances_at_indices};

    let mut instances = vec![settings_instance("ws", "Workspace", "Workspace", None)];
    for (id, name, parent) in tree {
        instances.push(settings_instance(*id, *name, "Folder", Some(*parent)));
    }
    let before = settings_document(instances);
    let mut after = before.clone();
    remove_instances_at_indices(&mut after, targets, false).unwrap();
    order_reparented_instances_last(&mut after, &before);
    let paths = build_editor_instance_paths(&before, "Workspace");
    let removed = targets
        .iter()
        .map(|&index| paths[index].clone().unwrap())
        .collect::<Vec<_>>();
    let kept = kept_instance_moves(&before, &after, Path::new("Workspace.renium"));
    let place = mock_place();
    place.load(setup).exec().unwrap();
    let outcome = run_chunk(&place, destroy_luau(&removed, Some(&kept)));
    assert_eq!(
        outcome["destroyed"].as_f64(),
        Some(targets.len() as f64),
        "{outcome}"
    );
    let stored = after
        .instances
        .iter()
        .filter(|instance| instance.parent_index == Some(0))
        .map(|instance| instance.settings_id.clone())
        .collect();
    (stored, children_in(&place, "Workspace"))
}

fn run_chunk(place: &mlua::Lua, chunk: StudioChunk) -> Value {
    run_in(place, &chunk.text())
}

fn run_in(place: &mlua::Lua, code: &str) -> Value {
    use mlua::LuaSerdeExt;
    let value: mlua::Value = place.load(code).eval().unwrap();
    place.from_value(value).unwrap()
}

fn store_path(segments: &[&str], ordinals: &[usize]) -> crate::editor::types::EditorInstancePath {
    crate::editor::types::EditorInstancePath {
        path_segments: segments.iter().map(|segment| segment.to_string()).collect(),
        path_ordinals: ordinals.to_vec(),
        ..Default::default()
    }
}

/// A place the pushed-edit chunks can run against: `Workspace.Borders` holds
/// three folders named `Border` whose `Which` attribute tells them apart,
/// `Workspace.Spare` is empty, and the ServerStorage service was renamed to
/// `Vault` while a plain folder carries its old name.
const MOCK_PLACE: &str = r#"
local kids, services = {}, {}
task = { delay = function(_, run) later = run end }
function new(name, parent, which)
    local state = { Name = name, ClassName = 'Folder' }
    local methods = {
        GetChildren = function(self) return table.clone(kids[self]) end,
        FindFirstChild = function(self, wanted)
            for _, child in kids[self] do if child.Name == wanted then return child end end
            return nil
        end,
        FindService = function(_, wanted) return services[wanted] end,
        GetService = function(_, wanted) return if wanted == 'HttpService' then { JSONDecode = decode } else services[wanted] end,
        Destroy = function(self)
            for _, child in table.clone(kids[self]) do child:Destroy() end
            self.Parent = nil
        end,
        GetAttribute = function(_, key) return if key == 'Which' then which else nil end,
        GetTags = function() return {} end,
        IsDescendantOf = function(self, above)
            local parent = self.Parent
            while parent and parent ~= above do parent = parent.Parent end
            return parent ~= nil
        end,
        GetFullName = function()
            local above = state.Parent
            return if above and above ~= game then above:GetFullName() .. '.' .. state.Name else state.Name
        end,
    }
    local inst = setmetatable({}, {
        __index = function(_, key) return state[key] or methods[key] end,
        __newindex = function(self, key, value)
            if key ~= 'Parent' then state[key] = value return end
            if state.Parent then table.remove(kids[state.Parent], table.find(kids[state.Parent], self)) end
            state.Parent = value
            if value then table.insert(kids[value], self) end
        end,
    })
    kids[inst] = {}
    inst.Parent = parent
    return inst
end
Instance = {
    new = function(class)
        assert(class ~= 'Workspace')
        local inst = new(class)
        inst.ClassName = class
        return inst
    end,
}
game = new('Place')
local workspace = new('Workspace', game)
local borders = new('Borders', workspace)
for _, which in { 'first', 'second', 'third' } do new('Border', borders, which) end
new('Spare', workspace)
services.ServerStorage = new('Vault', game)
new('Item', services.ServerStorage, 'stored')
new('ServerStorage', game)
function children(path)
    local inst = game
    for name in string.gmatch(path, '[^.]+') do inst = inst:FindFirstChild(name) end
    local out = {}
    for _, child in kids[inst] do table.insert(out, child.Name .. ':' .. (child:GetAttribute('Which') or '-')) end
    return table.concat(out, ',')
end
"#;

#[test]
fn adding_a_script_that_an_earlier_add_took_in_makes_no_second_one() {
    let fx = Fixture::new("add-script-twice");
    let store = fx.store_arg("Workspace");
    // The first of two new files brings the other into the store as well.
    for (name, text) in [
        ("Early.luau", "return 1\n"),
        ("Late.server.luau", "print(1)\n"),
    ] {
        fs::write(fx.service_dir("Workspace").join(name), text).unwrap();
    }
    let count = |name: &str| {
        let rows = fx.read_store("Workspace").instances;
        rows.iter().filter(|row| row.name == name).count()
    };
    fx.text(&["ba", "-f", &store, "-n", "Early", "-c", "ModuleScript"])
        .ok();
    assert_eq!(count("Late"), 1);
    let late = ["ba", "-f", &store, "-n", "Late", "-c", "Script"];
    for source in [&[][..], &["-p", "Source=\"print(1)\\n\""]] {
        let late = fx.text(&[&late, source].concat()).ok();
        assert_eq!(
            late["adoptedSource"],
            json!("<root>/src/Workspace/Late.server.luau")
        );
        assert_eq!(count("Late"), 1);
    }
    let batch = r#"[{"op":"add","parent":"Workspace","class":"Script","name":"Late"}]"#;
    batch_outcome(&fx, batch, false).unwrap();
    assert_eq!(count("Late"), 1);
    fx.text(&[&late[..], &["-p", "Source=\"print(2)\""]].concat())
        .ok();
    assert_eq!(count("Late"), 2);
}

#[test]
fn a_property_or_attribute_is_found_by_its_name_in_another_case() {
    let fx = Fixture::new("other-case");
    let store = fx.store_arg("Workspace");
    let set = |args: &[&str]| {
        let set = ["bs", "-f", &store, "Lobby.Door", "-p"];
        fx.text(&[&set[..], args].concat()).ok();
        fx.read_store("Workspace").instances[2].clone()
    };
    let door = set(&["owner=Bob"]);
    assert_eq!(door.attributes["Owner"], json!("Bob"));
    assert!(!door.attributes.contains_key("owner"));
    // An attribute written as such is its own, whatever the property is called.
    let door = set(&["@anchored=false"]);
    assert_eq!(door.attributes["anchored"], json!(false));
    assert!(!door.attributes.contains_key("Anchored"));
    assert_eq!(door.properties["Anchored"], json!(true));
    set(&["Fresh=1", "--scope", "property"]);
    set(&["@fresh=5"]);
    let door = set(&["fresh=2", "--scope", "property"]);
    assert_eq!(door.properties["Fresh"], json!(2));
    assert!(!door.properties.contains_key("fresh"));
}

#[test]
fn an_edit_of_all_that_match_leaves_the_instance_it_names() {
    let fx = Fixture::new("where-not-itself");
    let store = fx.store_arg("Workspace");
    let set = [
        "bs",
        "-f",
        &store,
        "--where",
        "is:Workspace",
        "-p",
        "@Seen=true",
    ];
    let said = fx.text(&set).err();
    assert!(said.contains("No instance under Workspace"), "{said}");
    let rows = fx.read_store("Workspace").instances;
    assert!(rows.iter().all(|row| !row.attributes.contains_key("Seen")));
}

#[test]
fn an_edit_of_all_that_match_stays_below_the_instance_it_names() {
    let fx = Fixture::new("where-scope");
    let store = fx.store_arg("Workspace");
    let set = |target: &[&str], value: &str| {
        let query = ["--where", "is:Folder or is:BasePart", "-p", value];
        let set = [&["bs", "-f", &store], target, &query].concat();
        let matched = fx.text(&set).ok()["matched"].clone();
        let instances = fx.read_store("Workspace").instances;
        let marked = instances
            .iter()
            .filter(|row| row.attributes.contains_key("Mark"));
        (
            matched,
            marked
                .map(|row| row.settings_id.clone())
                .collect::<Vec<_>>(),
        )
    };
    let parts = ["door", "border1", "border2"].map(String::from);
    assert_eq!(set(&["Lobby"], "@Mark=1"), (json!(3), parts.to_vec()));
    let all = ["lobby", "door", "border1", "border2", "cafe"].map(String::from);
    assert_eq!(set(&[], "@Mark=2"), (json!(5), all.to_vec()));
}

#[test]
fn a_property_batch_writes_its_values_and_nothing_into_a_read_only_link() {
    let fx = nested_link_fixture("link-property-values");
    let (root, batch) = (fx.path(""), fx.path("panel-edit.json"));
    let edit = |id: &str, class: &str, path: &[&str]| {
        let edit = json!([{
            "service": "ReplicatedStorage", "settingsId": id, "className": class,
            "pathSegments": path, "pathOrdinals": vec![1; path.len()],
            "scope": "attribute", "property": "Mark", "value": "x",
        }]);
        fs::write(&batch, edit.to_string()).unwrap();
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
    let inside = ["ReplicatedStorage", "Outer", "Shared", "Util"];
    let refused = edit("editor:2", "ModuleScript", &inside).err();
    assert_eq!(refused, NESTED_LINK_REFUSAL);
    edit("editor:3", "Folder", &inside[..2]).ok();
    let instances = fx.read_store("ReplicatedStorage").instances;
    let marked = instances
        .iter()
        .filter(|row| row.attributes.contains_key("Mark"));
    let marked = marked.map(|row| (&*row.name, &row.attributes["Mark"]));
    assert_eq!(marked.collect::<Vec<_>>(), [("Outer", &json!("x"))]);
}

#[test]
fn only_what_a_removal_leaves_moves_up_in_the_order_it_had() {
    let before = settings_document(vec![
        settings_instance("ws", "Workspace", "Workspace", None),
        settings_instance("b", "B", "Folder", Some(0)),
        settings_instance("a", "A", "Folder", Some(0)),
        settings_instance("in-a", "InA", "Folder", Some(2)),
        settings_instance("deep", "Deep", "Folder", Some(3)),
        settings_instance("in-b", "InB", "Folder", Some(1)),
        settings_instance("stays", "Stays", "Folder", Some(0)),
    ]);
    let mut after = before.clone();
    after.instances.remove(2);
    after.instances.remove(1);
    for (id, parent) in [("in-a", 0), ("deep", 1), ("in-b", 0), ("stays", 0)] {
        let mut rows = after.instances.iter_mut();
        let row = rows.find(|row| row.settings_id == id).unwrap();
        row.parent_index = Some(parent);
    }
    after.instances.swap(1, 3);
    after.instances[2].parent_index = Some(3);
    let kept =
        crate::bytecode::edit::kept_instance_moves(&before, &after, Path::new("Workspace.renium"));
    let names = kept
        .iter()
        .map(|(child, parent)| [child, parent].map(|path| path.path_segments.join(".")));
    assert_eq!(
        names.collect::<Vec<_>>(),
        [
            ["Workspace.A.InA", "Workspace"],
            ["Workspace.B.InB", "Workspace"]
        ]
    );
}

#[test]
fn a_batch_counts_the_stores_it_changed_and_copies_a_script_in_its_kind_of_file() {
    let fx = Fixture::new("batch-copies");
    let config = fx.source_path("ReplicatedStorage", 2);
    fs::rename(&config, config.with_extension("lua")).unwrap();
    let ops = json!([
        {"op": "set", "path": "ReplicatedStorage.Link", "props": {"Value": "Workspace.Lobby"}},
        {"op": "clone", "path": "ReplicatedStorage.Shared.Config", "name": "Copy"},
    ]);
    let result = run_batch(&fx, &ops.to_string()).unwrap();
    assert_eq!(result["stores"], json!(1), "{result}");
    let copy = config.with_file_name("Copy.lua");
    assert_eq!(fs::read_to_string(copy).unwrap(), super::CONFIG_SOURCE);
}

#[test]
fn a_copy_of_a_script_takes_no_linked_source() {
    let fx = Fixture::new("copy-values");
    let mut store = fx.read_store("ReplicatedStorage");
    let linked = json!("rbxassetid://1");
    let script = &mut store.instances[2];
    script
        .properties
        .insert("LinkedSource".into(), linked.clone());
    fx.write_store("ReplicatedStorage", &store);
    let ops = json!([{"op": "clone", "path": "ReplicatedStorage.Shared", "name": "Copy"}]);
    run_batch(&fx, &ops.to_string()).unwrap();
    let store = fx.read_store("ReplicatedStorage");
    let at = |name: &str| {
        store
            .instances
            .iter()
            .position(|row| row.name == name)
            .unwrap()
    };
    let main = (store.instances.iter()).find(|row| row.parent_index == Some(at("Copy")));
    let main = main.unwrap();
    assert!(!main.properties.contains_key("LinkedSource"));
    assert_eq!(store.instances[2].properties["LinkedSource"], linked);
}

#[cfg(unix)]
#[test]
fn a_removal_takes_the_link_to_a_folder_and_leaves_what_is_behind_it() {
    let fx = Fixture::new("linked-folder");
    let shared = fx.root.join("src/ReplicatedStorage/Shared");
    let behind = fx.root.join("library");
    fs::rename(&shared, &behind).unwrap();
    std::os::unix::fs::symlink(&behind, &shared).unwrap();
    fx.text(&["rm", "ReplicatedStorage", "Shared", "-r", &fx.path("")])
        .ok();
    assert!(
        !fx.names("ReplicatedStorage")
            .contains(&"Shared".to_string())
    );
    assert!(!shared.is_symlink());
    let text = fs::read_to_string(behind.join("Config.luau")).unwrap();
    assert_eq!(text, super::CONFIG_SOURCE);
}
