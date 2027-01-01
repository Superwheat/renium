//! Git calls Renium itself for the stores: these tests run the two programs
//! together, as a project in a repository has them.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

const STORE: &str = "instances/Workspace.renium";

/// A project in a repository, in a folder whose name a shell would part, and
/// the home of every program started there.
struct Repository {
    home: PathBuf,
    root: PathBuf,
}

impl Repository {
    fn new(tag: &str) -> Self {
        let home = std::env::temp_dir().join(format!("renium-git-{tag}-{}", std::process::id()));
        let root = home.join("my $game");
        fs::create_dir_all(root.join("src")).unwrap();
        let repository = Self { home, root };
        repository.write("renium.project.jsonc", "{\"schemaVersion\": 1}\n");
        repository.git(&["init", "-q"]);
        repository.git(&["checkout", "-q", "-b", "main"]);
        repository
    }

    fn write(&self, file: &str, text: &str) {
        let file = self.root.join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }

    fn read(&self, file: &str) -> String {
        fs::read_to_string(self.root.join(file)).unwrap()
    }

    /// Runs `program` in `folder`: whether it went well, and what it printed.
    fn run(&self, folder: &Path, program: &Path, args: &[&str]) -> (bool, String) {
        let mut command = Command::new(program);
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
        for name in ["HOME", "USERPROFILE", "LOCALAPPDATA", "APPDATA"] {
            command.env(name, &self.home);
        }
        for name in ["XDG_DATA_HOME", "XDG_CONFIG_HOME", "XDG_STATE_HOME"] {
            command.env_remove(name);
        }
        let output = command
            .args(args)
            .current_dir(folder)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("RENIUM_DAEMON_NAME", "git-test")
            .env("RENIUM_NO_AUDIO_HELPERS", "1")
            .output()
            .unwrap();
        let said =
            String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
        (output.status.success(), said.into_owned())
    }

    fn try_git(&self, args: &[&str]) -> (bool, String) {
        let who = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
        self.run(&self.root, Path::new("git"), &[&who, args].concat())
    }

    #[track_caller]
    fn git(&self, args: &[&str]) -> String {
        let (ran, said) = self.try_git(args);
        assert!(ran, "git {args:?}: {said}");
        said
    }

    fn try_rbx(&self, args: &[&str]) -> (bool, String) {
        self.run(&self.root, &renium(), args)
    }

    #[track_caller]
    fn rbx(&self, args: &[&str]) -> String {
        let (ran, said) = self.try_rbx(args);
        assert!(ran, "rbx {args:?}: {said}");
        said
    }

    fn commit(&self, subject: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-qm", subject]);
    }

    fn add(&self, name: &str, value: &str) {
        let value = format!("Value={value}");
        let class = ["-c", "StringValue", "-p", &value];
        self.rbx(&[&["ba", "Workspace", "-n", name][..], &class].concat());
    }

    fn set(&self, name: &str, value: &str) {
        self.rbx(&["bs", "Workspace", name, "-p", "Value", "--str", value]);
    }

    fn value(&self, name: &str) -> String {
        let said = self.rbx(&["bg", "Workspace", name, "Value"]);
        said.trim().trim_matches('"').to_string()
    }
}

impl Drop for Repository {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.home);
    }
}

fn renium() -> PathBuf {
    std::env::var_os("CARGO_BIN_EXE_renium")
        .map_or_else(|| env!("CARGO_BIN_EXE_renium").into(), PathBuf::from)
}

#[test]
fn a_repository_is_set_up_beside_the_rules_it_has() {
    let repository = Repository::new("set-up");
    repository.write(".gitignore", "notes.txt\n*.rbxl");
    repository.write(".gitattributes", "*.png -diff\n");
    repository.add("Sign", "hello");
    let set_up = |more: &[&str]| -> Value {
        let said = repository.rbx(&[&["--output-mode", "json", "vci"], more].concat());
        serde_json::from_str(said.lines().next_back().unwrap()).unwrap()
    };
    let first = set_up(&["--remote", "https://example.com/one.git"]);
    assert_eq!(first["wroteGitattributes"], true, "{first}");
    assert_eq!(first["storesKeptBinary"], json!([]), "{first}");
    assert!(
        repository
            .read(".gitignore")
            .starts_with("notes.txt\n*.rbxl\n")
    );
    assert!(
        repository
            .read(".gitattributes")
            .starts_with("*.png -diff\n")
    );
    let rules = [".gitignore", ".gitattributes", ".renium/.gitignore"];
    let written = rules.map(|file| repository.read(file));
    let second = set_up(&["--remote", "https://example.com/two.git"]);
    assert_eq!(second["wroteGitattributes"], false, "{second}");
    assert_eq!(second["gitignoreAddedLines"], json!([]), "{second}");
    assert_eq!(rules.map(|file| repository.read(file)), written);
    let remotes = repository.git(&["remote", "-v"]);
    assert!(
        remotes.contains("two.git") && !remotes.contains("one.git"),
        "{remotes}"
    );
    repository.write("place.rbxl", "");
    repository.write(".renium/cache/map.json", "");
    repository.commit("all");
    let held = repository.git(&["ls-files"]);
    let held = held.lines().collect::<Vec<_>>();
    assert!(held.contains(&STORE), "{held:?}");
    let left_out = |file: &&str| file.contains("place.rbxl") || file.contains(".renium/cache");
    assert!(!held.iter().any(left_out), "{held:?}");
}

#[test]
fn branches_merge_and_a_conflict_is_decided_where_git_calls_renium() {
    let repository = Repository::new("merge");
    repository.add("Sign", "first");
    repository.add("Lamp", "off");
    repository.rbx(&["vci"]);
    repository.commit("first");
    let (text, file) = (
        repository.git(&["cat-file", "blob", &format!("HEAD:{STORE}")]),
        fs::read(repository.root.join(STORE)).unwrap(),
    );
    assert!(text.contains("\n  Value = \"first\"\n"), "{text}");
    assert!(!file.starts_with(b"# Renium store"));

    repository.git(&["checkout", "-q", "-b", "other"]);
    repository.set("Lamp", "on");
    let shown = repository.git(&["diff"]);
    assert!(
        shown.contains("-  Value = \"off\"") && shown.contains("+  Value = \"on\""),
        "{shown}"
    );
    let hunk = shown.lines().find(|line| line.starts_with("@@")).unwrap();
    assert!(
        hunk.contains("@@ Workspace [Workspace]"),
        "a hunk names an instance: {hunk}"
    );
    repository.commit("the lamp");
    repository.git(&["checkout", "-q", "main"]);
    assert_eq!(repository.value("Lamp"), "off");
    repository.set("Sign", "mine");
    repository.commit("the sign");
    repository.git(&["merge", "-q", "--no-edit", "other"]);
    assert_eq!(
        ["Sign", "Lamp"].map(|name| repository.value(name)),
        ["mine", "on"]
    );

    repository.git(&["checkout", "-q", "other"]);
    repository.set("Sign", "theirs");
    repository.commit("another sign");
    let (merged, said) = repository.try_git(&["rebase", "main"]);
    assert!(!merged, "{said}");
    let asked = repository.try_rbx(&["vcm", "--staged", STORE]);
    for part in ["Sign", "mine", "theirs", "--resolve"] {
        assert!(!asked.0 && asked.1.contains(part), "{part}: {}", asked.1);
    }
    repository.rbx(&["vcm", "--staged", STORE, "--prefer", "theirs"]);
    repository.git(&["add", "-A"]);
    repository.git(&["-c", "core.editor=true", "rebase", "--continue"]);
    assert_eq!(
        ["Sign", "Lamp"].map(|name| repository.value(name)),
        ["theirs", "on"]
    );
    assert_eq!(repository.git(&["status", "--porcelain"]), "");

    // The first command in a worktree sets that up as well.
    let worktree = repository.home.join("beside");
    let named = worktree.to_str().unwrap();
    repository.git(&["worktree", "add", "-q", named, "main"]);
    let (ran, told) = repository.run(&worktree, &renium(), &["bg", "Workspace", "Sign", "Value"]);
    assert!(ran && told.contains("mine"), "{told}");
    let (ran, told) = repository.run(&worktree, Path::new("git"), &["status", "--porcelain"]);
    assert_eq!((ran, told.as_str()), (true, ""));
}

/// What an undo kept of a file is printed as it is, and a store as its text.
#[test]
fn a_damaged_store_leaves_the_rest_of_a_diff() {
    let repository = Repository::new("damaged");
    repository.add("Sign", "first");
    repository.write("notes.txt", "one\n");
    repository.rbx(&["vci"]);
    repository.commit("first");
    let store = fs::read(repository.root.join(STORE)).unwrap();
    fs::write(repository.root.join(STORE), &store[..store.len() / 2]).unwrap();
    repository.write("notes.txt", "two\n");
    let shown = repository.git(&["diff"]);
    assert!(shown.contains("bytes that cannot be read"), "{shown}");
    assert!(shown.contains("\n+two"), "{shown}");
}

#[test]
fn a_kept_version_is_printed_and_changes_no_file() {
    let repository = Repository::new("kept");
    let script = "src/Workspace/Main.luau";
    repository.write(script, "return 1\n");
    repository.add("Sign", "first");
    repository.set("Sign", "second");
    repository.rbx(&["se", script, "return 1", "return 2"]);
    let print = |file: &str| repository.rbx(&["rev", "--path", file, "--print"]);
    assert_eq!(print(script).trim(), "return 1");
    let store = print(STORE);
    assert!(
        store.contains("Value = \"first\"") && !store.contains("second"),
        "{store}"
    );
    assert_eq!(repository.value("Sign"), "second");
    assert_eq!(repository.read(script), "return 2\n");
    let (ran, said) = repository.try_rbx(&["rev", "--sync", "1-nothing"]);
    assert!(
        !ran && said.contains("1-nothing") && said.contains("--list"),
        "{said}"
    );
}

/// The comment the workflow of `rbx vci --github` writes for a pull request:
/// its own script runs here, for a project that is a folder of the repository.
#[cfg(unix)]
#[test]
fn a_pull_request_is_told_what_it_changes_in_the_game() {
    let repository = Repository::new("pull-request");
    let game = repository.root.join("games/lobby");
    repository.write(
        "games/lobby/renium.project.jsonc",
        "{\"schemaVersion\": 1}\n",
    );
    fs::remove_file(repository.root.join("renium.project.jsonc")).unwrap();
    let rbx = |args: &[&str]| {
        let (ran, said) = repository.run(&game, &renium(), args);
        assert!(ran, "rbx {args:?}: {said}");
    };
    rbx(&["ba", "Workspace", "-n", "House", "-c", "Model"]);
    rbx(&[
        "ba",
        "Workspace",
        "-n",
        "Door",
        "-c",
        "StringValue",
        "-I",
        "House",
        "-p",
        "Value=shut",
    ]);
    rbx(&["vci", "--github"]);
    repository.commit("before");
    let before = repository.git(&["rev-parse", "HEAD"]);
    rbx(&["rn", "Workspace.House", "Castle"]);
    rbx(&[
        "bs",
        "Workspace",
        "Castle.Door",
        "-p",
        "Value",
        "--str",
        "open",
    ]);
    repository.commit("after");
    let after = repository.git(&["rev-parse", "HEAD"]);

    let workflow = repository.read(".github/workflows/renium-game-changes.yml");
    let version = env!("CARGO_PKG_VERSION");
    assert!(workflow.contains(&format!("/v{version}/renium-{version}-linux-x64.zip")));
    let value = |name: &str| {
        let line = workflow
            .lines()
            .find_map(|line| line.trim().strip_prefix(name));
        line.unwrap().trim().trim_matches('"').to_string()
    };
    let project = value("PROJECT: ");
    assert_eq!(project, "games/lobby/renium.project.jsonc");
    let step = workflow
        .split("- name: Compare the game before and after\n")
        .nth(1)
        .unwrap();
    let step = step
        .lines()
        .skip(1)
        .take_while(|line| line.is_empty() || line.starts_with("          "));
    let step = step.map(|line| format!("{}\n", line.trim_start_matches("          ")));
    let runner = repository.home.join("runner");
    fs::create_dir_all(runner.join("renium")).unwrap();
    std::os::unix::fs::symlink(renium(), runner.join("renium/renium")).unwrap();
    let told = |base: &str, head: &str| {
        let set = [
            format!(
                "export BASE={} HEAD={} PROJECT={project}",
                base.trim(),
                head.trim()
            ),
            format!("export RUNNER_TEMP='{}'", runner.display()),
            "export GITHUB_STEP_SUMMARY=\"$RUNNER_TEMP/summary.md\"".to_string(),
        ];
        let script = format!(
            "set -e\n{}\n{}",
            set.join("\n"),
            step.clone().collect::<String>()
        );
        let (ran, said) = repository.run(&repository.root, Path::new("bash"), &["-c", &script]);
        assert!(ran, "{said}");
        fs::read_to_string(runner.join("comment.md")).unwrap()
    };
    let comment = told(&before, &after);
    for part in [
        "<!-- renium game changes -->\n### Changes in the game\n",
        "**games/lobby**",
        "Workspace.Castle (Model): was Workspace.House",
        "shut",
        "open",
    ] {
        assert!(comment.contains(part), "{part}: {comment}");
    }
    assert!(told(&after, &after).contains("Nothing in the game changes."));
}

#[test]
fn a_command_has_deleted_what_it_replaced_when_it_ends() {
    let repository = Repository::new("aside");
    for number in 0..1500 {
        let file = format!("src/ReplicatedStorage/Part{number}.luau");
        repository.write(&file, "return 1\n");
    }
    repository.rbx(&["bep", "-o", "../place.rbxl"]);
    // A later command deletes what an earlier one left.
    for command in [
        ["pi", "../place.rbxl"].as_slice(),
        &["rev", "--sync", "latest"],
    ] {
        repository.rbx(command);
        for folder in [".", "..", ".renium", "src", "instances"] {
            let left = fs::read_dir(repository.root.join(folder)).unwrap();
            let mut left = left.map(|entry| entry.unwrap().file_name());
            let left = left.find(|name| name.to_string_lossy().starts_with(".renium-trash-"));
            assert_eq!(left, None, "in {folder} after {command:?}");
        }
    }
}
