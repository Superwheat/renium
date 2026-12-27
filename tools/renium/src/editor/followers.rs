//! What Studio changed along with the values a push wrote: the parts joined to
//! a moved part, what a scaled model holds, and other values of the same
//! instance, as the MeshType beside a MeshId. The files take the values Studio
//! gave them.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::types::{EditorChangeSet, EditorInstancePath, ReadRows};
use crate::bytecode::answer::counted_paths;
use crate::cli::PushEditorChangesArgs;
use crate::settings::bytecode::SettingsBytecode;
use crate::settings::equivalence::reconciliation_property_values_equal as equal;
use crate::settings::tree::editor_service_root_index;
use crate::studio::bridge::{BridgeServer, BridgeTarget};
use crate::system::files::service_settings_path;

/// An instance Studio changed, with the values it held before the push and
/// the ones it holds now.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Follower {
    class_name: String,
    #[serde(flatten)]
    path: EditorInstancePath,
    before: Map<String, Value>,
    after: Map<String, Value>,
    /// Those that changed with another value of the instance itself.
    #[serde(default)]
    beside: Vec<String>,
}

impl Follower {
    /// Takes the values out that `beside` names.
    fn split_beside(&mut self) -> Option<Self> {
        let mut beside = Self {
            before: Map::new(),
            after: Map::new(),
            ..self.clone()
        };
        for name in self.beside.drain(..) {
            beside.before.extend(self.before.remove_entry(&name));
            beside.after.extend(self.after.remove_entry(&name));
        }
        (!beside.after.is_empty()).then_some(beside)
    }
}

/// Marks the summary of a staged push whose own store writes hold only values
/// Studio reported while it was open.
pub(crate) const REPORTED: &str = "_reportedStores";

/// Writes what followed the values of an open push to the stores, and names
/// it in the summary as `movedAlong`, and as `changedAlong` where it is of the
/// instance the push wrote to. A store that held another value than Studio
/// before the push keeps it, and the summary names that `notInFiles`.
pub(crate) fn adopt(
    bridge: &BridgeServer,
    changes: &mut EditorChangeSet,
    args: &PushEditorChangesArgs,
    transaction_id: Option<&str>,
    summary: &mut Map<String, Value>,
) -> Result<()> {
    if summary.remove("followers").is_none() {
        return Ok(());
    }
    let transaction_id = transaction_id.context("Studio kept no transaction for this push")?;
    let project = &args.project;
    let mut reported = args.link_project_root.is_some() && changes.settings_writes.is_empty();
    let mut services = BTreeMap::<(bool, String), Vec<Follower>>::new();
    let mut next = Some(1);
    while let Some(first) = next {
        let mut state = bridge.call_for_target(
            "getEditorTransactionState",
            json!({"transactionId": transaction_id, "followers": first}),
            BridgeTarget::Edit,
        )?;
        next = state["nextFollower"].as_u64();
        let page: Vec<Follower> = serde_json::from_value(state["followers"].take())
            .context("Invalid moved instances from Studio")?;
        for mut follower in page {
            let beside = follower.split_beside().map(|row| (true, row));
            let moved = (!follower.after.is_empty()).then_some((false, follower));
            for (is_beside, row) in moved.into_iter().chain(beside) {
                let service = row.path.path_segments[0].clone();
                services.entry((is_beside, service)).or_default().push(row);
            }
        }
    }
    for (is_beside, key) in [(false, "movedAlong"), (true, "changedAlong")] {
        let (mut changed, mut kept) = (Vec::new(), Vec::new());
        for ((_, service), followers) in services.iter().filter(|((of, _), _)| *of == is_beside) {
            let path = service_settings_path(&project.src_root.join(service));
            // A push of values alone puts no store in its stage.
            let within = path.strip_prefix(&project.project_root).ok();
            let in_project = args.link_project_root.as_ref().zip(within);
            let in_project = in_project.map(|(root, within)| root.join(within));
            let mut held = [Some(path.clone()), in_project].into_iter().flatten();
            if let Some(held) = held.find(|path| path.is_file()) {
                changes.edit_store_values(path, &held, |document, read| {
                    take_values(document, service, read, followers, &mut changed, &mut kept)
                })?;
            }
        }
        if changed.is_empty() && kept.is_empty() {
            continue;
        }
        let paths = |rows: &[&Follower]| {
            counted_paths(&rows.iter().map(|row| &row.path).collect::<Vec<_>>())
        };
        let mut along = paths(&changed);
        if is_beside {
            let names = changed.iter().chain(&kept).flat_map(|row| row.after.keys());
            along["properties"] = json!(names.collect::<BTreeSet<_>>());
        }
        if !kept.is_empty() {
            along["notInFiles"] = paths(&kept);
            reported = false;
        }
        summary.insert(key.to_string(), along);
    }
    if reported && !changes.settings_writes.is_empty() {
        summary.insert(REPORTED.to_string(), json!(true));
    }
    Ok(())
}

/// Gives the instances of `document` the values of `followers`, and returns
/// whether it changed any: `moved` takes those that did, without the joints
/// fitted to them, `kept` those that hold values of their own. The store may
/// hold children of one name in another order than Studio, so an instance
/// whose values are not the ones Studio had is looked for among the others.
fn take_values<'f>(
    document: &mut SettingsBytecode,
    service: &str,
    read: &mut ReadRows<'_>,
    followers: &'f [Follower],
    moved: &mut Vec<&'f Follower>,
    kept: &mut Vec<&'f Follower>,
) -> Result<bool> {
    let root = editor_service_root_index(document, service).context("Store has no root")?;
    let mut names = HashMap::<&str, usize>::new();
    for name in followers.iter().flat_map(|row| &row.path.path_segments) {
        let number = names.len();
        names.entry(name).or_insert(number);
    }
    let mut children = HashMap::<(usize, usize), Vec<usize>>::new();
    for (index, instance) in document.instances.iter().enumerate() {
        if let Some(parent) = instance.parent_index
            && let Some(name) = names.get(instance.name.as_str())
        {
            children.entry((parent, *name)).or_default().push(index);
        }
    }
    let named = |parent: usize, name: &String| {
        (children.get(&(parent, names[name.as_str()]))).map_or(&[][..], Vec::as_slice)
    };
    let below = |path: &'f EditorInstancePath| path.path_segments.iter().zip(&path.path_ordinals);
    let placed = (followers.iter())
        .map(|row| {
            let mut levels = below(&row.path).skip(1);
            levels.try_fold(root, |parent, (name, ordinal)| {
                named(parent, name).get(ordinal - 1).copied()
            })
        })
        .collect::<Vec<_>>();
    read(
        document,
        &placed.iter().flatten().copied().collect::<Vec<_>>(),
    )?;
    let fits = |document: &SettingsBytecode, index: usize, row: &Follower| {
        let stored = &document.instances[index];
        stored.class_name == row.class_name
            && row.before.iter().all(|(name, before)| {
                let held = stored.properties.get(name);
                equal(&row.class_name, name, held, Some(before))
                    || equal(&row.class_name, name, held, row.after.get(name))
            })
    };
    let mut found = (placed.into_iter().zip(followers))
        .map(|(index, row)| index.filter(|index| fits(document, *index, row)))
        .collect::<Vec<_>>();
    let mut taken = found.iter().flatten().copied().collect::<HashSet<_>>();
    let others = (found.iter().zip(followers))
        .map(|(found, row)| match found {
            Some(_) => Vec::new(),
            None => below(&row.path)
                .skip(1)
                .fold(vec![root], |parents, (name, _)| {
                    let all = parents.iter().flat_map(|parent| named(*parent, name));
                    all.copied().collect()
                }),
        })
        .collect::<Vec<_>>();
    let unread = others.iter().flatten().copied().collect::<HashSet<_>>();
    let unread = unread.difference(&taken).copied().collect::<Vec<_>>();
    if !unread.is_empty() {
        read(document, &unread)?;
    }
    for ((found, others), row) in found.iter_mut().zip(others).zip(followers) {
        if let Some(index) =
            (others.into_iter()).find(|index| !taken.contains(index) && fits(document, *index, row))
        {
            taken.insert(index);
            *found = Some(index);
        }
    }
    let mut changed_any = false;
    for (found, row) in found.into_iter().zip(followers) {
        let Some(index) = found else {
            kept.push(row);
            continue;
        };
        let stored = &mut document.instances[index].properties;
        let mut changed = false;
        for (name, after) in &row.after {
            if !equal(&row.class_name, name, stored.get(name), Some(after)) {
                stored.insert(name.clone(), after.clone());
                changed = true;
            }
        }
        changed_any |= changed;
        // A joint stays where it is; Studio only fitted it to its parts.
        if changed && !row.after.contains_key("C0") && !row.after.contains_key("C1") {
            moved.push(row);
        }
    }
    Ok(changed_any)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::bytecode::SettingsBytecodeInstance;

    fn document(instances: Vec<SettingsBytecodeInstance>) -> SettingsBytecode {
        SettingsBytecode {
            version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
            instances,
        }
    }

    #[test]
    fn a_push_that_staged_no_store_takes_the_projects() -> Result<()> {
        use crate::cli::{BridgeConnectionArgs, ProjectSourceArgs};
        use crate::tests::support::{settings_document, settings_instance, temp_dir};
        let follower = json!({"className": "VehicleSeat", "pathSegments": ["Workspace", "Seat"],
            "pathOrdinals": [1, 1], "before": {"Steer": 0}, "after": {"Steer": 1}, "beside": ["Steer"]});
        let root = temp_dir("followers");
        for (stores, takes) in [
            (&["project"][..], true),
            (&["project", "stage"], true),
            (&[], false),
        ] {
            for side in ["project", "stage"] {
                _ = std::fs::remove_dir_all(root.join(side));
                std::fs::create_dir_all(root.join(side).join("instances"))?;
            }
            for side in stores {
                let path = service_settings_path(&root.join(side).join("src/Workspace"));
                let service = settings_instance("root", "Workspace", "Workspace", None);
                let seat = settings_instance("seat", "Seat", "VehicleSeat", Some(0));
                settings_document(vec![service, seat]).write_file(&path)?;
            }
            let answer = json!({"ok": true, "result": {"followers": [follower]}});
            let (bridge, peer) = crate::editor::sync::transaction_recovery_tests::scripted_plugin(
                true,
                vec![("getEditorTransactionState", answer)],
            );
            let stage = root.join("stage");
            let source = ProjectSourceArgs {
                project_root: stage.clone(),
                src_root: stage.join("src"),
            };
            let mut args = PushEditorChangesArgs::new(source, BridgeConnectionArgs::local(0.1));
            args.link_project_root = Some(root.join("project"));
            let mut changes = EditorChangeSet::default();
            let mut summary = Map::from_iter([("followers".to_string(), json!(1))]);
            adopt(&bridge, &mut changes, &args, Some("id"), &mut summary)?;
            peer.join().unwrap();
            let writes = changes.settings_writes.iter().map(|write| {
                let store =
                    crate::settings::bytecode::decode_settings_bytecode(&write.store_bytes()?)?;
                Ok((
                    write.path.starts_with(&stage),
                    store.instances[1].properties["Steer"] == 1,
                ))
            });
            let writes = writes.collect::<Result<Vec<_>>>()?;
            assert_eq!(writes, vec![(true, true); usize::from(takes)], "{stores:?}");
            for key in ["changedAlong", REPORTED] {
                assert_eq!(summary.contains_key(key), takes, "{key} {stores:?}");
            }
        }
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn stores_take_what_studio_moved_along() {
        let at =
            |x: f64| json!({"_type": "CFrame", "components": [x, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1]});
        let stored = |name: &str, class: &str, parent, x: Option<f64>| SettingsBytecodeInstance {
            settings_id: String::new(),
            name: name.into(),
            class_name: class.into(),
            parent_index: parent,
            properties: x
                .map(|x| ("CFrame".to_string(), at(x)))
                .into_iter()
                .collect(),
            attributes: Map::new(),
        };
        let follower = |ordinal: usize, before: f64, after: f64| Follower {
            class_name: "Part".into(),
            path: EditorInstancePath {
                path_segments: ["Workspace", "Car", "Wheel"].map(String::from).into(),
                path_ordinals: vec![1, 1, ordinal],
                ..Default::default()
            },
            before: Map::from_iter([("CFrame".into(), at(before))]),
            after: Map::from_iter([("CFrame".into(), at(after))]),
            beside: Vec::new(),
        };
        // Each row: the wheels the store holds, what Studio moved (which
        // wheel, from, to), what the store holds then, how many moved along
        // and how many kept a value of their own.
        type Case<'a> = (&'a [f64], &'a [(usize, f64, f64)], &'a [f64], usize, usize);
        let cases: [Case<'_>; 5] = [
            (
                &[1.0, 2.0],
                &[(1, 1.0, 11.0), (2, 2.0, 12.0)],
                &[11.0, 12.0],
                2,
                0,
            ),
            // The store counts them in another order.
            (
                &[2.0, 1.0],
                &[(1, 1.0, 11.0), (2, 2.0, 12.0)],
                &[12.0, 11.0],
                2,
                0,
            ),
            // The push named this one itself.
            (
                &[11.0, 2.0],
                &[(1, 1.0, 11.0), (2, 2.0, 12.0)],
                &[11.0, 12.0],
                1,
                0,
            ),
            // An edit of the files that Studio does not have yet.
            (
                &[1.0, 7.0],
                &[(1, 1.0, 11.0), (2, 2.0, 12.0)],
                &[11.0, 7.0],
                1,
                1,
            ),
            // Alike in everything: each is taken once.
            (
                &[0.0, 0.0],
                &[(1, 0.0, 5.0), (2, 0.0, 5.0)],
                &[5.0, 5.0],
                2,
                0,
            ),
        ];
        for (held, followed, want, moves, own) in cases {
            let mut document = document(vec![
                stored("Workspace", "Workspace", None, None),
                stored("Car", "Model", Some(0), None),
            ]);
            let wheels = held
                .iter()
                .map(|x| stored("Wheel", "Part", Some(1), Some(*x)));
            document.instances.extend(wheels);
            let followers = (followed.iter())
                .map(|(ordinal, before, after)| follower(*ordinal, *before, *after))
                .collect::<Vec<_>>();
            let (mut moved, mut kept) = (Vec::new(), Vec::new());
            let read = &mut |_: &mut SettingsBytecode, _: &[usize]| Ok(());
            take_values(
                &mut document,
                "Workspace",
                read,
                &followers,
                &mut moved,
                &mut kept,
            )
            .unwrap();
            let now = document.instances[2..]
                .iter()
                .map(|wheel| &wheel.properties["CFrame"]);
            let want = want.iter().map(|x| at(*x)).collect::<Vec<_>>();
            assert_eq!(
                now.collect::<Vec<_>>(),
                want.iter().collect::<Vec<_>>(),
                "{held:?}"
            );
            assert_eq!((moved.len(), kept.len()), (moves, own), "{held:?}");
        }
        // A value of the instance itself is told apart from its place.
        let mut row = follower(1, 1.0, 11.0);
        assert!(row.split_beside().is_none());
        row.before.insert("MeshType".into(), json!("Head"));
        row.after.insert("MeshType".into(), json!("FileMesh"));
        row.beside = vec!["MeshType".into()];
        let beside = row.split_beside().unwrap();
        assert!(row.after.keys().eq(["CFrame"]) && row.before.keys().eq(["CFrame"]));
        assert!(beside.after["MeshType"] == "FileMesh" && beside.before.len() == 1);
        // The plugin names the type of an enum without a prefix.
        let head = json!({"_type": "EnumItem", "enumType": "MeshType", "name": "Head"});
        assert!(equal("SpecialMesh", "MeshType", None, Some(&head)));
    }
}
