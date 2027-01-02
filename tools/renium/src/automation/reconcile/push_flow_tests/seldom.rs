//! What a push and a start do where Studio answers as it seldom does.
use super::*;
use crate::tests::support::{settings_document, settings_instance};

const STORE: &str = "instances/ReplicatedStorage.renium";

/// A store of parts with these values of `Transparency`.
fn parts(values: impl IntoIterator<Item = f64>) -> Result<Vec<u8>> {
    let service = "ReplicatedStorage";
    let mut rows = vec![settings_instance("root", service, service, None)];
    for (at, value) in values.into_iter().enumerate() {
        let (id, name) = (format!("part{at}"), format!("Part{at}"));
        let mut part = settings_instance(id, name, "Part", Some(0));
        part.properties.insert("Transparency".into(), json!(value));
        rows.push(part);
    }
    encode_settings_bytecode(&settings_document(rows))
}

fn held(store: &SnapshotEntry) -> Result<Vec<Value>> {
    let SnapshotEntry::File(store) = store else {
        bail!("no file");
    };
    let rows = decode_settings_bytecode(store)?.instances;
    Ok((rows.iter().skip(1))
        .filter_map(|row| row.properties.get("Transparency").cloned())
        .collect())
}

/// A project whose last sync holds `synced`, of which Studio has `studio` and
/// the files `files`.
fn project(synced: &[u8], studio: &[u8], files: &[u8]) -> Result<(Fixture, ProjectSnapshot)> {
    let mut fixture = Fixture::new()?;
    fixture.context.experience.clone_from(&fixture.context.root);
    let bridge = fixture.bridge.as_ref().unwrap();
    crate::studio::bridge::routing_tests::take_patches(bridge);
    let root = Path::new(&fixture.context.root);
    fs::create_dir_all(root.join("src"))?;
    let scopes = [PathBuf::from("src"), PathBuf::from("instances")];
    let store = root.join(STORE);
    crate::system::files::atomic_write_file(&store, synced)?;
    let mut last = capture_snapshot(root, &scopes)?;
    remember_pushed(&fixture.context, bridge, &scopes, &last)?;
    crate::system::files::atomic_write_file(&store, files)?;
    // A comparison reads the services, not the folders that hold them.
    for folder in &scopes {
        last.entries.remove(folder);
    }
    let mut there = last.clone();
    there
        .entries
        .insert(STORE.into(), SnapshotEntry::file(studio.to_vec()));
    replace_capture(there);
    Ok((fixture, last))
}

/// Lets the next start read Studio, as a new background process does.
fn reads_studio(fixture: &Fixture) {
    let bridge = fixture.bridge.as_ref().unwrap();
    bridge.verified_full_pushes.lock_recover().clear();
}

/// Has the next capture find `values` in Studio, which it stages.
fn studio_holds(
    last: &ProjectSnapshot,
    values: &[f64],
    meanwhile: impl FnOnce() + 'static,
) -> Result<()> {
    let mut there = last.clone();
    let store = PathBuf::from(STORE);
    (there.entries).insert(
        store.clone(),
        SnapshotEntry::file(parts(values.iter().copied())?),
    );
    CAPTURES.with(|slot| {
        slot.borrow_mut().push_back(Box::new(move |_| {
            meanwhile();
            apply_snapshot_paths(&last_requested().1, &HashSet::from([store]), &there)?;
            Ok(there)
        }));
    });
    Ok(())
}

/// Live Sync of `fixture`, whose last sync both sides hold as `last`.
fn pair(fixture: &Fixture, last: &ProjectSnapshot) -> Result<(Coordinator, PairSetup)> {
    let coordinator = Coordinator::default();
    let configuration = PairConfiguration {
        mode: PairMode::Reconcile,
        conflict_preference: ConflictPreference::None,
        resolution_preference: None,
        decisions: Default::default(),
        runtime_settings: Map::new(),
    };
    let bridge = fixture.bridge.as_ref().unwrap();
    let setup = coordinator.prepare(&fixture.context, bridge, configuration)?;
    let mut record = load_record(&fixture.context, &setup.key)?.context("no record")?;
    let root = Path::new(&fixture.context.root);
    record.baseline = Some(StoredSnapshot::write(root, &setup.key, last)?);
    write_record(&fixture.context, &setup.key, &record)?;
    Ok((coordinator, setup))
}

fn baseline(fixture: &Fixture, setup: &PairSetup) -> Result<Vec<Value>> {
    let record = load_record(&fixture.context, &setup.key)?.context("no record")?;
    let baseline = record.baseline.context("no baseline")?;
    let baseline = baseline.load(Path::new(&fixture.context.root), &setup.key)?;
    held(&baseline.entries[Path::new(STORE)])
}

/// Where Studio cannot take the values of a store as one patch, they go there
/// one by one, and the undo of the push holds them once.
#[test]
fn values_studio_takes_as_no_patch_are_sent_one_by_one() -> Result<()> {
    let before = parts([0.0, 0.0])?;
    let (fixture, _) = project(&before, &before, &parts([0.5, 0.0])?)?;
    let sent = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&sent);
    MUTATION.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |_, input| {
            assert_eq!(input.plan.bulk_property_patches.len(), 1);
            MUTATION.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move |_, input| {
                    assert!(input.plan.bulk_property_patches.is_empty());
                    for change in input.collected()?.property_changes {
                        let name = change.path_segments.last().cloned();
                        seen.lock().unwrap().push((name, change.properties));
                    }
                    Ok(StagedPushResult {
                        read: HashSet::new(),
                        generated: ProjectSnapshot::default(),
                        summary: summary(true),
                    })
                }));
            });
            let refused = json!({
                "ok": true, "fallbackFullCapture": true, "fallbackReason": "model_scale",
            });
            Ok(StagedPushResult {
                read: HashSet::new(),
                generated: ProjectSnapshot::default(),
                summary: refused.as_object().unwrap().clone(),
            })
        }));
    });
    let mut args = fixture.push_args();
    args.replace_studio = false;
    let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
    let services = std::slice::from_ref(&fixture.service);
    let answer = push_project_delta(context, bridge, services, args, None)?;
    let value = Map::from_iter([("Transparency".to_string(), json!(0.5))]);
    assert_eq!(*sent.lock().unwrap(), [(Some("Part0".to_string()), value)]);
    let root = Path::new(&context.root);
    let entry = answer["historyId"].as_str().context("no undo is kept")?;
    history::revert_sync(root, Path::new(&context.source), entry)?;
    assert_eq!(
        held(&SnapshotEntry::file(fs::read(root.join(STORE))?))?,
        [0.0, 0.0]
    );
    let entries = fs::read_dir(root.join(".renium/editor-history/sync"))?;
    let entries = entries.filter_map(std::result::Result::ok);
    let entries = entries.filter(|entry| entry.path().join("entry.rmp").is_file());
    assert_eq!(entries.count(), 2);
    Ok(())
}

/// Many values of one edit that Live Sync sends go as one patch, made against
/// what Studio holds by then.
#[test]
fn live_sync_sends_many_values_as_one_patch_against_what_studio_holds() -> Result<()> {
    let count = 80;
    let before = parts(vec![0.0; count])?;
    let studio = parts((0..count).map(|at| if at < 5 { 0.5 } else { 0.0 }))?;
    let (fixture, last) = project(&before, &studio, &parts(vec![0.5; count])?)?;
    let (coordinator, setup) = pair(&fixture, &last)?;
    MUTATION.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |_, input| {
            assert!(input.plan.changed_paths.is_empty());
            let [patch] = input.plan.bulk_property_patches.as_slice() else {
                bail!("no patch was sent");
            };
            assert_eq!(patch.instance_count, count - 5);
            Ok(StagedPushResult {
                read: HashSet::new(),
                generated: ProjectSnapshot::default(),
                summary: summary(true),
            })
        }));
    });
    let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
    let paths = [PathBuf::from(STORE)];
    coordinator.push_editor_changes(context, &setup.key, bridge, &paths, (None, None))?;
    assert!(MUTATION.with(|slot| slot.borrow().is_none()));
    assert_eq!(baseline(&fixture, &setup)?, vec![json!(0.5); count]);
    Ok(())
}

/// Live Sync reads back what it sent where Studio put some of its values off:
/// the last sync holds them as Studio has them, and the files stay unsent.
#[test]
fn live_sync_knows_what_studio_put_off() -> Result<()> {
    let before = parts([0.0, 0.0])?;
    let (fixture, last) = project(&before, &parts([0.0, 0.5])?, &parts([0.5, 0.5])?)?;
    let (coordinator, setup) = pair(&fixture, &last)?;
    MUTATION.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(|_, _| {
            let mut committed = summary(false);
            committed.insert("supplementalImportPendingWrites".into(), json!(1));
            committed.insert(
                "supplementalImportPendingFields".into(),
                json!([{
                    "service": "ReplicatedStorage", "settingsId": "part0", "className": "Part",
                    "pathSegments": ["ReplicatedStorage", "Part0"], "pathOrdinals": [1, 1],
                    "properties": {"Transparency": 0.5},
                }]),
            );
            Ok(StagedPushResult {
                read: HashSet::new(),
                generated: ProjectSnapshot::default(),
                summary: committed,
            })
        }));
    });
    let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
    let paths = [PathBuf::from(STORE)];
    let applied =
        coordinator.push_editor_changes(context, &setup.key, bridge, &paths, (None, None))?;
    assert_eq!(applied.deferred, paths);
    let store = Path::new(&context.root).join(STORE);
    assert!(!applied.accepted.contains_key(&store));
    assert_eq!(baseline(&fixture, &setup)?, [0.0, 0.5]);
    assert_eq!(held(&SnapshotEntry::file(fs::read(store)?))?, [0.5, 0.5]);
    Ok(())
}

/// A push that closes Studio and opens the place again goes on with the Studio
/// that came back.
#[test]
fn a_push_goes_on_in_the_studio_that_opened_again() -> Result<()> {
    let before = parts([0.0])?;
    let (fixture, _) = project(&before, &before, &parts([0.5])?)?;
    let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
    let opened = Arc::new(Mutex::new(Tracker::default()));
    let plugin = fixture_runtime(bridge, ("opened-again", 0), Arc::clone(&opened));
    let closed = Arc::clone(&fixture.tracker);
    MUTATION.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |_, _| {
            closed.lock().unwrap().fail_requests = Some("this Studio is closed");
            let mut summary = summary(true);
            summary.insert(
                "protectedOfflineApply".into(),
                json!({
                    "ok": true, "previousRuntimeId": "push-fixture",
                    "reopenedRuntimeId": "opened-again",
                }),
            );
            Ok(StagedPushResult {
                read: HashSet::new(),
                generated: ProjectSnapshot::default(),
                summary,
            })
        }));
    });
    let mut args = fixture.push_args();
    args.replace_studio = false;
    let services = std::slice::from_ref(&fixture.service);
    let scopes = [PathBuf::from("src"), PathBuf::from("instances")];
    let sent = capture_snapshot(Path::new(&context.root), &scopes)?;
    CAPTURES.with(|slot| slot.borrow_mut().push_back(Box::new(|_| Ok(sent))));
    let pushed = push_project_delta(context, bridge, services, args, None);
    let asked = std::mem::take(&mut opened.lock().unwrap().asked);
    fixture.tracker.lock().unwrap().fail_requests = None;
    let pushed = pushed.with_context(|| format!("{asked:?}"))?;
    assert_eq!(pushed["ok"], true);
    assert!(
        asked.iter().any(|step| step == "getStudioChangeState"),
        "{asked:?}"
    );
    drop(fixture);
    plugin.join().unwrap();
    Ok(())
}

/// A start writes what Studio holds as the files are written, where somebody
/// changed it there after it was compared. A value that Studio does not keep stays.
#[test]
fn a_start_writes_what_studio_changed_meanwhile() -> Result<()> {
    let before = parts([0.0, 0.5])?;
    let (fixture, last) = project(&before, &parts([0.25, 1.0])?, &before)?;
    reads_studio(&fixture);
    let (coordinator, mut setup) = pair(&fixture, &last)?;
    let unkept = json!([{
        "pathSegments": ["ReplicatedStorage", "Part1"], "className": "Part",
        "name": "Transparency", "value": 0.5, "holds": 1.0, "differs": true,
    }]);
    let unkept_file = unkept_path(Path::new(&fixture.context.root), &setup.key);
    crate::system::files::atomic_write_file(&unkept_file, unkept.to_string().as_bytes())?;
    let tracker = Arc::clone(&fixture.tracker);
    CAPTURES.with(|slot| slot.borrow_mut().clear());
    studio_holds(&last, &[0.25, 1.0], move || {
        tracker.lock().unwrap().edits["ReplicatedStorage"] = json!(1);
    })?;
    studio_holds(&last, &[0.75, 1.0], || ())?;
    let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
    coordinator.reconcile_with_gate_held(context, bridge, &mut setup)?;
    assert!(setup.error.is_none(), "{:?} {:?}", setup.error, setup.note);
    let written = fs::read(Path::new(&context.root).join(STORE))?;
    assert_eq!(held(&SnapshotEntry::file(written))?, [0.75, 0.5]);
    assert!(CAPTURES.with(|slot| slot.borrow().is_empty()));
    Ok(())
}

/// A preference for conflicts that somebody sets in the panel decides what a
/// running Live Sync left open.
#[test]
fn live_sync_takes_a_preference_of_the_panel() -> Result<()> {
    let (mut fixture, last) = project(&parts([0.0])?, &parts([0.25])?, &parts([0.5])?)?;
    reads_studio(&fixture);
    drop(pair(&fixture, &last)?);
    let bridge = Arc::new(fixture.bridge.take().unwrap());
    let context = fixture.context.clone();
    let root = PathBuf::from(&context.root);
    let live = crate::automation::live::Manager::default();
    let update = |preference| {
        let configuration = PairConfiguration {
            mode: PairMode::Reconcile,
            conflict_preference: preference,
            resolution_preference: None,
            decisions: Default::default(),
            runtime_settings: Map::new(),
        };
        live.update_runtime_settings(context.clone(), Arc::clone(&bridge), configuration)
    };
    assert!(
        update(ConflictPreference::Studio)?.is_none(),
        "nothing runs"
    );
    CAPTURES.with(|slot| slot.borrow_mut().clear());
    studio_holds(&last, &[0.25], || ())?;
    live.fixture_writing(context.id, &root, context.runtime_id.as_deref());
    let status = update(ConflictPreference::Studio).context("the preference did not start")?;
    let status = status.context("the preference changed nothing")?;
    live.cancel(context.id);
    assert_eq!(status["running"], true, "{status}");
    let written = fs::read(root.join(STORE))?;
    assert_eq!(held(&SnapshotEntry::file(written))?, [0.25]);
    Ok(())
}

/// The place a running Live Sync writes is its project's until it stops.
#[test]
fn another_project_cannot_take_the_place_of_a_running_live_sync() -> Result<()> {
    let store = parts([0.0])?;
    let (mut fixture, last) = project(&store, &store, &store)?;
    drop(pair(&fixture, &last)?);
    let bridge = Arc::new(fixture.bridge.take().unwrap());
    let context = fixture.context.clone();
    let mut other = context.clone();
    other.root = canonical_string(&crate::tests::support::temp_dir("another-project"))?;
    let live = crate::automation::live::Manager::default();
    live.ensure_target_available(&other, &bridge)?;
    let told = (false, false);
    let bridged = Arc::clone(&bridge);
    live.start(
        context.clone(),
        bridged,
        None,
        told,
        writing_pair(),
        json!({}),
    )?;
    let refused = live.ensure_target_available(&other, &bridge);
    let refused = refused.expect_err("the place was free").to_string();
    assert!(refused.contains("another project folder"), "{refused}");
    live.ensure_target_available(&context, &bridge)?;
    live.stop(context.id);
    live.ensure_target_available(&other, &bridge)
}

/// What Studio has of its own beside a pull is not what the last sync left in
/// the files, unless a switch of the panel held it back.
#[test]
fn a_start_over_a_held_pull_takes_the_files_of_it_for_the_last_sync() -> Result<()> {
    let store = parts([0.0])?;
    let (fixture, last) = project(&store, &store, &store)?;
    let (coordinator, mut setup) = pair(&fixture, &last)?;
    let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
    let root = Path::new(&context.root);
    let mut record = load_record(context, &setup.key)?.context("no record")?;
    let mut older = last.clone();
    (older.entries).insert(STORE.into(), SnapshotEntry::file(parts([0.5])?));
    record.baseline = Some(StoredSnapshot::write(root, &setup.key, &older)?);
    write_record(context, &setup.key, &record)?;
    let stage = project_comparison_stage(context, &sync_services())?;
    let paths = stage.publish_paths().to_vec();
    let mut left = LeftAlone::default();
    (left.files).insert(STORE.into(), Some(SnapshotEntry::file(parts([0.75])?)));
    bridge.verified_full_pushes.lock_recover().insert(
        "push-fixture".into(),
        VerifiedFullPush {
            connections: bridge.runtime_connection_signature("push-fixture"),
            input: plain_push_input(&automation_push_args(context, &json!({}), false)?)?,
            project: capture_snapshot(root, &paths)?,
            paths,
            proof: json!({"id": 1}),
            expires: Instant::now() + Duration::from_secs(60),
            sourcemap: Some(Box::default()),
            pulled: None,
            left,
            held_back: None,
            relay: None,
        },
    );
    // In another service, as the push reads the stores of its own again.
    let script = root.join("src/ServerStorage/New.luau");
    crate::system::files::atomic_write_file(&script, b"return 1")?;
    MUTATION.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(|_, _| {
            Ok(StagedPushResult {
                read: HashSet::new(),
                generated: ProjectSnapshot::default(),
                summary: summary(true),
            })
        }));
    });
    coordinator.reconcile_with_gate_held(context, bridge, &mut setup)?;
    assert!(setup.error.is_none(), "{:?}", setup.error);
    let sent = MUTATION.with(|slot| slot.borrow_mut().take()).is_none();
    assert!(sent, "nothing was sent");
    assert_eq!(baseline(&fixture, &setup)?, [0.0]);
    Ok(())
}
