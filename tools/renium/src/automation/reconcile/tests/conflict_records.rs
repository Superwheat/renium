//! The record each conflict producer makes, and what a decision by its id
//! does.

use super::*;

fn text(text: &str) -> SnapshotEntry {
    SnapshotEntry::File(text.as_bytes().to_vec())
}

fn instance(
    id: &str,
    name: &str,
    class_name: &str,
    parent: Option<usize>,
    properties: Value,
) -> SettingsBytecodeInstance {
    let mut instance =
        SettingsBytecodeInstance::new(id.into(), name.into(), class_name.into(), parent);
    instance.properties = properties.as_object().unwrap().clone();
    instance
}

fn document(instances: Vec<SettingsBytecodeInstance>) -> SettingsBytecode {
    SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances,
    }
}

fn decided(
    preference: ConflictPreference,
    decisions: &[(&str, ConflictSide)],
) -> ConflictDecisions {
    ConflictDecisions {
        preference,
        by_id: decisions
            .iter()
            .map(|(id, side)| ((*id).to_string(), *side))
            .collect(),
    }
}

fn is_conflict_id(id: &str) -> bool {
    id.len() == 8
        && id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

const STORE: &str = "instances/Workspace.renium";

/// Merges one Workspace store's three documents with the given decisions.
fn store_merge(
    documents: [&SettingsBytecode; 3],
    decisions: ConflictDecisions,
) -> (SettingsBytecode, Result<Vec<Conflict>>) {
    let mut log = ConflictLog::new(decisions);
    let merged = merge_reconciliation_settings_documents(
        Path::new(STORE),
        documents,
        &Default::default(),
        &mut log,
        &HashSet::new(),
        &HashSet::new(),
    );
    (merged, log.finish())
}

fn root() -> SettingsBytecodeInstance {
    instance("ws", "Workspace", "Workspace", None, json!({}))
}

fn named<'a>(document: &'a SettingsBytecode, name: &str) -> Option<&'a SettingsBytecodeInstance> {
    document
        .instances
        .iter()
        .find(|instance| instance.name == name)
}

/// The files edit P and add Y under it; Studio deletes P.
fn removed_parent_with_an_added_child() -> [SettingsBytecode; 3] {
    let base = document(vec![
        root(),
        instance("p", "P", "Folder", Some(0), json!({})),
    ]);
    let mut files = base.clone();
    files.instances[1]
        .attributes
        .insert("Edited".into(), json!(true));
    files
        .instances
        .push(instance("y", "Y", "Folder", Some(1), json!({})));
    let studio = document(vec![root()]);
    [base, files, studio]
}

#[test]
fn contradicting_decisions_lose_no_work_and_the_record_says_why() {
    let [base, files, studio] = removed_parent_with_an_added_child();
    let documents = [&base, &files, &studio];
    let open = store_merge(documents, ConflictPreference::None.into())
        .1
        .unwrap();
    let orphan = open
        .iter()
        .find(|conflict| conflict.instance.as_ref().unwrap().id == "y")
        .unwrap();
    assert!(
        orphan.detail.ends_with(
            "deciding studio removes it; deciding editor keeps it, bringing Workspace/P back if removed"
        ),
        "{}",
        orphan.detail
    );
    let removal = open
        .iter()
        .find(|conflict| conflict.id != orphan.id)
        .unwrap();
    // P removed as Studio did, Y kept as the files have it: Y keeps its
    // parent, with the files' edit of it.
    let (merged, after) = store_merge(
        documents,
        decided(
            ConflictPreference::None,
            &[
                (&removal.id, ConflictSide::Studio),
                (&orphan.id, ConflictSide::Editor),
            ],
        ),
    );
    assert!(after.unwrap().is_empty());
    let p = named(&merged, "P").expect("Y's decision brings P back");
    assert_eq!(p.attributes["Edited"], json!(true));
    let y = named(&merged, "Y").unwrap();
    assert_eq!(merged.instances[y.parent_index.unwrap()].name, "P");
}

/// What a run lists to decide is all there is, whichever side removed the
/// parent: no decision brings up another conflict.
#[test]
fn a_contested_removal_is_listed_with_what_stands_below_it() {
    let [base, edited, removed] = removed_parent_with_an_added_child();
    for documents in [[&base, &edited, &removed], [&base, &removed, &edited]] {
        let open = |decisions: ConflictDecisions| {
            let open = store_merge(documents, decisions).1.unwrap().into_iter();
            open.map(|conflict| conflict.id).collect::<BTreeSet<_>>()
        };
        let listed = open(ConflictPreference::None.into());
        assert_eq!(listed.len(), 2);
        for id in &listed {
            for side in [ConflictSide::Studio, ConflictSide::Editor] {
                let left = open(decided(ConflictPreference::None, &[(id, side)]));
                assert!(left.is_subset(&listed), "{left:?} of {listed:?}");
            }
        }
    }
}

/// One Workspace store as a whole comparison's snapshot.
fn store_snapshot(document: &SettingsBytecode) -> ProjectSnapshot {
    ProjectSnapshot {
        entries: BTreeMap::from([(
            PathBuf::from(STORE),
            reference_merge_store(document.instances.clone()),
        )]),
    }
}

/// A whole comparison of one store: the merged store, the conflicts left
/// open, and the decisions taken without effect.
fn compared(
    documents: [&SettingsBytecode; 3],
    decisions: ConflictDecisions,
) -> Result<(SettingsBytecode, Vec<Conflict>, Vec<MootDecision>)> {
    let [base, files, studio] = documents.map(store_snapshot);
    let (merged, open, changes) =
        merge_snapshots_with_changes(Some(&base), &files, &studio, decisions, None)?;
    Ok((
        settings_document(merged.entries.get(Path::new(STORE)))?,
        open,
        changes.moot_decisions,
    ))
}

#[test]
fn a_decision_for_values_that_changed_since_is_refused_with_what_is_open_now() {
    let base = document(vec![
        root(),
        instance("door", "Door", "Part", Some(0), json!({"Transparency": 0})),
    ]);
    let mut files = base.clone();
    files.instances[1]
        .properties
        .insert("Transparency".into(), json!(0.5));
    let mut studio = base.clone();
    studio.instances[1]
        .properties
        .insert("Transparency".into(), json!(0.2));
    let (_, listed, _) =
        compared([&base, &files, &studio], ConflictPreference::None.into()).unwrap();
    let listed = listed[0].id.clone();
    studio.instances[1]
        .properties
        .insert("Transparency".into(), json!(0.3));
    let error = compared(
        [&base, &files, &studio],
        decided(ConflictPreference::None, &[(&listed, ConflictSide::Studio)]),
    )
    .map(|_| ())
    .unwrap_err();
    let message = error.to_string();
    let refusal = error.downcast_ref::<RefusedDecisions>().unwrap();
    assert_eq!(refusal.unknown, std::slice::from_ref(&listed));
    let [now] = refusal.open.as_slice() else {
        panic!("{:#?}", refusal.open);
    };
    assert_ne!(now.id, listed);
    assert_eq!(now.studio, Some(json!(0.3)));
    assert!(
        message.contains(&format!("No open conflict has the id {listed}"))
            && message.contains(&format!(
                "open now: {} Workspace/Door: property Transparency: Studio has .3",
                now.id
            ))
            && message.ends_with("nothing was applied"),
        "{message}"
    );
}

/// A conflict says which of the siblings of one name it is about, and where a
/// reference leads on each side.
#[test]
fn a_conflict_tells_siblings_of_one_name_and_targets_apart() {
    let part = |id: &str, name: &str, under| instance(id, name, "Part", Some(under), json!({}));
    let item = |id: u8| {
        let unique = json!({"_type": "UniqueId", "value": format!("{id:032x}")});
        let properties = json!({"UniqueId": unique});
        instance(&id.to_string(), "Item", "Part", Some(0), properties)
    };
    let held = |light: u8, target: &str, trunk: &str| {
        let to = json!({"Value": {"_type": "Ref", "settingsId": target}});
        let mut body = part("body", "Body", 3);
        body.attributes.insert("Light".into(), json!(light));
        document(vec![
            root(),
            item(1),
            part("trunk", trunk, 1),
            item(2),
            body,
            instance("near", "Near", "ObjectValue", Some(3), to),
        ])
    };
    let base = held(1, "gone", "Body");
    let (files, studio) = (held(2, "body", "Body"), held(3, "trunk", "Body"));
    let texts = |open: &[Conflict]| {
        let paths = open.iter().map(|one| &one.instance.as_ref().unwrap().path);
        let texts = (paths.zip(open)).map(|(path, one)| {
            let detail = one.detail.strip_prefix(path.as_str());
            assert!(detail.is_some(), "{path}: {}", one.detail);
            one.detail.clone()
        });
        texts.collect::<BTreeSet<_>>()
    };
    let open = store_merge([&base, &files, &studio], ConflictPreference::None.into()).1;
    let open = open.unwrap();
    assert_eq!(
        texts(&open),
        BTreeSet::from([
            "Workspace/Item[2]/Body: attribute Light: Studio has 3, the files have 2, the last sync had 1".into(),
            "Workspace/Item[2]/Near: property Value: Studio has Workspace.Item[1].Body, the files have Workspace.Item[2].Body, the last sync had an instance that is gone (id gone)".into(),
        ])
    );
    // The name of the target tells nothing about what the two sides hold, and
    // is told to its end.
    let long = "Trunk".repeat(12);
    let named = held(3, "trunk", &long);
    let renamed = store_merge([&base, &files, &named], ConflictPreference::None.into()).1;
    let renamed = renamed.unwrap();
    let ids = |open: &[Conflict]| open.iter().map(|one| one.id.clone()).collect::<Vec<_>>();
    assert_eq!(ids(&renamed), ids(&open));
    let told = format!("Studio has Workspace.Item[1].{long}, the files have");
    assert!(texts(&renamed).iter().any(|text| text.contains(&told)));

    // Studio holds the two the other way round.
    let mut opened = held(3, "debug:0_9", "Trunk");
    opened.instances[2].settings_id = "debug:0_9".into();
    opened.instances[1..].rotate_left(2);
    for (row, parent) in [(2, 1), (3, 1), (5, 4)] {
        opened.instances[row].parent_index = Some(parent);
    }
    let [files, studio] = [&files, &opened].map(store_snapshot);
    let none: ConflictDecisions = ConflictPreference::None.into();
    let (_, open, _) = merge_snapshots_with_changes(None, &files, &studio, none, None).unwrap();
    assert_eq!(
        texts(&open),
        BTreeSet::from([
            "Workspace/Item[2]/Body (in Studio Workspace/Item[1]/Body): attribute Light: Studio has 3, the files have 2".into(),
            "Workspace/Item[2]/Near (in Studio Workspace/Item[1]/Near): property Value: Studio has Workspace.Item[2].Trunk, the files have Workspace.Item[2].Body".into(),
        ])
    );
}

/// The siblings and targets that a merge by rows leaves unread count too.
#[test]
fn a_merge_by_rows_names_instances_as_the_whole_store_does() {
    let held = |light: u8, target: &str| {
        let mut rows = vec![root()];
        for item in 1..=5 {
            let (at, id) = (rows.len(), format!("body{item}"));
            let item_id = format!("item{item}");
            rows.push(instance(&item_id, "Item", "Model", Some(0), json!({})));
            rows.push(instance(&id, "Body", "Part", Some(at), json!({})));
            if [2, 3].contains(&item) {
                let light = [("Light".into(), json!(light))];
                rows[at + 1].attributes = light.into_iter().collect();
            }
        }
        let to = json!({"Value": {"_type": "Ref", "settingsId": target}});
        rows.push(instance("near", "Near", "ObjectValue", Some(0), to));
        document(rows)
    };
    let stores = [held(1, "body1"), held(2, "body4"), held(3, "body5")];
    let open = |encode: fn(&SettingsBytecode) -> Result<Vec<u8>>| {
        let [base, files, studio] = stores.each_ref().map(|store| ProjectSnapshot {
            entries: BTreeMap::from([(STORE.into(), SnapshotEntry::File(encode(store).unwrap()))]),
        });
        let none: ConflictDecisions = ConflictPreference::None.into();
        let merged = merge_snapshots_with_changes(Some(&base), &files, &studio, none, None);
        let open = merged.unwrap().1.into_iter();
        open.map(|one| (one.id, one.detail)).collect::<Vec<_>>()
    };
    let by_rows = open(encode_settings_bytecode);
    assert_eq!(
        by_rows,
        open(crate::settings::bytecode::encode_settings_bytecode_v11)
    );
    let light = "attribute Light: Studio has 3, the files have 2, the last sync had 1";
    let texts = by_rows.into_iter().map(|(_, detail)| detail);
    assert_eq!(
        texts.collect::<BTreeSet<_>>(),
        BTreeSet::from([
            format!("Workspace/Item[2]/Body: {light}"),
            format!("Workspace/Item[3]/Body: {light}"),
            "Workspace/Near: property Value: Studio has Workspace.Item[5].Body, the files have Workspace.Item[4].Body, the last sync had Workspace.Item[1].Body".into(),
        ])
    );
}

#[test]
fn a_first_sync_names_a_conflict_alike_whatever_else_is_decided() {
    let held = |id: u8, name: &str, parent| {
        let unique = json!({"_type": "UniqueId", "value": format!("{id:032x}")});
        let properties = json!({"UniqueId": unique});
        instance(&id.to_string(), name, "Folder", Some(parent), properties)
    };
    let files = document(vec![root(), held(1, "Shop", 0), held(2, "Sign", 1)]);
    let studio = document(vec![root(), held(1, "Store", 0), held(2, "Sign", 0)]);
    let merge = |decisions| {
        let [files, studio] = [&files, &studio].map(store_snapshot);
        let (merged, open, _) =
            merge_snapshots_with_changes(None, &files, &studio, decisions, None).unwrap();
        let merged = settings_document(merged.entries.get(Path::new(STORE))).unwrap();
        (merged, open)
    };
    let listed = merge(ConflictPreference::None.into()).1;
    let of_kind = |kind| listed.iter().find(|one| one.kind == kind).unwrap();
    let [name, parent] = [ConflictKind::Name, ConflictKind::Parent].map(of_kind);
    for (named, shop) in [
        (ConflictSide::Studio, "Store"),
        (ConflictSide::Editor, "Shop"),
    ] {
        let one = [(name.id.as_str(), named)];
        let (_, open) = merge(decided(ConflictPreference::None, &one));
        assert_eq!(open.len(), 1, "{open:?}");
        assert_eq!((&open[0].id, &open[0].detail), (&parent.id, &parent.detail));
        for (placed, under) in [
            (ConflictSide::Studio, "Workspace"),
            (ConflictSide::Editor, shop),
        ] {
            let both = [one[0], (parent.id.as_str(), placed)];
            let (merged, open) = merge(decided(ConflictPreference::None, &both));
            assert!(open.is_empty(), "{open:?}");
            assert!(self::named(&merged, shop).is_some());
            let sign = self::named(&merged, "Sign").unwrap();
            assert_eq!(merged.instances[sign.parent_index.unwrap()].name, under);
        }
    }
}

#[test]
fn deciding_a_cycle_leaves_a_reference_conflict_open() {
    let base = document(vec![
        root(),
        instance("a", "A", "ObjectValue", Some(0), json!({})),
        instance("b", "B", "Folder", Some(0), json!({})),
        instance("t", "T", "Part", Some(0), json!({})),
    ]);
    let files = document(vec![
        root(),
        instance("a", "A", "ObjectValue", Some(0), json!({})),
        instance("b", "B", "Folder", Some(1), json!({})),
    ]);
    let studio = document(vec![
        root(),
        instance("b", "B", "Folder", Some(0), json!({})),
        instance(
            "a",
            "A",
            "ObjectValue",
            Some(1),
            json!({"Value": {"_type": "Ref", "settingsId": "t"}}),
        ),
        instance("t", "T", "Part", Some(0), json!({})),
    ]);
    let documents = [&base, &files, &studio];
    let open = store_merge(documents, ConflictPreference::None.into())
        .1
        .unwrap();
    let cycle = open
        .iter()
        .find(|conflict| conflict.detail.contains("cycle"))
        .expect("a cycle conflict");
    let reference = open
        .iter()
        .find(|conflict| conflict.kind == ConflictKind::Reference)
        .expect("a reference conflict");
    let after = store_merge(
        documents,
        decided(
            ConflictPreference::None,
            &[(&cycle.id, ConflictSide::Studio)],
        ),
    )
    .1
    .unwrap();
    assert!(
        after.iter().any(|conflict| conflict.id == reference.id),
        "the reference has no decision of its own: {after:#?}"
    );
    let (merged, after) = store_merge(
        documents,
        decided(
            ConflictPreference::None,
            &[
                (&cycle.id, ConflictSide::Studio),
                (&reference.id, ConflictSide::Studio),
            ],
        ),
    );
    assert!(after.unwrap().is_empty());
    assert!(
        named(&merged, "T").is_some(),
        "Studio's side keeps the target"
    );
}

#[test]
fn moves_on_both_sides_that_close_a_cycle_are_one_parent_record() {
    let base = document(vec![
        root(),
        instance("a", "A", "Folder", Some(0), json!({})),
        instance("b", "B", "Folder", Some(0), json!({})),
    ]);
    let mut files = base.clone();
    files.instances[2].parent_index = Some(1);
    let mut studio = base.clone();
    studio.instances[1].parent_index = Some(2);
    let (_, conflicts) = store_merge([&base, &files, &studio], ConflictPreference::None.into());
    let conflicts = conflicts.unwrap();
    let [conflict] = conflicts.as_slice() else {
        panic!("{conflicts:?}");
    };
    assert_eq!(conflict.kind, ConflictKind::Parent);
    assert_eq!(conflict.instance.as_ref().unwrap().id, "a");
    assert!(
        conflict.detail.contains("cycle among"),
        "{}",
        conflict.detail
    );
    let (merged, open) = store_merge(
        [&base, &files, &studio],
        decided(
            ConflictPreference::None,
            &[(&conflict.id, ConflictSide::Studio)],
        ),
    );
    assert!(open.unwrap().is_empty());
    let a = named(&merged, "A").unwrap();
    let b = named(&merged, "B").unwrap();
    assert_eq!(merged.instances[a.parent_index.unwrap()].name, "B");
    assert_eq!(merged.instances[b.parent_index.unwrap()].name, "Workspace");
}

#[test]
fn a_package_link_record_refuses_a_decision() {
    let link = instance("link", "PackageLink", "PackageLink", Some(1), json!({}));
    let base = document(vec![
        root(),
        instance("car", "Car", "Model", Some(0), json!({})),
        link,
    ]);
    let unlinked = document(vec![
        root(),
        instance("car", "Car", "Model", Some(0), json!({})),
    ]);
    let id = {
        let mut log = ConflictLog::new(ConflictPreference::None);
        pairing::protect_package_links(
            Path::new(STORE),
            Some(&base),
            &mut base.clone(),
            &mut unlinked.clone(),
            &Default::default(),
            &mut log,
        );
        let open = log.open();
        assert_eq!(
            open[0].instance.as_ref().unwrap().path,
            "Workspace/Car/PackageLink"
        );
        open[0].id.clone()
    };
    let mut log = ConflictLog::new(decided(
        ConflictPreference::None,
        &[(&id, ConflictSide::Editor)],
    ));
    pairing::protect_package_links(
        Path::new(STORE),
        Some(&base),
        &mut base.clone(),
        &mut unlinked.clone(),
        &Default::default(),
        &mut log,
    );
    let error = log.finish().unwrap_err().to_string();
    assert!(
        error.contains(&id) && error.contains("removes PackageLink"),
        "{error}"
    );
}

/// A pair record written while conflicts were sentences, field for field.
#[derive(Serialize)]
struct SentenceRecord {
    version: u8,
    identity: PairIdentity,
    mode: PairMode,
    conflict_preference: ConflictPreference,
    runtime_settings: Map<String, Value>,
    baseline: Option<store::StoredSnapshot>,
    head: Option<RecoveryHead>,
    conflicts: Vec<String>,
    resolution_required: bool,
    last_runtime_id: Option<String>,
    local_file_stamp: Option<LocalFileStamp>,
    local_file_digest: Option<String>,
    studio_checkpoint: Option<StudioCheckpoint>,
}

#[test]
fn a_record_with_sentence_conflicts_still_loads_and_keeps_writes_held() {
    let identity = PairIdentity {
        experience: "experience".into(),
        project: "project".into(),
        fingerprint: String::new(),
        game_id: None,
        place_id: None,
        local_file: None,
    };
    let sentences = |conflicts: &[&str]| SentenceRecord {
        version: SENTENCE_CONFLICTS_RECORD_VERSION,
        identity: identity.clone(),
        mode: PairMode::Verify,
        conflict_preference: ConflictPreference::None,
        runtime_settings: Map::new(),
        baseline: None,
        head: None,
        conflicts: conflicts.iter().map(|line| (*line).to_string()).collect(),
        resolution_required: true,
        last_runtime_id: Some("runtime".into()),
        local_file_stamp: None,
        local_file_digest: Some("digest".into()),
        studio_checkpoint: None,
    };
    let bytes = rmp_serde::to_vec(&sentences(&[
        "src/A.luau changed on both sides",
        "instances/Workspace.renium: Workspace/Door: property Transparency: ours=0.2 theirs=0.5 (base=0)",
    ]))
    .unwrap();
    let mut record: PairRecord = rmp_serde::from_slice(&bytes).unwrap();
    record.upgrade();
    assert_eq!(record.version, RECORD_VERSION);
    assert_eq!(record.local_file_digest.as_deref(), Some("digest"));
    assert!(record.resolution_required);
    assert!(record.differences.is_empty());
    assert_eq!(record.conflicts.len(), 2);
    for conflict in record.conflicts.iter() {
        assert!(!conflict.decidable && is_conflict_id(&conflict.id));
    }
    assert!(record.has_open_review(), "the sentences still hold writes");
    assert!(
        record.conflicts[0].covered_by_paths(&[PathBuf::from("src/A.luau")]),
        "a scoped push still settles a sentence"
    );

    let bytes = rmp_serde::to_vec(&sentences(&[
        "Studio and project files differ",
        "push: src/A.luau",
        "pull: instances/Workspace.renium",
        "3 more paths",
    ]))
    .unwrap();
    let mut record: PairRecord = rmp_serde::from_slice(&bytes).unwrap();
    record.upgrade();
    assert!(record.conflicts.is_empty());
    assert_eq!(
        record.differences,
        [
            "Studio and project files differ",
            "push: src/A.luau",
            "pull: instances/Workspace.renium",
            "3 more paths"
        ]
    );

    // A record of this version keeps its records whole.
    let mut log = ConflictLog::new(ConflictPreference::None);
    merge_conflicting_entry(
        Path::new("src/A.luau"),
        Some(&text("a\n")),
        Some(&text("b\n")),
        Some(&text("c\n")),
        false,
        &mut log,
    );
    record.conflicts = Arc::new(log.finish().unwrap());
    let decoded: PairRecord = rmp_serde::from_slice(&rmp_serde::to_vec(&record).unwrap()).unwrap();
    assert_eq!(
        serde_json::to_value(&decoded.conflicts).unwrap(),
        serde_json::to_value(&record.conflicts).unwrap()
    );
}

#[test]
fn a_store_missing_from_the_files_can_only_be_decided_for_studio() {
    let store = reference_merge_store(vec![root()]);
    let baseline = ProjectSnapshot {
        entries: BTreeMap::from([(PathBuf::from(STORE), store.clone())]),
    };
    let editor = ProjectSnapshot::default();
    let studio = baseline.clone();
    let (_, conflicts) =
        merge_snapshots(Some(&baseline), &editor, &studio, ConflictPreference::None).unwrap();
    let [conflict] = conflicts.as_slice() else {
        panic!("{conflicts:?}");
    };
    assert_eq!(conflict.kind, ConflictKind::Store);
    assert_eq!(conflict.only, Some(ConflictSide::Studio));
    assert_eq!(conflict.absent, ["files"]);
    let refused = merge_snapshots_with_changes(
        Some(&baseline),
        &editor,
        &studio,
        decided(
            ConflictPreference::None,
            &[(&conflict.id, ConflictSide::Editor)],
        ),
        None,
    )
    .err()
    .unwrap()
    .to_string();
    assert!(
        refused.contains("can only be decided for studio") && refused.contains(&conflict.id),
        "{refused}"
    );
    let (merged, open, changes) = merge_snapshots_with_changes(
        Some(&baseline),
        &editor,
        &studio,
        decided(
            ConflictPreference::None,
            &[(&conflict.id, ConflictSide::Studio)],
        ),
        None,
    )
    .unwrap();
    assert!(open.is_empty(), "{open:?}");
    assert!(merged.entries[Path::new(STORE)] == store);
    assert!(changes.editor.contains(Path::new(STORE)));
}
