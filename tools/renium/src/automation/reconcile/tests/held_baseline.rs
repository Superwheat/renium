//! What a baseline holds beside the files, and what stands in its place.
use super::super::held_back::Stood;
use super::super::own_changes::own_changes_beside;
use super::*;
use crate::system::files::sha256_hex;

fn held(text: &str) -> Option<SnapshotEntry> {
    Some(SnapshotEntry::file(text.as_bytes().to_vec()))
}

fn entries<const N: usize>(rows: [(&str, Option<SnapshotEntry>); N]) -> HeldEntries {
    (rows.into_iter())
        .map(|(path, entry)| (path.into(), entry))
        .collect()
}

fn project<const N: usize>(rows: [(&str, &str); N]) -> ProjectSnapshot {
    let rows = rows.into_iter();
    let entries = rows.map(|(path, text)| (path.into(), held(text).unwrap()));
    ProjectSnapshot {
        entries: entries.collect(),
    }
}

fn paths<const N: usize>(names: [&str; N]) -> HashSet<PathBuf> {
    names.into_iter().map(PathBuf::from).collect()
}

fn baseline(project: ProjectSnapshot, left: LeftAlone) -> VerifiedFullPush {
    VerifiedFullPush {
        connections: Vec::new(),
        input: Value::Null,
        project,
        paths: Vec::new(),
        proof: json!({"id": 1}),
        expires: Instant::now() + Duration::from_secs(60),
        sourcemap: Some(Box::default()),
        pulled: None,
        left,
        held_back: None,
        relay: None,
    }
}

#[test]
fn studios_own_changes_are_told_where_they_are_new() -> Result<()> {
    let files = entries([
        ("edited", held("1")),
        ("made", None),
        ("gone", held("1")),
        ("known", held("1")),
    ]);
    let studio = project([("edited", "2"), ("made", "3"), ("known", "4")]);
    let new = paths(["edited", "made", "gone", "unheld"]);
    let told = own_changes_beside(&files, &studio, &new)?;
    let expected = [
        ("edited", sha256_hex(b"2")),
        ("gone", String::new()),
        ("made", sha256_hex(b"3")),
    ];
    let expected = expected.map(|(path, digest)| (PathBuf::from(path), digest));
    assert_eq!(told, PathMap::from(expected));
    Ok(())
}

#[test]
fn a_change_stays_told_while_studio_and_the_files_have_it_as_then() {
    let names = ["same", "edited", "new", "moved", "unheld"];
    let mut left = LeftAlone::default();
    left.files = entries(["same", "edited", "new", "moved"].map(|name| (name, held(name))));
    left.told = names.map(|name| (name.into(), "told".into())).into();
    left.new = paths(["new"]);
    let baseline = baseline(ProjectSnapshot::default(), left);
    let mut now = entries(["same", "edited", "new"].map(|name| (name, held(name))));
    now.insert("moved".into(), held("other"));
    let told = baseline.told_still(&now, |path| path != Path::new("edited"));
    assert_eq!(told, PathMap::from([("same".into(), "told".into())]));
}

/// A pull then finds what the files held, but for what the last push left
/// alone, which it reads anyway.
#[test]
fn a_baseline_with_studios_values_keeps_what_the_files_held() {
    let files = [("sent", "files"), ("left", "files"), ("kept", "files")];
    let mut left = LeftAlone::default();
    left.files = entries([("left", held("studio then"))]);
    let mut baseline = baseline(project(files), left);
    baseline.give_studios(entries([
        ("sent", held("studio")),
        ("left", held("studio")),
    ]));
    let given = project([("sent", "studio"), ("left", "studio"), ("kept", "files")]);
    assert!(baseline.project == given);
    assert!(baseline.sourcemap.is_none());
    let pulled = baseline.pulled.unwrap();
    assert!(pulled.files == entries([("sent", held("files"))]));
    assert!(!pulled.exact);
}

/// Folders come with the first file in them and go with the last.
#[test]
fn what_stands_for_studios_files_brings_and_takes_its_folders() -> Result<()> {
    let root = crate::tests::support::project_dir("stands-for-studios");
    let service = "src/Workspace";
    for file in ["Old/Gone/B.luau", "Old/C.luau", "Left/D.luau"] {
        crate::system::files::atomic_write_file(&root.join(service).join(file), b"1")?;
    }
    let at = |path: &str| PathBuf::from(format!("{service}/{path}"));
    let folders = ["Old", "Old/Gone", "Left"].map(|path| (at(path), "folder"));
    let files = ["Old/Gone/B.luau", "Old/C.luau", "Left/D.luau"].map(|path| (at(path), "file"));
    let mut entries = PathMap::from([(service.into(), "folder")]);
    entries.extend(folders.into_iter().chain(files));
    let mut stood = Stood::default();
    stood.files = PathMap::from([
        (at("New/Deep/A.luau"), Some("return 1".into())),
        (at("Old/Gone/B.luau"), None),
        (at("Left/D.luau"), None),
    ]);
    let scope = ScopeSet::new(&[PathBuf::from(service)]);
    stood.place((&root, &scope), &mut entries, ("folder", |_| "file"))?;
    let expected = PathMap::from([
        (service.into(), "folder"),
        (at("New"), "folder"),
        (at("New/Deep"), "folder"),
        (at("New/Deep/A.luau"), "file"),
        (at("Old"), "folder"),
        (at("Old/C.luau"), "file"),
    ]);
    assert_eq!(entries, expected);
    for (path, stands) in [
        ("New/Deep/A.luau", true),
        ("Old/Gone", false),
        ("Left", false),
    ] {
        assert_eq!(root.join(at(path)).exists(), stands, "{path}");
    }
    Ok(())
}

/// Only a switch of the panel holds something back: what a push left alone is
/// no reason to name the store.
#[test]
fn a_store_is_held_back_by_a_switch_alone() -> Result<()> {
    let bridge = crate::studio::bridge::routing_tests::fixture();
    let store = PathBuf::from("instances/Workspace.renium");
    let services = ["Workspace".to_string()];
    for switched in [false, true] {
        let mut left = LeftAlone::default();
        left.files.insert(store.clone(), held("1"));
        let mut entry = baseline(ProjectSnapshot::default(), left);
        entry.held_back = switched.then(|| HeldAtPull {
            switches: HeldBack::told(&json!({"syncbackProperties": false})).unwrap(),
            studio: HeldEntries::new(),
        });
        (bridge.verified_full_pushes.lock_recover()).insert("studio".into(), entry);
        let named = stores_held_back(&bridge, "studio", &services);
        assert_eq!(named, Vec::from_iter(switched.then(|| store.clone())));
        assert!(stores_held_back(&bridge, "studio", &["Lighting".into()]).is_empty());
    }
    Ok(())
}
