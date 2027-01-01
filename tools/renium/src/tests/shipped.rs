//! What Renium ships and no run shows: its license, sentences of the guides
//! that agents go by, and settings of files that only Studio or GitHub reads.

use std::fs;
use std::path::Path;

fn read(path: &str) -> String {
    let tools = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let path = tools.join(path);
    let text =
        fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    text.replace("\r\n", "\n")
}

#[test]
fn the_license_is_the_plain_agpl() {
    for path in ["../LICENSE", "renium-vscode-extension/LICENSE"] {
        let text = read(path);
        assert!(text.contains("GNU AFFERO GENERAL PUBLIC LICENSE"), "{path}");
        assert!(!text.to_lowercase().contains("commons clause"), "{path}");
    }
    assert!(read("renium-vscode-extension/package.json").contains("\"AGPL-3.0"));
}

#[test]
fn the_guides_say_what_keeps_agents_from_wasted_steps() {
    let guides = crate::project::workflows::guide_texts().collect::<Vec<_>>();
    let text = |name: &str| {
        let found = guides.iter().find(|(guide, _)| guide.ends_with(name));
        found.unwrap_or_else(|| panic!("no guide {name}")).1
    };
    for (guide, sentences) in [
        (
            "RENIUM.md",
            &[
                "**One start.**",
                "No new start.",
                "They go to stderr",
                "Fix every fault a reply names",
                "errors name the choices",
                "`rbx upd apply` when no Play is running, then reread the guides",
                "Skip `status`, `cs`",
                "every match `rbx bs",
            ][..],
        ),
        ("data-inspect.md", &["rbx q Place.rbxl", "rbx cmp studio"]),
    ] {
        for sentence in sentences {
            assert!(text(guide).contains(sentence), "{guide} lacks: {sentence}");
        }
    }
    for topic in [
        "performance",
        "ui",
        "world",
        "gameplay",
        "saves",
        "security",
        "debugging",
        "refactoring",
        "effects",
    ] {
        assert!(
            text(&format!("best-practices/{topic}.md")).len() > 1000,
            "{topic}"
        );
    }
    let (main, all) = (
        text("RENIUM.md").len(),
        guides.iter().map(|(_, text)| text.len()).sum::<usize>(),
    );
    assert!(main * 4 < all, "RENIUM.md is {main} of {all} bytes");
}

/// As flags of Studio they come too late, and nothing in Renium asks Studio
/// how much memory it holds.
#[test]
fn studio_on_a_mac_gives_free_memory_back() {
    let helper = read("renium/native/renium_studio_helper_macos.cpp");
    let start = helper
        .split("static void StartReniumHelper()")
        .nth(1)
        .unwrap();
    for line in [
        "setenv(\"MIMALLOC_PURGE_DELAY\", \"0\", 0);",
        "setenv(\"MIMALLOC_PAGE_COMMIT_ON_DEMAND\", \"1\", 0);",
    ] {
        assert!(start.contains(line), "{line}");
    }
}

#[test]
fn the_notes_of_a_release_begin_with_its_changes() {
    let release = read("../.github/workflows/release.yml");
    let notes = release
        .split("> /tmp/renium-release-notes.md")
        .next()
        .unwrap();
    let notes = &notes[notes.rfind("  {\n").unwrap() + 4..];
    let (changes, install) = notes.split_once("### Install").unwrap();
    assert!(changes.trim_start().starts_with("awk "), "{notes}");
    assert!(changes.contains("changelog.md") && install.contains("Windows"));
}

#[test]
fn the_plugin_has_its_picture_in_the_toolbar() {
    let ui = read("plugin_ws_bridge/BridgeUi.module.luau");
    let (_, icon) = ui
        .split_once("local TOOLBAR_ICON = \"rbxassetid://")
        .unwrap();
    let id = icon.split('"').next().unwrap();
    assert!(id.parse::<u64>().is_ok(), "{id}");
    let (_, button) = ui.split_once("toolbar:CreateButton(").unwrap();
    assert!(button.lines().next().unwrap().ends_with("TOOLBAR_ICON)"));
}

#[test]
fn each_system_gets_the_launcher_and_installer_it_runs() {
    let release = read("../.github/workflows/release.yml");
    let (_, files) = release.split_once("Copy-Item LICENSE $stage").unwrap();
    let (windows, others) = files.split_once("else {").unwrap();
    let others = others.split_once("install-macos.command").unwrap().0;
    let copies = |part: &str| {
        let files = part.lines().filter_map(|line| {
            let line = line
                .trim()
                .strip_prefix("Copy-Item tools/renium/package/")?;
            Some(line.split(' ').next().unwrap().to_owned())
        });
        files.filter(|file| !file.is_empty()).collect::<Vec<_>>()
    };
    assert_eq!(copies(windows), ["rbx.cmd", "install.ps1"]);
    assert_eq!(copies(others), ["rbx", "install.sh"]);

    // The extension finds its program in the folder of its own system.
    let targets = release.lines().filter_map(|line| {
        let (_, rest) = line.split_once("@{ target = '")?;
        let (target, rest) = rest.split_once("'; archive = \"renium-$version-")?;
        Some((target, rest.split_once(".zip").unwrap().0))
    });
    let targets = targets.collect::<Vec<_>>();
    assert_eq!(targets.len(), 6, "{targets:?}");
    for (target, archive) in targets {
        let of = target
            .replace("win32", "windows")
            .replace("darwin", "macos");
        assert_eq!(of, archive);
    }
}
