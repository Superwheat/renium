//! Each option of the commands that set a project up, build it, link it and
//! compare it does what its help says.

use super::files::git;
use super::*;

const PROJECT: &str = "renium.project.jsonc";

/// Runs in a folder that is no project, so the command goes by what it is given.
fn elsewhere(fx: &Fixture, args: &[&str]) -> Outcome {
    fx.run(CaptureMode::Text, args)
}

#[test]
fn adapters_of_a_named_project_are_checked_built_and_taken_back() {
    let fx = Fixture::new("adapters");
    let project = fx.path(PROJECT);
    fs::create_dir_all(fx.path("data")).unwrap();
    fs::write(fx.path("data/motd.txt"), "hello").unwrap();
    fs::write(
        &project,
        r#"{"schemaVersion": 1, "adapters": [{"source": "data/motd.txt", "target": "ReplicatedStorage.Motd", "format": "txt", "direction": "two-way"}]}"#,
    )
    .unwrap();
    let of = ["--project", &project];
    let ad = |args: &[&str]| elsewhere(&fx, &[&["ad"], args, &of[..]].concat());
    ad(&["validate"]).ok();
    assert!(
        ad(&["build", "--check"]).error.is_some(),
        "nothing is built yet"
    );
    ad(&["build"]).ok();
    ad(&["build", "--check"]).ok();
    ad(&["syncback", "--check"]).ok();
    fs::write(
        &project,
        "{\"schemaVersion\": 1, \"adapters\": [{\"format\": \"nope\"}]}",
    )
    .unwrap();
    assert!(ad(&["validate"]).error.is_some());
}

#[test]
fn a_rojo_project_is_written_under_the_name_that_is_given() {
    let fx = Fixture::new("rojo-output");
    fs::write(
        fx.path("default.project.json"),
        r#"{"name": "game", "tree": {"$className": "DataModel", "ReplicatedStorage": {"$path": "shared"}}}"#,
    )
    .unwrap();
    fs::create_dir(fx.path("shared")).unwrap();
    let output = fx.path("other.project.jsonc");
    elsewhere(
        &fx,
        &["ir", &fx.path("default.project.json"), "--output", &output],
    )
    .ok();
    assert!(
        fs::read_to_string(&output)
            .unwrap()
            .contains("ReplicatedStorage")
    );
    // The paths in it start at the folder of the Rojo project.
    fs::create_dir(fx.path("below")).unwrap();
    let below = fx.path("below/other.project.jsonc");
    let refused = elsewhere(&fx, &["ir", &fx.path(""), "-o", &below]).err();
    assert!(refused.contains("write the conversion there"), "{refused}");
    assert!(!Path::new(&below).exists());
}

#[test]
fn a_comparison_shows_what_its_options_ask_for() {
    let fx = Fixture::new("compared");
    let root = fx.path("");
    let store = fx.store_arg("Workspace");
    let (before, after) = (fx.path("before.rbxl"), fx.path("after.rbxl"));
    fx.text(&["bep", "-o", &before, "-r", &root]).ok();
    fx.text(&[
        "bs",
        "-f",
        &store,
        "Door",
        "-p",
        "Transparency=0.9",
        "-p",
        "Anchored=false",
    ])
    .ok();
    fx.text(&["bs", "-f", &store, "Target", "-p", "@Seen=true"])
        .ok();
    fx.text(&["br", "-f", &store, "Lobby.Border[1]"]).ok();
    fx.text(&["bep", "-o", &after, "-r", &root]).ok();
    let cmp = |args: &[&str]| {
        fx.json(&[&["cmp", &before, "--against", &after, "--full"], args].concat())
            .ok()
    };
    let whole = cmp(&["--all"]);
    let said = whole.to_string();
    for changed in ["Transparency", "Anchored", "Seen", "Border"] {
        assert!(said.contains(changed), "{changed}: {said}");
    }
    let some = cmp(&["--props", "Transparency"]).to_string();
    assert!(
        some.contains("Transparency") && !some.contains("Anchored"),
        "{some}"
    );
    let parts = cmp(&["--class", "Part"]).to_string();
    assert!(parts.contains("Door") && !parts.contains("Seen"), "{parts}");
    let door = cmp(&["--path", "Workspace.Lobby.Door"]).to_string();
    assert!(door.contains("Door") && !door.contains("Border"), "{door}");
    let text = |more: &[&str]| {
        let line = ["cmp", &before, "--against", &after, "--path"];
        let told = fx.text(&[&line[..], &["Workspace.Lobby.Door"], more].concat());
        assert!(told.error.is_none(), "{:?}", told.error);
        format!("{}{}", told.stdout, told.value)
    };
    let (names, values) = (text(&[]), text(&["--values"]));
    assert!(
        names.contains("Transparency") && !names.contains("0.9"),
        "{names}"
    );
    assert!(values.contains("0.9") && values.contains("0.5"), "{values}");
    let sides = [
        "--against",
        &after,
        "--path",
        "Workspace.Lobby.Door",
        "--bounds",
    ];
    let size = crate::project::place_file::words_of_folders(Path::new(&before), &fx.root, &sides);
    let size = size.unwrap();
    assert!(
        size.contains("before.rbxl: 1 parts from -2,0,-") && size.contains(" to 2,8,"),
        "{size}"
    );
    let short = cmp(&["--limit", "1"]).to_string();
    assert!(short.len() < said.len(), "{short}");
    let rows = cmp(&["--rows"]).to_string();
    assert!(rows.contains("Border"), "{rows}");
    let bounds = cmp(&["--bounds", "--path", "Workspace.Lobby"]).to_string();
    assert!(bounds.to_lowercase().contains("bounds"), "{bounds}");
    let labels = [
        "--source-version",
        "11:4",
        "--target-version",
        "11:5",
        "--path",
        "Workspace.Lobby",
    ];
    let labeled = cmp(&labels).to_string();
    assert!(
        labeled.contains("11") && labeled.contains('4') && labeled.contains('5'),
        "{labeled}"
    );
}

#[test]
fn the_past_of_a_script_goes_on_after_the_commits_already_looked_at() {
    let fx = Fixture::new("compared-log");
    let root = fx.path("");
    let script = fx.source_path("Workspace", 5);
    assert!(git(&fx.root, &["init", "-q"]));
    for turn in ["one", "two", "three"] {
        fs::write(&script, format!("print('{turn}')\n")).unwrap();
        assert!(git(&fx.root, &["add", "-A"]) && git(&fx.root, &["commit", "-q", "-m", turn]));
    }
    let log = |skip: &str| {
        let line = [
            "--project",
            &fx.path(PROJECT),
            "cmp",
            "HEAD",
            "--log",
            "--skip",
            skip,
            "--path",
            "Workspace.Spawner",
        ];
        let told = fx.text(&line);
        assert_eq!(told.error, None);
        format!("{}{}", told.stdout, told.value)
    };
    let (whole, rest) = (log("0"), log("1"));
    assert!(
        whole.contains("three") && whole.contains("two"),
        "{root}: {whole}"
    );
    assert!(!rest.contains("three") && rest.contains("two"), "{rest}");
}

#[test]
fn git_is_set_up_with_the_program_the_remote_and_the_files_asked_for() {
    let fx = Fixture::new("vci");
    let bare = fx.root.join("bare");
    let whole = fx.root.join("whole");
    for root in [&bare, &whole] {
        fs::create_dir(root).unwrap();
        fs::write(root.join(PROJECT), "{\"schemaVersion\": 1}\n").unwrap();
    }
    elsewhere(
        &fx,
        &["vci", "--project-root", &fx.path("bare"), "--skip-git"],
    )
    .ok();
    assert!(bare.join(".gitattributes").is_file() && !bare.join(".git").exists());
    let remote = "https://example.invalid/game.git";
    elsewhere(
        &fx,
        &[
            "vci",
            "--project-root",
            &fx.path("whole"),
            "--remote",
            remote,
            "--git-path",
            "git",
        ],
    )
    .ok();
    let config = fs::read_to_string(whole.join(".git/config")).unwrap();
    assert!(config.contains(remote), "{config}");
    let refused = elsewhere(
        &fx,
        &[
            "vci",
            "--project-root",
            &fx.path("bare"),
            "--git-path",
            "no-such-git",
        ],
    );
    assert!(refused.err().contains("no-such-git"));
}

#[test]
fn links_go_by_the_manifest_the_sources_and_the_cache_they_are_given() {
    let fx = Fixture::new("links");
    let root = fx.path("");
    fs::create_dir(fx.path("lib")).unwrap();
    fs::write(fx.path("lib/Logger.luau"), "return 'logger'\n").unwrap();
    let shared = [
        "--manifest",
        "other-link.json",
        "--project-root",
        &root,
        "--src",
        "src",
    ];
    let run = |args: &[&str]| fx.json(&[args, &shared[..]].concat());
    run(&[
        "lka",
        "--id",
        "logger",
        "--source",
        "lib/Logger.luau",
        "--path",
        "[\"ReplicatedStorage\",\"Logger\"]",
        "--ords",
        "[1,1]",
    ])
    .ok();
    assert!(fx.exists("other-link.json") && !fx.exists("renium-link.json"));
    let cache = fx.path("cache");
    run(&[
        "lk",
        "--cache-dir",
        &cache,
        "--git-path",
        "no-git",
        "--wally-path",
        "no-wally",
    ])
    .ok();
    assert_eq!(
        fs::read_to_string(fx.path("src/ReplicatedStorage/Logger.luau")).unwrap(),
        "return 'logger'\n"
    );
    let status = run(&["lks", "--cache-dir", &cache]).ok().to_string();
    assert!(status.contains("logger"), "{status}");
    run(&[
        "lkb",
        "--path",
        "ReplicatedStorage.Logger",
        "--ords",
        "[1,1]",
        "--remove",
        "--cache-dir",
        &cache,
    ])
    .ok();
    let status = run(&["lks"]).ok().to_string();
    assert!(!status.contains("Logger.luau"), "{status}");
    let packed = run(&[
        "lkp",
        "--link-folder",
        "links",
        "--path",
        "Workspace.Lobby",
        "--ords",
        "[1,1]",
        "--id",
        "lobby",
        "--writable",
    ])
    .ok();
    assert!(packed.to_string().contains("lobby"), "{packed}");
    let manifest = fs::read_to_string(fx.path("other-link.json")).unwrap();
    assert!(manifest.contains("\"readOnly\": false"), "{manifest}");
    run(&["lkd", "--id", "lobby", "--action", "unlink-uses"]).ok();
    let manifest = fs::read_to_string(fx.path("other-link.json")).unwrap_or_default();
    assert!(!manifest.contains("\"lobby\""), "{manifest}");
}

#[test]
fn wally_packages_go_where_each_option_says() {
    let fx = Fixture::new("wally");
    let root = fx.path("");
    fs::write(
        fx.path("game.toml"),
        "[package]\nname = \"a/b\"\nversion = \"0.1.0\"\nregistry = \"x\"\nrealm = \"shared\"\n",
    )
    .unwrap();
    for (folder, module) in [("In", "One"), ("InServer", "Two"), ("InDev", "Three")] {
        fs::create_dir_all(fx.path(folder)).unwrap();
        fs::write(fx.path(&format!("{folder}/{module}.luau")), "return 1\n").unwrap();
    }
    fx.json(&[
        "wally",
        "--project-root",
        &root,
        "--src",
        "src",
        "--manifest",
        "game.toml",
        "--skip-install",
        "--packages-dir",
        "In",
        "--target-service",
        "ReplicatedFirst",
        "--target-name",
        "Shared",
        "--server-packages-dir",
        "InServer",
        "--server-target-service",
        "ServerScriptService",
        "--server-target-name",
        "Server",
        "--dev-packages-dir",
        "InDev",
        "--dev-target-service",
        "ServerStorage",
        "--dev-target-name",
        "Dev",
    ])
    .ok();
    for file in [
        "src/ReplicatedFirst/Shared/One.luau",
        "src/ServerScriptService/Server/Two.luau",
        "src/ServerStorage/Dev/Three.luau",
    ] {
        assert!(fx.exists(file), "{file}");
    }
}

#[test]
fn a_folder_of_sources_besides_src_is_read_and_written() {
    let fx = Fixture::new("other-src");
    let root = fx.path("");
    fs::rename(fx.path("src"), fx.path("code")).unwrap();
    let project = "{\"schemaVersion\": 1, \"sourceRoot\": \"code\"}";
    fs::write(fx.path(PROJECT), project).unwrap();
    let run = |args: &[&str]| {
        fx.json(&[args, &["-r", &root, "--src", "code"]].concat())
            .ok()
    };
    let edit = |args: &[&str]| fx.json(&[args, &["-r", &root]].concat()).ok();
    let found = run(&["f", "Workspace", "-n", "Spawner", "-F", "id"]);
    assert_eq!(found, json!([{"id": "spawner"}]));
    let read = run(&["in", "Workspace", "Spawner", "-F", "source"]).to_string();
    assert!(read.contains("print('spawn')"), "{read}");
    run(&["tr", "Workspace"]);
    run(&["bep", "-o", &fx.path("built.rbxlx")]);
    assert!(
        fs::read_to_string(fx.path("built.rbxlx"))
            .unwrap()
            .contains("print('spawn')")
    );
    let other = fx.text(&["tr", "Workspace", "-r", &root, "--src", "elsewhere"]);
    assert_eq!(
        other.err(),
        "This project has its sources in <root>/code, not in <root>/elsewhere"
    );
    edit(&[
        "cr",
        "Workspace",
        "--name",
        "Made",
        "--src-root",
        "code",
        "--class",
        "Script",
        "--property",
        "Enabled=false",
        "--attribute",
        "Kind=1",
    ]);
    assert!(fx.exists("code/Workspace/Made.server.luau") && !fx.exists("src"));
    let to = ["ServerScriptService", "--src-root", "code"];
    edit(&[&["mv", "Workspace.Made"][..], &to].concat());
    assert!(fx.exists("code/ServerScriptService/Made.server.luau"));
    let to = ["Named", "--src-root", "code"];
    edit(&[&["rn", "ServerScriptService.Made"][..], &to].concat());
    assert!(fx.exists("code/ServerScriptService/Named.server.luau"));
    edit(&[
        "cp",
        "ServerScriptService.Named",
        "--to-service",
        "Workspace",
        "--name",
        "Copied",
    ]);
    assert!(fx.exists("code/Workspace/Copied.server.luau") && !fx.exists("src"));
}

#[test]
fn a_project_file_is_formatted_in_one_way() {
    let fx = Fixture::new("formatted");
    let file = fx.path(PROJECT);
    fs::write(
        &file,
        "// of the team\n{\"schemaVersion\":1,/*a*/\n\"adapters\":[], \"name\" : /* ours */ \"Game\" // b\n}",
    )
    .unwrap();
    let fmt = |args: &[&str]| fx.text(&[&["fmt", &file], args].concat());
    assert!(fmt(&["--check"]).err().contains("is not formatted"));
    fmt(&[]).ok();
    let formatted = fs::read_to_string(&file).unwrap();
    assert!(
        formatted.starts_with("// of the team\n{\n  \"schemaVersion\": 1,\n  /*a*/\n"),
        "{formatted}"
    );
    assert!(
        formatted.contains("\"name\": /* ours */\n  \"Game\" // b\n}\n"),
        "{formatted}"
    );
    fmt(&["--check"]).ok();
    fmt(&[]).ok();
    assert_eq!(fs::read_to_string(&file).unwrap(), formatted);
}

/// A new project and one that lacks some get the same guides, and git keeps
/// the line ends of what Renium reads.
#[test]
fn every_project_gets_the_same_guides_and_line_ends() {
    let fx = Fixture::new("same-guides");
    let listed = |folder: &str| {
        let mut files = Vec::new();
        let mut open = vec![PathBuf::from(fx.path(folder)).join("RENIUM")];
        while let Some(folder) = open.pop() {
            for entry in fs::read_dir(&folder).unwrap() {
                let path = entry.unwrap().path();
                match path.is_dir() {
                    true => open.push(path),
                    false => files.push((
                        path.file_name().unwrap().to_owned(),
                        fs::read(&path).unwrap(),
                    )),
                }
            }
        }
        files.sort();
        files
    };
    for folder in ["new", "old"] {
        fs::create_dir(fx.path(folder)).unwrap();
    }
    fs::write(
        fx.path("old/renium.project.jsonc"),
        r#"{"schemaVersion":1}"#,
    )
    .unwrap();
    for folder in ["new", "old"] {
        let asked = ["--guides", "always", "--with", "git"];
        fx.text(&[&["init", &fx.path(folder)], &asked[..]].concat())
            .ok();
    }
    let new = listed("new");
    assert!(new.len() > 20, "{} guides", new.len());
    assert!(new == listed("old"));
    fs::remove_dir_all(fx.path("old/RENIUM/best-practices")).unwrap();
    fx.text(&["init", &fx.path("old"), "--guides", "always"])
        .ok();
    assert!(new == listed("old"));
    let kept = fs::read_to_string(fx.path("new/.gitattributes")).unwrap();
    for line in [
        ".gitattributes text eol=lf",
        ".gitignore text eol=lf",
        ".renium/.gitignore text eol=lf",
        "*.luau text eol=lf",
        "*.jsonc text eol=lf",
    ] {
        assert!(kept.lines().any(|one| one == line), "{line}");
    }
}

#[test]
fn a_source_root_may_be_missing_but_is_no_file() {
    let fx = Fixture::new("source-root");
    let project = r#"{"schemaVersion":1,"sourceRoot":"code"}"#;
    fs::write(fx.path(PROJECT), project).unwrap();
    fx.text(&["pv", "--project", &fx.path(PROJECT)]).ok();
    fs::write(fx.path("code"), "").unwrap();
    let told = fx.text(&["pv", "--project", &fx.path(PROJECT)]).err();
    assert!(told.contains("sourceRoot must be a directory"), "{told}");
}

#[test]
fn a_copy_of_a_package_keeps_its_name_and_place_when_the_package_changes() {
    let fx = Fixture::new("placed-copy");
    let root = fx.path("");
    let _here = crate::app::context::select_automation_for_thread(None, fx.root.clone(), None);
    let run = |args: &[&str]| fx.text(args).ok();
    let link = |args: &[&str]| run(&[args, &["--project-root", &root]].concat());
    let over = "--override-packages";
    let pack = ["lkp", "--link-folder", "links", "--id", "house", "--path"];
    let pack = [&pack[..], &["Workspace.House"]].concat();
    let part = |name: &str, at: &str| {
        let at = format!("Position={at}");
        run(&[
            "ba",
            "Workspace",
            "House",
            "-n",
            name,
            "-c",
            "Part",
            "-p",
            &at,
            over,
        ]);
    };
    run(&["ba", "Workspace", "-n", "House", "-c", "Model"]);
    part("Wall", "10,0,0");
    link(&pack);
    link(&["lka", "--id", "house", "--path", "Workspace.Second"]);
    link(&["lk"]);
    for (property, value) in [("Position", "[100,5,0]"), ("Orientation", "[0,90,0]")] {
        let of = ["Second.Wall", "-p", property, "--json", value, over];
        run(&[&["bs", "Workspace"], &of[..]].concat());
    }
    part("Lamp", "12,0,0");
    link(&pack);
    link(&["lk"]);
    for (name, place) in [("Wall", [100.0, 5.0, 0.0]), ("Lamp", [100.0, 5.0, -2.0])] {
        let path = format!("Second.{name}");
        let shown = run(&["in", "Workspace", &path, "-F", "CFrame"]);
        let at = &shown["props"]["CFrame"]["components"];
        let at = [0, 1, 2].map(|axis| at[axis].as_f64().unwrap().round());
        assert_eq!(at, place, "{name}: {shown}");
    }
}

#[test]
fn a_place_named_as_a_branch_is_only_taken_by_its_folder() {
    let fx = Fixture {
        root: temp_dir("offline-place-or-branch"),
    };
    let places =
        json!({"gameId": 1, "places": {"arena": {"root": "arena"}, "lobby": {"root": "lobby"}}});
    fs::write(fx.path("renium.experience.json"), places.to_string()).unwrap();
    for place in ["arena", "lobby"] {
        let scripts = fx.root.join(place).join("src/ServerScriptService");
        fs::create_dir_all(&scripts).unwrap();
        fs::write(scripts.join("Main.luau"), place).unwrap();
        fs::write(fx.root.join(place).join(PROJECT), r#"{"schemaVersion": 1}"#).unwrap();
    }
    let lobby = fx.path("lobby");
    let compared = || fx.json(&["cmp", "arena", "--against", "lobby", "--project", &lobby]);
    let told = compared().ok().to_string();
    assert!(told.contains("Main"), "{told}");
    assert!(git(&fx.root, &["init"]));
    assert!(git(&fx.root, &["add", "."]));
    assert!(git(&fx.root, &["commit", "-m", "one"]));
    compared().ok();
    assert!(git(&fx.root, &["branch", "arena"]));
    let refused = compared().err();
    assert!(
        refused.contains("arena is a place of this project and a Git revision; write "),
        "{refused}"
    );
}
