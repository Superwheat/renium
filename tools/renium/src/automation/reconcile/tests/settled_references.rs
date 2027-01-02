//! References between stores after a merge that removed what they name.
use super::*;

const WORKSPACE: &str = "instances/Workspace.renium";
const STORAGE: &str = "instances/ReplicatedStorage.renium";

/// A Workspace with these folders, and a Pointer in ReplicatedStorage.
fn project(folders: &[(&str, &str)], pointer: Option<&Value>) -> ProjectSnapshot {
    let instance = reference_merge_instance;
    let mut workspace = vec![instance("ws", "Workspace", "Workspace", None, None)];
    let folders = folders.iter();
    workspace.extend(folders.map(|(id, name)| instance(id, name, "Folder", Some(0), None)));
    let storage = vec![
        instance("rs", "ReplicatedStorage", "ReplicatedStorage", None, None),
        instance("pointer", "Pointer", "ObjectValue", Some(0), pointer),
    ];
    ProjectSnapshot {
        entries: PathMap::from([
            (WORKSPACE.into(), reference_merge_store(workspace)),
            (STORAGE.into(), reference_merge_store(storage)),
        ]),
    }
}

fn to_target(id: &str) -> Value {
    json!({
        "_type": "Ref",
        "settingsId": id,
        "pathSegments": ["Workspace", "Target"],
        "pathOrdinals": [1, 1],
    })
}

fn names(document: &SettingsBytecode) -> Vec<&str> {
    document.instances.iter().map(|row| &*row.name).collect()
}

/// Studio numbers its instances anew in each session, so that the one it points
/// to, which the files removed, is known by its place.
#[test]
fn what_studio_refers_to_is_known_by_its_place_under_another_id() {
    let last = project(&[("target", "Target")], None);
    let files = project(&[], None);
    let studio = project(&[("anew", "Target")], Some(&to_target("anew")));
    let merge = |preference| merge_snapshots(Some(&last), &files, &studio, preference).unwrap();
    let (_, conflicts) = merge(ConflictPreference::None);
    assert_eq!(conflicts.len(), 1, "{conflicts:?}");
    let (merged, conflicts) = merge(ConflictPreference::Studio);
    assert!(conflicts.is_empty(), "{conflicts:?}");
    let workspace = settings_document(merged.entries.get(Path::new(WORKSPACE))).unwrap();
    assert_eq!(names(&workspace), ["Workspace", "Target"]);
}

/// The push compares a store with what Studio has of it, also where only the
/// settlement of a reference changed that store, and where Studio had changed
/// it before.
#[test]
fn a_store_changed_for_a_reference_is_compared_with_what_studio_has() {
    let last = project(&[("target", "Target")], None);
    let files = [
        project(&[("target", "Target")], Some(&to_target("target"))),
        project(
            &[("target", "Target"), ("new", "New")],
            Some(&to_target("target")),
        ),
    ];
    let studio = project(&[], None);
    for files in files {
        for (preference, store, there) in [
            (ConflictPreference::Editor, WORKSPACE, &["Workspace"][..]),
            (
                ConflictPreference::Studio,
                STORAGE,
                &["ReplicatedStorage", "Pointer"],
            ),
        ] {
            let (_, conflicts, changes) =
                merge_snapshots_with_changes(Some(&last), &files, &studio, preference, None)
                    .unwrap();
            assert!(conflicts.is_empty(), "{conflicts:?}");
            let compared = &changes.aligned_studio[Path::new(store)];
            assert_eq!(names(compared), there, "{preference:?}");
        }
    }
}
