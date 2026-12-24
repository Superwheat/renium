//! What a push says of the changes Studio has of its own: each once.

use super::unlike_rows::instances_apart;
use super::*;
use crate::settings::equivalence::{
    reconciliation_property_is_metadata, reconciliation_property_value_is_default,
};
use crate::snapshot::export::is_store_path;
use crate::system::files::sha256_hex;

/// What tells the changes that `merged` holds and the files of `project`
/// lack, at each path of `own` that has some.
pub(super) fn own_changes(
    project: &ProjectSnapshot,
    merged: &ProjectSnapshot,
    own: &HashSet<PathBuf>,
) -> Result<BTreeMap<PathBuf, String>> {
    let mut changes = BTreeMap::new();
    for path in own {
        let sides = [project, merged].map(|side| side.entries.get(path));
        changes.extend(told_by(path, sides)?.map(|digest| (path.clone(), digest)));
    }
    Ok(changes)
}

/// Names the services of Studio's own changes, `now`, that no push named with
/// these changes yet. Studio changes some values itself where it opens a
/// place: those of a place as Renium made it, where nobody did anything
/// since, are never named.
pub(super) fn untold_changes(
    context: &BoundContext,
    bridge: &BridgeServer,
    now: &BTreeMap<PathBuf, String>,
) -> Result<Option<String>> {
    let path = told_path(&synced_files(context, bridge)?.path);
    let told = fs::read(&path).ok();
    let told = told
        .and_then(|told| rmp_serde::from_slice::<BTreeMap<PathBuf, String>>(&told).ok())
        .unwrap_or_default();
    if *now == told {
        return Ok(None);
    }
    atomic_write_file(&path, &rmp_serde::to_vec(now)?)?;
    let new = (now.iter())
        .filter(|(path, digest)| told.get(*path) != Some(*digest))
        .map(|(path, _)| path.clone())
        .collect::<HashSet<_>>();
    if new.is_empty() || is_as_built(context, bridge)? {
        return Ok(None);
    }
    let services = services_for_snapshot_paths(context, &new).join(",");
    Ok(Some(format!(
        "Studio has changes of its own, which this push left alone; `rbx pl -s {services}` brings them into the files."
    )))
}

/// Forgets what pushes told where a pull took it.
pub(crate) fn forget_told_changes(synced: &Path) -> Result<()> {
    remove_path(&told_path(synced))
}

fn told_path(synced: &Path) -> PathBuf {
    synced.with_extension("told")
}

/// What tells the changes at a path that `merged` holds and the `files` lack.
/// `None` for a service the files lack that holds only what a new place does.
fn told_by(path: &Path, [files, merged]: [Option<&SnapshotEntry>; 2]) -> Result<Option<String>> {
    let Some(entry) = merged else {
        return Ok(Some(String::new()));
    };
    if !is_store_path(path) {
        let SnapshotEntry::File(text) = entry else {
            return Ok(Some(String::new()));
        };
        return Ok(Some(sha256_hex(text)));
    }
    if files.is_none() && is_new_service(&settings_document(merged)?) {
        return Ok(None);
    }
    let [before, after] = instances_apart(files, entry)?;
    let mut before = (before.into_iter())
        .map(|instance| (instance.settings_id.clone(), instance))
        .collect::<HashMap<_, _>>();
    let mut changes = Vec::new();
    for instance in after {
        let old = before.remove(&instance.settings_id);
        if old.as_ref().is_some_and(|old| {
            old.name == instance.name && instance_values_equal(None, old, &instance)
        }) {
            continue;
        }
        let fields = |instance: &SettingsBytecodeInstance| {
            let values = [&instance.properties, &instance.attributes];
            let own = |(name, value): &(&String, &Value)| {
                !reconciliation_property_is_metadata(name, value)
                    && !reconciliation_property_is_derived(name)
            };
            values.map(|values| {
                let values = values.iter().filter(own);
                (values.map(|(name, value)| (name.clone(), without_ids(value.clone()))))
                    .collect::<BTreeMap<_, _>>()
            })
        };
        let now = fields(&instance);
        let then = old.as_ref().map(fields).unwrap_or_default();
        let differs = |side: usize| {
            let gone = then[side]
                .keys()
                .filter(|name| !now[side].contains_key(*name));
            let gone = gone.map(|name| (name.clone(), Value::Null));
            let set = now[side]
                .iter()
                .filter(|(name, value)| then[side].get(*name) != Some(*value));
            let set = set.map(|(name, value)| (name.clone(), value.clone()));
            set.chain(gone).collect::<BTreeMap<_, _>>()
        };
        let (name, class) = (&instance.name, &instance.class_name);
        changes.push(json!([name, class, differs(0), differs(1)]).to_string());
    }
    let gone = before.into_values();
    changes.extend(gone.map(|gone| json!([gone.name, gone.class_name]).to_string()));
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

fn is_new_service(document: &SettingsBytecode) -> bool {
    service_has_only_native_containers(document)
        && document.instances.iter().all(|instance| {
            instance.attributes.is_empty()
                && (instance.properties.iter()).all(|(name, value)| {
                    reconciliation_property_is_metadata(name, value)
                        || reconciliation_property_is_derived(name)
                        || reconciliation_property_value_is_default(
                            &instance.class_name,
                            name,
                            value,
                        )
                })
        })
}

/// Whether the open place is a file Renium made that nobody saved since, and
/// nothing changed in it since it was opened.
fn is_as_built(context: &BoundContext, bridge: &BridgeServer) -> Result<bool> {
    let place = (context.runtime_id.as_deref())
        .and_then(|runtime| local_place_path_for_runtime(bridge, runtime));
    let Some(place) = place else {
        return Ok(false);
    };
    let built = fs::read(built_path(Path::new(&context.root), &place)?).ok();
    let built = built.and_then(|stamp| rmp_serde::from_slice(&stamp).ok());
    Ok(built.is_some()
        && built == local_file_stamp(place.to_str())?
        && read_studio_change_state(context, bridge)?["edited"] == false)
}

/// Notes that `place` is as Renium wrote it.
pub(super) fn note_built(root: &Path, place: &Path) -> Result<()> {
    let stamp = rmp_serde::to_vec(&local_file_stamp(place.to_str())?)?;
    atomic_write_file(&built_path(root, place)?, &stamp)
}

fn built_path(root: &Path, place: &Path) -> Result<PathBuf> {
    Ok(place_state_path(root, place)?.with_extension("built"))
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
        SnapshotEntry::File(encode_settings_bytecode(&document).unwrap())
    };
    let icon = json!({ "_type": "Content", "value": "" });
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
            "ObjectValue",
            json!({}),
            json!({ "Value": link("a") }),
            true,
        ),
    ] {
        let sides = [files.clone(), studio.clone()].map(|side| store(class, side));
        let path = Path::new("instances/Workspace.renium");
        let told = told_by(path, [Some(&sides[0]), Some(&sides[1])]).unwrap();
        assert_eq!(told.is_some(), differs, "{class}: {files} and {studio}");
    }
    let [one, other] = ["a", "b"].map(|id| without_ids(link(id)));
    assert_eq!(one, other);
}
