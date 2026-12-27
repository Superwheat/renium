//! Seeded simulation of a push of many new instances into a service of which
//! Studio holds a few others.
//!
//! The push is made twice: from the whole documents, and with the values of
//! the new instances left in the store file, where the import reads them. Some
//! of the new roots stand in Studio by then, so that the push makes what is
//! below them one by one. What Studio is sent is the same both ways, and where
//! the push names the new roots alone, as that of an import of a model does.

use super::*;
use crate::editor::sync::{
    build_native_import, collect_prepared_editor_changes, document_of_targets, keep_beside_import,
    tell_of_created,
};
use crate::settings::equivalence::unread_ids;
use crate::studio::bridge::routing_tests::{connect, edit_info, fixture};
use crate::studio::native::import::select_editor_binary_import;
use crate::tests::support::{SimRng, run_seeds};
use std::sync::atomic::{AtomicUsize, Ordering};
use tungstenite::{Message, WebSocket, protocol::Role};

const STORE: &str = "src/Workspace/__roblox_sync_settings.renium";

fn row(
    id: String,
    name: &str,
    class: &str,
    parent: Option<usize>,
    unique: usize,
) -> SettingsBytecodeInstance {
    let mut row = SettingsBytecodeInstance::new(id, name.into(), class.into(), parent);
    let unique = json!({"_type": "UniqueId", "value": format!("{unique:032x}")});
    row.properties.insert("UniqueId".into(), unique);
    row
}

/// What Studio holds.
fn held(rng: &mut SimRng) -> SettingsBytecode {
    let mut instances = vec![
        SettingsBytecodeInstance::new("1".into(), "Workspace".into(), "Workspace".into(), None),
        row("debug:0_1".into(), "Baseplate", "Part", Some(0), 1),
        row("debug:0_2".into(), "Held", "Folder", Some(0), 2),
        row("debug:0_3".into(), "Under", "Part", Some(2), 3),
    ];
    if rng.below(2) == 0 {
        instances[0].properties.insert(
            "CurrentCamera".into(),
            json!({"_type": "Ref", "settingsId": "debug:0_4"}),
        );
        instances.push(row("debug:0_4".into(), "Camera", "Camera", Some(0), 4));
    }
    SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances,
    }
}

fn give_values(rng: &mut SimRng, row: &mut SettingsBytecodeInstance) {
    let some = |rng: &mut SimRng| rng.below(3) == 0;
    let mut values = Vec::new();
    match row.class_name.as_str() {
        "Part" | "MeshPart" | "UnionOperation" => {
            values.push(("Transparency", json!(rng.below(4) as f64 / 4.0)));
            values.push((
                "Size",
                json!({"_type": "Vector3", "x": 1.0 + rng.below(3) as f64, "y": 1.0, "z": 2.0}),
            ));
        }
        "Model" if some(rng) => values.push(("Scale", json!(1.0 + rng.below(3) as f64))),
        "SurfaceAppearance" => values.push(("ColorMap", json!("rbxassetid://7"))),
        "StringValue" => values.push(("Value", json!("x".repeat(rng.below(200))))),
        "Script" => values.push(("Source", json!(crate::settings::EXTERNAL_SOURCE_MARKER))),
        _ => (),
    }
    if row.class_name == "MeshPart" {
        let mesh = format!("rbxassetid://{}", 100 + rng.below(3));
        values.push(("MeshId", json!(mesh)));
        if some(rng) {
            let fidelity = json!({"_type": "EnumItem", "name": "Hull"});
            values.push(("CollisionFidelity", fidelity));
        }
    }
    if row.class_name == "UnionOperation" {
        for name in ["MeshData2", "ChildData2", "PhysicalConfigData"] {
            let data = base64::encode(format!("CSGPHS-{name}-{}", rng.below(3)));
            values.push((name, json!({"_type": "SharedString", "base64": data})));
        }
    }
    if rng.below(6) == 0 {
        values.push(("SourceAssetId", json!(1000 + rng.below(9))));
    }
    if rng.below(6) == 0 {
        values.push(("Tags", json!(["Lit"])));
    }
    for (name, value) in values {
        row.properties.insert(name.into(), value);
    }
    if some(rng) {
        let name = ["Level", "RBXLevel"][rng.below(2)];
        row.attributes.insert(name.into(), json!(rng.below(5)));
    }
}

/// `held` with many new instances beside and below what it has, and the files
/// of their scripts.
fn grown(rng: &mut SimRng, held: &SettingsBytecode) -> (SettingsBytecode, Vec<PathBuf>) {
    let mut files = held.clone();
    let rows = &mut files.instances;
    // At times a new instance holds one Studio has elsewhere.
    let moved = (rng.below(4) == 0).then(|| rows.remove(3));
    if moved.is_some() && rows.len() == 4 {
        rows[0].properties.insert(
            "CurrentCamera".into(),
            json!({"_type": "Ref", "settingsId": "debug:0_4"}),
        );
    }
    let first = rows.len();
    let mut paths = rows
        .iter()
        .map(|_| PathBuf::from("src/Workspace"))
        .collect::<Vec<_>>();
    paths[2].push("Held");
    let mut scripts = Vec::new();
    for index in 0..24 + rng.below(40) {
        let class = [
            "Folder",
            "Folder",
            "Model",
            "Model",
            "Part",
            "Part",
            "MeshPart",
            "UnionOperation",
            "ObjectValue",
            "StringValue",
            "SurfaceAppearance",
            "Script",
        ][rng.below(12)];
        let twin = rng.below(5) == 0 && !matches!(class, "Script" | "Folder" | "Model");
        let name = if twin {
            "Twin".into()
        } else {
            format!("Item{index}")
        };
        let holders = (first..rows.len())
            .filter(|at| matches!(rows[*at].class_name.as_str(), "Folder" | "Model"))
            .collect::<Vec<_>>();
        let parent = match rng.below(8) {
            0 => 0,
            1 => 2,
            _ if holders.is_empty() => 0,
            _ => holders[rng.below(holders.len())],
        };
        let id = match rng.below(2) {
            0 => format!("item-{index}"),
            _ => format!("debug:0_{}", 100 + index),
        };
        let mut added = row(id, &name, class, Some(parent), 100 + index);
        give_values(rng, &mut added);
        let path = paths[parent].join(&name);
        if class == "Script" {
            scripts.push(path.with_file_name(format!("{name}.server.luau")));
        }
        paths.push(path);
        rows.push(added);
    }
    if let Some(mut moved) = moved {
        let holder = (first..rows.len()).find(|at| rows[*at].class_name == "Folder");
        moved.parent_index = Some(holder.unwrap_or(2));
        rows.push(moved);
    }
    let ids = rows
        .iter()
        .map(|row| row.settings_id.clone())
        .collect::<Vec<_>>();
    for row in &mut rows[first..] {
        let name = match row.class_name.as_str() {
            "ObjectValue" => "Value",
            "Model" => "PrimaryPart",
            _ => continue,
        };
        let at = 1 + rng.below(ids.len() - 1);
        let target = match rng.below(3) {
            0 => json!({"_type": "Ref", "instanceIndex": at + 1}),
            1 => json!({"_type": "Ref", "settingsId": ids[at]}),
            _ => continue,
        };
        row.properties.insert(name.into(), target);
    }
    (files, scripts)
}

/// Answers which of the new roots a push asks for Studio lacks: all but the
/// ones it holds by now.
fn answer(stream: std::net::TcpStream, stands: impl Fn(&str) -> bool) {
    let mut socket = WebSocket::from_raw_socket(stream, Role::Client, None);
    while let Ok(Message::Text(text)) = socket.read() {
        let asked: Value = serde_json::from_str(&text).unwrap();
        let roots = asked["params"]["roots"].as_array();
        assert_eq!(
            asked["method"] == "getEditorServiceChangeGenerations",
            roots.is_some()
        );
        let absent = roots.into_iter().flatten();
        let absent = absent
            .map(|above| {
                let names = above["roots"].as_object().unwrap().keys();
                names.filter(|name| !stands(name)).collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let result = json!({
            "generations": {"Workspace": 7},
            "hasPackageLinks": {"Workspace": false},
            "absentRoots": absent,
            "packages": [],
        });
        let reply = json!({"id": asked["id"], "ok": true, "result": result});
        socket
            .send(Message::Text(reply.to_string().into()))
            .unwrap();
    }
}

struct Push {
    /// What Studio is sent, in parts.
    sent: Vec<(&'static str, String)>,
    /// The instances whose values the plan left in the store file, and those
    /// of them that no import brings.
    left: usize,
    one_by_one: usize,
}

/// The push of `desired` to a Studio that holds `observed`, or of the new
/// roots of its store by their ids where `held` is what that Studio holds;
/// `None` where it replaces the service whole.
fn push(
    root: &Path,
    (desired, observed): (&ProjectSnapshot, &ProjectSnapshot),
    (read, imports): (StoresRead, Option<&ImportedStores>),
    held: Option<&SettingsBytecode>,
    stands: impl Fn(&str) -> bool + Send,
) -> Result<Option<Push>> {
    let store = PathBuf::from(STORE);
    let mut prepared = HashMap::new();
    let mut paths = project_replacement_paths(desired, observed);
    let unchanged = prepare_project_replacement_importing(
        desired,
        observed,
        &paths,
        &mut prepared,
        (read, true),
        imports,
    )?;
    paths.retain(|path| !unchanged.contains(path));
    let plan = reconciliation_push_plan_for_paths_with_prepared_settings(
        observed, desired, &paths, &prepared, false, true,
    )?;
    let plan = super::push_flow::plan_from_whole_stores(
        (read, true, plan),
        (desired, observed),
        &paths,
        &mut prepared,
    )?;
    let replaces = imports.is_some_and(|imports| !imports.lock().unwrap().is_empty());
    if replaces || !plan.initial_native_services.is_empty() {
        return Ok(None);
    }
    let mut document = prepared.remove(&store).context("no change")?.current;
    let mut created = Arc::clone(&plan.recreated_instances);
    let mut roots = Vec::new();
    if let Some(held) = held {
        let held_ids = (held.instances.iter().map(|row| &row.settings_id)).collect::<HashSet<_>>();
        let is_new = |row: &SettingsBytecodeInstance| !held_ids.contains(&row.settings_id);
        let rows = &document.instances;
        let is_root = |row: &&SettingsBytecodeInstance| {
            is_new(row) && row.parent_index.is_some_and(|above| !is_new(&rows[above]))
        };
        roots.extend(
            rows.iter()
                .filter(is_root)
                .map(|row| row.settings_id.clone()),
        );
        let chosen = |row: &SettingsBytecodeInstance| {
            roots.contains(&row.settings_id) || row.class_name == "Script"
        };
        let bytes = std::fs::read(root.join(&store))?;
        let read = document_of_targets(&bytes, chosen, false, || Some(held.clone()))?;
        if let Some((mut read, new)) = read {
            // The names and references of a plan's document, not the store's.
            crate::settings::equivalence::stabilize_settings_reference_ids(&mut read);
            crate::settings::equivalence::canonicalize_settings_property_names(&mut read)?;
            document = read;
            created = Arc::new([("Workspace".to_string(), new)].into());
        }
    }
    let left = unread_ids(&document)
        .map(String::from)
        .collect::<HashSet<_>>();
    let mut args = crate::cli::PushEditorChangesArgs::new(
        crate::cli::ProjectSourceArgs {
            project_root: root.to_path_buf(),
            src_root: PathBuf::from("src"),
        },
        crate::cli::BridgeConnectionArgs::local(0.1),
    );
    args.changed_paths.clone_from(&plan.changed_paths);
    args.target_settings_ids
        .clone_from(&plan.target_settings_ids);
    args.exact_target_ids = true;
    args.targets_extend_paths = true;
    if held.is_some() {
        args.target_settings_ids = roots;
        (args.exact_target_ids, args.targets_extend_paths) = (false, false);
        args.told = Some(std::sync::mpsc::channel().0);
    }
    args.override_packages = true;
    args.disable_service_reader = true;
    let mut changes = collect_prepared_editor_changes(
        &args,
        PreparedEditorDocuments {
            documents: [("Workspace".to_string(), Arc::new(document))].into(),
            created,
            ..Default::default()
        },
    )?;
    super::push_plan::amend_reconciled_changes(&mut changes, plan)?;
    let bridge = fixture();
    let stream = connect(&bridge, 0, edit_info("new-rows", 21));
    let stores_root = root.join("src");
    let import = std::thread::scope(|scope| {
        scope.spawn(move || answer(stream, stands));
        let bridge = bridge;
        let selection = select_editor_binary_import(&args, &changes, None, &bridge)?;
        let makes = selection.as_ref().map(|selection| selection.makes());
        tell_of_created(&mut changes, &stores_root, |_, segments, ordinals| {
            (makes.as_ref()).is_some_and(|makes| makes(segments, ordinals))
        })?;
        drop(makes);
        let missing = (changes.instance_changes.iter())
            .filter(|change| change.mode == "upsertInstances")
            .flat_map(|change| &change.instances)
            .map(|row| (row.path_segments.clone(), row.path_ordinals.clone()))
            .collect();
        let mut import = build_native_import(&args, &changes, &bridge, selection)?;
        let roots = (root, stores_root.as_path());
        keep_beside_import(&mut changes, import.as_mut(), roots, &missing)?;
        anyhow::Ok(import)
    })?;
    let mut sent = vec![(
        "requests",
        request_text(&changes).map_err(anyhow::Error::msg)?,
    )];
    if let Some(import) = &import {
        let sorted = |names: &HashMap<String, HashSet<String>>, is_told: &dyn Fn(&str) -> bool| {
            let names = names.iter().filter(|(key, _)| is_told(key));
            let names = names.map(|(key, names)| (key, names.iter().collect()));
            let names = names.collect::<BTreeMap<_, std::collections::BTreeSet<_>>>();
            format!("{names:?}")
        };
        // What the file holds of others is told too, and nobody asks for it.
        let brings = |key: &str| {
            let (segments, ordinals) = key.split_once('\u{1}').unwrap();
            let segments = segments.split('\0').map(String::from).collect::<Vec<_>>();
            let ordinals = ordinals
                .split_terminator('\0')
                .map(|at| at.parse().unwrap());
            import.imports_path("Workspace", &segments, &ordinals.collect::<Vec<_>>())
        };
        let after = [
            sorted(&import.post_apply_properties_by_class, &|_| true),
            sorted(&import.post_apply_properties_by_path, &brings),
        ];
        sent.push(("groups", serde_json::to_string(&import.groups)?));
        sent.push(("set after the import", after.join("\n")));
        sent.push(("payload", base64::encode(&import.bytes)));
    }
    let told = (changes.instance_changes.iter()).flat_map(|change| &change.instances);
    let told = told.filter(|row| left.contains(&row.settings_id)).count();
    Ok(Some(Push {
        sent,
        left: left.len(),
        one_by_one: told,
    }))
}

#[test]
fn new_instances_left_in_the_store_file_are_pushed_as_the_whole_document_pushes_them() {
    let (from_file, one_by_one) = ([0, 0].map(AtomicUsize::new), AtomicUsize::new(0));
    let seeds = run_seeds(200, |seed, log| {
        use crate::settings::bytecode::blocks::sim::in_blocks;
        let mut rng = SimRng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let studio = held(&mut rng);
        let (files, scripts) = grown(&mut rng, &studio);
        let block_rows = [1, 3, 8, 4096][seed as usize % 4];
        let root = crate::tests::support::temp_dir(&format!("new-rows-{seed}"));
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = std::fs::remove_dir_all(&root);
        });
        let mut run = || -> Result<()> {
            let store =
                |document| anyhow::Ok(SnapshotEntry::file(in_blocks(document, block_rows)?));
            let observed = BTreeMap::from([(PathBuf::from(STORE), store(&studio)?)]);
            let mut desired = BTreeMap::from([(PathBuf::from(STORE), store(&files)?)]);
            desired.extend((scripts.iter()).map(|path| {
                let text = format!("print({:?})\n", path.file_name());
                (path.clone(), SnapshotEntry::file(text.into_bytes()))
            }));
            for (path, entry) in &desired {
                if let SnapshotEntry::File(bytes) = entry {
                    std::fs::create_dir_all(root.join(path).parent().unwrap())?;
                    std::fs::write(root.join(path), &bytes[..])?;
                }
            }
            let copies = (
                &ProjectSnapshot { entries: desired },
                &ProjectSnapshot { entries: observed },
            );
            let stands = |name: &str| {
                let sum = name.bytes().map(u64::from).sum::<u64>();
                seed % 3 == 0 && (sum + seed / 3).is_multiple_of(5)
            };
            let imports = ImportedStores::default();
            let whole = push(&root, copies, (StoresRead::Whole, None), None, stands)?;
            let read = (StoresRead::Changed, Some(&imports));
            let left = push(&root, copies, read, None, stands)?;
            let (Some(whole), Some(left)) = (whole, left) else {
                return Ok(());
            };
            anyhow::ensure!(whole.left == 0, "the whole document lacks values");
            let mut ways = vec![left];
            let moves = |row: &SettingsBytecodeInstance| row.name == "Under";
            if files.instances.iter().position(moves) == Some(3) {
                let named = push(
                    &root,
                    copies,
                    (StoresRead::Whole, None),
                    Some(&studio),
                    stands,
                )?;
                ways.extend(named);
            }
            for (way, left) in ways.iter().enumerate() {
                anyhow::ensure!(whole.sent.len() == left.sent.len(), "one of them imports");
                for ((part, whole), (_, left)) in whole.sent.iter().zip(&left.sent) {
                    log.push(format!("{way} {part}\n  whole {whole}\n  left  {left}"));
                    anyhow::ensure!(whole == left, "the {part} differ");
                }
                from_file[way].fetch_add(usize::from(left.left > 0), Ordering::Relaxed);
                one_by_one.fetch_add(usize::from(left.one_by_one > 0), Ordering::Relaxed);
            }
            Ok(())
        };
        run().map_err(|error| format!("{error:#}"))
    });
    let counts =
        [&from_file[0], &from_file[1], &one_by_one].map(|count| count.load(Ordering::Relaxed));
    if seeds >= 200 {
        assert!(
            counts[0] > 150 && counts[1] > 100 && counts[2] > 15,
            "{counts:?}"
        );
    }
}
