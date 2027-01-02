use super::*;
use crate::editor::types::EditorInstanceDescriptor;

fn descriptor(id: &str, path: &[&str], previous: &[&str]) -> EditorInstanceDescriptor {
    EditorInstanceDescriptor {
        settings_id: id.into(),
        class_name: "Folder".into(),
        path_segments: path.iter().map(|segment| segment.to_string()).collect(),
        previous_path_segments: previous.iter().map(|segment| segment.to_string()).collect(),
        ..Default::default()
    }
}

fn change(mode: &str, instances: Vec<EditorInstanceDescriptor>) -> EditorInstanceChange {
    EditorInstanceChange {
        mode: mode.into(),
        service: "Workspace".into(),
        allow_deletes: false,
        instances,
        preserve_instances: Vec::new(),
    }
}

#[test]
fn instances_leaving_a_deleted_subtree_move_before_the_delete() {
    let mut changes = vec![
        change(
            "deleteInstances",
            vec![descriptor("holder", &["Workspace", "Lobby", "Holder"], &[])],
        ),
        change(
            "upsertInstances",
            vec![
                descriptor("lobby", &["Workspace", "Lobby"], &[]),
                descriptor(
                    "inside",
                    &["Workspace", "Lobby", "Inside"],
                    &["Workspace", "Lobby", "Holder", "Inside"],
                ),
                descriptor("other", &["Workspace", "Other"], &[]),
            ],
        ),
    ];
    move_escaping_instances_before_deletes(&mut changes);
    let modes = changes
        .iter()
        .map(|change| change.mode.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        modes,
        ["upsertInstances", "deleteInstances", "upsertInstances"]
    );
    let ids = |index: usize| {
        changes[index]
            .instances
            .iter()
            .map(|instance| instance.settings_id.as_str())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(0), ["lobby", "inside"]);
    assert!(
        changes[0]
            .instances
            .iter()
            .all(|instance| !instance.anchor_only)
    );
    // The entries that stay keep the moved ancestor as a lookup-only anchor.
    assert_eq!(ids(2), ["other", "lobby"]);
    assert!(!changes[2].instances[0].anchor_only);
    assert!(changes[2].instances[1].anchor_only);
}

#[test]
fn a_removal_told_twice_goes_once() {
    let gone = |id: &str| descriptor(id, &["Workspace", "T"], &[]);
    let told = [change("deleteInstances", vec![gone("a"), gone("b")])];
    let mut more = vec![
        change("deleteInstances", vec![gone("other"), gone("b")]),
        change("deleteInstances", vec![gone("c")]),
    ];
    let mut beside = more.clone();
    let kind = ["Workspace", "T"].map(str::to_string);
    let kind = (kind[0].clone(), kind.to_vec(), "Folder".to_string());
    let left = |more: &[EditorInstanceChange]| {
        let left = more.iter().flat_map(|change| &change.instances);
        left.map(|gone| gone.settings_id.clone())
            .collect::<Vec<_>>()
    };
    super::push_plan::leave_out_told(&told, &mut more, HashMap::new());
    assert_eq!(
        left(&more),
        ["c"],
        "of two told, one is `b` and one another's id"
    );
    let mut script = beside.clone();
    (
        script[1].instances[0].settings_id,
        script[1].instances[0].class_name,
    ) = ("a".into(), "ModuleScript".into());
    super::push_plan::leave_out_told(&told, &mut script, HashMap::new());
    assert_eq!(
        left(&script),
        ["other"],
        "one id is one instance, whatever its class was"
    );
    // Both are scripts whose files are gone, and `more` still had `b`.
    super::push_plan::leave_out_told(&told, &mut beside, HashMap::from([(kind, 2)]));
    assert_eq!(left(&beside), ["other", "c"]);
}

#[test]
fn what_stays_in_a_namesake_of_a_deleted_folder_does_not_leave() {
    for (above, sent_first) in [(1, true), (2, false)] {
        let mut gone = descriptor("gone", &["Workspace", "T"], &[]);
        gone.path_ordinals = vec![1, 1];
        let mut inside = descriptor("in", &["Workspace", "T", "In"], &["Workspace", "T", "In"]);
        inside.previous_path_ordinals = vec![1, above, 1];
        let mut changes = vec![
            change("deleteInstances", vec![gone]),
            change("upsertInstances", vec![inside]),
        ];
        move_escaping_instances_before_deletes(&mut changes);
        assert_eq!(changes[0].mode == "upsertInstances", sent_first);
    }
}
