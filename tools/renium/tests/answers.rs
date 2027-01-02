//! What a read or an edit of the files answers, to the letter: how much of a
//! long script, what stands beside it, and what is said where the asked thing
//! is not there.

use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};

mod scratch;

use scratch::{Scratch, Told};

struct Game {
    scratch: Scratch,
    folder: PathBuf,
}

/// A game with a long script, some short ones and a few parts.
fn game(tag: &str) -> Game {
    let scratch = Scratch::new(tag);
    scratch.checked_for_updates();
    let folder = scratch.0.join("game");
    fs::create_dir(&folder).unwrap();
    let game = Game { scratch, folder };
    game.run(&["init"]).success();
    let mut long = "local M = {}\nfunction M.long()\n".to_owned();
    for number in 0..70 {
        writeln!(long, "\tprint({number})").unwrap();
    }
    long += "end\nfunction M.short()\n\treturn wait(2), \"Remotes.Buy\", \"Remotes.Sell\"\nend\nlocal t = {\n";
    for number in 1..=60 {
        writeln!(long, "\t{number},").unwrap();
    }
    long += "}\nreturn M\n";
    let shared = "src/ReplicatedStorage";
    game.write(&format!("{shared}/HonkLong.luau"), &long);
    game.write(
        &format!("{shared}/HonkClient.luau"),
        "return require(script.Parent.HonkLong).short()\n",
    );
    game.write(&format!("{shared}/Touch/init.luau"), "return \"touch\"\n");
    game.write(&format!("{shared}/Touch/Below.luau"), "return \"below\"\n");
    game.run(&[
        "ba",
        "Workspace",
        "-n",
        "Door",
        "-c",
        "Part",
        "-p",
        "Transparency=0.5",
        "-p",
        "Anchored=true",
    ])
    .success();
    for _ in 0..3 {
        game.run(&["ba", "Workspace", "-n", "Spawn", "-c", "Part"])
            .success();
    }
    game
}

impl Game {
    fn run(&self, args: &[&str]) -> Told {
        self.scratch.run(&self.folder, args, "")
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.folder.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.folder.join(path)).unwrap()
    }

    /// The whole answer of a command, and what it says beside it.
    #[track_caller]
    fn answers(&self, line: &[&str], out: &str, beside: &str) {
        let told = self.run(line);
        assert_eq!(told.out.trim_end(), out, "{line:?}: {}", told.err);
        assert!(told.err.contains(beside), "{line:?}: {}", told.err);
        assert_eq!(
            beside.is_empty(),
            told.err.is_empty(),
            "{line:?}: {}",
            told.err
        );
    }
}

const LONG: &str = "src/ReplicatedStorage/HonkLong.luau";

#[test]
fn a_search_prints_as_much_as_its_options_ask_for() {
    let game = game("searched");
    game.answers(
        &["sg", "-oE", r"Remotes\.\w+"],
        &format!("{LONG}\n74-76 short\n75: Remotes.Buy\n75: Remotes.Sell"),
        "",
    );
    game.answers(
        &["sg", "print(40", "--fn"],
        &format!(
            "{LONG}\n2-73 M.long\n40- print(37)\n41- print(38)\n42- print(39)\n43: print(40)\n44- print(41)\n45- print(42)\n46- print(43)"
        ),
        "",
    );
    let whole = game.run(&["sg", "print(40", "--body"]);
    assert_eq!(whole.out.matches("print(").count(), 70, "{}", whole.out);
    let cut = game.run(&["sg", "print(40", "--body", "--limit", "20"]);
    assert!(cut.out.lines().count() <= 22, "{}", cut.out);
    let in_word = format!("{LONG} 70/139 lines");
    game.answers(&["sg", "print", "--in", "Honk", "-c"], &in_word, "");
    game.answers(
        &["sg", "print", "--not", "(4", "-l", "3"],
        &format!("{LONG} 3 of 59\n2-73 long\n3: print(0)\n4: print(1)\n5: print(2)\n3 of 59 lines shown; -l N shows more"),
        "",
    );
    game.answers(
        &["sg", "touch", "--not", "ReplicatedStorage/Touch"],
        "no matches in any letter case",
        "",
    );
    game.answers(
        &["sg", "print", "--offset", "67"],
        &format!("{LONG} 3 of 70\n2-73 long\n70: print(67)\n71: print(68)\n72: print(69)\n68-70 of 70 lines shown"),
        "",
    );
    game.answers(
        &["sg", "print", "src/ReplicatedStorage/HonkClient.luau"],
        "no matches in any letter case in src/ReplicatedStorage/HonkClient.luau",
        "",
    );
    game.answers(
        &["sg", "print(1)|return M"],
        &format!("no literal match; as a pattern (-E):\n{LONG}\n139: return M"),
        "",
    );
    let nowhere = game.run(&["sg", "print", "--in", "Nope"]);
    assert!(
        !nowhere.ok
            && nowhere
                .err
                .contains("--in Nope: no script, folder or instance")
    );
    game.answers(
        &["ss", "Honk"],
        &format!("src/ReplicatedStorage/HonkClient.luau 1 lines\n{LONG} 139 lines"),
        "",
    );
    game.write(
        "src/ReplicatedStorage/Bad.luau",
        "require(1234567)\nloadstring(\"x\")()\n",
    );
    let bad = game.run(&["sg", "--backdoors"]).out;
    assert!(
        bad.contains("runs asset 1234567 of the Creator Store")
            && bad.contains("runs text as code")
            && !bad.contains("HonkLong"),
        "{bad}"
    );
}

#[test]
fn a_long_script_is_read_by_its_outline_and_parts() {
    let game = game("outlined");
    let outline = "2-73 M.long()\n74-76 M.short()\n77-138 t";
    game.answers(
        &["sr", "HonkLong"],
        &format!("139 lines, outline only: sr FILE:A-B or FILE:NAME reads a part, FILE --all everything\n{outline}"),
        "",
    );
    let whole = game.run(&["sr", "HonkLong", "--all"]);
    assert!(whole.out.contains("print(69)") && whole.out.contains("return M"));
    let both = game.run(&["sr", "HonkLong:1-3", "--outline"]).out;
    assert!(
        both.contains(outline) && both.ends_with("local M = {}\nfunction M.long()\n\tprint(0)\n"),
        "{both}"
    );
    let short = "function M.short()\n\treturn wait(2), \"Remotes.Buy\", \"Remotes.Sell\"\nend";
    game.answers(
        &["sr", "HonkLong:short"],
        &format!("74-76/139 M.short\n{short}"),
        "",
    );
    game.answers(
        &["sr", "HonkLong", "--start-line", "74", "--end-line", "76"],
        &format!("74-76/139\n{short}"),
        "",
    );
    let nearest = game.run(&["sr", "HonkLong", "--fn", "shrt"]);
    assert!(
        nearest.out.contains(outline)
            && format!("{}{}", nearest.out, nearest.err).contains(
                "No function or key shrt in src/ReplicatedStorage/HonkLong.luau; nearest: short"
            ),
        "{}{}",
        nearest.out,
        nearest.err
    );
    for name in ["Touch/init.luau", "ReplicatedStorage/Touch/init.luau"] {
        game.answers(&["sr", name], "1-1/1\nreturn \"touch\"", "");
    }
}

/// Of scripts that share a name `--all` prints the short ones, and a very long
/// one by its path alone.
#[test]
fn a_very_long_script_that_shares_its_name_prints_as_its_outline() {
    let game = game("shared-name");
    let long = (0..700).map(|line| format!("print({line})\n"));
    let long = format!("local function draw()\n{}end\n", long.collect::<String>());
    game.write("src/ServerStorage/Screen.luau", &long);
    game.write("src/ReplicatedStorage/Screen.luau", "return \"config\"\n");
    let both = game.run(&["sr", "Screen", "--all"]).out;
    assert!(
        both.contains("return \"config\"")
            && both.contains("702 lines, outline only")
            && !both.contains("print(350)"),
        "{both}"
    );
    let whole = game.run(&["sr", "src/ServerStorage/Screen.luau", "--all"]);
    assert!(whole.out.contains("print(350)"), "{}", whole.out);
}

#[test]
fn a_read_of_what_is_not_there_says_what_is() {
    let game = game("nearest");
    game.answers(
        &["f", "-c", "ServerStorage"],
        "no matches; `-c ServerStorage` asks for the service itself; `ServerStorage --where QUERY` searches below it",
        "",
    );
    for line in [
        &["f", "name:Door", "class:Part"][..],
        &["f", "is:BasePart Transparency>0.2 not tag:Keep"],
        &["tr", "--where", "name:Door"],
        &["in", "Workspace", "--where", "name:Door"],
        &["f", "--contains", "Name=Doo"],
        &["f", "Door", "--all-services"],
    ] {
        game.answers(line, "Workspace.Door Part", "");
    }
    game.answers(
        &["f", "Workspace", "--count-by", "class"],
        "class: 2 different\n4 Part\n1 Workspace",
        "",
    );
    let wrong = game.run(&["f", "Trnsparency>0.2"]);
    assert!(!wrong.ok && wrong.err.contains("nearest: Transparency"));
    game.answers(
        &["bg", "Workspace", "Door"],
        "Workspace.Door Part\nAnchored=true\nTransparency=.5",
        "",
    );
    let some = game.run(&[
        "bg",
        "Workspace",
        "Door",
        "-p",
        "Transparency,Nope",
        "--partial",
    ]);
    assert_eq!(some.json()["missing"], serde_json::json!(["Nope"]));
    assert!(
        !game
            .run(&["bg", "Workspace", "Door", "-p", "Transparency,Nope"])
            .ok
    );
    game.answers(
        &["in", "Workspace", "Door", "--depth", "1"],
        "Door Part",
        "rbx in takes no --depth; this is rbx tr with --depth 1 instead",
    );
    let third = game.run(&["in", "Workspace", "Spawn3"]);
    assert!(third.out.contains("Workspace.Spawn[3]"), "{}", third.out);
    assert!(third.err.contains("Spawn3 is Workspace.Spawn[3]"));
    let several = game.run(&["in", "Workspace", "Spawn"]);
    assert!(
        !several.ok
            && several
                .err
                .contains("Spawn names 3 instances: Workspace.Spawn[1] to Workspace.Spawn[3]"),
        "{}",
        several.err
    );
    let missing = game.run(&["tr", "Workspace.Nope.Deep"]);
    assert!(
        !missing.ok
            && missing
                .err
                .contains("Workspace.Nope.Deep is not in Workspace")
    );
    game.answers(
        &[
            "bb",
            "Workspace",
            "-J",
            r#"[{"type":"search","query":"Door"}]"#,
        ],
        game.run(&[
            "bb",
            "Workspace",
            "-j",
            r#"[{"type":"search","query":"Door"}]"#,
        ])
        .out
        .trim_end(),
        "",
    );
}

#[test]
fn edits_by_pattern_word_and_block_change_what_they_say() {
    let game = game("replaced");
    let said = |line: &[&str], input: &str| {
        let line = [&["se"], line, &["--no-push"]].concat();
        let told = game.scratch.run(&game.folder, &line, input);
        assert!(told.ok, "{line:?}: {}{}", told.out, told.err);
        told.out
    };
    let edits = |line: &[&str], count: usize| {
        let out = said(line, "");
        assert!(out.contains(&format!("{count} edits")), "{line:?}: {out}");
    };
    edits(
        &["-E", "HonkLong", r"print\((\d)\)", "warn($1)", "--all"],
        10,
    );
    assert!(game.read(LONG).contains("\twarn(9)\n\tprint(10)"));
    edits(&["-w", "HonkLong", "warn", "print", "--all"], 10);
    edits(&["src/ReplicatedStorage", "print", "warn", "--all"], 70);
    let client = "src/ReplicatedStorage/HonkClient.luau";
    for between in ["===", "======="] {
        let (old, new) = ("short()", "short(1)");
        let (old, new) = if between == "===" {
            (old, new)
        } else {
            (new, old)
        };
        said(
            &["HonkClient", "-f", "-"],
            &format!("{old}\n{between}\n{new}\n"),
        );
        let line = format!("return require(script.Parent.HonkLong).{new}\n");
        assert_eq!(game.read(client), line, "{between}");
    }
    said(&["--strict", "src/ReplicatedStorage"], "");
    assert!(game.read(client).starts_with("--!strict\n"));
    let refused = game.run(&["se", "HonkClient", "nothing like it", "x", "--no-push"]);
    assert!(!refused.ok, "{}", refused.out);
    assert!(
        format!("{}{}", refused.out, refused.err).contains("nothing written"),
        "{}{}",
        refused.out,
        refused.err
    );
}

/// What a broken or hostile file says makes nobody take its memory or crash.
#[test]
fn a_damaged_file_is_refused_by_its_name() {
    let game = game("damaged");
    game.run(&["bep", "-o", "whole.rbxl"]).success();
    let whole = fs::read(game.folder.join("whole.rbxl")).unwrap();
    for length in [0, 10, 31, 60, 300] {
        fs::write(game.folder.join("cut.rbxl"), &whole[..length]).unwrap();
        for command in [
            &["q", "cut.rbxl", "Door"][..],
            &["v", "cut.rbxl"],
            &["cmp", "cut.rbxl"],
        ] {
            let told = game.run(command);
            assert!(
                !told.ok && told.err.contains("cut.rbxl"),
                "{command:?} {length}: {}{}",
                told.out,
                told.err
            );
            assert!(!told.err.contains("crashed"), "{}", told.err);
        }
    }
    // It says that it holds two thousand million of everything.
    let mut lies = b"<roblox!\x89\xff\x0d\x0a\x1a\x0a\x00\x00".to_vec();
    lies.extend([
        0xff, 0xff, 0xff, 0x7f, 0xff, 0xff, 0xff, 0x7f, 0, 0, 0, 0, 0, 0, 0, 0,
    ]);
    lies.extend(*b"SSTR\x00\x00\x00\x00\xff\xff\xff\x7f\x00\x00\x00\x00");
    fs::write(game.folder.join("lies.rbxm"), lies).unwrap();
    let told = game.run(&["v", "lies.rbxm"]);
    assert!(
        !told.ok && told.err.contains("lies.rbxm"),
        "{}{}",
        told.out,
        told.err
    );
    assert!(!told.err.contains("crashed"), "{}", told.err);
}

#[test]
fn a_folder_is_taken_in_by_the_order_of_its_names() {
    let game = game("ordered");
    let from = game.scratch.0.join("lib");
    fs::create_dir(&from).unwrap();
    for name in ["c", "a", "b"] {
        fs::write(from.join(format!("{name}.luau")), "return 1\n").unwrap();
    }
    let told = game.run(&[
        "ip",
        at(&from),
        "--destination",
        "src/ServerStorage/Lib",
        "--dry-run",
    ]);
    assert_eq!(
        told.json()["create"],
        serde_json::json!(["a.luau", "b.luau", "c.luau"])
    );
    assert!(!game.folder.join("src/ServerStorage/Lib").exists());
}

fn at(path: &Path) -> &str {
    path.to_str().unwrap()
}

#[test]
fn a_check_without_changes_takes_the_whole_project_and_a_strict_one_its_types() {
    let game = game("checked");
    let all = game.run(&["ck"]).json();
    assert_eq!(
        (&all["ok"], &all["checked"]),
        (&true.into(), &4.into()),
        "{all}"
    );
    let source = game.read("src/ReplicatedStorage/HonkClient.luau");
    let broken = game.run(&["ck", "--with", "HonkClient=broken.luau"]);
    assert!(!broken.ok, "there is no broken.luau");
    game.write("broken.luau", "return (\n");
    let broken = game.run(&["ck", "--with", "HonkClient=broken.luau"]);
    assert!(
        !broken.ok && broken.out.contains("HonkClient"),
        "{}{}",
        broken.out,
        broken.err
    );
    assert_eq!(game.read("src/ReplicatedStorage/HonkClient.luau"), source);
}
