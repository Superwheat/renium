//! The commands that place, move and detach linked copies and packages.

use super::*;

fn linked_project(tag: &str) -> Fixture {
    let fx = Fixture::new(tag);
    crate::tests::support::write_packed_link_project(&fx.root);
    fx
}

fn json_file(fx: &Fixture, name: &str) -> Value {
    serde_json::from_slice(&fs::read(fx.root.join(name)).unwrap()).unwrap()
}

/// A link target that goes elsewhere takes what the lock knows of it along.
#[test]
fn a_link_target_moves_with_what_the_lock_knows_of_it() {
    let fx = linked_project("link-moves");
    let root = fx.path("");
    let moved = |more: &[&str]| fx.text(&[&["lkm", "-r", &root], more].concat());
    fx.text(&["lk", "-r", &root]).ok();
    let locked = || {
        let lock = json_file(&fx, ".renium/link.lock.json");
        let targets = lock["entries"]["shared"]["targets"].as_object().cloned();
        let keys = targets.unwrap_or_else(|| panic!("{lock}"));
        keys.into_iter()
            .map(|(key, held)| (key.contains("Moved"), held))
            .collect::<Vec<_>>()
    };
    let before = locked();
    assert!(before.len() == 1 && !before[0].0, "{before:?}");

    let (from, to) = ("ReplicatedStorage.Shared", "ReplicatedStorage.Kit.Moved");
    for (options, said) in [
        (
            ["--old-path", "ReplicatedStorage.None", "--new-path", to],
            "ReplicatedStorage.None is not a renium-link target; nothing to move.",
        ),
        (
            ["--old-path", to, "--new-path", from],
            "ReplicatedStorage.Shared is already a renium-link target owned by link shared.",
        ),
    ] {
        let manifest = json_file(&fx, "renium-link.json");
        assert_eq!(moved(&options).err(), said);
        assert_eq!(json_file(&fx, "renium-link.json"), manifest);
    }
    let edit = |command: &[&str]| fx.text(&[command, &["-r", &root]].concat());
    let store = fx.store_arg("ReplicatedStorage");
    let folder = ["ba", "-f", &store, "-n", "Kit", "-c", "Folder"];
    fx.text(&folder).ok();
    // A copy goes elsewhere itself, with what was written into it, and `lk`
    // follows.
    let manifest = json_file(&fx, "renium-link.json");
    let refused = moved(&["--old-path", from, "--new-path", to]).err();
    let said = "The copy of shared still stands at ReplicatedStorage.Shared. Move it with `rbx mv --override-packages`";
    assert!(refused.starts_with(said), "{refused}");
    assert_eq!(json_file(&fx, "renium-link.json"), manifest);
    let own = "--override-packages";
    edit(&["mv", from, "ReplicatedStorage.Kit", own]).ok();
    edit(&["lk"]).ok();
    let target = || json_file(&fx, "renium-link.json")["links"][0]["targets"].clone();
    assert_eq!(
        target()[0]["path"],
        json!(["ReplicatedStorage", "Kit", "Shared"]),
        "{}",
        target()
    );
    edit(&[
        "mv",
        "ReplicatedStorage.Kit.Shared",
        "ReplicatedStorage",
        own,
    ])
    .ok();
    edit(&["rn", from, "Moved", own]).ok();
    let told = moved(&[
        "--old-service",
        "ReplicatedStorage",
        "--old-path",
        r#"["Kit","Shared"]"#,
        "--new-service",
        "ReplicatedStorage",
        "--new-path",
        "Moved",
    ])
    .ok();
    assert_eq!(told["links"], json!(["shared"]));
    assert_eq!(target().as_array().unwrap().len(), 1, "{}", target());
    assert!(target().to_string().contains("Moved"), "{}", target());
    let after = locked();
    assert!(after.len() == 1 && after[0].0, "{after:?}");
    let held = || {
        let store = fx.read_store("ReplicatedStorage");
        ["Shared", "Moved", "Util"].map(|name| {
            store
                .instances
                .iter()
                .filter(|one| one.name == name)
                .count()
        })
    };
    edit(&["lk"]).ok();
    assert_eq!(held(), [0, 1, 1]);
    assert!(edit(&["lk", "--check"]).ok()["drift"].is_null());

    // Where none stands any more the next `lk` writes one, and keeps the link.
    let gone = |copy: &str| edit(&["rm", copy, own]).ok();
    gone("ReplicatedStorage.Moved");
    moved(&["--old-path", "ReplicatedStorage.Moved", "--new-path", to]).ok();
    edit(&["lk"]).ok();
    assert_eq!(held(), [0, 1, 1]);
    assert_eq!(json_file(&fx, "renium-link.json")["broken"], json!([]));
    gone(to);
    moved(&["--old-path", to, "--new-path", from]).ok();

    // Of several with one name the ordinals say which.
    let second = ["--old-path", from, "--new-path", to, "--new-ords", "[1,2]"];
    moved(&second).ok();
    let ordinals = || target()[0]["ords"].clone();
    assert_eq!(ordinals(), json!([1, 2]));
    let first = moved(&["--old-path", to, "--new-path", from]).err();
    assert!(first.ends_with("nothing to move."), "{first}");
    let third = [
        "--old-path",
        to,
        "--old-ords",
        "[1,2]",
        "--new-path",
        to,
        "--new-ords",
        "[1,3]",
    ];
    moved(&third).ok();
    assert_eq!(ordinals(), json!([1, 3]));
}

#[test]
fn what_was_packed_keeps_its_link_under_another_name() {
    let fx = Fixture::new("link-packed-rename");
    let root = fx.path("");
    let edit = |command: &[&str]| fx.text(&[command, &["-r", &root]].concat()).ok();
    let store = fx.store_arg("ReplicatedStorage");
    fx.text(&["ba", "-f", &store, "-n", "Kit", "-c", "Folder"])
        .ok();
    let pack = ["lkp", "--link-folder", "links", "--id", "kit", "--path"];
    edit(&[&pack[..], &["ReplicatedStorage.Kit"]].concat());
    let own = "--override-packages";
    edit(&["rn", "ReplicatedStorage.Kit", "Tools", own]);
    edit(&["lk"]);
    let links = json_file(&fx, "renium-link.json");
    let target = &links["links"][0]["targets"][0]["path"];
    assert_eq!(*target, json!(["ReplicatedStorage", "Tools"]), "{links}");
    assert_eq!(links["broken"], json!([]));
}

/// One copy of a link comes off alone and stays as the project's own; with
/// `--remove` the link forgets it too.
#[test]
fn a_linked_copy_comes_off_its_link_and_stays() {
    let fx = linked_project("link-breaks");
    let root = fx.path("");
    let mut manifest = json_file(&fx, "renium-link.json");
    let second = json!({"service": "ReplicatedStorage", "path": ["ReplicatedStorage", "Second"]});
    let targets = manifest["links"][0]["targets"].as_array_mut().unwrap();
    targets.push(second);
    fs::write(fx.root.join("renium-link.json"), manifest.to_string()).unwrap();
    fx.text(&["lk", "-r", &root]).ok();
    let store = fx.store_arg("ReplicatedStorage");
    let edit = |copy: &str| {
        let edit = ["bs", "-f", &store, copy, "-p", "@Own=true"];
        fx.text(&edit).error
    };
    let is_linked = |copy: &str| edit(copy).is_some_and(|why| why.contains("read-only link"));
    assert!(is_linked("Shared") && is_linked("Second"));

    let broken = |more: &[&str]| fx.text(&[&["lkb", "-r", &root], more].concat());
    for (more, said) in [
        (&[][..], "Say which: --link ID for every target of a link"),
        (
            &["--path", "ReplicatedStorage.None"],
            "ReplicatedStorage.None is not a renium-link target; nothing to break.",
        ),
        (&["--link", "nope"], "nope"),
    ] {
        let refused = broken(more).err();
        assert!(refused.contains(said), "{refused}");
    }
    broken(&["--path", "ReplicatedStorage.Second"]).ok();
    let manifest = json_file(&fx, "renium-link.json");
    assert_eq!(manifest["broken"].as_array().unwrap().len(), 1);
    assert_eq!(
        manifest["links"][0]["targets"].as_array().unwrap().len(),
        2,
        "the link still knows the copy, to take it back"
    );
    assert!(is_linked("Shared"));
    assert_eq!(edit("Second"), None);
    fx.text(&["lk", "-r", &root]).ok();
    let document = fx.read_store("ReplicatedStorage");
    let second = (document.instances.iter()).find(|one| one.name == "Second");
    assert_eq!(second.unwrap().attributes["Own"], json!(true));

    broken(&["--link", "shared", "--remove"]).ok();
    assert!(!fx.root.join("renium-link.json").exists());
    assert_eq!(edit("Shared"), None);
    let document = fx.read_store("ReplicatedStorage");
    let scripts = document.instances.iter().filter(|one| one.name == "Util");
    assert_eq!(scripts.count(), 2, "both copies stay whole");
}

/// The packages of each realm come from the folder and go to the place that
/// the options name, and out again once their folder is gone.
#[test]
fn packages_of_every_realm_go_where_the_options_say() {
    let fx = Fixture::new("wally-options");
    let root = fx.path("");
    let wally = |more: &[&str]| {
        let line = [
            "wally",
            "-r",
            &root,
            "--skip-install",
            "--manifest",
            "sub/wally.toml",
        ];
        fx.text(&[&line[..], more].concat())
    };
    assert!(wally(&[]).err().contains("No Wally manifest found at"));
    fs::create_dir_all(fx.root.join("sub")).unwrap();
    fs::write(
        fx.root.join("sub/wally.toml"),
        "[package]\nname = \"a/game\"\nversion = \"0.1.0\"\nregistry = \"https://github.com/UpliftGames/wally-index\"\nrealm = \"shared\"\n",
    )
    .unwrap();
    assert!(
        wally(&[])
            .err()
            .contains("Wally packages directory was not found at")
    );
    for folder in ["ours", "servers", "developers"] {
        let index = fx.root.join(folder).join("_Index/a_lib@1.0.0/lib");
        fs::create_dir_all(&index).unwrap();
        fs::write(index.join("init.lua"), format!("return '{folder}'")).unwrap();
        let link = r#"return require(script.Parent._Index["a_lib@1.0.0"]["lib"])"#;
        fs::write(fx.root.join(folder).join("Lib.lua"), link).unwrap();
    }
    let options = [
        "--packages-dir=ours",
        "--target-service=ReplicatedFirst",
        "--target-name=Libs",
        "--server-packages-dir=servers",
        "--server-target-service=ServerScriptService",
        "--server-target-name=ServerLibs",
        "--dev-packages-dir=developers",
        "--dev-target-service=ServerStorage",
        "--dev-target-name=DevLibs",
    ];
    let places = [
        ("ReplicatedFirst", "Libs", "ours"),
        ("ServerScriptService", "ServerLibs", "servers"),
        ("ServerStorage", "DevLibs", "developers"),
    ];
    let holds = |(service, name, folder): (&str, &str, &str)| {
        let init = format!("src/{service}/{name}/_Index/a_lib@1.0.0/lib");
        let found = ["init.lua", "init.luau"].map(|file| fx.root.join(&init).join(file));
        let found = found
            .into_iter()
            .chain([fx.root.join(format!("{init}.lua"))]);
        found
            .filter_map(|file| fs::read_to_string(file).ok())
            .any(|text| text == format!("return '{folder}'"))
    };
    let first = wally(&[&options[..], &["--realms", "shared,server"]].concat()).ok();
    assert_eq!(first["added"], "a/lib 1.0.0", "{first}");
    for left_out in ["updated", "removed", "changedPaths"] {
        assert_eq!(first.get(left_out), None, "{first}");
    }
    assert_eq!(places.map(holds), [true, true, false]);
    assert_eq!(first["processedPathCount"], 4, "{first}");
    wally(&options).ok();
    assert_eq!(places.map(holds), [true; 3]);
    for (service, name, _) in places {
        let document = fx.read_store(service);
        let named = document.instances.iter().filter(|one| one.name == name);
        assert_eq!(named.count(), 1, "{service}.{name}");
    }
    let again = wally(&options).ok();
    assert_eq!(
        (
            again["appliedRealms"].clone(),
            again["skippedRealms"].clone()
        ),
        (json!(0), json!(3)),
        "{again}"
    );
    let anew = wally(&[&options[..], &["--force"]].concat()).ok();
    assert_eq!(anew["appliedRealms"], 3, "{anew}");
    // What the manifest says now counts, also where no package changed.
    let manifest = fx.root.join("sub/wally.toml");
    let text = fs::read_to_string(&manifest).unwrap();
    let place = "[place]\nshared-packages = \"game.ReplicatedStorage.Packages\"\n";
    fs::write(&manifest, text + place).unwrap();
    let anew = wally(&options).ok();
    assert_eq!(anew["appliedRealms"], 3, "{anew}");
    assert_eq!(anew.get("warning"), None, "{anew}");
    let other = r#"return require(game.ReplicatedStorage.Packages._Index["a_lib@1.0.0"]["lib"])"#;
    fs::write(fx.root.join("servers/Other.lua"), other).unwrap();
    let warned = wally(&options).ok();
    let warning = warned["warning"].as_str().unwrap_or_default();
    assert!(warning.contains("game.ReplicatedFirst.Libs"), "{warned}");
    fs::remove_dir_all(fx.root.join("servers")).unwrap();
    wally(&options).ok();
    assert_eq!(places.map(holds), [true, false, true]);
    for folder in ["ours", "developers"] {
        let index = fx.root.join(folder).join("_Index");
        fs::rename(index.join("a_lib@1.0.0"), index.join("a_lib@1.1.0")).unwrap();
    }
    let newer = wally(&options).ok();
    assert_eq!(newer["updated"], "a/lib 1.0.0 -> 1.1.0", "{newer}");
    assert_eq!(newer["added"], Value::Null, "{newer}");
}

/// Packages that look for others where these are not are told of, and none goes
/// while something in another service refers into it.
#[test]
fn packages_stay_where_others_look_for_them() {
    let fx = Fixture::new("wally-asked");
    let place = "game.ReplicatedStorage.Packages";
    let manifest = format!(
        "[package]\nname = \"a/b\"\nversion = \"0.1.0\"\nregistry = \"r\"\nrealm = \"shared\"\n\n[place]\nshared-packages = \"{place}\"\n"
    );
    let asks = format!("return require({place}._Index[\"a_lib@1.0.0\"][\"lib\"])\n");
    for (file, text) in [
        ("wally.toml", &*manifest),
        ("Packages/_Index/a_lib@1.0.0/lib/init.lua", "return 1\n"),
        ("ServerPackages/Lib.lua", &*asks),
    ] {
        let file = fx.root.join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }
    let root = fx.path("");
    let wally = |more: &[&str]| {
        fx.json(&[&["wally", "--project-root", &root, "--skip-install"], more].concat())
    };
    let elsewhere = wally(&["--target-name", "Libs"]).ok();
    let warning = elsewhere["warning"].as_str().unwrap_or_default();
    let (sought, held) = (place, "game.ReplicatedStorage.Libs");
    assert!(
        warning.contains(&format!(
            "look for others in {sought}, and these are in {held}."
        )),
        "{elsewhere}"
    );
    let there = wally(&[]).ok();
    assert_eq!(there["warning"], Value::Null, "{there}");

    let packages = fx.read_store("ServerStorage");
    let lib = packages.instances.iter().find(|row| row.name == "Lib");
    let mut workspace = fx.read_store("Workspace");
    let mut holder = workspace.instances[1].clone();
    (holder.name, holder.settings_id) = ("Holder".into(), "holder".into());
    (holder.class_name, holder.parent_index) = ("ObjectValue".into(), Some(0));
    let target = json!({"_type": "Ref", "settingsId": lib.unwrap().settings_id});
    holder.properties = [("Value".to_string(), target)].into_iter().collect();
    workspace.instances.push(holder);
    workspace.write_file(&fx.store("Workspace")).unwrap();
    fs::remove_dir_all(fx.root.join("ServerPackages")).unwrap();
    let refused = wally(&[]).err();
    assert!(
        refused.contains("which another store still references"),
        "{refused}"
    );
}

/// A package in a Git repository comes through the folder that an option
/// names, by the Git that another one names, and offline it comes from there.
#[test]
fn a_package_from_git_comes_through_the_cache_an_option_names() {
    let fx = linked_project("link-from-git");
    let root = fx.path("");
    let repository = fx.root.join("theirs");
    fs::create_dir_all(&repository).unwrap();
    fs::rename(
        fx.root.join("links/shared.renium"),
        repository.join("shared.renium"),
    )
    .unwrap();
    let git = |args: &[&str]| assert!(super::files::git(&repository, args), "{args:?}");
    git(&["init", "-q", "-b", "main"]);
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "one"]);
    let mut manifest = json_file(&fx, "renium-link.json");
    let url = repository.to_string_lossy();
    manifest["links"][0]["source"] =
        json!({"type": "git", "url": url, "ref": "main", "subpath": "shared.renium"});
    fs::write(fx.root.join("renium-link.json"), manifest.to_string()).unwrap();
    fs::remove_file(fx.store("ReplicatedStorage")).unwrap();

    let cache = fx.path("kept/links");
    let link =
        |more: &[&str]| fx.text(&[&["lk", "-r", &root, "--cache-dir", &cache], more].concat());
    let missing = link(&["--git-path", "no-git-of-this-name"]).ok();
    let warning = missing["warnings"][0].as_str().unwrap();
    assert!(
        warning.contains("no-git-of-this-name") && warning.starts_with("shared: "),
        "{missing}"
    );
    assert!(!fx.exists("instances/ReplicatedStorage.renium"));
    let applied = link(&[]).ok();
    assert_eq!(applied["processedTargets"], json!(1), "{applied}");
    assert_eq!(
        fx.names("ReplicatedStorage"),
        ["ReplicatedStorage", "Shared", "Util"]
    );
    assert!(fs::read_dir(&cache).unwrap().next().is_some());
    fs::remove_dir_all(&repository).unwrap();
    let again = link(&["--offline"]).ok();
    assert_eq!(again["changedPaths"], json!([]), "{again}");
    let told = fx.text(&["lks", "-r", &root, "--cache-dir", &cache]).ok();
    assert!(told.to_string().contains("shared"), "{told}");
}

/// The place for a new instance goes by its name or its class, where only one
/// has it.
#[test]
fn a_parent_is_found_by_its_name_or_its_class() {
    let fx = Fixture::new("parent-by-name");
    let store = fx.store_arg("Workspace");
    let add = |name: &str, more: &[&str]| {
        let new = ["ba", "-f", &store, "-n", name, "-c", "Folder"];
        fx.text(&[&new[..], more].concat())
    };
    let parent = |name: &str| {
        let document = fx.read_store("Workspace");
        let one = document.instances.iter().find(|one| one.name == name);
        let parent = one.and_then(|one| one.parent_index);
        parent.map(|index| document.instances[index].name.clone())
    };
    add("ByName", &["--parent-name", "Lobby"]).ok();
    add("ByClass", &["--parent-class-name", "Script"]).ok();
    assert_eq!(parent("ByName").as_deref(), Some("Lobby"));
    assert_eq!(parent("ByClass").as_deref(), Some("Spawner"));
    let before = fs::read(&store).unwrap();
    let several = add("Nowhere", &["--parent-name", "Border"]).err();
    assert!(several.contains("Border"), "{several}");
    add("Nowhere", &["--parent-name", "None"]).err();
    assert_eq!(fs::read(&store).unwrap(), before);
}
