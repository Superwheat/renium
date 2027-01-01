//! Single cases of files that Git took away, brought back or changed while
//! Studio went on, and of conflicts and undos around them.

use crate::system::files::retry_denied;

use super::*;

const HERE: &str = "ReplicatedStorage";
const THERE: &str = "ServerStorage";
const STORE: &str = "instances/ReplicatedStorage.renium";

impl Day<'_> {
    fn set_in_files(&self, service: &str, id: &str, value: &str) -> Result<()> {
        let store = self.root.join(&self.scopes[service][0]);
        let mut document = decode_settings_bytecode(&fs::read(&store)?)?;
        let row = (document.instances.iter_mut()).find(|row| row.settings_id == id);
        let row = row.context("no such instance")?;
        row.properties.insert("Value".into(), json!(value));
        crate::system::files::atomic_write_file(&store, &encode_settings_bytecode(&document)?)
    }

    fn set_in_studio(&self, id: &str, value: &str) {
        let mut studio = self.studio.borrow_mut();
        studio.nodes.get_mut(id).unwrap().value = Some(value.into());
    }

    fn value_in_studio(&self, id: &str) -> Option<String> {
        self.studio.borrow().nodes.get(id)?.value.clone()
    }

    /// Git has every file as it was in `files`.
    fn check_out(&self, files: &ProjectSnapshot) -> Result<()> {
        let now = self.files()?;
        let paths = now.entries.keys().chain(files.entries.keys());
        apply_snapshot_paths(&self.root, &paths.cloned().collect(), files)
    }

    fn told(&mut self, command: &str) -> String {
        self.run(command)
            .unwrap_or_else(|error| format!("{error:#}"))
    }
}

fn script(name: &str, parent: &str, text: &str) -> Node {
    Node {
        name: name.into(),
        class: "ModuleScript".into(),
        parent: Some(parent.into()),
        source: Some(text.into()),
        value: None,
        attributes: BTreeMap::new(),
    }
}

#[test]
fn a_push_beside_a_service_without_its_files_leaves_its_scripts_their_text() -> Result<()> {
    for command in ["ps", "ps instances/ServerStorage.renium"] {
        let fixture = day_fixture()?;
        let below = [
            ("box", "Box", "Folder", "root"),
            ("tool", "Tool", "ModuleScript", "box"),
            ("part", "Part", "ModuleScript", "tool"),
            ("level", "Level", "StringValue", "root2"),
        ];
        let mut day = day_of(&fixture, &below)?;
        let before = day.files()?;
        let [store, folder] = day.scopes[HERE].clone().map(|path| day.root.join(path));
        fs::remove_file(store)?;
        retry_denied(|| fs::remove_dir_all(&folder))?;
        day.set_in_files(THERE, "level", "files")?;
        let answer = day.told(command);
        assert_eq!(day.value_in_studio("level").as_deref(), Some("files"));
        for id in ["tool", "part"] {
            let source = day.studio.borrow().nodes[id].source.clone();
            let text = format!("return '{id}'\n");
            assert_eq!(source, Some(text), "{command}: {answer}");
        }
        // Back from Git, they are still the last sync's.
        day.check_out(&before)?;
        (day.studio.borrow_mut().nodes.get_mut("tool").unwrap()).source = Some("studio".into());
        let answer = day.run("pl")?;
        assert!(!answer.contains("onflict"), "{command}: {answer}");
        let file = day.root.join("src/ReplicatedStorage/Box/Tool/init.luau");
        assert_eq!(fs::read_to_string(file)?, "studio", "{command}: {answer}");
    }
    Ok(())
}

#[test]
fn a_script_only_studio_has_gets_its_file_where_git_took_the_service_away() -> Result<()> {
    for moved in [false, true] {
        let fixture = day_fixture()?;
        let below = [
            ("box", "Box", "Folder", "root"),
            ("tool", "Tool", "ModuleScript", "box"),
        ];
        let mut day = day_of(&fixture, &below)?;
        let own = script("Own", "box", "return 'own'\n");
        day.studio.borrow_mut().nodes.insert("own".into(), own);
        if moved {
            day.move_row("box", [HERE, THERE], "root2")?;
        }
        let [store, folder] = day.scopes[HERE].clone().map(|path| day.root.join(path));
        fs::remove_file(store)?;
        if folder.exists() {
            retry_denied(|| fs::remove_dir_all(&folder))?;
        }
        let answer = day.run("pl")?;
        assert!(day.studio.borrow().nodes.contains_key("own"), "{answer}");
        let files = day.scripts()?;
        let own = files.iter().filter(|file| file.ends_with("Own.luau"));
        let own = own.collect::<Vec<_>>();
        assert_eq!(own.len(), 1, "{moved}: {files:?} {answer}");
        let text = fs::read_to_string(day.root.join(own[0]))?;
        assert_eq!(text, "return 'own'\n");
    }
    Ok(())
}

/// Studio opens its place without what was last synced, beside a script that
/// the files renamed since in a service whose store both sides changed. What Studio lost goes again at once, and the renamed one waits for
/// the decision: sent without it, it stood twice in Studio.
#[test]
fn a_renamed_script_waits_for_the_decision_when_its_place_opens_again() -> Result<()> {
    for moved in [false, true] {
        let fixture = day_fixture()?;
        let below = [
            ("box", "Box", "Folder", "root"),
            ("tool", "Tool", "ModuleScript", "root"),
            ("rest", "Rest", "ModuleScript", "root"),
            ("level", "Level", "StringValue", "root"),
            ("other", "Other", "StringValue", "root2"),
        ];
        let mut day = day_of(&fixture, &below)?;
        day.set_in_studio("level", "studio");
        day.save()?;
        let folder = day.root.join("src/ReplicatedStorage");
        fs::write(folder.join("Rest.luau"), "return 'synced'\n")?;
        day.set_in_files(THERE, "other", "synced")?;
        day.run("ps")?;
        day.set_in_files(HERE, "level", "files")?;
        let named = if moved { "Box/Tool.luau" } else { "Named.luau" };
        fs::create_dir_all(folder.join("Box"))?;
        fs::rename(folder.join("Tool.luau"), folder.join(named))?;
        day.reopen()?;
        let lost = super::super::open_place::lost_work(day.context, day.bridge)?;
        let gone = [
            format!("src/{HERE}/Rest.luau"),
            format!("instances/{THERE}.renium"),
        ];
        let paths = lost.paths.iter().collect::<BTreeSet<_>>();
        assert_eq!(paths, gone.each_ref().map(PathBuf::from).iter().collect());
        let mut args = automation_push_args(day.context, &json!({}), false)?;
        args.changed_paths = gone.map(|path| day.root.join(path)).into();
        day.arm();
        let answer = day.push(args, None, true)?.text;
        let studio = day.studio.borrow().nodes.clone();
        let text = studio["rest"].source.as_deref();
        assert_eq!(text, Some("return 'synced'\n"), "{answer}");
        assert_eq!(studio["other"].value.as_deref(), Some("synced"));
        let scripts = studio.values().filter(|node| node.source.is_some());
        assert_eq!(scripts.count(), 2, "{answer}");
        assert_eq!(studio["tool"].name, "Tool", "{answer}");
        assert!(answer.contains(named), "{answer}");
        assert_eq!(studio["level"].value.as_deref(), Some("studio"));
        day.start_deciding(ConflictSide::Editor)?;
        let [files, studio] = day.stand()?;
        assert_eq!(files, studio);
        let place = named.trim_end_matches(".luau");
        assert!(studio.contains(&format!("{HERE}/{place}")), "{studio:?}");
        assert_eq!(day.value_in_studio("level").as_deref(), Some("files"));
    }
    Ok(())
}

/// Studio made most of a service anew, and Git goes back to before that.
#[test]
fn earlier_files_go_over_a_service_studio_replaced_without_a_conflict() -> Result<()> {
    for moved in [false, true] {
        let names = (0..60).map(|index| (format!("part{index}"), format!("Part{index}")));
        let names = names.collect::<Vec<_>>();
        let parts = names
            .iter()
            .map(|(id, name)| (&**id, &**name, "StringValue", "old"));
        let below = [
            ("old", "Old", "Folder", "root"),
            ("new", "New", "Folder", "root"),
        ];
        let below = below.into_iter().chain(parts).collect::<Vec<_>>();
        let fixture = day_fixture()?;
        let mut day = day_of(&fixture, &below)?;
        let earlier = day.files()?;
        let mut studio = day.studio.borrow_mut();
        for (id, _) in &names {
            let mut node = studio.nodes.remove(id).unwrap();
            if moved {
                node.parent = Some("new".into());
                studio.nodes.insert(id.clone(), node);
            } else {
                node.value = Some("anew".into());
                studio.nodes.insert(format!("again-{id}"), node);
            }
        }
        drop(studio);
        day.run("pl")?;
        day.check_out(&earlier)?;
        let answer = day.told("ps");
        assert!(!answer.contains("conflict"), "{moved}: {answer}");
        let [files, studio] = day.stand()?;
        assert_eq!(files, studio, "{moved}: {answer}");
        let studio = day.studio.borrow();
        let parts = (studio.nodes.values()).filter(|node| node.class == "StringValue");
        let parts = parts.collect::<Vec<_>>();
        assert_eq!(parts.len(), 60);
        let values = parts.iter().filter_map(|node| node.value.as_deref());
        assert_eq!(values.collect::<String>(), "", "{moved}: {answer}");
    }
    Ok(())
}

#[test]
fn a_conflict_of_a_project_never_synced_stays_one_after_studio_restarts() -> Result<()> {
    let fixture = day_fixture()?;
    let mut day = Day::begin(&fixture, 1)?;
    let mut nodes = day.studio.borrow().nodes.clone();
    nodes.retain(|_, node| node.parent.is_none());
    nodes.insert("tool".into(), script("Tool", "root", "return 'studio'\n"));
    day.studio.borrow_mut().nodes = nodes;
    day.save()?;
    let file = day.root.join("src/ReplicatedStorage/Tool.luau");
    fs::create_dir_all(file.parent().unwrap())?;
    fs::write(&file, "return 'files'\n")?;
    let other = "src/ServerStorage/New.luau";
    fs::create_dir_all(day.root.join("src/ServerStorage"))?;
    fs::write(day.root.join(other), "return 'new'\n")?;
    let named = format!("ps {other}");
    for command in ["ps", "ps", &named, "ps"] {
        let answer = day.told(command);
        assert_eq!(answer.contains("conflict"), command == "ps", "{answer}");
        let ways = [
            "rbx lon --resolve ID=studio|editor",
            "--prefer studio|editor",
        ];
        let told = ways.iter().all(|way| answer.contains(way));
        assert_eq!(told, command == "ps", "{answer}");
        let source = day.studio.borrow().nodes["tool"].source.clone();
        assert_eq!(source.as_deref(), Some("return 'studio'\n"), "{answer}");
        assert_eq!(fs::read_to_string(&file)?, "return 'files'\n");
        day.reopen()?;
    }
    Ok(())
}

/// One side renamed or moved a script whose text the other one edited. A side
/// that replaces the other has both its way, and one that is preferred leaves
/// what is no conflict.
#[test]
fn a_side_that_replaces_the_other_tells_of_no_conflict_over_a_mere_rename() -> Result<()> {
    for case in 0..8 {
        let [by_studio, moved, prefers] = [1, 2, 4].map(|bit| case & bit != 0);
        let fixture = day_fixture()?;
        let below = [
            ("box", "Box", "Folder", "root"),
            ("tool", "Tool", "ModuleScript", "root"),
            ("rest", "Rest", "ModuleScript", "box"),
        ];
        let mut day = day_of(&fixture, &below)?;
        let folder = day.root.join("src/ReplicatedStorage");
        let edited = "return 'edited'\n";
        let named = if moved { "Box/Tool" } else { "Named" };
        let studio = day.studio.clone();
        if by_studio {
            let named = folder.join(format!("{named}.luau"));
            fs::rename(folder.join("Tool.luau"), named)?;
            studio.borrow_mut().nodes.get_mut("tool").unwrap().source = Some(edited.into());
        } else {
            fs::write(folder.join("Tool.luau"), edited)?;
            let mut studio = studio.borrow_mut();
            let tool = studio.nodes.get_mut("tool").unwrap();
            if moved {
                tool.parent = Some("box".into());
            } else {
                tool.name = "Named".into();
            }
        }
        day.arm();
        let answer = if prefers {
            let side = [ConflictPreference::Editor, ConflictPreference::Studio];
            let mut configuration = writing_pair();
            configuration.resolution_preference = Some(side[usize::from(by_studio)]);
            let setup = day.start(configuration)?;
            anyhow::ensure!(setup.error.is_none(), "{:?}", setup.error);
            format!("{:?}", setup.note)
        } else if by_studio {
            let replace = json!({ "replaceLocal": true });
            let pull = crate::automation::runtime::pull_into_files;
            pull(day.context, &replace, day.bridge, false)?
                .0
                .to_string()
        } else {
            day.run("ps --replace-studio")?
        };
        let case = format!("{by_studio}, {moved}, {prefers}: {answer}");
        assert!(!answer.contains("onflict"), "{case}");
        let [files, there] = day.stand()?;
        assert_eq!(files, there, "{case}");
        let stands = if prefers { named } else { "Tool" };
        assert!(
            files.contains(&format!("{HERE}/{stands}")),
            "{case} {files:?}"
        );
        let text = fs::read_to_string(folder.join(format!("{stands}.luau")))?;
        assert_eq!(text, edited, "{case}");
        let source = studio.borrow().nodes["tool"].source.clone();
        assert_eq!(source.as_deref(), Some(edited), "{case}");
    }
    Ok(())
}

/// The files go back to before a move that was synced: Studio moves the
/// instance back, and what refers to it from another service still does.
#[test]
fn a_move_taken_back_in_the_files_keeps_the_instance_in_studio() -> Result<()> {
    let by_file = format!("ps {STORE}");
    for (renamed, command) in [false, true]
        .into_iter()
        .flat_map(|renamed| [(renamed, "ps"), (renamed, &*by_file)])
    {
        let fixture = day_fixture()?;
        let below = [
            ("box", "Box", "Folder", "root"),
            ("kit", "Kit", "Folder", "root"),
            ("tool", "Tool", "ModuleScript", "box"),
            ("early", "Early", "ObjectValue", "root2"),
        ];
        let mut day = day_of(&fixture, &below)?;
        for target in ["tool", "kit"] {
            day.set_in_studio("early", target);
            day.run("pl")?;
            let before = day.files()?;
            if renamed {
                let op = json!({"op": "rename", "service": HERE, "path": target, "name": "Other"});
                day.edit_row(op)?;
            } else {
                let parent = if target == "kit" { "box" } else { "root" };
                day.move_row(target, [HERE, HERE], parent)?;
            }
            day.run(command)?;
            day.check_out(&before)?;
            let answer = day.run("ps")?;
            let [files, studio] = day.stand()?;
            assert_eq!(files, studio, "{answer}");
            assert!(day.studio.borrow().nodes.contains_key(target), "{answer}");
            assert_eq!(day.value_in_studio("early").as_deref(), Some(target));
        }
    }
    Ok(())
}

#[test]
fn an_instance_the_files_deleted_and_studio_moved_elsewhere_is_a_conflict() -> Result<()> {
    let classes = ["Folder", "StringValue", "ModuleScript"];
    let mut checks = Cases::default();
    for (command, class) in ["ps", "pl"]
        .into_iter()
        .flat_map(|c| classes.map(|k| (c, k)))
    {
        for (into, renamed, kept) in [
            ("root2", false, false),
            ("root2", false, true),
            ("root2", true, false),
            ("root2", true, true),
            ("rest", false, false),
            ("rest", false, true),
        ] {
            checks.add(move |_| {
                let fixture = day_fixture()?;
                let below = [
                    ("rest", "Rest", "Folder", "root"),
                    ("box", "Box", class, "root"),
                    ("level", "Level", "ModuleScript", "box"),
                    ("other", "Other", "StringValue", "root2"),
                ];
                let mut day = day_of(&fixture, &below)?;
                day.edit_row(json!({"op": "remove", "service": HERE, "path": "box"}))?;
                day.set_in_studio("other", "studio");
                let mut studio = day.studio.borrow_mut();
                let node = studio.nodes.get_mut("box").unwrap();
                node.parent = Some(into.into());
                if renamed {
                    node.name = "Crate".into();
                }
                drop(studio);
                let answer = day.told(command);
                let case = format!("{command}, {class}, {into}, {renamed}, {kept}: {answer}");
                assert!(answer.contains("conflict"), "{case}");
                assert!(day.studio.borrow().nodes.contains_key("level"), "{case}");
                let [files, _] = day.stand()?;
                let held = files.iter().any(|place| place.ends_with("Level"));
                assert!(!held, "{case} {files:?}");
                let side = [ConflictSide::Editor, ConflictSide::Studio][usize::from(kept)];
                day.start_deciding(side)?;
                let [files, studio] = day.stand()?;
                assert_eq!(files, studio, "{case}");
                let held = files.iter().any(|place| place.ends_with("Level"));
                assert_eq!(held, kept, "{case} {files:?}");
                let text = day.studio.borrow().nodes.get("level").cloned();
                let text = text.and_then(|node| node.source);
                assert_eq!(text, kept.then(|| "return 'level'\n".into()), "{case}");
                Ok(())
            });
        }
    }
    checks.run()
}

/// Both sides made a folder of one name, the files have a script in theirs,
/// and the pull leaves a conflict of something else.
#[test]
fn what_nobody_sent_below_something_both_sides_made_stays_through_pulls() -> Result<()> {
    let fixture = day_fixture()?;
    let mut day = day_of(&fixture, &[("level", "Level", "StringValue", "root")])?;
    let add =
        json!({"op": "add", "service": HERE, "parent": "root", "name": "Both", "class": "Folder"});
    day.edit_row(add)?;
    let add = json!({"op": "add", "service": HERE, "parent": "Both", "name": "Own", "class": "StringValue"});
    day.edit_row(add)?;
    let file = day.root.join("src/ReplicatedStorage/Both/Mine.luau");
    fs::create_dir_all(file.parent().unwrap())?;
    fs::write(&file, "return 'mine'\n")?;
    day.set_in_files(HERE, "level", "files")?;
    day.set_in_studio("level", "studio");
    let mut both = script("Both", "root", "");
    (both.class, both.source) = ("Folder".into(), None);
    day.studio.borrow_mut().nodes.insert("both".into(), both);
    let own = format!("{HERE}/Both/Own");
    for _ in 0..3 {
        let answer = day.told("pl");
        assert!(answer.contains("conflict"), "{answer}");
        assert_eq!(fs::read_to_string(&file)?, "return 'mine'\n", "{answer}");
        let [files, _] = day.stand()?;
        assert!(files.contains(&own), "{files:?} {answer}");
    }
    day.start_deciding(ConflictSide::Editor)?;
    let [files, studio] = day.stand()?;
    assert_eq!(files, studio);
    assert!(studio.contains(&format!("{HERE}/Both/Mine")), "{studio:?}");
    assert!(studio.contains(&own), "{studio:?}");
    Ok(())
}

/// A push by name of an edited instance finds it where Studio has it.
#[test]
fn an_edit_goes_to_the_instance_studio_renamed_or_moved() -> Result<()> {
    for moved in [false, true] {
        let fixture = day_fixture()?;
        let below = [
            ("box", "Box", "Folder", "root"),
            ("level", "Level", "StringValue", "root"),
        ];
        let mut day = day_of(&fixture, &below)?;
        let mut studio = day.studio.borrow_mut();
        let level = studio.nodes.get_mut("level").unwrap();
        if moved {
            level.parent = Some("box".into());
        } else {
            level.name = "Grade".into();
        }
        let wanted = (level.name.clone(), level.parent.clone());
        drop(studio);
        day.set_in_files(HERE, "level", "files")?;
        let answer = day.run(&format!("ps {STORE}"))?;
        let studio = day.studio.borrow();
        assert_eq!(studio.nodes.len(), 2 + below.len(), "{answer}");
        let level = &studio.nodes["level"];
        assert_eq!((level.name.clone(), level.parent.clone()), wanted);
        assert_eq!(level.value.as_deref(), Some("files"), "{answer}");
    }
    Ok(())
}

/// `ps STORE -u` and `-t PROPERTY` ask about what both sides changed and leave
/// what Studio alone changed.
#[test]
fn a_push_of_a_part_of_a_store_takes_no_edit_of_studio_back() -> Result<()> {
    for upserts in [false, true] {
        for both in [false, true] {
            let fixture = day_fixture()?;
            let below = [
                ("price", "Price", "StringValue", "root"),
                ("level", "Level", "StringValue", "root"),
            ];
            let mut day = day_of(&fixture, &below)?;
            day.set_in_studio("level", "studio");
            day.set_in_files(HERE, "price", "files")?;
            if both {
                day.set_in_files(HERE, "level", "files")?;
            }
            day.bridge.verified_full_pushes.lock_recover().clear();
            let _lease = day.bridge.activate_request_lease(Arc::new(
                crate::studio::bridge::BridgeRequestLease::new("push-fixture".into()),
            ))?;
            day.arm();
            let mut args = automation_push_args(day.context, &json!({}), false)?;
            args.changed_paths = vec![day.root.join(STORE)];
            if upserts {
                args.upsert_instances_only = true;
            } else {
                args.target_properties = vec!["Value".into()];
            }
            let answer = match day.push(args, None, false) {
                Ok(answer) => answer.text,
                Err(error) => format!("{error:#}"),
            };
            let case = format!("{upserts}, {both}: {answer}");
            assert_eq!(answer.contains("conflict"), both, "{case}");
            assert_eq!(
                day.value_in_studio("level").as_deref(),
                Some("studio"),
                "{case}"
            );
            if !both {
                assert_eq!(
                    day.value_in_studio("price").as_deref(),
                    Some("files"),
                    "{case}"
                );
            }
        }
    }
    Ok(())
}

/// What the files deleted with an instance that Studio changed comes with it
/// where the decision is for Studio's, and the other way round.
#[test]
fn a_decision_that_keeps_an_instance_keeps_what_stands_in_it() -> Result<()> {
    for by_studio in [false, true] {
        for command in ["lon", "ps", "pl"] {
            let fixture = day_fixture()?;
            let below = [
                ("box", "Box", "StringValue", "root"),
                ("level", "Level", "Folder", "box"),
                ("deep", "Deep", "ModuleScript", "level"),
                ("early", "Early", "ObjectValue", "level"),
            ];
            let mut day = day_of(&fixture, &below)?;
            day.set_in_studio("early", "deep");
            day.run("pl")?;
            if by_studio {
                let ids = ["box", "level", "deep", "early"];
                let mut studio = day.studio.borrow_mut();
                studio.nodes.retain(|id, _| !ids.contains(&&**id));
                drop(studio);
                day.set_in_files(HERE, "box", "changed")?;
            } else {
                day.edit_row(json!({"op": "remove", "service": HERE, "path": "box"}))?;
                day.set_in_studio("box", "changed");
            }
            if command != "lon" {
                assert!(day.told(command).contains("conflict"));
            }
            let side = [ConflictSide::Studio, ConflictSide::Editor][usize::from(by_studio)];
            day.start_deciding(side)?;
            let [files, studio] = day.stand()?;
            let wanted = ["", "/Level", "/Level/Deep", "/Level/Early"];
            let wanted = wanted.map(|below| format!("{HERE}/Box{below}"));
            assert_eq!(files, wanted.into(), "{by_studio}, {command}");
            assert_eq!(files, studio, "{by_studio}, {command}");
            let file = day.root.join("src/ReplicatedStorage/Box/Level/Deep.luau");
            assert_eq!(fs::read_to_string(file)?, "return 'deep'\n");
            let studio = day.studio.borrow();
            let named = |name: &str| studio.nodes.iter().find(|(_, node)| node.name == name);
            let (deep, script) = named("Deep").unwrap();
            assert_eq!(script.source.as_deref(), Some("return 'deep'\n"));
            let early = named("Early").unwrap().1;
            assert_eq!(early.value.as_ref(), Some(deep), "{by_studio}, {command}");
        }
    }
    Ok(())
}
