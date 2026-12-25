//! What a store says by leaving a value out. Studio's copies lack some values
//! that Studio holds, so a store without one says nothing of it. But a value
//! the last sync had was taken back by the files, and a Terrain without voxels
//! is an empty one: their defaults stand for them where a push compares.

use std::borrow::Cow;

use super::replacement::settings_path_service_name;
use super::unlike_rows::{instances_apart, store_changed};
use super::*;
use crate::editor::native_roots::{default_value, is_property};
use crate::rbx::decode::is_unexposed_service_property;
use crate::rbx::encode::{COLLISION_HULL_PROPERTY, collision_fidelity_from_hull};
use crate::settings::bytecode::blocks::{decode_rows_with_structure, is_block_store};
use crate::settings::equivalence::{
    capture_may_omit, reconciliation_property_is_unknown_when_absent,
};
use crate::snapshot::export::is_store_path;

const VOXELS: &str = "SmoothGrid";

/// `compared`, the `files` with what Studio holds of its own, with these
/// defaults, and the stores that got one.
pub(super) fn with_defaults_told<'a>(
    (context, bridge): (&BoundContext, &BridgeServer),
    (files, mut compared): (&ProjectSnapshot, Cow<'a, ProjectSnapshot>),
    studio: &ProjectSnapshot,
) -> Result<(Cow<'a, ProjectSnapshot>, Vec<PathBuf>)> {
    let _span = crate::app::profile::span("values the files took back");
    let stores = (compared.entries.iter())
        .filter_map(|(path, store)| {
            let held = studio.entries.get(path)?;
            let given = files.entries.get(path)?;
            (is_store_path(path) && store != held).then_some((path, [given, store], held))
        })
        .collect::<Vec<_>>();
    if stores.is_empty() {
        return Ok((compared, Vec::new()));
    }
    let synced = synced_files(context, bridge)?;
    let told = (stores.into_par_iter())
        .filter_map(|(path, stores, held)| {
            let last = synced.kept(path).map(SnapshotEntry::File);
            let is_workspace = settings_path_service_name(path) == Some("Workspace");
            let told = told(stores, last.as_ref(), held, is_workspace).transpose()?;
            Some(told.map(|told| (path.clone(), told)))
        })
        .collect::<Result<Vec<_>>>()?;
    let paths = told.iter().map(|(path, _)| path.clone()).collect();
    if !told.is_empty() {
        compared.to_mut().entries.extend(told);
    }
    Ok((compared, paths))
}

fn told(
    [files, compared]: [&SnapshotEntry; 2],
    last: Option<&SnapshotEntry>,
    studio: &SnapshotEntry,
    is_workspace: bool,
) -> Result<Option<SnapshotEntry>> {
    let mut defaults = Vec::new();
    if let Some(last) = last.filter(|last| *last != files) {
        let [before, now] = instances_apart(Some(last), files)?;
        let before = (before.iter())
            .map(|(instance, _)| (instance.settings_id.as_str(), instance))
            .collect::<HashMap<_, _>>();
        for (now, _) in &now {
            let was = before.get(now.settings_id.as_str());
            let Some(was) = was.filter(|was| was.class_name == now.class_name) else {
                continue;
            };
            let gone = was
                .properties
                .keys()
                .filter(|name| !now.properties.contains_key(*name));
            defaults.extend(gone.filter_map(|name| {
                let hull = (now.properties.get(COLLISION_HULL_PROPERTY))
                    .filter(|_| name == "CollisionFidelity");
                let value = (hull.and_then(collision_fidelity_from_hull))
                    .or_else(|| default_of(&now.class_name, name))?;
                Some((now.settings_id.clone(), name.clone(), value))
            }));
        }
    }
    if is_workspace
        && !defaults.iter().any(|(_, name, _)| name == VOXELS)
        && let Some(terrain) = terrain_without_voxels(compared)?
        && terrain_without_voxels(studio)?.is_none()
    {
        defaults.push(terrain);
    }
    with_values(compared, defaults)
}

/// Has `store` give the Terrain that says nothing of its voxels none.
pub(super) fn tell_empty_terrain(store: &mut SnapshotEntry) -> Result<()> {
    let terrain = terrain_without_voxels(store)?.into_iter().collect();
    if let Some(told) = with_values(store, terrain)? {
        *store = told;
    }
    Ok(())
}

/// The id of an instance, and the name and value of one of its properties.
type Given = (String, String, Value);

/// What an empty Terrain has for voxels, where the one of `store` says
/// nothing of them.
fn terrain_without_voxels(store: &SnapshotEntry) -> Result<Option<Given>> {
    let SnapshotEntry::File(store) = store else {
        return Ok(None);
    };
    if !is_block_store(store) {
        return Ok(None);
    }
    let structure = SettingsBytecode::held_structure(store)?;
    let rows = &structure.instances;
    let is_terrain =
        |row: &SettingsBytecodeInstance| row.class_name == "Terrain" && row.parent_index == Some(0);
    let Some(row) = rows.iter().position(is_terrain) else {
        return Ok(None);
    };
    let terrain = decode_rows_with_structure(store, rows, &[row])?;
    if terrain[0].properties.contains_key(VOXELS) {
        return Ok(None);
    }
    let id = rows[row].settings_id.clone();
    Ok(Some((id, VOXELS.into(), default_value("Terrain", VOXELS)?)))
}

fn with_values(store: &SnapshotEntry, values: Vec<Given>) -> Result<Option<SnapshotEntry>> {
    let SnapshotEntry::File(store) = store else {
        return Ok(None);
    };
    if values.is_empty() {
        return Ok(None);
    }
    let structure = SettingsBytecode::held_structure(store)?;
    let ids = (values.iter())
        .map(|(id, ..)| id.as_str())
        .collect::<HashSet<_>>();
    let rows = (structure.instances.iter().enumerate())
        .filter(|(_, instance)| ids.contains(instance.settings_id.as_str()))
        .map(|(row, instance)| (instance.settings_id.clone(), row))
        .collect::<HashMap<_, _>>();
    let read = rows.values().copied().collect::<Vec<_>>();
    let store = store_changed(store, &structure, &read, |document| {
        for (id, name, value) in values {
            if let Some(row) = rows.get(&id) {
                let held = &mut document.instances[*row].properties;
                held.insert(name, value);
            }
        }
        Ok(())
    })?;
    Ok(Some(SnapshotEntry::File(store)))
}

/// The default of a value a push can write, where a store without it says
/// nothing of it and nothing but an edit gives it another.
fn default_of(class: &str, name: &str) -> Option<Value> {
    let database = rbx_reflection_database::get().ok()?;
    let is_edited = is_property(class, name) && name != "MeshSize"
        || matches!(name, "CollisionFidelity" | "ClockTime")
        || is_unexposed_service_property(database, class, name)
            && !matches!(name, "Capabilities" | "HistoryId" | "UniqueId");
    (is_edited
        && !capture_may_omit(class, name)
        && reconciliation_property_is_unknown_when_absent(Some(database), class, name))
    .then(|| default_value(class, name).ok())
    .flatten()
}

#[test]
fn a_value_the_files_took_back_goes_to_its_default() -> Result<()> {
    let store = |class: &str, properties: Value| {
        let row = |id: &str, class: &str, parent| {
            SettingsBytecodeInstance::new(id.into(), class.into(), class.into(), parent)
        };
        let mut held = row("held", class, Some(0));
        held.properties = properties.as_object().unwrap().clone();
        let instances = vec![row("root", "Workspace", None), held];
        let version = SETTINGS_BINARY_VERSION;
        encode_settings_bytecode(&SettingsBytecode { version, instances }).map(SnapshotEntry::File)
    };
    let voxels = json!({ "_type": "BinaryString", "base64": "AQU=AA==" });
    let hull = json!({ "_type": "EnumItem", "enumType": "Enum.CollisionFidelity", "name": "Hull" });
    for (class, name, value, never_synced) in [
        ("Terrain", VOXELS, &voxels, true),
        ("MeshPart", "CollisionFidelity", &hull, false),
        // A push resets it, as any value whose default a store leaves out.
        ("Model", "Scale", &json!(2.0), false),
        // Studio measures it when it loads the mesh.
        ("MeshPart", "MeshSize", &json!([1.0, 2.0, 3.0]), false),
    ] {
        let mut given = Map::new();
        given.insert(name.into(), value.clone());
        let (with, without) = (store(class, given.into())?, store(class, json!({}))?);
        let value_of = |store: Option<SnapshotEntry>| -> Result<Option<Value>> {
            let store = store
                .map(|store| settings_document(Some(&store)))
                .transpose()?;
            Ok(store.and_then(|store| store.instances[1].properties.get(name).cloned()))
        };
        let default = default_of(class, name);
        let has_none = matches!(name, "MeshSize" | "Scale");
        assert_eq!(default.is_none(), has_none, "{class}.{name}");
        let taken_back = told([&without; 2], Some(&with), &with, true)?;
        assert_eq!(value_of(taken_back)?, default, "{class}.{name}");
        assert!(told([&with; 2], Some(&without), &without, true)?.is_none());
        let studios_own = told([&with, &without], Some(&with), &without, true)?;
        assert!(studios_own.is_none(), "{class}.{name}");
        let unsaid = told([&without; 2], Some(&without), &with, true)?;
        assert_eq!(
            value_of(unsaid)?,
            default.filter(|_| never_synced),
            "{class}.{name}"
        );
    }
    Ok(())
}
