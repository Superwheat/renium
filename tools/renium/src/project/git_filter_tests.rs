use base64_fast::Engine as _;
use base64_fast::engine::general_purpose::STANDARD;
use serde_json::json;

use super::*;
use crate::project::config::ReniumProject;
use crate::settings::bytecode::{
    SettingsBytecode, decode_settings_bytecode, encode_settings_bytecode,
};
use crate::settings::text::as_store;
use crate::snapshot::export::ExportProjectStage;
use crate::system::files::fnv1a_hex;
use crate::tests::support::{settings_document, settings_instance, temp_dir};

fn asked(requests: &[(&str, &[u8])]) -> Vec<Vec<u8>> {
    let mut sent = Vec::new();
    write_packets(&mut sent, [&b"git-filter-client\n"[..], b"version=2\n"]).unwrap();
    write_packets(
        &mut sent,
        [&b"capability=clean\n"[..], b"capability=smudge\n"],
    )
    .unwrap();
    for (command, content) in requests {
        let command = format!("command={command}\n");
        write_packets(&mut sent, [command.as_bytes(), b"pathname=a.renium\n"]).unwrap();
        write_packets(&mut sent, content.chunks(1_000)).unwrap();
    }
    let mut told = Vec::new();
    serve_on(&mut sent.as_slice(), &mut told).unwrap();
    let mut told = told.as_slice();
    let mut packets = std::iter::from_fn(|| read_packets(&mut told).unwrap());
    assert_eq!(packets.next().unwrap(), b"git-filter-server\nversion=2\n");
    assert_eq!(
        packets.next().unwrap(),
        b"capability=clean\ncapability=smudge\n"
    );
    let mut contents = Vec::new();
    while let Some(status) = packets.next() {
        assert_eq!(status, b"status=success\n");
        contents.push(packets.next().unwrap());
        assert_eq!(packets.next().unwrap(), b"");
    }
    contents
}

fn store() -> SettingsBytecode {
    let mut door = settings_instance("2", "Door", "Part", Some(0));
    door.properties
        .insert("Transparency".to_string(), json!(f64::from(0.1f32)));
    settings_document(vec![
        settings_instance("1", "Workspace", "Workspace", None),
        door,
    ])
}

#[test]
fn git_gets_the_text_of_a_store_and_gives_the_store_back() {
    let bytes = encode_settings_bytecode(&store()).unwrap();
    let text = asked(&[("clean", &bytes)]).remove(0);
    assert_eq!(
        String::from_utf8(text.clone()).unwrap(),
        "# Renium store\nWorkspace [Workspace] 1\nWorkspace/Door [Part] 2 in 1\n  Transparency = 0.1\n"
    );
    // A file in another form goes through as it is, also a broken one.
    let conflict = [&text[..], b"<<<<<<< HEAD\n"].concat();
    let answers = asked(&[
        ("smudge", &text),
        ("smudge", &bytes),
        ("smudge", &conflict),
        ("clean", b"no store"),
        ("clean", &text),
    ]);
    assert_eq!(answers, [&bytes[..], &bytes, &conflict, b"no store", &text]);
}

#[test]
fn a_store_too_large_for_text_stays_as_it_is() {
    let mut document = store();
    let part = |row: usize| settings_instance(format!("p{row}"), "Part", "Part", Some(0));
    document.instances.extend((2..MOST_INSTANCES).map(part));
    let most = encode_settings_bytecode(&document).unwrap();
    document.instances.push(part(MOST_INSTANCES));
    let more = encode_settings_bytecode(&document).unwrap();
    let answers = asked(&[("clean", &most), ("clean", &more), ("smudge", &more)]);
    assert!(is_text_store(&answers[0]));
    assert_eq!(answers[1..], [&more[..], &more]);
}

/// A repository in a folder of its own, and what runs Git there.
fn repository_at(name: &str) -> (PathBuf, impl Fn(&[&str]) -> String) {
    let root = temp_dir(name);
    let folder = root.clone();
    let git = move |arguments: &[&str]| {
        let who = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
        let owned = who.iter().chain(arguments).map(|&text| text.to_string());
        run_git_checked("git", &owned.collect::<Vec<_>>(), &folder).unwrap()
    };
    git(&["init", "-q"]);
    (root, git)
}

fn with_payload(payload: Option<&str>) -> SettingsBytecode {
    let mut document = store();
    let door = &mut document.instances[1].properties;
    if let Some(payload) = payload {
        let value = json!({ "_type": "SharedString", "base64": payload });
        door.insert("PhysicalConfigData".to_string(), value);
    }
    document
}

#[test]
fn what_git_holds_stays_while_the_store_says_the_same() {
    let (root, git) = repository_at("git-filter-kept");
    let bytes = encode_settings_bytecode(&store()).unwrap();
    // One branch renamed the folder another one added a part to.
    let merged = "# Renium store\nWorkspace [Workspace] 1\nWorkspace/World [Folder] 3\n\
        Workspace/Map/Lamp [Part] 4\n";
    let mut index = HeldFiles::default();
    for held in [&bytes[..], merged.as_bytes()] {
        fs::write(root.join("a.renium"), held).unwrap();
        git(&["add", "a.renium"]);
        let file = checked_out(held.to_vec(), "a.renium", "HEAD");
        assert!(!is_text_store(&file));
        assert_eq!(cleaned(file.clone(), "a.renium", &root, &mut index), held);
        let mut changed = decode_settings_bytecode(&file).unwrap();
        changed.instances[0].name = "Other".to_string();
        let changed = encode_settings_bytecode(&changed).unwrap();
        let text = cleaned(changed, "a.renium", &root, &mut index);
        assert!(text.starts_with(b"# Renium store\nOther [Workspace] 1\n"));
        assert!(!text.windows(4).any(|part| part == b"/Map"));
        assert!(index.file(&root, "b.renium").is_none());
    }
    drop(index);
}

#[test]
fn an_id_that_studio_gave_anew_is_no_change_to_git() {
    let (root, git) = repository_at("git-filter-ids");
    let with_id = |id: Option<&str>, value: f64, level: i32| {
        let mut document = store();
        let door = &mut document.instances[1];
        door.attributes.insert("Level".into(), json!(level));
        let door = &mut door.properties;
        door.insert("Transparency".into(), json!(value));
        if let Some(id) = id {
            let unique = json!({"_type": "UniqueId", "value": id});
            door.insert("UniqueId".into(), unique);
            door.insert("ScriptGuid".into(), json!(id));
        }
        encode_settings_bytecode(&document).unwrap()
    };
    let [one, two] = [
        "3a18acbf34fde4100b405f7c00000a1b",
        "3a18acbf34fde4100b405f7c00000fff",
    ];
    let mut index = HeldFiles::default();
    for before in [None, Some(one)] {
        let file = with_id(before, 0.5, 1);
        // Git holds a large store as the file.
        for held in [stored(file.clone()), file] {
            fs::write(root.join("a.renium"), &held).unwrap();
            git(&["add", "a.renium"]);
            let mut clean = |value, level| {
                cleaned(
                    with_id(Some(two), value, level),
                    "a.renium",
                    &root,
                    &mut index,
                )
            };
            assert_eq!(clean(0.5, 1), held);
            for (value, level) in [(0.25, 1), (0.5, 2)] {
                let text = String::from_utf8(clean(value, level)).unwrap();
                assert!(text.contains(two), "{text}");
            }
        }
    }
    drop(index);
}

/// Git goes by the size of a file alone once that is another one than it wrote.
#[test]
fn git_looks_again_at_a_store_that_a_pull_gave_other_ids_alone() {
    let (root, git) = repository_at("git-filter-again");
    let path = "game/instances/ReplicatedStorage.renium";
    let (game, file) = (root.join("game"), root.join(path));
    let held = encode_settings_bytecode(&store()).unwrap();
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, &held).unwrap();
    let project = serde_json::to_vec(&ReniumProject::default()).unwrap();
    fs::write(game.join("renium.project.jsonc"), project).unwrap();
    fs::write(root.join(".gitattributes"), STORES).unwrap();
    // A filter to which every store says the same.
    let says = ["-c", "filter.renium.clean=echo held"];
    git(&[&says[..], &["add", "-A"]].concat());
    git(&["commit", "-qm", "store"]);
    let changed = || {
        let unset = ["config", "--unset-all", "filter.renium.process"].map(str::to_string);
        let _ = run_git_checked("git", &unset, &root);
        git(&[&says[..], &["status", "--porcelain", "-uno"]].concat())
    };
    let pulled = |id: &str, value: Option<f64>| {
        let mut document = store();
        let door = &mut document.instances[1].properties;
        door.insert("ScriptGuid".into(), json!(id));
        door.extend(value.map(|value| ("Transparency".into(), json!(value))));
        let services = ["ReplicatedStorage".into()];
        let mut stage = ExportProjectStage::create(&game, Path::new("src"), &services).unwrap();
        stage.mark_settings_aligned();
        let staged = stage
            .project_root
            .join("instances/ReplicatedStorage.renium");
        let bytes = encode_settings_bytecode(&document).unwrap();
        fs::create_dir_all(staged.parent().unwrap()).unwrap();
        fs::write(staged, &bytes).unwrap();
        stage.publish(&game, false).unwrap();
        assert_eq!(fs::read(&file).unwrap(), bytes);
    };
    assert_eq!(changed(), "");
    pulled("{1}", None);
    assert_eq!(changed(), "");
    pulled("{one of another length}", Some(0.5));
    assert_eq!(changed(), format!("M {path}"));
}

#[test]
fn a_payload_a_merge_of_lines_lost_comes_from_an_older_commit() {
    let (root, git) = repository_at("git-filter-payload");
    let game = root.join("game");
    fs::create_dir_all(&game).unwrap();
    let file = game.join("a.renium");
    let commit = |text: &str| {
        fs::write(&file, text).unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "store"]);
    };
    let payload = (0..1_500u32).flat_map(|number| (number * number).to_le_bytes());
    let payload = STANDARD.encode(payload.collect::<Vec<_>>());
    let bytes = encode_settings_bytecode(&with_payload(Some(&payload))).unwrap();
    let text = text_of_store(&bytes).unwrap();
    commit(&text);
    // Other lines for the same payload, as from another zstd, would show it as
    // changed in every repository.
    assert_eq!(fnv1a_hex(text.as_bytes()), "4fe8196fe3acd7f8", "{text}");
    // More commits than somebody would look through one by one.
    let without = encode_settings_bytecode(&with_payload(None)).unwrap();
    let without = text_of_store(&without).unwrap();
    for count in 0..45 {
        commit(&format!("{without}Workspace/P{count} [Part] p{count}\n"));
    }
    let lost = crate::settings::text::without_data(&text);
    assert!(lost.len() < text.len());
    fs::write(&file, lost).unwrap();
    write_stores(&game).unwrap();
    assert_eq!(fs::read(&file).unwrap(), bytes);
}

#[test]
fn stores_git_holds_as_files_turn_to_text_without_what_is_not_committed() {
    let (root, git) = repository_at("git-filter-turn");
    let game = root.join("game");
    fs::create_dir_all(&game).unwrap();
    let file = game.join("a.renium");
    let bytes = encode_settings_bytecode(&store()).unwrap();
    fs::write(&file, &bytes).unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-qm", "store"]);
    let edited = encode_settings_bytecode(&with_payload(Some("QUJD"))).unwrap();
    fs::write(&file, &edited).unwrap();
    assert!(!to_be_shown(&game));
    assert_eq!(turn_to_text("git", &game).unwrap(), (1, Vec::new()));
    assert_eq!(turn_to_text("git", &game).unwrap(), (0, Vec::new()));
    // One that Git does not hold yet is told when it will stay a file.
    let mut large = store();
    let part = |row: usize| settings_instance(format!("p{row}"), "Part", "Part", Some(0));
    large.instances.extend((2..=MOST_INSTANCES).map(part));
    let large = encode_settings_bytecode(&large).unwrap();
    fs::write(game.join("large.renium"), large).unwrap();
    fs::write(game.join("new.renium"), &bytes).unwrap();
    let kept = vec!["game/large.renium".to_string()];
    assert_eq!(turn_to_text("git", &game).unwrap(), (0, kept));
    let held = git(&["cat-file", "blob", ":game/a.renium"]);
    assert_eq!(held, text_of_store(&bytes).unwrap().trim());
    assert_eq!(fs::read(&file).unwrap(), edited);
    assert_eq!(other_filter("git", &game), None);
    fs::write(root.join(".gitattributes"), "*.renium filter=lfs\n").unwrap();
    assert_eq!(other_filter("git", &game).as_deref(), Some("lfs"));
}

/// Two sessions of Studio gave their new parts one id, and each part has a
/// weld that leads to it.
#[test]
fn a_reference_finds_its_target_among_two_with_one_id() {
    let half = |unique: &str, weld: &str| {
        format!(
            "Workspace/Part [Part] debug:0_9 {unique}\nWorkspace/Part/{weld} [Weld] {weld}\n  \
             Part0 = Ref({unique}, \"Part\")\n"
        )
    };
    let [one, other] = ["1", "2"].map(|end| format!("{:0>32}", end));
    let begin = "# Renium store\nWorkspace [Workspace] 1\n";
    let text = format!("{begin}{}{}", half(&one, "A"), half(&other, "B"));
    let read = |text: &str| {
        let mut notes = Vec::new();
        let bytes = store_of_text(text.as_bytes(), &|_| Vec::new(), &mut notes).unwrap();
        (decode_settings_bytecode(&bytes).unwrap(), notes, bytes)
    };
    let (document, notes, bytes) = read(&text);
    let leads_to = |row: usize| &document.instances[row].properties["Part0"]["instanceIndex"];
    assert_eq!([leads_to(2), leads_to(4)], [&json!(2), &json!(4)]);
    assert_eq!(notes.len(), 1, "{notes:?}");
    let written = text_of_store(&bytes).unwrap();
    assert!(written.contains(&format!("Part0 = Ref({other}, \"Part\")")));
    // One instance two branches moved to different places.
    let twice = format!("{begin}{}{}", half(&one, "A"), half(&one, "A"));
    let (document, notes, _) = read(&twice);
    let uniques = |row: usize| document.instances[row].properties.get("UniqueId");
    assert!(uniques(1).is_some() && uniques(3).is_none());
    assert!(
        notes.len() == 2 && notes[0].contains("two places"),
        "{notes:?}"
    );
}

/// GitHub merges lines: what one branch added below an instance may come to
/// stand below another one.
#[test]
fn an_instance_goes_where_its_branch_put_it_whatever_a_merge_of_lines_did() {
    let tree = |lines: &str| {
        let text = format!(
            "# Renium store\nWorkspace [Workspace] 1\nWorkspace/Map [Folder] 2 in 1\n{lines}"
        );
        let mut notes = Vec::new();
        let bytes = store_of_text(text.as_bytes(), &|_| Vec::new(), &mut notes).unwrap();
        let instances = decode_settings_bytecode(&bytes).unwrap().instances;
        let named = instances.iter().map(|instance| {
            let parent = instance
                .parent_index
                .map_or("", |parent| &instances[parent].name);
            format!("{parent}/{}", instance.name)
        });
        (named.skip(2).collect::<Vec<_>>().join(" "), notes)
    };
    let quiet =
        |lines: &str, wanted: &str| assert_eq!(tree(lines), (wanted.to_string(), Vec::new()));
    // The house moved into the town, and its chimney is from the other branch.
    quiet(
        "Workspace/Map/Town [Folder] 3 in 2\nWorkspace/Map/Town/House [Model] 4 in 3\n\
         Workspace/Map/Town/House/Floor [Part] 5 in 4\nWorkspace/Map/House/Chimney [Part] 6 in 4\n",
        "Map/Town Town/House House/Floor House/Chimney",
    );
    // The floor went into a new house, and got a light where it was.
    quiet(
        "Workspace/Map/House [Model] 4 in 2\nWorkspace/Map/House/Floor [Part] 5 in 4\n\
         Workspace/Map/Floor/Light [PointLight] 6 in 5\n",
        "Map/House House/Floor Floor/Light",
    );
    // It left the house, which is gone.
    quiet(
        "Workspace/Map/Floor [Part] 5 in 2\nWorkspace/Map/House/Floor/Light [PointLight] 6 in 5\n",
        "Map/Floor Floor/Light",
    );
    let (found, notes) = tree(
        "Workspace/Map/Floor [Part] 5 in 2\nWorkspace/Map/House/Chimney [Part] 6 in 4\n\
         Workspace/Map/House/Chimney/Smoke [Smoke] 7 in 6\n",
    );
    assert_eq!(found, "Map/Floor Map/Chimney Chimney/Smoke");
    assert!(
        notes.len() == 1 && notes[0].contains("Workspace.Map.House, which is gone: it is in Map"),
        "{notes:?}"
    );
    // Each branch moved one folder into the other.
    let (found, notes) = tree(
        "Workspace/Map/B/A [Folder] 3 in 4\nWorkspace/Map/A/B [Folder] 4 in 3\nWorkspace/Map/A/B/C [Part] 5 in 4\n",
    );
    assert_eq!(
        (found.as_str(), notes.len()),
        ("Map/A A/B B/C", 1),
        "{notes:?}"
    );
}

#[test]
fn a_clone_is_set_up_and_its_stores_become_files_again() {
    let root = temp_dir("git-filter-clone");
    let git = |arguments: &[&str]| {
        let owned = arguments
            .iter()
            .map(|&text| text.to_string())
            .collect::<Vec<_>>();
        run_git_checked("git", &owned, &root).unwrap()
    };
    git(&["init"]);
    let file = root.join("instances").join("Workspace.renium");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let bytes = encode_settings_bytecode(&store()).unwrap();
    fs::write(&file, text_of_store(&bytes).unwrap()).unwrap();
    fs::write(root.join(".gitattributes"), ATTRIBUTES.join("\n")).unwrap();
    git(&["add", "-A"]);
    // Text is a store to every reader, before the clone is set up too.
    let read = SettingsBytecode::read_file(&file).unwrap();
    assert_eq!(read, decode_settings_bytecode(&bytes).unwrap());
    keep_set_up(&root);
    assert_eq!(fs::read(&file).unwrap(), bytes);
    let config = fs::read_to_string(root.join(".git").join("config")).unwrap();
    assert!(is_set_up(&config), "{config}");
    assert!(!is_set_up(&config.replace(" vc-filter", "-gone vc-filter")));
    // Git reads the file again instead of going by its size.
    let entry = git(&["ls-files", "--debug", "instances/Workspace.renium"]);
    assert!(entry.contains("size: 0"), "{entry}");
    // A pull may bring text again while a background process runs.
    git(&["config", "--unset", "filter.renium.process"]);
    fs::write(&file, text_of_store(&bytes).unwrap()).unwrap();
    keep_set_up(&root);
    assert_eq!(fs::read(&file).unwrap(), bytes);
    // A branch from before the texts keeps its stores as they are, and one
    // that gives them to Git LFS is left to it.
    let attributes = root.join(".gitattributes");
    let shared = root.join(".git");
    let path = "instances/Workspace.renium";
    let of_branch = || cleaned(bytes.clone(), path, &root, &mut HeldFiles::default());
    assert!(is_text_store(&of_branch()));
    fs::write(&attributes, "*.renium binary merge=renium\n").unwrap();
    keep_set_up(&root);
    assert!(is_named_in_clone(&shared));
    assert_eq!(of_branch(), bytes);
    fs::write(&attributes, "*.renium filter=lfs -text\n").unwrap();
    keep_set_up(&root);
    assert!(!is_named_in_clone(&shared));
}

#[test]
fn a_clone_of_a_project_from_0_7_8_is_set_up_and_its_stores_stay_binary() {
    let root = temp_dir("git-filter-clone-078");
    let git = |arguments: &[&str]| {
        let owned = arguments.iter().map(|&text| text.to_string());
        run_git_checked("git", &owned.collect::<Vec<_>>(), &root).unwrap()
    };
    git(&["init"]);
    let file = root.join("instances").join("Workspace.renium");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let bytes = encode_settings_bytecode(&store()).unwrap();
    fs::write(&file, &bytes).unwrap();
    let attributes = "*.renium binary diff=renium merge=renium\n";
    fs::write(root.join(".gitattributes"), attributes).unwrap();
    git(&["add", "-A"]);
    let held = git(&["ls-files", "-s", "instances"]);
    keep_set_up(&root);
    let config = fs::read_to_string(root.join(".git").join("config")).unwrap();
    assert!(is_set_up(&config), "{config}");
    assert!(config.contains("[merge \"renium\"]"), "{config}");
    fs::write(&file, &bytes).unwrap();
    git(&["add", "-A"]);
    assert_eq!(git(&["ls-files", "-s", "instances"]), held);
    assert_eq!(fs::read(&file).unwrap(), bytes);
}

#[test]
fn links_two_branches_added_merge_in_the_clone() {
    let root = temp_dir("git-filter-links");
    let git = |arguments: &[&str]| {
        let owned = arguments.iter().map(|&text| text.to_string());
        run_git_checked("git", &owned.collect::<Vec<_>>(), &root)
    };
    git(&["init"]).unwrap();
    fs::write(root.join(".gitattributes"), ATTRIBUTES.join("\n")).unwrap();
    git(&["add", "-A"]).unwrap();
    configure("git", &root).unwrap();
    let named = git(&[
        "check-attr",
        "merge",
        "a/renium-link.json",
        "a/.renium/link.lock.json",
    ]);
    assert_eq!(named.unwrap().matches("merge: renium-links").count(), 2);
    let attributes = root.join(".git").join("info").join("attributes");
    let held = fs::read(&attributes).unwrap();
    configure("git", &root).unwrap();
    assert_eq!(fs::read(&attributes).unwrap(), held);

    let link = |id: &str, name: &str| {
        json!({
            "id": id, "readOnly": true, "source": {"type": "local", "path": "links/A.luau"},
            "targets": [{"service": "ReplicatedStorage", "path": ["ReplicatedStorage", name]}],
        })
    };
    let file = |name: &str, links: serde_json::Value| {
        let path = root.join(name);
        fs::write(
            &path,
            json!({"version": 1, "links": links, "broken": []}).to_string(),
        )
        .unwrap();
        Some(path)
    };
    let merge = |theirs| {
        let ours = file("ours", json!([link("a", "A"), link("b", "B")]));
        let merged = super::super::version_control::vc_merge(crate::cli::args::VcMergeArgs {
            base: file("base", json!([link("a", "A")])),
            ours: ours.clone(),
            theirs: file("theirs", theirs),
            staged: None,
            path: Some("renium-link.json".to_string()),
            output: None,
            prefer: None,
            resolve: Vec::new(),
            pretty: false,
        });
        (merged, fs::read_to_string(ours.unwrap()).unwrap())
    };
    let (merged, text) = merge(json!([link("a", "A"), link("c", "C")]));
    merged.unwrap();
    let ids = ["\"a\"", "\"b\"", "\"c\""].map(|id| text.matches(id).count());
    assert_eq!(ids, [1, 1, 1], "{text}");
    // Two links to one place are no manifest: the user has to say which.
    let (merged, text) = merge(json!([link("a", "A"), link("c", "B")]));
    assert!(merged.is_err());
    assert!(text.contains("<<<<<<< ours"), "{text}");
}

#[test]
fn a_clone_merges_links_as_its_user_set_it_up() {
    let (root, git) = repository_at("git-filter-links-own");
    fs::write(root.join(".gitattributes"), ATTRIBUTES.join("\n")).unwrap();
    merge_links_in_clone("git", &root).unwrap();
    let held = git(&["config", "--local", "--list"]);
    assert!(held.contains("merge.renium-links.driver="), "{held}");
    assert!(!held.contains("filter.renium."), "{held}");
    git(&["config", "merge.renium-links.driver", "mine"]);
    merge_links_in_clone("git", &root).unwrap();
    let driver = git(&["config", "merge.renium-links.driver"]);
    assert_eq!(driver.trim(), "mine");
}

#[test]
fn a_merge_of_texts_gives_text_and_one_of_files_a_file() {
    let root = temp_dir("git-filter-merge");
    let with = |name: &str, property: &str| {
        let mut document = store();
        let door = &mut document.instances[1].properties;
        door.insert(property.to_string(), json!(true));
        let bytes = encode_settings_bytecode(&document).unwrap();
        let [file, text] = ["file", "text"].map(|kind| root.join(format!("{name}.{kind}")));
        fs::write(&text, text_of_store(&bytes).unwrap()).unwrap();
        fs::write(&file, bytes).unwrap();
        [file, text]
    };
    let versions = [
        with("base", "Anchored"),
        with("ours", "Locked"),
        with("theirs", "CanTouch"),
    ];
    for kind in [0, 1] {
        let [base, ours, theirs] = [0, 1, 2].map(|side| Some(versions[side][kind].clone()));
        super::super::version_control::vc_merge(crate::cli::args::VcMergeArgs {
            base,
            ours: ours.clone(),
            theirs,
            staged: None,
            path: Some("a.renium".to_string()),
            output: None,
            prefer: None,
            resolve: Vec::new(),
            pretty: false,
        })
        .unwrap();
        let merged = fs::read(ours.unwrap()).unwrap();
        assert_eq!(is_text_store(&merged), kind == 1);
        let merged = decode_settings_bytecode(&as_store(&merged).unwrap()).unwrap();
        let names = merged.instances[1].properties.keys().collect::<Vec<_>>();
        assert_eq!(names, ["CanTouch", "Locked", "Transparency"]);
    }
}

#[test]
fn a_comparison_copies_the_stores_nobody_changed_and_turns_the_others() {
    let (root, git) = repository_at("same-stores");
    let project = root.join("game");
    let store = |name: &str| project.join("instances").join(name);
    fs::create_dir_all(store("")).unwrap();
    fs::write(root.join(".gitattributes"), STORES).unwrap();
    fs::write(project.join("a.luau"), "return 1").unwrap();
    let text = |name: &str| format!("# Renium store\n{name} [{name}] 1\n");
    for name in ["Same", "Changed", "Gone"] {
        fs::write(store(&format!("{name}.renium")), text(name)).unwrap();
    }
    git(&["add", "-A"]);
    git(&["commit", "-qm", "a"]);
    // What the filter tells Git of a file that says what Git holds.
    git(&[
        "update-index",
        "--assume-unchanged",
        "game/instances/Same.renium",
    ]);
    fs::write(store("Same.renium"), "its own form").unwrap();
    fs::write(store("Changed.renium"), "since then").unwrap();
    fs::write(store("New.renium"), "New").unwrap();
    fs::remove_file(store("Gone.renium")).unwrap();

    let copy = temp_dir("same-stores-copy");
    crate::project::version_control::Repository::of(&project)
        .unwrap()
        .checkout("HEAD", &copy)
        .unwrap();
    let copied = |name: &str| fs::read(copy.join(name)).unwrap();
    assert_eq!(copied("instances/Same.renium"), b"its own form");
    for name in ["Changed", "Gone"] {
        let file = copied(&format!("instances/{name}.renium"));
        assert!(!is_text_store(&file));
        let service = &decode_settings_bytecode(&file).unwrap().instances[0];
        assert_eq!(service.name, name);
    }
    assert_eq!(copied("a.luau"), b"return 1");
    assert!(!copy.join("instances/New.renium").exists());
}

#[test]
fn git_waits_for_another_one_that_writes_the_same_file() {
    let (root, git) = repository_at("git-turns");
    let hold = |lock: &str| {
        let lock = root.join(".git").join(lock);
        fs::write(&lock, "").unwrap();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            fs::remove_file(lock).unwrap();
        })
    };
    let other = hold("config.lock");
    configure("git", &root).unwrap();
    other.join().unwrap();
    assert_ne!(git(&["config", "filter.renium.process"]), "");

    fs::write(root.join("a.txt"), "a").unwrap();
    let id = git(&["hash-object", "-w", "a.txt"]);
    let index = Index::of("git", &root).unwrap();
    let other = hold("index.lock");
    index.set(&[["100644", &id, "a.txt"]]).unwrap();
    other.join().unwrap();
    assert_eq!(git(&["ls-files"]), "a.txt");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_repository_that_names_no_stores_is_left_as_it_is() {
    let root = temp_dir("git-filter-foreign");
    run_git_checked("git", &["init".to_string()], &root).unwrap();
    fs::write(root.join(".gitattributes"), "*.png binary\n").unwrap();
    keep_set_up(&root);
    let config = fs::read_to_string(root.join(".git").join("config")).unwrap();
    assert!(!is_set_up(&config), "{config}");
    assert!(!config.contains("vc-filter"), "{config}");
}
