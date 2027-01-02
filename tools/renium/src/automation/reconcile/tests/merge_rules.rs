use super::*;
use crate::tests::support::settings_instance;

fn text(text: &str) -> SnapshotEntry {
    SnapshotEntry::file(text.as_bytes().to_vec())
}

#[test]
fn a_preference_settles_a_conflict_between_files_and_no_other() {
    let path = Path::new("src/Notes.txt");
    let (base, files, other) = (text("base"), text("files"), text("studio"));
    let folder = SnapshotEntry::Directory;
    // (baseline, files, Studio, first pairing, a preference settles it)
    let cases = [
        (None, Some(&files), Some(&other), false, true),
        (Some(&folder), Some(&files), Some(&other), true, true),
        (Some(&base), None, Some(&other), false, true),
        (Some(&base), Some(&files), None, false, true),
        (None, Some(&folder), Some(&other), true, false),
        (None, Some(&files), Some(&folder), true, false),
        (Some(&folder), None, Some(&other), false, false),
        (Some(&base), Some(&folder), Some(&other), false, false),
        (Some(&base), Some(&files), Some(&folder), false, false),
    ];
    for (index, (base, editor, studio, first_pairing, settles)) in cases.into_iter().enumerate() {
        for preference in [
            ConflictPreference::None,
            ConflictPreference::Editor,
            ConflictPreference::Studio,
        ] {
            let mut conflicts = ConflictLog::new(preference);
            let kept =
                merge_conflicting_entry(path, base, editor, studio, first_pairing, &mut conflicts);
            let conflicts = conflicts
                .open()
                .iter()
                .map(|conflict| conflict.detail.clone())
                .collect::<Vec<_>>();
            let settled = settles && !matches!(preference, ConflictPreference::None);
            let expected = if settled && matches!(preference, ConflictPreference::Studio) {
                studio
            } else {
                editor
            };
            assert!(kept.as_ref() == expected, "case {index} {preference:?}");
            assert_eq!(
                conflicts,
                if settled {
                    Vec::new()
                } else if matches!(base, Some(SnapshotEntry::File(_)))
                    && (editor.is_none() || studio.is_none())
                {
                    vec![format!(
                        "src/Notes.txt: {} changed it and {} removed it{}",
                        if editor.is_none() {
                            "Studio"
                        } else {
                            "the files"
                        },
                        if editor.is_none() {
                            "the files"
                        } else {
                            "Studio"
                        },
                        if settles {
                            ""
                        } else {
                            "; a folder or link stands on one side, so settle it by hand"
                        }
                    )]
                } else {
                    vec![format!(
                        "src/Notes.txt changed on both sides{}",
                        if settles {
                            ""
                        } else {
                            "; a folder or link stands on one side, so settle it by hand"
                        }
                    )]
                },
                "case {index} {preference:?}"
            );
        }
    }
}

#[test]
fn a_reused_identity_another_store_refers_to_keeps_its_id() {
    let workspace = PathBuf::from("src/Workspace/__roblox_sync_settings.renium");
    let storage = PathBuf::from("src/ReplicatedStorage/__roblox_sync_settings.renium");
    let instance = reference_merge_instance;
    let reference = json!({
        "_type": "Ref",
        "settingsId": "2",
        "pathSegments": ["Workspace", "New"],
        "pathOrdinals": [1, 1],
    });
    let shapes = [
        Some(reference.clone()),
        Some(json!([reference])),
        Some(json!({"Target": reference})),
        Some(json!({"Ref": {"settingsId": "2"}})),
        None,
    ];
    for shape in shapes {
        let holder = instance("holder", "Holder", "ObjectValue", Some(0), shape.as_ref());
        let holders = reference_merge_store(vec![
            instance("rs", "ReplicatedStorage", "ReplicatedStorage", None, None),
            holder,
        ]);
        let snapshot = |child: (&str, &str)| ProjectSnapshot {
            entries: [
                (
                    workspace.clone(),
                    reference_merge_store(vec![
                        instance("ws", "Workspace", "Workspace", None, None),
                        instance("2", child.0, child.1, Some(0), None),
                    ]),
                ),
                (storage.clone(), holders.clone()),
            ]
            .into_iter()
            .collect(),
        };
        let baseline = snapshot(("Old", "Folder"));
        let editor = snapshot(("New", "Part"));
        let (merged, conflicts) = merge_snapshots(
            Some(&baseline),
            &editor,
            &baseline,
            ConflictPreference::None,
        )
        .unwrap();
        assert!(conflicts.is_empty(), "{shape:?}: {conflicts:?}");
        let merged = settings_document(merged.entries.get(&workspace)).unwrap();
        let part = merged
            .instances
            .iter()
            .find(|instance| instance.name == "New")
            .unwrap();
        // Unreferenced, the reused id is released so that the part is a new
        // instance beside the removed folder.
        assert_eq!(part.settings_id == "2", shape.is_some(), "{shape:?}");
    }
}

#[test]
fn a_reused_identity_its_own_store_refers_to_is_given_up_with_the_reference() {
    let path = PathBuf::from("src/Workspace/__roblox_sync_settings.renium");
    let instance = reference_merge_instance;
    let side = |name: &str, class: &str| {
        let to_it = json!({
            "_type": "Ref",
            "settingsId": "2",
            "pathSegments": ["Workspace", name],
            "pathOrdinals": [1, 1],
        });
        let rows = vec![
            instance("ws", "Workspace", "Workspace", None, None),
            instance("2", name, class, Some(0), None),
            instance("holder", "Holder", "ObjectValue", Some(0), Some(&to_it)),
        ];
        let entries = [(path.clone(), reference_merge_store(rows))];
        ProjectSnapshot {
            entries: entries.into_iter().collect(),
        }
    };
    let (baseline, editor) = (side("Old", "Folder"), side("New", "Part"));
    let (merged, conflicts) = merge_snapshots(
        Some(&baseline),
        &editor,
        &baseline,
        ConflictPreference::None,
    )
    .unwrap();
    assert!(conflicts.is_empty(), "{conflicts:?}");
    let merged = settings_document(merged.entries.get(&path)).unwrap();
    let row = |name| (merged.instances.iter()).find(|row| row.name == name);
    let (part, holder) = (row("New").unwrap(), row("Holder").unwrap());
    assert!(row("Old").is_none());
    assert_ne!(part.settings_id, "2");
    assert!(
        (holder.properties.values()).any(|value| value["settingsId"] == json!(part.settings_id)),
        "{:?}",
        holder.properties
    );
}

fn addition(id: &str, name: &str, class_name: &str, unique: bool) -> SettingsBytecodeInstance {
    let mut instance = reference_merge_instance(id, name, class_name, Some(0), None);
    if unique {
        instance.properties.insert(
            "UniqueId".into(),
            json!({"_type": "UniqueId", "value": "0123456789abcdef0123456789abcdef"}),
        );
    }
    instance
}

/// The names both sides' additions to an empty store merge to, the files
/// preferred.
fn merged_additions(
    editor: Vec<SettingsBytecodeInstance>,
    studio: Vec<SettingsBytecodeInstance>,
) -> Vec<String> {
    let store = |additions: Vec<SettingsBytecodeInstance>| {
        let mut document = twin_document();
        document.instances.extend(additions);
        document
    };
    let mut conflicts = ConflictLog::new(ConflictPreference::Editor);
    let merged = merge_reconciliation_settings_documents(
        Path::new("instances/Workspace.renium"),
        [&store(Vec::new()), &store(editor), &store(studio)],
        &Default::default(),
        &mut conflicts,
        &HashSet::new(),
        &HashSet::new(),
    );
    assert!(conflicts.open().is_empty(), "{:?}", conflicts.open());
    let mut names = merged
        .instances
        .iter()
        .skip(1)
        .map(|instance| instance.name.clone())
        .collect::<Vec<_>>();
    names.sort();
    names
}

/// What Studio alone gives an instance is no change of it, and one that says no
/// value holds the default of its class.
#[test]
fn a_part_the_last_sync_had_goes_and_its_unsaid_value_is_named() {
    let store = |parts: Vec<SettingsBytecodeInstance>| {
        let mut document = twin_document();
        document.instances.extend(parts);
        SnapshotEntry::file(encode_settings_bytecode(&document).unwrap())
    };
    let part = |unique: bool, transparency: Option<f64>| {
        let mut part = addition("x", "A", "Part", unique);
        let value = transparency.map(|value| ("Transparency".into(), json!(value)));
        part.properties.extend(value);
        part
    };
    let path = PathBuf::from("instances/Workspace.renium");
    let merge = |[last, files, studio]: [SnapshotEntry; 3]| {
        let [last, files, studio] = [last, files, studio].map(|store| ProjectSnapshot {
            entries: [(path.clone(), store)].into_iter().collect(),
        });
        merge_snapshots(Some(&last), &files, &studio, ConflictPreference::None).unwrap()
    };
    let sent = store(vec![part(false, None)]);
    let (merged, conflicts) = merge([sent.clone(), store(vec![]), store(vec![part(true, None)])]);
    assert!(conflicts.is_empty(), "{conflicts:?}");
    let merged = settings_document(merged.entries.get(&path)).unwrap();
    assert_eq!(merged.instances.len(), 1);
    let [files, studio] = [0.1, 0.9].map(|value| store(vec![part(false, Some(value))]));
    let (_, conflicts) = merge([sent, files, studio]);
    let detail = &conflicts[0].detail;
    assert!(detail.ends_with("the last sync had 0"), "{detail}");
    // Each side changes another value as well, so both stores are changed.
    let shown = |value: f64| Some(json!(value));
    let fidelity = |name| Some(json!({ "_type": "EnumItem", "name": name }));
    let voxels = Some(json!({ "_type": "BinaryString", "base64": "AQU=AA==" }));
    for (class, name, [last, files, studio], merged_to) in [
        (
            "Part",
            "Transparency",
            [None, shown(0.), shown(0.9)],
            shown(0.9),
        ),
        (
            "Part",
            "Transparency",
            [None, shown(0.9), shown(0.)],
            shown(0.9),
        ),
        ("Part", "Transparency", [shown(0.5), shown(0.), None], None),
        (
            "Part",
            "Transparency",
            [shown(0.), None, shown(0.9)],
            shown(0.9),
        ),
        // Studio says what the files never did, which is no change of its own.
        (
            "MeshPart",
            "CollisionFidelity",
            [None, fidelity("Hull"), fidelity("Box")],
            fidelity("Hull"),
        ),
        (
            "Terrain",
            "SmoothGrid",
            [None, None, voxels.clone()],
            voxels.clone(),
        ),
        (
            "Terrain",
            "SmoothGrid",
            [voxels.clone(), voxels, None],
            None,
        ),
    ] {
        let part = |value: Option<Value>| {
            let mut part = addition("x", "A", class, false);
            part.properties
                .extend(value.map(|value| (name.into(), value)));
            part
        };
        let stands = |value, field: &str| {
            let mut part = part(value);
            part.properties
                .insert(field.into(), json!(class != "Terrain"));
            store(vec![part])
        };
        let last = store(vec![part(last)]);
        let sides = [last, stands(files, "Anchored"), stands(studio, "Locked")];
        let (merged, conflicts) = merge(sides);
        assert!(conflicts.is_empty(), "{conflicts:?}");
        let merged = settings_document(merged.entries.get(&path)).unwrap();
        let properties = &merged.instances[1].properties;
        let [value, merged_to] = [properties.get(name), merged_to.as_ref()];
        let same = reconciliation_property_values_equal(class, name, value, merged_to);
        assert!(same, "{class}.{name}: {value:?}");
        assert!(properties.contains_key("Anchored") && properties.contains_key("Locked"));
    }
}

#[test]
fn additions_that_share_only_their_id_stay_apart() {
    assert_eq!(
        merged_additions(
            vec![addition("x", "A", "Folder", false)],
            vec![addition("x", "B", "Folder", false)]
        ),
        ["A", "B"]
    );
    // A unique id Studio holds twice names no instance.
    assert_eq!(
        merged_additions(
            vec![addition("x", "A", "Part", true)],
            vec![
                addition("x", "B", "Part", true),
                addition("y", "C", "Part", true)
            ]
        ),
        ["A", "B", "C"]
    );
    // The files hold the unique id under another identity: the instance
    // that reuses Studio's identity there is another one.
    assert_eq!(
        merged_additions(
            vec![
                addition("z", "A", "Part", true),
                addition("x", "Q", "Folder", false)
            ],
            vec![addition("x", "B", "Part", true)]
        ),
        ["A", "B", "Q"]
    );
    // Nor does a unique id pair instances of two classes.
    assert_eq!(
        merged_additions(
            vec![addition("x", "A", "Part", true)],
            vec![addition("x", "B", "Model", true)]
        ),
        ["A", "B"]
    );
}

fn merged_script(
    base: &str,
    files: &str,
    studio: &str,
    preference: ConflictPreference,
) -> (SnapshotEntry, Vec<String>) {
    let mut conflicts = ConflictLog::new(preference);
    let merged = merge_entry(
        Path::new("src/ServerScriptService/Main.luau"),
        Some(&text(base)),
        Some(&text(files)),
        Some(&text(studio)),
        false,
        &mut conflicts,
    );
    let details = conflicts
        .open()
        .iter()
        .map(|conflict| conflict.detail.clone())
        .collect();
    (merged.value.unwrap(), details)
}

/// Merging by line gives what applying each side's edits to the last-sync
/// text gives, for edits that never touch the same or neighbouring lines.
#[test]
fn a_line_merge_equals_both_sides_edits_applied_to_the_last_sync_text() {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = |bound: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state as usize % bound
    };
    for round in 0..400 {
        let lines = 12 + next(40);
        let base = (0..lines)
            .map(|line| format!("line {line}\n"))
            .collect::<Vec<_>>();
        // Every third line may be edited, alternating between the sides, so
        // two edits always have an untouched line between them.
        let (mut files, mut studio, mut both) = (base.clone(), base.clone(), base.clone());
        for (slot, line) in (0..lines).step_by(3).enumerate() {
            let edit = match next(4) {
                0 => Some(format!("changed {round} {line}\n")),
                1 => Some(String::new()),
                2 => Some(format!("line {line}\nadded {round} {line}\n")),
                _ => None,
            };
            let Some(edit) = edit else { continue };
            if slot % 2 == 0 {
                files[line] = edit.clone();
            } else {
                studio[line] = edit.clone();
            }
            both[line] = edit;
        }
        let (merged, conflicts) = merged_script(
            &base.concat(),
            &files.concat(),
            &studio.concat(),
            ConflictPreference::None,
        );
        assert!(conflicts.is_empty(), "round {round}: {conflicts:?}");
        assert!(merged == text(&both.concat()), "round {round}");
    }
}

/// A line one side added next to a line the other side changed, when the
/// other side holds that added line too, is written once.
#[test]
fn an_insertion_next_to_the_other_sides_replacement_is_not_doubled() {
    for (base, files, studio) in [
        ("a\nb\n", "a\nX\nb\n", "a\nX\nB\n"),
        ("a\nb\n", "a\nX\nb\n", "A\nX\nb\n"),
        ("a\n", "X\na\n", "X\nA\n"),
        ("a\nb\n", "a\nb\nX\n", "a\nB\nX\n"),
    ] {
        for preference in [
            ConflictPreference::None,
            ConflictPreference::Editor,
            ConflictPreference::Studio,
        ] {
            let (merged, _) = merged_script(base, files, studio, preference);
            assert!(
                merged == text(files) || merged == text(studio),
                "{preference:?}: {base:?}"
            );
        }
    }
}

/// A side that added the other side's lines and more has both sides' text:
/// a sync that stopped halfway does not double the lines it already wrote.
#[test]
fn lines_added_at_one_point_merge_when_one_side_holds_the_others_and_more() {
    let base = "local a = 1\nreturn a\n";
    let shorter = "local a = 1\nlocal b = 2\nreturn a\n";
    let longer = "local a = 1\nlocal b = 2\nlocal c = 3\nreturn a\n";
    for preference in [
        ConflictPreference::None,
        ConflictPreference::Editor,
        ConflictPreference::Studio,
    ] {
        for (files, studio) in [(shorter, longer), (longer, shorter)] {
            let (merged, conflicts) = merged_script(base, files, studio, preference);
            assert!(merged == text(longer), "{preference:?}");
            assert!(conflicts.is_empty(), "{conflicts:?}");
        }
    }
    // A last line without its line break is not the start of a longer one.
    let (merged, conflicts) = merged_script("a\n", "a\nx", "a\nxy", ConflictPreference::None);
    assert!(merged == text("a\nx"));
    assert_eq!(conflicts.len(), 1);
}

/// Two different texts added at the same point are a choice like any other
/// overlap; they are not both kept one after the other.
#[test]
fn different_lines_added_at_one_point_are_a_choice_not_a_concatenation() {
    let base = "local a = 1\nreturn a\n";
    let files = "local a = 1\nlocal b = 2\nreturn a\n";
    let studio = "local a = 1\nlocal c = 3\nreturn a\n";
    let (merged, conflicts) = merged_script(base, files, studio, ConflictPreference::None);
    assert!(merged == text(files));
    assert_eq!(conflicts.len(), 1);
    let (merged, conflicts) = merged_script(base, files, studio, ConflictPreference::Editor);
    assert!(merged == text(files) && conflicts.is_empty());
    let (merged, conflicts) = merged_script(base, files, studio, ConflictPreference::Studio);
    assert!(merged == text(studio) && conflicts.is_empty());

    // Two scripts written from nothing are two versions, not one script.
    let (first, second) = (
        "return function() return 1 end\n",
        "return function() return 2 end\n",
    );
    let (merged, conflicts) = merged_script("", first, second, ConflictPreference::None);
    assert!(merged == text(first));
    assert_eq!(conflicts.len(), 1);

    // Each side appended a different last line.
    let (merged, conflicts) = merged_script(
        "return a\n",
        "return a\n-- files\n",
        "return a\n-- studio\n",
        ConflictPreference::None,
    );
    assert!(merged == text("return a\n-- files\n"));
    assert_eq!(conflicts.len(), 1);
}

/// Only a script with a last-sync text is merged by line: a first pairing has
/// no common text to merge from, and another kind of file is not text Renium
/// may rewrite.
#[test]
fn only_a_script_with_a_last_sync_text_is_merged_by_line() {
    let base = "a\nb\nc\n";
    let files = "a2\nb\nc\n";
    let studio = "a\nb\nc2\n";
    let mut conflicts = ConflictLog::new(ConflictPreference::None);
    let first = merge_entry(
        Path::new("src/Main.luau"),
        Some(&text(base)),
        Some(&text(files)),
        Some(&text(studio)),
        true,
        &mut conflicts,
    );
    assert!(first.value == Some(text(files)));
    assert_eq!(conflicts.open().len(), 1);
    let mut conflicts = ConflictLog::new(ConflictPreference::None);
    let notes = merge_entry(
        Path::new("src/Notes.txt"),
        Some(&text(base)),
        Some(&text(files)),
        Some(&text(studio)),
        false,
        &mut conflicts,
    );
    assert!(notes.value == Some(text(files)));
    assert_eq!(conflicts.open().len(), 1);
    let mut conflicts = ConflictLog::new(ConflictPreference::None);
    let binary = merge_entry(
        Path::new("src/Main.luau"),
        Some(&SnapshotEntry::file(vec![0xff, b'\n', b'x'])),
        Some(&SnapshotEntry::file(vec![0xff, b'\n', b'y'])),
        Some(&SnapshotEntry::file(vec![0xfe, b'\n', b'x'])),
        false,
        &mut conflicts,
    );
    assert!(binary.value == Some(SnapshotEntry::file(vec![0xff, b'\n', b'y'])));
    assert_eq!(conflicts.open().len(), 1);
}

/// A file of values is merged value by value, in the layout the files have.
#[test]
fn a_file_of_values_is_merged_by_what_it_gives() {
    let model = r#"{ "children": [ // lights
  { "name": "Lamp", "properties": { "Range": 8 } },
  { "name": "Bulb", "attributes": { "A": 1 } }
], "tags": ["x"] }"#;
    let replaced = |pairs: &[(&str, &str)]| {
        (pairs.iter()).fold(model.to_string(), |text, (old, new)| text.replace(old, new))
    };
    let (range, a, tags) = (
        ("8", "9"),
        ("\"A\": 1", "\"A\": 2, \"B\": 3"),
        ("\"x\"", "\"x\", \"y\""),
    );
    let added = ("} }\n]", "} },\n  {\n    \"name\": \"New\"\n  }\n]");
    let cases: [(&[_], &[_], &[_], bool); 4] = [
        (&[a], &[range], &[a, range], false),
        (&[tags, a], &[added], &[tags, a, added], false),
        (&[range], &[("8", "10"), tags], &[range, tags], true),
        (
            &[range],
            &[(
                "\n  { \"name\": \"Lamp\", \"properties\": { \"Range\": 8 } },",
                "",
            )],
            &[range],
            true,
        ),
    ];
    for (files, studio, merged, clashes) in cases {
        let mut conflicts = ConflictLog::new(ConflictPreference::Editor);
        let entry = merge_entry(
            Path::new("src/Kit.model.json"),
            Some(&text(model)),
            Some(&text(&replaced(files))),
            Some(&text(&replaced(studio))),
            false,
            &mut conflicts,
        );
        assert!(
            entry.value == Some(text(&replaced(merged))),
            "{files:?} {studio:?}"
        );
        let mut conflicts = ConflictLog::new(ConflictPreference::None);
        merge_entry(
            Path::new("src/Kit.model.json"),
            Some(&text(model)),
            Some(&text(&replaced(files))),
            Some(&text(&replaced(studio))),
            false,
            &mut conflicts,
        );
        assert_eq!(
            !conflicts.open().is_empty(),
            clashes,
            "{files:?} {studio:?}"
        );
    }
    // What no sync had yet was given by neither side.
    let set = r#"{"Set":{"$attributes":{"A":1}}}"#;
    for (studio, clashes) in [("{}", false), (r#"{"Set":{"$attributes":{"A":2}}}"#, true)] {
        let mut conflicts = ConflictLog::new(ConflictPreference::None);
        let part = merge_entry(
            Path::new("renium.project.jsonc/ReplicatedStorage"),
            None,
            Some(&text(set)),
            Some(&text(studio)),
            true,
            &mut conflicts,
        );
        assert!(part.value == Some(text(set)));
        assert_eq!(!conflicts.open().is_empty(), clashes);
    }
}

/// The merged text goes into the file with the line endings the file had;
/// Studio's line feeds do not rewrite every line of it.
#[test]
fn a_merged_script_keeps_the_line_endings_of_its_file() {
    let base = "local a = 1\r\nlocal b = 2\r\nreturn a\r\n";
    let files = "local a = 10\r\nlocal b = 2\r\nreturn a\r\n";
    let studio = "local a = 1\nlocal b = 2\nreturn a + b\n";
    let (merged, conflicts) = merged_script(base, files, studio, ConflictPreference::None);
    assert!(merged == text("local a = 10\r\nlocal b = 2\r\nreturn a + b\r\n"));
    assert!(conflicts.is_empty());
}

/// A file with mixed line endings, or with carriage returns alone, is not
/// merged by line: its endings could not be given back.
#[test]
fn a_script_with_mixed_or_bare_carriage_return_endings_is_not_merged_by_line() {
    for (base, files, studio) in [
        ("a\rb\rc\r", "A\rb\rc\r", "a\rb\rC\r"),
        ("a\r\nb\nc\r\n", "A\r\nb\nc\r\n", "a\nb\nC\n"),
    ] {
        let (merged, conflicts) = merged_script(base, files, studio, ConflictPreference::None);
        assert!(merged == text(files));
        assert_eq!(conflicts.len(), 1);
    }
}

#[test]
fn only_a_script_is_the_same_file_under_other_line_endings() {
    let (unix, windows) = (text("a\nb\n"), text("a\r\nb\r\n"));
    let same = |path: &str, left, right| entries_equivalent(Path::new(path), left, right);
    assert!(same("src/A.luau", Some(&unix), Some(&windows)));
    assert!(!same("src/A.txt", Some(&unix), Some(&windows)));
    assert!(same("src/A.txt", Some(&unix), Some(&unix)));
    let folder = SnapshotEntry::Directory;
    assert!(same("src", Some(&folder), Some(&folder)));
    assert!(same("src", None, None));
    assert!(!same("src", Some(&folder), None));
    assert!(!same("src/A.luau", Some(&unix), Some(&folder)));
}

fn unread(document: &SettingsBytecode) -> Vec<&str> {
    (document.instances.iter())
        .filter(|instance| crate::settings::held::stands_unchanged(&instance.properties))
        .map(|instance| instance.name.as_str())
        .collect()
}

#[test]
fn a_merge_reads_the_instances_that_differ_and_leaves_the_others() -> Result<()> {
    let path = PathBuf::from("instances/Workspace.renium");
    let part = |id: &str, clear: f64| {
        let mut part = settings_instance(id, &id[..1], "Part", Some(0));
        part.properties.insert("Transparency".into(), json!(clear));
        part.properties.insert("UnscaledVolume".into(), json!(2.0));
        part
    };
    let side = |ids: &str, parts: &[(&str, f64)]| {
        let mut instances = vec![settings_instance("ws", "Workspace", "Workspace", None)];
        instances.extend(parts.iter().map(|(name, clear)| part(name, *clear)));
        for instance in &mut instances {
            instance.settings_id.insert_str(0, ids);
        }
        ProjectSnapshot {
            entries: PathMap::from([(path.clone(), reference_merge_store(instances))]),
        }
    };
    let (merged, conflicts, changes) = merge_snapshots_with_changes(
        Some(&side(
            "",
            &[("A", 0.0), ("A2", 1.0), ("B", 0.0), ("C", 0.5), ("D", 0.5)],
        )),
        &side(
            "",
            &[("A", 0.25), ("A2", 1.0), ("B", 0.0), ("C", 0.5), ("D", 0.5)],
        ),
        &side(
            "debug:",
            &[("D", 0.5), ("C", 0.5), ("B", 0.75), ("A", 0.0), ("A2", 1.0)],
        ),
        ConflictPreference::None,
        None,
    )?;
    assert!(conflicts.is_empty(), "{conflicts:?}");
    let merged = settings_document(merged.entries.get(&path))?;
    let mut held = (merged.instances[1..].iter())
        .map(|part| (part.settings_id.as_str(), &part.properties["Transparency"]))
        .collect::<Vec<_>>();
    held.sort_by_key(|(id, _)| *id);
    let (a, b, twin, rest) = (json!(0.25), json!(0.75), json!(1.0), json!(0.5));
    let parts = [
        ("A", &a),
        ("A2", &twin),
        ("B", &b),
        ("C", &rest),
        ("D", &rest),
    ];
    assert_eq!(held, parts);
    // The engine never works out the volume of a shape again.
    let mut parts = merged.instances[1..].iter();
    assert!(parts.all(|part| part.properties["UnscaledVolume"] == json!(2.0)));
    assert_eq!(unread(&changes.aligned_studio[&path]), ["D", "C"]);
    Ok(())
}

#[test]
fn a_reference_cleared_in_an_instance_no_side_changed_is_pushed() -> Result<()> {
    let instance = reference_merge_instance;
    let (workspace, storage) = (
        PathBuf::from("instances/Workspace.renium"),
        PathBuf::from("instances/ReplicatedStorage.renium"),
    );
    let target = json!({
        "_type": "Ref",
        "settingsId": "target",
        "pathSegments": ["Workspace", "Target"],
        "pathOrdinals": [1, 1],
    });
    let side = |with_target: bool, other: Option<&Value>| {
        let mut parts = vec![instance("ws", "Workspace", "Workspace", None, None)];
        parts.extend(with_target.then(|| instance("target", "Target", "Folder", Some(0), None)));
        let values = vec![
            instance("rs", "ReplicatedStorage", "ReplicatedStorage", None, None),
            instance("pointer", "Pointer", "ObjectValue", Some(0), Some(&target)),
            instance("other", "Other", "NumberValue", Some(0), other),
        ];
        ProjectSnapshot {
            entries: PathMap::from([
                (workspace.clone(), reference_merge_store(parts)),
                (storage.clone(), reference_merge_store(values)),
            ]),
        }
    };
    let (merged, _, changes) = merge_snapshots_with_changes(
        Some(&side(true, Some(&json!(1)))),
        &side(true, Some(&json!(2))),
        &side(false, Some(&json!(1))),
        ConflictPreference::Studio,
        None,
    )?;
    let merged = settings_document(merged.entries.get(&storage))?;
    assert_eq!(
        merged.instances[1].properties["Value"],
        json!({"_type": "Ref"})
    );
    let studio = &changes.aligned_studio[&storage];
    assert_eq!(studio.instances[1].properties.get("Value"), Some(&target));
    Ok(())
}

#[test]
fn flat_script_beside_children_is_not_deleted_when_studio_comes_from_baseline() -> Result<()> {
    let store_path = PathBuf::from("src/ServerScriptService/__roblox_sync_settings.renium");
    let [main_flat, main_init, helper, branch_only] = [
        "Main.server.luau",
        "Main/init.server.luau",
        "Main/Helper.luau",
        "BranchOnly.server.luau",
    ]
    .map(|p| PathBuf::from("src/ServerScriptService").join(p));
    let store = |with_branch| {
        let mut rows = vec![
            settings_instance("sss", "ServerScriptService", "ServerScriptService", None),
            settings_instance("main", "Main", "Script", Some(0)),
            settings_instance("helper", "Helper", "ModuleScript", Some(1)),
        ];
        if with_branch {
            rows.push(settings_instance("branch", "BranchOnly", "Script", Some(0)));
        }
        reference_merge_store(rows)
    };
    let base = ProjectSnapshot {
        entries: PathMap::from([
            (store_path.clone(), store(false)),
            (main_flat.clone(), text("print('main')\n")),
            (helper, text("return 1\n")),
        ]),
    };
    let mut editor = base.clone();
    editor.entries.insert(store_path.clone(), store(true));
    editor
        .entries
        .insert(branch_only, text("print('branch')\n"));
    let (merged, conflicts, _) =
        merge_snapshots_with_changes(Some(&base), &editor, &base, ConflictPreference::None, None)?;
    assert!(conflicts.is_empty(), "{conflicts:?}");
    let kept = merged
        .entries
        .get(&main_init)
        .or(merged.entries.get(&main_flat));
    assert!(kept == Some(&text("print('main')\n")));
    let doc = settings_document(merged.entries.get(&store_path))?;
    assert_eq!(
        doc.instances
            .iter()
            .find(|i| i.settings_id == "main")
            .unwrap()
            .class_name,
        "Script"
    );
    Ok(())
}

/// The files lost the store and have a script under the name Studio gave it, with
/// its text but in its other form: they did not remove it.
#[test]
fn a_script_renamed_on_both_sides_is_found_in_its_other_form() -> Result<()> {
    let folder = Path::new("src/ServerScriptService");
    let store = |named: &str| {
        let rows = vec![
            settings_instance("sss", "ServerScriptService", "ServerScriptService", None),
            settings_instance("main", named, "ModuleScript", Some(0)),
        ];
        let path = folder.join("__roblox_sync_settings.renium");
        (path, reference_merge_store(rows))
    };
    let script = |file: &str, source: &str| (folder.join(file), text(source));
    let [base, studio] =
        [("Old", "return 1\n"), ("New", "return 2\n")].map(|(name, source)| ProjectSnapshot {
            entries: PathMap::from([store(name), script(&format!("{name}.luau"), source)]),
        });
    let editor = ProjectSnapshot {
        entries: PathMap::from([script("New/init.luau", "return 2\n")]),
    };
    let (_, conflicts, _) = merge_snapshots_with_changes(
        Some(&base),
        &editor,
        &studio,
        ConflictPreference::None,
        None,
    )?;
    let [lost] = &conflicts[..] else {
        panic!("more than the lost store: {conflicts:?}");
    };
    assert!(lost.detail.contains(".renium is missing"), "{lost:?}");
    Ok(())
}
