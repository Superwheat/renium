//! Seeded merges of two copies of a store that no sync knows. Studio's has
//! some instances edited, renamed, moved, added and removed, its siblings in
//! another order and now and then ids of its own. The merge reads the
//! instances that differ, and the whole documents, which it takes of stores in
//! the version before the blocks, say what is right.

use super::*;
use crate::settings::bytecode::encode_settings_bytecode_v11;
use crate::tests::support::{SimRng, run_seeds_and};

const NAMES: [&str; 3] = ["A", "B", "C"];
const CLASSES: [&str; 4] = ["Folder", "StringValue", "ModuleScript", "ObjectValue"];

#[derive(Clone)]
struct Node {
    id: String,
    name: &'static str,
    class: &'static str,
    parent: usize,
    value: usize,
    unique: Option<usize>,
    target: usize,
}

fn node(rng: &mut SimRng, (id, count): (usize, usize), unique: bool) -> Node {
    Node {
        id: format!("id{id}"),
        name: NAMES[rng.below(3)],
        class: CLASSES[rng.below(4)],
        parent: rng.below(count),
        value: rng.below(3),
        unique: (unique && rng.below(2) == 0).then_some(id + 1),
        target: rng.below(count),
    }
}

fn is_below(nodes: &[Option<Node>], mut at: usize, above: usize) -> bool {
    while at != 0 && at != above {
        at = nodes[at].as_ref().map_or(0, |node| node.parent);
    }
    at == above
}

fn edit(rng: &mut SimRng, nodes: &mut Vec<Option<Node>>, unique: bool) {
    let (count, at) = (nodes.len(), 1 + rng.below(nodes.len() - 1));
    let (kind, value, to) = (rng.below(6), rng.below(4), rng.below(count));
    let is_free = nodes[to].is_some() && !is_below(nodes, to, at);
    let Some(node_at) = &mut nodes[at] else {
        return;
    };
    match kind {
        0 | 1 => node_at.value = value,
        2 => node_at.name = NAMES[rng.below(3)],
        3 if is_free => node_at.parent = to,
        4 => {
            for row in (1..count).rev() {
                if row != at && nodes[row].is_some() && is_below(nodes, row, at) {
                    nodes[row] = None;
                }
            }
            nodes[at] = None;
        }
        _ if nodes[to].is_some() => {
            let mut new = node(rng, (100 + count, count), unique);
            new.parent = to;
            nodes.push(Some(new));
        }
        _ => {}
    }
}

fn store(nodes: &[Option<Node>], mut order: impl FnMut(&mut Vec<usize>)) -> SettingsBytecode {
    let (mut placed, mut at) = (vec![0], 0);
    while at < placed.len() {
        let below = |row: &usize| {
            nodes[*row]
                .as_ref()
                .is_some_and(|node| node.parent == placed[at])
        };
        let mut below = (1..nodes.len()).filter(below).collect::<Vec<_>>();
        order(&mut below);
        placed.extend(below);
        at += 1;
    }
    let mut document = twin_document();
    for row in &placed[1..] {
        let node = nodes[*row].as_ref().unwrap();
        let parent = placed.iter().position(|above| *above == node.parent);
        let mut values = match (node.class, &nodes[node.target]) {
            ("StringValue", _) => json!({ "Value": node.value }),
            ("ModuleScript", _) => json!({ "Source": "__SOURCE_EXTERNAL__" }),
            ("ObjectValue", Some(target)) if node.target != 0 => {
                json!({ "Value": {"_type": "Ref", "settingsId": target.id} })
            }
            _ => json!({}),
        };
        if let Some(id) = node.unique {
            values["UniqueId"] = json!({"_type": "UniqueId", "value": format!("{id:032x}")});
        }
        let row = twin_add(
            &mut document,
            parent.unwrap(),
            node.name,
            node.class,
            values,
        );
        document.instances[row].settings_id.clone_from(&node.id);
    }
    document
}

/// `text` with one name for every id that a merge made.
fn without_new_ids(text: &str) -> String {
    let mut parts = text.split("editor:");
    let first = parts.next().unwrap_or_default().to_string();
    parts.fold(first, |text, part| {
        text + "NEW" + part.trim_start_matches(|digit: char| digit.is_ascii_hexdigit())
    })
}

fn sorted(texts: impl Iterator<Item = String>) -> Vec<String> {
    let mut texts = texts.map(|text| without_new_ids(&text)).collect::<Vec<_>>();
    texts.sort();
    texts
}

fn instances(store: &SettingsBytecode) -> Vec<String> {
    let instances = store.instances.iter().enumerate();
    sorted(instances.map(|(row, instance)| {
        let place = InstanceNames::default().path(store, row);
        let (class, values) = (&instance.class_name, &instance.properties);
        format!("{} {place} {class} {values:?}", instance.settings_id)
    }))
}

/// What a merge says of the two copies with the files of their scripts, and the
/// instances it gives where it changes one of them.
fn merged(
    encode: impl Fn(&SettingsBytecode) -> Result<Vec<u8>>,
    sides: [&SettingsBytecode; 2],
    preference: ConflictPreference,
) -> Result<(Vec<String>, [bool; 2], Vec<String>)> {
    let path = Path::new("src/Workspace/__roblox_sync_settings.renium");
    let [files, studio] = sides.map(|side| {
        let entry = SnapshotEntry::file(encode(side)?);
        let mut entries = PathMap::from([(path.to_path_buf(), entry)]);
        let scripts = source_paths_by_settings_index(side, path)?.into_iter();
        entries.extend((scripts.flatten()).map(|file| (file, SnapshotEntry::file(b"return 1"))));
        Ok::<_, anyhow::Error>(ProjectSnapshot { entries })
    });
    let (merged, conflicts, changes) =
        merge_snapshots_with_changes(None, &files?, &studio?, preference, None)?;
    let changed = [&changes.editor, &changes.studio].map(|paths| paths.contains(path));
    let gives = conflicts.is_empty() && changed.contains(&true);
    let store = gives.then(|| settings_document(merged.entries.get(path)));
    let store = store.transpose()?.as_ref().map_or(Vec::new(), instances);
    let conflicts = conflicts.into_iter().map(|conflict| conflict.detail);
    Ok((sorted(conflicts), changed, store))
}

/// The instances that Studio's place file is taken to hold before a sync of
/// the two copies. A reference to one that it does not hold names nothing.
fn learned(
    encode: impl Fn(&SettingsBytecode) -> Result<Vec<u8>>,
    [files, studio]: [&SettingsBytecode; 2],
    all: bool,
) -> Result<Option<Vec<String>>> {
    let files = SnapshotEntry::file(encode(files)?);
    let store = open_place::studio_store(Some(&files), encode(studio)?, all)?;
    let Some(store) = store else {
        return Ok(None);
    };
    let mut store = settings_document(Some(&SnapshotEntry::file(store)))?;
    let ids = unlike_rows::ids_of(&store);
    for value in (store.instances.iter_mut()).filter_map(|row| row.properties.get_mut("Value")) {
        if let Some(reference) = value.as_object_mut() {
            reference.retain(|_, id| *id == "Ref" || ids.iter().any(|held| *id == **held));
        }
    }
    Ok(Some(instances(&store)))
}

#[test]
fn a_first_pairing_by_rows_is_that_of_the_whole_documents() {
    run_seeds_and(600, &[820, 957, 1886, 2004], |seed, log| {
        let mut rng = SimRng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x51);
        let (unique, count) = (rng.below(2) == 0, 4 + rng.below(12));
        let mut nodes = (0..count)
            .map(|row| Some(node(&mut rng, (row, row.max(1)), unique)))
            .collect::<Vec<_>>();
        let files = store(&nodes, |_| {});
        for _ in 0..rng.below(5) {
            edit(&mut rng, &mut nodes, unique);
        }
        if rng.below(2) == 0 {
            for node in nodes.iter_mut().flatten() {
                node.id.insert_str(0, "own-");
            }
        }
        let reorders = rng.below(2) == 0;
        let studio = store(&nodes, |below| {
            if reorders {
                rng.shuffle(below);
            }
        });
        let preference = [
            ConflictPreference::None,
            ConflictPreference::Editor,
            ConflictPreference::Studio,
        ][rng.below(3)];
        log.push(format!("{preference:?}\n{files:#?}\n{studio:#?}"));
        let sides = [&files, &studio];
        let told = |error: anyhow::Error| format!("{error:#}");
        let whole = merged(encode_settings_bytecode_v11, sides, preference).map_err(told)?;
        let by_rows = merged(encode_settings_bytecode, sides, preference).map_err(told)?;
        if by_rows != whole {
            return Err(format!("by rows {by_rows:#?}\nwhole {whole:#?}"));
        }
        let all = rng.below(2) == 0;
        let whole = learned(encode_settings_bytecode_v11, sides, all).map_err(told)?;
        let by_rows = learned(encode_settings_bytecode, sides, all).map_err(told)?;
        if by_rows != whole {
            return Err(format!(
                "learned by rows {by_rows:#?}\nwhole {whole:#?} all {all}"
            ));
        }
        Ok(())
    });
}
