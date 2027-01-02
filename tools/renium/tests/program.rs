//! What only the program itself shows: what it prints where, how it ends, and
//! what it keeps in the home of whoever runs it.

use std::fs;
use std::io::{BufRead as _, Write as _};
use std::path::Path;
use std::process::Stdio;

use serde_json::Value;

mod scratch;

use scratch::{Scratch, Told};

fn given(scratch: &Scratch, folder: &Path, args: &[&str], input: &str) -> Told {
    scratch.run(folder, args, input)
}

fn run(scratch: &Scratch, folder: &Path, args: &[&str]) -> Told {
    given(scratch, folder, args, "")
}

/// A home with a project that has a door and a script in Workspace.
fn project(tag: &str) -> (Scratch, std::path::PathBuf) {
    let scratch = Scratch::new(tag);
    scratch.checked_for_updates();
    let game = scratch.0.join("game");
    fs::create_dir(&game).unwrap();
    for args in [
        &["init"][..],
        &[
            "ba",
            "Workspace",
            "-n",
            "Door",
            "-c",
            "Part",
            "-p",
            "Transparency=0.5",
        ],
        &["cr", "Workspace", "--name", "Main", "--class", "Script"],
    ] {
        let told = run(&scratch, &game, args);
        assert!(told.ok, "{args:?}: {}{}", told.out, told.err);
    }
    (scratch, game)
}

/// Every command that can print its answer over several lines.
#[test]
fn pretty_prints_the_same_answer_over_several_lines() {
    let (scratch, game) = project("pretty");
    for line in [
        "bep -o built.rbxl",
        "bem Workspace Door -o door.rbxm",
        "f Workspace -n Door",
        "tr Workspace",
        "in Workspace Door",
        "bg Workspace Door -p Transparency,Anchored",
        "q built.rbxl Door",
        "cmp built.rbxl",
        "xp Workspace.Door",
        "v door.rbxm --json",
        "v instances/Workspace.renium --json",
        "lks",
        "lk",
        "bs Workspace Door -p Transparency=0.5",
        "bpack Workspace",
        "bb Workspace -j [{\"type\":\"search\",\"query\":\"Door\"}]",
        "ba Workspace -n New -c Folder",
        "br Workspace New[3]",
    ] {
        let args = line.split(' ').collect::<Vec<_>>();
        let json = [&["--output-mode", "json"], &args[..]].concat();
        let plain = run(&scratch, &game, &json);
        let one = plain.json();
        assert_eq!(
            plain.out.trim_end().lines().count(),
            1,
            "{line}: {}",
            plain.out
        );
        if args[0] == "br" {
            continue;
        }
        let pretty = run(&scratch, &game, &[&json[..], &["--pretty"]].concat());
        assert!(
            pretty.out.trim_end().lines().count() > 1,
            "{line}: {}",
            pretty.out
        );
        if args[0] != "ba" {
            // A model file has no ids; each read gives its instances new ones.
            let same = |one: Value| match args[0] {
                "v" => one["roots"][0]["properties"].clone(),
                _ => one,
            };
            assert_eq!(same(pretty.json()), same(one), "{line}");
        }
        let mode = run(
            &scratch,
            &game,
            &[&["--output-mode", "pretty"], &args[..]].concat(),
        );
        assert!(
            mode.out.trim_end().lines().count() > 1,
            "{line}: {}",
            mode.out
        );
    }
    // This one has no --pretty of its own.
    let preview = |mode: &str| {
        let args = ["--output-mode", mode, "ad", "syncback", "--preview"];
        let told = run(&scratch, &game, &args);
        assert_eq!(told.json()["ok"], true, "{}", told.out);
        told.out.trim_end().lines().count()
    };
    assert_eq!(preview("json"), 1);
    assert!(preview("pretty") > 1);
}

#[test]
fn a_failed_command_says_so_once_where_it_belongs() {
    let (scratch, game) = project("errors");
    for args in [
        &["in", "Workspace", "Nope"][..],
        &["bg", "Workspace", "Nope", "-p", "Size"],
        &["sr", "Nope"],
        &["cfg", "set", "nope", "1"],
        &["--place", "nowhere", "f", "Door"],
    ] {
        let told = run(&scratch, &game, args);
        assert!(!told.ok && told.out.is_empty(), "{args:?}: {}", told.out);
        // Whoever reads the last line of a pipe gets the failure as JSON.
        let last: Value = serde_json::from_str(told.err.trim_end().lines().last().unwrap())
            .unwrap_or_else(|_| panic!("{args:?}: {}", told.err));
        assert_eq!(last["ok"], false, "{args:?}");
        let message = last["error"].as_str().unwrap().lines().next().unwrap();
        assert_eq!(
            told.err.matches(message).count(),
            1,
            "{args:?}: {}",
            told.err
        );
    }
    let unknown = run(&scratch, &game, &["statsu"]);
    assert!(
        !unknown.ok && unknown.err.contains("status"),
        "{}",
        unknown.err
    );
}

#[test]
fn only_init_makes_a_project_of_a_folder() {
    let (scratch, game) = project("no-project");
    let new = scratch.0.join("new");
    let at = new.to_str().unwrap();
    for args in [
        &["-r", at, "f", "Door"][..],
        &["--daemon", "program-other", "-r", at, "f", "Door"],
        &["--root", at, "--place", "x", "tr", "Workspace"],
    ] {
        let told = run(&scratch, &game, args);
        assert!(
            !told.ok && ["new", "'x'"].iter().any(|why| told.err.contains(why)),
            "{args:?}: {}",
            told.err
        );
        assert!(!new.exists(), "{args:?} made the folder");
    }
    let bare = scratch.0.join("bare");
    fs::create_dir(&bare).unwrap();
    let told = run(&scratch, &bare, &["f", "Door"]);
    assert!(!told.ok && told.err.contains("rbx init"), "{}", told.err);
    assert_eq!(fs::read_dir(&bare).unwrap().count(), 0);
    assert!(run(&scratch, &game, &["-r", at, "init"]).ok);
    assert!(new.join("renium.project.jsonc").is_file());
}

#[test]
fn settings_are_kept_per_place_workspace_and_user() {
    let (scratch, game) = project("settings");
    let other = scratch.0.join("other");
    let at = game.to_str().unwrap();
    fs::create_dir(&other).unwrap();
    let cfg = |args: &[&str]| {
        let told = run(
            &scratch,
            &other,
            &[&["cfg"], args, &["--root", at]].concat(),
        );
        assert!(told.ok, "{args:?}: {}", told.err);
        told.out.trim_end().to_owned()
    };
    let before = cfg(&["get", "liveSync.changesThreshold"]);
    for (scope, value) in [("user", "7"), ("workspace", "8"), ("place", "9")] {
        let of = ["--scope", scope];
        let key = "liveSync.changesThreshold";
        cfg(&[&["set", key, value], &of[..]].concat());
        let path = cfg(&[&["path"], &of[..]].concat());
        assert!(
            fs::read_to_string(&path).unwrap().contains(value),
            "{scope}: {path}"
        );
        assert_eq!(
            Path::new(&path).starts_with(&game),
            scope != "user",
            "{path}"
        );
        assert_eq!(cfg(&[&["get", key], &of[..]].concat()), value);
        assert_eq!(cfg(&["get", key]), value, "the nearer one counts: {scope}");
        let listed = cfg(&["list", "--origins"]);
        assert!(
            listed
                .lines()
                .any(|line| line.contains(key) && line.contains(&path)),
            "{listed}"
        );
    }
    let export = other.join("all.json");
    cfg(&["export", "--output", export.to_str().unwrap()]);
    assert!(
        fs::read_to_string(&export)
            .unwrap()
            .contains("\"changesThreshold\": 9")
    );
    let of_place = cfg(&["path", "--scope", "place"]);
    cfg(&["unset", "liveSync.changesThreshold", "--scope", "place"]);
    assert!(!Path::new(&of_place).exists(), "an empty file stayed");
    assert_eq!(cfg(&["get", "liveSync.changesThreshold"]), "8");
    cfg(&["reset", "--scope", "workspace"]);
    assert_eq!(cfg(&["get", "liveSync.changesThreshold"]), "7");
    cfg(&["reset", "--scope", "user"]);
    assert_eq!(cfg(&["get", "liveSync.changesThreshold"]), before);
    assert!(!game.join("renium.config.json").exists());
}

#[test]
fn each_conflict_of_a_merge_is_settled_by_its_id() {
    let (scratch, game) = project("resolve");
    let store = game.join("instances/Workspace.renium");
    for (name, transparency, owner) in [
        ("base", "0.5", "Ada"),
        ("ours", "0.3", "Cy"),
        ("theirs", "0.1", "Bob"),
    ] {
        let set = [
            "bs",
            "Workspace",
            "Door",
            "-p",
            &format!("Transparency={transparency}"),
            "-p",
            &format!("@Owner=\"{owner}\""),
        ];
        let told = run(&scratch, &game, &set);
        assert!(told.ok, "{}", told.err);
        fs::copy(&store, game.join(format!("{name}.renium"))).unwrap();
    }
    let merge = [
        "vcm",
        "base.renium",
        "ours.renium",
        "theirs.renium",
        "-o",
        "merged.renium",
    ];
    let told = run(&scratch, &game, &merge);
    assert!(
        !told.ok && told.err.contains("2 merge conflict(s)"),
        "{}",
        told.err
    );
    let ids = (told.err.lines())
        .filter(|line| line.contains("conflict in "))
        .flat_map(|line| line.split('[').skip(2))
        .filter_map(|from| Some(from.split_once(']')?.0.to_owned()))
        .collect::<Vec<_>>();
    assert_eq!(ids.len(), 2, "{}", told.err);
    let (first, second) = (format!("{}=ours", ids[0]), format!("{}=theirs", ids[1]));
    let one = run(
        &scratch,
        &game,
        &[&merge[..], &["--resolve", &first]].concat(),
    );
    assert!(
        !one.ok && !game.join("merged.renium").exists(),
        "{}",
        one.out
    );
    let both = run(
        &scratch,
        &game,
        &[&merge[..], &["--resolve", &first, "--resolve", &second]].concat(),
    );
    assert!(both.ok, "{}", both.err);
    let values = run(
        &scratch,
        &game,
        &[
            "bg",
            "-f",
            "merged.renium",
            "Door",
            "-p",
            "Transparency,Owner",
        ],
    )
    .out;
    assert!(
        values.contains("0.3") && values.contains("Bob")
            || values.contains("0.1") && values.contains("Cy"),
        "{values}"
    );
}

#[test]
fn cloud_keys_are_kept_by_name_without_showing_them() {
    let scratch = Scratch::new("keys");
    scratch.checked_for_updates();
    let home = scratch.0.clone();
    // Without a keychain in this home macOS asks the person at the screen.
    #[cfg(target_os = "macos")]
    {
        let keychains = home.join("Library/Keychains");
        std::fs::create_dir_all(&keychains).unwrap();
        let made = std::process::Command::new("security")
            .args(["create-keychain", "-p", "scratch"])
            .arg(keychains.join("login.keychain-db"))
            .env("HOME", &home)
            .status()
            .unwrap();
        assert!(made.success());
    }
    for (name, secret) in [
        ("first", "secret-one-0123456789"),
        ("second", "secret-two-0123456789"),
    ] {
        let told = given(
            &scratch,
            &home,
            &["oc", "key", "add", name],
            &format!("{secret}\n"),
        );
        assert!(
            told.ok && !told.out.contains(secret),
            "{}{}",
            told.out,
            told.err
        );
    }
    let listed = run(&scratch, &home, &["oc", "key", "list"]);
    for name in ["first", "second"] {
        assert!(listed.out.contains(name), "{}", listed.out);
    }
    assert!(!listed.out.contains("secret-"), "{}", listed.out);
    assert!(run(&scratch, &home, &["oc", "key", "use", "second"]).ok);
    let after = run(&scratch, &home, &["oc", "key", "list"]).out;
    assert_ne!(after, listed.out, "the default did not change");
    assert!(run(&scratch, &home, &["oc", "key", "remove", "first"]).ok);
    let left = run(&scratch, &home, &["oc", "key", "list"]).out;
    assert!(!left.contains("first") && left.contains("second"), "{left}");
    assert!(!run(&scratch, &home, &["oc", "key", "remove", "first"]).ok);
}

#[test]
fn help_and_other_names_lead_to_the_command() {
    let scratch = Scratch::new("help");
    scratch.checked_for_updates();
    let home = scratch.0.clone();
    let shown = |line: &str| {
        let told = run(&scratch, &home, &line.split(' ').collect::<Vec<_>>());
        told.success();
        let program = format!("Usage: renium{} ", std::env::consts::EXE_SUFFIX);
        told.out.replace(&program, "Usage: rbx ")
    };
    for (line, same) in [
        ("help co", "co --help"),
        ("help oc key", "oc key --help"),
        ("log --help", "co --help"),
        ("loff --help", "lof --help"),
    ] {
        let help = shown(line);
        assert!(help.len() > 100, "{line}: {help}");
        assert_eq!(help, shown(same), "{line}");
    }
    assert!(shown("lof --help").contains("Usage: rbx lof"));
    for (name, told) in [
        ("statsu", &["Did you mean `rbx status` ("][..]),
        (
            "qqqqqq",
            &["`rbx --help`", "`rbx docs ", "`rbx plugin list`"],
        ),
    ] {
        let refused = run(&scratch, &home, &[name]);
        assert!(!refused.ok, "{name}");
        for part in told {
            assert!(refused.err.contains(part), "{name}: {}", refused.err);
        }
    }
}

/// A person at a terminal reads it; a program that reads stderr does not
/// expect it.
#[cfg(unix)]
#[test]
fn a_newer_renium_is_told_on_a_terminal_alone_and_once_an_hour() {
    use std::io::Read;
    use std::os::fd::{FromRawFd, OwnedFd};

    let (scratch, game) = project("terminal");
    let record = scratch.state().join("update-check.json");
    let mut checked: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    checked.as_object_mut().unwrap().remove("error");
    checked["latestVersion"] = "99.0.0".into();
    fs::write(&record, checked.to_string()).unwrap();
    let command = |mode: &str| {
        let mut command = scratch.command(&["--output-mode", mode, "f", "Workspace", "-n", "Door"]);
        command.current_dir(&game).env("RENIUM_AGENT_CLI", "1");
        command
    };
    let at_a_terminal = |mode: &str| {
        let (mut terminal, mut inside) = (0, 0);
        let none = std::ptr::null_mut();
        // SAFETY: both numbers are written to, and the two files are this test's own.
        let (mut terminal, inside) = unsafe {
            let made = libc::openpty(&mut terminal, &mut inside, none, none.cast(), none.cast());
            assert_eq!(made, 0, "{}", std::io::Error::last_os_error());
            // Nothing said is an empty answer then instead of a wait for it.
            libc::fcntl(terminal, libc::F_SETFL, libc::O_NONBLOCK);
            (
                fs::File::from_raw_fd(terminal),
                OwnedFd::from_raw_fd(inside),
            )
        };
        // A Mac forgets what was said once nobody has the inside open.
        let _open = inside.try_clone().unwrap();
        let done = command(mode).stderr(inside).output().unwrap();
        assert!(done.status.success());
        let mut told = [0; 4096];
        let length = terminal.read(&mut told).unwrap_or(0);
        String::from_utf8_lossy(&told[..length]).into_owned()
    };
    let notice = "99.0.0 is available";
    let piped = command("text").output().unwrap();
    assert!(piped.status.success());
    assert!(!String::from_utf8_lossy(&piped.stderr).contains(notice));
    assert!(!at_a_terminal("json").contains(notice));
    let first = at_a_terminal("text");
    assert!(first.contains(notice), "{first}");
    assert!(!at_a_terminal("text").contains(notice));
}

#[test]
fn automatic_updates_are_switched_off_and_on() {
    let scratch = Scratch::new("auto-update");
    scratch.checked_for_updates();
    let home = scratch.0.clone();
    let auto = |args: &[&str]| {
        let line = [&["--output-mode", "json", "upd", "auto"], args].concat();
        run(&scratch, &home, &line).json()["automaticUpdates"].clone()
    };
    assert_eq!(auto(&[]), true);
    assert_eq!(auto(&["off"]), false);
    assert_eq!(auto(&[]), false);
    assert_eq!(auto(&["on"]), true);
}

/// As little as a plugin of Renium 0.1.0 is known by.
const PLUGIN: &str = "<roblox version=\"4\"><Item class=\"ModuleScript\"><Properties>\
    <string name=\"Name\">BridgePluginRuntime</string>\
    <ProtectedString name=\"Source\">local BRIDGE_VERSION = \"0.1.0\"</ProtectedString>\
    </Properties></Item></roblox>";

#[test]
fn the_plugin_of_a_folder_is_taken_out_alone() {
    let scratch = Scratch::new("plugin-out");
    scratch.checked_for_updates();
    let home = scratch.0.clone();
    let plugins = home.join("Plugins");
    fs::create_dir(&plugins).unwrap();
    fs::write(plugins.join("Renium.rbxm"), "x").unwrap();
    fs::write(plugins.join("Other.rbxm"), PLUGIN).unwrap();
    let told = run(&scratch, &home, &["plugin", "uninstall"]);
    assert!(
        told.ok || told.err.contains("Studio"),
        "{}{}",
        told.out,
        told.err
    );
    assert!(
        plugins.join("Renium.rbxm").exists(),
        "a folder of somebody else's was taken"
    );
    let dir = plugins.to_str().unwrap();
    let uninstall = ["setup", "--uninstall", "--plugin-only", "--dir", dir];
    let told = run(&scratch, &home, &uninstall);
    assert!(
        !told.ok && plugins.join("Renium.rbxm").exists(),
        "one that is not Renium's stays: {}",
        told.out
    );
    fs::write(plugins.join("Renium.rbxm"), PLUGIN).unwrap();
    let note = home.join(".claude/CLAUDE.md");
    fs::create_dir_all(note.parent().unwrap()).unwrap();
    fs::write(&note, "<!-- renium:start -->\nnote\n<!-- renium:end -->\n").unwrap();
    let told = run(&scratch, &home, &uninstall);
    assert!(told.ok && note.exists(), "{}{}", told.out, told.err);
    assert!(!plugins.join("Renium.rbxm").exists() && plugins.join("Other.rbxm").exists());
}

/// What `rbx ck` finds by itself, with types, and in the older code around it.
#[test]
fn a_check_goes_as_far_as_its_options_say() {
    let (scratch, game) = project("check-options");
    let script = "src/Workspace/Main.server.luau";
    let nilable = "local name = workspace:FindFirstChild(\"Door\").Name\nprint(name)\n";
    fs::write(game.join(script), nilable).unwrap();
    assert!(run(&scratch, &game, &["ck", script]).ok);
    fs::write(
        game.join("turn.sh"),
        "rbx l \"return 5\"\nrbx l \"return 6\"\n",
    )
    .unwrap();
    if cfg!(unix) {
        let line = ["ck", "--say", "return 5=seven", "--", "bash", "turn.sh"];
        let told = run(&scratch, &game, &line);
        told.success();
        assert!(told.out.contains("seven"), "{}", told.out);
        assert!(told.out.contains("\"commands\":2"), "{}", told.out);
    }
}

/// An offline test runs in throwaway copies of a project too.
#[test]
fn an_offline_test_leaves_the_guides_of_a_project_alone() {
    let (scratch, game) = project("offline-guides");
    let guide = game.join("RENIUM.md");
    let old = "<!-- renium-version: 0.1.0 -->\nof another day\n";
    fs::write(&guide, old).unwrap();
    fs::write(game.join("one.spec.luau"), "print(\"ran\")\n").unwrap();

    let told = run(&scratch, &game, &["test", "--offline", "one.spec.luau"]);

    assert!(
        told.ok && told.out.contains("ran"),
        "{}{}",
        told.out,
        told.err
    );
    assert!(!told.err.contains("guides"), "{}", told.err);
    assert_eq!(fs::read_to_string(&guide).unwrap(), old);
    let told = run(&scratch, &game, &["tr", "Workspace"]);
    assert!(told.err.contains("reread RENIUM.md"), "{}", told.err);
    assert_ne!(fs::read_to_string(&guide).unwrap(), old);
}

/// A start that would refuse its `--with` is refused by the check before it.
#[test]
fn a_check_reads_what_a_start_tries_in_place_of_the_projects_scripts() {
    let (scratch, game) = project("check-with");
    let main = "Workspace/Main.server.luau";
    for (folder, file, text) in [
        ("laid", main, "print(1)\n"),
        ("odd", "base/Main.server.luau", "print(1)\n"),
        ("broken", main, "print(\n"),
    ] {
        let file = game.join("try").join(folder).join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }
    fs::write(game.join("src").join(main), "print(0)\n").unwrap();

    for (line, wrong) in [
        ("play -s --with try/laid", ""),
        ("play -s --with try/odd", "has no place in the project"),
        ("play -r --with try/none", "try/none"),
        ("test --until true --with try/broken", "Main.server.luau"),
    ] {
        let words = line.split(' ');
        let told = run(
            &scratch,
            &game,
            &["ck", "--"].into_iter().chain(words).collect::<Vec<_>>(),
        );
        let said = format!("{}{}", told.out, told.err).replace('\\', "/");
        assert_eq!(told.ok, wrong.is_empty(), "{line}: {said}");
        assert!(said.contains(wrong), "{line}: {said}");
        if cfg!(unix) {
            fs::write(game.join("turn.sh"), format!("rbx {line}\n")).unwrap();
            let told = run(&scratch, &game, &["ck", "--", "bash", "turn.sh"]);
            assert_eq!(told.ok, wrong.is_empty(), "{line}: {}", told.out);
            assert!(told.out.contains(wrong), "{line}: {}", told.out);
        }
    }
}

/// Commands that stay or go by a file, by the clock or by a name.
#[test]
fn options_about_files_and_times_are_followed() {
    let (scratch, game) = project("file-options");
    let of = |args: &[&str]| run(&scratch, &game, args);
    let fails = |args: &[&str], why: &str| {
        let told = of(args);
        let said = format!("{}{}", told.out, told.err);
        assert!(!told.ok && said.contains(why), "{args:?}: {said}");
    };

    let plain = [
        "build",
        "-o",
        "a.rbxl",
        "--sourcemap",
        "--wally",
        "never",
        "--ts",
        "never",
    ];
    of(&plain).success();
    assert!(game.join("a.rbxl").is_file() && game.join("sourcemap.json").is_file());
    fails(
        &["build", "-o", "a.rbxl", "--wally", "always"],
        "wally.toml",
    );
    fails(&["build", "-o", "a.rbxl", "--ts", "always"], "package.json");
    fails(
        &["init", "other", "--with", "nothing"],
        "takes baseplate, git",
    );
    of(&["init", "other", "--with", "wally"]).success();
    assert!(game.join("other/wally.toml").is_file());

    let doctor = run(&scratch, &scratch.0, &["dr", "--root", "game", "--json"]);
    assert!(
        doctor
            .out
            .contains("\"name\":\"project\",\"status\":\"ok\""),
        "{}",
        doctor.out
    );
    let empty = run(&scratch, &scratch.0, &["dr", "--json"]);
    assert!(empty.out.contains("No Renium project"), "{}", empty.out);

    let report = [
        "report",
        "-m",
        "it broke",
        "--since",
        "1",
        "--no-transcript",
        "-o",
        "kept",
    ];
    of(&report).success();
    let written = fs::read_dir(game.join("kept")).unwrap().count();
    assert!(written >= 1, "{written} files of a report");

    of(&["ad", "validate"]).success();
    let threshold = "liveSync.changesThreshold";
    let none = of(&["cfg", "get", threshold, "--scope", "place", "--root", "."]);
    none.success();
    assert!(!none.out.contains(threshold), "{}", none.out);
    fails(&["native-probe", "--studio", "gone.exe"], "gone.exe");
    let probe = ["native-probe", "--file", "a.rbxl", "--title", "x"];
    fails(&probe, "--launch");
    if !cfg!(windows) {
        fails(&["pf", "cal"], "on Windows only");
    }
    let none = of(&["do", "gone", "--with", "Shop=x.luau"]);
    assert!(none.out.contains("No check is kept here"), "{}", none.out);
    fails(&["ad", "syncback", "--check"], "stale");
    fails(&["re", "--jumps", "3", "abc"], "no recording is active");
    fails(
        &["rev", "--settings-id", "nobody"],
        "No push kept the instance nobody",
    );
    fails(&["sc", "--states", "a,b"], "--states takes a name");
    fails(&["wally", "--update"], "wally.toml");
    let trace = [
        "perf",
        "analyze",
        "gone.gprx",
        "--thread",
        "main",
        "--counter",
        "mem",
    ];
    fails(&trace, "Cannot open gone.gprx");
    let shared = ["lkp", "--share", "--all-places", "--path", "Workspace.Door"];
    fails(&shared, "needs a multi-place experience");

    of(&["iu", "--clean"]).success();
    if !cfg!(windows) {
        fs::write(game.join("icon.png"), b"\x89PNG\r\n\x1a\n").unwrap();
        fails(&["iu", "--stage", "icon.png"], "Windows Studio content");
    }

    assert!(of(&["collab", "relay", "show"]).json()["relay"].is_null());
    of(&["collab", "relay", "set", "ws://127.0.0.1:1"]).success();
    let relay = of(&["collab", "relay", "show"]).json().to_string();
    assert!(relay.contains("127.0.0.1:1"), "{relay}");
    let nothing_to_run = scratch.0.join("no-programs");
    let deployed = scratch
        .command(&["collab", "relay", "deploy"])
        .current_dir(&game)
        .env("PATH", nothing_to_run)
        .output()
        .unwrap();
    assert!(!deployed.status.success());
    assert!(String::from_utf8_lossy(&deployed.stderr).contains("npm"));
    of(&["collab", "relay", "clear"]).success();
    assert!(of(&["collab", "relay", "show"]).json()["relay"].is_null());
    fails(
        &["oc", "routes", "nothing"],
        "Unknown Open Cloud category 'nothing'",
    );

    assert!(of(&["native-patch", "status"]).json()["installedPatches"].is_array());
    let cleared = of(&["native-patch", "clear", "--studio", "0.1.0.1"]).json();
    assert_eq!(cleared["removed"], serde_json::json!([]));
    fs::write(game.join("patches.json"), "{}").unwrap();
    let list = ["native-patch", "list", "--manifest", "patches.json"];
    fails(&list, "patches.json");
    let update = [
        "native-patch",
        "update",
        "--studio",
        "0.1.0.1",
        "--manifest",
        "patches.json",
    ];
    fails(&update, "patches.json");

    of(&["pa", "1", "Race", "--alias", "race"]).success();
    assert!(game.join("places/race/renium.project.jsonc").is_file());
}

#[test]
fn a_tree_says_how_far_down_the_field_it_was_asked_for_lies() {
    let (scratch, game) = project("tree-field");
    for (parent, name, class) in [
        ("Workspace.Door", "Lock", "Part"),
        ("Workspace.Door.Lock", "Glow", "PointLight"),
    ] {
        let add = ["ba", parent, "-n", name, "-c", class];
        run(&scratch, &game, &add).success();
    }
    let told = |depth: &str| {
        let words = ["tr", "Workspace", "--depth", depth, "-F", "Shadows"];
        let told = run(&scratch, &game, &words);
        told.success();
        told.err
    };
    let lacks = "No instance shown has Shadows; the first with it is at --depth 3";
    assert!(told("1").contains(lacks), "{}", told("1"));
    assert!(!told("3").contains("No instance shown"), "{}", told("3"));
    let linked = run(&scratch, &game, &["upl", "Workspace.Door"]);
    assert!(
        !linked.ok
            && linked
                .err
                .contains("Workspace.Door has no direct PackageLink child"),
        "{}",
        linked.err
    );
}

/// The manifest of a release with these components, signed.
fn signed_release(key: &ed25519_dalek::SigningKey, version: &str, components: &str) -> String {
    use ed25519_dalek::Signer;

    let payload =
        format!(r#"{{"schemaVersion":1,"version":"{version}","components":{components}}}"#);
    let signature = base64::encode(key.sign(payload.as_bytes()).to_bytes());
    format!(r#"{{"payload":{payload},"signature":"{signature}"}}"#)
}

/// The copy is made by a process of its own. While this one writes a program, a
/// test beside it that starts something holds the file open too, and until that
/// is over nobody can start the program.
#[cfg(target_os = "linux")]
fn copied_program(to: std::path::PathBuf) {
    let copied = std::process::Command::new("cp")
        .args([scratch::renium(), to])
        .status();
    assert!(copied.unwrap().success());
}

/// A whole update of an installed Renium, with releases that lie in a folder:
/// the `curl` that fetches them takes them from there.
#[cfg(target_os = "linux")]
#[test]
fn an_update_replaces_the_installed_renium_or_leaves_it_as_it_was() {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    use ed25519_dalek::SigningKey;
    use sha2::{Digest, Sha256};

    let (scratch, game) = project("whole-update");
    let script = |path: &Path, text: &str| {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("#!/bin/sh\n{text}")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    };
    let (home, released) = (scratch.0.clone(), scratch.0.join("released"));
    fs::create_dir(&released).unwrap();
    let programs = home.join("programs");
    script(
        &programs.join("curl"),
        &format!(
            "while [ $# -gt 1 ]; do [ \"$1\" = -o ] && out=$2; shift; done\ncp \"{}/${{1##*/}}\" \"$out\"\n",
            released.display()
        ),
    );
    let editor = programs.join("code");
    script(
        &editor,
        &format!(
            "echo \"$@\" >> {}/asked\nprintf '1.90.0\\nabc\\n{}\\n'\n",
            home.display(),
            std::env::consts::ARCH
        ),
    );
    let extensions = home.join("extensions");
    fs::create_dir_all(extensions.join("local.renium-0.0.1")).unwrap();
    let root = home.join(".local/share/renium");
    fs::create_dir_all(root.join("renium-guides")).unwrap();
    copied_program(root.join("renium"));
    script(&root.join("rbx"), "# RENIUM_CLI of before\n");
    fs::write(root.join("renium-guides/gone.md"), "before").unwrap();
    fs::write(root.join("own.txt"), "mine").unwrap();

    let key = SigningKey::from_bytes(&[7; 32]);
    let public = base64::encode(key.verifying_key().to_bytes());
    let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    let artifact = |file: &str, bytes: &[u8]| {
        fs::write(released.join(file), bytes).unwrap();
        let sum = Sha256::digest(bytes);
        let sum = sum
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        format!(r#"{{"url":"https://example.invalid/{file}","sha256":"{sum}"}}"#)
    };
    let core = |says: &str| {
        let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default();
        let program = format!("#!/bin/sh\necho renium {says}\n");
        for (name, text) in [
            ("core/renium", program.as_str()),
            ("core/rbx", "#!/bin/sh\n# new\n"),
            ("core/renium-guides/new.md", "after"),
        ] {
            archive.start_file(name, options).unwrap();
            archive.write_all(text.as_bytes()).unwrap();
        }
        archive.finish().unwrap().into_inner()
    };
    let release = |name: &str, core: &str| {
        let extension = artifact("renium.vsix", b"extension");
        let components =
            format!(r#"{{"{platform}":{{"cli":{core},"plugin":null,"extension":{extension}}}}}"#);
        fs::write(game.join(name), signed_release(&key, "99.0.0", &components)).unwrap();
    };
    let daemon = std::cell::RefCell::new(String::new());
    let update_of = |program: &Path, manifest: &str, more: &[&str]| {
        let args = ["upd", "apply", "--component", "cli", "--manifest", manifest];
        let path = std::env::var("PATH").unwrap();
        let mut command = scratch.command(&[&args, more].concat());
        let mut installed = std::process::Command::new(program);
        installed.args(command.get_args()).current_dir(&game);
        for (name, value) in command.get_envs() {
            match value {
                Some(value) => installed.env(name, value),
                None => installed.env_remove(name),
            };
        }
        command = installed;
        command
            .env("PATH", format!("{}:{path}", programs.display()))
            .env("RENIUM_UPDATE_PUBLIC_KEY", &public)
            .env("RENIUM_DAEMON_NAME", "program-test")
            .env("RENIUM_DAEMON", &*daemon.borrow());
        let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            let done = command.output().unwrap();
            let said = [done.stdout, done.stderr].concat();
            let said = String::from_utf8_lossy(&said).into_owned();
            // Nothing is installed while the daemon of a test beside this one
            // has the usual ports.
            let waits = said.contains("are still in use") && std::time::Instant::now() < until;
            if !waits {
                return (done.status.success(), said);
            }
        }
    };

    let update = |manifest: &str, more: &[&str]| update_of(&root.join("renium"), manifest, more);

    let good = artifact("core.zip", &core("99.0.0"));
    release("good.json", &good);
    release("other.json", &artifact("other.zip", &core("98.0.0")));
    release("empty.json", &artifact("empty.zip", b"no archive"));
    let damaged = artifact("damaged.zip", &core("99.0.0"));
    fs::write(released.join("damaged.zip"), b"half of it").unwrap();
    release("damaged.json", &damaged);
    let before = fs::read(root.join("renium")).unwrap();
    for (manifest, why) in [
        ("damaged.json", "expected"),
        ("other.json", "says that it is 98.0.0"),
        ("empty.json", "Invalid core archive"),
    ] {
        let (ok, said) = update(manifest, &[]);
        assert!(!ok && said.contains(why), "{manifest}: {said}");
        assert!(
            fs::read(root.join("renium")).unwrap() == before,
            "{manifest}"
        );
        assert!(root.join("renium-guides/gone.md").exists(), "{manifest}");
    }

    // One that installs by itself waits for every other Renium here.
    let mut works = scratch
        .command(&["mcp"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let (ok, said) = update("good.json", &["--unattended"]);
    works.kill().unwrap();
    works.wait().unwrap();
    assert!(!ok && said.contains("Renium is in use by"), "{said}");

    let of_editor = [
        "--component",
        "extension",
        "--extension-root",
        extensions.to_str().unwrap(),
        "--editor-cli",
        editor.to_str().unwrap(),
    ];
    let (ok, said) = update("good.json", &of_editor);
    assert!(
        ok && said.contains("Updated 2 component(s) to 99.0.0"),
        "{said}"
    );
    let now = |file: &str| fs::read_to_string(root.join(file)).unwrap();
    assert_eq!(now("renium"), "#!/bin/sh\necho renium 99.0.0\n");
    assert_eq!(now("rbx"), "#!/bin/sh\n# new\n");
    assert_eq!(now("renium-guides/new.md"), "after");
    assert!(!root.join("renium-guides/gone.md").exists());
    let asked = fs::read_to_string(home.join("asked")).unwrap();
    assert!(
        asked
            .lines()
            .any(|line| line.contains("--install-extension") && line.contains(".vsix")),
        "{asked}"
    );
    let stages = scratch.state().join("update-stages");
    assert_eq!(
        fs::read_dir(stages).unwrap().count(),
        0,
        "the download stays"
    );

    // A Studio that is closed for the new plugin opens again.
    fs::copy(scratch::renium(), root.join("renium")).unwrap();
    let user = std::process::Command::new("id")
        .arg("-un")
        .output()
        .unwrap();
    let plugins = home
        .join(".local/share/renium-studio/prefix/drive_c/users")
        .join(String::from_utf8(user.stdout).unwrap().trim())
        .join("AppData/Local/Roblox/Plugins");
    fs::create_dir_all(&plugins).unwrap();
    fs::write(plugins.join("Renium.rbxm"), "before").unwrap();
    let plugin = PLUGIN.replace("0.1.0", "99.0.0");
    let plugin_of = artifact("Renium.rbxm", plugin.as_bytes());
    let components =
        format!(r#"{{"{platform}":{{"cli":{good},"plugin":{plugin_of},"extension":null}}}}"#);
    let signed = signed_release(&key, "99.0.0", &components);
    fs::write(game.join("plugin.json"), signed).unwrap();
    let serves = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = serves.local_addr().unwrap();
    let private = root.join("private");
    fs::create_dir_all(&private).unwrap();
    fs::write(
        private.join(format!("control-{}.key", address.port())),
        [7; 32],
    )
    .unwrap();
    daemon.replace(address.to_string());
    std::thread::spawn(move || {
        use std::io::BufRead;
        for stream in serves.incoming() {
            let mut stream = stream.unwrap();
            let mut line = String::new();
            let mut reads = std::io::BufReader::new(stream.try_clone().unwrap());
            reads.read_line(&mut line).unwrap();
            let Ok(asked) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let closed = asked["p"]["localAction"] == "leaveOpen";
            let targets = if closed {
                serde_json::json!([{ "gameId": 10, "placeId": 20 }])
            } else {
                serde_json::json!([])
            };
            let answer = serde_json::json!({
                "v": 1, "id": asked["id"], "ok": 1, "ms": 0.0,
                "r": { "reopenTargets": targets, "localPlaces": 0, "leftOpen": 0 },
            });
            let _ = writeln!(stream, "{answer}");
        }
    });
    let with_plugin = ["--component", "plugin", "--local-places", "leave-open"];
    let (ok, said) = update("plugin.json", &with_plugin);
    assert!(
        ok && said.contains("could not reopen Studio after update"),
        "{said}"
    );
    assert_eq!(
        fs::read_to_string(plugins.join("Renium.rbxm")).unwrap(),
        plugin
    );
    daemon.take();

    // A copy that somebody put into a folder of their own.
    let own = home.join("tools");
    script(&own.join("rbx"), "RENIUM_CLI=1 exec renium\n");
    script(&own.join("rbx.cmd"), "# of somebody else\n");
    copied_program(own.join("renium"));
    fs::remove_file(home.join("asked")).unwrap();
    let extension = ["--component", "extension"];
    let (ok, said) = update_of(&own.join("renium"), "good.json", &extension);
    assert!(
        !ok && said.contains("No installed Renium editor extension"),
        "{said}"
    );
    let installed = home.join(".vscode/extensions/local.renium-0.0.1");
    fs::create_dir_all(installed.join("bin")).unwrap();
    let (ok, said) = update_of(&own.join("renium"), "good.json", &extension);
    assert!(
        ok && said.contains("Updated 2 component(s) to 99.0.0"),
        "{said}"
    );
    let now = |file: &str| fs::read_to_string(own.join(file)).unwrap();
    assert_eq!(now("renium"), "#!/bin/sh\necho renium 99.0.0\n");
    assert_eq!(now("rbx"), "#!/bin/sh\n# new\n");
    assert_eq!(now("rbx.cmd"), "#!/bin/sh\n# of somebody else\n");
    assert_eq!(now("renium-guides/new.md"), "after");
    let asked = fs::read_to_string(home.join("asked")).unwrap();
    assert!(
        asked.contains(".vscode/extensions --install-ext"),
        "{asked}"
    );

    // The one inside an extension leaves it to the one installed for the user.
    copied_program(installed.join("bin/renium"));
    script(&root.join("renium"), "echo \"to the user's: $@\"\n");
    let (ok, said) = update_of(&installed.join("bin/renium"), "good.json", &["--force"]);
    let passed_on = "to the user's: update apply --manifest good.json --component cli --force --local-places ask";
    assert!(ok && said.contains(passed_on), "{said}");
}

/// An edit that asks for what is there already leaves every file alone.
#[test]
fn an_edit_that_changes_nothing_writes_nothing() {
    let (scratch, game) = project("same-again");
    let main = "src/Workspace/Main.server.luau";
    fs::write(game.join(main), "print(1)\n").unwrap();
    let files = || {
        ["instances/Workspace.renium", main, "renium.project.jsonc"].map(|file| {
            let file = game.join(file);
            let changed = fs::metadata(&file).unwrap().modified().unwrap();
            (fs::read(&file).unwrap(), changed)
        })
    };
    let before = files();
    for line in [
        "bs Workspace Door -p Transparency=0.5",
        "mv Workspace.Door Workspace",
        "rn Workspace.Door Door",
        "fmt",
        "se src/Workspace/Main.server.luau print print",
    ] {
        let told = run(&scratch, &game, &line.split(' ').collect::<Vec<_>>());
        assert!(told.ok, "{line}: {}{}", told.out, told.err);
        assert!(files() == before, "{line} wrote: {}", told.out);
    }
}

/// A report goes to the store only when it is sent, and then as it was left.
#[test]
fn a_report_holds_what_its_reader_left_in_it_and_no_key() {
    use std::io::{BufRead, BufReader, Read, Write};

    let (scratch, game) = project("reported");
    let sessions = scratch.0.join(".claude/projects/game");
    fs::create_dir_all(&sessions).unwrap();
    let time = "2099-01-01T00:00:00.000Z";
    let secret = "0123456789abcdef0123";
    let lines = [
        serde_json::json!({ "type": "assistant", "cwd": game, "timestamp": time, "message": { "content": [
            { "type": "tool_use", "id": "t1", "name": "Bash", "input": { "command": format!("rbx status --token={secret}") } },
        ] } }),
        serde_json::json!({ "type": "user", "cwd": game, "timestamp": time, "message": { "content": [
            { "type": "tool_result", "tool_use_id": "t1", "content": [{ "type": "text", "text": "No Studio" }] },
        ] } }),
    ];
    fs::write(
        sessions.join("a.jsonl"),
        lines.map(|line| format!("{line}\n")).concat(),
    )
    .unwrap();
    let args = [
        "--output-mode",
        "json",
        "report",
        "-m",
        "the door is stuck",
        "-o",
        "kept",
    ];
    let written = || {
        let written = run(&scratch, &game, &args).json();
        let folder = game.join("kept").join(written["id"].as_str().unwrap());
        let files = fs::read_dir(&folder).unwrap();
        let all = files.filter_map(|file| fs::read_to_string(file.unwrap().path()).ok());
        (written, folder, all.collect::<String>())
    };
    let (.., all) = written();
    assert!(all.contains("(none in the window)"), "{all}");
    let crashes = game.join(".renium/diagnostics/crashes");
    fs::create_dir_all(&crashes).unwrap();
    fs::write(crashes.join("own.json"), "{}").unwrap();
    let (written, folder, all) = written();
    let id = written["id"].as_str().unwrap();
    let versioned = format!("by Renium {}", env!("CARGO_PKG_VERSION"));
    for wanted in [
        "the door is stuck",
        "rbx status",
        "No Studio",
        &versioned,
        "- `crashes/own.json`",
    ] {
        assert!(all.contains(wanted), "{wanted}: {all}");
    }
    assert!(!all.contains(secret), "{all}");
    fs::remove_file(folder.join("transcript.md")).unwrap();
    fs::write(folder.join("private.txt"), "not a part").unwrap();

    let store = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", store.local_addr().unwrap());
    let answers = [
        ("500 Oops", r#"{"error":"the store is full"}"#.to_string()),
        (
            "200 OK",
            format!(r#"{{"ok":true,"id":"{id}","key":"k","bytes":1}}"#),
        ),
    ];
    let serves = std::thread::spawn(move || {
        answers.map(|(status, body)| {
            let (mut stream, _) = store.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let (mut head, mut line) = (String::new(), String::new());
            while reader.read_line(&mut line).unwrap() > 2 {
                head += &std::mem::take(&mut line).to_lowercase();
            }
            let length = head
                .split_once("content-length: ")
                .unwrap()
                .1
                .lines()
                .next();
            let mut sent = vec![0; length.unwrap().parse().unwrap()];
            reader.read_exact(&mut sent).unwrap();
            let length = body.len();
            let answer = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}"
            );
            stream.write_all(answer.as_bytes()).unwrap();
            sent
        })
    });
    let send = || {
        let done = scratch
            .command(&["report", "--upload", id, "-o", "kept"])
            .current_dir(&game)
            .env("RENIUM_REPORT_ENDPOINT", &address)
            .output()
            .unwrap();
        let said = [done.stdout, done.stderr].concat();
        (
            done.status.success(),
            String::from_utf8_lossy(&said).into_owned(),
        )
    };
    let (ok, said) = send();
    assert!(!ok && said.contains("the store is full"), "{said}");
    assert!(said.contains(&format!("{id}.zip")), "{said}");
    let (ok, said) = send();
    assert!(ok && said.contains(&format!("{id} uploaded")), "{said}");
    assert!(said.contains("private.txt"), "{said}");
    let [_, sent] = serves.join().unwrap();
    let archive = zip::ZipArchive::new(std::io::Cursor::new(sent)).unwrap();
    let names = archive.file_names().collect::<Vec<_>>();
    assert!(names.contains(&"report.md"), "{names:?}");
    assert!(
        !names
            .iter()
            .any(|name| ["transcript.md", "private.txt"].contains(name)),
        "{names:?}"
    );
}

/// A release signed with a key of this test, which the program is told.
#[test]
fn an_update_says_what_it_would_install_from_a_signed_release_alone() {
    use ed25519_dalek::SigningKey;

    let (scratch, game) = project("signed-release");
    let key = SigningKey::from_bytes(&[7; 32]);
    let public = base64::encode(key.verifying_key().to_bytes());
    let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    let artifact = r#"{"url":"https://example.invalid/a","sha256":"00"}"#;
    let release = |version: &str| {
        let components = format!(
            r#"{{"{platform}":{{"cli":{artifact},"plugin":{artifact},"extension":{artifact}}}}}"#
        );
        let file = format!("release-{version}.json");
        fs::write(game.join(&file), signed_release(&key, version, &components)).unwrap();
        file
    };
    let update = |key: &str, args: &[&str]| {
        let mut command = scratch.command(&[&["--output-mode", "json"], args].concat());
        let done = command
            .current_dir(&game)
            .env("RENIUM_UPDATE_PUBLIC_KEY", key)
            .env("RENIUM_DAEMON_NAME", "program-test")
            .output()
            .unwrap();
        Told {
            ok: done.status.success(),
            out: String::from_utf8(done.stdout).unwrap(),
            err: String::from_utf8(done.stderr).unwrap(),
        }
    };
    let (newer, older) = (release("99.0.0"), release("0.0.1"));

    let told = update(&public, &["upd", "check", "--json", "--manifest", &newer]).json();
    assert_eq!(told["updateAvailable"], true, "{told}");
    let foreign = base64::encode(SigningKey::from_bytes(&[8; 32]).verifying_key().to_bytes());
    let refused = update(&foreign, &["upd", "check", "--json", "--manifest", &newer]);
    assert!(
        !refused.ok && refused.err.contains("signature"),
        "{}",
        refused.err
    );

    let dry = [
        "upd",
        "apply",
        "--dry-run",
        "--component",
        "cli",
        "--local-places",
        "leave-open",
    ];
    let told = update(&public, &[&dry[..], &["--manifest", &newer]].concat()).json();
    assert!(told["components"].to_string().contains("cli"), "{told}");
    assert_eq!(
        (&told["dryRun"], &told["version"]),
        (&true.into(), &"99.0.0".into())
    );
    let back = update(&public, &[&dry[..], &["--manifest", &older]].concat());
    assert!(!back.ok && back.err.contains("--force"), "{}", back.err);
    let back = ["upd", "apply", "--dry-run", "--force", "--manifest", &older];
    assert_eq!(update(&public, &back).json()["version"], "0.0.1");

    // A release can name the oldest version that is still supported.
    let checked = |minimum: &str, key: &SigningKey| {
        use ed25519_dalek::Signer;
        let mut manifest: Value =
            serde_json::from_slice(&fs::read(game.join(&newer)).unwrap()).unwrap();
        let signed = key.sign(format!("renium-minimum-version:{minimum}").as_bytes());
        manifest["minimumVersion"] = minimum.into();
        manifest["minimumVersionSignature"] = base64::encode(signed.to_bytes()).into();
        let record = scratch.state().join("update-check.json");
        let mut checked: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
        checked.as_object_mut().unwrap().remove("error");
        checked["manifest"] = manifest;
        fs::write(record, checked.to_string()).unwrap();
        update(&public, &["f", "Workspace", "-n", "Door"])
    };
    let refused = checked("98.0.0", &key);
    assert!(
        !refused.ok
            && refused
                .err
                .contains("the oldest supported version is 98.0.0"),
        "{}",
        refused.err
    );
    let check = ["upd", "check", "--json", "--manifest", &newer];
    update(&public, &check).success();
    checked("0.0.2", &key).success();
    checked("98.0.0", &SigningKey::from_bytes(&[8; 32])).success();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let editor = scratch.0.join("code");
        fs::write(&editor, "#!/bin/sh\necho 1.90.0\necho abc\necho x64\n").unwrap();
        fs::set_permissions(&editor, fs::Permissions::from_mode(0o755)).unwrap();
        let editor = editor.to_string_lossy().into_owned();
        let folder = scratch.0.join("extensions");
        fs::create_dir_all(folder.join("local.renium-0.0.1")).unwrap();
        let folder = folder.to_string_lossy().into_owned();
        let of_editor = [
            "upd",
            "apply",
            "--dry-run",
            "--component",
            "extension",
            "--extension-root",
            &folder,
            "--editor-cli",
            &editor,
            "--manifest",
            &newer,
        ];
        let told = update(&public, &of_editor);
        let said = format!("{}{}", told.out, told.err);
        assert!(said.contains("x86_64") || said.contains("99.0.0"), "{said}");
    }
}

/// The copy of a turn, which needs no Studio as long as it has no minutes.
#[test]
fn a_copy_of_the_project_is_made_for_a_name_and_brought_back() {
    let (scratch, game) = project("turn-copy");
    let made = run(&scratch, &game, &["turn", "doors", "--copy"]).json();
    let copy = Path::new(made["copy"].as_str().unwrap()).to_path_buf();
    let script = "src/Workspace/Main.server.luau";
    fs::write(copy.join(script), "print(\"from the copy\")\n").unwrap();
    let kept = run(&scratch, &game, &["turn", "doors", "--keep"]).json();
    assert!(
        kept["kept"].to_string().contains("Main.server.luau"),
        "{kept}"
    );
    let text = fs::read_to_string(game.join(script)).unwrap();
    assert!(text.contains("from the copy"), "{text}");
    run(&scratch, &game, &["dm", "stop"]);
    let all = run(&scratch, &game, &["dm", "status", "--all"]);
    assert!(!all.out.contains("alive=true"), "{}", all.out);
}

/// What the editor extension asks `rbx ed` for its tree.
struct Tree {
    program: std::process::Child,
    answers: std::io::Lines<std::io::BufReader<std::process::ChildStdout>>,
    ids: std::collections::HashMap<String, Value>,
}

impl Tree {
    fn of(scratch: &Scratch, game: &Path, parent: u32) -> Self {
        let parent = parent.to_string();
        let args = ["ed", "-r", ".", "-d", "src", "-s", "Workspace,Lighting"];
        let mut program = scratch
            .command(&args)
            .args(["--parent-pid", &parent])
            .current_dir(game)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let answers = std::io::BufReader::new(program.stdout.take().unwrap()).lines();
        let ids = std::collections::HashMap::new();
        Self {
            program,
            answers,
            ids,
        }
    }

    #[track_caller]
    fn told(&mut self, line: &str) -> Value {
        writeln!(self.program.stdin.as_mut().unwrap(), "{line}").unwrap();
        serde_json::from_str(&self.answers.next().unwrap().unwrap()).unwrap()
    }

    #[track_caller]
    fn ask(&mut self, asked: &str, mut with: Value) -> Value {
        with["t"] = asked.into();
        with["id"] = 7.into();
        let told = self.told(&with.to_string());
        assert_eq!(told["requestId"], 7, "{told}");
        told
    }

    /// The same of the row that was last shown with this name.
    #[track_caller]
    fn ask_of(&mut self, asked: &str, name: &str, mut with: Value) -> Value {
        with["n"] = self.ids[name].clone();
        self.ask(asked, with)
    }

    /// Each row of an answer: its depth, its name and what is set of it.
    #[track_caller]
    fn rows(&mut self, told: &Value) -> String {
        const SHOWN: [(u64, char); 5] = [(2, '>'), (8, 'v'), (16, '*'), (32, 'x'), (256, '-')];
        let mut rows = Vec::new();
        for row in told["rows"].as_array().expect("rows") {
            let (name, set) = (row[2].as_str().unwrap(), row[7].as_u64().unwrap());
            self.ids.insert(name.to_owned(), row[0].clone());
            let set = SHOWN.iter().filter(|(bit, _)| set & bit != 0);
            let set = set.map(|(_, sign)| *sign).collect::<String>();
            rows.push(format!("{}{name}{set}", row[5]));
        }
        rows.join(" ")
    }
}

fn json(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

fn shows_what_was_chosen(tree: &mut Tree) {
    let told = tree.ask_of("det", "Door", json("{}"));
    let door = &told["details"];
    assert_eq!(door["pathSegments"], json(r#"["Workspace","Door"]"#));
    assert_eq!(door["properties"]["Transparency"], 0.5);
    assert_eq!(door["parentId"], tree.ids["Workspace"]);
    let told = tree.ask_of("det", "Main", json("{}"));
    let source = told["details"]["sourcePath"].as_str().unwrap();
    assert!(source.ends_with("Main.server.luau"), "{source}");
    let told = tree.ask_of("det", "Lighting", json("{}"));
    assert_eq!(told["details"]["kind"], "service");
    let told = tree.ask("det", json(r#"{"n":"Workspace:gone"}"#));
    assert_eq!(told["code"], "not_found");
}

fn finds_by_name(tree: &mut Tree) {
    let told = tree.ask("ss", json(r#"{"q":"a","sid":3}"#));
    assert_eq!(
        (&told["searchId"], &told["matchCount"]),
        (&3.into(), &5.into())
    );
    let told = tree.ask("sr", json(r#"{"a":0,"c":50}"#));
    assert_eq!(told["matchCount"], 5);
    assert_eq!(
        tree.rows(&told),
        "0Workspace>v* 1Yard>v*- 2Gate*- 2Lamp*- 1Main*x-"
    );
    let told = tree.ask_of("col", "Yard", json(r#"{"m":"search"}"#));
    assert_eq!(tree.rows(&told), "0Workspace>v* 1Yard>*- 1Main*x-");
    for (from, step, to) in [
        ("Workspace", 1, "Yard"),
        ("Yard", 1, "Main"),
        ("Main", 1, "Workspace"),
        ("Workspace", -1, "Main"),
        ("Yard", -1, "Workspace"),
        ("Main", -1, "Yard"),
    ] {
        let told = tree.ask_of("sm", from, serde_json::json!({ "d": step }));
        assert_eq!(told["nodeId"], tree.ids[to], "{from} {step}");
    }
    assert_eq!(tree.ask("cs", json("{}"))["totalRows"], 5);
}

#[test]
fn the_editor_opens_searches_and_follows_the_tree() {
    let (scratch, game) = project("program-tree");
    for args in [
        &["ba", "Workspace", "-n", "Yard", "-c", "Folder"][..],
        &["ba", "Workspace.Yard", "-n", "Gate", "-c", "Part"],
        &["ba", "Workspace.Yard", "-n", "Lamp", "-c", "Part"],
        &["bs", "Workspace", "Main", "-p", "Enabled=false"],
    ] {
        run(&scratch, &game, args).success();
    }
    let all = json(r#"{"a":0,"c":50}"#);
    let mut tree = Tree::of(&scratch, &game, std::process::id());

    assert_eq!(tree.ask("init", all.clone())["totalRows"], 2);
    let told = tree.ask("rows", all.clone());
    assert_eq!(tree.rows(&told), "0Workspace> 0Lighting");
    let told = tree.ask_of("exp", "Workspace", all.clone());
    let closed = "0Workspace>v 1Yard>- 1Door- 1Mainx- 0Lighting";
    assert_eq!(tree.rows(&told), closed);
    let told = tree.ask_of("exp", "Yard", json(r#"{"a":1,"c":3}"#));
    assert_eq!(tree.rows(&told), "1Yard>v- 2Gate- 2Lamp-");
    assert_eq!((&told["start"], &told["totalRows"]), (&1.into(), &7.into()));
    let told = tree.ask_of("col", "Yard", all.clone());
    assert_eq!(tree.rows(&told), closed);

    shows_what_was_chosen(&mut tree);
    finds_by_name(&mut tree);

    let told = tree.ask_of("rv", "Lamp", json("{}"));
    assert_eq!(
        (&told["rowIndex"], &told["totalRows"]),
        (&3.into(), &7.into())
    );
    run(&scratch, &game, &["rm", "Workspace.Yard.Gate"]).success();
    let told = tree.ask("rl", json(r#"{"s":["Workspace"]}"#));
    assert_eq!(
        (&told["type"], &told["totalRows"]),
        (&"ready".into(), &6.into())
    );
    let told = tree.ask("rows", all);
    assert_eq!(
        tree.rows(&told),
        "0Workspace>v 1Yard>v- 2Lamp- 1Door- 1Mainx- 0Lighting"
    );

    assert_eq!(tree.told("{")["code"], "bad_json");
    assert_eq!(tree.ask("none", json("{}"))["code"], "unknown_request");
    assert_eq!(tree.ask("exp", json("{}"))["code"], "bad_request");
    let mut open = tree.program.stdin.take().unwrap();
    writeln!(open, r#"{{"t":"quit","id":8}}"#).unwrap();
    assert!(tree.answers.next().is_none(), "it goes on");
    assert!(tree.program.wait().unwrap().success());

    // Its editor is gone, though the way to it is still open.
    let mut editor = scratch
        .command(&["--version"])
        .stdout(Stdio::null())
        .spawn();
    let editor = editor.as_mut().unwrap();
    editor.wait().unwrap();
    let mut left = Tree::of(&scratch, &game, editor.id());
    assert!(left.program.wait().unwrap().success());
}

#[cfg(target_os = "macos")]
#[test]
fn the_program_exports_nothing_that_macos_looks_up_at_each_start() {
    let bytes = fs::read(scratch::renium()).unwrap();
    let number = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
    let mut at = 32;
    let mut exports = None;
    for _ in 0..number(16) {
        match number(at) {
            0x22 | 0x8000_0022 => exports = Some(number(at + 44)),
            0x8000_0033 => exports = Some(number(at + 12)),
            _ => {}
        }
        at += number(at + 4) as usize;
    }
    assert!(exports.is_some_and(|size| size < 1024), "{exports:?}");
}

/// The Explorer of the editor follows the pointer with it during a drag.
#[cfg(windows)]
#[test]
fn the_pointer_is_told_over_and_over() {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;
    // A desktop that nobody sees has none.
    if unsafe { GetCursorPos(&mut POINT { x: 0, y: 0 }) } == 0 {
        return;
    }
    let scratch = Scratch::new("pointer");
    scratch.checked_for_updates();
    let mut told = scratch.command(&["cursor-poll", "--interval-ms", "5"]);
    let mut told = told.stdout(Stdio::piped()).spawn().unwrap();
    let lines = std::io::BufReader::new(told.stdout.take().unwrap()).lines();
    let numbers = |line: std::io::Result<String>| {
        let numbers = line.unwrap();
        let numbers = numbers.split(',').map(|number| number.parse::<i32>());
        numbers.map(Result::unwrap).count()
    };
    assert_eq!(lines.take(3).map(numbers).collect::<Vec<_>>(), [7, 7, 7]);
    told.kill().unwrap();
    told.wait().unwrap();
}

/// `rbx ck -- COMMAND`: the script runs, what reads files reads them, and
/// everything else of Renium in it is only checked.
#[test]
fn a_rehearsed_script_changes_nothing_and_names_what_is_wrong() {
    let (scratch, game) = project("program-rehearsal");
    // `sort` of Windows takes two bytes for one letter of UTF-16.
    let copy = if cfg!(windows) { "type" } else { "cat" };
    let copy = format!("{copy} seen.txt > used.txt");
    let lines = [
        "rbx tr Workspace > tree.txt",
        "rbx ba Workspace -n Made -c Folder",
        "rbx l \"return 1\" > one.txt",
        "rbx l \"return 5 + 5\" -o seen.txt",
        &copy,
        "rbx l \"return 5 + 5\" -o made.txt",
        "rbx l \"return 5 + 5\" -o taken.txt",
        if cfg!(windows) {
            "del taken.txt"
        } else {
            "rm taken.txt"
        },
    ];
    fs::write(game.join("seen.txt"), "the real result\n").unwrap();
    fs::write(game.join("go.bat"), lines.join("\n")).unwrap();
    let mut wrong = "rbx l \"return (\"\nrbx l \"return Nobody\"\nrbx ba --nmae A".to_owned();
    let mut reasons = vec!["syntax error", "Nobody is nil", "did you mean --name?"];
    if cfg!(windows) {
        wrong += "\nrbx l \"return \"a b\" .. x\"";
        reasons.push("removed the double quotes");
    }
    fs::write(game.join("bad.bat"), wrong).unwrap();
    let rehearse = |script: &str| {
        let shell: &[&str] = if cfg!(windows) {
            &["cmd", "/q", "/c"]
        } else {
            &["sh"]
        };
        let begin = ["ck", "--say", "return 5 + 5=7", "--"];
        run(&scratch, &game, &[&begin, shell, &[script]].concat())
    };
    let before = run(&scratch, &game, &["tr", "Workspace"]);
    let last = |told: &Told| -> Value {
        let line = told.out.lines().last().unwrap();
        serde_json::from_str(line).unwrap_or_else(|_| panic!("{}{}", told.out, told.err))
    };
    let told = rehearse("go.bat");
    assert!(told.ok, "{}{}", told.out, told.err);
    let told = last(&told);
    assert_eq!((&told["ok"], &told["commands"]), (&true.into(), &6.into()));
    let wrote = |file: &str| fs::read_to_string(game.join(file)).unwrap();
    assert_eq!(wrote("tree.txt"), before.out);
    assert!(wrote("one.txt").contains(r#""rehearsed":true"#));
    assert_eq!(wrote("used.txt").trim(), "7");
    assert_eq!(wrote("seen.txt"), "the real result\n");
    assert!(!game.join("made.txt").exists());

    let told = rehearse("bad.bat");
    assert!(!told.ok);
    let answer = last(&told);
    assert_eq!(
        (&answer["ok"], &answer["commands"]),
        (&false.into(), &reasons.len().into())
    );
    for (place, why) in reasons.iter().enumerate() {
        let told = answer["wrong"][place].as_str().unwrap();
        assert!(told.contains(why), "{told}");
    }
    assert_eq!(run(&scratch, &game, &["tr", "Workspace"]).out, before.out);

    // What the script itself ends with counts beside its commands.
    let again = "rbx l \"return 1\"\n".repeat(3);
    let without_end = match cfg!(windows) {
        true => ":again\nrbx l \"return 1\"\ngoto again",
        false => "while :; do rbx l \"return 1\"; done",
    };
    for (script, ok, tells) in [
        (
            "rbx l \"return (\"\nexit 0",
            false,
            [("wrong", "syntax error"), ("note", "")],
        ),
        ("exit 3", false, [("ended", "3"), ("note", "")]),
        (
            "echo hello",
            true,
            [("note", "it ran no rbx command"), ("wrong", "")],
        ),
        (
            &*format!("{again}exit 3"),
            false,
            [("note", "every rbx command is right"), ("ended", "3")],
        ),
        (
            without_end,
            false,
            [("wrong", "asked 100 times"), ("note", "")],
        ),
    ] {
        fs::write(game.join("end.bat"), script).unwrap();
        let told = rehearse("end.bat");
        let answer = last(&told);
        assert_eq!(
            (told.ok, &answer["ok"]),
            (ok, &ok.into()),
            "{script}: {answer}"
        );
        for (key, says) in tells {
            let said = answer.get(key).map(Value::to_string).unwrap_or_default();
            let fits = if says.is_empty() {
                said.is_empty()
            } else {
                said.contains(says)
            };
            assert!(fits, "{script}: {answer}");
        }
    }
}

/// A Studio at the window for signing in never connects: only its process can
/// be ended, and nothing else may take it for one to end.
#[cfg(target_os = "linux")]
#[test]
fn a_forced_close_ends_a_studio_that_waits_for_a_sign_in() {
    use std::os::unix::process::CommandExt as _;
    let (scratch, game) = project("sign-in");
    let place = game.join("Game.rbxl");
    let built = run(&scratch, &game, &["bep", "-o", "Game.rbxl"]);
    assert!(built.ok, "{}{}", built.out, built.err);
    // It ends with its input, so also when the test fails.
    let stands_in = scratch.0.join("studio.py");
    let script = "import sys, threading
log = open(sys.argv[2], 'w')
print('t,4 [FLog::StudioKeyEvents] show login dialog', file=log, flush=True)
threading.Thread(target=sys.stdin.read).start()
print('asks', flush=True)
";
    fs::write(&stands_in, script).unwrap();
    let mut studio = std::process::Command::new("python3")
        .arg0("RobloxStudioBeta.exe")
        .args([&stands_in, &place])
        .arg(scratch.0.join("0.1_20261224T000100Z_Studio_1_last.log"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut said = String::new();
    let mut told = std::io::BufReader::new(studio.stdout.as_mut().unwrap());
    told.read_line(&mut said).unwrap();
    assert_eq!(said, "asks\n");
    let record = scratch.0.join("daemon.json");
    let asked = |words: &[&str]| {
        let done = scratch
            .command(words)
            .current_dir(&game)
            .env("RENIUM_DAEMON_NAME", "sign-in")
            .env("RENIUM_DAEMON_FILE", &record)
            .env("RENIUM_PLACE", &place)
            .output()
            .unwrap();
        let said = [done.stdout, done.stderr].concat();
        (
            done.status.success(),
            String::from_utf8_lossy(&said).into_owned(),
        )
    };
    // While another test has a Studio of this name starting, a command waits
    // for that one.
    let mut said = String::new();
    let tells = (0..4).any(|_| {
        let (ok, told) = asked(&["l", "return 1"]);
        let waited = record.exists();
        said = format!("{told}\na daemon was started to wait for it: {waited}");
        if waited {
            asked(&["dm", "stop", "sign-in", "--force"]);
            let _ = fs::remove_file(&record);
        }
        !ok && !waited && told.contains("signed out")
    });
    assert!(tells, "{said}");
    assert!(studio.try_wait().unwrap().is_none(), "{said}");
    let (ok, said) = asked(&["sx", "--terminate"]);
    assert!(ok, "{said}");
    let asked_at = std::time::Instant::now();
    while studio.try_wait().unwrap().is_none() {
        assert!(asked_at.elapsed().as_secs() < 10, "{said}");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    asked(&["dm", "stop", "sign-in", "--force"]);
}

/// The folders of a command are deleted beside its work. One that an ended
/// program left goes with them, and takes longer than the rest of the command.
#[test]
fn a_command_ends_once_its_folders_are_gone() {
    let (scratch, game) = project("discards");
    run(&scratch, &game, &["bep", "-o", "built.rbxl"]).success();
    let left = game.join(".renium/.renium-trash-99999998-1-0");
    fs::create_dir_all(&left).unwrap();
    for number in 0..if cfg!(windows) { 3_000 } else { 30_000 } {
        fs::write(left.join(number.to_string()), "").unwrap();
    }
    run(&scratch, &game, &["pi", "built.rbxl"]).success();
    assert!(!left.exists());
}

/// A daemon at rest that holds more than it may starts another one, which
/// takes over its ports, and ends.
#[test]
fn a_daemon_that_holds_too_much_is_followed_by_another() {
    let (scratch, game) = project("program-renewal");
    let record = scratch.0.join("daemon.json");
    let asked = |words: &[&str]| {
        let done = scratch
            .command(&[&["--output-mode", "json"], words].concat())
            .current_dir(&game)
            .env("RENIUM_DAEMON_NAME", "renewed")
            .env("RENIUM_DAEMON_FILE", &record)
            .env("RENIUM_MOST_HELD_MB", "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&done.stderr).into_owned();
        assert!(done.status.success(), "{said}");
        serde_json::from_slice::<Value>(&done.stdout).unwrap()
    };
    let serves = || {
        let text = fs::read(&record).unwrap_or_default();
        serde_json::from_slice::<Value>(&text).unwrap_or_default()
    };
    assert_eq!(asked(&["collab", "status"])["running"], false);
    let first = serves();
    let started = std::time::Instant::now();
    while serves()["pid"] == first["pid"] || serves()["starting"] != false {
        assert!(started.elapsed().as_secs() < 90, "{first}");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let second = serves();
    assert_eq!(asked(&["collab", "status"])["running"], false);
    for same in ["name", "controlPort", "bridgePorts"] {
        assert_eq!(first[same], second[same], "{same}");
    }
    asked(&["dm", "stop", "renewed", "--force"]);
    assert!(!record.exists());
}
