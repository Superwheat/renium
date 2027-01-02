//! What a store says by leaving a value out. Studio's copies lack some values
//! that Studio holds, so a store without one says nothing of it. But a value
//! that the last sync had and the files lack was taken back, and one that the
//! files have and the last sync lacked was given: for a push, the default
//! stands where the other side is silent.

use std::borrow::Cow;

use super::unlike_rows::{held_structure, instances_apart, store_changed, under_ids_of};
use super::*;
use crate::editor::native_roots::{default_value, is_property};
use crate::rbx::decode::is_unexposed_service_property;
use crate::rbx::encode::{COLLISION_HULL_PROPERTY, collision_fidelity_from_hull};
use crate::settings::bytecode::blocks::same_structure_frame;
use crate::settings::equivalence::{
    capture_may_omit, hull_is_placeholder, reconciliation_property_is_unknown_when_absent,
};
use crate::snapshot::export::is_store_path;

/// The id that Studio's copy of a store has for an instance, and the name of a
/// property the copy holds the default of since the comparison alone.
pub(super) type Unsaid = BTreeMap<PathBuf, Vec<(String, String)>>;

/// Takes what is `unsaid` out of `studio` again.
pub(super) fn leave_unsaid(studio: &mut ProjectSnapshot, unsaid: &Unsaid) -> Result<()> {
    for (path, values) in unsaid {
        let Some(SnapshotEntry::File(store)) = studio.entries.get_mut(path) else {
            continue;
        };
        let structure = SettingsBytecode::held_structure(store)?;
        let rows = (structure.instances.iter().enumerate())
            .map(|(row, instance)| (instance.settings_id.as_str(), row))
            .collect::<HashMap<_, _>>();
        let values = (values.iter())
            .filter_map(|(id, name)| Some((*rows.get(id.as_str())?, name)))
            .collect::<Vec<_>>();
        let read = values.iter().map(|(row, _)| *row).collect::<BTreeSet<_>>();
        let read = read.into_iter().collect::<Vec<_>>();
        *store = store_changed(store, &structure, &read, |document| {
            for (row, name) in values {
                document.instances[row].properties.remove(name);
            }
            Ok(())
        })?
        .into();
    }
    Ok(())
}

/// `compared`, the `files` with what Studio holds of its own, with these
/// defaults, and the stores that got one. `studio` gets its own, which the
/// last answer tells.
pub(super) fn with_defaults_told<'a>(
    synced: &SyncedFiles,
    (files, mut compared): (&ProjectSnapshot, Cow<'a, ProjectSnapshot>),
    studio: &mut ProjectSnapshot,
) -> Result<(Cow<'a, ProjectSnapshot>, Vec<PathBuf>, Unsaid)> {
    let _span = crate::app::profile::span("values the files took back");
    let stores = (compared.entries.iter())
        .filter(|(path, _)| is_store_path(path))
        .filter_map(|(path, store)| {
            let held = studio.entries.get(path)?;
            let given = files.entries.get(path)?;
            (store != held).then_some((path, [given, store], held))
        })
        .collect::<Vec<_>>();
    if stores.is_empty() {
        return Ok((compared, Vec::new(), Unsaid::new()));
    }
    let told = (stores.into_par_iter())
        .filter_map(|(path, stores, held)| {
            let last = SnapshotEntry::file(synced.kept(path)?);
            let told = told(stores, &last, held).transpose()?;
            Some(told.map(|told| (path.clone(), told)))
        })
        .collect::<Result<Vec<_>>>()?;
    let (mut paths, mut unsaid) = (Vec::new(), Unsaid::new());
    for (path, [of_files, of_studio]) in told {
        if let Some((store, given)) = of_studio {
            studio.entries.insert(path.clone(), store);
            unsaid.insert(path.clone(), given);
        }
        if let Some((store, _)) = of_files {
            compared.to_mut().entries.insert(path.clone(), store);
            paths.push(path);
        }
    }
    Ok((compared, paths, unsaid))
}

/// A store with defaults it did not hold, and those as `Unsaid` has them.
type Told = (SnapshotEntry, Vec<(String, String)>);

/// The compared store and Studio's with the defaults, where they need any.
fn told(
    [files, compared]: [&SnapshotEntry; 2],
    last: &SnapshotEntry,
    studio: &SnapshotEntry,
) -> Result<Option<[Option<Told>; 2]>> {
    if files == last {
        return Ok(None);
    }
    let _structures = [files, last].map(held_structure);
    let last = named_as(files, last)?;
    let [before, now] = instances_apart(Some(&last), files)?;
    let before = (before.iter())
        .map(|(instance, _)| (instance.settings_id.as_str(), instance))
        .collect::<HashMap<_, _>>();
    let (mut gone, mut came) = (Vec::new(), Vec::new());
    for (now, _) in &now {
        let was = before.get(now.settings_id.as_str());
        if let Some(was) = was.filter(|was| was.class_name == now.class_name) {
            gone.extend(left_out(now, was));
            came.extend(left_out(was, now));
        }
    }
    let told = [
        with_values(compared, files, gone)?,
        with_values(studio, files, came)?,
    ];
    Ok(told.iter().any(Option::is_some).then_some(told))
}

/// The store of the `files` with the defaults of what it took back since the
/// `last` sync, where there is any.
pub(super) fn with_own_defaults(
    files: &SnapshotEntry,
    last: &SnapshotEntry,
    studio: &SnapshotEntry,
) -> Result<Option<SnapshotEntry>> {
    let told = told([files, files], last, studio)?;
    Ok(told.and_then(|[of_files, _]| Some(of_files?.0)))
}

/// `copy` with the ids that the files' store has for its instances.
pub(super) fn named_as<'a>(
    files: &SnapshotEntry,
    copy: &'a SnapshotEntry,
) -> Result<Cow<'a, SnapshotEntry>> {
    let (SnapshotEntry::File(files), SnapshotEntry::File(store)) = (files, copy) else {
        return Ok(Cow::Borrowed(copy));
    };
    let shares_ids = || -> Result<bool> {
        let [ours, its] = [files, store].map(|store| SettingsBytecode::held_structure(store));
        let (ours, its) = (ours?, its?);
        let [ours, its] = [&ours, &its].map(|document| {
            let rows = document.instances.iter();
            rows.map(|row| row.settings_id.as_str())
                .collect::<AHashSet<_>>()
        });
        Ok(ours.is_subset(&its) || its.is_subset(&ours))
    };
    if same_structure_frame(files, store) || shares_ids()? {
        return Ok(Cow::Borrowed(copy));
    }
    let named = under_ids_of(files, store)?.map(SnapshotEntry::file);
    Ok(named.map_or(Cow::Borrowed(copy), Cow::Owned))
}

/// The id of an instance, and the name and value of one of its properties.
type Given = (String, String, Value);

/// The defaults of what `other` holds and `instance` leaves out.
fn left_out<'a>(
    instance: &'a SettingsBytecodeInstance,
    other: &'a SettingsBytecodeInstance,
) -> impl Iterator<Item = Given> + 'a {
    let names = (other.properties.keys()).filter(|name| !instance.properties.contains_key(*name));
    names.filter_map(|name| {
        let hull = (instance.properties.get(COLLISION_HULL_PROPERTY))
            .filter(|_| name == "CollisionFidelity");
        let hull = hull.and_then(|hull| match hull_is_placeholder(hull) {
            true => Some(json!({ "_type": "EnumItem", "name": "Box" })),
            false => collision_fidelity_from_hull(hull),
        });
        let value = default_of(&instance.class_name, name)?;
        Some((
            instance.settings_id.clone(),
            name.clone(),
            hull.unwrap_or(value),
        ))
    })
}

/// `store` with these `values`, under the ids of the files' store.
fn with_values(
    store: &SnapshotEntry,
    files: &SnapshotEntry,
    values: Vec<Given>,
) -> Result<Option<Told>> {
    if values.is_empty() {
        return Ok(None);
    }
    let named = named_as(files, store)?;
    let (SnapshotEntry::File(store), SnapshotEntry::File(named)) = (store, &*named) else {
        return Ok(None);
    };
    let structure = SettingsBytecode::held_structure(store)?;
    let named = SettingsBytecode::held_structure(named)?;
    let ids = (values.iter())
        .map(|(id, ..)| id.as_str())
        .collect::<HashSet<_>>();
    let rows = (named.instances.iter().enumerate())
        .filter(|(_, instance)| ids.contains(instance.settings_id.as_str()))
        .map(|(row, instance)| (instance.settings_id.clone(), row))
        .collect::<HashMap<_, _>>();
    let read = rows.values().copied().collect::<Vec<_>>();
    let mut given = Vec::new();
    let store = store_changed(store, &structure, &read, |document| {
        for (id, name, value) in values {
            if let Some(row) = rows.get(&id) {
                let instance = &mut document.instances[*row];
                if !instance.properties.contains_key(&name) {
                    given.push((instance.settings_id.clone(), name.clone()));
                    instance.properties.insert(name, value);
                }
            }
        }
        Ok(())
    })?;
    Ok(Some((SnapshotEntry::file(store), given)))
}

/// Has the last sync say what Studio holds of the values that the files give
/// since and it left out: Studio did not change them.
pub(super) fn say_what_studio_held(
    synced: &mut SettingsBytecode,
    [files, studio]: [&SettingsBytecode; 2],
) {
    fn rows(document: &SettingsBytecode) -> HashMap<&str, &SettingsBytecodeInstance> {
        let rows = document.instances.iter();
        rows.map(|row| (row.settings_id.as_str(), row)).collect()
    }
    let files = rows(files);
    let mut held = None;
    for instance in &mut synced.instances {
        let Some(now) = files.get(instance.settings_id.as_str()) else {
            continue;
        };
        for name in now.properties.keys() {
            if !instance.properties.contains_key(name)
                && default_of(&instance.class_name, name).is_some()
                && let Some(held) = held
                    .get_or_insert_with(|| rows(studio))
                    .get(instance.settings_id.as_str())
                && let Some(value) = held.properties.get(name)
            {
                instance.properties.insert(name.clone(), value.clone());
            }
        }
    }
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
fn a_value_given_or_taken_back_stands_against_the_default() -> Result<()> {
    let store = |[root, held]: [&str; 2], class: &str, properties: &Value| {
        let row = |id: &str, class: &str, parent| {
            SettingsBytecodeInstance::new(id.into(), class.into(), class.into(), parent)
        };
        let mut held = row(held, class, Some(0));
        held.properties = properties.as_object().unwrap().clone();
        let instances = vec![row(root, "Workspace", None), held];
        let version = SETTINGS_BINARY_VERSION;
        encode_settings_bytecode(&SettingsBytecode { version, instances }).map(SnapshotEntry::file)
    };
    let voxels = json!({ "_type": "BinaryString", "base64": "AQU=AA==" });
    let fidelity = |name| json!({ "_type": "EnumItem", "name": name });
    let box_hull = json!({ "_type": "SharedString", "base64": "Q1NHUEhTAAAAAEJMT0NL" });
    let of_box = json!({ "PhysicalConfigData": box_hull });
    for (class, name, value, beside, default) in [
        (
            "MeshPart",
            "CollisionFidelity",
            fidelity("Hull"),
            json!({}),
            Some(fidelity("Default")),
        ),
        (
            "MeshPart",
            "CollisionFidelity",
            fidelity("Hull"),
            of_box,
            Some(fidelity("Box")),
        ),
        // A push resets them, as any value whose default a store leaves out.
        ("Terrain", "SmoothGrid", voxels, json!({}), None),
        ("Model", "Scale", json!(2.0), json!({}), None),
        // Studio measures it when it loads the mesh.
        (
            "MeshPart",
            "MeshSize",
            json!([1.0, 2.0, 3.0]),
            json!({}),
            None,
        ),
    ] {
        let mut given = beside.clone();
        given[name] = value;
        let pair = |ids| anyhow::Ok([store(ids, class, &given)?, store(ids, class, &beside)?]);
        let [with, without] = pair(["root", "held"])?;
        let held = |told: Option<[Option<Told>; 2]>| -> Result<[Option<Value>; 2]> {
            let [files, studio] = told.unwrap_or_default().map(|store| {
                let store = settings_document(Some(&store?.0));
                Some(store.map(|store| store.instances[1].properties.get(name).cloned()))
            });
            Ok([files.transpose()?.flatten(), studio.transpose()?.flatten()])
        };
        let of = |files, last, studio| held(told([files; 2], last, studio)?);
        // Studio's copy and the last sync's may have ids of their own.
        for [had, lacked] in &[pair(["root", "held"])?, pair(["1", "2"])?] {
            let gone = of(&without, had, had)?;
            assert_eq!(gone, [default.clone(), None], "{name}");
            let own = with_own_defaults(&without, had, had)?.map(|store| (store, Vec::new()));
            assert_eq!(held(Some([own, None]))?, gone, "{name}");
            let came = of(&with, lacked, lacked)?;
            assert_eq!(came, [None, default.clone()], "{name}");
            if let Some([_, Some((store, given))]) = told([&with; 2], lacked, lacked)? {
                let path = PathBuf::from("store");
                let mut studio = ProjectSnapshot {
                    entries: [(path.clone(), store)].into(),
                };
                leave_unsaid(&mut studio, &[(path.clone(), given)].into())?;
                assert!(studio.entries[&path] == *lacked, "{name}");
            }
            assert_eq!(of(&without, lacked, had)?, [None, None], "{name}");
            let studios_own = held(told([&with, &without], had, lacked)?)?;
            assert_eq!(studios_own, [None, None], "{name}");
            let own = held(Some([None, Some((had.clone(), Vec::new()))]))?;
            let kept = of(&with, lacked, had)?;
            assert!(kept[1].is_none() || kept == own, "{name}");
        }
    }
    Ok(())
}
