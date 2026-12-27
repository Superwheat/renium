//! What a push says of the changes Studio has of its own: each once, and all
//! of them where the push itself has nothing to send.

use super::unlike_rows::instances_apart;
use super::*;
use crate::rbx::encode::COLLISION_HULL_PROPERTY;
use crate::settings::equivalence::{
    is_as_new, reconciliation_property_is_metadata, reconciliation_property_is_unknown_when_absent,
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
) -> Result<BTreeMap<PathBuf, String>> {
    let mut changes = BTreeMap::new();
    for path in own {
        let files = [compared, files][usize::from(left.new.contains(path))];
        let sides = [files, merged].map(|side| side.entries.get(path));
        let has_file = |file: &PathBuf| files.entries.contains_key(file);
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
    now: &BTreeMap<PathBuf, String>,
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
    tell_instead(synced, paths, &BTreeMap::new()).map(drop)
}

/// Has `now` be the changes told under `paths`, and gives all told before.
fn tell_instead(
    synced: &Path,
    paths: &[PathBuf],
    now: &BTreeMap<PathBuf, String>,
) -> Result<BTreeMap<PathBuf, String>> {
    let path = synced.with_extension("told");
    let told = fs::read(&path).ok();
    let told = told
        .and_then(|told| rmp_serde::from_slice::<BTreeMap<PathBuf, String>>(&told).ok())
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
/// `None` for a store the files lack that holds only what a new place does
/// and the scripts that have files.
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
    if files.is_none() && is_told_by_files(&settings_document(merged)?, path, has_file)? {
        return Ok(None);
    }
    let [before, after] = instances_apart(files, entry)?;
    let mut before = (before.into_iter())
        .map(|(instance, parent)| (instance.settings_id.clone(), (instance, parent)))
        .collect::<HashMap<_, _>>();
    let database = rbx_reflection_database::get().ok();
    let mut changes = Vec::new();
    for (instance, parent) in after {
        let (old, place) = before.remove(&instance.settings_id).unzip();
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
        let fields = |instance: &SettingsBytecodeInstance| {
            let values = [&instance.properties, &instance.attributes];
            // The engine makes a hull anew at the fidelity, which Studio gives.
            let own = |(name, value): &(&String, &Value)| {
                !reconciliation_property_is_metadata(name, value)
                    && !reconciliation_property_is_derived(name)
                    && *name != COLLISION_HULL_PROPERTY
            };
            values.map(|values| {
                let values = values.iter().filter(own);
                (values.map(|(name, value)| (name.clone(), without_ids(value.clone()))))
                    .collect::<BTreeMap<_, _>>()
            })
        };
        let now = fields(&instance);
        let then = old.as_ref().map(fields).unwrap_or_default();
        let (name, class) = (&instance.name, &instance.class_name);
        let differs = |side: usize| {
            // Of some values a copy without them says nothing.
            let says = |name: &str| {
                side == 1 || !reconciliation_property_is_unknown_when_absent(database, class, name)
            };
            let gone =
                (then[side].keys()).filter(|name| !now[side].contains_key(*name) && says(name));
            let gone = gone.map(|name| (name.clone(), Value::Null));
            let set = now[side]
                .iter()
                .filter(|(name, value)| match then[side].get(*name) {
                    Some(was) => was != *value,
                    None => says(name),
                });
            let set = set.map(|(name, value)| (name.clone(), value.clone()));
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

/// The ids of instances that Studio made are other ones in each session.
fn without_ids(mut value: Value) -> Value {
    if let Some(reference) = value
        .as_object_mut()
        .filter(|value| value.get("_type").is_some_and(|kind| kind == "Ref"))
    {
        reference.retain(|key, _| key == "pathSegments");
    }
    value
}

fn is_told_by_files(
    document: &SettingsBytecode,
    store: &Path,
    has_file: impl Fn(&PathBuf) -> bool,
) -> Result<bool> {
    let files = source_paths_by_settings_index(document, store)?;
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
    Ok(
        (document.instances.iter().enumerate()).all(|(row, instance)| {
            (told.contains(&row) || is_native_container(document, row)) && is_as_new(instance)
        }),
    )
}

/// Whether the open place is a file Renium made that nobody saved since, and
/// nothing changed in it since it was opened.
fn is_as_built(context: &BoundContext, bridge: &BridgeServer) -> Result<bool> {
    Ok(super::open_place::is_as_made(context, bridge)?
        && read_studio_change_state(context, bridge)?["edited"] == false)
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
    let [one, other] = ["a", "b"].map(|id| without_ids(link(id)));
    assert_eq!(one, other);
    // A push or a pull of one service leaves what was told of the others.
    let folder = crate::tests::support::temp_dir("told-changes");
    let state = folder.join("pair.pull.rmp");
    let [lighting, workspace] = ["Lighting", "Workspace"].map(PathBuf::from);
    let of = |paths: &[&PathBuf]| {
        let changes = paths.iter().map(|path| ((*path).clone(), "changed".into()));
        changes.collect::<BTreeMap<PathBuf, String>>()
    };
    let one = std::slice::from_ref(&workspace);
    let every = [lighting.clone(), workspace.clone()];
    tell_instead(&state, &every, &of(&[&lighting])).unwrap();
    tell_instead(&state, one, &of(&[&workspace])).unwrap();
    forget_told_changes(&state, one).unwrap();
    let told = tell_instead(&state, &[], &BTreeMap::new()).unwrap();
    assert_eq!(told, of(&[&lighting]));
}
