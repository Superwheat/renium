use super::*;
use crate::project::commands::IMPORTED_LISTED;

const STRUCTURED_FAILURE: &str = "command reported a structured failure";

#[test]
fn a_script_file_is_told_by_its_longest_suffix_in_any_case() {
    let naming = Default::default();
    for (file, class, name) in [
        ("Shop.Server.LUAU", "Script", Some("Shop")),
        ("Shop.client.lua", "LocalScript", Some("Shop")),
        ("Shop.v2.luau", "ModuleScript", Some("Shop.v2")),
        ("INIT.server.luau", "Script", None),
        ("a.init.luau", "ModuleScript", Some("a.init")),
        (".server.luau", "ModuleScript", Some(".server")),
    ] {
        let told = crate::editor::paths::infer_source_script(file, &naming);
        let (told, stem, _) = told.unwrap();
        assert_eq!((told, stem.as_deref()), (class, name), "{file}");
    }
    for file in ["Shop.txt", ".luau", "luau"] {
        assert!(crate::editor::paths::infer_source_script(file, &naming).is_none());
    }
}

#[test]
fn check_luau_parses_files_folders_and_reports_failures_in_both_modes() {
    let fx = Fixture::new("check");
    let valid = fx.path("valid.luau");
    fs::write(&valid, "local n: number = 1\nreturn n\n").unwrap();
    let invalid = fx.path("invalid.lua");
    fs::write(&invalid, "local n =").unwrap();
    assert_eq!(
        fx.text(&["ck", &valid]).ok(),
        json!({"checked": 1, "ok": true})
    );
    assert_eq!(
        fx.json(&["ck", &valid]).ok(),
        json!({"files": [{"file": "<root>/valid.luau", "ok": true}], "ok": true})
    );
    let failing = fx.text(&["ck", &valid, &invalid]);
    let syntax_error = "Invalid Luau syntax: syntax error: 1: Expected identifier when parsing expression, got <eof>";
    assert_eq!(
        failing.value,
        json!({"checked": 2, "files": [{"error": syntax_error, "file": "<root>/invalid.lua", "ok": false}], "ok": false})
    );
    assert_eq!(failing.error.as_deref(), Some(STRUCTURED_FAILURE));
    let failing_json = fx.json(&["ck", &valid, &invalid]);
    assert_eq!(
        failing_json.value,
        json!({"files": [{"file": "<root>/valid.luau", "ok": true}, {"error": syntax_error, "file": "<root>/invalid.lua", "ok": false}], "ok": false})
    );
    assert_eq!(failing_json.error.as_deref(), Some(STRUCTURED_FAILURE));
    let crlf = fx.path("crlf.luau");
    fs::write(&crlf, "local a = 1\r\nreturn a\r\n").unwrap();
    assert_eq!(
        fx.text(&["ck", &crlf]).ok(),
        json!({"checked": 1, "ok": true})
    );
    let bom = fx.path("bom.luau");
    fs::write(&bom, "\u{feff}return 1\n").unwrap();
    assert_eq!(
        fx.text(&["ck", &bom]).value["files"][0]["error"],
        json!(
            "The source starts with a UTF-8 byte order mark; strip it (the rest was not checked)"
        )
    );
    let binary = fx.path("binary.luau");
    fs::write(&binary, [0xff, 0xfe, 0x00]).unwrap();
    assert_eq!(
        fx.text(&["ck", &binary]).value["files"][0]["error"],
        json!("Cannot read <root>/binary.luau as UTF-8 text: stream did not contain valid UTF-8")
    );
    let missing = fx.text(&["ck", &fx.path("nope.luau")]);
    assert!(
        missing.value["files"][0]["error"]
            .as_str()
            .unwrap()
            .starts_with("Cannot read <root>/nope.luau as UTF-8 text")
    );
    assert_eq!(missing.error.as_deref(), Some(STRUCTURED_FAILURE));
    assert_eq!(
        fx.text(&["ck", &fx.path("src")]).ok(),
        json!({"checked": 3, "ok": true})
    );
    assert_eq!(
        fx.json(&["ck", &fx.path("src")]).ok()["files"],
        json!([
            {"file": "<root>/src/ReplicatedStorage/Shared/Config.luau", "ok": true},
            {"file": "<root>/src/Workspace/Lobby/Helper.client.luau", "ok": true},
            {"file": "<root>/src/Workspace/Spawner.server.luau", "ok": true},
        ])
    );
    fs::create_dir_all(fx.path("empty")).unwrap();
    assert_eq!(
        fx.text(&["ck", &fx.path("empty")]).err(),
        "No .luau or .lua files under <root>/empty"
    );
    let notes = fx.path("notes.txt");
    fs::write(&notes, "not code").unwrap();
    assert_eq!(
        fx.text(&["ck", &notes]).value["files"][0]["ok"],
        json!(false)
    );
    assert_eq!(
        fx.text(&["ck", "--project", &fx.path("renium.project.jsonc")])
            .ok(),
        json!({"checked": 3, "note": "no git repository here: checked every script of the project", "ok": true})
    );
    let project = fx.path("renium.project.jsonc");
    for (named, checked) in [
        ("ReplicatedStorage.Shared", 1),
        ("Lobby", 1),
        ("Workspace", 2),
    ] {
        assert_eq!(
            fx.text(&["ck", named, "--project", &project]).ok(),
            json!({"checked": checked, "ok": true}),
            "{named}"
        );
    }
    let config = "src/ReplicatedStorage/Shared/Config.luau";
    for file in [&config["src/".len()..], "Shared/Config.luau", "Config.luau"] {
        let checked = fx.text(&["ck", file, "--project", &project]).ok();
        assert_eq!(checked, json!({"checked": 1, "ok": true}), "{file}");
    }
    for unknown in ["Shared.Confg", "Shared/Confg.luau"] {
        let refused = fx.text(&["ck", unknown, "--project", &project]).err();
        assert!(
            refused.ends_with(&format!("nearest: {config}")),
            "{refused}"
        );
    }
    assert_eq!(
        fx.text(&["ck", "-", "-"]).err(),
        "Use - only once to read source from stdin"
    );
}

#[test]
fn a_changed_copy_is_checked_as_part_of_the_project() {
    let fx = empty_folder("check-with");
    write_files(
        &fx,
        &[
            ("game/renium.project.jsonc", r#"{"schemaVersion": 1}"#),
            ("game/src/ReplicatedStorage/Shop.luau", "return {}\n"),
            ("game/src/ReplicatedStorage/Old.luau", "return Lost\n"),
            (
                "game/src/ServerScriptService/Main.server.luau",
                "require(game.ReplicatedStorage.Shop) require(game.ReplicatedStorage.Gone)\n",
            ),
            ("game/src/ServerStorage/Shop.luau", "return {}\n"),
            ("new/src/ReplicatedStorage/Price.luau", "return Pric\n"),
            ("new/src/ReplicatedStorage/Old.luau", "return Lost, 1\n"),
        ],
    );
    let project = fx.path("game/renium.project.jsonc");
    let new = fx.path("new");
    let check = |more: &[&str]| fx.json(&[&["ck", "--project", &project], more].concat());
    // What the project has wrong itself is not told.
    let told = check(&["--with", &new]).ok();
    assert_eq!(
        told["undefinedNames"],
        json!(["src/ReplicatedStorage/Price.luau:1: Pric"])
    );
    assert_eq!(told["brokenRequires"], Value::Null);
    let told = check(&["--with", &new, "--with", "ReplicatedStorage.Shop="]).ok();
    let main = "src/ServerScriptService/Main.server.luau:1: require(game.ReplicatedStorage.Shop) require(game.ReplicatedStorage.Gone)";
    assert_eq!(told["brokenRequires"], json!([main]));

    // A chunk finds the modules of the copy.
    let price = ["--", "l", "--server", "return Price"];
    let told = check(&price).value;
    let named = "line:1: Price is nil: no local, global, service or ModuleScript has that name";
    assert_eq!(told["undefinedNames"], json!([named]));
    assert_eq!(
        check(&[&["--with", &*new], &price[..]].concat()).ok(),
        json!({"ok": true})
    );
    let told = check(&["--", "rbx", "play", "-s", "--until", "Shop.ready()"]).value;
    let shops = "--until:1: 2 modules are called Shop: ReplicatedStorage.Shop, ServerStorage.Shop; require the one you mean by its path";
    assert_eq!(told["undefinedNames"], json!([shops]));
    assert_eq!(told["missingFunctions"], Value::Null);
}

#[test]
fn copies_outside_of_a_project_are_checked_with_one_named_for_them() {
    let fx = empty_folder("check-types-alone");
    write_files(&fx, &[("new/Price.luau", "return 1\n")]);
    let copy = fx.path("new/Price.luau");
    let refused = fx.text(&["ck", "--types", &copy]).err();
    let asked = "<root>/new/Price.luau is in no project, and types come from all of a project's scripts. For copies of its scripts: `rbx -r PROJECT ck --types --with ";
    assert!(refused.starts_with(asked), "{refused}");
}

#[test]
fn what_the_project_tree_defines_is_changed_in_the_project_file() {
    const TREE: &str = r#""tree": {"ReplicatedStorage": {
        "Kit": {"$className": "Folder"}, "Prices": {"$path": "prices.model.json"}
    }}"#;
    let prices =
        r#"{"ClassName": "Folder", "Children": [{"Name": "Door", "ClassName": "Folder"}]}"#;
    let kit = (
        "Kit",
        "renium.project.jsonc under tree.ReplicatedStorage.Kit",
    );
    let ours = [
        kit,
        (
            "Prices",
            "renium.project.jsonc under tree.ReplicatedStorage.Prices",
        ),
        (
            "Prices.Door",
            "prices.model.json (renium.project.jsonc under tree.ReplicatedStorage.Prices)",
        ),
    ];
    let as_rojo_has_it = [
        kit,
        ("Prices", "prices.model.json"),
        ("Prices.Door", "prices.model.json"),
    ];
    for (tag, version, defined) in [
        ("tree-defines", r#""schemaVersion": 1, "#, ours),
        ("tree-defines-rojo", "", as_rojo_has_it),
    ] {
        let fx = empty_folder(tag);
        write_files(
            &fx,
            &[
                ("renium.project.jsonc", &format!("{{{version}{TREE}}}")),
                ("prices.model.json", prices),
            ],
        );
        let project = fx.path("renium.project.jsonc");
        let of = |words: &[&str]| fx.text(&[words, &["--project", &project]].concat());
        of(&["ba", "ReplicatedStorage", "-n", "Own", "-c", "Folder"]).ok();
        for (named, file) in defined {
            assert_eq!(
                of(&["bs", "ReplicatedStorage", named, "-p", "Archivable=false"]).err(),
                format!(
                    "{named} is defined in {file}, not in the ReplicatedStorage store; change it there"
                )
            );
        }
    }
}

#[test]
fn a_check_takes_what_git_has_as_changed_in_the_project() {
    let fx = empty_folder("check-git");
    let script = |name: &str| format!("game/src/ReplicatedStorage/{name}.luau");
    let write = |name: &str, source: &str| write_files(&fx, &[(&script(name), source)]);
    write_files(
        &fx,
        &[
            ("game/renium.project.jsonc", r#"{"schemaVersion": 1}"#),
            ("beside/Other.luau", "return 1\n"),
        ],
    );
    for name in ["Edited", "Gone", "Kept"] {
        write(name, "return 1\n");
    }
    for args in [
        &["init", "-q"][..],
        &["add", "-A"],
        &["commit", "-qm", "all"],
    ] {
        assert!(super::files::git(&fx.root, args), "{args:?}");
    }
    let project = fx.path("game/renium.project.jsonc");
    let check = || fx.json(&["ck", "--project", &project]).ok();
    let every = "nothing changed since the last commit: checked every script of the project";
    assert_eq!(check()["note"], every);

    write_files(&fx, &[("beside/Other.luau", "return 2\n")]);
    fs::remove_file(fx.path(&script("Gone"))).unwrap();
    write("Edited", "return 2\n");
    write("New", "return 2\n");
    let file = |name| json!({"file": format!("<root>/{}", script(name)), "ok": true});
    assert_eq!(check()["files"], json!([file("Edited"), file("New")]));
}

fn mapped_project(fx: &Fixture) -> String {
    for dir in [
        "mapped/src/server",
        "mapped/shared",
        "mapped/src/generated",
        "mapped/src/Workspace",
    ] {
        fs::create_dir_all(fx.path(dir)).unwrap();
    }
    fs::write(
        fx.path("mapped/src/server/Main.server.luau"),
        "print('main')\n",
    )
    .unwrap();
    fs::write(fx.path("mapped/shared/Util.luau"), "return 1\n").unwrap();
    fs::write(fx.path("mapped/src/generated/Gen.luau"), "return 2\n").unwrap();
    fs::write(
        fx.path("mapped/src/Workspace/Draft.server.txt"),
        "print('draft')\n",
    )
    .unwrap();
    fs::write(
        fx.path("mapped/renium.project.jsonc"),
        r#"{
  "schemaVersion": 1,
  "tree": {
    "ServerScriptService": { "$path": "src/server" }
  },
  "mounts": [
    {"source":"shared","target":"ReplicatedStorage.Shared","ownership":"read-only","optional":true}
  ],
  "syncRules": [
    { "pattern": "**/*.server.txt", "use": "serverScript", "suffix": ".server.txt" }
  ],
  "globIgnorePaths": ["src/generated/**"],
  "filters": [
    { "action": "ignore", "direction": "files-to-studio", "class": "ModuleScript" }
  ]
}
"#,
    )
    .unwrap();
    fx.path("mapped/renium.project.jsonc")
}

#[test]
fn validate_project_prints_a_line_in_text_mode_and_counts_in_json_mode() {
    let fx = Fixture::new("validate");
    let project = fx.path("renium.project.jsonc");
    let text = fx.text(&["pv", "--project", &project]);
    assert_eq!(text.error, None);
    assert_eq!(text.value, Value::Null);
    assert_eq!(text.stdout, "Validated <root>/renium.project.jsonc\n");
    let json_mode = fx.json(&["pv", "--project", &project]);
    assert_eq!(json_mode.stdout, "");
    assert_eq!(
        json_mode.value,
        json!({"adapters": 0, "entries": 0, "mounts": 0, "ok": true, "project": "<root>/renium.project.jsonc"})
    );
    let mapped = mapped_project(&fx);
    assert_eq!(
        fx.json(&["pv", "--project", &mapped]).ok(),
        json!({"adapters": 0, "entries": 4, "mounts": 1, "ok": true, "project": "<root>/mapped/renium.project.jsonc"})
    );
    assert_eq!(
        fx.json(&["pv", "--project", &fx.path("mapped")]).ok()["project"],
        json!("<root>/mapped/renium.project.jsonc")
    );
    fs::write(fx.path("mapped/shared/items.csv"), "a,b\n").unwrap();
    fs::write(fx.path("mapped/src/generated/skip.json"), "{}").unwrap();
    assert_eq!(
        fx.json(&["pv", "--project", &mapped]).ok()["warning"],
        json!(
            r#"Not built, as no sync rule says what they become: shared/items.csv. Add "syncRules": [{"pattern":"**/*.csv","use":"csv","suffix":".csv"}] to renium.project.jsonc, with "use": "ignore" for files that belong in no place"#
        )
    );
    fs::create_dir_all(fx.path("broken")).unwrap();
    fs::write(fx.path("broken/renium.project.jsonc"), "{ not json").unwrap();
    assert!(
        fx.text(&["pv", "--project", &fx.path("broken/renium.project.jsonc")])
            .err()
            .starts_with("Invalid JSONC")
    );
    fs::write(
        fx.path("broken/renium.project.jsonc"),
        r#"{"schemaVersion":1,"mounts":[{"source":"../outside","target":"ReplicatedStorage.X"}]}"#,
    )
    .unwrap();
    let escaped = fx
        .text(&["pv", "--project", &fx.path("broken/renium.project.jsonc")])
        .err();
    assert!(
        escaped.contains("outside") || escaped.contains("escape"),
        "{escaped}"
    );
    fs::write(
        fx.path("broken/renium.project.jsonc"),
        r#"{"schemaVersion":1}"#,
    )
    .unwrap();
    let service = fx.path("broken/src/ServerScriptService");
    fs::create_dir_all(&service).unwrap();
    fs::write(format!("{service}/Lost.meta.json"), "{}").unwrap();
    assert_eq!(
        fx.json(&["pv", "--project", &fx.path("broken")]).ok()["warning"],
        json!(
            "No instance has the name of src/ServerScriptService/Lost.meta.json; add it beside the file, or set $className in the file to create one."
        )
    );
    assert_eq!(
        fx.text(&["pv", "--project", &fx.path("nope.jsonc")]).err(),
        "Project file does not exist: <root>/nope.jsonc"
    );
}

/// Errors about a file name it, not the staged copy a build reads.
#[test]
fn errors_name_the_broken_file() {
    let fx = empty_folder("broken-files");
    let project = r#"{"schemaVersion":1,"mounts":[{"source":"lib","target":"ReplicatedStorage.Lib"}],"syncRules":[
        {"pattern":"**/*.model.json","suffix":".model.json","use":"model-json"},
        {"pattern":"**/*.csv","suffix":".csv","use":"csv"},{"pattern":"**/*.json","suffix":".json","use":"json"}]}"#;
    write_files(
        &fx,
        &[
            ("renium.project.jsonc", project),
            ("lib/A.luau", "return 1"),
        ],
    );
    let place = fx.path("built.rbxl");
    for (file, text) in [
        ("lib/B.model.json", &b"{"[..]),
        ("lib/B.csv", b"Key,en\n\"a"),
        ("lib/B.json", b"{"),
        ("lib/A.meta.json", b"{"),
        ("lib/A.luau", b"return '\xe9'"),
    ] {
        fs::write(fx.root.join(file), text).unwrap();
        let project = fx.path("renium.project.jsonc");
        let error = fx
            .text(&["build", "--project", &project, "-o", &place])
            .err();
        assert!(error.contains(&format!("<root>/{file}")), "{error}");
        fs::remove_file(fx.root.join(file)).unwrap();
    }
}

/// An empty project folder, for projects a test writes itself.
fn empty_folder(tag: &str) -> Fixture {
    Fixture {
        root: temp_dir(&format!("offline-{tag}")),
    }
}

fn write_files(fx: &Fixture, files: &[(&str, &str)]) {
    for (relative, content) in files {
        let path = fx.root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
}

#[test]
fn a_script_and_a_script_folder_of_its_name_are_built_each_with_its_own_text() {
    let fx = empty_folder("twin-scripts");
    let texts = ["return 'file'\n", "return 'folder'\n"];
    let [file, folder] = ["Shop.luau", "Shop/init.luau"].map(|name| format!("src/Teams/{name}"));
    write_files(&fx, &[(&file, texts[0]), (&folder, texts[1])]);
    fx.text(&["init", &fx.path("")]).ok();
    let [place, model] = ["built.rbxlx", "built.rbxmx"].map(|name| fx.path(name));
    fx.text(&["bep", "-r", &fx.path(""), "-o", &place]).ok();
    let teams = crate::project::config::ProjectTarget::Shorthand("Teams".into());
    let root = fx.root.join("src");
    crate::rbx::model::build_project_model((&root).into(), &teams, Path::new(&model)).unwrap();
    for built in [place, model] {
        let built = fs::read_to_string(built).unwrap();
        assert_eq!(texts.map(|text| built.matches(text.trim()).count()), [1, 1]);
    }
}

/// Builds the project into a place and returns the one instance named `name`
/// with the properties asked for.
fn built_instance(fx: &Fixture, name: &str, props: &str) -> Value {
    let place = fx.path("built.rbxl");
    fx.text(&[
        "build",
        "--project",
        &fx.path("renium.project.jsonc"),
        "-o",
        &place,
    ])
    .ok();
    let found = fx.json(&["q", &place, "-n", name, "--props", props]).ok();
    let matches = found["matches"].as_array().unwrap();
    assert_eq!(matches.len(), 1, "{found}");
    matches[0].clone()
}

#[test]
fn test_scripts_know_what_studio_added_and_what_it_keeps_from_games() {
    let fx = empty_folder("unit-newer");
    let script = r#"local image = game:GetService("AssetService"):CreateEditableImage({ Size = Vector2.one })
for _, how in { Enum.ImageCombineType.Overwrite, Enum.ImageCombineType.Difference } do
    image:DrawRectangle(Vector2.zero, Vector2.one, Color3.new(1, 1, 1), 0, how)
end
local drawn = buffer.readu8(image:ReadPixelsBuffer(Vector2.zero, Vector2.one), 0)
local _, refused = pcall(function() image:DrawTriangle() end)
return drawn, Enum.PartType.Capsule.Name, refused, Instance.new("AnimationPlayer").AutoPlay
"#;
    write_files(
        &fx,
        &[
            ("renium.project.jsonc", r#"{"schemaVersion": 1}"#),
            ("src/ReplicatedStorage/Shop.luau", "return {}\n"),
            ("checks/Newer.luau", script),
        ],
    );
    let project = fx.path("renium.project.jsonc");
    let told = fx.text(&[
        "test",
        "--offline",
        "checks/Newer.luau",
        "--project",
        &project,
    ]);
    let told = told.ok();
    let returned = told["returned"].as_str().unwrap_or_default();
    assert!(returned.starts_with("0, \"Capsule\", "), "{told}");
    let refused = "The current thread cannot call 'DrawTriangle' (lacking capability RobloxScript)";
    assert!(returned.contains(refused), "{told}");
    assert!(returned.ends_with(", true"), "{told}");
}

/// Scenario PLAY-154 compares the two in Studio itself.
#[test]
fn a_test_script_prints_what_it_printed_in_studio() {
    let fx = empty_folder("unit-same");
    let script = include_str!("../../../scenarios/areas/same_values.luau");
    let project = r#"{"schemaVersion": 1}"#;
    write_files(
        &fx,
        &[
            ("renium.project.jsonc", project),
            ("src/ReplicatedStorage/Shop.luau", "return {}\n"),
            ("Same.luau", script),
        ],
    );
    let shapes = include_bytes!("../../../scenarios/areas/same_shapes.rbxm");
    std::fs::write(fx.path("same_shapes.rbxm"), shapes).unwrap();
    let project = fx.path("renium.project.jsonc");
    let told = fx
        .text(&["test", "--offline", "Same.luau", "--project", &project])
        .ok();
    let whole = told["allPrintedIn"].as_str().unwrap();
    let whole = fx.path(whole.strip_prefix("<root>/").unwrap());
    let printed = std::fs::read_to_string(whole).unwrap();
    let studio = include_str!("../../../scenarios/areas/same_values.txt");
    for (line, in_studio) in printed.lines().zip(studio.lines()) {
        assert_eq!(line, in_studio);
    }
    assert_eq!(printed.lines().count(), studio.lines().count());
}

#[test]
fn a_test_that_fails_stands_with_the_last_lines_that_were_printed() {
    let fx = empty_folder("unit-tests-printed");
    write_files(
        &fx,
        &[
            ("renium.project.jsonc", r#"{"schemaVersion": 1}"#),
            ("src/ServerStorage/Fails.test.luau", "error(\"broken\")\n"),
            (
                "src/ServerStorage/Loud.test.luau",
                "for line = 1, 30 do print(\"line\", line) end\nreturn \"done\"\n",
            ),
            ("src/ServerStorage/Silent.test.luau", "assert(true)\n"),
        ],
    );
    let project = fx.path("renium.project.jsonc");
    let run = |words: &[&str]| {
        fx.text(&[&["test", "--offline"], words, &["--project", &project]].concat())
    };
    let without = |answer: &Value, names: &[&str]| {
        for name in names {
            assert_eq!(answer.get(name), None, "{answer}");
        }
    };
    let all = run(&[]).value;
    assert_eq!(
        [&all["passed"], &all["failed"]],
        [&json!(2), &json!(1)],
        "{all}"
    );
    let printed = (11..=30).map(|line| format!("line {line}"));
    assert_eq!(all["printed"], json!(printed.collect::<Vec<_>>()));
    without(&all, &["printedBefore", "returned"]);
    let loud = run(&["src/ServerStorage/Loud.test.luau"]).ok();
    assert_eq!(loud["printed"].as_array().unwrap().len(), 30);
    without(&loud, &["printedBefore"]);
    let silent = run(&["src/ServerStorage/Silent.test.luau"]).ok();
    without(&silent, &["printed", "printedBefore", "notes"]);
}

#[test]
fn test_scripts_run_without_studio_and_name_what_failed() {
    let fx = empty_folder("unit-tests");
    write_files(
        &fx,
        &[
            ("renium.project.jsonc", r#"{"schemaVersion": 1}"#),
            (
                "src/ReplicatedStorage/Prices.luau",
                "local Prices = {}\nfunction Prices.of(n: number) return Vector3.new(n, 0, 0) * 2 end\nreturn Prices\n",
            ),
            (
                "src/ReplicatedStorage/Prices.spec.luau",
                r#"return function()
    local Prices = require(script.Parent.Prices)
    describe("Prices", function()
        it("doubles", function()
            task.wait(3600)
            expect(Prices.of(2)).to.equal(Vector3.new(4, 0, 0))
        end)
        it("fails", function()
            expect(Prices.of(2).X).toBe(5)
        end)
        it("needs a game", function()
            game:GetService("PathfindingService"):CreatePath()
        end)
        it.skip("waits", error)
    end)
end
"#,
            ),
            (
                "src/ServerStorage/Other.test.luau",
                "local n = game:GetService(\"ReplicatedStorage\").Prices\nassert(n:IsA(\"ModuleScript\"))\n",
            ),
            (
                "checks/Values.luau",
                r#"local frame = CFrame.fromOrientation(0.4, -1.1, 2.3) + Vector3.new(1, 2, 3)
local x, y, z = frame:ToOrientation()
print(string.format("%.1f %.1f %.1f", x, y, z))
local other = CFrame.fromAxisAngle(Vector3.new(1, 2, -3), 1.2) * CFrame.Angles(0.3, 0.5, -0.7)
local half = frame:Lerp(other, 0.5)
assert(half:Lerp(other, 1):FuzzyEq(other, 0.001) and frame:Lerp(other, 0):FuzzyEq(frame, 0.001))
assert(math.abs(frame:AngleBetween(half) * 2 - frame:AngleBetween(other)) < 0.001)
for _, order in Enum.RotationOrder:GetEnumItems() do
    local a, b, c = other:ToEulerAngles(order)
    assert(CFrame.fromEulerAngles(a, b, c, order):FuzzyEq(other, 0.001), order.Name)
end
local from, to = Vector3.new(1, 2, 3).Unit, Vector3.new(-2, 0, 1).Unit
assert(CFrame.lookAt(Vector3.zero, Vector3.yAxis).RightVector == -Vector3.zAxis)
assert((CFrame.fromRotationBetweenVectors(from, to) * from):FuzzyEq(to, 0.001))
assert(math.abs(Random.new(5):NextUnitVector().Magnitude - 1) < 0.001)
assert(frame.lookVector == frame.LookVector and Vector2.new(5, 7) // 2 == Vector2.new(2, 3))
return true, { near = Ray.new(Vector3.zero, Vector3.xAxis):Distance(Vector3.new(9, 3.5, 0)) }
"#,
            ),
            (
                "checks/World.client.luau",
                r#"local HttpService = game:GetService("HttpService")
local house = Instance.new("Model")
local function part(class, at, size)
    local made = Instance.new(class)
    made.Anchored, made.Size, made.Position, made.Parent = true, size, at, house
    return made
end
local wall = part("Part", Vector3.new(10, 0, 0), Vector3.new(2, 20, 20))
local ramp = part("WedgePart", Vector3.new(0, 0, 30), Vector3.new(4, 4, 4))
local heard = {}
game:GetService("CollectionService"):GetInstanceAddedSignal("Lamp"):Connect(function(lamp)
    table.insert(heard, lamp.Name)
end)
wall:AddTag("Lamp")
house.Parent = workspace
task.wait()
assert(#heard == 1)
local params = RaycastParams.new()
params.FilterDescendantsInstances = { char() }
local hit = workspace:Raycast(Vector3.zero, Vector3.xAxis * 50, params)
assert(hit.Instance == wall and hit.Distance == 9 and hit.Normal == -Vector3.xAxis)
assert(workspace:Spherecast(Vector3.zero, 1, Vector3.xAxis * 50, params).Distance == 8)
local down = workspace:Raycast(Vector3.new(0, 10, 30), Vector3.yAxis * -50, params)
assert(down.Instance == ramp and down.Position:FuzzyEq(Vector3.new(0, 0, 30), 0.001))
assert(#workspace:GetPartsInPart(wall) == 0 and wall.Orientation["Y"] == 0)
house:PivotTo(CFrame.new(0, 100, 0))
assert(workspace:Raycast(Vector3.zero, Vector3.xAxis * 50, params) == nil)
hum():TakeDamage(30)
local frames = 0
local counted = game:GetService("RunService").RenderStepped:Connect(function()
    frames += 1
end)
task.wait(1)
counted:Disconnect()
assert(hum().Health == 70 and frames > 58 and game.Players.LocalPlayer == me)
local remote, got = Instance.new("RemoteEvent"), nil
remote.OnServerEvent:Connect(function(player, list)
    got = { player, list }
end)
remote:FireServer({ 1, 2 })
task.wait()
assert(got[1] == me and #got[2] == 2)
local list = HttpService:JSONDecode("[1,null,3]")
assert(list[2] == nil and list[3] == 3 and HttpService:JSONEncode({ a = { true } }) == '{"a":[true]}')
local label = Instance.new("TextLabel")
label.Font = Enum.Font.GothamBold
assert(label.FontFace.Weight == Enum.FontWeight.Bold)
return string.rep("x", 20000)
"#,
            ),
            (
                "checks/Took.luau",
                "local function add(many) return function() local n = 0 for i = 1, many do n += i end return n end end\nlocal ms = took({ long = add(40000), short = add(1000) })\nreturn ms.long > ms.short * 10, took(add(1000)) > 0, os.clock() - os.clock()\n",
            ),
            (
                "checks/Drawn.luau",
                r#"local AssetService = game:GetService("AssetService")
local mesh = AssetService:CreateEditableMesh()
local at = mesh:BatchAdd(Enum.MeshAttribute.Vertex, {
    Vector3.zero, Vector3.new(2, 0, 0), Vector3.new(2, 0, 4), Vector3.new(0, 0, 4),
})
local face = mesh:AddFace(at[1], at[4], at[3], at[2])
assert(mesh:GetNormal(mesh:GetFaceNormals(face)[1]) == Vector3.yAxis)
mesh:Triangulate()
assert(#mesh:GetFaces() == 2 and #mesh:GetVertices() == 4)
assert(not pcall(mesh.GetPosition, mesh, face))
local part = AssetService:CreateMeshPartAsync(Content.fromObject(mesh))
assert(part.Size:FuzzyEq(Vector3.new(2, 0.001, 4)) and part.MeshContent.Object == mesh)

local wide = 64
local pixels = buffer.create(wide * wide * 4)
for index = 0, wide * wide - 1 do
    local light = 1 / (1 + (Vector3.new(index % wide, 0, index // wide) - Vector3.zero).Magnitude)
    buffer.writeu32(pixels, index * 4, bit32.bor(0xFF000000, math.round(light * 255)))
end
local image = AssetService:CreateEditableImage({ Size = Vector2.one * wide })
image:WritePixelsBuffer(Vector2.zero, image.Size, pixels)
image:DrawRectangle(Vector2.new(1, 0), Vector2.one, Color3.new(0, 1, 0), 0.5, Enum.ImageCombineType.AlphaBlend)
local drawn = image:ReadPixelsBuffer(Vector2.zero, Vector2.new(3, 1))
return buffer.readu32(drawn, 0), buffer.readu32(drawn, 4), buffer.readu32(drawn, 8)
"#,
            ),
            ("checks/Missing.luau", "CFrame.fromNothing(1)\n"),
            (
                "checks/Nil.luau",
                "local lamp = { on = nil }\nprint(lamp.on())\n",
            ),
            (
                "checks/Named.luau",
                "local screens = 0\nscreens += Screens.count\n",
            ),
            (
                "src/StarterPlayer/StarterPlayerScripts/Screens/init.luau",
                "return { count = require(script.Screen) }\n",
            ),
            (
                "src/StarterPlayer/StarterPlayerScripts/Screens/Screen.luau",
                "local Players = game:GetService(\"Players\")\n\nreturn #Players.LocalPlayer:WaitForChild(\"PlayerGui\"):GetChildren()\n",
            ),
            (
                "checks/Thread.luau",
                "task.spawn(function() error(\"lost\") end)\ntask.defer(function() error(\"later\") end)\ngame:GetService(\"RunService\").Heartbeat:Once(function() error(\"frame\") end)\ntask.wait()\n",
            ),
        ],
    );
    let project = fx.path("renium.project.jsonc");
    let run = |words: &[&str]| {
        fx.text(&[&["test", "--offline"], words, &["--project", &project]].concat())
    };
    let all = run(&[]);
    assert_eq!(all.error.as_deref(), Some(STRUCTURED_FAILURE));
    assert_eq!(
        [&all.value["passed"], &all.value["failed"]],
        [&json!(2), &json!(2)],
        "{}",
        all.value
    );
    let failures = all.value["failures"].to_string();
    for told in ["Prices.spec.luau:9", "5", "needs Studio"] {
        assert!(failures.contains(told), "{told}: {failures}");
    }
    assert_eq!(
        run(&["src/ServerStorage/Other.test.luau"]).ok()["passed"],
        1
    );
    // A script asked for by name tells what it prints and returns, wherever it
    // lies and however it ends.
    let values = run(&["checks/Values.luau"]).ok();
    assert_eq!(values["returned"], "true, {near = 3.5}", "{values}");
    assert_eq!(values["printed"], json!(["0.4 -1.1 2.3"]));
    let drawn = run(&["checks/Drawn.luau"]).ok();
    let red = |light: f64| 0xFF00_0000_u32 + (255.0 * light).round() as u32;
    // Halfway between the two, the alpha as well.
    let mixed = 0xBF00_803F_u32;
    let expected = format!("{}, {mixed}, {}", red(1.0), red(1.0 / 3.0));
    assert_eq!(drawn["returned"], json!(expected), "{drawn}");
    // On a busy machine one measurement may find no sure difference.
    let mut took = json!(null);
    for _ in 0..5 {
        took = run(&["checks/Took.luau"]).ok();
        let long = took["printed"][1].as_str().unwrap_or_default();
        if took["returned"] == "true, true, 0" && long.ends_with(" times short") {
            break;
        }
    }
    assert_eq!(took["returned"], "true, true, 0", "{took}");
    let printed = took["printed"].as_array().unwrap();
    let [short, long, it] = [0, 1, 2].map(|at| printed[at].as_str().unwrap());
    let ms = short
        .strip_prefix("short took ")
        .and_then(|rest| rest.split_once(" ms ")?.0.parse::<f64>().ok());
    assert!(ms.is_some_and(|ms| ms < 5.0), "{short}");
    assert!(
        long.starts_with("long took ") && long.ends_with(" times short"),
        "{long}"
    );
    assert!(it.starts_with("it took "), "{it}");
    let world = run(&["checks/World.client.luau"]).ok();
    let text = world["returned"].as_str().unwrap_or_default();
    let saved = text.split('"').nth(1).unwrap_or_default();
    let saved = saved.replace("<root>", &fx.path(""));
    let saved = std::fs::read_to_string(saved).unwrap_or_default();
    assert_eq!(saved.trim().len(), 20_000, "{world}");
    let missing = run(&["checks/Missing.luau"]).value;
    let told = missing["failures"].to_string();
    assert!(
        told.contains("CFrame.fromNothing does not exist in a test without Studio"),
        "{missing}"
    );
    // What was nil is told, and the way to a module that did not load.
    let failure = |file: &str| run(&[file]).value["failures"][0].to_string();
    let told = failure("checks/Nil.luau");
    assert!(
        told.contains("Nil.luau:2: attempt to call a nil value; `lamp.on` is nil"),
        "{told}"
    );
    let told = failure("checks/Named.luau");
    for part in [
        "Screens/Screen.luau:3: attempt to index nil with 'WaitForChild'; `Players.LocalPlayer` is nil",
        "NAME.client.luau",
        "; checks/Named.luau:2 loads it through Screens",
    ] {
        assert!(told.contains(part), "{part}: {told}");
    }
    let threads = run(&["checks/Thread.luau"]).value;
    assert_eq!(
        [&threads["passed"], &threads["failed"]],
        [&json!(0), &json!(3)],
        "{threads}"
    );
}

/// What one script returns in a project of its own.
fn returned_by(name: &str, script: &str) -> String {
    let fx = empty_folder(name);
    write_files(
        &fx,
        &[
            ("renium.project.jsonc", r#"{"schemaVersion": 1}"#),
            ("src/ReplicatedStorage/Shop.luau", "return {}\n"),
            ("checks/It.luau", script),
        ],
    );
    let project = fx.path("renium.project.jsonc");
    let words = ["test", "--offline", "checks/It.luau", "--project", &project];
    let told = fx.text(&words).ok();
    told["returned"].as_str().unwrap_or_default().to_string()
}

#[test]
fn offline_tests_count_with_frames_sides_and_colors_as_roblox_does() {
    let script = r#"local one, two = Vector2.new(6, 8), Vector2.new(3, -2)
assert(one + two == Vector2.new(9, 6) and one - two == Vector2.new(3, 10) and -one == Vector2.new(-6, -8))
assert(one / two == Vector2.new(2, -4) and one / 2 == Vector2.new(3, 4) and 2 * one == Vector2.new(12, 16))
assert(one:Dot(two) == 2 and one:Cross(two) == -36 and one:Lerp(two, 0.5) == Vector2.new(4.5, 3))
assert(one.Magnitude == 10 and one.Unit:FuzzyEq(Vector2.new(0.6, 0.8)))

local small, large = UDim.new(0.25, 10.9), UDim.new(1, -4)
assert(small.Offset == 10 and small + large == UDim.new(1.25, 6) and small - large == UDim.new(-0.75, 14))
assert(-large == UDim.new(-1, 4) and large.Scale == 1)
local size = UDim2.new(small, large)
assert(size == UDim2.new(0.25, 10, 1, -4) and size.X == small and size.Height == large)
assert(size + UDim2.fromScale(0.5, 1) == UDim2.new(0.75, 10, 2, -4))
assert(size - UDim2.fromOffset(4.5, 6) == UDim2.new(0.25, 6, 1, -10))

local red = Color3.fromRGB(255, 0, 51)
assert(red == Color3.new(1, 0, 0.2) and red:Lerp(Color3.new(0, 1, 0.2), 0.25) == Color3.new(0.75, 0.25, 0.2))

local at, ahead = Vector3.new(1, 2, 3), Vector3.new(0, 0, 2)
local frame = CFrame.lookAlong(at, ahead)
assert(frame.LookVector == Vector3.zAxis and frame.RightVector == -Vector3.xAxis and frame.Position == at)
assert((frame - at).Position == Vector3.zero and (frame - at).LookVector == Vector3.zAxis)
assert(CFrame.fromMatrix(at, -Vector3.xAxis, Vector3.yAxis) == frame)
assert(CFrame.fromMatrix(at, -Vector3.xAxis, Vector3.yAxis, -Vector3.zAxis) == frame)
assert(frame:ToObjectSpace(frame) == CFrame.identity and frame:PointToObjectSpace(at + ahead) == Vector3.new(0, 0, -2))
assert(at:Max(Vector3.new(2, 0, 3)) == Vector3.new(2, 2, 3) and at:Min(Vector3.new(2, 0, 3)) == Vector3.new(1, 0, 3))

local told = {}
for _, wrong in {
    function() return one + 1 end,
    function() return frame - size end,
    function() return size + red end,
    function() return one:Dot() end,
    function() return one:Dot(1) end,
    function() return red:Lerp(one, 1) end,
    function() return one.Z end,
} do
    local _, why = pcall(wrong)
    table.insert(told, (string.gsub(tostring(why), "^.-:%d+: ", "")))
end
return table.concat(told, "; ")
"#;
    let told = [
        "invalid argument #2 (Vector2 expected, got number)",
        "invalid argument #2 (Vector3 expected, got UDim2)",
        "invalid argument #2 (UDim2 expected, got Color3)",
        "Argument 2 missing or nil",
        "Unable to cast double to Vector2",
        "Unable to cast Vector2 to Color3",
        "Z is not a valid member of Vector2",
    ];
    assert_eq!(returned_by("unit-kinds", script), told.join("; "));
}

#[test]
fn offline_tests_meet_a_ball_a_cylinder_and_a_turned_part_where_they_are() {
    let script = r#"local function part(shape, at, size)
    local made = Instance.new("Part")
    made.Name, made.Shape, made.Anchored, made.Size, made.CFrame = shape.Name, shape, true, size, at
    made.Parent = workspace
    return made
end
local ball = part(Enum.PartType.Ball, CFrame.new(10, 0, 0), Vector3.one * 4)
part(Enum.PartType.Cylinder, CFrame.new(0, 0, -30), Vector3.new(4, 6, 6))
part(Enum.PartType.Block, CFrame.new(0, 0, 30) * CFrame.Angles(0, math.rad(45), 0), Vector3.new(4, 4, 4))
local told = {}
local function tell(what, hit)
    local text = hit and string.format("%s %.2f (%d, %d, %d)", hit.Instance.Name, hit.Distance, math.round(hit.Normal.X), math.round(hit.Normal.Y), math.round(hit.Normal.Z))
    table.insert(told, `{what}: {text or "nothing"}`)
end
local along, down = Vector3.xAxis * 50, Vector3.yAxis * -50
tell("ball", workspace:Raycast(Vector3.zero, along))
tell("beside the ball", workspace:Raycast(Vector3.new(0, 1.9, 1.9), along))
tell("top", workspace:Raycast(Vector3.new(0, 10, -30), down))
tell("cap", workspace:Raycast(Vector3.new(-10, 0, -30), along))
tell("beside the cap", workspace:Raycast(Vector3.new(-10, 2.5, -27.5), along))
tell("edge", workspace:Blockcast(CFrame.new(-10, 0, 30), Vector3.one * 2, along))
tell("block", workspace:Blockcast(CFrame.new(), Vector3.one * 2, along))

local function names(found)
    for index, met in found do
        found[index] = met.Name
    end
    return if #found > 0 then table.concat(found, " ") else "nothing"
end
table.insert(told, "box at its corner: " .. names(workspace:GetPartBoundsInBox(CFrame.new(10, 2.2, 2.2), Vector3.one)))
table.insert(told, "too far: " .. names(workspace:GetPartBoundsInRadius(Vector3.new(10, 3, 0), 0.5)))
table.insert(told, "near: " .. names(workspace:GetPartBoundsInRadius(Vector3.new(10, 3, 0), 1.5)))
local probe = part(Enum.PartType.Block, CFrame.new(10, 1.9, 1.9), Vector3.one * 0.5)
table.insert(told, "part at its corner: " .. names(workspace:GetPartsInPart(probe)))
probe.Position = Vector3.new(10, 1.2, 1.2)
table.insert(told, "part in it: " .. names(workspace:GetPartsInPart(probe)))
probe.Position = Vector3.new(0, 10, -30)
tell("part falls", workspace:Shapecast(probe, down))
ball:Destroy()
tell("gone", workspace:Raycast(Vector3.zero, along))
local met = 0
for step = 1, 20 do
    part(Enum.PartType.Block, CFrame.new(step * 10, 0, 100), Vector3.one * 2)
end
for step = 1, 20 do
    local hit = workspace:Raycast(Vector3.new(step * 10, 10, 100), down)
    met += if hit and hit.Instance.Position.X == step * 10 then 1 else 0
end
table.insert(told, `each of a row: {met}`)
return table.concat(told, "; ")
"#;
    let told = [
        "ball: Ball 8.00 (-1, 0, 0)",
        "beside the ball: nothing",
        "top: Cylinder 7.00 (0, 1, 0)",
        "cap: Cylinder 8.00 (-1, 0, 0)",
        "beside the cap: nothing",
        "edge: Block 6.17 (-1, 0, 0)",
        "block: Ball 7.00 (-1, 0, 0)",
        "box at its corner: Ball",
        "too far: nothing",
        "near: Ball",
        "part at its corner: nothing",
        "part in it: Ball",
        "part falls: Cylinder 6.75 (0, 1, 0)",
        "gone: nothing",
        "each of a row: 20",
    ];
    assert_eq!(returned_by("unit-shapes", script), told.join("; "));
}

#[test]
fn values_of_roblox_compute_in_offline_tests_as_in_studio() {
    let script = r#"local wrong = {}
local function same(what, one, other)
    if one ~= other then
        table.insert(wrong, `{what}: {one}, not {other}`)
    end
end
local function refuses(words, run, ...)
    local done, why = pcall(run, ...)
    if done or not string.find(why, words, 1, true) then
        table.insert(wrong, `{why}, not {words}`)
    end
end
local at = CFrame.new(1, 2, 3)
same("CFrame - Vector3", at - Vector3.one, CFrame.new(0, 1, 2))
local along = CFrame.lookAlong(Vector3.yAxis, Vector3.xAxis)
same("lookAlong", along.LookVector, Vector3.xAxis)
same("its right", along.RightVector, Vector3.zAxis)
same("its place", along.Position, Vector3.yAxis)
local matrix = CFrame.fromMatrix(Vector3.one, Vector3.yAxis, -Vector3.xAxis)
same("fromMatrix", matrix.ZVector, Vector3.zAxis)
same("its right", matrix.RightVector, Vector3.yAxis)
local inverse = at.Inverse
same("Inverse", inverse(at), CFrame.new(-1, -2, -3))
refuses("invalid argument #2 (Vector3 expected, got number)", function() return at * 5 end)
refuses("invalid argument #2 (Vector3 expected, got nil)", function() return at + nil end)
refuses("invalid argument #2 (Vector3 expected, got Instance)", function() return at * workspace end)

local a, b = Vector2.new(3, 4), Vector2.new(1, 2)
same("Vector2 + Vector2", a + b, Vector2.new(4, 6))
same("Vector2 - Vector2", a - b, Vector2.new(2, 2))
same("Vector2 / Vector2", a / b, Vector2.new(3, 2))
same("Vector2 / number", a / 2, Vector2.new(1.5, 2))
same("-Vector2", -a, Vector2.new(-3, -4))
same("Dot", a:Dot(b), 11)
same("Cross", a:Cross(b), 2)
same("Lerp", a:Lerp(b, 0.5), Vector2.new(2, 3))
refuses("Unable to cast double to Vector2", a.Dot, a, 5)
refuses("Unable to cast string to Vector2", a.Dot, a, "b")
refuses("Argument 2 missing or nil", a.Dot, a)

local red = Color3.fromRGB(255, 0, 51)
same("fromRGB", red, Color3.new(1, 0, 0.2))
same("Color3.R", red.R, 1)

local one, other = UDim.new(0.5, 10.7), UDim.new(1, -4)
same("Scale", one.Scale, 0.5)
same("Offset", one.Offset, 10)
same("UDim + UDim", one + other, UDim.new(1.5, 6))
same("UDim - UDim", one - other, UDim.new(-0.5, 14))
same("-UDim", -other, UDim.new(-1, 4))
local both = UDim2.new(one, other)
same("UDim2 of UDims", both, UDim2.new(0.5, 10, 1, -4))
same("UDim2.X", both.X, one)
same("UDim2.Height", both.Height, other)
same("UDim2 + UDim2", both + both, UDim2.new(1, 20, 2, -8))
same("UDim2 - UDim2", both - UDim2.new(0.5, 1, 0, 1), UDim2.new(0, 9, 1, -5))
same("fromScale", UDim2.fromScale(0.5, 1), UDim2.new(0.5, 0, 1, 0))
same("fromOffset", UDim2.fromOffset(5.9, 7), UDim2.new(0, 5, 0, 7))

local Encoding = game:GetService("EncodingService")
for name, known in {
    Md5 = "900150983cd24fb0d6963f7d28e17f72",
    Sha1 = "a9993e364706816aba3e25717850c26c9cd0d89d",
    Sha256 = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
    Blake3 = "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85",
} do
    local hash = Encoding:ComputeStringHash("abc", Enum.HashAlgorithm[name])
    same(name, string.gsub(hash, ".", function(letter) return string.format("%02x", string.byte(letter)) end), known)
end
local numbers = game:GetService("HttpService"):JSONEncode({ 1e-7, 1e21, 0.5, 1 / 0, -1 / 0 })
same("JSONEncode", numbers, '[1e-7,1e21,0.5,{"m":null,"t":"numeric","v":"inf"},{"m":null,"t":"numeric","v":"-inf"}]')
return if #wrong > 0 then table.concat(wrong, "; ") else "all as in Studio"
"#;
    assert_eq!(returned_by("unit-values", script), "all as in Studio");
}

#[test]
fn an_offline_test_meets_the_parts_of_a_model_file() {
    use rbx_dom_weak::{InstanceBuilder, types::CFrame, types::Matrix3, types::Vector3};
    let fx = empty_folder("unit-model");
    let part = |class: &str, name: &str, x: f32, z: f32| {
        InstanceBuilder::new(class)
            .with_name(name)
            .with_property("Size", Vector3::new(4.0, 4.0, 4.0))
            .with_property(
                "CFrame",
                CFrame::new(Vector3::new(x, 0.0, z), Matrix3::identity()),
            )
            .with_property("Anchored", true)
    };
    let row = (1..=9).map(|at| part("Part", &format!("P{at}"), at as f32 * 10.0, 0.0));
    let corner = part("CornerWedgePart", "Corner", 0.0, -40.0);
    let map = InstanceBuilder::new("Model")
        .with_name("Map")
        .with_children(row.chain([corner]));
    let dom = rbx_dom_weak::WeakDom::new(InstanceBuilder::new("DataModel").with_child(map));
    write_model_file(&fx.root.join("map.rbxm"), &dom);
    let script = r#"model("map.rbxm").Parent = workspace
local told = {}
local function under(x, z)
    local hit = workspace:Raycast(Vector3.new(x, 10, z), Vector3.yAxis * -50)
    table.insert(told, if hit then string.format("%s %.1f", hit.Instance.Name, hit.Distance) else "nothing")
end
for at = 1, 9 do
    under(at * 10, 0)
end
under(15, 0)
under(1.9, -41.9)
under(-1.9, -38.1)
return table.concat(told, ", ")
"#;
    write_files(
        &fx,
        &[
            ("renium.project.jsonc", r#"{"schemaVersion": 1}"#),
            ("src/ReplicatedStorage/Shop.luau", "return {}\n"),
            ("checks/It.luau", script),
        ],
    );
    let project = fx.path("renium.project.jsonc");
    let told = fx
        .text(&["test", "--offline", "checks/It.luau", "--project", &project])
        .ok();
    let row = (1..=9).map(|at| format!("P{at} 8.0")).collect::<Vec<_>>();
    assert_eq!(
        told["returned"],
        format!("{}, nothing, Corner 8.1, Corner 11.9", row.join(", "))
    );
}

/// A copy of a game's files, as a tool puts one somewhere: no project file.
#[test]
fn test_scripts_run_in_a_folder_of_files_and_tell_why_they_ended() {
    let fx = empty_folder("unit-tests-folder");
    write_files(
        &fx,
        &[
            (
                "src/ReplicatedStorage/Bank.luau",
                "return { coins = function() return 5 end }\n",
            ),
            (
                "src/ReplicatedStorage/Shop.luau",
                "local Bank = require(script.Parent.Bank)\nreturn { left = function() return Bank.coins() - 1 end }\n",
            ),
            (
                "checks/Faked.luau",
                "local Storage = game:GetService(\"ReplicatedStorage\")\nfake(Storage.Bank, { coins = function() return 90 end })\nreturn require(Storage.Shop).left()\n",
            ),
            (
                "checks/Real.luau",
                "return game.Players.ClassName, Shop.left()\n",
            ),
            (
                "checks/Members.client.luau",
                r#"local holder, bone = Instance.new("Part", workspace), Instance.new("Bone")
holder.Position = Vector3.new(0, 10, 0)
bone.CFrame, bone.Transform, bone.Parent = CFrame.new(1, 0, 0), CFrame.Angles(0, math.pi, 0), holder
local tip = Instance.new("Bone", bone)
tip.CFrame, tip.Transform = CFrame.new(1, 0, 0), CFrame.new(0, 2, 0)
assert(tip.TransformedWorldCFrame.Position:FuzzyEq(Vector3.new(0, 12, 0), 0.001))
assert(tip.WorldPosition:FuzzyEq(Vector3.new(2, 10, 0), 0.001))
local Stats = game:GetService("Stats")
assert(Stats.SceneTriangleCount + Stats.ShadowsDrawcallCount + Stats.FrameTime == 0)
assert(Stats.InstanceCount == #game:GetDescendants() + 1)
local Materials = game:GetService("MaterialService")
Materials:SetBaseMaterialOverride(Enum.Material.Grass, "Lawn")
assert(Materials:GetBaseMaterialOverride(Enum.Material.Grass) == "Lawn")
assert(game:GetService("ContentProvider"):GetAssetFetchStatus("rbxassetid://1") == Enum.AssetFetchStatus.None)
local map = Content.fromUri("rbxassetid://1")
local look = game:GetService("AssetService"):CreateSurfaceAppearanceAsync({ ColorMap = map })
assert(look.ColorMapContent == map)
local model = Instance.new("Model", workspace)
model:AddPersistentPlayer(me)
assert(model:GetPersistentPlayers()[1] == me)
me.Character = nil
assert(root() == nil and hum(me) == nil)
local function frames()
    local count, since = 0, time()
    while time() - since < 0.999 do
        assert(math.abs(game:GetService("RunService").PreRender:Wait() * 120 - 1) < 0.001)
        count += 1
    end
    return count
end
fps(120)
return frames()
"#,
            ),
            (
                "checks/Waits.luau",
                "local lamp = Instance.new(\"Part\")\nwhile not lamp:GetAttribute(\"On\") do\n\tgame:GetService(\"RunService\").Heartbeat:Wait()\nend\n",
            ),
            (
                "checks/Never.luau",
                "local lamp = Instance.new(\"Part\")\n\nlamp.Touched:Wait()\n",
            ),
            (
                "checks/Long.luau",
                r#"local function turn()
    while true do end
end
return function()
    it("is quick", function() print("quick") end)
    it("goes on", function()
        pcall(turn)
    end)
    it("comes after", print)
end
"#,
            ),
        ],
    );
    let _named = crate::app::context::name_root_for_thread(fx.root.clone());
    let run = |files: &[&str]| fx.text(&[&["test", "--offline"], files].concat());
    // What one test stands in for is there again in the next one.
    let values = run(&["checks/Faked.luau", "checks/Real.luau"]).ok();
    let returned = values["returned"].to_string();
    assert!(
        returned.contains("89") && returned.contains(r#"Players\", 4"#),
        "{values}"
    );
    let members = run(&["checks/Members.client.luau"]).ok();
    assert_eq!(members["returned"], "120", "{members}");
    let note = members["notes"].to_string();
    assert!(note.contains("Nothing is drawn offline"), "{members}");
    let failure = |file: &str| run(&[file]).value["failures"][0].to_string();
    for (file, told) in [
        (
            "checks/Waits.luau",
            "checks/Waits.luau:3 still waits after 1 h of the test's time, in which every frame came",
        ),
        (
            "checks/Never.luau",
            "checks/Never.luau:3 waits for something that never happens offline",
        ),
    ] {
        let failure = failure(file);
        assert!(failure.contains(told), "{failure}");
    }
    let long = run(&["checks/Long.luau"]).value;
    assert_eq!(
        [&long["passed"], &long["failed"]],
        [&json!(1), &json!(1)],
        "{long}"
    );
    assert_eq!(long["printed"], json!(["quick"]));
    let told = "checks/Long.luau > goes on: the tests ran for 6 s and were at checks/Long.luau:2, called from checks/Long.luau:7; no test after it ran";
    assert_eq!(long["failures"], json!([told]));
    assert!(!fx.root.join("renium.project.jsonc").exists());
    assert!(run(&["checks/None.luau"]).error.is_some());
}

#[test]
fn a_broken_test_leaves_the_others_running_and_measured_code_is_as_in_roblox() {
    let fx = empty_folder("unit-beside");
    let sum = "local Sum = {}\nfunction Sum.of(many)\n    local n = 0\n    for i = 1, many do\n        local a, b, c, d = i * 3, i + 5, i - 7, i * i\n        n += a + b + c + d\n    end\n    return n\nend\nreturn Sum\n";
    let hot = format!("--!native\n{sum}");
    write_files(
        &fx,
        &[
            ("renium.project.jsonc", r#"{"schemaVersion": 1}"#),
            ("src/ReplicatedStorage/Cold.luau", sum),
            ("src/ReplicatedStorage/Hot.luau", &hot),
            (
                "src/ReplicatedStorage/Broken.spec.luau",
                "return function()\n    local x = = 1\nend\n",
            ),
            (
                "src/ReplicatedStorage/Whole.spec.luau",
                r#"return function()
    it("reads an axis by its name", function()
        local function along(vector, axis)
            return vector[axis]
        end
        local sum = 0
        for _ = 1, 1000 do
            for _, axis in { "X", "Y", "Z" } do
                sum += along(Vector3.new(1, 2, 3), axis)
            end
        end
        expect(sum).to.equal(6000)
    end)
    it("hears its own messages", function()
        local MessagingService = game:GetService("MessagingService")
        local heard = {}
        local subscribed = MessagingService:SubscribeAsync("News", function(message)
            table.insert(heard, message.Data.text)
        end)
        MessagingService:PublishAsync("News", { text = "open" })
        MessagingService:PublishAsync("Other", { text = "closed" })
        task.wait(1)
        subscribed:Disconnect()
        MessagingService:PublishAsync("News", { text = "late" })
        task.wait(1)
        expect(table.concat(heard, " ")).to.equal("open")
    end)
end
"#,
            ),
            (
                "checks/Native.luau",
                "local S = game:GetService(\"ReplicatedStorage\")\nlocal hot, cold = require(S.Hot), require(S.Cold)\nlocal ms = took({ hot = function() return hot.of(20000) end, cold = function() return cold.of(20000) end })\nreturn ms.cold > ms.hot * 1.2\n",
            ),
        ],
    );
    let project = fx.path("renium.project.jsonc");
    let run = |words: &[&str]| {
        fx.text(&[&["test", "--offline"], words, &["--project", &project]].concat())
    };
    let all = run(&[]).value;
    assert_eq!([&all["passed"], &all["failed"]], [2, 1], "{all}");
    let broken = all["failures"][0].as_str().unwrap();
    assert!(broken.contains("Broken.spec.luau:2"), "{broken}");
    let native = run(&["checks/Native.luau"]).ok();
    // Luau makes no machine code on Windows for ARM.
    if !cfg!(all(windows, target_arch = "aarch64")) {
        assert_eq!(native["returned"], "true", "{native}");
    }
}

/// What the scripts of a test get from Renium's own side, as Studio has it.
#[test]
fn a_test_without_studio_meets_joints_groups_and_encodings_as_in_roblox() {
    let fx = empty_folder("unit-engine-side");
    let part = |name: &str, x: f64| {
        format!(
            r#"<Item class="Part" referent="{name}"><Properties><string name="Name">{name}</string><Vector3 name="size"><X>2</X><Y>2</Y><Z>2</Z></Vector3><CoordinateFrame name="CFrame"><X>{x}</X><Y>0</Y><Z>0</Z><R00>1</R00><R01>0</R01><R02>0</R02><R10>0</R10><R11>1</R11><R12>0</R12><R20>0</R20><R21>0</R21><R22>1</R22></CoordinateFrame></Properties></Item>"#
        )
    };
    let model = format!(
        r#"<roblox version="4"><Item class="Model" referent="Pair"><Properties><string name="Name">Pair</string></Properties>{}{}<Item class="Weld" referent="W"><Properties><string name="Name">W</string><Ref name="Part0">One</Ref><Ref name="Part1">Two</Ref></Properties></Item></Item></roblox>"#,
        part("One", 0.0),
        part("Two", 10.0)
    );
    let spec = r#"return function()
    it("names what it makes", function()
        expect(Instance.new("BoolValue").Name).to.equal("Value")
        expect(Instance.new("Folder").Name).to.equal("Folder")
    end)
    it("knows the joints of the place", function()
        local pair = model("Pair.rbxmx")
        pair.Parent = workspace
        expect(pair.One.AssemblyMass).to.equal(pair.One.Mass * 2)
        pair.One.CFrame = CFrame.new(0, 5, 0)
        expect(pair.Two.Position).to.equal(Vector3.new(10, 5, 0))
    end)
    it("casts past what does not collide and what is elsewhere", function()
        local PhysicsService = game:GetService("PhysicsService")
        PhysicsService:RegisterCollisionGroup("Ghost")
        PhysicsService:CollisionGroupSetCollidable("Default", "Ghost", false)
        local function wall(parent, group)
            local part = Instance.new("Part")
            part.Size = Vector3.new(4, 4, 1)
            part.CFrame = CFrame.new(0, 50, if group then -5 else -3)
            part.CollisionGroup = group or "Default"
            part.Anchored = true
            part.Parent = parent
            return part
        end
        local function hit(world)
            local found = world:Raycast(Vector3.new(0, 50, 0), Vector3.new(0, 0, -20))
            return found and found.Instance
        end
        wall(workspace, "Ghost")
        expect(hit(workspace)).to.equal(nil)
        local apart = Instance.new("WorldModel")
        apart.Parent = workspace
        local inside = wall(apart)
        expect(hit(workspace)).to.equal(nil)
        expect(hit(apart)).to.equal(inside)
        local own = wall(workspace)
        expect(hit(workspace)).to.equal(own)
    end)
    it("turns bytes into text and back", function()
        local Encoding = game:GetService("EncodingService")
        local function decoded(text)
            return buffer.tostring(Encoding:Base64Decode(buffer.fromstring(text)))
        end
        local text = Encoding:Base64Encode(buffer.fromstring("Renium"))
        expect(buffer.tostring(text)).to.equal("UmVuaXVt")
        expect(decoded("UmVuaXVt")).to.equal("Renium")
        expect(decoded("QR==")).to.equal("A")
        expect(pcall(decoded, "?")).to.equal(false)
        local long = string.rep("a", 5000)
        local small = Encoding:CompressBuffer(buffer.fromstring(long), Enum.CompressionAlgorithm.Zstd, 1)
        expect(buffer.len(small) < 100).to.equal(true)
        expect(buffer.tostring(Encoding:DecompressBuffer(small))).to.equal(long)
    end)
end
"#;
    write_files(
        &fx,
        &[
            ("renium.project.jsonc", r#"{"schemaVersion": 1}"#),
            ("src/ReplicatedStorage/Shop.luau", "return {}\n"),
            ("Pair.rbxmx", &model),
            ("checks/Engine.luau", spec),
        ],
    );
    let project = fx.path("renium.project.jsonc");
    let words = [
        "test",
        "--offline",
        "checks/Engine.luau",
        "--project",
        &project,
    ];
    // It notes the shapes it does not know, and these are none of them.
    let all = json!({ "files": 1, "ok": true, "passed": 4 });
    assert_eq!(fx.text(&words).value, all);
}

#[test]
fn a_build_tells_what_the_typescript_compiler_printed() {
    // The compiler is a program of this folder.
    #[cfg(unix)]
    let root = crate::tests::support::program_dir("typescript-errors");
    #[cfg(windows)]
    let root = temp_dir("typescript-errors");
    let fx = Fixture { root };
    let compiler = if cfg!(windows) {
        (
            "node_modules/.bin/rbxtsc.cmd",
            "@echo src/Shop.ts:3:7 - error TS1005: ';' expected.\r\n@exit /b 1\r\n",
        )
    } else {
        (
            "node_modules/.bin/rbxtsc",
            "#!/bin/sh\necho \"src/Shop.ts:3:7 - error TS1005: ';' expected.\"\nexit 1\n",
        )
    };
    write_files(
        &fx,
        &[
            ("renium.project.jsonc", r#"{"schemaVersion": 1}"#),
            ("package.json", r#"{"devDependencies":{"roblox-ts":"3"}}"#),
            compiler,
        ],
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let program = fx.path(compiler.0);
        std::fs::set_permissions(program, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let project = fx.path("renium.project.jsonc");
    let place = fx.path("Built.rbxl");
    let error = fx
        .text(&["build", "--project", &project, "-o", &place])
        .err();
    assert!(
        error.contains("src/Shop.ts:3:7 - error TS1005: ';' expected"),
        "{error}"
    );
    assert!(!fx.exists("Built.rbxl"));
    // Setting up a folder that has a project compiles nothing.
    let text = match cfg!(windows) {
        true => "@echo done> compiled.txt\r\n",
        false => "#!/bin/sh\necho done > compiled.txt\n",
    };
    write_files(&fx, &[(compiler.0, text)]);
    fx.json(&["init", &fx.path("")]).ok();
    assert!(!fx.exists("compiled.txt"));
    fx.text(&["build", "--project", &project, "-o", &place])
        .err();
    assert!(fx.exists("compiled.txt"));
}

#[test]
fn offline_tests_run_with_the_scripts_tried() {
    let root = temp_dir("offline-with");
    let fx = Fixture { root };
    write_files(
        &fx,
        &[
            (
                "renium.project.jsonc",
                "{ \"schemaVersion\": 1, \"tree\": {} }",
            ),
            ("src/ReplicatedStorage/Price.luau", "return 5\n"),
            ("src/ReplicatedStorage/Kit/Part.luau", "return 1\n"),
            (
                "src/ReplicatedStorage/Price.spec.luau",
                "it(\"costs\", function() expect(require(script.Parent.Price)).to.equal(5) end)\n",
            ),
            (
                "src/ReplicatedStorage/Gone.spec.luau",
                "it(\"is there\", function() error(\"it ran\") end)\n",
            ),
            (
                "try/src/ReplicatedStorage/Price.luau",
                "return require(script.Parent.Kit).base + 1\n",
            ),
            (
                "try/src/ReplicatedStorage/Kit/init.luau",
                "return { base = require(\"./Kit/Part\") + require(script.Wide.Deep) }\n",
            ),
            ("try/src/ReplicatedStorage/Kit/Wide/Deep.luau", "return 3\n"),
            (
                "try/src/ReplicatedStorage/Kit/Kit.spec.luau",
                "it(\"holds\", function() expect(#script.Parent:GetChildren()).to.equal(3) end)\n",
            ),
            ("bad.luau", "local lamp = {}\nreturn lamp.on()\n"),
        ],
    );
    let project = fx.path("renium.project.jsonc");
    let folder = fx.path("try");
    let run = |words: &[&str]| {
        fx.text(&[&["test", "--offline"], words, &["--project", &project]].concat())
    };
    let gone = ["--with", "Gone.spec="];
    let all = run(&["--with", &folder, gone[0], gone[1]]).ok();
    assert_eq!([&all["passed"], &all["files"]], [2, 2], "{all}");
    let said = all["trial"].as_str().unwrap();
    for part in ["Price.luau", "new: ", "Kit/init.luau", "taken out: "] {
        assert!(said.contains(part), "{part}: {said}");
    }
    // The project's own run is as it was.
    let own = run(&[]);
    assert_eq!(own.value["passed"], 1, "{}", own.value);
    assert!(own.value["failures"].to_string().contains("it ran"));
    // One script, by its path in the project or in the folder tried.
    for script in [
        "src/ReplicatedStorage/Kit/Kit.spec.luau".to_string(),
        fx.path("try/src/ReplicatedStorage/Kit/Kit.spec.luau"),
    ] {
        let one = run(&[&script, "--with", &folder]).ok();
        assert_eq!([&one["passed"], &one["files"]], [1, 1], "{script}: {one}");
    }
    let bad = format!("Price={}", fx.path("bad.luau"));
    let spec = "src/ReplicatedStorage/Price.spec.luau";
    let told = run(&[spec, "--with", &bad]).value["failures"].to_string();
    assert!(
        told.contains("Price.luau:2: ") && told.contains("`lamp.on` is nil"),
        "{told}"
    );
    for (words, why) in [
        (&["--with", "Nobody="][..], "no script Nobody"),
        (&["--with", "missing"], "no such folder or file"),
        (
            &[
                "src/ReplicatedStorage/Gone.spec.luau",
                "--with",
                "Gone.spec=",
            ],
            "is not there with these --with",
        ),
    ] {
        let error = run(words).error.unwrap();
        assert!(error.contains(why), "{words:?}: {error}");
    }
}

/// The commits of two branches that change a script below a mapped folder,
/// more than one list holds.
fn the_history_of_a_mapped_script(fx: &Fixture, project: &str) {
    let git = |args: &[&str]| assert!(super::files::git(&fx.root, args), "{args:?}");
    let commit = |file: &str, count: i32| {
        write_files(fx, &[(file, &format!("return {count}\n"))]);
        git(&["add", "-A"]);
        git(&["commit", "-qm", &format!("{file} {count}")]);
    };
    git(&["init", "-q"]);
    commit("src/shared/Other.luau", 0);
    git(&["checkout", "-q", "-b", "side"]);
    for count in 0..12 {
        commit("src/shared/Links/Side.luau", count);
    }
    git(&["checkout", "-q", "-"]);
    for count in 1..12 {
        commit("src/shared/Config.luau", count);
    }
    git(&["merge", "-q", "--no-edit", "side"]);
    let mut asked = vec!["cmp", "HEAD", "ReplicatedStorage.TS", "--log"]
        .into_iter()
        .map(str::to_string)
        .collect::<Vec<_>>();
    let mut subjects = std::collections::BTreeSet::new();
    let mut lists = 0;
    while !asked.is_empty() {
        asked.extend(["--project".into(), project.into()]);
        let words = asked.iter().map(String::as_str).collect::<Vec<_>>();
        let listed = fx.text(&words).ok();
        let commits = listed["commits"].as_array().unwrap();
        subjects.extend(commits.iter().map(|commit| commit["subject"].to_string()));
        let older = listed["olderCommits"].as_str().unwrap_or_default();
        asked = (older.split(' ').skip(1).map(str::to_string)).collect();
        lists += 1;
    }
    // A slow machine ends a list after `LOG_TIME`, before it is full.
    assert!(lists > 1 && subjects.len() == 23, "{lists}: {subjects:?}");
    std::fs::remove_dir_all(fx.root.join(".git")).unwrap();
}

#[test]
fn a_mapped_folder_git_does_not_hold_is_empty_in_a_revision() {
    let fx = empty_folder("revision-packages");
    let commit = |text: &str| {
        write_files(&fx, &[("src/Main.server.luau", text)]);
        for args in [&["add", "-A"][..], &["commit", "-qm", "all"]] {
            assert!(super::files::git(&fx.root, args));
        }
    };
    write_files(
        &fx,
        &[
            (
                "default.project.json",
                r#"{"name": "game", "tree": {
                    "$className": "DataModel",
                    "ServerScriptService": {"Server": {"$path": "src"}},
                    "ReplicatedStorage": {"Packages": {"$path": "Packages"}}
                }}"#,
            ),
            (".gitignore", "Packages\n"),
            ("Packages/Signal.luau", "return {}\n"),
        ],
    );
    assert!(super::files::git(&fx.root, &["init", "-q"]));
    commit("print(1)\n");
    commit("print(2)\n");
    let project = fx.path("default.project.json");
    let compared = |range| fx.text(&["cmp", range, "--full", "--project", &project]);
    let two = compared("HEAD~1..HEAD").ok();
    assert_eq!([&two["changed"], &two["added"]], [1, 0], "{two}");
    assert_eq!(two["notInGit"], json!(["Packages"]));
    let project = compared("HEAD").ok();
    assert_eq!(
        [&project["changed"], &project["added"]],
        [0, 1],
        "{project}"
    );
}

#[test]
fn a_mapped_folder_is_edited_as_what_it_holds_is_named_in_the_place() {
    let fx = empty_folder("folders-mapped");
    write_files(
        &fx,
        &[
            (
                "renium.project.jsonc",
                r#"{"tree": {
                    "ServerScriptService": {"TS": {"$path": "src/server"}},
                    "ReplicatedStorage": {"TS": {"$path": "src/shared"}}
                }}"#,
            ),
            ("src/server/Main.server.luau", "print(1)\n"),
            ("src/shared/Config.luau", "return {}\n"),
            (
                "src/shared/Links/init.meta.json",
                r#"{"className": "Folder"}"#,
            ),
            (
                "src/shared/Links/Main.model.json",
                r#"{"ClassName": "ObjectValue", "Properties": {"Value": "ServerScriptService.TS.Main"}}"#,
            ),
        ],
    );
    let (root, project) = (fx.path(""), fx.path("renium.project.jsonc"));
    the_history_of_a_mapped_script(&fx, &project);
    let run = |words: &[&str]| {
        let place = match words[0] {
            "ba" | "bs" | "bg" | "br" | "bem" => ["--project", &project],
            _ => ["--project-root", &root],
        };
        fx.text(&[words, &place].concat())
    };
    let path = |name: &str| built_instance(&fx, name, "Name")["path"].clone();
    let target = |holder: &str| {
        built_instance(&fx, "Name", "Name");
        place_reference_target(Path::new(&fx.path("built.rbxl")), holder, "Value")
    };

    run(&[
        "ba",
        "ServerScriptService.TS",
        "-n",
        "Name",
        "-c",
        "ObjectValue",
    ])
    .ok();
    let model = fx.path("lamp.rbxm");
    let lamp = "ServerScriptService.TS.Lamp";
    run(&["ba", "ServerScriptService.TS", "-n", "Lamp", "-c", "Folder"]).ok();
    run(&["bem", lamp, "-o", &model]).ok();
    run(&["br", lamp]).ok();
    run(&["mip", "--model", &model, "ReplicatedStorage.TS"]).ok();
    assert_eq!(path("Lamp"), json!(["ReplicatedStorage", "TS", "Lamp"]));

    let link = "Value=ReplicatedStorage.TS.Config";
    run(&["bs", "ServerScriptService.TS.Name", "-p", link]).ok();
    run(&["bs", "ReplicatedStorage.TS.Config", "-p", "@Level=3"]).ok();
    run(&["cp", "ReplicatedStorage.TS.Config", "-n", "Spare"]).ok();
    run(&["rn", "ReplicatedStorage.TS.Config", "Settings"]).ok();
    assert_eq!(path("Spare"), json!(["ReplicatedStorage", "TS", "Spare"]));
    assert_eq!(
        target("ServerScriptService.TS.Name").as_deref(),
        Some("ReplicatedStorage.TS.Settings")
    );
    run(&[
        "mv",
        "ReplicatedStorage.TS.Settings",
        "-I",
        "ServerScriptService.TS",
    ])
    .ok();
    run(&[
        "mv",
        "ReplicatedStorage.TS.Spare",
        "-I",
        "ReplicatedStorage",
    ])
    .ok();
    assert_eq!(path("Spare"), json!(["ReplicatedStorage", "Spare"]));
    run(&["mv", "ReplicatedStorage.Spare", "-I", "ServerStorage"]).ok();
    assert_eq!(path("Spare"), json!(["ServerStorage", "Spare"]));
    assert_eq!(
        target("ServerScriptService.TS.Name").as_deref(),
        Some("ServerScriptService.TS.Settings")
    );
    assert!(fx.root.join("src/server/Settings.luau").is_file());
    assert_eq!(
        run(&["bg", "ServerScriptService.TS.Settings", "Level"]).ok(),
        json!(3)
    );
    // Renium 0.7.6 wrote a reference within a mapped folder this way.
    let store = fx.root.join("instances/ServerScriptService/TS.renium");
    let mut document = SettingsBytecode::read_file(&store).unwrap();
    let row = |name| (document.instances.iter()).position(|row| row.name == name);
    let (holder, settings) = (row("Name").unwrap(), row("Settings").unwrap());
    let value = json!({
        "_type": "Ref",
        "settingsId": document.instances[settings].settings_id,
        "instanceId": "9",
        "pathSegments": ["ServerScriptService", "TS", "Settings"],
        "pathOrdinals": [1, 1, 1],
    });
    (document.instances[holder].properties).insert("Value".into(), value);
    document.write_file(&store).unwrap();
    let ops = json!([
        {"op": "add", "service": "ServerScriptService", "parent": "TS", "name": "Box", "class": "Folder", "ref": "box"},
        {"op": "move", "service": "ServerScriptService", "path": "TS.Settings", "parent": "#box"},
    ]);
    run(&["ba", "--batch", &ops.to_string()]).ok();
    assert_eq!(
        target("ServerScriptService.TS.Name").as_deref(),
        Some("ServerScriptService.TS.Box.Settings")
    );
    assert_eq!(
        run(&["rn", "ServerScriptService.TS", "Server"]).err(),
        "ServerScriptService.TS is defined in renium.project.jsonc, not in the ServerScriptService store; change it there"
    );

    assert_eq!(
        target("ReplicatedStorage.TS.Links.Main").as_deref(),
        Some("ServerScriptService.TS.Main")
    );
    run(&["rn", "ServerScriptService.TS.Main", "Start"]).ok();
    let place = fx.path("built.rbxl");
    let gone = fx
        .text(&["build", "--project", &project, "-o", &place])
        .err();
    assert!(
        gone.contains("No instance is at ServerScriptService.TS.Main"),
        "{gone}"
    );
}

/// The place project `rojo init` writes.
const ROJO_PLACE_PROJECT: &str = r#"{
  "name": "stock",
  "tree": {
    "$className": "DataModel",
    "ReplicatedStorage": {
      "Shared": { "$path": "src/shared" }
    },
    "ServerScriptService": {
      "Server": { "$path": "src/server" }
    },
    "StarterPlayer": {
      "StarterPlayerScripts": {
        "Client": { "$path": "src/client" }
      }
    },
    "Workspace": {
      "$properties": { "FilteringEnabled": true },
      "Baseplate": {
        "$className": "Part",
        "$properties": {
          "Anchored": true,
          "Color": [0.38823, 0.37254, 0.38823],
          "Locked": true,
          "Position": [0, -10, 0],
          "Size": [512, 20, 512]
        }
      }
    },
    "Lighting": {
      "$properties": {
        "Ambient": [0, 0, 0],
        "Brightness": 2,
        "GlobalShadows": true,
        "Outlines": false,
        "Technology": "Voxel"
      }
    },
    "SoundService": {
      "$properties": { "RespectFilteringEnabled": true }
    }
  }
}
"#;

#[test]
fn import_rojo_and_init_convert_the_stock_rojo_place_project() {
    let fx = empty_folder("rojo-stock");
    write_files(
        &fx,
        &[
            ("default.project.json", ROJO_PLACE_PROJECT),
            ("src/server/init.server.luau", "print('server')\n"),
            ("src/client/init.client.luau", "print('client')\n"),
            ("src/shared/Hello.luau", "return {}\n"),
        ],
    );
    let preview = fx.text(&["ir", &fx.path(""), "--preview"]);
    assert_eq!(preview.error, None);
    let converted: Value = serde_json::from_str(&preview.stdout).unwrap();
    assert_eq!(
        converted["tree"]["Lighting"]["$properties"],
        json!({
            "Ambient": {"_type": "Color3", "r": 0.0, "g": 0.0, "b": 0.0},
            "Brightness": 2.0,
            "GlobalShadows": true,
            "Outlines": false,
            "Technology": {"_type": "EnumItem", "enumType": "Enum.Technology", "name": "Voxel", "value": 1},
        })
    );
    assert_eq!(converted["tree"]["Lighting"].get("$className"), None);
    let scripts = &converted["tree"]["StarterPlayer"]["StarterPlayerScripts"];
    assert_eq!(scripts["$className"], "StarterPlayerScripts", "{scripts}");
    let created = fx.text(&["init", &fx.path("")]);
    assert_eq!(created.error, None);
    let files = "created AGENTS.md, RENIUM.md, CLAUDE.md, renium.project.jsonc, .renium/.gitignore, RENIUM/\nGoes by default.project.json, which Rojo reads too: change the tree there";
    // The project file names no class for the folder that players' scripts run from.
    let scripts = built_instance(&fx, "StarterPlayerScripts", "Name");
    assert_eq!(scripts["className"], "StarterPlayerScripts");
    assert!(created.stdout.contains(files), "{}", created.stdout);
    assert_eq!(
        built_instance(&fx, "Baseplate", "Anchored,CFrame,Size")["props"],
        json!({
            "Anchored": true,
            "CFrame": {"_type": "CFrame", "components": [0.0, -10.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]},
            "Size": {"_type": "Vector3", "x": 512.0, "y": 20.0, "z": 512.0},
        })
    );
    assert_eq!(
        built_instance(&fx, "Lighting", "Ambient,Technology")["props"],
        json!({
            "Ambient": {"_type": "Color3", "r": 0.0, "g": 0.0, "b": 0.0},
            "Technology": "Enum.Technology.Voxel",
        })
    );
    let server = built_instance(&fx, "Server", "Source");
    assert_eq!(server["className"], json!("Script"));
    assert_eq!(server["props"], json!({"Source": "print('server')\n"}));

    let _here = crate::app::context::select_automation_for_thread(None, fx.root.clone(), None);
    // What lies in a mapped folder is edited in that folder's store by its
    // path in the place, which the answers give too.
    let kit = "ServerScriptService.Server.Kit";
    let ops = r#"[
        {"op": "add", "parent": "ServerScriptService.Server.Kit", "name": "Lamp", "class": "Part"},
        {"op": "set", "service": "ServerScriptService", "path": "Server.Kit", "props": {"Archivable": false}},
        {"op": "clone", "path": "ServerScriptService.Server.Kit.Bulb", "name": "Spare", "parent": "ServerScriptService.Server.Kit.Lamp"}
    ]"#;
    let (bulb, torch) = (format!("{kit}.Bulb"), format!("{kit}.Torch"));
    let root = fx.path("");
    let server_folder = "ServerScriptService.Server";
    for command in [
        &["ba", server_folder, "-n", "Kit", "-c", "Folder"][..],
        &[
            "ba",
            "ServerScriptService",
            "Server.Kit",
            "-n",
            "Bulb",
            "-c",
            "Part",
        ],
        &["ba", "--batch", ops],
        &["bs", &bulb, "-p", "Anchored=true"],
        &["rn", &bulb, "Torch", "-r", &root],
        &["br", &torch],
    ] {
        let answer = fx.text(command).ok();
        let store = "<root>/instances/ServerScriptService/Server.renium";
        assert_eq!(answer["changedPaths"], json!([store]), "{command:?}");
        if command[0] == "rn" {
            assert_eq!(
                answer["pathSegments"],
                json!(["ServerScriptService", "Server", "Kit", "Torch"])
            );
        }
    }
    assert!(!fx.exists("instances/ServerScriptService.renium"));
    assert_eq!(
        built_instance(&fx, "Spare", "Anchored")["path"],
        json!(["ServerScriptService", "Server", "Kit", "Lamp", "Spare"])
    );
    assert_eq!(built_instance(&fx, "Server", "Source"), server);
    // The folder's own script comes and goes without its store.
    fx.text(&[
        "ba",
        "ReplicatedStorage.Shared",
        "-n",
        "Kit",
        "-c",
        "Folder",
    ])
    .ok();
    fs::rename(
        fx.root.join("src/server/init.server.luau"),
        fx.root.join("src/shared/init.luau"),
    )
    .unwrap();
    for (name, class) in [("Server", "Folder"), ("Shared", "ModuleScript")] {
        assert_eq!(built_instance(&fx, name, "Source")["className"], class);
    }
}

#[test]
fn an_init_that_is_refused_leaves_the_folder_as_it_was() {
    fn held(folder: &Path, below: &str, all: &mut Vec<String>) {
        for entry in fs::read_dir(folder).unwrap() {
            let entry = entry.unwrap();
            let name = format!("{below}{}", entry.file_name().to_string_lossy());
            match entry.file_type().unwrap().is_dir() {
                true => held(&entry.path(), &format!("{name}/"), all),
                false => all.push(name),
            }
        }
    }
    for (taken, more, told) in [
        ("src", "git", "requires a directory at"),
        ("RENIUM.md/own.txt", "git", "requires a file at"),
        (".git", "git", "git"),
    ] {
        let fx = empty_folder("init-refused");
        write_files(&fx, &[(taken, "mine"), ("notes.txt", "mine")]);
        let path = fx.path("");
        let refused = fx.json(&["init", &path, "--guides", "always", "--with", more]);
        let refused = refused.err();
        assert!(refused.contains(told), "{taken}: {refused}");
        let mut left = Vec::new();
        held(&fx.root, "", &mut left);
        left.sort();
        let mut wanted = [taken, "notes.txt"];
        wanted.sort_unstable();
        assert_eq!(left, wanted, "{refused}");
    }
}

#[test]
fn a_new_baseplate_tells_of_the_folder_with_its_stores() {
    let fx = empty_folder("init-baseplate");
    let told = fx.json(&["init", &fx.path(""), "--with", "baseplate"]).ok();
    let created = told["create"].as_array().unwrap();
    assert!(created.contains(&json!("instances/")), "{told}");
    assert!(fx.root.join("instances/Workspace.renium").is_file());
}

#[test]
fn a_second_init_tells_what_it_renewed() {
    let fx = empty_folder("init-again");
    let path = fx.path("");
    let init = || {
        let told = fx.json(&["init", &path, "--guides", "always"]).ok();
        ["create", "update", "keep"].map(|key| told[key].to_string())
    };
    let [created, updated, _] = init();
    assert!(created.contains("RENIUM.md"), "{created}");
    assert_eq!(updated, "[]");
    let [created, updated, kept] = init();
    assert!(!created.contains("RENIUM.md"), "{created}");
    assert_eq!(updated, "[]", "nothing changed");
    assert!(kept.contains("RENIUM.md"), "{kept}");
    fs::write(fx.path("RENIUM.md"), "old").unwrap();
    let [_, updated, _] = init();
    assert_eq!(updated, r#"["RENIUM.md"]"#);
    assert_ne!(fs::read_to_string(fx.path("RENIUM.md")).unwrap(), "old");

    // One that fails later puts the file of before back.
    fs::write(fx.path("RENIUM.md"), "old").unwrap();
    fs::write(fx.path(".git"), "mine").unwrap();
    let refused = fx.json(&["init", &path, "--guides", "always", "--with", "git"]);
    refused.err();
    assert_eq!(fs::read_to_string(fx.path("RENIUM.md")).unwrap(), "old");
}

#[test]
fn init_maps_the_scripts_a_folder_holds() {
    let rows: [(&[&str], Value); 4] = [
        (
            &[
                "src/client/Main.client.luau",
                "src/server/Main.server.luau",
                "src/Shop/Prices.luau",
                "tests/Spec.luau",
            ],
            json!({
                "src/Shop": "ReplicatedStorage.Shop",
                "src/client": "StarterPlayer.StarterPlayerScripts.Client",
                "src/server": "ServerScriptService.Server",
            }),
        ),
        (
            &[
                "StarterPlayer/StarterPlayerScripts/Main.client.lua",
                "ServerScriptService/Main.server.lua",
                "tests/Spec.luau",
            ],
            json!({"ServerScriptService": "ServerScriptService", "StarterPlayer": "StarterPlayer"}),
        ),
        (
            &["Main.client.lua", "Main.server.lua", "Config.lua"],
            json!({
                "Config.lua": "ReplicatedStorage.Config",
                "Main.client.lua": "StarterPlayer.StarterPlayerScripts.Main",
                "Main.server.lua": "ServerScriptService.Main",
            }),
        ),
        (&["tools/Pack.luau"], Value::Null),
    ];
    for (at, (files, mapped)) in rows.into_iter().enumerate() {
        let fx = empty_folder(&format!("init-maps-{at}"));
        let files = files.iter().map(|file| (*file, "return {}\n"));
        write_files(&fx, &files.collect::<Vec<_>>());
        let created = fx.json(&["init", &fx.path("")]).ok();
        assert_eq!(created["mapped"], mapped, "{created}");
        // Of a project with nothing to build it says how to start one.
        assert_eq!(created["warning"].is_null(), !mapped.is_null(), "{created}");
        if mapped["src/client"].is_null() && mapped["StarterPlayer"].is_null() {
            continue;
        }
        let container = built_instance(&fx, "StarterPlayerScripts", "Name");
        assert_eq!(container["className"], json!("StarterPlayerScripts"));
    }
    let game = empty_folder("init-game");
    write_files(&game, &[("game/ServerStorage/A.luau", "return {}\n")]);
    game.json(&["init", &game.path("")]).ok();
    let project = fs::read_to_string(game.path("renium.project.jsonc")).unwrap();
    assert!(project.contains(r#""sourceRoot": "game""#), "{project}");
    let models = empty_folder("init-models");
    write_files(&models, &[("Map.rbxl", ""), ("Gate.rbxm", "")]);
    let created = models.json(&["init", &models.path("")]).ok();
    let next = "`rbx pi Map.rbxl` makes project files of the place\n`rbx bim Workspace --model Gate.rbxm` puts the model into the project";
    assert_eq!(created["warning"], json!(next));
    let tree = models.text(&["tr", "-r", &models.path("")]).err();
    assert_eq!(tree.trim_end(), next);
}

#[test]
fn a_game_of_files_alone_builds_as_it_was_written() {
    let fx = empty_folder("files-alone");
    write_files(
        &fx,
        &[
            (
                "src/Lighting/init.meta.json",
                r#"{"properties": {"ClockTime": 18, "Technology": "Future"}}"#,
            ),
            (
                "src/StarterGui/Menu/init.meta.json",
                r#"{"className": "ScreenGui", "properties": {"ResetOnSpawn": false, "IgnoreGuiInset": true}}"#,
            ),
            (
                "src/StarterGui/Menu/Play/init.meta.json",
                r##"{"className": "TextButton", "properties": {"Font": "GothamBold", "BackgroundColor3": "#00aa55"}}"##,
            ),
            (
                "src/Workspace/Gate.model.json",
                r#"{"className": "Model", "properties": {"PrimaryPart": "Door"}, "children": [
                    {"name": "Door", "className": "Part", "properties": {"Position": [0, 5, 0], "Material": "Neon"}}
                ]}"#,
            ),
            (
                "src/TextChatService/ChatWindowConfiguration/Notes.luau",
                "return {}\n",
            ),
        ],
    );
    let root = fx.path("");
    fx.text(&["init", &root]).ok();
    let edit = |command: &str, target: &str, words: &[&str]| {
        let (service, below) = target.split_once('.').unwrap_or((target, ""));
        let store = fx.path(&format!("instances/{service}.renium"));
        let below = [below].into_iter().filter(|below| !below.is_empty());
        let place = [command, "-f", &store].into_iter().chain(below);
        fx.text(&place.chain(words.iter().copied()).collect::<Vec<_>>())
    };
    let built = |name: &str, props: &str| built_instance(&fx, name, props)["props"].clone();
    assert_eq!(
        built("Lighting", "TimeOfDay,Technology"),
        json!({"Technology": "Enum.Technology.Future", "TimeOfDay": "18:00:00"})
    );
    assert_eq!(
        built("Menu", "ResetOnSpawn"),
        json!({"ResetOnSpawn": false})
    );
    assert_eq!(
        built("Play", "FontFace")["FontFace"]["weight"],
        json!("Bold")
    );
    assert_eq!(
        built("Door", "Material"),
        json!({"Material": "Enum.Material.Neon"})
    );
    let gate = place_reference_target(
        Path::new(&fx.path("built.rbxl")),
        "Workspace.Gate",
        "PrimaryPart",
    );
    assert_eq!(gate.as_deref(), Some("Workspace.Gate.Door"));
    let window = built_instance(&fx, "ChatWindowConfiguration", "Name");
    assert_eq!(window["className"], json!("ChatWindowConfiguration"));

    for (target, name, props, value) in [
        (
            "SoundService",
            "SoundService",
            "RespectFilteringEnabled",
            json!(true),
        ),
        ("Lighting", "Lighting", "FogEnd", json!(500.0)),
        ("Workspace.Terrain", "Terrain", "WaterWaveSize", json!(0.0)),
        (
            "TextChatService.BubbleChatConfiguration",
            "BubbleChatConfiguration",
            "MaxDistance",
            json!(60.0),
        ),
    ] {
        edit("bs", target, &["-p", &format!("{props}={value}")]).ok();
        assert_eq!(built(name, props), json!({ props: value }));
    }
    for (command, target, words, refusal) in [
        (
            "bs",
            "Lighting",
            &["-p", "ClockTime=9"][..],
            "Lighting has its ClockTime from src/Lighting/init.meta.json, which wins over the store; change it there",
        ),
        (
            "bs",
            "Workspace.Gate.Door",
            &["-p", "Material=Wood"],
            "Gate.Door is defined in src/Workspace/Gate.model.json, not in the Workspace store; change it there",
        ),
        (
            "ba",
            "StarterPlayer",
            &["-n", "StarterPlayerScripts", "-c", "Folder"],
            "Every place has StarterPlayer.StarterPlayerScripts already: `rbx ba StarterPlayer.StarterPlayerScripts -n NAME -c CLASS` puts an instance into it",
        ),
    ] {
        assert_eq!(edit(command, target, words).err(), refusal);
    }

    let moved = |words: &[&str]| fx.text(&[words, &["--project-root", &root]].concat());
    edit("ba", "StarterGui", &["-n", "Hud", "-c", "ScreenGui"]).ok();
    let inset = built("Hud", "ScreenInsets");
    assert_eq!(
        inset["ScreenInsets"],
        json!("Enum.ScreenInsets.CoreUISafeInsets")
    );
    moved(&["cp", "StarterGui.Hud", "-I", "ServerStorage", "-n", "Spare"]).ok();
    moved(&[
        "mv",
        "StarterGui.Hud",
        "-I",
        "StarterPlayer.StarterPlayerScripts",
    ])
    .ok();
    for (name, path) in [
        ("Spare", &["ServerStorage", "Spare"][..]),
        ("Hud", &["StarterPlayer", "StarterPlayerScripts", "Hud"]),
    ] {
        assert_eq!(built_instance(&fx, name, "Name")["path"], json!(path));
    }
    assert_eq!(
        moved(&["rn", "Workspace.Gate.Door", "Leaf"]).err(),
        "Workspace.Gate.Door is defined in src/Workspace/Gate.model.json, not in the Workspace store; change it there"
    );

    let mapped = empty_folder("services-mapped");
    write_files(
        &mapped,
        &[
            (
                "renium.project.jsonc",
                r#"{"tree": {"ServerScriptService": {"$path": "src/server"}, "ReplicatedStorage": {"$path": "src/shared"}}}"#,
            ),
            ("src/server/Main.server.luau", "print(1)\n"),
            ("src/shared/Config.luau", "return {}\n"),
            ("src/shared/Remotes/Names.luau", "return {}\n"),
        ],
    );
    let root = mapped.path("");
    let run = |words: &[&str]| mapped.text(&[words, &["--project-root", &root]].concat());
    run(&[
        "mv",
        "ServerScriptService.Main",
        "-I",
        "ReplicatedStorage.Remotes",
    ])
    .ok();
    run(&[
        "mv",
        "ReplicatedStorage.Config",
        "-I",
        "ReplicatedStorage.Remotes",
    ])
    .ok();
    for name in ["Main", "Config"] {
        let path = built_instance(&mapped, name, "Name")["path"].clone();
        assert_eq!(path, json!(["ReplicatedStorage", "Remotes", name]));
    }
}

const SHARED_WITH_ROJO: &str = r##"{
  "name": "both",
  "servePlaceIds": [12],
  "tree": {
    "$className": "DataModel",
    "Lighting": {
      "$properties": {
        "Ambient": [0, 0.5, 1],
        "Brightness": 2, // as in the menu
        "Technology": "Voxel",
        "ClockTime": 14
      }
    },
    "Workspace": {
      "$properties": { "FilteringEnabled": true },
      "Baseplate": {
        "$className": "Part",
        "$properties": {
          "Anchored": true,
          "Color": { "Color3": [0.25, 0.5, 0.75] },
          "Position": [0, -10, 0],
          "Size": [512, 20, 512]
        }
      },
      "Door": { "$path": "src/Door.model.json" },
      "node_modules": { "$path": "src/node_modules.project.json" }
    },
    "ServerScriptService": { "Server": { "$path": "src/server" } }
  }
}
"##;

/// As pnpm lays packages out: what is behind a link is the project's, and
/// what removes the package takes the link alone.
#[test]
fn a_linked_package_is_read_and_removed_as_a_link() {
    let fx = empty_folder("linked-package");
    let project = r#"{"name": "g", "tree": {"$className": "DataModel",
  "ReplicatedStorage": {"rbxts": {"$path": "node_modules/@rbxts"}}}}"#;
    write_files(
        &fx,
        &[
            ("default.project.json", project),
            ("node_modules/.pnpm/kit@1/kit/init.luau", "return 'kit'\n"),
            ("node_modules/.pnpm/kit@1/kit/README.md", "kit"),
            ("node_modules/@rbxts/Own.luau", "return 'own'\n"),
        ],
    );
    let link = fx.root.join("node_modules/@rbxts/kit");
    let real = fx.root.join("node_modules/.pnpm/kit@1/kit");
    crate::automation::reconcile::create_symlink(&real, &link, true).unwrap();
    let root = fx.path("");
    fx.json(&["init", &root]).ok();
    let kit = || built_instance(&fx, "kit", "Source")["path"].clone();
    let there = json!(["ReplicatedStorage", "rbxts", "kit"]);
    assert_eq!(kit(), there);
    let undo = |id: &str| {
        let undone = fx
            .json(&["rev", "--project-root", &root, "--sync", id])
            .ok();
        undone["undo"]
            .as_str()
            .unwrap()
            .rsplit(' ')
            .next()
            .unwrap()
            .to_string()
    };
    fx.json(&["rm", "ReplicatedStorage.rbxts.kit", "-r", &root])
        .ok();
    assert!(!link.is_symlink());
    let real = real.join("init.luau");
    assert_eq!(fs::read_to_string(&real).unwrap(), "return 'kit'\n");
    let redo = undo("latest");
    assert!(link.is_symlink());
    assert_eq!(kit(), there);
    undo(&redo);
    assert!(!link.is_symlink() && real.is_file());
}

/// A library whose own project maps a folder with an init script: another edit
/// leaves the script there, and a file that comes changes nothing else.
#[test]
fn an_init_script_of_a_library_stays_in_its_folder() {
    for started in [false, true] {
        library_edits(started);
    }
}

/// Edits beside a library, in a project that `rbx init` `started` or not.
fn library_edits(started: bool) {
    let fx = empty_folder("library-init");
    let project = r#"{"name": "g", "tree": {"$className": "DataModel",
  "ReplicatedStorage": {"libs": {"$path": "libs"}}}}"#;
    write_files(
        &fx,
        &[
            ("default.project.json", project),
            (
                "libs/kit/default.project.json",
                r#"{"name": "kit", "tree": {"$path": "out"}}"#,
            ),
            ("libs/kit/out/init.luau", "return 'kit'\n"),
            (
                "libs/kit/out/init.meta.json",
                r#"{"attributes": {"Kept": true}}"#,
            ),
        ],
    );
    let root = fx.path("");
    if started {
        fx.json(&["init", &root]).ok();
    }
    let new = ["cr", "ReplicatedStorage.libs", "-n", "New", "-c", "Folder"];
    let gone = ["rm", "ReplicatedStorage.libs.New"];
    for edit in [&new[..], &gone, &new] {
        fx.json(&[edit, &["-r", &root]].concat()).ok();
        assert!(fx.root.join("libs/kit/out/init.luau").is_file());
        assert!(fx.root.join("libs/kit/out/init.meta.json").is_file());
    }
    if !started {
        return;
    }
    let class = |name: &str| built_instance(&fx, name, "Source")["className"].clone();
    assert_eq!(class("kit"), "ModuleScript");
    write_files(&fx, &[("libs/kit/out/More.luau", "return 1\n")]);
    assert_eq!(class("More"), "ModuleScript");
    assert_eq!(class("kit"), "ModuleScript");
}

/// What a mapped folder holds comes back from a place as Rojo built it, and a
/// library in it with a project of its own gets no file of Renium's.
#[test]
fn a_place_comes_back_into_folders_that_a_rojo_project_maps() {
    let fx = empty_folder("rojo-folders");
    let project = r#"{"name": "coins", "tree": {
  "$className": "DataModel",
  "ReplicatedStorage": {"Shared": {"$path": "src/shared"}},
  "StarterGui": {"Gui": {"$path": "src/gui"}},
  "Lighting": {"$properties": {"ClockTime": 9}}
}}"#;
    write_files(
        &fx,
        &[
            ("default.project.json", project),
            (
                "src/gui/init.meta.json",
                r#"{"className": "ScreenGui", "properties": {"DisplayOrder": 2}}"#,
            ),
            (
                "src/gui/Title.model.json",
                r#"{"className": "TextLabel", "properties": {"Text": "Gold"}}"#,
            ),
            (
                "src/shared/Tuning.json",
                r#"{"speed": 1.0, "names": ["a"]}"#,
            ),
            (
                "src/shared/Config.luau",
                "return 1
",
            ),
            (
                "src/shared/lib/default.project.json",
                r#"{"name": "lib", "tree": {"$path": "src"}}"#,
            ),
            (
                "src/shared/lib/src/init.luau",
                "return 'lib'
",
            ),
            (
                "src/shared/lib/src/Inner.luau",
                "return 'inner'
",
            ),
        ],
    );
    let root = fx.path("");
    fx.json(&["init", &root]).ok();
    let place = fx.path("coins.rbxlx");
    fx.json(&["bep", "-r", &root, "-o", &place]).ok();
    let text = fs::read_to_string(&place).unwrap();
    let changed = text
        .replace(">Gold<", ">Coins<")
        .replace(">09:00:00<", ">07:30:00<")
        .replace("return 1", "return 2")
        .replace("return 'inner'", "return 'other'");
    fs::write(&place, changed).unwrap();
    let came = fx
        .json(&["pi", &place, "-r", &root, "--replace-local"])
        .ok();
    assert_eq!(came.get("warnings"), None, "{came}");
    let read = |file: &str| fs::read_to_string(fx.path(file)).unwrap();
    assert!(read("src/gui/Title.model.json").contains("Coins"));
    assert!(read("default.project.json").contains(r#""ClockTime": 7.5"#));
    let lighting = PathBuf::from(fx.path("instances/Lighting.renium"));
    let lighting = SettingsBytecode::read_file(&lighting).unwrap();
    assert_eq!(lighting.instances[0].properties.get("TimeOfDay"), None);
    assert_eq!(
        read("src/shared/Config.luau"),
        "return 2
"
    );
    assert_eq!(
        read("src/shared/lib/src/Inner.luau"),
        "return 'other'
"
    );
    let mut library = fs::read_dir(fx.path("src/shared/lib/src"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect::<Vec<_>>();
    library.sort();
    assert_eq!(library, ["Inner.luau", "init.luau"]);
    assert!(
        fx.json(&["tr", "StarterGui", "-r", &root])
            .ok()
            .to_string()
            .contains("ScreenGui")
    );
}

/// Rojo takes attributes as the property `Attributes` too.
#[test]
fn attributes_given_as_a_property_are_read_and_written() {
    let fx = empty_folder("rojo-attributes");
    let meta = |speed: u8| {
        format!(
            r#"{{"properties": {{"Name": "Other", "Attributes": {{"Speed": {{"Float64": {speed}}}, "Kind": "a", "Name": "n"}}}}}}"#
        )
    };
    let tree = r#"{"name": "a", "tree": {"$className": "DataModel", "ReplicatedStorage": {"Shared": {"$path": "src"}}}}"#;
    write_files(
        &fx,
        &[
            ("default.project.json", tree),
            ("src/Lib.luau", "return 1\n"),
            ("src/init.meta.json", &meta(5)),
            (
                "src/game/default.project.json",
                r#"{"name": "game", "tree": {"$className": "DataModel", "Lighting": {"$properties": {"Technology": "Voxel"}},
                    "ServerStorage": {"$className": "ServerStorage", "Lib": {"$className": "Folder"}}}}"#,
            ),
        ],
    );
    let (root, place) = (fx.path(""), fx.path("a.rbxl"));
    let build = || fx.json(&["bep", "-r", &root, "-o", &place]).ok();
    let take = || {
        fx.json(&["pi", &place, "-r", &root, "--replace-local"])
            .ok();
        fs::read_to_string(fx.path("src/init.meta.json")).unwrap()
    };
    build();
    let classes = |name: &str| {
        let found = fx
            .json(&["q", &place, "-n", name, "--props", "Archivable"])
            .ok();
        let found = found["matches"].as_array().unwrap().iter();
        let mut classes = found
            .map(|one| one["className"].as_str().unwrap().to_string())
            .collect::<Vec<_>>();
        classes.sort();
        classes
    };
    assert_eq!(classes("Shared"), ["Folder"]);
    assert!(classes("Other").is_empty());
    // A game in a folder has folders for its services.
    assert_eq!(classes("ServerStorage"), ["Folder"]);
    assert_eq!(classes("Lighting"), ["Folder", "Lighting"]);
    assert_eq!(classes("Lib"), ["Folder", "ModuleScript"]);
    assert_eq!(take(), meta(5));
    write_files(&fx, &[("src/init.meta.json", &meta(7))]);
    build();
    write_files(&fx, &[("src/init.meta.json", &meta(5))]);
    let taken: Value = serde_json::from_str(&take()).unwrap();
    assert_eq!(taken["properties"], json!({"Name": "Other"}), "{taken}");
    assert_eq!(taken["attributes"]["Kind"], json!("a"), "{taken}");
    assert_eq!(taken["attributes"]["Name"], json!("n"), "{taken}");
    assert!(
        taken["attributes"]["Speed"].to_string().contains('7'),
        "{taken}"
    );
}

/// Rojo has no file name for a Script that runs on clients: its metadata tells.
#[test]
fn a_script_keeps_the_run_context_of_its_metadata() {
    let fx = empty_folder("rojo-context");
    let meta = r#"{"properties": {"RunContext": "Client"}}"#;
    let tree = r#"{"name": "a", "tree": {"$className": "DataModel", "ReplicatedStorage": {"Shared": {"$path": "src"}}}}"#;
    write_files(
        &fx,
        &[
            ("default.project.json", tree),
            ("src/Work.server.lua", "print(1)\n"),
            ("src/Work.meta.json", meta),
            ("src/In/init.server.lua", "print(2)\n"),
            ("src/In/init.meta.json", meta),
            ("src/Plain.server.luau", "print(3)\n"),
        ],
    );
    let (root, place) = (fx.path(""), fx.path("a.rbxlx"));
    fx.json(&["bep", "-r", &root, "-o", &place]).ok();
    let text = fs::read_to_string(&place).unwrap();
    let count = |text: &str, token: u8| {
        text.matches(&format!("<token name=\"RunContext\">{token}</token>"))
            .count()
    };
    assert_eq!([0, 2].map(|token| count(&text, token)), [1, 2], "{text}");
    let pull = |text: &str| {
        fs::write(&place, text).unwrap();
        let args = ["pi", &place, "-r", &root, "--replace-local"];
        let told = fx.json(&args).ok();
        let mut files = walkdir::WalkDir::new(fx.path("src"))
            .into_iter()
            .flatten()
            .filter(|entry| entry.file_type().is_file())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        files.sort();
        (told, files)
    };
    let names = [
        "Plain.server.luau",
        "Work.meta.json",
        "Work.server.lua",
        "init.meta.json",
        "init.server.lua",
    ];
    let (told, files) = pull(&text);
    assert_eq!(files, names, "{told}");
    assert!(!told["changedPaths"].to_string().contains("src/"), "{told}");
    let (told, files) = pull(&text.replace("print(1)", "print(4)"));
    assert_eq!(files, names, "{told}");
    let read = |file: &str| fs::read_to_string(fx.path(file)).unwrap();
    assert_eq!(read("src/Work.server.lua"), "print(4)\n");
    assert_eq!(read("src/Work.meta.json"), meta);
    // What Studio changed is told where it was.
    let server = text.replace("RunContext\">2", "RunContext\">1");
    let (told, files) = pull(&server);
    assert_eq!(files, names, "{told}");
    fx.json(&["bep", "-r", &root, "-o", &place]).ok();
    let text = fs::read_to_string(&place).unwrap();
    let metas = ["src/Work.meta.json", "src/In/init.meta.json"].map(read);
    assert_eq!([0, 1].map(|token| count(&text, token)), [1, 2], "{metas:?}");
}

/// The scripts of a package keep the run context that their metadata tells.
#[test]
fn a_package_keeps_the_run_context_of_its_scripts() {
    let fx = empty_folder("wally-context");
    fx.json(&["init", &fx.path("")]).ok();
    let nested = r#"{"name": "b", "tree": {"$path": "src"}}"#;
    let mut files = vec![(
        "wally.toml".to_string(),
        "[package]\nname = \"a/b\"\nversion = \"0.1.0\"\nregistry = \"r\"\nrealm = \"shared\"\n"
            .to_string(),
    )];
    for (package, context) in [("One", "Client"), ("Two", "Plugin"), ("Three", "Server")] {
        let folder = format!("Packages/_Index/a_{package}@1.0.0/{package}");
        let meta = format!(r#"{{"properties": {{"RunContext": "{context}"}}}}"#);
        files.extend([
            (format!("{folder}/default.project.json"), nested.to_string()),
            (format!("{folder}/src/init.luau"), "return 1\n".to_string()),
            (
                format!("{folder}/src/Work.server.luau"),
                "print(1)\n".to_string(),
            ),
            (format!("{folder}/src/Work.meta.json"), meta.clone()),
            (
                format!("{folder}/src/In/init.server.luau"),
                "print(2)\n".to_string(),
            ),
            (format!("{folder}/src/In/init.meta.json"), meta),
        ]);
    }
    let files = files
        .iter()
        .map(|(file, text)| (file.as_str(), text.as_str()));
    write_files(&fx, &files.collect::<Vec<_>>());
    let (root, place) = (fx.path(""), fx.path("a.rbxlx"));
    fx.json(&["wally", "--project-root", &root, "--skip-install"])
        .ok();
    fx.json(&["bep", "-r", &root, "-o", &place]).ok();
    let text = fs::read_to_string(&place).unwrap();
    for token in [1, 2, 3] {
        let told = format!("<token name=\"RunContext\">{token}</token>");
        assert_eq!(text.matches(&told).count(), 2, "{token}: {text}");
    }
    // Only a script with children has a folder, as after a push or a pull.
    let one = "src/ReplicatedStorage/Packages/_Index/a_One@1.0.0/b";
    let stands = |file: &str| Path::new(&fx.path(&format!("{one}/{file}"))).exists();
    assert!(stands("init.luau") && stands("Work.run-client.luau") && !stands("In"));
}

/// What a package's own project file maps comes along whole: a model, a text,
/// data, and the tags and properties it gives.
#[test]
fn a_package_comes_with_its_models_texts_and_tags() {
    let fx = empty_folder("wally-whole");
    fx.json(&["init", &fx.path("")]).ok();
    let folder = "Packages/_Index/a_kit@1.0.0/kit";
    let project = r#"{"name": "kit", "tree": {
  "$path": "src",
  "$properties": {"Tags": ["Kit"]},
  "Model": {"$path": "Kit.rbxm", "$properties": {"Tags": ["Made", "Whole"]}},
  "License": {"$path": "LICENSE.txt"}
}}"#;
    let file = |name: &str| format!("{folder}/{name}");
    let plain = |name: &str| format!("Packages/_Index/b_plain@1.0.0/plain/{name}");
    write_files(
        &fx,
        &[
            (
                "wally.toml",
                "[package]\nname = \"a/b\"\nversion = \"0.1.0\"\nregistry = \"r\"\nrealm = \"shared\"\n",
            ),
            (&file("default.project.json"), project),
            (&file("LICENSE.txt"), "Free for all\n"),
            (&file("src/init.luau"), "return 1\n"),
            (&file("src/Data.json"), r#"{"rounds": 3}"#),
            (&file("src/Parts.luau/Inner.luau"), "return 3\n"),
            (&file("src/Twin.luau"), "return 4\n"),
            (&file("src/Twin/Under.luau"), "return 5\n"),
            (&plain("init.luau"), "return 2\n"),
        ],
    );
    write_model_file(&fx.root.join(file("Kit.rbxm")), &sample_model_dom());
    fx.json(&["wally", "--project-root", &fx.path(""), "--skip-install"])
        .ok();
    let told = |name: &str, props: &str| built_instance(&fx, name, props);
    assert_eq!(told("License", "Value")["props"]["Value"], "Free for all\n");
    let data = told("Data", "Source");
    assert!(data["props"]["Source"].as_str().unwrap().contains("rounds"));
    assert_eq!(told("kit", "Tags")["props"]["Tags"], json!(["Kit"]));
    let model = told("Model", "Tags");
    assert_eq!(model["className"], "Model");
    assert_eq!(model["props"]["Tags"], json!(["Made", "Whole"]));
    assert_eq!(told("Base", "Transparency")["props"]["Transparency"], 0.5);
    assert_eq!(told("plain", "Source")["props"]["Source"], "return 2\n");
    assert_eq!(told("Inner", "Source")["props"]["Source"], "return 3\n");
    // What stands beside a folder of its name holds nothing itself.
    let kit = "src/ReplicatedStorage/Packages/_Index/a_kit@1.0.0/kit";
    for file in [
        "Data.luau",
        "Twin.luau",
        "Parts.luau/Inner.luau",
        "Model/Setup.luau",
    ] {
        assert!(fx.exists(&format!("{kit}/{file}")), "{file}");
    }
    // The text of a script is in its file alone.
    let store = fx.read_store("ReplicatedStorage");
    let texts = (store.instances.iter()).filter_map(|one| one.properties.get("Source"));
    let own = texts.filter(|text| text.as_str().is_some_and(|text| text.contains("return")));
    assert_eq!(own.count(), 0);
}

/// Before the install, packages are refused where they go over something, and
/// only there: a kind that the project does not have takes no place.
#[test]
fn packages_are_refused_before_the_install_where_they_go_over_something() {
    for (own, is_refused) in [
        ("src/ReplicatedStorage/Packages/Mine.luau", true),
        ("src/ServerStorage/ServerPackages/Mine.luau", false),
    ] {
        let fx = empty_folder("wally-before");
        fx.json(&["init", &fx.path("")]).ok();
        write_files(
            &fx,
            &[
                (
                    "wally.toml",
                    "[package]\nname = \"a/b\"\nversion = \"0.1.0\"\nregistry = \"r\"\nrealm = \"shared\"\n",
                ),
                (own, "return 'mine'\n"),
            ],
        );
        let root = fx.path("");
        let refused = fx
            .json(&[
                "wally",
                "--project-root",
                &root,
                "--wally-path",
                "no-such-wally",
            ])
            .err();
        assert_eq!(refused.contains("Mine"), is_refused, "{refused}");
    }
}

/// Packages go over nothing that Wally did not put there, and its install
/// empties no folder that holds something else.
#[test]
fn packages_replace_nothing_of_the_project() {
    let fx = empty_folder("wally-own");
    fx.json(&["init", &fx.path("")]).ok();
    let manifest =
        "[package]\nname = \"a/b\"\nversion = \"0.1.0\"\nregistry = \"r\"\nrealm = \"shared\"\n";
    let own = "src/ReplicatedStorage/Packages/Mine.luau";
    write_files(
        &fx,
        &[
            ("wally.toml", manifest),
            ("Packages/_Index/a_kit@1.0.0/kit/init.luau", "return 1\n"),
            (own, "return 'mine'\n"),
        ],
    );
    let root = fx.path("");
    let import = ["wally", "--project-root", &root, "--skip-install"];
    let refused = fx.json(&import).err();
    assert!(refused.contains("Mine"), "{refused}");
    assert!(refused.contains("--target-name"), "{refused}");
    assert_eq!(fs::read_to_string(fx.path(own)).unwrap(), "return 'mine'\n");
    fs::remove_file(fx.path(own)).unwrap();
    fx.json(&import).ok();

    write_files(
        &fx,
        &[
            ("Packages/Notes.luau", "return 'mine'\n"),
            (
                "renium.project.jsonc",
                r#"{"schemaVersion": 1, "mounts": [{"source": "Packages", "target": "ReplicatedStorage.Packages"}]}"#,
            ),
        ],
    );
    let refused = fx
        .json(&[
            "wally",
            "--project-root",
            &root,
            "--wally-path",
            "no-such-wally",
        ])
        .err();
    assert!(refused.contains("Notes"), "{refused}");
    assert!(fx.exists("Packages/Notes.luau"));
}

/// The sourcemap of every project in the repository stays out of Git.
#[test]
fn vci_leaves_the_sourcemaps_of_all_projects_out_of_git() {
    let fx = Fixture::new("vci-sourcemaps");
    fx.json(&["vci", "-r", &fx.path("")]).ok();
    let maps = [
        "sourcemap.json",
        "places/lobby/sourcemap.json",
        "tools/kit/sourcemap.json",
    ];
    let args = ["check-ignore"].iter().chain(&maps);
    let args = args.map(ToString::to_string).collect::<Vec<_>>();
    let ignored = crate::system::tools::run_git_checked("git", &args, &fx.root).unwrap();
    assert_eq!(ignored.lines().collect::<Vec<_>>(), maps);
}

/// Copies of one file give the same id, and Rojo takes both.
const SAME_IDS: &str = r#"{"className": "Folder", "children": [
  {"name": "Twin", "className": "Part", "id": "twin"},
  {"name": "Which", "className": "ObjectValue", "attributes": {"Rojo_Target_Value": "twin"}}
]}"#;

/// Rojo's file stays the only one with a tree: `rbx init` names it, and what
/// changes in the place is written into it as Rojo reads it.
#[test]
fn a_project_can_be_used_with_rojo_and_with_renium() {
    let fx = empty_folder("rojo-both");
    write_files(
        &fx,
        &[
            ("default.project.json", SHARED_WITH_ROJO),
            (
                "src/node_modules.project.json",
                r#"{"name": "node_modules", "tree": {"$path": {"optional": "../node_modules"}}}"#,
            ),
            (
                "src/Door.model.json",
                r#"{"className": "Model", "attributes": {"Rojo_Target_PrimaryPart": "leaf"}, "children": [
  {"name": "Leaf", "className": "Part", "id": "leaf", "properties": {"Transparency": 0.5}},
  {"name": "Room", "className": "ObjectValue", "attributes": {"Rojo_Target_Value": "main"}},
  {"name": "Nobody", "className": "ObjectValue", "attributes": {"Rojo_Target_Value": "gone"}}
]}"#,
            ),
            ("src/server/One.model.json", SAME_IDS),
            ("src/server/Two.model.json", SAME_IDS),
            ("src/server/Main.server.luau", "print('main')\n"),
            (
                "src/server/Main.meta.json",
                r#"{"attributes": {"Rojo_Id": "main"}}"#,
            ),
        ],
    );
    let created = fx.json(&["init", &fx.path("")]).ok();
    assert_eq!(created["rojoProject"], json!("default.project.json"));
    assert_eq!(created.get("leftOut"), None, "{created}");
    let link: Value =
        serde_json::from_str(&fs::read_to_string(fx.path("renium.project.jsonc")).unwrap())
            .unwrap();
    assert_eq!(
        link,
        json!({"schemaVersion": 1, "rojoProject": "default.project.json"})
    );
    let root = fx.path("");
    let place = fx.path("both.rbxlx");
    fx.json(&["bep", "-r", &root, "-o", &place]).ok();
    let text = fs::read_to_string(&place).unwrap();
    assert!(
        !text.contains(">node_modules<"),
        "an optional path that is missing"
    );
    let referent = |class: &str, name: &str| {
        let named = format!("<string name=\"Name\">{name}</string>");
        text.split(&format!("<Item class=\"{class}\" referent=\""))
            .skip(1)
            .find(|item| item.split("<Item ").next().unwrap().contains(&named))
            .map(|item| item.split('"').next().unwrap().to_string())
            .unwrap_or_else(|| panic!("no {class} {name}"))
    };
    for (property, to) in [
        ("PrimaryPart", referent("Part", "Leaf")),
        ("Value", referent("Script", "Main")),
    ] {
        let written = format!("<Ref name=\"{property}\">{to}</Ref>");
        assert!(text.contains(&written), "{written}");
    }

    assert_eq!(text.matches(">Twin</string>").count(), 2);

    let changed = text
        .replace("name=\"Brightness\">2<", "name=\"Brightness\">5<")
        .replace("name=\"Transparency\">0.5<", "name=\"Transparency\">0.25<");
    assert_ne!(changed, text);
    fs::write(&place, changed).unwrap();
    fx.json(&["pi", &place, "-r", &root, "--replace-local"])
        .ok();
    let read = |file: &str| fs::read_to_string(fx.path(file)).unwrap();
    assert_eq!(
        read("default.project.json"),
        SHARED_WITH_ROJO.replace("\"Brightness\": 2", "\"Brightness\": 5")
    );
    assert_eq!(read("src/server/One.model.json"), SAME_IDS);
    assert_eq!(read("src/server/Two.model.json"), SAME_IDS);
    let door: Value = serde_json::from_str(&read("src/Door.model.json")).unwrap();
    assert_eq!(
        door["children"][0]["properties"],
        json!({"Transparency": 0.25})
    );
    assert_eq!(door.get("properties"), None, "{door}");
    assert_eq!(
        link,
        serde_json::from_str::<Value>(&read("renium.project.jsonc")).unwrap()
    );

    let renamed = text.replace(">Baseplate<", ">Ground<");
    assert_ne!(renamed, text);
    fs::write(&place, renamed).unwrap();
    fx.json(&["pi", &place, "-r", &root, "--replace-local"])
        .ok();
    let tree = crate::project::config::parse_jsonc_value(&read("default.project.json")).unwrap();
    let ground = &tree["tree"]["Workspace"]["Ground"]["$properties"];
    assert_eq!(ground["Position"], json!([0, -10, 0]), "{ground}");
    assert_eq!(ground["Size"], json!([512, 20, 512]), "{ground}");

    // Beside the folder of the project that maps it.
    write_files(&fx, &[("node_modules/Kit.luau", "return 'kit'\n")]);
    assert_eq!(
        built_instance(&fx, "Kit", "Source")["path"],
        json!(["Workspace", "node_modules", "Kit"])
    );

    // One that drops Rojo gets the whole project into its own file.
    fs::write(fx.path("RENIUM.md"), "old").unwrap();
    fx.json(&["ir", &root, "--apply"]).ok();
    assert!(read("RENIUM.md").contains("<!-- renium-instructions: "));

    let own: Value = serde_json::from_str(&read("renium.project.jsonc")).unwrap();
    assert_eq!(own.get("rojoProject"), None);
    assert_eq!(own["servePlaceIds"], json!([12]));
    assert_eq!(
        fx.json(&["pv", "--project", &root]).ok()["warning"],
        Value::Null
    );
    write_files(
        &fx,
        &[(
            "default.project.json",
            &read("default.project.json").replace("\"Server\"", "\"Host\""),
        )],
    );
    let warned = fx.json(&["pv", "--project", &root]).ok()["warning"].to_string();
    assert!(warned.contains("map different things"), "{warned}");
}

/// Places of one repository map a folder beside them that both have.
#[test]
fn a_rojo_project_can_map_a_folder_beside_it() {
    let fx = empty_folder("rojo-beside");
    write_files(
        &fx,
        &[
            (
                "lobby/default.project.json",
                r#"{"name": "lobby", "globIgnorePaths": ["**/*.spec.luau"], "tree": {"$className": "DataModel",
                    "ReplicatedStorage": {"Common": {"$path": "../common"}, "Shared": {"$path": "src"}},
                    "ServerStorage": {"Lib": {"$path": "../lib"}, "Tuning": {"$path": "../tuning.json"}}
                }}"#,
            ),
            ("lobby/src/A.luau", "return 'a'\n"),
            ("common/B.luau", "return 'b'\n"),
            ("common/B.spec.luau", "return 'test'\n"),
            ("common/Box.model.json", r#"{"className": "Part"}"#),
            ("common/Deep/init.server.luau", "print('deep')\n"),
            (
                "lib/default.project.json",
                r#"{"name": "lib", "tree": {"$path": "code"}}"#,
            ),
            ("lib/code/init.luau", "return 'lib'\n"),
            ("tuning.json", r#"{"speed": 5}"#),
        ],
    );
    let (root, place) = (fx.path("lobby"), fx.path("lobby.rbxlx"));
    fx.json(&["pv", "--project", &fx.path("lobby/default.project.json")])
        .ok();
    fx.json(&["bep", "-r", &root, "-o", &place]).ok();
    let built = fs::read_to_string(&place).unwrap();
    for name in ["Common", "A", "B", "Box", "Deep", "Lib", "Tuning"] {
        let named = format!("<string name=\"Name\">{name}</string>");
        assert!(built.contains(&named), "{name} in {built}");
    }
    assert!(!built.contains("'test'"));
    let map = fx.path("map.json");
    fx.json(&[
        "sourcemap",
        &fx.path("lobby/default.project.json"),
        "-o",
        &map,
    ])
    .ok();
    let map = fs::read_to_string(map).unwrap();
    for file in [
        "\"src/A.luau\"",
        "\"../common/B.luau\"",
        "\"../lib/code/init.luau\"",
    ] {
        assert!(map.contains(file), "{file} in {map}");
    }

    let changed = (built.replace("'b'", "'c'")).replace("'lib'", "'library'");
    fs::write(&place, changed).unwrap();
    fx.json(&["pi", &place, "-r", &root, "--replace-local"])
        .ok();
    let read = |file: &str| fs::read_to_string(fx.path(file)).unwrap();
    assert_eq!(read("common/B.luau"), "return 'c'\n");
    assert_eq!(read("lib/code/init.luau"), "return 'library'\n");
    assert_eq!(read("common/B.spec.luau"), "return 'test'\n");
    assert_eq!(read("lobby/src/A.luau"), "return 'a'\n");
    assert!(!Path::new(&fx.path("common/instances")).exists());

    let mut around = fs::read_dir(fx.path(""))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect::<Vec<_>>();
    around.retain(|name| !name.ends_with(".json") && !name.ends_with(".rbxlx"));
    around.sort();
    assert_eq!(around, ["common", "lib", "lobby"]);
}

/// The temporary copies of a project that maps a folder further up keep to the
/// project's own `.renium`.
#[test]
fn a_pull_into_a_folder_further_up_writes_nowhere_else() {
    let fx = empty_folder("rojo-further-up");
    let tree = r#"{"name": "lobby", "tree": {"$className": "DataModel", "ReplicatedStorage": {
        "Shared": {"$path": "../../../shared"}, "Near": {"$path": "../near"}, "Own": {"$path": "src"}}}}"#;
    write_files(
        &fx,
        &[
            ("games/places/lobby/default.project.json", tree),
            ("games/places/lobby/src/A.luau", "return 'a'\n"),
            ("games/places/near/N.luau", "return 'n'\n"),
            ("shared/Kit/init.luau", "return 'kit'\n"),
            ("shared/Kit/Part.luau", "return 'part'\n"),
        ],
    );
    let (root, place) = (fx.path("games/places/lobby"), fx.path("lobby.rbxlx"));
    fx.json(&["bep", "-r", &root, "-o", &place]).ok();
    let built = fs::read_to_string(&place).unwrap();
    let changed = [("'a'", "'a2'"), ("'n'", "'n2'"), ("'kit'", "'kit2'")]
        .iter()
        .fold(built, |place, (from, to)| place.replace(from, to));
    fs::write(&place, changed).unwrap();
    fx.json(&["pi", &place, "-r", &root, "--replace-local"])
        .ok();
    let read = |file: &str| fs::read_to_string(fx.path(file)).unwrap();
    assert_eq!(read("games/places/lobby/src/A.luau"), "return 'a2'\n");
    assert_eq!(read("games/places/near/N.luau"), "return 'n2'\n");
    assert_eq!(read("shared/Kit/init.luau"), "return 'kit2'\n");
    assert_eq!(read("shared/Kit/Part.luau"), "return 'part'\n");
    let listed = fx.json(&["rev", "--project-root", &root, "--list", "--limit", "1"]);
    let id = listed.ok()["entries"][0]["id"].clone();
    let id = id.as_str().unwrap();
    fx.json(&["rev", "--project-root", &root, "--sync", id])
        .ok();
    assert_eq!(read("games/places/lobby/src/A.luau"), "return 'a'\n");
    assert_eq!(read("games/places/near/N.luau"), "return 'n'\n");
    assert_eq!(read("shared/Kit/init.luau"), "return 'kit'\n");
    let holds = |folder: &str, names: &[&str]| {
        let mut found = fs::read_dir(fx.path(folder))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| !names.contains(&name.as_str()))
            .collect::<Vec<_>>();
        found.sort();
        assert_eq!(found, [""; 0], "{folder}");
    };
    holds("", &["games", "shared", "lobby.rbxlx"]);
    holds("games", &["places"]);
    holds("games/places", &["lobby", "near"]);
    holds(
        "games/places/lobby",
        &["default.project.json", "src", "instances", ".renium"],
    );
    crate::system::files::wait_for_discards();
    let left = walkdir::WalkDir::new(fx.path("games/places/lobby/.renium"));
    for entry in left {
        let entry = entry.unwrap();
        let name = entry.file_name().to_string_lossy();
        assert!(!name.ends_with(".luau"), "{}", entry.path().display());
    }
}

/// As in Knit, whose library maps its packages beside itself and in itself.
#[test]
fn a_folder_can_stand_in_two_places_of_a_rojo_project() {
    let fx = empty_folder("rojo-twice");
    write_files(
        &fx,
        &[
            (
                "lib.project.json",
                r#"{"name": "Packages", "tree": {"$path": "src/Packages", "Knit": {"$path": "src"}}}"#,
            ),
            (
                "default.project.json",
                r#"{"name": "game", "tree": {"$className": "DataModel",
                    "ReplicatedStorage": {"$path": "DevPackages", "Packages": {"$path": "lib.project.json"}},
                    "ServerStorage": {"All": {"$path": "src"}, "Inner": {"$path": "src/Packages"}}
                }}"#,
            ),
            ("src/init.luau", "return 'knit'\n"),
            ("src/wally.toml", "[package]\nname = 'a/b'\n"),
            ("src/Packages/Comm.luau", "return 'comm'\n"),
            (
                "src/Packages/Label.model.json",
                r#"{"className": "Folder", "children": [{"className": "Part"}]}"#,
            ),
        ],
    );
    let root = fx.path("");
    let place = fx.path("twice.rbxlx");
    fx.json(&["bep", "-r", &root, "-o", &place]).ok();
    let text = fs::read_to_string(&place).unwrap();
    let named = |name: &str| {
        text.matches(&format!("<string name=\"Name\">{name}</string>"))
            .count()
    };
    assert_eq!(
        ["Comm", "Part", "wally", "Knit", "Packages"].map(named),
        [4, 4, 2, 1, 3],
        "{text}"
    );

    let pull = |text: String| {
        fs::write(&place, text).unwrap();
        fx.json(&["pi", &place, "-r", &root, "--replace-local"])
    };
    let comm = || fs::read_to_string(fx.path("src/Packages/Comm.luau")).unwrap();
    pull(text.replace("'comm'", "'talk'")).ok();
    assert_eq!(comm(), "return 'talk'\n");
    // The one that changed counts, unless another did too.
    let text = text.replace("'comm'", "'talk'");
    let two = (text.replacen("'talk'", "'one'", 1)).replacen("'talk'", "'two'", 1);
    let refused = pull(two).err();
    assert!(refused.contains("hold it differently"), "{refused}");
    assert_eq!(comm(), "return 'talk'\n");
    let told = pull(text.replacen("'talk'", "'one'", 1)).ok();
    assert_eq!(comm(), "return 'one'\n");
    assert_eq!(
        told["changedPaths"],
        json!(["src/Packages/Comm.luau"]),
        "{told}"
    );
}

/// A library that takes `src` has the folders there as instances of its own.
#[test]
fn a_pull_makes_no_service_folders_in_the_source_of_a_library() {
    let fx = empty_folder("rojo-library-source");
    write_files(
        &fx,
        &[
            (
                "lib.project.json",
                r#"{"name": "Lib", "tree": {"$className": "Folder", "Code": {"$path": "src"}}}"#,
            ),
            (
                "default.project.json",
                r#"{"name": "game", "tree": {"$className": "DataModel",
                    "ReplicatedStorage": {"Lib": {"$path": "lib.project.json"}}}}"#,
            ),
            ("src/A.luau", "return 'a'\n"),
        ],
    );
    let root = fx.path("");
    let place = fx.path("library.rbxlx");
    fx.json(&["bep", "-r", &root, "-o", &place]).ok();
    let built = fs::read_to_string(&place).unwrap();
    fs::write(&place, built.replace("'a'", "'b'")).unwrap();
    let told = fx
        .json(&["pi", &place, "-r", &root, "--replace-local"])
        .ok();
    let held = fs::read_dir(fx.path("src")).unwrap().flatten();
    let held = held.map(|entry| entry.file_name()).collect::<Vec<_>>();
    assert_eq!(held, ["A.luau"]);
    let changed = told["changedPaths"].to_string();
    assert!(
        changed.contains("src/A.luau") && !changed.contains("services/"),
        "{told}"
    );
}

#[test]
fn a_rojo_project_builds_no_more_than_its_tree_names() {
    let fx = empty_folder("rojo-named");
    write_files(
        &fx,
        &[
            (
                "default.project.json",
                r#"{"name": "Lib", "tree": {"$className": "Folder", "Inner": {"$path": "src/inner"}}}"#,
            ),
            (
                "test.project.json",
                r#"{"name": "test", "tree": {"$className": "DataModel",
                    "ReplicatedStorage": {"Lib": {"$path": "."}},
                    "ServerStorage": {"$path": "stored"}
                }}"#,
            ),
            ("src/inner/A.luau", "return 'inner'\n"),
            ("src/Beside.luau", "return 'beside'\n"),
            ("src/Packages/Dep.luau", "return 'dep'\n"),
            ("stored/Held.txt", "held"),
            ("stored/Held.meta.json", r#"{"attributes": {"Kept": true}}"#),
            ("stored/Lone.meta.json", r#"{"className": "ScreenGui"}"#),
        ],
    );
    let project = fx.path("test.project.json");
    let place = fx.path("named.rbxlx");
    fx.json(&["bep", "--project", &project, "-o", &place]).ok();
    let text = fs::read_to_string(&place).unwrap();
    let named = |name: &str| {
        text.matches(&format!("<string name=\"Name\">{name}</string>"))
            .count()
    };
    assert_eq!(
        [
            "Lib", "Inner", "A", "Held", "Beside", "Dep", "Packages", "Lone"
        ]
        .map(named),
        [1, 1, 1, 1, 0, 0, 0, 0],
        "{text}"
    );
    assert!(text.contains("AttributesSerialize"), "{text}");
    let checked = fx.json(&["pv", "--project", &project]).ok();
    let warning = checked["warning"].as_str().unwrap_or_default();
    assert!(
        warning.contains("stored/Lone.meta.json; add it beside the file.")
            && !warning.contains("src/inner"),
        "{checked}"
    );
}

/// What the tree of a project leaves to Renium: the class of a container of the
/// player, an instance of a metadata file alone, and that the folders of the
/// services stand apart from a mapped `src`.
#[test]
fn a_build_makes_what_a_short_project_file_leaves_unsaid() {
    let fx = empty_folder("left-unsaid");
    let project = r#"{
  "schemaVersion": 1,
  "tree": {
    "ReplicatedStorage": { "Code": { "$path": "src" } },
    "StarterPlayer": { "StarterPlayerScripts": { "$path": "client" } }
  },
  "syncRules": [{ "pattern": "**/*.txt", "suffix": ".txt", "use": "txt" }]
}"#;
    write_files(
        &fx,
        &[
            ("renium.project.jsonc", project),
            ("src/ServerStorage/Once.luau", "return 1\n"),
            ("client/Main.client.luau", "return 1\n"),
            ("services/Notes.txt", "no service"),
            (
                "services/ServerStorage/Lone.meta.json",
                r#"{"className": "Configuration"}"#,
            ),
        ],
    );
    let class = |name: &str| built_instance(&fx, name, "Name")["className"].clone();
    assert_eq!(class("Once"), json!("ModuleScript"));
    assert_eq!(class("StarterPlayerScripts"), json!("StarterPlayerScripts"));
    assert_eq!(class("Lone"), json!("Configuration"));
    // A script of the whole folder makes no other class of it.
    write_files(&fx, &[("client/init.client.luau", "return 1\n")]);
    assert_eq!(class("StarterPlayerScripts"), json!("StarterPlayerScripts"));
    let place = fx.path("built.rbxl");
    let found = fx.json(&["q", &place, "-n", "Notes"]).ok();
    assert_eq!(found["matches"], json!([]), "{found}");
    let (file, unnamed) = (fx.path("renium.project.jsonc"), fx.path("built"));
    let refused = fx.text(&["build", "--project", &file, "-o", &unnamed]);
    assert_eq!(refused.err(), "Cannot infer place format from <root>/built");
}

/// A project that two writable folders share, or whose file or folder is not
/// there, is refused by that.
#[test]
fn a_project_is_refused_by_what_it_cannot_take() {
    let fx = empty_folder("refused-projects");
    for folder in ["lib/inner", "rojo"] {
        fs::create_dir_all(fx.path(folder)).unwrap();
    }
    let library = r#"{"name": "lib", "tree": {"$className": "Folder", "Kit": {"$path": "gone"}}}"#;
    write_files(&fx, &[("library/default.project.json", library)]);
    let of_rojo =
        |tree: &str| format!(r#"{{"name": "x", "tree": {{"$className": "DataModel", {tree}}}}}"#);
    let (ours, rojos) = ("renium.project.jsonc", "rojo/default.project.json");
    for (file, project, told) in [
        (
            ours,
            r#"{"schemaVersion": 1, "mounts": [
                {"source": "lib", "target": "ReplicatedStorage.Lib"},
                {"source": "lib/inner", "target": "ServerStorage.Inner"}
            ]}"#
            .to_string(),
            "overlapping writable source paths",
        ),
        (
            ours,
            r#"{"schemaVersion": 1, "tree": {"ServerStorage": {"Note": {"$path": "gone.txt"}}},
                "syncRules": [{"pattern": "**/*.txt", "suffix": ".txt", "use": "txt"}]}"#
                .to_string(),
            "gone.txt does not exist; create it",
        ),
        (
            rojos,
            of_rojo(r#""ServerStorage": {"Workspace": {"$path": "gone"}}"#),
            "gone does not exist",
        ),
        (
            rojos,
            of_rojo(r#""ServerStorage": {"Lib": {"$path": "../library"}}"#),
            "gone does not exist",
        ),
    ] {
        write_files(&fx, &[(file, &project)]);
        let refused = fx.text(&["pv", "--project", &fx.path(file)]).err();
        assert!(refused.contains(told), "{project}: {refused}");
    }
    // A service is there without its folder.
    write_files(
        &fx,
        &[(rojos, &of_rojo(r#""ServerStorage": {"$path": "gone"}"#))],
    );
    fx.text(&["pv", "--project", &fx.path(rojos)]).ok();
}

/// The instances of a model that `rbx build` makes of a Rojo project with this
/// tree and these scripts, in the order of the file: each name and text.
fn built_scripts(tag: &str, tree: &str, scripts: &[&str]) -> Vec<(String, String)> {
    let fx = empty_folder(tag);
    let project = format!(r#"{{"name": "Lib", "tree": {tree}}}"#);
    let texts = scripts.iter().map(|script| format!("return '{script}'"));
    let texts = texts.collect::<Vec<_>>();
    let mut files = vec![("default.project.json", project.as_str())];
    files.extend((scripts.iter().zip(&texts)).map(|(script, text)| (*script, text.as_str())));
    write_files(&fx, &files);
    let (project, model) = (fx.path("default.project.json"), fx.path("Lib.rbxm"));
    fx.text(&["build", "--project", &project, "-o", &model])
        .ok();
    let model = rbx_binary::from_reader(&*fs::read(model).unwrap()).unwrap();
    let source = rbx_dom_weak::ustr("Source");
    (model.descendants().skip(1))
        .map(|instance| {
            let text = match instance.properties.get(&source) {
                Some(rbx_dom_weak::types::Variant::String(text)) => text.clone(),
                _ => String::new(),
            };
            (instance.name.clone(), text)
        })
        .collect()
}

#[test]
fn a_library_is_built_with_the_text_of_each_script() {
    let lib = r#"{"$path": "src"}"#;
    let lone = |file: &str| vec![("Lib".to_string(), format!("return '{file}'"))];
    for file in [
        "src/init.lua",
        "src/init.luau",
        "src/init.server.lua",
        "src/init.client.lua",
    ] {
        assert_eq!(built_scripts("library", lib, &[file]), lone(file));
    }
    let named = |name: &str, file: &str| (name.to_string(), format!("return '{file}'"));
    assert_eq!(
        built_scripts("library", lib, &["src/a/init.lua", "src/b/init.lua"]),
        [
            ("Lib".to_string(), String::new()),
            named("a", "src/a/init.lua"),
            named("b", "src/b/init.lua"),
        ]
    );
    let mapped = r#"{"$path": "run.client.lua", "Sub": {"$path": "sub"}}"#;
    assert_eq!(
        built_scripts("library", mapped, &["run.client.lua", "sub/A.lua"]),
        [
            named("Lib", "run.client.lua"),
            ("Sub".to_string(), String::new()),
            named("A", "sub/A.lua"),
        ]
    );
}

/// What `rbx build` makes of a Rojo project of a place with this tree, a line
/// for each instance below ReplicatedStorage: its class, its path there, how a
/// script runs and its text. Also the files that `rbx sourcemap` names.
fn built_place(tag: &str, tree: &str, files: &[(&str, &str)]) -> (Vec<String>, Vec<String>) {
    use rbx_dom_weak::types::Variant;
    let fx = empty_folder(tag);
    let project = format!(r#"{{"name": "Place", "tree": {tree}}}"#);
    write_files(&fx, &[("default.project.json", project.as_str())]);
    write_files(&fx, files);
    let (project, place) = (fx.path("default.project.json"), fx.path("Place.rbxl"));
    let map = fx.path("map.json");
    fx.text(&["build", "--project", &project, "-o", &place])
        .ok();
    fx.text(&["sourcemap", &project, "-o", &map]).ok();
    let place = rbx_binary::from_reader(&*fs::read(place).unwrap()).unwrap();
    let mut lines = Vec::new();
    let mut next = Vec::new();
    for service in place.root().children() {
        let service = place.get_by_ref(*service).unwrap();
        if service.class == "ReplicatedStorage" {
            next.extend(
                service
                    .children()
                    .iter()
                    .map(|child| (String::new(), *child)),
            );
        }
    }
    while let Some((above, instance)) = next.pop() {
        let instance = place.get_by_ref(instance).unwrap();
        let path = format!("{above}{}", instance.name);
        let value = |name: &str| instance.properties.get(&rbx_dom_weak::ustr(name));
        let runs = match value("RunContext") {
            Some(Variant::Enum(context)) if context.to_u32() != 0 => {
                format!(" ({})", context.to_u32())
            }
            _ => String::new(),
        };
        let text = match value("Source") {
            Some(Variant::String(text)) => format!(": {text}"),
            _ => String::new(),
        };
        lines.push(format!("{} {path}{runs}{text}", instance.class));
        next.extend((instance.children().iter()).map(|child| (format!("{path}/"), *child)));
    }
    fn mapped(node: &Value, files: &mut Vec<String>) {
        let own = node["filePaths"].as_array().into_iter().flatten();
        files.extend(own.filter_map(Value::as_str).map(str::to_string));
        for child in node["children"].as_array().into_iter().flatten() {
            mapped(child, files);
        }
    }
    let mut mapped_files = Vec::new();
    let map = serde_json::from_str(&fs::read_to_string(map).unwrap()).unwrap();
    mapped(&map, &mut mapped_files);
    mapped_files.retain(|file| !file.ends_with(".json"));
    lines.sort();
    mapped_files.sort();
    (lines, mapped_files)
}

const LIB: &str = r#"{"$className": "DataModel", "ReplicatedStorage": {"A": {"$path": "src"}}}"#;

#[test]
fn files_of_one_name_are_an_instance_each() {
    type Case<'c> = (&'c [(&'c str, &'c str)], &'c [&'c str]);
    let cases: [Case; 6] = [
        (
            &[
                ("src/D.luau", "module"),
                ("src/D.server.luau", "script"),
                ("src/D.toml", "a = 1"),
                ("src/D/In.luau", "in it"),
            ],
            &[
                "Folder A",
                "Folder A/D",
                "ModuleScript A/D/In: in it",
                "ModuleScript A/D: module",
                "ModuleScript A/D: return {\n\ta = 1,\n}",
                "Script A/D: script",
            ],
        ),
        (
            &[("src/V.client.lua", "client"), ("src/V.lua", "module")],
            &[
                "Folder A",
                "LocalScript A/V: client",
                "ModuleScript A/V: module",
            ],
        ),
        (
            &[
                ("src/Assets.lua", "upper"),
                ("src/assets.server.lua", "lower"),
            ],
            &[
                "Folder A",
                "ModuleScript A/Assets: upper",
                "Script A/assets: lower",
            ],
        ),
        (
            &[("src/B.lua", "lua"), ("src/B.luau", "luau")],
            &[
                "Folder A",
                "ModuleScript A/B: lua",
                "ModuleScript A/B: luau",
            ],
        ),
        (
            &[
                ("src/Screens.luau", "file"),
                ("src/Screens/Odds.luau", "in it"),
            ],
            &[
                "Folder A",
                "Folder A/Screens",
                "ModuleScript A/Screens/Odds: in it",
                "ModuleScript A/Screens: file",
            ],
        ),
        (
            &[
                ("src/Gui.client.lua", "beside"),
                ("src/Gui/init.meta.json", r#"{"className": "ScreenGui"}"#),
                ("src/Gui/Exit.client.lua", "in it"),
            ],
            &[
                "Folder A",
                "LocalScript A/Gui/Exit: in it",
                "LocalScript A/Gui: beside",
                "ScreenGui A/Gui",
            ],
        ),
    ];
    // A value of its own has the project keep a store for the service.
    let described = LIB.replace(
        r#""$path": "src""#,
        r#""$path": "src", "$attributes": {"Kept": true}"#,
    );
    for (files, built) in cases {
        for tree in [LIB, &described] {
            let (lines, mapped) = built_place("rojo-twins", tree, files);
            assert_eq!(lines, built, "{tree}");
            let mut scripts = (files.iter().map(|(file, _)| file.to_string()))
                .filter(|file| !file.ends_with(".json"))
                .collect::<Vec<_>>();
            scripts.sort();
            assert_eq!(mapped, scripts, "{tree}");
        }
    }
}

#[test]
fn a_script_runs_where_its_project_says() {
    let tree = |file: &str, context: &str| {
        format!(
            r#"{{"$className": "DataModel", "ReplicatedStorage": {{
                "A": {{"$path": "{file}", "$properties": {{"RunContext": "{context}"}}}}
            }}}}"#
        )
    };
    let text = "text";
    for (context, number) in [("Client", 2), ("Server", 1), ("Plugin", 3)] {
        for (path, file) in [
            ("a.server.luau", "a.server.luau"),
            ("src", "src/init.server.luau"),
        ] {
            let (lines, mapped) =
                built_place("rojo-context", &tree(path, context), &[(file, text)]);
            assert_eq!(lines, [format!("Script A ({number}): {text}")]);
            assert_eq!(mapped, [file]);
        }
        let meta = format!(r#"{{"properties": {{"RunContext": "{context}"}}}}"#);
        let files = [("src/B.server.luau", text), ("src/B.meta.json", &meta)];
        let (lines, mapped) = built_place("rojo-context", LIB, &files);
        assert_eq!(
            lines,
            [
                "Folder A".to_string(),
                format!("Script A/B ({number}): {text}")
            ]
        );
        assert_eq!(mapped, ["src/B.server.luau"]);
    }
}

#[test]
fn a_build_takes_what_the_rojo_tree_names_and_no_more() {
    let tree = r#"{"$className": "DataModel",
        "ReplicatedStorage": {"A": {"$path": "src/ReplicatedStorage/lib"}}}"#;
    let files = [
        ("src/ReplicatedStorage/lib/In.luau", "in"),
        ("src/ReplicatedStorage/Out.luau", "out"),
        ("src/ServerStorage/Out.luau", "out"),
        ("src/init.meta.json", r#"{"ignoreUnknownInstances": true}"#),
    ];
    let (lines, mapped) = built_place("rojo-unnamed", tree, &files);
    assert_eq!(lines, ["Folder A", "ModuleScript A/In: in"]);
    assert_eq!(mapped, ["src/ReplicatedStorage/lib/In.luau"]);
    let tree = r#"{"$className": "DataModel",
        "ReplicatedStorage": {"$path": "src/ReplicatedStorage"},
        "StarterPlayer": {"StarterPlayerScripts": {"$path": "src/StarterPlayer/StarterPlayerScripts"}}}"#;
    let files = [
        ("src/ReplicatedStorage/In.luau", "in"),
        (
            "src/StarterPlayer/StarterPlayerScripts/Run.client.luau",
            "run",
        ),
        ("src/ServerStorage/Out.luau", "out"),
    ];
    let (lines, mapped) = built_place("rojo-named", tree, &files);
    assert_eq!(lines, ["ModuleScript In: in"]);
    assert_eq!(mapped, [files[0].0, files[1].0]);
    let (lines, mapped) = built_place("rojo-empty", r#"{"$className": "DataModel"}"#, &[]);
    assert_eq!((lines.len(), mapped.len()), (0, 0));
}

#[test]
fn a_rojo_tree_names_instances_with_dots_in_their_names() {
    let tree = r#"{"$className": "DataModel", "ReplicatedStorage": {
        "Shop.story": {"$path": "demo/Shop.story.luau"},
        "jest.config": {"$path": "jest.config.lua"},
        "Data.v1": {"$path": "data.json"}}}"#;
    let files = [
        ("demo/Shop.story.luau", "story"),
        ("jest.config.lua", "config"),
        ("data.json", "[]"),
    ];
    let (lines, mapped) = built_place("rojo-dots", tree, &files);
    assert!(lines[0].starts_with("ModuleScript Data.v1: "), "{lines:?}");
    assert_eq!(
        lines[1..],
        [
            "ModuleScript Shop.story: story",
            "ModuleScript jest.config: config"
        ]
    );
    assert_eq!(mapped, ["demo/Shop.story.luau", "jest.config.lua"]);
}

#[test]
fn a_script_of_the_tree_takes_what_its_node_says() {
    let tree = r#"{"$className": "DataModel", "ReplicatedStorage": {
        "$className": "ReplicatedStorage",
        "Client": {"$path": "src/Run.client.lua", "$properties": {"Disabled": false}},
        "Lib": {"$path": "main.lua", "$attributes": {"Kept": true},
            "Packages": {"$path": "Packages", "Own": {"$path": "src"}}}}}"#;
    let files = [
        ("src/Run.client.lua", "client"),
        ("main.lua", "main"),
        (
            "Packages/_Index/kit/default.project.json",
            r#"{"name": "kit", "tree": {"$path": "lib"}}"#,
        ),
        ("Packages/_Index/kit/lib/init.lua", "kit"),
        ("Packages/Kit.lua", "link"),
    ];
    let (lines, mapped) = built_place("rojo-node", tree, &files);
    assert_eq!(
        lines,
        [
            "Folder Lib/Packages",
            "Folder Lib/Packages/Own",
            "Folder Lib/Packages/_Index",
            "LocalScript Client: client",
            "LocalScript Lib/Packages/Own/Run: client",
            "ModuleScript Lib/Packages/Kit: link",
            "ModuleScript Lib/Packages/_Index/kit: kit",
            "ModuleScript Lib: main",
        ]
    );
    assert_eq!(mapped.len(), 5, "{mapped:?}");
    let tree = r#"{"$className": "DataModel", "ReplicatedStorage": {
        "Run": {"$path": "src/Run.server.lua"}, "Note": {"$path": "Note.txt"}}}"#;
    let context = r#"{"className": "Folder", "properties": {"RunContext": "Client"}}"#;
    let files = [
        ("src/Run.server.lua", "run"),
        ("src/Run.meta.json", context),
        ("Note.txt", "note"),
        ("Note.meta.json", r#"{"attributes": {"Kept": true}}"#),
    ];
    let (lines, _) = built_place("rojo-beside", tree, &files);
    assert_eq!(lines, ["Script Run (2): run", "StringValue Note"]);
}

#[test]
fn a_file_of_the_tree_holds_what_the_tree_has_below_it() {
    let tree = r#"{"$className": "DataModel", "ReplicatedStorage": {
        "Main": {"$path": "main.server.lua",
            "Data": {"$path": "data.json"}, "Sub": {"$path": "sub"}},
        "Lib": {"$path": "lib/default.project.json", "Extra": {"$path": "extra.lua"}},
        "Bare": {"$className": "Script", "$properties": {"RunContext": "Server"},
            "In": {"$className": "ModuleScript"}},
        "Links": {"$path": "links.model.json"}}}"#;
    let files = [
        (
            "links.model.json",
            r#"{"className": "Folder", "children": [
                {"className": "Wire", "properties": {"Name": "1 - Wire"}}]}"#,
        ),
        ("main.server.lua", "main"),
        ("data.json", "[]"),
        ("sub/A.lua", "a"),
        (
            "lib/default.project.json",
            r#"{"name": "Lib", "tree": {"$path": "./src"}}"#,
        ),
        ("lib/src/init.lua", "lib"),
        (
            "lib/src/init.meta.json",
            r#"{"attributes": {"Kept": true}}"#,
        ),
        ("extra.lua", "extra"),
    ];
    let (mut lines, mapped) = built_place("rojo-below", tree, &files);
    lines.retain(|line| !line.starts_with("ModuleScript Main/Data: "));
    assert_eq!(
        lines,
        [
            "Folder Links",
            "Folder Main/Sub",
            "ModuleScript Bare/In: ",
            "ModuleScript Lib/Extra: extra",
            "ModuleScript Lib: lib",
            "ModuleScript Main/Sub/A: a",
            "Script Bare (1): ",
            "Script Main: main",
            "Wire Links/1 - Wire",
        ]
    );
    let scripts = [
        "extra.lua",
        "lib/src/init.lua",
        "main.server.lua",
        "sub/A.lua",
    ];
    assert_eq!(mapped, scripts);
}

#[test]
fn a_rojo_project_is_built_past_what_rojo_passes_over() {
    let tree = r#"{"$className": "DataModel",
        "Lighting": {"$path": "Lighting.rbxmx"},
        "ReplicatedStorage": {
            "Hammer": {"$className": "Tool", "Look": {"$path": "Lighting.rbxmx"}},
            "Rules": {"$className": "StringValue", "$path": ".luaurc"},
            "Door": {"$className": "Part", "$properties": {"Tags": ["Door"]}},
            "Note": {"$path": "note.txt", "More": {"$path": "more.txt"}},
            "A": {"$path": "src"}}}"#;
    let model = r#"<roblox version="4"><Item class="Lighting" referent="0"><Properties>
        <string name="Name">Lighting</string><float name="ClockTime">9</float></Properties>
        <Item class="Sky" referent="1"><Properties><string name="Name">Sky</string></Properties>
        </Item><Item class="ObjectValue" referent="2"><Properties><string name="Name">Of</string>
        <Ref name="Value">1</Ref></Properties></Item></Item></roblox>"#;
    let files = [
        ("Lighting.rbxmx", model),
        (".luaurc", "{}"),
        ("note.txt", "note"),
        ("more.txt", "more"),
        ("src/B.lua", "b"),
        ("src/B.meta.json", r#"{"keepUnknowns": true}"#),
        (
            "src/C.model.json",
            r#"{"Name": "Other", "ClassName": "Folder",
                "Properties": {"Attributes": {"Kept": {"Bool": true}}}}"#,
        ),
    ];
    let (lines, _) = built_place("rojo-passes", tree, &files);
    assert_eq!(
        lines,
        [
            "Folder A",
            "Folder A/C",
            "Lighting Hammer/Look",
            "ModuleScript A/B: b",
            "ObjectValue Hammer/Look/Of",
            "Part Door",
            "Sky Hammer/Look/Sky",
            "StringValue Note",
            "StringValue Note/More",
            "StringValue Rules",
            "Tool Hammer",
        ]
    );
}

#[test]
fn a_rojo_project_is_formatted_as_rojo_does_it() {
    let fx = empty_folder("rojo-format");
    let given = r#"{"emitLegacyScripts": false, "tree": {"$path": "src", "b": {"$path": "b"},
        "A": {"$properties": {"Attributes": {"E": {"Float64": 5}}, "Z": 1, "A": 2, "D": {"Int32": 4}, "C": {"UDim": [1, 2]},
            "B": {"CFrame": {"position": [1, 0.10000000149011612, 3]}}}, "$className": "Part"}},
        "servePlaceIds": null, "syncRules": [{"use": "json", "pattern": "*.a"}], "name": "Lib"}"#;
    let formatted = r#"{
  "name": "Lib",
  "tree": {
    "A": {
      "$className": "Part",
      "$properties": {
        "A": 2.0,
        "Attributes": {
          "E": {
            "Float64": 5.0
          }
        },
        "B": {
          "CFrame": {
            "position": [
              1.0,
              0.1,
              3.0
            ]
          }
        },
        "C": {
          "UDim": [
            1.0,
            2
          ]
        },
        "D": {
          "Int32": 4
        },
        "Z": 1.0
      }
    },
    "b": {
      "$path": "b"
    },
    "$path": "src"
  },
  "emitLegacyScripts": false,
  "syncRules": [
    {
      "pattern": "*.a",
      "use": "json"
    }
  ]
}"#;
    write_files(&fx, &[("default.project.json", given)]);
    let file = fx.path("default.project.json");
    fx.text(&["fmt-project", &file]).ok();
    assert_eq!(fs::read_to_string(&file).unwrap(), formatted);
}

/// A place that Rojo built has the Position of a part and no CFrame, and
/// colors with the numbers of the project file.
#[test]
fn a_syncback_leaves_alone_what_a_rojo_tree_says_already() {
    let fx = empty_folder("rojo-syncback");
    let project = r#"{
  "name": "Place",
  "tree": {
    "$className": "DataModel",
    "Lighting": {
      "$properties": {"OutdoorAmbient": [64, 64, 74]}
    },
    "Workspace": {
      "Baseplate": {
        "$className": "Part",
        "$properties": {
          "Anchored": true,
          "Position": [0, -10, 0]
        }
      }
    },
    "ReplicatedStorage": {
      "Shared": {
        "$path": "src",
        "$ignoreUnknownInstances": true
      }
    }
  }
}
"#;
    let place = r#"<roblox version="4">
<Item class="Lighting" referent="1"><Properties><string name="Name">Lighting</string>
<Color3 name="OutdoorAmbient"><R>64</R><G>64</G><B>74</B></Color3></Properties></Item>
<Item class="Workspace" referent="2"><Properties><string name="Name">Workspace</string></Properties>
<Item class="Part" referent="3"><Properties><string name="Name">Baseplate</string>
<bool name="Anchored">true</bool>
<Vector3 name="Position"><X>0</X><Y>-10</Y><Z>0</Z></Vector3></Properties></Item></Item>
<Item class="ReplicatedStorage" referent="4"><Properties><string name="Name">ReplicatedStorage</string></Properties>
<Item class="Folder" referent="5"><Properties><string name="Name">Shared</string></Properties>
<Item class="ModuleScript" referent="6"><Properties><string name="Name">A</string>
<ProtectedString name="Source">return 2</ProtectedString></Properties></Item>
<Item class="ModuleScript" referent="7"><Properties><string name="Name">New</string>
<ProtectedString name="Source">return 3</ProtectedString></Properties></Item></Item></Item>
</roblox>"#;
    write_files(
        &fx,
        &[
            ("default.project.json", project),
            ("src/A.luau", "return 1"),
            ("Place.rbxlx", place),
        ],
    );
    let (file, input) = (fx.path("default.project.json"), fx.path("Place.rbxlx"));
    fx.text(&["syncback", &file, "-i", &input, "-y"]).ok();
    let read = |file: &str| fs::read_to_string(fx.path(file)).unwrap();
    assert_eq!(read("src/A.luau"), "return 2");
    assert_eq!(read("src/New.luau"), "return 3");
    assert_eq!(read("default.project.json"), project);
}

/// The tests and tools of a package are no part of the instance its project
/// file describes.
#[test]
fn a_pull_leaves_the_files_a_package_does_not_map() {
    let fx = empty_folder("rojo-package");
    let place = |second: &str| {
        format!(
            r#"{{"name": "game", "tree": {{"$className": "DataModel",
                "ReplicatedStorage": {{"Packages": {{"$path": "packages"}}}}{second}}}}}"#
        )
    };
    write_files(
        &fx,
        &[
            ("default.project.json", &place("")),
            ("packages/Own.luau", "return 'own'\n"),
            (
                "packages/promise/default.project.json",
                r#"{"name": "promise", "tree": {"$path": "lib"}}"#,
            ),
            ("packages/promise/lib/init.luau", "return 'promise'\n"),
            ("packages/promise/tests/a.spec.luau", "return 'test'\n"),
            ("packages/promise/run.server.luau", "return 'run'\n"),
        ],
    );
    let root = fx.path("");
    let file = fx.path("package.rbxlx");
    let files = || {
        let folder = walkdir::WalkDir::new(fx.path("packages")).into_iter();
        let mut files = (folder.flatten().filter(|entry| entry.file_type().is_file()))
            .map(|entry| entry.into_path())
            .collect::<Vec<_>>();
        files.sort();
        files
    };
    let there = files();
    let twice = place(r#", "ServerStorage": {"Packages": {"$path": "packages"}}"#);
    for (project, text) in [(place(""), "one"), (twice, "two")] {
        write_files(&fx, &[("default.project.json", &project)]);
        fx.json(&["bep", "-r", &root, "-o", &file]).ok();
        let built = fs::read_to_string(&file).unwrap();
        let said = if text == "one" { "'promise'" } else { "'one'" };
        fs::write(&file, built.replace(said, &format!("'{text}'"))).unwrap();
        fx.json(&["pi", &file, "-r", &root, "--replace-local"]).ok();
        assert_eq!(files(), there);
        assert_eq!(
            fs::read_to_string(fx.path("packages/promise/lib/init.luau")).unwrap(),
            format!("return '{text}'\n")
        );
    }
}

/// The instance of a model file has the name the tree gives it, and one with
/// several stands in a folder of that name.
#[test]
fn a_model_file_the_tree_names_goes_both_ways() {
    let item = |id: &str, name: &str, to: &str, inside: &str| {
        format!(
            r#"<Item class="ObjectValue" referent="{id}"><Properties><string name="Name">{name}</string><Ref name="Value">{to}</Ref></Properties>{inside}</Item>"#
        )
    };
    let twins = item("B", "Twin", "C", "") + &item("C", "Twin", "B", "");
    let one = item("A", "Inside", "C", &twins);
    let two = one.clone() + &item("D", "Beside", "A", "");
    let fx = empty_folder("rojo-models");
    let model = |items: &str| format!(r#"<roblox version="4">{items}</roblox>"#);
    write_files(
        &fx,
        &[
            (
                "default.project.json",
                r#"{"name": "game", "tree": {"$className": "DataModel", "ReplicatedStorage": {
                    "One": {"$path": "one.rbxmx"}, "Two": {"$path": "two.rbxmx"},
                    "npm": {"$path": "npm"}}}}"#,
            ),
            // A package whose project is a model file, as React of roblox-ts.
            (
                "npm/vendor/default.project.json",
                r#"{"name": "Three", "tree": {"$path": "lib.rbxmx"}}"#,
            ),
            ("npm/vendor/lib.rbxmx", &model(&one)),
            ("one.rbxmx", &model(&one)),
            ("two.rbxmx", &model(&two)),
        ],
    );
    let root = fx.path("");
    let place = fx.path("models.rbxlx");
    fx.json(&["bep", "-r", &root, "-o", &place]).ok();
    let pull = || {
        fx.json(&["pi", &place, "-r", &root, "--replace-local"])
            .ok()
    };
    let read = |name: &str| fs::read_to_string(fx.path(name)).unwrap();
    pull();
    assert_eq!(read("one.rbxmx"), model(&one));
    assert_eq!(read("two.rbxmx"), model(&two));

    let built = fs::read_to_string(&place).unwrap();
    assert_eq!(built.matches(">Twin<").count(), 6, "{built}");
    assert_eq!(built.matches(">Three<").count(), 1, "{built}");
    fs::write(&place, built.replace(">Beside<", ">Renamed<")).unwrap();
    pull();
    assert_eq!(read("one.rbxmx"), model(&one));
    assert_eq!(read("npm/vendor/lib.rbxmx"), model(&one));
    let built = fs::read_to_string(&place).unwrap();
    let (before, vendored) = built.split_at(built.find(">Three<").unwrap());
    let edited = vendored.replacen(">Twin<", ">Other<", 1);
    fs::write(&place, format!("{before}{edited}")).unwrap();
    pull();
    let vendored = read("npm/vendor/lib.rbxmx");
    let names = [">Other<", ">Twin<"].map(|name| vendored.matches(name).count());
    assert_eq!(names, [1, 1], "{vendored}");
    let files = fs::read_dir(fx.path("npm/vendor")).unwrap();
    assert_eq!(files.count(), 2);
    let two = read("two.rbxmx");
    assert!(
        two.contains(">Renamed<") && two.contains(">Inside<") && !two.contains(">Two<"),
        "{two}"
    );
    fx.json(&["bep", "-r", &root, "-o", &place]).ok();
    let again = fs::read_to_string(&place).unwrap();
    assert_eq!(again.matches("<Ref name=\"Value\">").count(), 10, "{again}");

    // Of two side by side one is left, with two below it.
    let name = again.find(">Renamed<").unwrap();
    let from = again[..name].rfind("<Item").unwrap();
    let to = name + again[name..].find("</Item>").unwrap() + "</Item>".len();
    fs::write(&place, [&again[..from], &again[to..]].concat()).unwrap();
    let import = ["pi", &place, "-r", &root, "--replace-local"];
    let refused = fx.json(&import).err().to_string();
    assert!(
        refused.contains("held 2 instances side by side and would hold 1"),
        "{refused}"
    );
    assert_eq!(read("two.rbxmx"), two);
    let (before, package) = again.split_at(again.find(">Three<").unwrap());
    let changed = package.replacen(">Twin<", ">Changed<", 1);
    fs::write(&place, [before, &changed].concat()).unwrap();
    pull();
    let three = read("npm/vendor/lib.rbxmx");
    assert!(
        three.contains(">Changed<") && three.contains(">Inside<") && !three.contains(">Three<"),
        "{three}"
    );
}

#[test]
fn a_converted_rojo_project_builds_what_rojo_builds() {
    let fx = empty_folder("rojo-same");
    write_files(
        &fx,
        &[
            (
                "default.project.json",
                r#"{"name": "p", "servePort": 34873, "emitLegacyScripts": false, "syncRules": [
                    {"pattern": "*.note", "use": "text", "suffix": ".note"},
                    {"pattern": "**/*.note", "use": "ignore"},
                    {"pattern": "*.luax", "use": "moduleScript", "suffix": ".luax"},
                    {"pattern": "src/server/gone/*.csv", "use": "text"}
                ], "tree": {"$className": "DataModel",
                    "ReplicatedStorage": {"Packages": {"$path": "Packages"}, "Absent": {"$path": {"optional": "absent"}}},
                    "ServerScriptService": {"Server": {"$path": "src/server"}}
                }}"#,
            ),
            (
                "Packages/_Index/a_promise@1.0.0/promise/default.project.json",
                r#"{"name": "promise", "tree": {"$path": "lib", "Kit": {"$className": "Folder"}}}"#,
            ),
            (
                "Packages/_Index/a_promise@1.0.0/promise/lib/init.lua",
                "return 'promise'\n",
            ),
            (
                "Packages/_Index/a_promise@1.0.0/promise/lib/Inner.lua",
                "return 'inner'\n",
            ),
            ("Packages/_Index/a_promise@1.0.0/promise/tests.lua", "\n"),
            ("Packages/README.md", "# Packages\n"),
            ("src/server/init.server.lua", "print('server')\n"),
            ("src/server/Hud.client.lua", "print('client')\n"),
            ("src/server/Rule.note", "kept\n"),
            ("src/server/Shaped.luax", "return 'shaped'\n"),
            (
                "src/server/init.meta.json",
                r#"{"properties": {"Disabled": true}}"#,
            ),
            ("src/server/gone/Left.csv", "Key\n"),
            ("src/unmapped/Left.luau", "return {}\n"),
        ],
    );
    let created = fx.json(&["init", &fx.path("")]).ok();
    let left_out = "Not built, as no service holds them: src/unmapped. Move them into a service folder such as src/ServerScriptService, or map them in default.project.json: \"tree\": {\"ReplicatedStorage\":{\"unmapped\":{\"$path\":\"src/unmapped\"}}}";
    assert_eq!(created["warning"], json!(left_out));
    assert_eq!(created.get("leftOut"), None);
    let root = fx.path("");
    let store = fx.path("instances/ServerScriptService.renium");
    fx.text(&["ba", "-f", &store, "-n", "Extra", "-c", "Folder"])
        .ok();
    let project = fx.path("renium.project.jsonc");
    assert_eq!(
        fx.json(&["pv", "--project", &project]).ok()["warning"],
        json!(left_out)
    );
    let place = fx.path("built.rbxl");
    let built = fx.json(&["bep", "-r", &root, "-o", &place]).ok();
    assert_eq!(built["warning"], json!(left_out));
    let classes = "-c Folder -c Script -c ModuleScript -c StringValue";
    let classes = classes.split(' ').collect::<Vec<_>>();
    let found = fx
        .json(&[&["q", &place, "--all"], &classes[..]].concat())
        .ok();
    let mut instances = found["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|found| {
            let path = found["path"].as_array().unwrap();
            let path = path.iter().map(|name| name.as_str().unwrap());
            (
                path.collect::<Vec<_>>().join("/"),
                found["className"].as_str().unwrap().to_string(),
            )
        })
        .collect::<Vec<_>>();
    let expected = [
        ("ReplicatedStorage/Packages", "Folder"),
        ("ReplicatedStorage/Packages/_Index", "Folder"),
        (
            "ReplicatedStorage/Packages/_Index/a_promise@1.0.0",
            "Folder",
        ),
        (
            "ReplicatedStorage/Packages/_Index/a_promise@1.0.0/promise",
            "ModuleScript",
        ),
        (
            "ReplicatedStorage/Packages/_Index/a_promise@1.0.0/promise/Inner",
            "ModuleScript",
        ),
        (
            "ReplicatedStorage/Packages/_Index/a_promise@1.0.0/promise/Kit",
            "Folder",
        ),
        ("ServerScriptService/Extra", "Folder"),
        ("ServerScriptService/Server", "Script"),
        ("ServerScriptService/Server/Hud", "Script"),
        ("ServerScriptService/Server/Rule", "StringValue"),
        ("ServerScriptService/Server/Shaped", "ModuleScript"),
        ("ServerScriptService/Server/gone", "Folder"),
        ("ServerScriptService/Server/gone/Left", "StringValue"),
    ];
    instances.sort();
    assert_eq!(
        instances,
        expected.map(|(path, class)| (path.to_string(), class.to_string()))
    );
    assert_eq!(
        built_instance(&fx, "Server", "Disabled")["props"],
        json!({"Disabled": true})
    );
    for (script, context) in [("Server", "Server"), ("Hud", "Client")] {
        assert_eq!(
            built_instance(&fx, script, "RunContext")["props"],
            json!({"RunContext": format!("Enum.RunContext.{context}")})
        );
    }
    assert_eq!(
        built_instance(&fx, "Shaped", "Source")["props"],
        json!({"Source": "return 'shaped'\n"})
    );

    let library = empty_folder("rojo-library");
    write_files(
        &library,
        &[
            (
                "default.project.jsonc",
                r#"{"name": "lib", /* alone */ "tree": {"$path": "src"}}"#,
            ),
            ("src/init.lua", "return {}\n"),
            ("src/B.lua", "return {}\n"),
        ],
    );
    library.text(&["init", &library.path("")]).ok();
    let project = library.path("renium.project.jsonc");
    let model = library.path("lib.rbxm");
    library
        .text(&["build", "--project", &project, "-o", &model])
        .ok();
    let roots = library.json(&["v", &model, "--json"]).ok()["roots"].clone();
    assert_eq!(roots[0]["name"], json!("lib"));
    assert_eq!(roots[0]["source"], json!("return {}\n"));
    assert_eq!(roots[0]["children"][0]["name"], json!("B"));
    assert_eq!(
        built_instance(&library, "B", "Source")["path"],
        json!(["ReplicatedStorage", "lib", "B"])
    );
    let answer = library.text(&["pi", &place, "-r", &library.path("")]);
    answer.ok();
    assert!(library.exists("services/ServerScriptService/Server"));
    assert!(!library.exists("src/ServerScriptService"));

    let several = empty_folder("rojo-several");
    write_files(
        &several,
        &[
            ("game.project.json", r#"{"name": "game", "tree": {}}"#),
            ("lobby.project.json", r#"{"name": "lobby", "tree": {}}"#),
            ("arena.project.json", r#"{"name": "arena", "tree": {}}"#),
            ("zone.project.json", r#"{"name": "zone", "tree": {}}"#),
            ("boss.project.json", r#"{"name": "boss", "tree": {}}"#),
            ("owned/A.luau", "return 1\n"),
        ],
    );
    let refused = several.text(&["init", &several.path("")]).err();
    let named = ["arena", "boss", "game", "lobby", "zone"];
    let named = named.map(|name| format!("{name}.project.json")).join(", ");
    let choose = format!("{named}. Name the one to go by, as in `rbx init ");
    assert!(refused.contains(&choose), "{refused}");
    assert!(!several.exists("renium.project.jsonc"));
    let chosen = ["init", &several.path(""), "--rojo", "lobby.project.json"];
    let chosen = several.json(&chosen).ok();
    assert_eq!(chosen["rojoProject"], json!("lobby.project.json"));

    let place = fx.path("built.rbxl");
    for (tree, reason) in [
        (r#"{"Shared": {}}"#, "tree.Shared is not a Roblox service"),
        (
            r#"{"Lighting": {"Gone": {"$path": "gone"}}}"#,
            "/gone does not exist; create it or correct the path",
        ),
        (
            r#"{"Lighting": {"Out": {"$path": "../out"}}}"#,
            "`rbx lka --source ../out --path Lighting.Out` and `rbx lk` keep a copy",
        ),
        (
            r#"{"Lighting": {"Owned": {"$path": "owned"}}}"#,
            "no Lighting.Owned, and renium.project.jsonc maps owned into it. Take it out of",
        ),
    ] {
        let project = format!(r#"{{"schemaVersion": 1, "tree": {tree}}}"#);
        fs::write(several.path("renium.project.jsonc"), project).unwrap();
        let answer = several.text(&["pi", &place, "-r", &several.path("")]);
        let answer = if tree.contains("Owned") {
            answer.ok().to_string()
        } else {
            answer.err()
        };
        assert!(answer.contains(reason), "{answer}");
        assert!(!answer.contains(".renium/export-"), "{answer}");
    }
    assert!(several.exists("owned/A.luau") && several.exists("instances/ReplicatedStorage.renium"));
}

#[test]
fn build_keeps_an_init_script_folder_that_also_holds_an_adapter_file() {
    let fx = empty_folder("build-init-adapter");
    write_files(
        &fx,
        &[
            (
                "default.project.json",
                r#"{"name": "p", "tree": {"$className": "DataModel", "ReplicatedStorage": {
                    "Config": {"$className": "Folder"},
                    "Shared": {"$path": "src/shared"}
                }}}"#,
            ),
            ("src/shared/init.luau", "return {}\n"),
            ("src/shared/Note.txt", "hello"),
        ],
    );
    fx.text(&["ir", &fx.path(""), "--apply"]).ok();
    let shared = built_instance(&fx, "Shared", "Source");
    assert_eq!(shared["className"], json!("ModuleScript"));
    assert_eq!(shared["props"], json!({"Source": "return {}\n"}));
    let note = built_instance(&fx, "Note", "Value");
    assert_eq!(note["className"], json!("StringValue"));
    assert_eq!(note["path"], json!(["ReplicatedStorage", "Shared", "Note"]));
    assert_eq!(note["props"], json!({"Value": "hello"}));
}

fn fixture_sourcemap(root_name: &str, absolute: bool) -> Value {
    let file = |relative: &str| {
        if absolute {
            format!("<root>/{relative}")
        } else {
            relative.to_string()
        }
    };
    json!({
        "name": root_name,
        "className": "DataModel",
        "children": [
            {
                "name": "ReplicatedStorage",
                "className": "ReplicatedStorage",
                "children": [
                    {"name": "Shared", "className": "Folder", "children": [
                        {"name": "Config", "className": "ModuleScript", "filePaths": [file("src/ReplicatedStorage/Shared/Config.luau")]},
                    ]},
                    {"name": "Link", "className": "ObjectValue"},
                ],
            },
            {"name": "ServerScriptService", "className": "ServerScriptService"},
            {
                "name": "Workspace",
                "className": "Workspace",
                "children": [
                    {"name": "Lobby", "className": "Folder", "children": [
                        {"name": "Door", "className": "Part"},
                        {"name": "Border", "className": "Part"},
                        {"name": "Border", "className": "Part"},
                        {"name": "Helper", "className": "LocalScript", "filePaths": [file("src/Workspace/Lobby/Helper.client.luau")]},
                    ]},
                    {"name": "Spawner", "className": "Script", "filePaths": [file("src/Workspace/Spawner.server.luau")]},
                    {"name": "Target", "className": "ObjectValue"},
                    {"name": "Café ☕", "className": "Folder"},
                ],
            },
        ],
    })
}

#[test]
fn sourcemap_writes_prints_filters_and_reads_the_cache() {
    let fx = Fixture::new("sourcemap");
    let root = fx.path("");
    let output = fx.root.join("map.json");
    let written = fx.text(&[
        "sm",
        "--project-root",
        &root,
        "-o",
        &output.to_string_lossy(),
    ]);
    assert_eq!(written.error, None);
    assert_eq!(written.value, Value::Null);
    assert_eq!(written.stdout, "");
    let file_text = normalize_text(&fs::read_to_string(&output).unwrap(), &fx.root);
    assert_eq!(
        serde_json::from_str::<Value>(&file_text).unwrap(),
        fixture_sourcemap("<dir>", false)
    );
    assert!(file_text.ends_with("}\n"));
    let printed = fx.text(&["sm", "--project-root", &root, "--stdout"]);
    assert_eq!(printed.value, Value::Null);
    assert_eq!(printed.stdout, file_text);
    assert_eq!(
        serde_json::from_str::<Value>(&printed.stdout).unwrap(),
        fixture_sourcemap("<dir>", false)
    );
    assert_eq!(
        fx.json(&["sm", "--project-root", &root, "--stdout"]).stdout,
        printed.stdout
    );
    assert_eq!(
        fx.text(&["sm", "--project-root", &root, "--stdout", "--cached"])
            .err(),
        "No cached sourcemap exists at <root>/sourcemap.json"
    );
    assert!(
        fx.text(&["sm", "--project-root", &root, "--cached"])
            .err()
            .contains("--stdout")
    );
    let filtered = fx
        .text(&[
            "sm",
            "--project-root",
            &root,
            "--stdout",
            "--filter",
            "**/Lobby/**",
        ])
        .stdout;
    assert_eq!(
        serde_json::from_str::<Value>(&filtered).unwrap(),
        json!({"name": "<dir>", "className": "DataModel", "children": [{"name": "Workspace", "className": "Workspace", "children": [{"name": "Lobby", "className": "Folder", "children": [{"name": "Helper", "className": "LocalScript", "filePaths": ["src/Workspace/Lobby/Helper.client.luau"]}]}]}]})
    );
    let absolute = fx
        .text(&[
            "sm",
            "--project-root",
            &root,
            "--stdout",
            "--absolute-paths",
        ])
        .stdout;
    assert_eq!(
        serde_json::from_str::<Value>(&absolute).unwrap(),
        fixture_sourcemap("<dir>", true)
    );
    assert!(
        fx.text(&["sm", "--project-root", &root, "--stdout", "--filter", "["])
            .err()
            .starts_with("Invalid sourcemap filter '['")
    );
    let default = fx.text(&["sm", "--project-root", &root]);
    assert_eq!(default.error, None);
    assert_eq!(
        serde_json::from_str::<Value>(&normalize_text(
            &fs::read_to_string(fx.root.join("sourcemap.json")).unwrap(),
            &fx.root
        ))
        .unwrap(),
        fixture_sourcemap("<dir>", false)
    );
    assert_eq!(
        fx.text(&["sm", "--project-root", &root, "--stdout", "--cached"])
            .stdout,
        printed.stdout
    );
    assert_eq!(
        fx.text(&[
            "sm",
            "--project-root",
            &root,
            "--stdout",
            "--cached",
            "--watch"
        ])
        .err(),
        "--cached cannot be combined with --watch"
    );
    assert_eq!(
        fx.text(&["sm", "--project-root", &fx.path("nowhere"), "--stdout"])
            .err(),
        "No Renium project in <root>/nowhere; create one with `rbx init <root>/nowhere`"
    );
    // A script without children may stand in a folder of its own.
    let spawner = fx.root.join("src/Workspace/Spawner.server.luau");
    let alone = fx.root.join("src/Workspace/Spawner/init.server.luau");
    fs::create_dir(alone.parent().unwrap()).unwrap();
    fs::rename(&spawner, &alone).unwrap();
    let printed = fx.text(&["sm", "--project-root", &root, "--stdout"]).stdout;
    assert!(printed.contains("src/Workspace/Spawner/init.server.luau"));
    fs::rename(&alone, &spawner).unwrap();
    let mapped = mapped_project(&fx);
    let mapped_map =
        serde_json::from_str::<Value>(&fx.text(&["sm", "--project", &mapped, "--stdout"]).stdout)
            .unwrap();
    assert_eq!(
        mapped_map["children"],
        json!([
            {"name": "ReplicatedStorage", "className": "ReplicatedStorage", "children": [{"name": "Shared", "className": "Folder", "children": [{"name": "Util", "className": "ModuleScript", "filePaths": ["shared/Util.luau"]}]}]},
            {"name": "ServerScriptService", "className": "ServerScriptService", "children": [{"name": "Main", "className": "Script", "filePaths": ["src/server/Main.server.luau"]}]},
            {"name": "Workspace", "className": "Workspace", "children": [{"name": "Draft", "className": "Script", "filePaths": ["src/Workspace/Draft.server.txt"]}]},
        ])
    );
}

#[test]
fn import_path_copies_scripts_and_folders_and_registers_store_instances() {
    let fx = Fixture::new("import-path");
    let root = fx.path("");
    fs::create_dir_all(fx.path("imports/tree/deep")).unwrap();
    let shared = fx.path("imports/Shared.luau");
    fs::write(&shared, "return 'shared'\n").unwrap();
    fs::write(fx.path("imports/tree/a.luau"), "return 'a'\n").unwrap();
    fs::write(fx.path("imports/tree/deep/b.server.luau"), "print('b')\n").unwrap();
    let boot = fx.path("imports/Boot.server.luau");
    fs::write(&boot, "print('boot')\n").unwrap();
    let init = fx.path("imports/init.luau");
    fs::write(&init, "return {}\n").unwrap();
    let dry = fx.both(&[
        "ip",
        &shared,
        "--path-json",
        "[\"ServerScriptService\",\"Shared\"]",
        "-r",
        &root,
        "--dry-run",
    ]);
    assert_eq!(
        dry,
        json!({"ok": true, "dryRun": true, "create": ["src/ServerScriptService/Shared.luau"]})
    );
    assert!(!fx.exists("src/ServerScriptService/Shared.luau"));
    let mut answer = fx
        .text(&[
            "ip",
            &shared,
            "--path-json",
            "[\"ServerScriptService\",\"Shared\"]",
            "-r",
            &root,
        ])
        .ok();
    let id = answer["settingsId"].take();
    assert!(id.as_str().unwrap().starts_with("editor:"), "{id}");
    assert_eq!(
        answer,
        json!({"ok": true, "create": ["src/ServerScriptService/Shared.luau"], "settingsId": null})
    );
    assert_eq!(
        fs::read_to_string(fx.root.join("src/ServerScriptService/Shared.luau")).unwrap(),
        "return 'shared'\n"
    );
    assert_eq!(
        fx.json(&[
            "ip",
            &shared,
            "--path-json",
            "[\"ServerScriptService\",\"Shared\"]",
            "-r",
            &root
        ])
        .ok(),
        json!({"ok": true, "unchanged": ["src/ServerScriptService/Shared.luau"]})
    );
    fs::write(&shared, "return 'shared v2'\n").unwrap();
    assert_eq!(
        fx.text(&[
            "ip",
            &shared,
            "--path-json",
            "[ServerScriptService, Shared]",
            "-r",
            &root
        ])
        .ok()["overwrite"],
        json!(["src/ServerScriptService/Shared.luau"])
    );
    assert_eq!(
        fs::read_to_string(fx.root.join("src/ServerScriptService/Shared.luau")).unwrap(),
        "return 'shared v2'\n"
    );
    let script = fx
        .text(&[
            "ip",
            &boot,
            "--path-json",
            "ServerScriptService.Boot",
            "-r",
            &root,
        ])
        .ok();
    assert_eq!(
        script["create"],
        json!(["src/ServerScriptService/Boot.server.luau"])
    );
    assert_ne!(script["settingsId"], id);
    let pack = fx
        .text(&[
            "ip",
            &init,
            "--path-json",
            "[\"ServerScriptService\",\"Pack\"]",
            "-r",
            &root,
        ])
        .ok();
    assert_eq!(pack["create"], json!(["src/ServerScriptService/Pack.luau"]));
    assert_eq!(
        fx.names("ServerScriptService"),
        ["ServerScriptService", "Shared", "Boot", "Pack"]
    );
    assert_eq!(
        fx.read_store("ServerScriptService").instances[2].class_name,
        "Script"
    );
    let tree = fx.path("imports/tree");
    let folder = [
        "ip",
        &tree,
        "--destination",
        "src/ServerStorage/Tree",
        "-r",
        &root,
    ];
    fs::create_dir_all(fx.path("src/ServerStorage/Tree")).unwrap();
    fs::write(fx.path("src/ServerStorage/Tree/a.luau"), "return 'old'\n").unwrap();
    assert_eq!(
        fx.text(&folder).ok(),
        json!({
            "ok": true,
            "destination": "src/ServerStorage/Tree",
            "create": ["deep/b.server.luau"],
            "overwrite": ["a.luau"],
        })
    );
    for more in 0..IMPORTED_LISTED {
        fs::write(format!("{tree}/c{more:02}.luau"), "return 1\n").unwrap();
    }
    let many = fx.text(&folder).ok();
    assert_eq!(many["unchanged"], json!(["a.luau", "deep/b.server.luau"]));
    assert_eq!(many["create"].as_array().unwrap().len(), IMPORTED_LISTED);
    let last = fx.text(&folder).ok()["unchanged"][IMPORTED_LISTED].take();
    assert_eq!(last, json!("+2 more"));
}

#[test]
fn the_project_map_lists_the_scripts_again_only_after_a_folder_changed() {
    let fx = Fixture::new("map-scripts");
    let folder = fx.root.join("src/ServerScriptService/Deep/Er");
    fs::create_dir_all(&folder).unwrap();
    let cache_path = fx.root.join(".renium").join("map-cache.json");
    let map = || {
        crate::project::workflows::refresh_project_map(&fx.root).unwrap();
        fs::read_to_string(fx.root.join("RENIUM/map.md")).unwrap()
    };
    let settled = || {
        std::thread::sleep(std::time::Duration::from_millis(80));
        map()
    };
    fs::write(folder.join("First.luau"), "return 1\n").unwrap();
    assert!(map().contains("Er: First\n"));
    assert!(settled().contains("Er: First\n"));
    let mut cache = serde_json::from_slice::<Value>(&fs::read(&cache_path).unwrap()).unwrap();
    let places = cache["scripts"].as_object_mut().unwrap().values_mut();
    for place in places {
        place["lines"] = json!(["- kept lines"]);
    }
    fs::write(&cache_path, serde_json::to_vec(&cache).unwrap()).unwrap();
    assert!(map().contains("- kept lines"));
    fs::write(folder.join("Second.luau"), "return 2\n").unwrap();
    let after = map();
    assert!(after.contains("Er: First, Second\n"), "{after}");
    settled();
    fs::rename(folder.join("Second.luau"), folder.join("Third.luau")).unwrap();
    let after = settled();
    assert!(
        after.contains("Third") && !after.contains("Second"),
        "{after}"
    );
    fs::remove_dir_all(&folder).unwrap();
    assert!(!map().contains("Er: First"));
}

#[test]
fn the_project_map_follows_the_stores_and_decodes_only_a_changed_store() {
    let fx = Fixture::new("project-map");
    let map_path = fx.root.join("RENIUM").join("map.md");
    let cache_path = fx.root.join(".renium").join("map-cache.json");
    let refresh = || crate::project::workflows::refresh_project_map(&fx.root).unwrap();
    let map = || fs::read_to_string(&map_path).unwrap();
    let add = |service: &str, name: &str| {
        fx.text(&[
            "ba",
            "-f",
            &fx.store_arg(service),
            "-n",
            name,
            "-c",
            "Folder",
        ])
        .ok();
    };

    refresh();
    let ignored = fs::read_to_string(map_path.with_file_name(".gitignore")).unwrap();
    assert_eq!(ignored.trim(), "map.md");
    let first = map();
    for line in [
        "\nWorkspace (",
        "\nReplicatedStorage (",
        "\nEmpty: ServerScriptService\n",
    ] {
        assert!(first.contains(line), "{first}");
    }
    assert!(first.contains("StarterGui"), "{first}");
    assert!(!first.contains("MapProbe"), "{first}");

    add("Workspace", "MapProbe");
    refresh();
    assert!(map().contains("MapProbe"), "{}", map());

    let key = "instances/ReplicatedStorage.renium";
    let stamp_store = |seconds_from_now: i64| {
        let now = std::time::SystemTime::now();
        let offset = std::time::Duration::from_secs(seconds_from_now.unsigned_abs());
        fs::File::options()
            .write(true)
            .open(fx.store("ReplicatedStorage"))
            .unwrap()
            .set_modified(if seconds_from_now < 0 {
                now - offset
            } else {
                now + offset
            })
            .unwrap();
    };
    let replace_cached = |field: &str, value: &str| {
        let mut cache: Value = serde_json::from_slice(&fs::read(&cache_path).unwrap()).unwrap();
        cache["stores"][key][field] = json!(value);
        fs::write(&cache_path, serde_json::to_vec(&cache).unwrap()).unwrap();
        cache["stores"][key]["settled"].clone()
    };

    let kept_line = "ReplicatedStorage kept line";
    stamp_store(60);
    refresh();
    assert_eq!(replace_cached("line", kept_line), json!(false));
    refresh();
    assert!(map().contains("kept line"), "{}", map());
    assert_eq!(replace_cached("digest", "of other contents"), json!(false));
    refresh();
    assert!(map().contains("kept line"), "{}", map());
    replace_cached("structure", "of other instances");
    replace_cached("digest", "of other contents");
    refresh();
    assert!(!map().contains("kept line"), "{}", map());

    stamp_store(-1);
    refresh();
    assert_eq!(replace_cached("line", kept_line), json!(true));
    refresh();
    assert!(map().contains("kept line"), "{}", map());

    add("ReplicatedStorage", "MapChanged");
    refresh();
    let changed = map();
    assert!(!changed.contains("kept line"), "{changed}");
    assert!(changed.contains("MapChanged"), "{changed}");

    fs::remove_file(&map_path).unwrap();
    refresh();
    assert_eq!(map(), changed);

    fs::write(&cache_path, b"not json").unwrap();
    fs::write(&map_path, "edited by hand").unwrap();
    refresh();
    assert_eq!(map(), changed);

    let checks = fx.root.join("RENIUM").join("checks");
    fs::create_dir_all(&checks).unwrap();
    fs::write(
        checks.join("buy.txt"),
        "# proves: the price is taken\n# values: item=Dog\n\n> play -s\n",
    )
    .unwrap();
    fs::write(checks.join("shop.txt"), "play -s\ninp click Shop\n").unwrap();
    fs::write(checks.join("notes.md"), "no check").unwrap();
    refresh();
    let kept = map();
    assert!(
        kept.contains(
            "- `rbx do buy item=Dog`: the price is taken\n- `rbx do shop`: inp click Shop\n"
        ),
        "{kept}"
    );
}

fn project_map(root: &Path) -> String {
    crate::project::workflows::refresh_project_map(root).unwrap();
    fs::read_to_string(root.join("RENIUM").join("map.md")).unwrap()
}

fn write_script(root: &Path, relative: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, "return 1\n").unwrap();
}

#[test]
fn the_project_map_names_every_script_file_at_any_depth() {
    let fx = Fixture::new("project-map-scripts");
    fx.write_store(
        "StarterPlayer",
        &settings_document(vec![
            settings_instance("sp", "StarterPlayer", "StarterPlayer", None),
            settings_instance("sps", "Scripts", "StarterPlayerScripts", Some(0)),
            settings_instance("client", "Client", "Folder", Some(1)),
            settings_instance("menus", "Menus", "Folder", Some(2)),
            script("shop", "Shop", "LocalScript", 3),
            script("tabs", "Tabs", "ModuleScript", 4),
            script("hud", "Hud", "LocalScript", 2),
            script("boot", "Boot", "LocalScript", 1),
            settings_instance("click", "Click", "Sound", Some(7)),
        ]),
    );
    for index in 4..8 {
        fx.write_source("StarterPlayer", index, "return 1\n");
    }
    write_script(&fx.root, "src/ServerStorage/Tools/Unpushed.luau");
    for coin in ["Coin", "Coin_2", "Coin_3"] {
        write_script(
            &fx.root,
            &format!("src/Workspace/Coins/{coin}/Spin.server.luau"),
        );
    }
    write_script(&fx.root, "src/Workspace/Coins/Coin_4/Glow.server.luau");

    let map = project_map(&fx.root);
    let expected = "
src
 ReplicatedStorage/Shared: Config
 ServerStorage/Tools: Unpushed
 StarterPlayer/Scripts
  Boot: init.client
  Client: Hud.client
   Menus/Shop: Tabs, init.client
 Workspace: Spawner.server
  Coins
   Coin x3: Spin.server
   Coin_4: Glow.server
  Lobby: Helper.client
";
    assert!(map.contains(expected), "{map}");
    for line in [
        "ReplicatedStorage (3): Shared Folder{+1}, Link ObjectValue",
        "StarterPlayer (8): Scripts StarterPlayerScripts{Client Folder{+2}, Boot LocalScript{+1}}",
    ] {
        assert!(map.lines().any(|found| found == line), "{line}\n\n{map}");
    }

    fs::remove_dir_all(fx.root.join("src/ServerStorage")).unwrap();
    let map = project_map(&fx.root);
    assert!(!map.contains("Unpushed"), "{map}");
}

#[test]
fn the_project_map_cuts_other_instances_before_scripts_and_counts_the_scripts_it_cuts() {
    let fx = Fixture::new("project-map-limit");
    let mut workspace = workspace_document();
    workspace.instances.extend((0..600).map(|index| {
        settings_instance(
            format!("prop{index}"),
            format!("Prop{index}Crate"),
            "Model",
            Some(0),
        )
    }));
    fx.write_store("Workspace", &workspace);
    for index in 0..300 {
        write_script(
            &fx.root,
            &format!("src/ServerScriptService/Game/Rounds/Round{index}.luau"),
        );
    }
    let workspace_line = |map: &str| {
        map.lines()
            .find(|line| line.starts_with("Workspace ("))
            .unwrap()
            .to_string()
    };
    let map = project_map(&fx.root);
    let line = workspace_line(&map);
    assert!((3_000..=4_000).contains(&line.len()), "{}", line.len());
    assert!(line.ends_with(" Model, ..."), "{line}");
    assert!(map.contains("Round299"), "{map}");

    for index in 0..400 {
        write_script(
            &fx.root,
            &format!("src/ReplicatedStorage/Packages/_Index/author_package{index}/lib/init.luau"),
        );
    }
    let map = project_map(&fx.root);
    assert!(map.len() < 11_500, "{}", map.len());
    for index in 0..300 {
        assert!(map.contains(&format!("Round{index}")), "{map}");
    }
    assert!(workspace_line(&map).len() < 100, "{map}");
    let scripts = map
        .lines()
        .skip_while(|line| *line != "src")
        .take_while(|line| line.starts_with(['s', ' ']))
        .filter_map(|line| line.split_once(": "))
        .flat_map(|(_, files)| files.split(", "))
        .map(|file| {
            file.strip_prefix('+')
                .map_or(1, |more| more.parse::<usize>().unwrap())
        })
        .sum::<usize>();
    assert_eq!(scripts, 3 + 300 + 400, "{map}");
}

#[test]
fn the_project_map_of_an_experience_lists_the_scripts_of_each_place() {
    let fx = Fixture {
        root: temp_dir("offline-project-map-places"),
    };
    fs::write(
        fx.root.join("renium.experience.json"),
        json!({"gameId": 1, "places": {"arena": {"root": "places/arena"}, "lobby": {"root": "places/lobby"}}})
            .to_string(),
    )
    .unwrap();
    for place in ["arena", "lobby"] {
        let root = fx.root.join("places").join(place);
        write_script(&root, &format!("scripts/ServerScriptService/{place}.luau"));
        fs::write(
            root.join("renium.project.jsonc"),
            "{\"schemaVersion\": 1, \"sourceRoot\": \"scripts\"}",
        )
        .unwrap();
    }
    let map = project_map(&fx.root);
    assert!(fx.exists(".renium/.gitignore"));
    let (arena, lobby) = map.split_once("## lobby (places/lobby)").expect(&map);
    assert!(arena.contains("## arena (places/arena)"), "{map}");
    assert!(
        arena.contains("\nscripts/ServerScriptService: arena\n"),
        "{map}"
    );
    assert!(
        lobby.contains("\nscripts/ServerScriptService: lobby\n"),
        "{map}"
    );
}

#[test]
fn the_project_map_says_what_place_it_is_and_where_its_ground_and_spawns_are() {
    let fx = Fixture::new("project-map-place");
    let part = |id: &str, name: &str, class: &str, parent, size: [i32; 3], at: [f64; 3]| {
        let mut part = settings_instance(id, name, class, Some(parent));
        part.properties.insert(
            "Size".into(),
            json!({ "_type": "Vector3", "x": size[0], "y": size[1], "z": size[2] }),
        );
        part.properties.insert(
            "CFrame".into(),
            json!({ "_type": "CFrame", "components": [at[0], at[1], at[2], 1, 0, 0, 0, 1, 0, 0, 0, 1] }),
        );
        part
    };
    let workspace = |ground: i32| {
        settings_document(vec![
            settings_instance("ws", "Workspace", "Workspace", None),
            settings_instance("lobby", "Lobby", "Folder", Some(0)),
            part(
                "spawn",
                "Pad",
                "SpawnLocation",
                1,
                [12, 1, 12],
                [0.0, 0.5, 30.0],
            ),
            part(
                "base",
                "Baseplate",
                "Part",
                0,
                [ground, 20, ground],
                [0.0, -10.0, 0.0],
            ),
        ])
    };
    fx.write_store("Workspace", &workspace(512));
    let ground = "baseplate 512,20,512 at 0,-10,0; spawn Lobby.Pad 12,1,12 at 0,.5,30\n";
    assert!(project_map(&fx.root).contains(&format!("Place: {ground}")));

    let mut client = json!({
        "placeName": "Start.rbxl", "placeId": 20, "gameId": 10,
        "placeFacts": "streaming on; max players 8",
    });
    crate::project::workflows::keep_place_facts(&fx.root, &client).unwrap();
    let map = project_map(&fx.root);
    assert!(
        map.contains(&format!(
            "Place: Start.rbxl, a local file with place 20 of universe 10; streaming on; max players 8; {ground}"
        )),
        "{map}"
    );
    client["placeName"] = json!("Obby");
    crate::project::workflows::keep_place_facts(&fx.root, &client).unwrap();
    fx.write_store("Workspace", &workspace(64));
    fs::write(fx.root.join("RENIUM/start.luau"), "workspace.Ready\n").unwrap();
    let map = project_map(&fx.root);
    assert!(
        map.contains("Obby, published, place 20 of universe 10;"),
        "{map}"
    );
    assert!(map.contains("baseplate 64,20,64"), "{map}");
    assert!(
        map.contains("Start condition (RENIUM/start.luau): every start and test waits for `workspace.Ready`\n"),
        "{map}"
    );
}

/// What a stand-in push was asked to send: a new script by its store and
/// instances, or script files by name.
#[derive(Debug, PartialEq)]
enum Pushed {
    Stored(String, Vec<String>),
    Files(Vec<String>),
}

/// Runs `rbx se` in text mode with `stdin`, and lists what it pushed.
fn script_edit(fx: &Fixture, args: &[&str], stdin: &str) -> (Outcome, Vec<Pushed>) {
    use crate::automation::script_edit::PushTarget;
    let name = |path: &Path| path.file_name().unwrap().to_string_lossy().into_owned();
    let pushed = std::cell::RefCell::new(Vec::new());
    let push = |_: &Path, target: &PushTarget| {
        pushed.borrow_mut().push(match target {
            PushTarget::Stored {
                settings_file,
                settings_ids,
            } => Pushed::Stored(name(settings_file), settings_ids.to_vec()),
            PushTarget::Files(paths) => {
                Pushed::Files(paths.iter().map(|path| name(path)).collect())
            }
        });
        Ok(json!({"ok": true, "sourceVerified": 1, "verified": true}))
    };
    let outcome = run_script_edit(&fx.root, CaptureMode::Text, args, stdin, &push);
    (outcome, pushed.into_inner())
}

#[test]
fn a_new_script_that_is_refused_leaves_no_file_and_no_store_entry() {
    let fx = Fixture::new("script-new-refused");
    let project = fx.path("renium.project.jsonc");
    let refused = |file: &str, source: &str| {
        let (outcome, pushed) = script_edit(&fx, &[file, "--new", "--project", &project], source);
        assert_eq!(pushed, [], "{file}");
        outcome
    };
    let workspace = fx.names("Workspace");
    let server = fx.names("ServerScriptService");

    assert_eq!(
        refused("src/Workspace/Spawner.server.luau", "return 1\n").err(),
        "src/Workspace/Spawner.server.luau already exists; `rbx se FILE OLD NEW` edits it"
    );
    assert_eq!(
        fs::read_to_string(fx.path("src/Workspace/Spawner.server.luau")).unwrap(),
        SPAWNER_SOURCE
    );

    let bad = "src/ServerScriptService/Bad.server.luau";
    let syntax = refused(bad, "local ok = 1\nlocal x = )\n");
    assert_eq!(syntax.error.as_deref(), Some(STRUCTURED_FAILURE));
    assert_eq!(
        syntax.stdout,
        format!(
            "{bad}: syntax error, line 2: Expected identifier when parsing expression, got ')'\n2:\nlocal x = )\nnothing written\n"
        )
    );
    assert!(!fx.exists(bad));

    let deep = "src/ServerScriptService/Systems/Queue.luau";
    crate::daemon::TEST_DAEMON.set(Some(|_, _| Value::Null));
    let unread = refused(deep, "return {}\n");
    crate::daemon::TEST_DAEMON.set(None);
    assert_eq!(
        unread.err(),
        "ServerScriptService.Systems is not in the project files and could not be read from Studio alone; `rbx pl -s ServerScriptService` pulls the service: Renium daemon did not accept the command"
    );
    assert!(!fx.exists(deep) && !fx.exists("src/ServerScriptService/Systems"));
    assert_eq!(
        refused("src/Workspace/Lobby/Border/Edge.luau", "return {}\n").err(),
        "Border names 2 instances in the store; register with `rbx ba -x INDEX`"
    );
    assert!(!fx.exists("src/Workspace/Lobby/Border"));

    assert_eq!(
        refused("src/Workspace/Lobby.luau", "return {}\n").err(),
        "Workspace.Lobby already exists in the store as a Folder; remove it with `rbx br` or choose another name"
    );
    assert_eq!(
        refused("src/Workspace/Spawner.luau", "return {}\n").err(),
        "Workspace.Spawner already exists in the store as a Script; remove it with `rbx br` or choose another name"
    );
    assert!(!fx.exists("src/Workspace/Lobby.luau") && !fx.exists("src/Workspace/Spawner.luau"));

    assert_eq!(
        refused("src/ServerScriptService/Empty.luau", " \n").err(),
        "The new script's source from stdin is empty; name the file that holds it (rbx se FILE --new DRAFT)"
    );
    assert_eq!(
        refused("ServerScriptService.Rounds", "return 1\n").err(),
        "--new takes the path of a script file, whose ending says its class: src/ServerScriptService/Rounds.luau for a ModuleScript, src/ServerScriptService/Rounds.server.luau for a Script"
    );
    assert_eq!(
        refused("src/Loose.luau", "return 1\n").err(),
        "src/Loose.luau is not inside a service folder (src/ServerScriptService/Name.luau)"
    );
    assert_eq!(
        refused("notes/Loose.luau", "return 1\n").err(),
        "notes/Loose.luau is not under a source folder of the project; give a path such as src/ServerScriptService/Loose.luau"
    );
    let (paired, _) = script_edit(
        &fx,
        &[
            "--project",
            &project,
            "src/ServerScriptService/Pairs.luau",
            "--new",
            "a",
            "b",
        ],
        "return 1\n",
    );
    assert!(paired.err().contains("no OLD NEW pairs"));

    assert_eq!(fx.names("Workspace"), workspace);
    assert_eq!(fx.names("ServerScriptService"), server);
}

pub(super) fn studio_with_systems(operation: u16, parameters: &Value) -> Value {
    use rbx_dom_weak::{InstanceBuilder, WeakDom, types::Enum};
    assert_eq!(operation, crate::automation::op::LUAU);
    let code = parameters["code"].as_str().unwrap();
    crate::studio::automation::validate_luau_syntax(code).unwrap();
    let queue = InstanceBuilder::new("ModuleScript")
        .with_name("Queue")
        .with_property("Source", "return 'studio'\n");
    let systems = InstanceBuilder::new("Model")
        .with_name("Systems")
        .with_property("ModelStreamingMode", Enum::from_u32(2))
        .with_child(queue);
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let systems = dom.insert(dom.root_ref(), systems);
    let mut model = Vec::new();
    rbx_binary::to_writer(&mut model, &dom, &[systems]).unwrap();
    let (_, paths) = code.split_once("references = {{").unwrap();
    let (paths, _) = paths.split_once("}}, {").unwrap();
    let models = paths.split("}, {").map(|path| {
        if path == r#""ServerScriptService", "Systems""# {
            json!(base64::encode(&model))
        } else {
            json!(false)
        }
    });
    json!({"results": [models.collect::<Vec<_>>()]})
}

pub(super) fn classes(fx: &Fixture, service: &str) -> Vec<String> {
    let instances = fx.read_store(service).instances.into_iter();
    instances.map(|instance| instance.class_name).collect()
}

#[test]
fn a_new_script_gets_the_parents_that_no_store_holds() {
    let fx = Fixture::new("script-new-parents");
    let project = fx.path("renium.project.jsonc");
    for (service, file, ids, folder, held) in [
        (
            "StarterPlayer",
            "StarterPlayerScripts/Hud.client.luau",
            &["editor:2"][..],
            "",
            &["StarterPlayer", "StarterPlayerScripts", "LocalScript"][..],
        ),
        (
            "ServerScriptService",
            "Systems/Match/Queue.client.luau",
            &["editor:1", "editor:2", "editor:3"][..],
            ", in the new folder ServerScriptService.Systems",
            &["ServerScriptService", "Folder", "Folder", "LocalScript"][..],
        ),
    ] {
        let file = format!("src/{service}/{file}");
        let args = [file.as_str(), "--new", "--project", &project];
        let (created, pushed) = script_edit(&fx, &args, "return 1\n");
        assert_eq!(created.error, None, "{file}");
        assert_eq!(
            created.stdout,
            format!("{file}: new LocalScript, 1 line{folder}\npushed, verified\n")
        );
        let ids = ids.iter().map(|id| id.to_string()).collect();
        assert_eq!(pushed, [Pushed::Stored(format!("{service}.renium"), ids)]);
        assert_eq!(classes(&fx, service), held);
        assert_eq!(fs::read_to_string(fx.path(&file)).unwrap(), "return 1\n");
    }
    // A folder in another letter case is the one the project has, and a path
    // that starts with its service needs no source folder.
    let file = "ServerScriptService/systems/match/Late.luau";
    let args = [file, "--new", "--project", &project, "--no-push"];
    let (created, _) = script_edit(&fx, &args, "return 1\n");
    assert_eq!(
        created.stdout,
        "src/ServerScriptService/Systems/Match/Late.luau: new ModuleScript, 1 line\nnot pushed (--no-push)\n"
    );

    let draft = fx.path("draft.luau");
    fs::write(&draft, "\u{feff}return 'é'\n").unwrap();
    let file = "src/ServerScriptService/Drafted.luau";
    let args = [file, "--project", &project, "--new", &draft, "--no-push"];
    let (created, pushed) = script_edit(&fx, &args, "");
    assert_eq!(
        (created.error, pushed.len()),
        (None, 0),
        "{}",
        created.stdout
    );
    assert_eq!(fs::read_to_string(fx.path(file)).unwrap(), "return 'é'\n");
}

#[test]
fn an_edit_changes_the_one_script_its_target_names() {
    let fx = Fixture::new("script-edit-target");
    let project = fx.path("renium.project.jsonc");
    let mut store = replicated_document();
    for id in ["twin-a", "twin-b"] {
        store.instances.push(script(id, "Twin", "ModuleScript", 1));
    }
    fx.write_store("ReplicatedStorage", &store);
    fx.write_source("ReplicatedStorage", 4, "return 1\n");
    fx.write_source("ReplicatedStorage", 5, "return 1\n");
    write_files(
        &fx,
        &[
            ("src/ReplicatedStorage/Shared/Made.luau", "return 1\n"),
            ("links/Logger.luau", "return 1\n"),
            ("links/Gone.luau", "return 1\n"),
        ],
    );
    let root = fx.path("");
    let link =
        |args: &str| fx.text(&[&args.split(' ').collect::<Vec<_>>(), &["-r", &root][..]].concat());
    let add = |args: &str| link(&format!("lka --service ReplicatedStorage {args}"));
    add("--id logger --source links/Logger.luau --path ReplicatedStorage.Shared.Logger").ok();
    add(r#"--id gone --source links/Gone.luau --path ["ReplicatedStorage","Shared","Gone"]"#).ok();
    link("lk").ok();
    fs::remove_file(fx.path("links/Gone.luau")).unwrap();
    let shared = "src/ReplicatedStorage/Shared";
    let both = "names 2 script";
    for (target, outcome) in [
        ("Twin", Err(both)),
        ("ReplicatedStorage.Shared.Twin", Err(both)),
        ("ReplicatedStorage.Shared.Twin[1]", Ok("Twin.luau")),
        ("ReplicatedStorage.Shared.Twin[2]", Ok("Twin_2.luau")),
        ("ReplicatedStorage.Shared.Twin[3]", Err("No script at")),
        ("Twin_2", Ok("Twin_2.luau")),
        ("ReplicatedStorage.Shared.Made", Ok("Made.luau")),
        (
            "Logger",
            Err("Logger.luau is a read-only copy of links/Logger.luau"),
        ),
        ("Gone", Err("copy of links/Gone.luau, which is missing")),
        ("Shared/Made.luau", Ok("Made.luau")),
        (
            "Mad",
            Err("nearest: src/ReplicatedStorage/Shared/Made.luau"),
        ),
    ] {
        let args = [target, "--project", &project, "return 1", "return 2"];
        let (edited, _) = script_edit(&fx, &args, "");
        match outcome {
            Ok(file) => {
                assert_eq!(edited.error, None, "{target}");
                let file = fx.path(&format!("{shared}/{file}"));
                assert_eq!(fs::read_to_string(&file).unwrap(), "return 2\n", "{target}");
                fs::write(file, "return 1\n").unwrap();
            }
            Err(refusal) => {
                let error = edited.error.unwrap_or_default();
                assert!(error.contains(refusal), "{target}: {error}");
            }
        }
    }
    let twins = format!("{shared}/Twin.luau {shared}/Twin_2.luau");
    let (refused, _) = script_edit(&fx, &["Twin", "--project", &project, "a", "b"], "");
    let refused = refused.err();
    assert!(twins.split(' ').all(|twin| refused.contains(twin)));

    fs::write(fx.path("links/Gone.luau"), "return 1\n").unwrap();
    for (args, refusal) in [
        (
            "--id a --source links/None.luau --path ReplicatedStorage.A",
            "links/None.luau does not exist in the project",
        ),
        (
            "--id a --source links/Gone.luau --path ReplicatedStorage.shared.A",
            "differs from ReplicatedStorage.Shared only in letter case",
        ),
        (
            "--id logger --source links/Gone.luau --path ReplicatedStorage.A",
            "Link logger copies links/Logger.luau, not links/Gone.luau",
        ),
    ] {
        let error = add(args).err();
        assert!(error.contains(refusal), "{error}");
    }
    let unknown = link("lk --link nope").err();
    assert_eq!(
        unknown,
        "No link is called nope; this project has logger, gone"
    );
    let warning = |applied: &Value| {
        applied["warnings"][0]
            .as_str()
            .unwrap_or_default()
            .to_string()
    };
    let copy = fx.path(&format!("{shared}/Logger.luau"));
    fs::remove_file(&copy).unwrap();
    fs::write(&copy, "return 'mine'\n").unwrap();
    let replaced = warning(&link("lk").ok());
    assert!(
        replaced.contains("`rbx rev --sync latest` brings them back"),
        "{replaced}"
    );
    assert_eq!(fs::read_to_string(&copy).unwrap(), "return 1\n");
    let store = fx.path("instances/ReplicatedStorage.renium");
    fx.text(&["br", "-f", &store, "ReplicatedStorage.Shared.Logger"])
        .ok();
    let deleted = warning(&link("lk").ok());
    let relink = "lka --id logger --path ReplicatedStorage.Shared.Logger";
    assert!(deleted.contains(&format!("`rbx {relink}`")), "{deleted}");
    assert!(!Path::new(&copy).exists());
    link(relink).ok();
    link("lk").ok();
    assert_eq!(fs::read_to_string(&copy).unwrap(), "return 1\n");
}

#[test]
fn links_that_are_up_to_date_are_neither_named_nor_written() {
    let fx = Fixture::new("links-up-to-date");
    let root = fx.path("");
    let run = |args: &[&str]| fx.json(&[args, &["-r", &root]].concat()).ok();
    let shared = "ReplicatedStorage.Shared";
    let folder = ["--link-folder", "links", "--id", "shared", "--path", shared];
    run(&[&["lkp", "--service", "ReplicatedStorage"], &folder[..]].concat());
    let copy = ["--id", "shared", "--path", "ReplicatedStorage.Copy"];
    run(&[&["lka", "--service", "ReplicatedStorage"], &copy[..]].concat());
    let first = run(&["lk"]);
    assert_ne!(first["changedPaths"], json!([]), "{first}");
    let store = fx.store("ReplicatedStorage");
    let held = || {
        let written = fs::metadata(&store).unwrap().modified().unwrap();
        (fs::read(&store).unwrap(), written)
    };
    let before = held();
    let again = run(&["lk"]);
    assert_eq!(again["processedTargets"], json!(2), "{again}");
    let changed = again["changedPaths"].as_array().map_or(0, Vec::len);
    assert_eq!(changed, 0, "{again}");
    assert!(held() == before);
}

/// A metadata file describes its instance by name, so it has to go where that
/// goes. Of two instances with the name it describes the first.
#[test]
fn a_metadata_file_goes_along_with_what_it_describes() {
    let fx = empty_folder("described-moves");
    let service = "src/ReplicatedStorage";
    let mut files = vec![
        (
            "renium.project.jsonc".to_string(),
            r#"{"tree": {}}"#.to_string(),
        ),
        (format!("{service}/Into/README.md"), "read me".to_string()),
    ];
    for name in [
        "A",
        "B",
        "C",
        "D",
        "E",
        "Into/Other",
        "Box/init",
        "Box/Lib/init",
        "Box/Lib/Deep",
        "Into/init",
        "Conf/init",
        "Nest/Mid/Keep/init",
        "Nest/Mid/Keep/Low",
        "Nest/Mid/Lost",
        "Old/init",
        "Old/Stay",
        "Old/Sub/init",
        "Old/Sub/Gone",
    ] {
        let text = match name {
            "Into/Other" => r#"{"id":"own","attributes":{"M":"Into/Other"}}"#.to_string(),
            "Conf/init" => r#"{"className":"Configuration"}"#.to_string(),
            _ => format!(r#"{{"attributes":{{"M":"{name}"}}}}"#),
        };
        files.push((format!("{service}/{name}.meta.json"), text));
        if !name.ends_with("init") {
            files.push((format!("{service}/{name}.luau"), format!("return '{name}'")));
        }
    }
    let files = files.iter().map(|(path, text)| (&**path, &**text));
    write_files(&fx, &files.collect::<Vec<_>>());
    let project = fx.path("renium.project.jsonc");
    let run = |words: &[&str]| fx.text(&[words, &["--project", &project]].concat());
    let held = || {
        let entries = walkdir::WalkDir::new(fx.path("src")).sort_by_file_name();
        let entries = entries.into_iter().map(|entry| entry.unwrap().into_path());
        let held = entries.filter(|path| path.is_file()).map(|path| {
            let name = path.strip_prefix(fx.path("src")).unwrap();
            let name = name.to_string_lossy().replace('\\', "/");
            let text = fs::read_to_string(&path).unwrap();
            match name.strip_suffix(".meta.json") {
                Some(name) => format!("{name}: {}", text.trim().replace('"', "")),
                None => name,
            }
        });
        held.collect::<Vec<_>>()
    };
    run(&["rn", "ReplicatedStorage.A", "A2"]).ok();
    run(&["mv", "ReplicatedStorage.B", "ReplicatedStorage.Into"]).ok();
    run(&["rm", "ReplicatedStorage.D"]).ok();
    run(&["cp", "ReplicatedStorage.E", "-n", "E2"]).ok();
    for name in ["E", "Into"] {
        let refused = run(&["rn", "ReplicatedStorage.C", name]).err();
        assert!(refused.contains("two in the same place"), "{refused}");
    }
    let ops = r#"{"ops":[
        {"op":"move","path":"ReplicatedStorage.Box.Lib","parent":"ReplicatedStorage"},
        {"op":"remove","path":"ReplicatedStorage.Box"},
        {"op":"clone","path":"ReplicatedStorage.Lib","name":"Lib2"},
        {"op":"rename","path":"ReplicatedStorage.Lib2.Deep","name":"Low"}
    ]}"#;
    run(&["ba", "--batch", ops]).ok();
    let ops = r#"{"ops":[
        {"op":"move","path":"ReplicatedStorage.Nest.Mid.Keep","parent":"ReplicatedStorage"},
        {"op":"remove","path":"ReplicatedStorage.Nest"},
        {"op":"remove","path":"ReplicatedStorage.Old.Sub"},
        {"op":"rename","path":"ReplicatedStorage.Old","name":"New"}
    ]}"#;
    run(&["ba", "--batch", ops]).ok();
    run(&["rn", "ReplicatedStorage.Into", "Out"]).ok();
    run(&["cp", "ReplicatedStorage.Out", "-n", "Too"]).ok();
    run(&["mv", "ReplicatedStorage.Out", "ServerStorage"]).ok();
    assert_eq!(
        run(&["rn", "ReplicatedStorage.Conf", "Set"]).err(),
        "ReplicatedStorage.Conf is defined in src/ReplicatedStorage/Conf/init.meta.json, not in the ReplicatedStorage store; change it there"
    );
    let expected = [
        "ReplicatedStorage/A2.luau",
        "ReplicatedStorage/A2: {attributes:{M:A}}",
        "ReplicatedStorage/C.luau",
        "ReplicatedStorage/C: {attributes:{M:C}}",
        "ReplicatedStorage/Conf/init: {className:Configuration}",
        "ReplicatedStorage/E.luau",
        "ReplicatedStorage/E: {attributes:{M:E}}",
        "ReplicatedStorage/E2.luau",
        "ReplicatedStorage/E2: {attributes:{M:E}}",
        "ReplicatedStorage/Keep/Low.luau",
        "ReplicatedStorage/Keep/Low: {attributes:{M:Nest/Mid/Keep/Low}}",
        "ReplicatedStorage/Keep/init: {attributes:{M:Nest/Mid/Keep/init}}",
        "ReplicatedStorage/Lib/Deep.luau",
        "ReplicatedStorage/Lib/Deep: {attributes:{M:Box/Lib/Deep}}",
        "ReplicatedStorage/Lib/init: {attributes:{M:Box/Lib/init}}",
        "ReplicatedStorage/Lib2/Low.luau",
        "ReplicatedStorage/Lib2/Low: {attributes:{M:Box/Lib/Deep}}",
        "ReplicatedStorage/Lib2/init: {attributes:{M:Box/Lib/init}}",
        "ReplicatedStorage/New/Stay.luau",
        "ReplicatedStorage/New/Stay: {attributes:{M:Old/Stay}}",
        "ReplicatedStorage/New/init: {attributes:{M:Old/init}}",
        "ReplicatedStorage/Too/B.luau",
        "ReplicatedStorage/Too/B: {attributes:{M:B}}",
        "ReplicatedStorage/Too/Other.luau",
        "ReplicatedStorage/Too/Other: {attributes:{M:Into/Other}}",
        "ReplicatedStorage/Too/init: {attributes:{M:Into/init}}",
        "ServerStorage/Out/B.luau",
        "ServerStorage/Out/B: {attributes:{M:B}}",
        "ServerStorage/Out/Other.luau",
        "ServerStorage/Out/Other: {id:own,attributes:{M:Into/Other}}",
        "ServerStorage/Out/README.md",
        "ServerStorage/Out/init: {attributes:{M:Into/init}}",
    ];
    assert_eq!(held(), expected);
}

#[test]
fn a_new_script_goes_under_the_parent_that_only_studio_has() {
    let fx = Fixture::new("script-new-studio-parent");
    let project = fx.path("renium.project.jsonc");
    let kept = fx.path("src/ServerScriptService/Systems/Queue.luau");
    fs::create_dir_all(fx.path("src/ServerScriptService/Systems")).unwrap();
    fs::write(&kept, "return 'local'\n").unwrap();
    let create = |file: &str| {
        let file = format!("src/ServerScriptService/Systems/{file}");
        let args = [file.as_str(), "--new", "--project", &project];
        script_edit(&fx, &args, "print(1)\n")
    };

    crate::daemon::TEST_DAEMON.set(Some(studio_with_systems));
    let (created, pushed) = create("Match.server.luau");
    let (taken, unpushed) = create("Queue.server.luau");
    crate::daemon::TEST_DAEMON.set(None);

    assert_eq!(created.error, None);
    let ids = vec!["editor:3".to_string()];
    let store = "ServerScriptService.renium".to_string();
    assert_eq!(pushed, [Pushed::Stored(store, ids)]);
    assert_eq!(
        fx.names("ServerScriptService"),
        ["ServerScriptService", "Systems", "Queue", "Match"]
    );
    assert_eq!(
        classes(&fx, "ServerScriptService"),
        ["ServerScriptService", "Model", "ModuleScript", "Script"]
    );
    let systems = &fx.read_store("ServerScriptService").instances[1];
    assert!(systems.properties.contains_key("ModelStreamingMode"));
    assert_eq!(fs::read_to_string(&kept).unwrap(), "return 'local'\n");
    assert_eq!(
        taken.err(),
        "ServerScriptService.Systems.Queue already exists in the store as a ModuleScript; remove it with `rbx br` or choose another name"
    );
    assert_eq!(unpushed, []);
}

/// A project places a part by Position and Orientation, of which Studio
/// keeps one CFrame.
#[test]
fn a_part_that_a_project_places_stands_there_in_the_build() {
    let fx = empty_folder("placed-parts");
    write_files(
        &fx,
        &[
            (
                "renium.project.jsonc",
                r#"{"schemaVersion": 1, "tree": {"Workspace": {
                    "Set": {"$className": "Part", "$properties": {"Position": [4, 5, 6], "Orientation": [0, 90, 0]}},
                    "Parts": {"$path": "src/parts"}
                }}}"#,
            ),
            (
                "src/parts/Told/init.meta.json",
                r#"{"className": "Part", "properties": {"Position": [1, 2, 3], "Orientation": [0, 0, 90]}}"#,
            ),
        ],
    );
    for (name, stands) in [
        (
            "Set",
            [4.0, 5.0, 6.0, 0.0, 0.0, 1.0, 0.0, 1.0, 0.0, -1.0, 0.0, 0.0],
        ),
        (
            "Told",
            [1.0, 2.0, 3.0, 0.0, -1.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0],
        ),
    ] {
        let part = built_instance(&fx, name, "CFrame");
        let held = part["props"]["CFrame"]["components"].as_array();
        let held = held.unwrap_or_else(|| panic!("{part}"));
        for (held, stands) in held.iter().zip(stands) {
            let apart = (held.as_f64().unwrap() - stands).abs();
            assert!(apart < 1e-6, "{name}: {part}");
        }
    }
}

/// What Live Sync and the background process keep of a project is no part of
/// it: Git sees it neither in a new project nor in one that was there.
#[test]
fn the_state_renium_keeps_of_a_project_is_not_in_git() {
    let fx = empty_folder("state-ignored");
    let root = fx.path("");
    let git = |args: &[&str]| {
        let mut command = crate::system::tools::git_command("git");
        let ran = command.args(["-C", &root]).args(args).output().unwrap();
        assert!(ran.status.success(), "{args:?}: {ran:?}");
        String::from_utf8(ran.stdout).unwrap()
    };
    git(&["init", "-q"]);
    write_files(&fx, &[("src/Workspace/Main.server.luau", "print(1)\n")]);
    fx.text(&["init", &root]).ok();
    let state = [
        (".renium/live-sync.json", "{}"),
        (".renium/daemon/log.txt", "x"),
        (".renium/reconcile/base.bin", "x"),
    ];
    write_files(&fx, &state);
    let seen = || git(&["status", "--porcelain", "--untracked-files=all"]);
    let of_state = |seen: &str| {
        (seen.lines())
            .filter(|line| line.contains(".renium/"))
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    let new = seen();
    assert!(new.contains("src/Workspace/Main.server.luau"), "{new}");
    assert_eq!(of_state(&new), ["?? .renium/.gitignore"]);
    // A project from before the folder had a .gitignore of its own.
    fs::write(fx.root.join(".renium/.gitignore"), "# mine\n").unwrap();
    assert_eq!(of_state(&seen()).len(), 1 + state.len());
    crate::project::version_control::ensure_renium_local_state_ignored(&fx.root).unwrap();
    assert_eq!(of_state(&seen()), ["?? .renium/.gitignore"]);
    let kept = fs::read_to_string(fx.root.join(".renium/.gitignore")).unwrap();
    assert!(kept.starts_with("# mine\n"), "{kept}");
}

/// `xp` tells of a file where it goes, by which rule of the project, and
/// which way a filter lets it.
#[test]
fn a_file_is_told_with_its_rule_and_the_ways_it_goes() {
    let fx = Fixture::new("explain-path");
    let mapped = mapped_project(&fx);
    let told = |path: &str| fx.json(&["xp", path, "--project", &mapped]).ok();
    let script = told("src/server/Main.server.luau");
    assert_eq!(
        (&script["owned"], &script["matches"], &script["stagedPaths"]),
        (
            &json!(true),
            &json!([{"kind": "tree", "source": "src/server", "target": "ServerScriptService"}]),
            &json!(["ServerScriptService/Main.server.luau"]),
        )
    );
    let text = told("src/server/boot.server.txt");
    let rule = &text["matches"][1];
    assert_eq!(
        (&rule["kind"], &rule["use"], &rule["selected"]),
        (&json!("syncRule"), &json!("serverScript"), &json!(true))
    );
    assert_eq!(rule["targetName"], json!("boot"));
    let ignored = told("src/generated/skip.json");
    assert_eq!(
        [&ignored["ignored"], &ignored["owned"]],
        [&json!(true), &json!(false)]
    );
    let shared = told("shared/Util.luau");
    assert_eq!(
        shared["matches"],
        json!([{"kind": "mount", "ownership": "read-only", "source": "shared", "target": "ReplicatedStorage.Shared"}])
    );
    let way = &shared["filterCandidates"][0];
    assert_eq!(
        [&way["path"], &way["filesToStudio"], &way["studioToFiles"]],
        ["ReplicatedStorage/Shared/Util", "ignore", "include"]
    );
    assert_eq!(way["matchingFilters"][0]["class"], json!("ModuleScript"));
}

/// A data file that the project turns into a module is found, read, built and
/// explained as one, and none of that touches the files.
#[test]
fn a_data_file_turned_into_a_module_is_found_like_any_script() {
    let fx = empty_folder("adapted");
    let project = r#"{"schemaVersion": 1, "sourceRoot": "src", "adapters": [
        {"source": "data/rate.json", "target": "ServerScriptService.Rate", "generated": true}]}"#;
    let files = [
        ("renium.project.jsonc", project),
        ("data/rate.json", r#"{"speed": 31}"#),
        ("src/ServerScriptService/Main.server.luau", "return 1\n"),
    ];
    write_files(&fx, &files);
    let (root, file) = (fx.path(""), fx.path("renium.project.jsonc"));
    let place = fx.path("built.rbxl");
    let round = || {
        for read in [
            &["f", "Rate", "-r", &root][..],
            &["tr", "ServerScriptService", "-r", &root],
            &["in", "ServerScriptService", "Rate", "-r", &root],
        ] {
            let told = fx.json(read).ok().to_string();
            assert!(
                told.contains("Rate") && told.contains("ModuleScript"),
                "{read:?}: {told}"
            );
        }
        let explained = fx.json(&["xp", "data/rate.json", "--project", &file]).ok();
        assert_eq!(
            explained["matches"][0]["kind"],
            json!("adapter"),
            "{explained}"
        );
        let valid = fx.json(&["pv", "--project", &file]).ok();
        assert_eq!(valid["adapters"], json!(1));
        fx.text(&["bep", "-r", &root, "-o", &place]).ok();
        let built = fx.json(&["q", &place, "-n", "Rate", "--props", "Source"]);
        let built = built.ok()["matches"][0]["props"]["Source"].to_string();
        assert!(built.contains("speed") && built.contains("31"), "{built}");
    };
    round();
    round();
    for (path, text) in files {
        assert_eq!(fs::read_to_string(fx.root.join(path)).unwrap(), text);
    }
}

/// What changes below a folder mounted into a service goes into the folder,
/// unless it is mounted to be read only; a project of nothing else builds.
#[test]
fn a_mounted_folder_takes_what_changed_where_it_may() {
    let fx = empty_folder("mounts");
    let (lib, place) = ("lib/Tool.luau", fx.path("built.rbxl"));
    let project = |ownership: &str, text: &str| {
        let mount =
            json!({"source": "lib", "target": "ReplicatedStorage.Lib", "ownership": ownership});
        let project = json!({"schemaVersion": 1, "mounts": [mount]}).to_string();
        write_files(&fx, &[("renium.project.jsonc", &project), (lib, text)]);
    };
    let held = || fs::read_to_string(fx.root.join(lib)).unwrap();
    project("exclusive", "return 2\n");
    fx.text(&["bep", "-r", &fx.path(""), "-o", &place]).ok();
    let built = fx.json(&["q", &place, "-n", "Tool", "--props", "Source"]);
    let built = built.ok();
    assert_eq!(
        built["matches"][0]["props"]["Source"],
        json!("return 2\n"),
        "{built}"
    );
    let file = fx.path("renium.project.jsonc");
    let taken = || fx.text(&["syncback", &file, "-i", &place, "-y"]);
    project("read-only", "return 1\n");
    let told = taken();
    assert_eq!(held(), "return 1\n");
    let told = format!("{} {} {:?}", told.stdout, told.value, told.error);
    assert!(
        told.contains("ReplicatedStorage.Lib, which renium.project.jsonc mounts read-only"),
        "{told}"
    );
    project("exclusive", "return 1\n");
    taken().ok();
    assert_eq!(held(), "return 2\n");
}

/// Only the files that took a value of the store count as written back.
#[test]
fn adapters_write_back_only_what_was_changed() {
    let fx = empty_folder("adapter-syncback");
    let adapters = ["one", "two"].map(|name| {
        json!({
            "source": format!("data/{name}.txt"),
            "target": format!("ReplicatedStorage.{name}"),
            "format": "txt",
            "direction": "two-way",
        })
    });
    let project = json!({"schemaVersion": 1, "adapters": adapters}).to_string();
    write_files(
        &fx,
        &[
            ("renium.project.jsonc", project.as_str()),
            ("data/one.txt", "one"),
            ("data/two.txt", "two"),
        ],
    );
    let root = fx.path("");
    let run = |args: &[&str]| fx.json(&[args, &["--project", &root]].concat()).ok();
    run(&["ad", "build"]);
    let changed = || run(&["ad", "syncback"])["changed"].clone();
    assert_eq!(changed(), 0);
    let value = ["-p", "Value", "--str", "zwei"];
    run(&[&["bs", "ReplicatedStorage", "two"][..], &value].concat());
    assert_eq!([changed(), changed()], [1, 0]);
    let text = |name: &str| fs::read_to_string(fx.path(&format!("data/{name}.txt"))).unwrap();
    assert_eq!([text("one"), text("two")], ["one", "zwei"]);
}

#[test]
fn a_syncback_writes_a_color_as_it_stood_and_scripts_into_the_project_inside() {
    let fx = empty_folder("rojo-syncback-inside");
    let place = r#"<roblox version="4">
<Item class="Lighting" referent="1"><Properties><string name="Name">Lighting</string>
<Color3 name="OutdoorAmbient"><R>0</R><G>0.5019608</G><B>1</B></Color3></Properties></Item>
<Item class="ReplicatedStorage" referent="4"><Properties><string name="Name">ReplicatedStorage</string></Properties>
<Item class="Folder" referent="5"><Properties><string name="Name">Kit</string></Properties>
<Item class="ModuleScript" referent="6"><Properties><string name="Name">A</string>
<ProtectedString name="Source">return 2</ProtectedString></Properties></Item>
<Item class="ModuleScript" referent="7"><Properties><string name="Name">New</string>
<ProtectedString name="Source">return 3</ProtectedString></Properties></Item></Item></Item>
</roblox>"#;
    let project = r##"{"name": "Place", "tree": {"$className": "DataModel",
  "Lighting": {"$properties": {"OutdoorAmbient": "#40404a"}},
  "ReplicatedStorage": {"Kit": {"$path": "lib"}}}}"##;
    write_files(
        &fx,
        &[
            ("default.project.json", project),
            (
                "lib/default.project.json",
                r#"{"name": "Kit", "tree": {"$path": "source"}}"#,
            ),
            ("lib/source/A.luau", "return 1"),
            ("Place.rbxlx", place),
        ],
    );
    let (file, input) = (fx.path("default.project.json"), fx.path("Place.rbxlx"));
    fx.text(&["syncback", &file, "-i", &input, "-y"]).ok();
    let read = |file: &str| fs::read_to_string(fx.path(file)).unwrap();
    assert_eq!(read("lib/source/A.luau"), "return 2");
    assert_eq!(read("lib/source/New.luau"), "return 3");
    assert!(read("default.project.json").contains(r##""#0080ff""##));
}

#[test]
fn a_store_is_built_at_the_place_a_project_mounts_it() {
    let fx = empty_folder("store-mounted");
    let held =
        |id: &str, name: &str, class: &str, parent| settings_instance(id, name, class, parent);
    let mut holder = held("holder", "Holder", "ObjectValue", Some(0));
    let handle = json!({"_type": "Ref", "settingsId": "handle", "pathSegments": ["Made", "Handle"], "pathOrdinals": [1, 1]});
    holder.properties.insert("Value".into(), handle);
    let one = settings_document(vec![
        held("made", "Made", "Model", None),
        holder,
        held("handle", "Handle", "Part", Some(0)),
    ]);
    fs::create_dir(fx.root.join("kits")).unwrap();
    one.write_file(&fx.root.join("kits/one.renium")).unwrap();
    let project = r#"{"schemaVersion": 1, "mounts": [
        {"source": "kits/one.renium", "target": "ReplicatedStorage.Kit"}
    ]}"#;
    write_files(&fx, &[("renium.project.jsonc", project)]);
    assert_eq!(
        built_instance(&fx, "Handle", "Name")["path"],
        json!(["ReplicatedStorage", "Kit", "Handle"])
    );
    let target = place_reference_target(
        &fx.root.join("built.rbxl"),
        "ReplicatedStorage.Kit.Holder",
        "Value",
    );
    assert_eq!(target.as_deref(), Some("ReplicatedStorage.Kit.Handle"));
}

#[test]
fn a_path_is_explained_with_the_filters_that_hold_it_back() {
    let fx = Fixture::new("explained");
    let filters = r#"{"schemaVersion": 1, "filters": [
        {"class": "Script", "direction": "studio-to-files"},
        {"isA": "LuaSourceContainer", "property": "Source", "direction": "files-to-studio"},
        {"name": "Nobody"}
    ]}"#;
    write_files(&fx, &[("renium.project.jsonc", filters)]);
    let script = fx.source_path("Workspace", 5);
    let project = fx.path("renium.project.jsonc");
    let told = fx
        .json(&["xp", &script.to_string_lossy(), "--project", &project])
        .ok();
    let of_script = &told["filterCandidates"][0];
    assert_eq!(
        (&of_script["path"], &of_script["id"]),
        (&json!("Workspace/Spawner"), &json!("spawner")),
        "{told}"
    );
    assert_eq!(of_script["filesToStudio"], "include");
    assert_eq!(of_script["studioToFiles"], "ignore");
    assert_eq!(
        of_script["fieldFilters"]["property:Source"],
        json!({"filesToStudio": "ignore", "studioToFiles": "ignore"})
    );
    let by = told["filters"].as_array().unwrap().iter();
    assert_eq!(by.map(|rule| &rule["index"]).collect::<Vec<_>>(), [0, 1]);

    // What describes a script stands for it.
    let described = fx.path("src/Workspace/Spawner.meta.json");
    fs::write(&described, r#"{"ignoreUnknownInstances": true}"#).unwrap();
    let told = fx.json(&["xp", &described, "--project", &project]).ok();
    assert_eq!(
        told["filterCandidates"][0]["path"], "Workspace/Spawner",
        "{told}"
    );
}

/// The values typed in the panel of the editor come in one file.
#[test]
fn values_set_together_go_into_the_file_that_makes_their_instance() {
    let fx = empty_folder("batch-mapped");
    write_files(
        &fx,
        &[
            (
                "default.project.json",
                r#"{"name": "doors", "tree": {"$className": "DataModel", "ReplicatedStorage": {"Door": {"$path": "door.model.json"}}}}"#,
            ),
            (
                "door.model.json",
                r#"{"className": "Part", "properties": {"Transparency": 0.5}}"#,
            ),
            (
                "batch.json",
                r#"[{"service": "ReplicatedStorage", "className": "Part", "pathSegments": ["ReplicatedStorage", "Door"],
                    "property": "Transparency", "value": 0.25}]"#,
            ),
        ],
    );
    let (root, batch) = (fx.path(""), fx.path("batch.json"));
    let told = fx
        .json(&[
            "bytecode-apply-property-batch",
            "--project-root",
            &root,
            "--input",
            &batch,
        ])
        .ok();
    assert_eq!(told["applied"], 1, "{told}");
    let changed = told["changedPaths"].as_array().unwrap();
    assert!(changed.contains(&json!("<root>/door.model.json")), "{told}");
    let door = fs::read_to_string(fx.path("door.model.json")).unwrap();
    assert!(door.contains("0.25"), "{door}");
}

/// A model file keeps how it writes its keys, for what is new in it too.
#[test]
fn what_studio_adds_to_a_model_is_written_as_the_rest_of_it() {
    let fx = empty_folder("model-keys");
    write_files(
        &fx,
        &[
            (
                "renium.project.jsonc",
                r#"{"schemaVersion": 1, "tree": {"ReplicatedStorage": {"Shared": {"$path": "shared"}}},
                    "syncRules": [{"pattern": "**/*.model.json", "suffix": ".model.json", "use": "model-json"}]}"#,
            ),
            (
                "shared/Door.model.json",
                r#"{"ClassName": "Folder", "Children": [
                    {"Name": "Leaf", "ClassName": "Folder"},
                    {"Name": "Of", "ClassName": "ObjectValue"}]}"#,
            ),
        ],
    );
    let (root, place) = (fx.path(""), fx.path("keys.rbxlx"));
    fx.json(&["bep", "-r", &root, "-o", &place]).ok();
    let built = fs::read_to_string(&place).unwrap();
    let at = built.find(">Leaf<").unwrap();
    let item = built[..at].rfind("<Item ").unwrap();
    let knob = r#"<Item class="Folder" referent="KNOB"><Properties><string name="Name">Knob</string></Properties></Item>"#;
    let to = r#"<string name="Name">Of</string>"#;
    assert_eq!(built.matches(to).count(), 1, "{built}");
    let edited = format!("{}{knob}{}", &built[..item], &built[item..]);
    let edited = edited.replace(to, &format!(r#"{to}<Ref name="Value">KNOB</Ref>"#));
    fs::write(&place, edited).unwrap();
    fx.json(&["pi", &place, "-r", &root, "--replace-local"])
        .ok();
    let door: Value =
        serde_json::from_str(&fs::read_to_string(fx.path("shared/Door.model.json")).unwrap())
            .unwrap();
    let children = door["Children"].as_array().unwrap();
    let named = |name: &str| {
        let named = children.iter().find(|one| one["Name"] == name);
        named.unwrap_or_else(|| panic!("{name}: {door}"))
    };
    assert_eq!(named("Knob")["ClassName"], "Folder", "{door}");
    assert!(named("Of").get("Properties").is_some(), "{door}");
    // A copy of the file refers to its own.
    fs::copy(
        fx.path("shared/Door.model.json"),
        fx.path("shared/Gate.model.json"),
    )
    .unwrap();
    let again = fx.path("again.rbxl");
    fx.json(&["bep", "-r", &root, "-o", &again]).ok();
    for model in ["Door", "Gate"] {
        let at = format!("ReplicatedStorage.Shared.{model}");
        let target = place_reference_target(Path::new(&again), &format!("{at}.Of"), "Value");
        assert_eq!(target, Some(format!("{at}.Knob")), "{door}");
    }
}

#[test]
fn sounds_are_told_as_loud_as_they_play_and_why_one_is_not_heard() {
    use crate::tests::web::Web;
    if !crate::tests::support::runs_for_a_new_user(
        "tests::offline::project::sounds_are_told_as_loud_as_they_play_and_why_one_is_not_heard",
    ) {
        return;
    }
    let turn = std::f64::consts::TAU / 48.0;
    let wave = (0..48_000).map(|at| [(0.1 * (turn * f64::from(at)).sin()) as f32; 2]);
    let tone = crate::studio::sound::tests::wav(&wave.collect::<Vec<_>>());
    let fx = empty_folder("sounds-heard");
    write_files(
        &fx,
        &[
            ("renium.project.jsonc", r#"{"schemaVersion": 1}"#),
            (
                "Sounds.luau",
                "return { Horn = 11, Door = \"rbxassetid://1000904\" }\n",
            ),
        ],
    );
    fs::write(fx.path("tone.wav"), &tone).unwrap();
    let sound = |id: &str, name: &str, parent, asset: u32, volume: f64| {
        let mut sound = settings_instance(id, name, "Sound", Some(parent));
        let content = json!(format!("rbxassetid://{asset}"));
        sound.properties.insert("AudioContent".into(), content);
        sound.properties.insert("Volume".into(), json!(volume));
        sound
    };
    let mut group = settings_instance("effects", "Effects", "SoundGroup", Some(0));
    group.properties.insert("Volume".into(), json!(0.5));
    let mut boss = sound("boss", "Boss", 0, 1_000_904, 0.5);
    boss.properties.insert(
        "SoundGroup".into(),
        json!({"_type": "Ref", "settingsId": "effects", "pathSegments": ["SoundService", "Effects"], "pathOrdinals": [1, 1]}),
    );
    fs::create_dir_all(fx.path("instances")).unwrap();
    fx.write_store(
        "SoundService",
        &settings_document(vec![
            settings_instance("root", "SoundService", "SoundService", None),
            group,
            sound("step", "Step", 1, 904, 1.0),
            boss,
            sound("gone", "Gone", 0, 999, 1.0),
            sound("anns", "Anns", 0, 908, 1.0),
        ]),
    );
    // SAFETY: the test has this process to itself, and no other thread runs yet.
    unsafe { std::env::set_var(crate::cloud::DEFAULT_KEY_ENV, "the-key") };
    let _web = Web::saying(move |asked| {
        let (site, rest) = asked.address.split_once('/')?;
        let id = rest.rsplit(['/', '=']).next();
        Some(match (site, id) {
            ("files.rbxcdn.com", _) => tone.as_slice().into(),
            ("assetdelivery.roblox.com", Some("904")) => tone.as_slice().into(),
            ("assetdelivery.roblox.com", _) => (401, json!({})).into(),
            (_, Some("1000904")) => json!({ "location": "https://files.rbxcdn.com/twelve" }).into(),
            _ => return None,
        })
    });
    let project = fx.path("renium.project.jsonc");
    let heard = |what: &str| fx.json(&["rf", what, "--project", &project]).ok();
    let told = heard("SoundService");
    let sounds = told["sounds"].as_array().unwrap().iter();
    let mut sounds = sounds.filter_map(Value::as_str).collect::<Vec<_>>();
    sounds.sort_unstable();
    assert_eq!(sounds.len(), 2, "{told}");
    assert!(
        sounds[0].starts_with("SoundService.Boss: 1 s, ") && sounds[0].ends_with("peak -32 dB"),
        "{told}"
    );
    assert!(
        sounds[1].starts_with("SoundService.Effects.Step: 1 s, ")
            && sounds[1].ends_with("peak -20 dB"),
        "{told}"
    );
    let wrong = told["soundsWrong"].to_string();
    for part in [
        "SoundService.Effects: its volume and effects do not reach Step",
        "SoundService.Gone: Roblox has no asset 999",
    ] {
        assert!(wrong.contains(part), "{told}");
    }
    let private = told["notPublic"].to_string();
    assert!(
        private.contains("SoundService.Anns") && private.contains("Studio X"),
        "{told}"
    );
    let of_script = heard(&fx.path("Sounds.luau"))["sounds"].to_string();
    assert!(
        of_script.contains("1000904 \\\"Punch\\\": 1 s, "),
        "{of_script}"
    );
    let of_file = heard(&fx.path("tone.wav"))["sounds"].to_string();
    assert!(of_file.contains("tone.wav: 1 s, "), "{of_file}");
    let nothing = fx.json(&["rf", "ReplicatedStorage", "--project", &project]);
    assert!(nothing.error.is_some(), "{}", nothing.value);
}

#[test]
fn scripts_another_command_wrote_are_pushed_by_their_files() {
    let fx = Fixture::new("push-files");
    let file = fx.source_path("ReplicatedStorage", 2);
    let push = || crate::automation::script_edit::push_files(&fx.root, std::slice::from_ref(&file));
    crate::daemon::TEST_DAEMON.set(Some(|operation, asked| {
        assert_eq!(operation, crate::automation::op::PUSH);
        let named = asked["changedPaths"].to_string().contains("Config.luau");
        json!({ "ok": true, "verified": named })
    }));
    let pushed = push().unwrap();
    assert_eq!(pushed["verified"], true, "{pushed}");
    crate::daemon::TEST_DAEMON.set(Some(
        |_, _| json!({ "ok": false, "error": "Both changed it", "conflicts": ["Config"], "next": "Decide." }),
    ));
    let refused = format!("{:#}", push().unwrap_err());
    assert!(
        refused.contains("the push failed") && refused.contains("Both changed it: Config. Decide."),
        "{refused}"
    );
    crate::daemon::TEST_DAEMON.set(None);
}
