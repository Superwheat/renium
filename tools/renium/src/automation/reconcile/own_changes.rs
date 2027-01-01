//! What a push says of the changes Studio has of its own: each once, and all
//! of them where the push itself has nothing to send.

use super::unlike_rows::{Placed, held_structure, instances_apart};
use super::*;
use crate::rbx::encode::COLLISION_HULL_PROPERTY;
use crate::settings::bytecode::blocks::{decode_rows_with_structure, reads_in_blocks};
use crate::settings::equivalence::{
    is_as_new, is_value_of_new_service, reconciliation_property_is_metadata,
    reconciliation_property_is_unknown_when_absent,
};
use crate::snapshot::export::is_store_path;
use crate::system::files::sha256_hex;

/// Stands in place of `unchanged` in the answer of a push that had nothing to
/// send to a Studio that differs from the files.
pub(crate) const NOTHING_SENT: &str = "nothingSent";

/// What tells the changes that `merged` holds and the `files` lack, at each
/// path of `own` that has some. `compared` are the files with what the push
/// before `left` alone and with what their silence says.
pub(super) fn own_changes(
    [files, compared]: [&ProjectSnapshot; 2],
    merged: &ProjectSnapshot,
    (own, left): (&HashSet<PathBuf>, &LeftAlone),
) -> Result<PathMap<String>> {
    let mut changes = PathMap::new();
    for path in own {
        let files = [compared, files][usize::from(left.new.contains(path))];
        let sides = [files, merged].map(|side| side.entries.get(path));
        let has_file = |file: &PathBuf| files.entries.contains_key(file);
        changes.extend(told_by(path, sides, has_file)?.map(|digest| (path.clone(), digest)));
    }
    Ok(changes)
}

/// The same of what `studio` holds at the paths of `new`, where `files` have
/// what the files hold.
pub(super) fn own_changes_beside(
    files: &HeldEntries,
    studio: &ProjectSnapshot,
    new: &HashSet<PathBuf>,
) -> Result<PathMap<String>> {
    let has_file = |file: &PathBuf| match files.get(file) {
        Some(held) => held.is_some(),
        None => studio.entries.contains_key(file),
    };
    let mut changes = PathMap::new();
    for (path, held) in files.iter().filter(|(path, _)| new.contains(*path)) {
        let sides = [held.as_ref(), studio.entries.get(path)];
        changes.extend(told_by(path, sides, has_file)?.map(|digest| (path.clone(), digest)));
    }
    Ok(changes)
}

/// Names Studio's own changes under `paths`, `now`, that no push named with
/// these changes yet, or `all` of them.
pub(super) fn untold_changes(
    context: &BoundContext,
    bridge: &BridgeServer,
    (paths, all): (&[PathBuf], bool),
    now: &PathMap<String>,
) -> Result<Option<String>> {
    let told = tell_instead(&synced_files(context, bridge)?.path, paths, now)?;
    let new = (now.iter())
        .filter(|(path, digest)| all || told.get(*path) != Some(*digest))
        .map(|(path, _)| path.clone())
        .collect();
    message(context, bridge, new)
}

/// The answer of a push of `services` that has nothing to send to a Studio
/// that still holds what the push before `left` alone.
pub(super) fn unchanged_answer(
    context: &BoundContext,
    bridge: &BridgeServer,
    services: &[String],
    left: &LeftAlone,
) -> Result<Map<String, Value>> {
    let of_them = |path: &&PathBuf| {
        services_for_snapshot_paths(context, &HashSet::from([(*path).clone()]))
            .iter()
            .any(|service| services.contains(service))
    };
    let told = left.told.keys().filter(of_them).cloned().collect();
    let answer = ["ok", "unchanged"].map(|key| (key.into(), json!(true)));
    let mut answer = Map::from_iter(answer);
    if let Some(note) = message(context, bridge, told)? {
        answer.insert("note".into(), json!(note));
        answer.insert(NOTHING_SENT.into(), json!(true));
    }
    Ok(answer)
}

/// Names the changes at `paths`. Studio changes some values itself where it
/// opens a place, never a script: those of a place as Renium made it, where
/// nobody did anything since, are named as such.
fn message(
    context: &BoundContext,
    bridge: &BridgeServer,
    paths: Vec<PathBuf>,
) -> Result<Option<String>> {
    if paths.is_empty() {
        return Ok(None);
    }
    let values = paths.iter().all(|path| is_store_path(path));
    let whose = match values && is_as_built(context, bridge)? {
        true => "Studio itself changed values when it opened the place",
        false => "Studio has changes of its own, or values that the files no longer give",
    };
    let files = super::conflict::named_paths(&paths);
    let services = services_for_snapshot_paths(context, &paths.into_iter().collect()).join(",");
    Ok(Some(format!(
        "{whose}, which this push left alone ({files}); `rbx cmp studio` shows them, `rbx pl -s {services}` brings them into the files, `rbx ps -s {services} --replace-studio` gives Studio what the files hold."
    )))
}

/// Forgets what pushes told under the `paths` that a pull took.
pub(crate) fn forget_told_changes(synced: &Path, paths: &[PathBuf]) -> Result<()> {
    tell_instead(synced, paths, &PathMap::new()).map(drop)
}

/// Has `now` be the changes told under `paths`, and gives all told before.
fn tell_instead(
    synced: &Path,
    paths: &[PathBuf],
    now: &PathMap<String>,
) -> Result<PathMap<String>> {
    let path = synced.with_extension("told");
    let told = fs::read(&path).ok();
    let told = told
        .and_then(|told| rmp_serde::from_slice::<PathMap<String>>(&told).ok())
        .unwrap_or_default();
    let paths = ScopeSet::new(paths);
    let mut all = told.clone();
    all.retain(|path, _| !paths.contains(path));
    all.extend(now.clone());
    if all != told {
        atomic_write_file(&path, &rmp_serde::to_vec(&all)?)?;
    }
    Ok(told)
}

/// What tells the changes at a path that `merged` holds and the `files` lack.
/// What Studio adds to every place is none, nor is a script that has a file.
fn told_by(
    path: &Path,
    [files, merged]: [Option<&SnapshotEntry>; 2],
    has_file: impl Fn(&PathBuf) -> bool,
) -> Result<Option<String>> {
    let Some(entry) = merged else {
        return Ok(files.map(|_| String::new()));
    };
    if !is_store_path(path) {
        let SnapshotEntry::File(text) = entry else {
            return Ok(Some(String::new()));
        };
        return Ok(Some(text.sha256().to_owned()));
    }
    let [before, after] = instances_apart(files, entry)?;
    let mut before = (before.into_iter())
        .map(|(instance, parent)| (instance.settings_id.clone(), (instance, parent)))
        .collect::<HashMap<_, _>>();
    let is_new = |(instance, _): &Placed| !before.contains_key(&instance.settings_id);
    let structure = |store| {
        held_structure(store).map_or_else(|| settings_document(Some(store)).map(Arc::new), Ok)
    };
    let (document, of_files) = (structure(entry)?, files.map(structure).transpose()?);
    let told = match after.iter().any(is_new) {
        true => told_by_files(&document, path, has_file)?,
        false => HashSet::new(),
    };
    let camera = match after
        .iter()
        .any(|new| new.0.class_name == "Camera" && is_new(new))
    {
        true => camera_of_view(entry, &document)?,
        false => None,
    };
    let database = rbx_reflection_database::get().ok();
    let mut changes = Vec::new();
    for (instance, parent) in after {
        let (old, place) = before.remove(&instance.settings_id).unzip();
        let id = &instance.settings_id;
        if old.is_none()
            && (camera == Some(id.as_str()) || told.contains(id) && is_as_new(&instance))
        {
            continue;
        }
        let moved_to = (place.flatten().zip(parent))
            .filter(|([was, _], [now, _])| was != now)
            .map(|(_, [_, name])| name);
        let stands = moved_to.is_none()
            && (old.as_ref()).is_some_and(|old| {
                (&old.name, &old.class_name) == (&instance.name, &instance.class_name)
            });
        if stands && (old.as_ref()).is_some_and(|old| instance_values_equal(None, old, &instance)) {
            continue;
        }
        let fields = |instance: &SettingsBytecodeInstance, store: &SettingsBytecode| {
            let values = [&instance.properties, &instance.attributes];
            // The engine makes a hull anew at the fidelity, which Studio gives,
            // and every place has a camera that is the view of Studio.
            let own = |(name, value): &(&String, &Value)| {
                !reconciliation_property_is_metadata(name, value)
                    && !reconciliation_property_is_derived(name)
                    && !matches!(name.as_str(), COLLISION_HULL_PROPERTY | "CurrentCamera")
            };
            values.map(|values| {
                let values = values.iter().filter(own);
                (values.map(|(name, value)| (name.clone(), with_target(value.clone(), store))))
                    .collect::<BTreeMap<_, _>>()
            })
        };
        let now = fields(&instance, &document);
        let then = (old.as_ref().zip(of_files.as_ref()))
            .map_or_else(Default::default, |(old, store)| fields(old, store));
        let (name, class) = (&instance.name, &instance.class_name);
        let differs = |side: usize| {
            // Of some values a copy without them says nothing.
            let says = |name: &str| {
                side == 1 || !reconciliation_property_is_unknown_when_absent(database, class, name)
            };
            let given = |name: &str, value: &Value| {
                side == 0 && is_value_of_new_service(class, name, value)
            };
            let gone =
                (then[side].keys()).filter(|name| !now[side].contains_key(*name) && says(name));
            let gone = gone.map(|name| (name.clone(), Value::Null));
            let set = now[side]
                .iter()
                .filter(|(name, value)| match then[side].get(*name) {
                    Some(was) if side == 0 && value["_type"] != "Ref" => {
                        !reconciliation_property_values_equal(class, name, Some(was), Some(value))
                    }
                    Some(was) => was != *value,
                    None => says(name) && !given(name, value),
                });
            let set = set.map(|(name, value)| (name.clone(), without_ids(value.clone())));
            set.chain(gone).collect::<BTreeMap<_, _>>()
        };
        let [properties, attributes] = [0, 1].map(differs);
        if !(stands && properties.is_empty() && attributes.is_empty()) {
            changes.push(json!([name, class, properties, attributes, moved_to]).to_string());
        }
    }
    let gone = before.into_values();
    changes.extend(gone.map(|(gone, _)| json!([gone.name, gone.class_name]).to_string()));
    changes.sort_unstable();
    Ok((!changes.is_empty()).then(|| sha256_hex(changes.join("\n").as_bytes())))
}

/// The id of the camera of Studio's view in `store`, whose instances
/// `document` has.
fn camera_of_view<'a>(
    store: &SnapshotEntry,
    document: &'a SettingsBytecode,
) -> Result<Option<&'a str>> {
    let service = match store {
        SnapshotEntry::File(store) if reads_in_blocks(store) => {
            decode_rows_with_structure(store, &document.instances, &[0])?.pop()
        }
        _ => document.instances.first().cloned(),
    };
    Ok(service
        .and_then(|service| target(service.properties.get("CurrentCamera")?, document))
        .map(|camera| camera.settings_id.as_str()))
}

/// The instance of `store` that a reference in it leads to.
fn target<'a>(
    reference: &Value,
    store: &'a SettingsBytecode,
) -> Option<&'a SettingsBytecodeInstance> {
    let row = reference["instanceIndex"].as_u64()?.checked_sub(1)?;
    store.instances.get(row as usize)
}

/// A value of `store`, where it is a reference with the id and the name of the
/// instance that it leads to, or else its path.
fn with_target(mut value: Value, store: &SettingsBytecode) -> Value {
    if value["_type"] == "Ref" {
        let target = target(&value, store);
        let reference = value.as_object_mut().expect("A reference is an object");
        reference.retain(|key, _| key == "pathSegments" && target.is_none());
        if let Some(target) = target {
            reference.insert(TARGET_ID.into(), json!(target.settings_id));
            reference.insert("name".into(), json!(target.name));
        }
    }
    value
}

const TARGET_ID: &str = "targetId";

/// The ids of instances that Studio made are other ones in each session.
fn without_ids(mut value: Value) -> Value {
    if let Some(value) = value.as_object_mut() {
        value.remove(TARGET_ID);
    }
    value
}

/// The ids of the instances of a store that stand there without one of the
/// files' store: the scripts that have files, the folders they stand in and
/// what Studio makes itself.
fn told_by_files(
    document: &SettingsBytecode,
    path: &Path,
    has_file: impl Fn(&PathBuf) -> bool,
) -> Result<HashSet<String>> {
    let files = source_paths_by_settings_index(document, path)?;
    let scripts = (files.iter().enumerate())
        .filter(|(_, file)| file.as_ref().is_some_and(&has_file))
        .map(|(row, _)| row);
    let mut told = HashSet::new();
    for script in scripts {
        let mut row = Some(script);
        while let Some(at) = row.filter(|row| told.insert(*row)) {
            let above = document.instances[at].parent_index;
            row = above.filter(|above| document.instances[*above].class_name == "Folder");
        }
    }
    // A project beside a script of its name has a row, which only says where it is.
    let is_project = |row: &usize| {
        let instance = &document.instances[*row];
        let is_beside = |other: &SettingsBytecodeInstance| {
            (other.parent_index, &other.name) == (instance.parent_index, &instance.name)
        };
        let beside = (told.iter()).filter(|other| is_beside(&document.instances[**other]));
        let mut beside = beside.filter_map(|other| files[*other].as_ref());
        instance.class_name == "Folder"
            && beside.any(|file| {
                let folder = file.with_file_name(&instance.name);
                let project = ["json", "jsonc"].map(|kind| format!("default.project.{kind}"));
                project.iter().any(|name| has_file(&folder.join(name)))
            })
    };
    let projects = (0..document.instances.len()).filter(|row| !told.contains(row));
    let projects = projects.filter(is_project).collect::<Vec<_>>();
    told.extend(projects);
    Ok((document.instances.iter().enumerate())
        .filter(|(row, _)| told.contains(row) || is_native_container(document, *row))
        .map(|(_, instance)| instance.settings_id.clone())
        .collect())
}

/// Whether the open place is a file Renium made that nobody saved since, and
/// nothing changed in it since it was opened.
fn is_as_built(context: &BoundContext, bridge: &BridgeServer) -> Result<bool> {
    let changed_in_engine = || {
        let runtime = context.runtime_id.as_deref().unwrap_or_default();
        let engine = crate::studio::headless::of_edit(bridge, runtime);
        engine.and_then(|engine| engine.changed_at()) > Some(0)
    };
    Ok(super::open_place::is_as_made(context, bridge)?
        && read_studio_change_state(context, bridge)?["edited"] == false
        && !changed_in_engine())
}

#[test]
fn a_store_has_changes_of_studio_where_its_values_really_differ() {
    let store = |class: &str, properties: Value| {
        let root = SettingsBytecodeInstance::new(
            "root".into(),
            "Workspace".into(),
            "Workspace".into(),
            None,
        );
        let mut held =
            SettingsBytecodeInstance::new("held".into(), "Held".into(), class.into(), Some(0));
        held.properties = properties.as_object().unwrap().clone();
        let instances = vec![root, held];
        let document = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances,
        };
        SnapshotEntry::file(encode_settings_bytecode(&document).unwrap())
    };
    let icon = json!({ "_type": "Content", "value": "" });
    let hull = |fidelity: u8| {
        let hull = [&b"CSGPHS\x08\0\0\0"[..], &[fidelity, 0]].concat();
        json!({ "_type": "SharedString", "base64": base64::encode(hull) })
    };
    let size = json!({ "_type": "Vector3", "x": 1.0, "y": 2.0, "z": 3.0 });
    let link = |id: &str| json!({ "_type": "Ref", "settingsId": id, "pathSegments": ["Workspace", "Gone"] });
    let to = |id: &str| json!({ "_type": "Ref", "settingsId": id });
    for (class, files, studio, differs) in [
        (
            "Folder",
            json!({}),
            json!({ "ExplorerIconContent": icon }),
            false,
        ),
        (
            "Part",
            json!({ "Transparency": 0.7 }),
            json!({ "Transparency": 0.7f32 }),
            false,
        ),
        (
            "Part",
            json!({ "Transparency": 0.7 }),
            json!({ "Transparency": 0.5 }),
            true,
        ),
        ("Part", json!({ "Transparency": 0.7 }), json!({}), true),
        (
            "MeshPart",
            json!({ "PhysicalConfigData": hull(2) }),
            json!({ "PhysicalConfigData": hull(1), "MeshSize": size }),
            false,
        ),
        (
            "ObjectValue",
            json!({}),
            json!({ "Value": link("a") }),
            true,
        ),
        (
            "ObjectValue",
            json!({ "Value": to("held") }),
            json!({ "Value": to("held") }),
            false,
        ),
        (
            "ObjectValue",
            json!({ "Value": to("held") }),
            json!({ "Value": to("root") }),
            true,
        ),
        // The hull is Studio's, and beside it nothing differs.
        (
            "MeshPart",
            json!({ "Transparency": 0.7 }),
            json!({ "Transparency": 0.7f32, "PhysicalConfigData": hull(1) }),
            false,
        ),
        (
            "Lighting",
            json!({ "ClockTime": 14.5 }),
            json!({ "ClockTime": 14.5, "TimeOfDay": "14:30:00" }),
            false,
        ),
        (
            "Lighting",
            json!({ "ClockTime": 14.5 }),
            json!({ "ClockTime": 10, "TimeOfDay": "10:00:00" }),
            true,
        ),
    ] {
        let sides = [files.clone(), studio.clone()].map(|side| store(class, side));
        let path = Path::new("instances/Workspace.renium");
        let told = told_by(path, [Some(&sides[0]), Some(&sides[1])], |_| false).unwrap();
        assert_eq!(told.is_some(), differs, "{class}: {files} and {studio}");
    }
    let under = |parent: usize| {
        let row = |id: &str, parent| {
            SettingsBytecodeInstance::new(id.into(), id.into(), "Folder".into(), parent)
        };
        let instances = vec![
            row("Workspace", None),
            row("A", Some(0)),
            row("B", Some(0)),
            row("Held", Some(parent)),
        ];
        let document = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances,
        };
        SnapshotEntry::file(encode_settings_bytecode(&document).unwrap())
    };
    let sides = [1, 2].map(under);
    for (studio, differs) in [(0, false), (1, true)] {
        let path = Path::new("instances/Workspace.renium");
        let told = told_by(path, [Some(&sides[0]), Some(&sides[studio])], |_| false).unwrap();
        assert_eq!(told.is_some(), differs);
    }
    let script = store("ModuleScript", json!({}));
    for has_file in [true, false] {
        let path = Path::new("src/Workspace/__roblox_sync_settings.renium");
        let told = told_by(path, [None, Some(&script)], |file| {
            has_file && file == Path::new("src/Workspace/Held.luau")
        });
        assert_eq!(told.unwrap().is_none(), has_file);
    }
    // A place that was just opened, beside files that lack its stores or have
    // them without what Studio makes itself.
    let place = |service: &str, properties: Value, below: &[(&str, Value)]| {
        let mut root =
            SettingsBytecodeInstance::new("1".into(), service.into(), service.into(), None);
        root.properties = properties.as_object().unwrap().clone();
        let below = below.iter().map(|(class, properties)| {
            let name = class.to_string();
            let mut row = SettingsBytecodeInstance::new(name.clone(), name.clone(), name, Some(0));
            row.properties = properties.as_object().unwrap().clone();
            row
        });
        let instances = std::iter::once(root).chain(below).collect();
        let document = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances,
        };
        SnapshotEntry::file(encode_settings_bytecode(&document).unwrap())
    };
    let item = |name: &str| json!({ "_type": "EnumItem", "name": name });
    let current = json!({ "_type": "Ref", "instanceIndex": 2 });
    let camera = json!({ "OrthographicSize": 35.0, "FieldOfView": 40.0 });
    let speed = json!({ "_type": "Vector3", "x": 0.0, "y": 0.0, "z": 0.0 });
    let terrain = json!({ "AssemblyLinearVelocity": speed });
    for (service, values, below, other) in [
        (
            "Lighting",
            json!({ "Brightness": 1, "PrioritizeLightingQuality": true, "ClockTime": 14 }),
            vec![],
            json!({ "Brightness": 3 }),
        ),
        (
            "VRService",
            json!({ "GuiInputUserCFrame": item("Head"), "LaserPointer": item("Pointer") }),
            vec![],
            json!({ "AvatarGestures": true }),
        ),
        (
            "TextChatService",
            json!({ "ChatVersion": item("TextChatService") }),
            vec![("ChatWindowConfiguration", json!({}))],
            json!({ "CreateDefaultCommands": false }),
        ),
        (
            "StarterPlayer",
            json!({ "CharacterWalkSpeed": 16 }),
            vec![
                ("StarterPlayerScripts", json!({})),
                ("ModuleScript", json!({ "ScriptGuid": "{5be4}" })),
            ],
            json!({ "CharacterWalkSpeed": 20 }),
        ),
        (
            "Workspace",
            json!({ "Gravity": 196.2, "CurrentCamera": current }),
            vec![("Camera", camera), ("Terrain", terrain)],
            json!({ "Gravity": 100 }),
        ),
    ] {
        let path = PathBuf::from(format!("src/{service}/__roblox_sync_settings.renium"));
        let told = |files, studio: &SnapshotEntry| {
            let file = Path::new("src/StarterPlayer/ModuleScript.luau");
            told_by(&path, [files, Some(studio)], |path| path == file).unwrap()
        };
        let alone = place(service, json!({}), &[]);
        let opened = place(service, values, &below);
        let changed = place(service, other, &below);
        let more = place(service, json!({}), &[("Folder", json!({}))]);
        for files in [None, Some(&alone)] {
            assert_eq!(told(files, &opened), None, "{service}");
            assert!(told(files, &changed).is_some(), "{service}");
            assert!(told(files, &more).is_some(), "{service}");
        }
    }
    let [one, other] = ["a", "b"].map(|id| {
        let target = SettingsBytecodeInstance::new(id.into(), "Lamp".into(), "Part".into(), None);
        let store = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![target],
        };
        let path = with_target(link(id), &store);
        let inside = json!({ "_type": "Ref", "instanceIndex": 1 });
        [path, with_target(inside, &store)]
    });
    assert_eq!(one[0], other[0]);
    assert_ne!(one[1], other[1]);
    assert_eq!(one.map(without_ids), other.map(without_ids));
    // A push or a pull of one service leaves what was told of the others.
    let folder = crate::tests::support::temp_dir("told-changes");
    let state = folder.join("pair.pull.rmp");
    let [lighting, workspace] = ["Lighting", "Workspace"].map(PathBuf::from);
    let of = |paths: &[&PathBuf]| {
        let changes = paths.iter().map(|path| ((*path).clone(), "changed".into()));
        changes.collect::<PathMap<String>>()
    };
    let one = std::slice::from_ref(&workspace);
    let every = [lighting.clone(), workspace.clone()];
    tell_instead(&state, &every, &of(&[&lighting])).unwrap();
    tell_instead(&state, one, &of(&[&workspace])).unwrap();
    forget_told_changes(&state, one).unwrap();
    let told = tell_instead(&state, &[], &PathMap::new()).unwrap();
    assert_eq!(told, of(&[&lighting]));
}
