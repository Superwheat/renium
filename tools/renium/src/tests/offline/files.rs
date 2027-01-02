use std::collections::BTreeMap;

use super::*;

const STORE: &str = "<root>/instances/Workspace.renium";

fn exported(format: &str, output: &str, root_id: &str, instances: usize) -> Value {
    json!({
        "format": format,
        "instances": instances,
        "ok": true,
        "output": output,
        "rootSettingsIds": [root_id],
        "service": "Workspace",
        "settingsFile": STORE,
    })
}

pub(super) fn git(folder: &Path, args: &[&str]) -> bool {
    crate::system::tools::hidden_command("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(["-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"])
        .args(args)
        .current_dir(folder)
        .output()
        .unwrap()
        .status
        .success()
}

fn assert_lobby_model_view(fx: &Fixture, file: &Path) {
    let view = run_at(
        &fx.root,
        CaptureMode::Json,
        &["v", &file.to_string_lossy(), "--json"],
    )
    .ok();
    assert_eq!(view["instanceCount"], json!(5));
    let lobby = &view["roots"][0];
    assert_eq!(lobby["name"], json!("Lobby"));
    assert_eq!(lobby["className"], json!("Folder"));
    assert_eq!(lobby["childCount"], json!(4));
    let door = &lobby["children"][0];
    assert_eq!(
        door["properties"]["Material"],
        json!({"_type": "EnumItem", "enumType": "Enum.Material", "name": "Wood", "value": 512})
    );
    assert_eq!(door["properties"]["Anchored"], json!(true));
    assert_eq!(
        door["properties"]["Size"],
        json!({"_type": "Vector3", "x": 4.0, "y": 8.0, "z": 1.0})
    );
    assert_eq!(door["properties"]["Tags"], json!(["Interactive"]));
    assert_eq!(door["attributes"]["Owner"], json!("Ada"));
    assert_eq!(
        door["attributes"]["Spawn"],
        json!({"_type": "Vector3", "x": 1.0, "y": 2.0, "z": 3.0})
    );
    assert_eq!(
        lobby["children"][1]["properties"]["Transparency"],
        json!(0.25)
    );
    assert_eq!(
        lobby["children"][2]["properties"]["Transparency"],
        json!(0.75)
    );
    assert_eq!(
        lobby["children"][3],
        json!({"childCount": 0, "className": "LocalScript", "name": "Helper", "settingsId": "editor:4", "source": HELPER_IN_STUDIO})
    );
}

#[test]
fn export_model_writes_both_formats_and_views_read_them_back() {
    let fx = Fixture::new("export-model");
    let store = fx.store_arg("Workspace");
    let out = fx.root.join("lobby.rbxm");
    let out_text = out.to_string_lossy().into_owned();
    assert_eq!(
        fx.both(&["bem", "-f", &store, "Lobby", "-o", &out_text]),
        exported("rbxm", "<root>/lobby.rbxm", "lobby", 5)
    );
    let xml = fx.root.join("lobby.rbxmx");
    assert_eq!(
        fx.both(&[
            "bem",
            "-f",
            &store,
            "-i",
            "lobby",
            "-o",
            &xml.to_string_lossy()
        ]),
        exported("rbxmx", "<root>/lobby.rbxmx", "lobby", 5)
    );
    let txt = fx.root.join("lobby.txt");
    assert_eq!(
        fx.text(&["bem", "-f", &store, "Lobby", "-o", &txt.to_string_lossy()])
            .err(),
        "Invalid model format \"txt\". Use rbxm or rbxmx."
    );
    assert_eq!(
        fx.text(&[
            "bem",
            "-f",
            &store,
            "Lobby",
            "-o",
            &txt.to_string_lossy(),
            "--format",
            "xml"
        ])
        .ok()["format"],
        json!("rbxmx")
    );
    assert_eq!(
        fx.text(&["bem", "-f", &store, "-x", "0", "-o", &out_text])
            .ok(),
        exported("rbxm", "<root>/lobby.rbxm", "ws", 9)
    );
    assert_eq!(
        fx.text(&["bem", "-f", &store, "Lobby", "-o", &out_text])
            .ok()["instances"],
        json!(5)
    );
    for file in [&out, &xml] {
        assert_lobby_model_view(&fx, file);
        let file = file.to_string_lossy();
        let door = place_query(&fx, &file, &["Lobby.Door Size.Y>5"], CaptureMode::Text);
        assert_eq!(door.stdout, "Lobby.Door Part\n");
        let same = run_at(&fx.root, CaptureMode::Text, &["cmp", &file, &out_text]);
        assert_eq!(same.ok()["ok"], json!(true));
    }
    let err = |args: &[&str]| {
        fx.text(&[&["bem", "-f", &store], args, &["-o", &out_text]].concat())
            .err()
    };
    assert!(err(&["Nope"]).starts_with("Nope is not in Workspace"));
    assert!(err(&["Border"]).starts_with("Border names 2 instances: "));
    fx.text(&["bem", "-f", &store, "Lobby.Border[2]", "-o", &out_text])
        .ok();
    let alone = fx
        .text(&["bem", "-f", &store, "Target", "-o", &out_text])
        .ok();
    assert_eq!(
        alone["warning"],
        json!(
            "Left empty, as the file does not hold what they refer to: Workspace.Target.Value (to Workspace.Lobby.Door)"
        )
    );
    let project = fx.path("renium.project.jsonc");
    let compared =
        |path: &[&str]| fx.text(&[&["cmp", &out_text, "--project", &project], path].concat());
    for spelled in ["Lobby", r#"["Workspace","Lobby"]"#] {
        let build = ["build", "--project", &project, "--target", spelled];
        fx.text(&[&build[..], &["-o", &out_text]].concat()).ok();
        assert_eq!(
            compared(&["--path", spelled]).ok()["matches"],
            json!(true),
            "{spelled}"
        );
    }
    assert_eq!(
        compared(&["--path", "Workspace.Nope"]).err(),
        "Workspace.Nope is not in the project files"
    );
    for (target, same) in [
        ("Lobby", true),
        ("Lobby.Border[2]", true),
        ("Target", false),
    ] {
        let path = format!("Workspace.{target}");
        fx.text(&["bem", "-f", &store, target, "-o", &out_text])
            .ok();
        let compared = compared(&["--path", &path]).ok();
        assert_eq!(compared["matches"], json!(same), "{target}: {compared}");
        assert_eq!(
            compared["subtrees"]["before"],
            compared["subtrees"]["after"]
        );
    }
    assert_eq!(
        compared(&[]).err(),
        "A model says nothing of where its instance stands. Name the one instance to compare it with: `rbx cmp <root>/lobby.rbxm --path SERVICE.PATH`"
    );
    assert!(err(&["-i", "nope"]).starts_with("nope is not in Workspace"));
    assert!(err(&["Lobby", "-i", "lobby"]).starts_with("Give the target once"));
    let missing = fx.store_arg("StarterGui");
    assert!(
        fx.text(&["bem", "-f", &missing, "-n", "X", "-o", &out_text])
            .err()
            .contains("StarterGui has no instances in the project files")
    );
}

#[test]
fn import_model_adds_the_tree_with_unique_names_sources_and_references() {
    let fx = Fixture::new("import-model");
    let store = fx.store_arg("Workspace");
    let replicated = fx.store_arg("ReplicatedStorage");
    let lobby = fx.root.join("lobby.rbxm");
    let lobby_text = lobby.to_string_lossy().into_owned();
    // A model is read by its content, whatever its name says.
    let export = ["bem", "-f", &store, "Lobby", "-o", &lobby_text];
    fx.text(&[&export[..], &["--format", "rbxmx"]].concat())
        .ok();
    assert_eq!(
        fx.text(&["bim", "-f", &replicated, "Shared", "--model", &lobby_text])
            .ok(),
        json!({
            "imported": ["ReplicatedStorage.Shared.Lobby"],
            "instances": 5,
            "changedPaths": ["<root>/instances/ReplicatedStorage.renium", "<root>/src/ReplicatedStorage/Shared/Lobby/Helper.client.luau"],
            "model": "<root>/lobby.rbxm",
            "ok": true,
            "rootSettingsIds": ["editor:4"],
            "service": "ReplicatedStorage",
            "settingsFile": "<root>/instances/ReplicatedStorage.renium",
            "settingsIds": ["editor:4", "editor:5", "editor:6", "editor:7", "editor:8"],
            "sourceWrites": [{"path": "<root>/src/ReplicatedStorage/Shared/Lobby/Helper.client.luau", "settingsId": "editor:8"}],
        })
    );
    assert_eq!(
        fs::read_to_string(
            fx.root
                .join("src/ReplicatedStorage/Shared/Lobby/Helper.client.luau")
        )
        .unwrap(),
        HELPER_IN_STUDIO
    );
    assert_eq!(
        fx.read_store("ReplicatedStorage").instances[5].properties["Material"],
        json!({"_type": "EnumItem", "name": "Wood"})
    );
    assert_eq!(
        fx.read_store("ReplicatedStorage").instances[5].attributes["Owner"],
        json!("Ada")
    );
    let again = fx
        .json(&[
            "bim",
            "-f",
            &replicated,
            "--model",
            &lobby_text,
            "-I",
            "Shared",
        ])
        .ok();
    assert_eq!(
        again["sourceWrites"][0]["path"],
        json!("<root>/src/ReplicatedStorage/Shared/Lobby Copy/Helper.client.luau")
    );
    assert_eq!(
        fx.read_store("ReplicatedStorage").instances[9].name,
        "Lobby Copy"
    );
    let kit = fx.root.join("kit.rbxm");
    write_model_file(&kit, &sample_model_dom());
    let kit_text = kit.to_string_lossy().into_owned();
    let at_root = fx
        .text(&["bim", "-f", &store, "--model", &kit_text, "--no-parent"])
        .ok();
    assert_eq!(at_root["rootSettingsIds"], json!(["editor:9"]));
    assert_eq!(
        at_root["sourceWrites"],
        json!([{"path": "<root>/src/Workspace/Kit/Setup.luau", "settingsId": "editor:b"}])
    );
    assert_eq!(
        fx.both(&["bg", "-f", &store, "Kit.Primary", "Value"]),
        json!({"_type": "Ref", "pathOrdinals": [1, 1, 1], "pathSegments": ["Workspace", "Kit", "Base"], "settingsId": "editor:a"})
    );
    assert_eq!(
        fx.both(&["bg", "-f", &store, "Kit.Base", "Transparency"]),
        json!(0.5)
    );
    assert_eq!(
        fx.text(&["bim", "-f", &store, "--model", &kit_text, "-N", "Café ☕"])
            .ok()["sourceWrites"][0]["path"],
        json!("<root>/src/Workspace/Café ☕/Kit/Setup.luau")
    );
    assert_eq!(
        fx.text(&["bim", "-f", &store, "--model", &kit_text, "-x", "7"])
            .ok()["sourceWrites"][0]["path"],
        json!("<root>/src/Workspace/Café ☕/Kit Copy/Setup.luau")
    );
    assert_eq!(
        fx.text(&["bim", "-f", &store, "--model", &kit_text, "-N", "Target"])
            .ok()["sourceWrites"][0]["path"],
        json!("<root>/src/Workspace/Target/Kit/Setup.luau")
    );
    assert_eq!(
        fx.text(&["bim", "-f", &store, "--model", &kit_text, "-C", "Script"])
            .ok()["sourceWrites"][0]["path"],
        json!("<root>/src/Workspace/Spawner/Kit/Setup.luau")
    );
    let missing = fx.store_arg("StarterGui");
    let seeded = fx.text(&["bim", "-f", &missing, "--model", &kit_text]).ok();
    assert_eq!(seeded["rootSettingsIds"], json!(["editor:1"]));
    assert_eq!(
        fx.names("StarterGui"),
        ["StarterGui", "Kit", "Base", "Setup", "Primary"]
    );
    let err = |args: &[&str]| {
        fx.text(&[&["bim", "-f", &store, "--model"], args].concat())
            .err()
    };
    assert!(err(&[&kit_text, "-I", "nope"]).starts_with("nope is not in Workspace"));
    assert!(err(&[&kit_text, "Lobby.Border"]).starts_with("Lobby.Border names 2 instances: "));
    assert!(err(&[&fx.path("nope.rbxm")]).starts_with("Failed to read"));
    let txt = fx.root.join("kit.txt");
    fs::copy(&kit, &txt).unwrap();
    assert_eq!(
        err(&[&txt.to_string_lossy()]),
        "Invalid model format \"txt\". Use rbxm or rbxmx."
    );
    let linked = fx.root.join("linked.rbxm");
    let mut dom = sample_model_dom();
    let model = dom.root().children()[0];
    dom.insert(model, rbx_dom_weak::InstanceBuilder::new("PackageLink"));
    write_model_file(&linked, &dom);
    let imported = fx
        .text(&["bim", "-f", &store, "--model", &linked.to_string_lossy()])
        .ok();
    let told = imported["warning"].as_str().unwrap();
    assert!(
        told.starts_with("Linked Roblox packages in the model: 1."),
        "{told}"
    );
    let is_link = |instance: &SettingsBytecodeInstance| instance.class_name == "PackageLink";
    assert!(!fx.read_store("Workspace").instances.iter().any(is_link));
}

#[test]
fn a_child_that_only_the_project_has_is_told_after_a_luau_error() {
    let fx = Fixture::new("missing-child");
    let _project = crate::app::context::select_automation_for_thread(None, fx.root.clone(), None);
    let told = |missing: &str, path: &str| {
        crate::bytecode::saved_children_line(&format!(
            "Main:3: {missing} is not a valid member of Folder \"{path}\""
        ))
    };
    let line = told("Door", "Workspace.Lobby").unwrap();
    assert!(
        line.starts_with("the project has Door in Workspace.Lobby; "),
        "{line}"
    );
    assert_eq!(told("Window", "Workspace.Lobby"), None);
    assert_eq!(told("Door", "Workspace.Nowhere"), None);
    assert_eq!(told("Door", "StarterGui.Lobby"), None, "it has no store");
    assert_eq!(told("Door", "Players.Ann"), None);
    let other = crate::bytecode::saved_children_line("Main:3: attempt to index nil with 'Door'");
    assert_eq!(other, None);
}

fn built(format: &str, output: &str) -> Value {
    json!({
        "base": null,
        "baseSource": null,
        "format": format,
        "instances": 16,
        "ok": true,
        "output": output,
        "serviceCount": 5,
        "services": ["Workspace", "ReplicatedStorage", "ServerScriptService"],
        "warning": null,
    })
}

fn place_query(fx: &Fixture, file: &str, args: &[&str], mode: CaptureMode) -> Outcome {
    run_at(&fx.root, mode, &[&["q", file], args].concat())
}

fn assert_place_query_values(fx: &Fixture, file: &str) {
    let records = |args: &[&str]| place_query(fx, file, args, CaptureMode::Json).ok();
    assert_eq!(
        records(&["-n", "Door", "--props", "Anchored,Color"]),
        json!({
            "input": format!("<root>/{}", Path::new(file).file_name().unwrap().to_str().unwrap()),
            "matches": [{"className": "Part", "name": "Door", "path": ["Workspace", "Lobby", "Door"], "props": {"Anchored": true, "Color": {"_type": "Color3", "b": 0.0, "g": 0.501960813999176, "r": 1.0}}}],
            "ok": true,
            "searched": 16,
        })
    );
    assert_eq!(
        records(&["-n", "Border"])["matches"],
        json!([
            {"className": "Part", "name": "Border", "path": ["Workspace", "Lobby", "Border"]},
            {"className": "Part", "name": "Border", "ordinals": [1, 1, 2], "path": ["Workspace", "Lobby", "Border"]},
        ])
    );
    let limited = records(&["-n", "Border", "--limit", "1"]);
    assert_eq!(limited["matches"].as_array().unwrap().len(), 1);
    assert_eq!(
        (&limited["truncated"], &limited["matched"]),
        (&json!(true), &json!(2))
    );
    let derived = &records(&["-n", "Door", "--props", "Position,Bogus,CanCollide"])["matches"][0];
    let position = json!({"_type": "Vector3", "x": 0.0, "y": 4.0, "z": 0.0});
    assert_eq!(
        derived["props"],
        json!({"CanCollide": true, "Position": position})
    );
    assert_eq!(derived["unknown"], json!(["Bogus"]));
    assert_eq!(derived["defaulted"], json!(["CanCollide"]));
    assert_eq!(
        records(&["-n", "Café ☕", "--props", "all"])["matches"][0]["props"],
        json!({})
    );
}

fn assert_place_query_text(fx: &Fixture, file: &str) {
    let spawner = format!("Workspace.Spawner Script Source={SPAWNER_SOURCE:?}");
    let helper = format!("Workspace.Lobby.Helper LocalScript Source={HELPER_IN_STUDIO:?}");
    let borders = "Workspace.Lobby:\n Border[1] Part\n Border[2] Part";
    let door = "Workspace.Lobby.Door Part";
    for (args, lines) in [
        (
            &[
                "-n",
                "Door",
                "--props",
                "Anchored,Material,Size,CFrame,Parent",
            ][..],
            "Workspace.Lobby.Door Part Anchored=true CFrame=0,4,0;0,0,0 Material=Wood Parent=Workspace.Lobby Size=4,8,1",
        ),
        (
            &["-n", "Door", "--props", "Bogus,CanCollide"],
            "Workspace.Lobby.Door Part CanCollide=true (class default)\nBogus: no property of a class shown",
        ),
        (
            &["-n", "Workspace", "--props", "Gravity,Name"],
            "Workspace Workspace Gravity=120 Name=Workspace",
        ),
        (
            &["-n", "Target", "--props", "Value"],
            "Workspace.Target ObjectValue Value=Workspace.Lobby.Door",
        ),
        (&["-n", "Border"], borders),
        (&["-n", "Border", "--limit", "1", "--all"], borders),
        (
            &["-n", "Border", "-l", "1"],
            "Workspace.Lobby.Border[1] Part\n1 of 2 shown; --all or -l N shows more",
        ),
        (
            &["-n", "Door", "-F", "size.y,@Owner"],
            "Workspace.Lobby.Door Part Size.Y=8 @Owner=Ada",
        ),
        (&["Lobby.Border[2]"], "Workspace.Lobby.Border[2] Part"),
        (&["ClassName=Script", "--props", "Source"], &spawner),
        (&["-c", "LocalScript", "--props", "Source"], &helper),
        (&["--source", "spawn"], "Workspace.Spawner Script"),
        (
            &["--source", "SPAWN"],
            "Workspace.Spawner Script\nnothing matches in this letter case; shown is what does in another",
        ),
        (&["--source", "nope"], "no matches"),
        (
            &["Nope"],
            "no matches; script source is searched with -s TEXT",
        ),
        (&["Doorr"], "no matches; nearest names: Door"),
        (&["Workspace.Lobby.Door"], door),
        (&["workspace.café ☕"], "Workspace.Café ☕ Folder"),
        (&["lobby/door"], door),
        (&["is:Part Size.Y>5"], door),
        (&["class:Part name:Door"], door),
        (
            &["Value.Anchored=true Value.Parent.Name=Lobby"],
            "Workspace.Target ObjectValue\nReplicatedStorage.Link ObjectValue",
        ),
        (
            &["is:Part", "--count-by", "Material,Parent.ClassName"],
            "Material: 2 different\n2 Plastic\n1 Wood\nParent.ClassName: 1 different\n3 Folder",
        ),
        (&["is:deprecated"], "no matches"),
        (
            &["is:Folder", "-c", "Workspace"],
            "no matches; `-c Workspace` asks for the service itself; `Workspace --where QUERY` searches below it",
        ),
        (&["Color=#ff8000 Material=Wood"], door),
        (&["-c", "BasePart", "@Owner"], door),
        (&["@Owner=Ada"], door),
        (&["Workspace.Lobby", "-n", "Door"], door),
        (&["lobby", "-n", "Door"], door),
        (
            &["is:Folder"],
            "Workspace:\n Lobby Folder\n Café ☕ Folder\nReplicatedStorage.Shared Folder",
        ),
    ] {
        let run = place_query(fx, file, args, CaptureMode::Text);
        assert_eq!(run.error, None, "{args:?}");
        assert_eq!(run.stdout.trim_end(), lines, "{args:?}");
    }
    let err = |args: &[&str]| place_query(fx, file, args, CaptureMode::Text).err();
    assert_eq!(err(&[]), "Provide a query, --name, --class, or --source");
    assert!(err(&["-n", "Door", "--props", ","]).contains("--props needs property names or all"));
    assert_eq!(
        err(&["Workspace.Loby", "-n", "Door"]),
        "Nothing is at Workspace.Loby; nearest names: Lobby"
    );
}

/// `rbx f` in the project and `rbx q` in the place built from it read a
/// condition alike.
fn assert_f_and_q_agree(fx: &Fixture, place: &str) {
    let root = fx.path("");
    for line in [
        "ba StarterGui -n Main -c ScreenGui",
        "ba StarterGui.Main -n Icon -c ImageLabel -p Image=rbxassetid://98579817733785",
        "ba StarterGui.Main -n Title -c TextLabel -p Font=FredokaOne -p Text=Shop",
        "ba ServerScriptService -n Off -c Script -p Disabled=true",
        "ba Workspace -n Rig -c Model",
        "ba Workspace.Rig -n Base -c Part -p Position=0,30,0 -p Transparency=0.10004",
    ] {
        let project = fx.path("renium.project.jsonc");
        let words = line.split(' ').chain(["--project", &project]);
        fx.text(&words.collect::<Vec<_>>()).ok();
    }
    fx.both(&["bep", "-r", &root, "-o", place]);
    let door = "Workspace.Lobby.Door";
    for (asked, found) in [
        (&["Disabled=true"][..], "ServerScriptService.Off"),
        (&["is:BaseScript Enabled=false"], "ServerScriptService.Off"),
        (&["Enabled=true is:LocalScript"], "Workspace.Lobby.Helper"),
        (&["98579817733785"], "StarterGui.Main.Icon"),
        (&["rbxassetid://98579817733785"], "StarterGui.Main.Icon"),
        (&["Font=FredokaOne"], "StarterGui.Main.Title"),
        (&["is:Model Position.Y>29"], "Workspace.Rig"),
        (&["is:Model Position.Y<29"], ""),
        (&["Transparency=.10004"], "Workspace.Rig.Base"),
        (&["--where", "Tags=Interactive"], door),
        (&["-t", "Interactive", "-t", "Other"], door),
        (&["-a", "Owner=Ada"], door),
        (&["-p", "Size.Y>5", "-p", "Anchored=true"], door),
        (&["-n", "Door", "-n", "Nope"], door),
        (
            &["-c", "Model", "-c", "ScreenGui"],
            "StarterGui.Main Workspace.Rig",
        ),
        (&["-c", "Model,ScreenGui"], "StarterGui.Main Workspace.Rig"),
        (&["\"Workspace.Lobby.Door\""], door),
        (&["-n", "door"], door),
        (&["@Owner=ada"], door),
    ] {
        let found = found.split_terminator(' ').collect::<Vec<_>>();
        let of_files = fx.both(&[&["f", "-r", &root], asked].concat());
        let paths = of_files.as_array().unwrap().iter();
        let paths = paths.map(|found| found["path"].as_str().unwrap());
        assert_eq!(paths.collect::<Vec<_>>(), found, "f {asked:?}");
        let of_place = fx.json(&[&["q", place], asked].concat()).ok();
        let paths = of_place["matches"].as_array().unwrap().iter();
        let paths = paths.map(|found| found["path"].as_array().unwrap());
        let paths = paths.map(|names| Vec::from_iter(names.iter().filter_map(Value::as_str)));
        let mut paths = Vec::from_iter(paths.map(|names| names.join(".")));
        paths.sort_unstable();
        assert_eq!(paths, found, "q {asked:?}");
    }
}

#[test]
fn every_comma_separated_option_can_be_repeated() {
    fn check(command: &clap::Command, path: &str) -> usize {
        let mut lists = 0;
        for argument in command.get_arguments() {
            let help = argument.get_help().map(ToString::to_string);
            if help.is_some_and(|help| help.contains("comma-separated")) {
                assert!(
                    matches!(argument.get_action(), clap::ArgAction::Append)
                        && argument.get_value_delimiter() == Some(','),
                    "{path} {}",
                    argument.get_id()
                );
                lists += 1;
            }
        }
        let below = command
            .get_subcommands()
            .map(|command| check(command, &format!("{path} {}", command.get_name())));
        lists + below.sum::<usize>()
    }
    assert!(check(&crate::cli::command(), "rbx") >= 12);
}

#[test]
fn a_built_place_has_the_folders_studio_gives_only_a_new_starter_player() {
    let fx = Fixture::new("built-starter-player");
    let look = fx.path("src/StarterPlayer/StarterCharacterScripts/Look.client.luau");
    fs::create_dir_all(Path::new(&look).parent().unwrap()).unwrap();
    fs::write(look, "print(1)\n").unwrap();
    let place = fx.path("build.rbxl");
    fx.text(&["bep", "-r", &fx.path(""), "-o", &place]).ok();
    let found = fx.json(&["q", &place, "is:Instance", "--all"]).ok();
    let paths = found["matches"].as_array().unwrap().iter();
    let paths = paths.map(|found| found["path"].as_array().unwrap());
    let paths = paths.map(|names| Vec::from_iter(names.iter().filter_map(Value::as_str)).join("."));
    let mut paths = Vec::from_iter(paths.filter(|path| path.starts_with("StarterPlayer.")));
    paths.sort_unstable();
    assert_eq!(
        paths,
        [
            "StarterPlayer.StarterCharacterScripts",
            "StarterPlayer.StarterCharacterScripts.Look",
            "StarterPlayer.StarterPlayerScripts",
        ]
    );
}

#[test]
fn export_place_builds_the_project_and_queries_read_the_saved_values() {
    let fx = Fixture::new("export-place");
    let root = fx.path("");
    let place = fx.root.join("build.rbxl");
    let place_text = place.to_string_lossy().into_owned();
    let half_written = fx.root.join("build.rbxl.2000000000-3.renium-tmp");
    fs::write(&half_written, "of a killed build").unwrap();
    assert_eq!(
        fx.both(&["bep", "-r", &root, "-o", &place_text]),
        built("rbxl", "<root>/build.rbxl")
    );
    assert!(!half_written.exists());
    let xml = fx.root.join("build.rbxlx");
    let xml_text = xml.to_string_lossy().into_owned();
    assert_eq!(
        fx.both(&["bep", "-r", &root, "-o", &xml_text]),
        built("rbxlx", "<root>/build.rbxlx")
    );
    let txt = fx.root.join("build.txt");
    assert_eq!(
        fx.text(&["bep", "-r", &root, "-o", &txt.to_string_lossy()])
            .err(),
        "Invalid place format \"txt\". Use rbxl or rbxlx."
    );
    assert_eq!(
        fx.text(&[
            "bep",
            "-r",
            &root,
            "-o",
            &txt.to_string_lossy(),
            "--format",
            "rbxlx"
        ])
        .ok()["format"],
        json!("rbxlx")
    );
    let build = ["bep", "-r", &root, "-o", &place_text];
    let partial = fx
        .text(&[&build[..], &["-s", "Workspace,ReplicatedStorage"]].concat())
        .ok();
    assert_eq!(
        partial["services"],
        json!(["Workspace", "ReplicatedStorage"])
    );
    let repeated = ["-s", "workspace", "-s", "ReplicatedStorage"];
    assert_eq!(
        fx.text(&[&build[..], &repeated].concat()).ok()["services"],
        partial["services"]
    );
    assert_eq!(partial["serviceCount"], json!(4));
    assert_eq!(partial["instances"], json!(15));
    let refused = fx.text(&["bep", "-r", &root, "-o", &place_text, "-s", "Bogus"]);
    assert!(
        (refused.err()).starts_with("`Bogus` is no service Renium syncs; those are Workspace,")
    );
    assert!(
        fx.text(&[
            "bep",
            "-r",
            &root,
            "-o",
            &place_text,
            "--base",
            &fx.path("nope.rbxl")
        ])
        .err()
        .starts_with("Failed to read")
    );
    let nowhere = "No Renium project in <root>/nowhere; create one with `rbx init <root>/nowhere`";
    assert_eq!(
        fx.text(&["bep", "-r", &fx.path("nowhere"), "-o", &place_text])
            .err(),
        nowhere
    );
    let saved = fx.root.join("saved.rbxl");
    write_place_file(&saved, &sample_place_dom());
    for (asked, held) in [
        ("all", json!({"Anchored": false, "Transparency": 0.0})),
        ("Anchored", json!({"Anchored": false})),
    ] {
        let pad = ["-n", "Pad", "--props", asked];
        let pad = place_query(&fx, &saved.to_string_lossy(), &pad, CaptureMode::Json).ok();
        let pad = &pad["matches"][0];
        assert_eq!((&pad["props"], &pad["defaulted"]), (&held, &Value::Null));
    }
    let with_base = fx
        .text(&[
            "bep",
            "-r",
            &root,
            "-o",
            &place_text,
            "--base",
            &saved.to_string_lossy(),
        ])
        .ok();
    assert_eq!(with_base["base"], json!("<root>/saved.rbxl"));
    assert_eq!(with_base["baseSource"], json!("argument"));
    assert_eq!(with_base["instances"], json!(15));
    assert_eq!(
        fx.both(&["bep", "-r", &root, "-o", &place_text]),
        built("rbxl", "<root>/build.rbxl")
    );

    for file in [&place_text, &xml_text] {
        let lighting = ["-c", "Lighting", "--props", "all"];
        assert_eq!(
            place_query(&fx, file, &lighting, CaptureMode::Json).ok()["matches"][0]["props"],
            json!({
                "Attributes": {"RBX_LightingTechnologyUnifiedMigration": true},
                "Technology": "Enum.Technology.Unified",
            }),
            "a place without a Lighting in its files is not converted as it opens"
        );
        assert_place_query_values(&fx, file);
        assert_place_query_text(&fx, file);
    }
    assert_f_and_q_agree(&fx, &place_text);
    assert!(
        run_at(
            &fx.root,
            CaptureMode::Text,
            &["q", &fx.path("nope.rbxl"), "Door"]
        )
        .err()
        .starts_with("Place file does not exist")
    );
    assert_eq!(
        run_at(
            &fx.root,
            CaptureMode::Text,
            &["q", &txt.to_string_lossy(), "Door"]
        )
        .err(),
        "Invalid place format \"txt\". Use rbxl or rbxlx."
    );
    assert!(
        run_at(
            &fx.root,
            CaptureMode::Text,
            &["cmp", &txt.to_string_lossy(), &place_text, "--full"]
        )
        .err()
        .contains("Invalid place format \"txt\"")
    );
    let bogus = fx.root.join("bogus.rbxl");
    fs::write(&bogus, b"not a place").unwrap();
    assert!(
        run_at(
            &fx.root,
            CaptureMode::Text,
            &["q", &bogus.to_string_lossy(), "Door"]
        )
        .err()
        .contains("bogus.rbxl")
    );
}

/// Moved by hand: the Folder goes along unless it holds more than scripts.
#[test]
fn a_build_takes_a_folder_along_with_its_moved_scripts() {
    let fx = Fixture::new("export-moved-folder");
    let (root, place) = (fx.path(""), fx.path("build.rbxl"));
    let build = || fx.text(&["bep", "-r", &root, "-o", &place]).ok();
    let before = build();
    let shared = fx.path("src/ReplicatedStorage/Shared");
    fs::rename(&shared, format!("{shared}2")).unwrap();
    let moved = build();
    assert_eq!(moved["instances"], before["instances"]);
    assert_eq!(moved["warning"], json!(null));
    let mut store = fx.read_store("ReplicatedStorage");
    let mut rows = store.instances.iter_mut();
    let folder = rows.find(|row| row.name == "Shared").unwrap();
    folder.attributes.insert("Owner".to_string(), json!("Ann"));
    fx.write_store("ReplicatedStorage", &store);
    assert_eq!(
        build()["warning"],
        json!(
            "Still built as Folders though their script files are gone: ReplicatedStorage.Shared. `rbx br ReplicatedStorage.Shared` removes one"
        )
    );
}

#[test]
fn a_store_from_elsewhere_cannot_write_to_the_terminal_or_name_a_folder_outside_the_sources() {
    let fx = Fixture::new("hostile-store");
    let mut document = fx.read_store("Workspace");
    let mut hostile = SettingsBytecodeInstance::new(
        "id\u{1b}[0m".to_string(),
        "a\u{1b}]0;title\u{7}\nb".to_string(),
        "Folder\r".to_string(),
        Some(0),
    );
    hostile
        .properties
        .insert("Key\u{8}".to_string(), json!("\u{1b}\u{9b}2J\u{202e}"));
    hostile.attributes.insert("At\ttr".to_string(), json!(true));
    document.instances.push(hostile);
    fx.write_store("Workspace", &document);
    let shown = concat!(
        "= Workspace/a\\u{1b}]0;title\\u{7}\\u{a}b [Folder\\u{d}] id=id\\u{1b}[0m\n",
        "  Key\\u{8} = \"\\u001b\\u{9b}2J\\u{202e}\"\n",
        "  @At\\u{9}tr = true\n",
    );
    let kept = concat!(
        "Workspace/a\\u{1b}]0;title\\u{7}\\u{a}b [\"Folder\\r\"] \"id\\u001b[0m\" in ws\n",
        "  \"Key\\b\" = \"\\u001b\\u009b2J\\u202e\"\n",
        "  @\"At\\ttr\" = true\n",
    );
    for (command, lines) in [("v", shown), ("vct", kept)] {
        let text = fx.text(&[command, &fx.store_arg("Workspace")]);
        assert_eq!(text.error, None);
        assert!(
            !text
                .stdout
                .chars()
                .any(|ch| ch != '\n' && (ch.is_control() || ch == '\u{202e}')),
            "{command} printed a control character: {:?}",
            text.stdout
        );
        assert!(text.stdout.contains(lines), "{}", text.stdout);
    }

    let mut instances = vec![
        settings_instance("root", "StarterGui", "StarterGui", None),
        settings_instance("big", "Big", "Folder", Some(0)),
        settings_instance("small", "Small.v1", "Folder", Some(0)),
        settings_instance("leaf", "Leaf", "Frame", Some(2)),
    ];
    instances.extend((0..250).map(|index| {
        settings_instance(
            format!("row{index}"),
            format!("Row{index}"),
            "Frame",
            Some(1),
        )
    }));
    fx.write_store("StarterGui", &settings_document(instances));
    let store = fx.store_arg("StarterGui");
    let view = |arguments: &[&str]| fx.text(&[&["v", store.as_str()], arguments].concat());
    let version = crate::settings::bytecode::SETTINGS_BINARY_VERSION;
    let head = format!("# renium store v{version}: 254 instances\n");
    assert_eq!(
        view(&[]).stdout,
        format!(
            "{head}{}",
            concat!(
                "= StarterGui [StarterGui] 253 inside\n",
                "= StarterGui/Big [Folder] 250 inside\n",
                "= StarterGui/Small.v1 [Folder] 1 inside\n",
                "# Outline. Add a path such as `StarterGui/Small.v1` to print one part, or --all for every instance\n",
            )
        )
    );
    assert_eq!(
        view(&["StarterGui.Small.v1"]).stdout,
        concat!(
            "# 2 of 254 instances\n",
            "= StarterGui/Small.v1 [Folder] id=small\n",
            "= StarterGui/Small.v1/Leaf [Frame] id=leaf\n",
        )
    );
    let outline = view(&["StarterGui/Big"]).stdout;
    assert_eq!(outline.lines().count(), 64, "{outline}");
    assert!(outline.contains("\nand 190 more beside them\n"));
    assert_eq!(view(&["--all"]).stdout.lines().count(), 255);
    let part = fx
        .json(&["v", &store, "StarterGui.Small.v1", "--json"])
        .ok();
    assert_eq!(part["roots"][0]["children"][0]["name"], json!("Leaf"));
    assert!(
        view(&["StarterGui.Nope"])
            .err()
            .starts_with("The file holds no StarterGui.Nope;")
    );

    // `...renium` has the stem `..`, which as a service would be the folder
    // above the sources.
    let fx = Fixture::new("store-name");
    fs::copy(
        fx.store("Workspace"),
        fx.store("Workspace").with_file_name("...renium"),
    )
    .unwrap();
    // Roblox runs a player's scripts only from the two containers it has for them.
    let containers = ["StarterCharacterScripts", "StarterPlayerScripts"];
    for container in containers {
        let folder = fx.root.join("src/StarterPlayer").join(container).join("UI");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("Menu.client.luau"), "return 1\n").unwrap();
    }
    let built = fx
        .json(&["bep", "-r", &fx.path(""), "-o", &fx.path("built.rbxl")])
        .ok();
    assert_eq!(
        built["services"],
        json!([
            "Workspace",
            "ReplicatedStorage",
            "ServerScriptService",
            "StarterPlayer"
        ])
    );
    let shown = fx.text(&["q", &fx.path("built.rbxl"), "Scripts"]).stdout;
    for container in containers {
        assert!(
            shown.contains(&format!(" {container} {container}")),
            "{shown}"
        );
    }
    let explained = fx.json(&[
        "xp",
        "src/Workspace",
        "--project",
        &fx.path("renium.project.jsonc"),
    ]);
    assert_eq!(explained.error, None);
}

fn sorted_services() -> Vec<&'static str> {
    let mut services = crate::roblox::services::DEFAULT_SYNC_SERVICES.to_vec();
    services.sort_unstable();
    services
}

#[test]
fn import_place_creates_a_project_and_records_the_build_base() {
    let fx = Fixture::new("import-place");
    let saved = fx.root.join("saved.rbxl");
    write_place_file(&saved, &sample_place_dom());
    let saved_text = saved.to_string_lossy().into_owned();
    let fresh = fx.path("fresh");
    let services = sorted_services();
    let stores = (services.iter()).map(|service| format!("instances/{service}.renium"));
    let folders = services.iter().map(|service| format!("src/{service}"));
    let changed = stores.chain(folders).take(20).collect::<Vec<_>>();
    let mut imported = fx.text(&["pi", &saved_text, "-r", &fresh]).ok();
    for undo in ["historyId", "recovery"] {
        assert!(imported.as_object_mut().unwrap().remove(undo).is_some());
    }
    assert_eq!(
        imported,
        json!({"changedPathCount": 36, "changedPaths": changed, "importBase": true, "instances": 8, "ok": true, "services": 18})
    );
    assert!(fx.exists("fresh/renium.project.jsonc"));
    assert!(fx.exists("fresh/.renium/import-base.json"));
    assert_eq!(
        fs::read_to_string(fx.root.join("fresh/src/Workspace/Spawner.server.luau")).unwrap(),
        "print('spawn')\n"
    );
    assert_eq!(
        fs::read_to_string(
            fx.root
                .join("fresh/src/ReplicatedStorage/Shared/Config.luau")
        )
        .unwrap(),
        "return { rounds = 3 }\r\n"
    );
    assert_eq!(
        fx.both(&["tr", "Workspace", "--depth", "3", "-r", &fresh]),
        json!([
            {"c": "Workspace", "cc": 3, "ch": ["2", "6", "7"], "id": "1", "n": "Workspace", "ords": [1]},
            {"c": "Folder", "cc": 3, "ch": ["3", "4", "5"], "id": "2", "n": "Lobby", "ords": [1, 1]},
            {"c": "Part", "cc": 0, "id": "3", "n": "Door", "ords": [1, 1, 1]},
            {"c": "Part", "cc": 0, "id": "4", "n": "Pad", "ords": [1, 1, 1]},
            {"c": "Part", "cc": 0, "id": "5", "n": "Pad", "ords": [1, 1, 2]},
            {"c": "Script", "cc": 0, "id": "6", "n": "Spawner", "ords": [1, 1]},
            {"c": "ObjectValue", "cc": 0, "id": "7", "n": "Target", "ords": [1, 1]},
        ])
    );
    assert_eq!(
        fx.both(&["in", "Workspace", "Target", "-F", "props", "-r", &fresh]),
        json!({"props": {"Value": {"_type": "Ref", "pathOrdinals": [1, 1, 1], "pathSegments": ["Workspace", "Lobby", "Door"], "settingsId": "3"}}})
    );
    let fresh_store = fx.path("fresh/instances/Workspace.renium");
    assert_eq!(
        fx.both(&["bg", "-f", &fresh_store, "-p", "Gravity"]),
        json!(150.0)
    );
    assert_eq!(
        fx.both(&["bg", "-f", &fresh_store, "Door", "Anchored"]),
        json!(true)
    );
    assert_eq!(
        fx.both(&["bg", "-f", &fresh_store, "Door", "Transparency"]),
        json!(0.5)
    );
}

#[test]
fn builds_of_a_partly_imported_place_take_the_rest_from_it_every_time() {
    use rbx_dom_weak::InstanceBuilder;
    let fx = Fixture::new("import-base");
    let (place, part) = (fx.path("place.rbxl"), fx.path("part"));
    let project = fx.path("part/renium.project.jsonc");
    let write_place = |gravity: f32| {
        let mut dom = sample_place_dom();
        let (root, workspace) = (dom.root_ref(), dom.root().children()[0]);
        let lobby = dom.get_by_ref(workspace).unwrap().children()[0];
        let storage = dom.root().children()[1];
        let workspace = dom.get_by_ref_mut(workspace).unwrap();
        (workspace.properties).insert("Gravity".into(), gravity.into());
        let http = InstanceBuilder::new("HttpService").with_property("HttpEnabled", true);
        let http = dom.insert(root, http);
        let above = dom.insert(http, InstanceBuilder::new("Folder").with_name("Above"));
        let refers = |name: &str, to| {
            InstanceBuilder::new("ObjectValue")
                .with_name(name)
                .with_property("Value", rbx_dom_weak::types::Variant::Ref(to))
        };
        let far = dom.insert(storage, refers("Far", lobby));
        dom.insert(above, refers("Below", far));
        write_place_file(Path::new(&place), &dom);
    };
    let held = |file: &str| {
        let dom = rbx_binary::from_reader(fs::File::open(file).unwrap()).unwrap();
        let of = |class: &str, name: &str| {
            let mut found = dom.descendants().filter(|row| row.class == class);
            found.next()?.properties.get(&name.into()).cloned()
        };
        (
            of("HttpService", "HttpEnabled") == Some(true.into()),
            of("Workspace", "Gravity") == Some(90.0f32.into()),
            [
                ("ReplicatedStorage.Far", "Workspace.Lobby"),
                ("HttpService.Above.Below", "ReplicatedStorage.Far"),
            ]
            .map(|(from, to)| {
                place_reference_target(Path::new(file), from, "Value").as_deref() == Some(to)
            }),
        )
    };
    let whole = |changed| (true, changed, [true; 2]);
    write_place(150.0);
    fx.text(&["pi", &place, "-r", &part, "-s", "ReplicatedStorage"])
        .ok();
    let compared = fx.text(&["cmp", &place, "--full", "--project", &project]);
    assert_eq!(compared.ok()["matches"], json!(true));
    assert_eq!(
        fx.text(&["cmp", &part, &place, "--full"]).err(),
        "ReplicatedStorage.Far.Value refers to Workspace.Lobby, which the project does not hold. Compare the services it holds with `rbx cmp <root>/place.rbxl <root>/part`"
    );
    let export = |more: &[&str]| fx.text(&[&["bep", "-r", &part, "-o"], more].concat()).ok();
    for _ in 0..2 {
        assert_eq!(export(&[&place])["warning"], json!(null));
        fx.text(&["build", "--project", &project, "-o", &place])
            .ok();
        assert_eq!(held(&place), whole(false));
    }
    write_place(90.0);
    let other = fx.path("other.rbxl");
    let changed = export(&[&other, "-s", "ReplicatedStorage"]);
    let imported = "<root>/place.rbxl (the place this project was imported from)";
    assert_eq!(
        changed["warning"],
        json!(format!(
            "Only ReplicatedStorage was built from the project's files; every other service is as <root>/place.rbxl holds it, without changes made to the files since. Leave out -s to build them all\n{imported} changed since; what the project does not hold is taken from it as it is now"
        ))
    );
    assert_eq!(held(&other), whole(true));
    // An edit of a service the project does not hold starts from that place.
    let store = fx.path("part/instances/Workspace.renium");
    let extra = ["ba", "-f", &store, "-n", "Extra", "-c", "Folder"];
    fx.text(&extra).ok();
    let names = |file: &str| {
        let dom = rbx_binary::from_reader(fs::File::open(file).unwrap()).unwrap();
        dom.descendants()
            .map(|row| row.name.clone())
            .collect::<Vec<_>>()
    };
    export(&[&other]);
    assert!(names(&other).iter().any(|name| name == "Extra"));
    assert_eq!(held(&other), whole(true));
    // An import of one service does not take the place of a base of all.
    fx.text(&["pi", &place, "-r", &part, "--replace-local"])
        .ok();
    fx.text(&["pi", &other, "-r", &part, "-s", "ReplicatedStorage"])
        .ok();
    assert_eq!(export(&[&other])["base"], json!("<root>/place.rbxl"));
    fs::remove_file(&place).unwrap();
    // The project keeps what no store holds of a place it has whole.
    let others = "part/instances/other-services.rbxl";
    let built = export(&[&other]);
    assert_eq!(
        (&built["base"], &built["baseSource"], &built["warning"]),
        (
            &json!(format!("<root>/{others}")),
            &json!("project"),
            &json!(null)
        )
    );
    assert_eq!(held(&other), whole(true));
    for name in ["Above", "Below"] {
        assert!(names(&other).iter().any(|held| held == name), "{name}");
    }
    fs::remove_file(fx.root.join(others)).unwrap();
    assert_eq!(
        export(&[&other])["warning"],
        json!(format!(
            "Services and fields the project does not hold are missing, as {imported} is gone; import a place again, or name one with `rbx bep --base FILE`"
        ))
    );
}

#[test]
fn merge_combines_disjoint_edits_and_reports_conflicts() {
    let fx = Fixture::new("merge");
    let base = fx.root.join("base.renium");
    let ours = fx.root.join("ours.renium");
    let theirs = fx.root.join("theirs.renium");
    let merged = fx.root.join("merged.renium");
    let (base_text, ours_text, theirs_text, merged_text) = (
        base.to_string_lossy().into_owned(),
        ours.to_string_lossy().into_owned(),
        theirs.to_string_lossy().into_owned(),
        merged.to_string_lossy().into_owned(),
    );
    let base_document = workspace_document();
    base_document.write_file(&base).unwrap();
    let mut ours_document = base_document.clone();
    ours_document.instances[2]
        .properties
        .insert("Anchored".into(), json!(false));
    ours_document.write_file(&ours).unwrap();
    let mut theirs_document = base_document.clone();
    theirs_document.instances[2]
        .properties
        .insert("Transparency".into(), json!(0.9));
    theirs_document
        .instances
        .push(settings_instance("extra", "Extra", "Folder", Some(0)));
    theirs_document
        .instances
        .retain(|instance| instance.settings_id != "cafe");
    theirs_document.write_file(&theirs).unwrap();
    assert_eq!(
        fx.both(&[
            "vcm",
            &base_text,
            &ours_text,
            &theirs_text,
            "-o",
            &merged_text
        ]),
        json!({"instances": 9, "ok": true, "output": "<root>/merged.renium", "path": "<root>/ours.renium"})
    );
    let door = &SettingsBytecode::read_file(&merged).unwrap().instances[2];
    assert_eq!(door.properties["Anchored"], json!(false));
    assert_eq!(door.properties["Transparency"], json!(0.9));
    let names = SettingsBytecode::read_file(&merged)
        .unwrap()
        .instances
        .iter()
        .map(|instance| instance.name.clone())
        .collect::<Vec<_>>();
    assert!(
        names.contains(&"Extra".to_string()) && !names.contains(&"Café ☕".to_string()),
        "{names:?}"
    );
    let ours_after = SettingsBytecode::read_file(&ours).unwrap();
    assert_eq!(ours_after.instances[2].properties["Anchored"], json!(false));
    assert_eq!(
        ours_after.instances[2].properties["Transparency"],
        json!(0.5)
    );
    assert_eq!(ours_after.instances.len(), 9);
    assert_eq!(
        fx.text(&[
            "vcm",
            &base_text,
            &ours_text,
            &theirs_text,
            "-o",
            &merged_text,
            "--path",
            "instances/Workspace.renium"
        ])
        .ok()["path"],
        json!("instances/Workspace.renium")
    );
    let conflict = fx.root.join("conflict.renium");
    let mut conflict_document = base_document.clone();
    conflict_document.instances[2]
        .properties
        .insert("Anchored".into(), json!(true));
    conflict_document.instances[2]
        .properties
        .insert("Transparency".into(), json!(0.1));
    conflict_document.instances[2]
        .properties
        .insert("Anchored".into(), json!(true));
    conflict_document.instances[2]
        .attributes
        .insert("Owner".into(), json!("Bob"));
    conflict_document.write_file(&conflict).unwrap();
    let mut ours_conflict = base_document.clone();
    ours_conflict.instances[2]
        .properties
        .insert("Transparency".into(), json!(0.3));
    ours_conflict.instances[2]
        .attributes
        .insert("Owner".into(), json!("Cy"));
    ours_conflict.write_file(&ours).unwrap();
    let conflict_text = conflict.to_string_lossy().into_owned();
    assert_eq!(
        fx.text(&[
            "vcm",
            &base_text,
            &ours_text,
            &conflict_text,
            "-o",
            &merged_text
        ])
        .err(),
        "2 merge conflict(s) in <root>/ours.renium. Re-run with --prefer ours|theirs, or --resolve ID=ours|theirs for one of them."
    );
    assert_eq!(
        fx.text(&[
            "vcm",
            &base_text,
            &ours_text,
            &conflict_text,
            "-o",
            &merged_text,
            "--prefer",
            "ours"
        ])
        .ok()["instances"],
        json!(9)
    );
    assert_eq!(
        fx.both(&["bg", "-f", &merged_text, "Door", "Transparency"]),
        json!(0.3)
    );
    assert_eq!(
        fx.both(&["bg", "-f", &merged_text, "Door", "Owner"]),
        json!("Cy")
    );
    fx.text(&[
        "vcm",
        &base_text,
        &ours_text,
        &conflict_text,
        "-o",
        &merged_text,
        "--prefer",
        "theirs",
    ])
    .ok();
    assert_eq!(
        fx.both(&["bg", "-f", &merged_text, "Door", "Transparency"]),
        json!(0.1)
    );
    assert_eq!(
        fx.both(&["bg", "-f", &merged_text, "Door", "Owner"]),
        json!("Bob")
    );
    assert_eq!(
        fx.text(&[
            "vcm",
            &base_text,
            &ours_text,
            &conflict_text,
            "--prefer",
            "mine"
        ])
        .err(),
        "a side is `ours` or `theirs`, got `mine`"
    );
    let empty = fx.root.join("empty.renium");
    fs::write(&empty, b"").unwrap();
    assert!(
        fx.text(&[
            "vcm",
            &empty.to_string_lossy(),
            &ours_text,
            &theirs_text,
            "-o",
            &merged_text
        ])
        .err()
        .starts_with("2 merge conflict(s)")
    );
    assert_eq!(
        fx.text(&[
            "vcm",
            &base_text,
            &base_text,
            &empty.to_string_lossy(),
            "-o",
            &merged_text
        ])
        .ok()["instances"],
        json!(0)
    );
    assert!(
        fx.text(&["vcm", &base_text, &fx.path("nope.renium"), &theirs_text])
            .err()
            .starts_with("Failed to stat ours file <root>/nope.renium")
    );
    ours_document.write_file(&ours).unwrap();
    let in_place = fx.text(&["vcm", &base_text, &ours_text, &theirs_text]);
    assert_eq!(in_place.error, None);
    assert_eq!(in_place.value, Value::Null);
    assert_eq!(in_place.stdout, "");
    assert_eq!(
        fx.both(&["bg", "-f", &ours_text, "Door", "Transparency"]),
        json!(0.9)
    );
    assert_eq!(
        fx.text(&["vcm", &base_text, &ours_text, &theirs_text, "--pretty"])
            .ok(),
        json!({"instances": 9, "ok": true, "output": "<root>/ours.renium", "path": "<root>/ours.renium"})
    );
}

#[test]
fn staged_merge_settles_a_git_conflict_from_its_three_versions() {
    let fx = Fixture::new("merge-staged");
    let base = workspace_document();
    let mut theirs = base.clone();
    theirs.instances[2]
        .properties
        .insert("Transparency".into(), json!(0.1));
    theirs.instances[2]
        .properties
        .insert("Anchored".into(), json!(true));
    let mut ours = base.clone();
    ours.instances[2]
        .properties
        .insert("Transparency".into(), json!(0.3));
    let repo = fx.root.join("repo");
    fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| git(&repo, args);
    let store = repo.join("Workspace.renium");
    let store_text = store.to_string_lossy().into_owned();
    base.write_file(&store).unwrap();
    assert!(git(&["init", "-q"]) && git(&["add", "-A"]) && git(&["commit", "-q", "-m", "base"]));
    assert!(
        fx.text(&["vcm", "--staged", &store_text])
            .err()
            .contains("not in a merge conflict")
    );
    assert!(git(&["checkout", "-q", "-b", "theirs"]));
    theirs.write_file(&store).unwrap();
    assert!(git(&["commit", "-q", "-am", "theirs"]) && git(&["checkout", "-q", "-"]));
    ours.write_file(&store).unwrap();
    assert!(git(&["commit", "-q", "-am", "ours"]));
    assert!(!git(&["merge", "-q", "theirs"]));
    assert!(
        fx.text(&["vcm", "--staged", &store_text])
            .err()
            .contains("--prefer ours|theirs")
    );
    let settled = fx.text(&["vcm", "--staged", &store_text, "--prefer", "theirs"]);
    assert_eq!(settled.ok()["instances"], json!(base.instances.len()));
    assert_eq!(
        fx.both(&["bg", "-f", &store_text, "Door", "Transparency"]),
        json!(0.1)
    );
    assert_eq!(
        fx.both(&["bg", "-f", &store_text, "Door", "Anchored"]),
        json!(true)
    );
}

/// Studio reads `<url>` under a Content property such as MeshContent as an
/// empty value and opens the place with every mesh, image and sound missing,
/// so each asset id sits under the child tag that goes with its property name.
fn one_script_or_path_against_a_revision(fx: &Fixture, place: &str, project: &str) {
    let script = "src/ReplicatedStorage/Shared/Config.luau";
    std::fs::write(fx.path(script), "return 4\n").unwrap();
    let told = |args: &[&str]| fx.text(&[&["cmp", "HEAD"], args, &["--project", project]].concat());
    let scripts = told(&["--scripts", script]).ok();
    assert_eq!(scripts["scripts"][0]["status"], "changed", "{scripts}");
    assert_eq!(scripts["source"]["path"], "HEAD");
    assert_eq!(told(&[]).ok()["input"], "HEAD");
    let refused = told(&[place, "--scripts", script, "--copy"]);
    assert!(refused.error.is_some());
    assert_eq!(told(&[script]).ok()["changed"], 1);
    assert_eq!(told(&["Workspace.New"]).ok()["added"], 1);
    let both = told(&[script, "Workspace.New"]).ok();
    assert_eq!([&both["changed"], &both["added"]], [1, 1]);
    let third = fx.text(&["cmp", "HEAD", "HEAD", "main", "--project", project]);
    assert!(third.err().contains("main is a third side"));
    let one = fx.text(&["cmp", script, "--project", project]).err();
    assert!(one.contains(&format!("`rbx cmp HEAD {script}`")), "{one}");
}

fn the_history_of_an_instance_and_a_clean_clone(fx: &Fixture, project: &str) {
    let log = |of: &[&str]| fx.text(&[&["cmp"], of, &["--log", "--project", project]].concat());
    let listed = log(&["feature", "Workspace.New"]).ok();
    let commit = &listed["commits"][0];
    assert_eq!([&commit["subject"], &commit["author"]], ["new", "t"]);
    assert_eq!(
        [&commit["added"], &listed["commits"][1]],
        [&json!(1), &Value::Null]
    );
    let begun = &log(&["feature", "StarterPlayer"]).ok()["commits"];
    let first = [&begun[0]["subject"], &begun[0]["added"], &begun[1]];
    assert_eq!(first, [&json!("all"), &json!(1), &Value::Null]);
    let whole = ["cmp", "HEAD~2...HEAD", "Workspace", "--project", project];
    let whole = fx.text(&whole).ok();
    assert!(whole["added"].as_u64() > Some(0), "{whole}");
    assert_eq!([&whole["removed"], &whole["changed"]], [0, 0], "{whole}");
    assert!(git(&fx.root, &["checkout", "-q", "-f", "feature"]));
    let checked = fx.text(&["ck", "--project", project]).value;
    let note = "nothing changed since the last commit: checked every script of the project";
    assert_eq!(checked["note"], note, "{checked}");
    for nowhere in ["Workspace.Nope", "StarterPlayer.Nope"] {
        let refused = log(&["feature", nowhere]).err();
        assert!(refused.contains("was not found"), "{refused}");
    }
}

/// The service it leads into is the same on both sides, so it is not read.
fn a_reference_to_another_namesake(fx: &Fixture, project: &str) {
    let set = |service: &str, args: &[&str]| {
        let store = fx.store_arg(service);
        fx.text(&[&["ba", "-f", &store], args].concat()).ok()
    };
    set("Workspace", &["-n", "Twin", "-c", "Folder"]);
    set("Workspace", &["-n", "Twin", "-c", "Folder"]);
    let link = ["-n", "Pointer", "-c", "ObjectValue", "-p"];
    set(
        "ReplicatedStorage",
        &[&link[..], &["Value=Workspace.Twin[2]"]].concat(),
    );
    assert!(git(&fx.root, &["add", "-A"]) && git(&fx.root, &["commit", "-qm", "twins"]));
    let point = |link: &str, to: &str| {
        let value = format!("Value=Workspace.{to}");
        fx.text(&["bs", link, "-p", &value, "--project", project])
            .ok()
    };
    point("ReplicatedStorage.Pointer", "Twin[1]");
    let differences = |of: &[&str]| {
        let args = [&["cmp", "HEAD", "--values", "--project", project], of].concat();
        let compared = fx.text(&args).ok();
        let differences = compared["differences"].as_array().unwrap().iter();
        let told = |one: &Value| {
            let value = &one["properties"][0];
            json!([one["kind"], value["before"], value["after"]])
        };
        differences.map(told).collect::<Vec<_>>()
    };
    let moved = json!(["changed", "Workspace.Twin[2]", "Workspace.Twin[1]"]);
    assert_eq!(differences(&[]), std::slice::from_ref(&moved));
    // Both read, only the ids their stores hold tell the two folders apart.
    let both = ["--path", "ReplicatedStorage", "--path", "Workspace"];
    assert_eq!(differences(&both), [moved]);
    set("Workspace", &["-n", "Twin", "-c", "Folder"]);
    point("ReplicatedStorage.Pointer", "Twin[3]");
    let told = differences(&both);
    let moved = json!(["changed", "Workspace.Twin[2]", "Workspace.Twin[3]"]);
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(told.contains(&moved) && told.iter().any(|one| one[0] == "added"));
    // One in the store of the folders names them by their rows.
    set(
        "Workspace",
        &[&link[..], &["Value=Workspace.Twin[3]"]].concat(),
    );
    assert!(git(&fx.root, &["add", "-A"]) && git(&fx.root, &["commit", "-qm", "third"]));
    point("Workspace.Pointer", "Twin[1]");
    let moved = json!(["changed", "Workspace.Twin[3]", "Workspace.Twin[1]"]);
    assert_eq!(differences(&[]), [moved]);
}

fn stores_are_compared_with_each_other(fx: &Fixture, store: &str, place: &str) {
    let before = fx.path("before.renium");
    std::fs::copy(store, &before).unwrap();
    fx.text(&["bs", "-f", store, "Snd", "-p", "Volume=0.3"])
        .ok();
    let compared = fx.text(&["cmp", &before, store, "--full"]).ok();
    assert_eq!(
        [&compared["changed"], &compared["added"]],
        [1, 0],
        "{compared}"
    );
    assert_eq!(compared["input"], "<root>/before.renium");
    std::fs::rename(&before, store).unwrap();
    for sides in [&[store][..], &[store, place]] {
        let refused = fx.text(&[&["cmp"], sides].concat()).err();
        assert!(refused.contains("compared with another store"), "{refused}");
    }
}

#[test]
fn export_place_writes_asset_ids_in_the_form_studio_reads() {
    let fx = Fixture::new("export-place-assets");
    let root = fx.path("");
    let project = fx.path("renium.project.jsonc");
    let store = fx.store_arg("Workspace");
    for (name, class, property) in [
        ("Snd", "Sound", r#"SoundId="rbxassetid://11""#),
        ("Label", "ImageLabel", r#"Image="rbxassetid://12""#),
        ("Sticker", "Decal", r#"Texture="rbxassetid://13""#),
        ("Boxed", "MeshPart", r#"CollisionFidelity="Box""#),
        ("Uncooked", "MeshPart", r#"CollisionFidelity="Hull""#),
    ] {
        fx.text(&["ba", "-f", &store, "-n", name, "-c", class, "-p", property])
            .ok();
    }
    // The build adds what a place holds in a StarterPlayer by itself.
    let player = settings_instance("sp", "StarterPlayer", "StarterPlayer", None);
    fx.write_store("StarterPlayer", &settings_document(vec![player]));
    let place = fx.path("build.rbxlx");
    fx.text(&["bep", "-r", &root, "-o", &place]).ok();
    let text = std::fs::read_to_string(&place).unwrap();
    let mut asset_ids = 0;
    let mut lines = text.lines().map(str::trim).peekable();
    while let Some(line) = lines.next() {
        let Some(name) = line
            .strip_prefix("<Content name=\"")
            .and_then(|rest| rest.split('"').next())
        else {
            continue;
        };
        let child = lines.peek().copied().unwrap_or_default();
        if child.starts_with("<null>") {
            continue;
        }
        let modern = name.ends_with("Content") || name.ends_with("ContentSerialize");
        let tag = if modern { "<uri>" } else { "<url>" };
        assert!(child.starts_with(tag), "{name}: {child}");
        asset_ids += usize::from(child.contains("rbxassetid://1"));
    }
    assert_eq!(asset_ids, 3, "{text}");
    let compared = fx
        .text(&["cmp", &place, "--full", "--all", "--project", &project])
        .ok();
    assert_eq!(compared["differences"], json!([]));
    stores_are_compared_with_each_other(&fx, &store, &place);
    let folder = fx.text(&["cmp", &place, &root, "--full", "--all"]).ok();
    assert_eq!(folder, compared);
    let unowned = fx.text(&["cmp", &fx.path("src")]).err();
    assert!(unowned.contains("No Renium or Rojo project exists in"));
    let fresh = fx.path("fresh/renium.project.jsonc");
    std::fs::create_dir(fx.path("fresh")).unwrap();
    std::fs::write(&fresh, r#"{"schemaVersion": 1}"#).unwrap();
    let empty = fx.text(&["cmp", &place, "--project", &fresh]).err();
    assert!(
        empty.contains("is still empty, so there is nothing to compare with; `rbx pi"),
        "{empty}"
    );
    std::fs::remove_dir_all(fx.path("fresh")).unwrap();

    for args in [
        &["init", "-q"][..],
        // The repository is older than the project.
        &["commit", "-q", "--allow-empty", "-m", "readme"],
        &["add", "-A"],
        &["commit", "-qm", "all"],
    ] {
        assert!(git(&fx.root, args));
    }
    let revision = |name| fx.text(&["cmp", name, "--path", "Workspace", "--project", &project]);
    let same = revision("HEAD").ok();
    assert_eq!(same["differences"], json!([]));
    assert_eq!([&same["input"], &same["sides"][0]["path"]], ["HEAD"; 2]);
    let hidden = r#"Archivable=false"#;
    fx.text(&[
        "ba", "-f", &store, "-n", "New", "-c", "Folder", "-p", hidden,
    ])
    .ok();
    assert_eq!(revision("HEAD").ok()["added"], 1);
    assert_eq!(revision(&place).ok()["added"], 0);
    one_script_or_path_against_a_revision(&fx, &place, &project);
    assert!(revision("HEAD~7").err().contains("Git revision"));
    for args in [
        &["checkout", "-q", "-b", "feature"][..],
        &["commit", "-qam", "new"],
        &["checkout", "-q", "HEAD~1"],
        &["commit", "-q", "--allow-empty", "-m", "beside"],
    ] {
        assert!(git(&fx.root, args));
    }
    for (range, added, removed) in [
        ("feature~1..feature", 1, 0),
        ("feature..", 0, 1),
        ("feature...", 0, 0),
        ("HEAD...feature", 1, 0),
    ] {
        let ranged = revision(range).ok();
        assert_eq!(ranged["added"], added, "{range}");
        assert_eq!(ranged["removed"], removed, "{range}");
    }
    the_history_of_an_instance_and_a_clean_clone(&fx, &project);
    a_reference_to_another_namesake(&fx, &project);
}

/// Each instance of a place by its path, with its class and every value that
/// is not the default of it, but for its ids, which are new in every file.
fn held_values(place: &Path) -> BTreeMap<String, BTreeMap<String, String>> {
    use rbx_dom_weak::types::Variant;
    let database = rbx_reflection_database::get().unwrap();
    let dom = rbx_binary::from_reader(fs::File::open(place).unwrap()).unwrap();
    let mut paths = crate::rbx::model::RbxDomPaths::new(&dom);
    let mut path = |referent| {
        let (names, ordinals) = paths.parts(referent);
        let parts = names.iter().zip(ordinals);
        let parts = parts.map(|(name, ordinal)| format!("{name}[{ordinal}]"));
        parts.collect::<Vec<_>>().join(".")
    };
    let mut held = BTreeMap::new();
    for instance in dom.descendants().skip(1) {
        let class = database.classes.get(instance.class.as_str());
        let mut values = BTreeMap::from([("ClassName".into(), instance.class.to_string())]);
        for (name, value) in &instance.properties {
            let default = class.and_then(|class| database.find_default_property(class, name));
            let value = match crate::studio::native::editor::rbx_variant_referent(value) {
                Some(to) if to.is_none() => continue,
                Some(to) => format!("{:?} {}", value.ty(), path(to)),
                None if default == Some(value) || value == &Variant::OptionalCFrame(None) => {
                    continue;
                }
                None => format!("{value:?}"),
            };
            if !matches!(name.as_str(), "UniqueId" | "HistoryId") {
                values.insert(name.to_string(), value);
            }
        }
        held.insert(path(instance.referent()), values);
    }
    held
}

/// A place of one instance of every class with something in every field Studio
/// saves, and with fields and a class that no database knows yet.
fn place_of_every_class() -> rbx_dom_weak::WeakDom {
    use rbx_dom_weak::types::{
        Attributes, BinaryString, CFrame, Color3uint8, Content, Enum, Matrix3, NetAssetRef, Ref,
        SecurityCapabilities, SharedString, Tags, Variant, VariantType, Vector3, Vector3int16,
    };
    use rbx_dom_weak::{InstanceBuilder, WeakDom};
    use rbx_reflection::{DataType, PropertyKind, PropertySerialization};
    let database = rbx_reflection_database::get().unwrap();
    let refs = Default::default();
    let bytes = vec![0, 255, 1, 128, 0, 7];
    let example = |kind: &DataType, default: Option<&Variant>, target: Ref| {
        let kind = match kind {
            DataType::Enum(name) => {
                let mut items = database.enums[name]
                    .items
                    .values()
                    .copied()
                    .collect::<Vec<_>>();
                items.sort_unstable();
                let items = items
                    .into_iter()
                    .map(|item| Variant::Enum(Enum::from_u32(item)));
                return { items }.find(|item| Some(item) != default);
            }
            DataType::Value(kind) => *kind,
            _ => return None,
        };
        Some(match kind {
            VariantType::Bool => Variant::Bool(default != Some(&Variant::Bool(true))),
            VariantType::Ref => Variant::Ref(target),
            VariantType::BinaryString => BinaryString::from(bytes.clone()).into(),
            VariantType::SharedString => SharedString::new(bytes.clone()).into(),
            VariantType::NetAssetRef => NetAssetRef::new(bytes.clone()).into(),
            VariantType::Vector3int16 => Vector3int16::new(4, -5, 6).into(),
            VariantType::SecurityCapabilities => SecurityCapabilities::from_bits(3).into(),
            VariantType::Attributes | VariantType::Tags | VariantType::UniqueId => return None,
            kind => {
                let (_, example) = crate::rbx::encode::value_example(kind);
                let example = serde_json::from_str(example).unwrap();
                let convert = crate::rbx::encode::json_to_rbx_variant_for_type;
                convert(&example, kind, database, &refs)?
            }
        })
    };
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let workspace = dom.insert(dom.root_ref(), InstanceBuilder::new("Workspace"));
    let twin = || InstanceBuilder::new("Folder").with_name("Twin");
    dom.insert(workspace, twin());
    let target = dom.insert(workspace, twin());
    let mut classes = database.classes.values().collect::<Vec<_>>();
    classes.sort_by_key(|class| class.name);
    classes.retain(|class| !matches!(class.name, "DataModel" | "Workspace"));
    let mut rows = vec![(workspace, "Workspace")];
    for class in classes {
        let service = crate::rbx::model::is_service_class(class.name);
        let is_tagged = class.tags.contains(&rbx_reflection::ClassTag::Service);
        assert_eq!(service, is_tagged, "{}", class.name);
        let parent = if service { dom.root_ref() } else { workspace };
        rows.push((
            dom.insert(parent, InstanceBuilder::new(class.name)),
            class.name,
        ));
    }
    for (row, class) in rows {
        let class = &database.classes[class];
        let fields =
            (database.superclasses_iter(class)).flat_map(|class| class.properties.values());
        for field in fields {
            let saved = matches!(
                field.kind,
                PropertyKind::Canonical {
                    serialization: PropertySerialization::Serializes
                }
            );
            // Every script but a Script runs by its class.
            let by_class = field.name == "RunContext" && class.name != "Script";
            let grid = class.name == "Terrain" && field.name.ends_with("Grid");
            if !saved || by_class || grid || matches!(field.name, "Name" | "Parent") {
                continue;
            }
            let default = database.find_default_property(class, field.name);
            if let Some(value) = example(&field.data_type, default, target) {
                let row = dom.get_by_ref_mut(row).unwrap();
                row.properties.insert(field.name.into(), value);
            }
        }
    }
    let mut attributes = Attributes::new();
    attributes.insert("Kept".into(), Variant::Float64(0.1));
    attributes.insert("RBX_Kept".into(), Variant::Int32(3));
    attributes.insert("RBX_Double".into(), Variant::Float64(3.0));
    let mut tags = Tags::new();
    tags.push("Kept");
    let at = CFrame::new(Vector3::new(1.0, f32::NAN, -0.0), Matrix3::identity());
    let new = [
        Variant::OptionalCFrame(Some(at)),
        Color3uint8::new(1, 2, 3).into(),
        Vector3int16::new(4, -5, 6).into(),
        Content::from_referent(target).into(),
        Variant::Ref(target),
        Variant::Enum(Enum::from_u32(3)),
        Variant::Int32(i32::MIN),
        Variant::Int64(i64::MAX),
        Variant::Float32(f32::INFINITY),
        Variant::Float64(f64::NAN),
        SecurityCapabilities::from_bits(3).into(),
        SharedString::new(bytes.clone()).into(),
        BinaryString::from(bytes.clone()).into(),
        at.into(),
    ];
    let folder = dom.insert(workspace, InstanceBuilder::new("Folder").with_name("New"));
    let class = dom.insert(target, InstanceBuilder::new("ClassOfNextYear"));
    for row in [workspace, folder, class] {
        let row = dom.get_by_ref_mut(row).unwrap();
        for value in &new {
            let name = format!("New{:?}", value.ty());
            row.properties.insert(name.as_str().into(), value.clone());
        }
        row.properties
            .insert("Attributes".into(), attributes.clone().into());
        row.properties.insert("Tags".into(), tags.clone().into());
    }
    // Parts that stand 10 studs apart, and welds that hold them as they stand
    // or elsewhere.
    let at = |y: f32| CFrame::new(Vector3::new(0.0, y, 0.0), Matrix3::identity());
    let ends = [50.0, 60.0].map(|y| {
        let part = InstanceBuilder::new("Part").with_property("CFrame", at(y));
        dom.insert(folder, part.with_name(format!("At{y}")))
    });
    for state in [0, 1, 3] {
        for held in [0.0, 3.0, 10.0] {
            let weld = InstanceBuilder::new("WeldConstraint")
                .with_name(format!("Weld{state}Holds{held}"))
                .with_property("Part0", Variant::Ref(ends[0]))
                .with_property("Part1", Variant::Ref(ends[1]))
                .with_property("CFrame0", at(held))
                .with_property("State", state);
            dom.insert(folder, weld);
        }
    }
    let stored = InstanceBuilder::new("Part").with_property("CFrame", at(80.0));
    let mut services = dom.root().children().iter();
    let storage = services.find(|at| dom.get_by_ref(**at).unwrap().class == "ReplicatedStorage");
    let stored = dom.insert(*storage.unwrap(), stored.with_name("InStorage"));
    let weld = InstanceBuilder::new("WeldConstraint").with_name("WeldToStorage");
    let weld = (weld.with_property("Part0", Variant::Ref(ends[0])))
        .with_property("Part1", Variant::Ref(stored))
        .with_property("CFrame0", at(3.0));
    dom.insert(folder, weld);
    let mesh = InstanceBuilder::new("MeshPart").with_name("NoMesh");
    dom.insert(
        folder,
        mesh.with_property("Size", Vector3::new(4.0, 5.0, 6.0)),
    );
    let link = InstanceBuilder::new("PackageLink").with_name("NoAttributes");
    dom.insert(
        folder,
        link.with_property("SerializedDefaultAttributes", BinaryString::new()),
    );
    dom
}

#[test]
fn a_place_of_every_class_comes_back_whole_from_the_files_of_its_project() {
    let fx = Fixture::new("every-class");
    let (place, project) = (fx.path("place.rbxl"), fx.path("game"));
    write_place_file(Path::new(&place), &place_of_every_class());
    let held = held_values(Path::new(&place));
    fx.text(&["pi", &place, "-r", &project]).ok();
    for source in ["import", "project"] {
        let built = fx.path("built.rbxl");
        let answer = fx.text(&["bep", "-r", &project, "-o", &built]).ok();
        assert_eq!(
            (&answer["baseSource"], &answer["warning"]),
            (&json!(source), &json!(null))
        );
        let back = held_values(Path::new(&built));
        let mut lost = Vec::new();
        for (path, values) in &held {
            for (name, value) in values {
                let now = back.get(path).and_then(|values| values.get(name));
                if now != Some(value) {
                    lost.push(format!("{path} {name}: {value} is {now:?}"));
                }
            }
        }
        assert!(lost.is_empty(), "{source}: {}", lost.join("\n"));
        // A build adds the two containers a StarterPlayer has.
        assert_eq!(back.len(), held.len() + 2);
        // Git leaves this out, and with it where the place was.
        let _ = fs::remove_dir_all(fx.root.join("game/.renium"));
    }
}

#[test]
fn an_import_leaves_what_changed_since_the_last_one_unless_told_to_replace_it() {
    let fx = Fixture::new("import-guard");
    let (saved, fresh) = (fx.root.join("saved.rbxl"), fx.path("fresh"));
    write_place_file(&saved, &sample_place_dom());
    let saved = saved.to_string_lossy().into_owned();
    fx.text(&["pi", &saved, "-r", &fresh]).ok();
    let script = fx.root.join("fresh/src/Workspace/Spawner.server.luau");
    let (imported, mine) = (fs::read_to_string(&script).unwrap(), "print('mine')\n");
    fx.text(&["pi", &saved, "-r", &fresh]).ok();
    fs::write(&script, mine).unwrap();
    let store = fx.path("fresh/instances/Workspace.renium");
    fx.text(&["bs", "-f", &store, "-p", "Gravity", "--num", "12"])
        .ok();
    let refused = fx.text(&["pi", &saved, "-r", &fresh]).err();
    for word in [
        "would overwrite or delete files that changed since the last import",
        "src/Workspace/Spawner.server.luau",
        "instances/Workspace.renium",
        "--replace-local",
    ] {
        assert!(refused.contains(word), "{refused}");
    }
    assert_eq!(fs::read_to_string(&script).unwrap(), mine);
    assert_eq!(fx.both(&["bg", "-f", &store, "-p", "Gravity"]), json!(12.0));
    fx.text(&["pi", &saved, "-r", &fresh, "--replace-local"])
        .ok();
    assert_eq!(fs::read_to_string(&script).unwrap(), imported);
    assert_eq!(
        fx.both(&["bg", "-f", &store, "-p", "Gravity"]),
        json!(150.0)
    );
}

#[test]
fn a_module_named_like_a_script_kind_has_a_file_of_its_own() {
    let fx = Fixture::new("kind-names");
    let service = "ServerScriptService";
    for (name, class) in [
        ("Shop", "Script"),
        ("Shop.server", "ModuleScript"),
        ("Shop", "LocalScript"),
        ("Shop.client", "ModuleScript"),
    ] {
        fx.text(&[
            "ba",
            "-f",
            &fx.store_arg(service),
            "-n",
            name,
            "-c",
            class,
            "--no-parent",
        ])
        .ok();
    }
    let names = fx.names(service);
    let mut files = (0..names.len())
        .filter(|row| names[*row].starts_with("Shop"))
        .map(|row| {
            let file = fx.source_path(service, row);
            assert!(file.is_file(), "{}", file.display());
            file.file_name().unwrap().to_string_lossy().into_owned()
        })
        .collect::<Vec<_>>();
    files.sort();
    assert_eq!(
        files,
        [
            "Shop.client_2.luau",
            "Shop.server.luau",
            "Shop.server_2.luau",
            "Shop_2.client.luau"
        ]
    );
}

#[test]
fn chosen_scripts_are_compared_and_copied_between_two_projects() {
    let (fx, other) = (Fixture::new("chosen-a"), Fixture::new("chosen-b"));
    let chosen = [
        "src/Workspace/Spawner.server.luau",
        "src/ReplicatedStorage/Shared/Config.luau",
    ];
    let mine = ["print('mine')\n", "return 'mine'\n"];
    for (file, text) in chosen.iter().zip(mine) {
        assert!(fx.exists(file), "{file}");
        fs::write(fx.root.join(file), text).unwrap();
    }
    let sides = [&fx, &other].map(|side| side.root.to_string_lossy().into_owned());
    let compare = |more: &[&str]| {
        let args = ["cmp", &sides[0], &sides[1], "--scripts", chosen[0]];
        fx.json(&[&args[..], more].concat()).ok()
    };
    let told = compare(&[]).to_string();
    assert!(told.contains("Spawner"), "{told}");
    assert!(!told.contains("Config"), "{told}");
    let held = || chosen.map(|file| fs::read_to_string(other.root.join(file)).unwrap());
    let before = held();
    assert_ne!(before[0], mine[0]);
    compare(&["--copy"]);
    assert_eq!(held(), [mine[0].to_owned(), before[1].clone()]);
    assert!(!compare(&[]).to_string().contains("mine"));
}

#[test]
fn a_file_whose_name_is_no_instance_name_is_no_store() {
    let fx = Fixture::new("dots-store");
    let store = fx.store("Workspace");
    let before = fx.both(&["tr", "Workspace", "--depth", "3", "-r", &fx.path("")]);
    for name in ["...renium", "..renium"] {
        fs::copy(&store, store.with_file_name(name)).unwrap();
    }
    let stores = crate::project::storage::store_files(&fx.root).unwrap();
    assert_eq!(stores.len(), 3, "{stores:?}");
    let out = fx.path("out.rbxl");
    fx.text(&[
        "build",
        "--project",
        &fx.path("renium.project.jsonc"),
        "-o",
        &out,
    ])
    .ok();
    assert_eq!(
        fx.both(&["tr", "Workspace", "--depth", "3", "-r", &fx.path("")]),
        before
    );
}

#[test]
fn a_comparison_names_the_changed_values_alone_and_cuts_long_ones() {
    let (fx, other) = (Fixture::new("values-a"), Fixture::new("values-b"));
    for side in [&fx, &other] {
        let store = side.store_arg("Workspace");
        let add = ["ba", "-f", &store, "-n", "Long", "-c", "StringValue"];
        side.text(&[&add[..], &["--no-parent"]].concat()).ok();
    }
    let compare = |more: &[&str]| {
        let sides = [&fx, &other].map(|side| side.root.to_string_lossy().into_owned());
        fx.text(&[&["cmp", &sides[0], &sides[1]], more].concat())
    };
    assert_eq!(compare(&["--full"]).ok()["matches"], json!(true));
    let store = other.store_arg("Workspace");
    let long = "long text ".repeat(20_000);
    for set in [
        ["Door", "-p", "Transparency", "--num", "0.25"],
        ["Long", "-p", "Value", "--str", &long],
    ] {
        other.text(&[&["bs", "-f", &store], &set[..]].concat()).ok();
    }
    let told = compare(&["--full"]).ok().to_string();
    for (word, is_told) in [
        ("Transparency", true),
        ("Long", true),
        ("Anchored", false),
        ("Gravity", false),
        ("Spawner", false),
    ] {
        assert_eq!(told.contains(word), is_told, "{word}: {told}");
    }
    let told = compare(&["--full", "--values"]);
    assert!(told.error.is_none());
    assert!(told.stdout.len() < 2_000 && told.value.to_string().len() < 5_000);
}
