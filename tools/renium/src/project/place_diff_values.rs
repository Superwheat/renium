use std::collections::{BTreeMap, BTreeSet};

use rbx_dom_weak::types::{Color3uint8, MaterialColors, TerrainMaterials};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::editor::native_roots::smooth_grid_chunks;

const DIFF_VALUE_MAX_STRING_BYTES: usize = 2000;
const DIFF_VALUE_STRING_PREVIEW_BYTES: usize = 400;
const SMOOTH_GRID_CHUNK_STUDS: i64 = 128;

pub(crate) const ALL_TERRAIN_MATERIALS: [TerrainMaterials; 21] = [
    TerrainMaterials::Grass,
    TerrainMaterials::Slate,
    TerrainMaterials::Concrete,
    TerrainMaterials::Brick,
    TerrainMaterials::Sand,
    TerrainMaterials::WoodPlanks,
    TerrainMaterials::Rock,
    TerrainMaterials::Glacier,
    TerrainMaterials::Snow,
    TerrainMaterials::Sandstone,
    TerrainMaterials::Mud,
    TerrainMaterials::Basalt,
    TerrainMaterials::Ground,
    TerrainMaterials::CrackedLava,
    TerrainMaterials::Asphalt,
    TerrainMaterials::Cobblestone,
    TerrainMaterials::Ice,
    TerrainMaterials::LeafyGrass,
    TerrainMaterials::Salt,
    TerrainMaterials::Limestone,
    TerrainMaterials::Pavement,
];

pub(super) fn format_changed_field(
    class_name: Option<&str>,
    name: &str,
    before: Option<&Value>,
    after: Option<&Value>,
) -> Value {
    let (before_value, after_value, diff) = format_field_pair(class_name, name, before, after);
    let mut entry = Map::new();
    entry.insert("name".into(), json!(name));
    entry.insert("before".into(), before_value);
    entry.insert("after".into(), after_value);
    if let Some(diff) = diff {
        entry.insert("diff".into(), diff);
    }
    entry.insert("beforePresent".into(), json!(before.is_some()));
    entry.insert("afterPresent".into(), json!(after.is_some()));
    Value::Object(entry)
}

fn format_field_pair(
    class_name: Option<&str>,
    name: &str,
    before: Option<&Value>,
    after: Option<&Value>,
) -> (Value, Value, Option<Value>) {
    if name == "SmoothGrid"
        && matches!(class_name, None | Some("Terrain"))
        && let Some(pair) = format_smooth_grid_pair(before, after)
    {
        return pair;
    }
    if is_material_colors_field(class_name, name, before, after)
        && let Some(pair) = format_material_colors_pair(before, after)
    {
        return pair;
    }
    if name == "CollisionGroupData"
        && matches!(class_name, None | Some("Workspace"))
        && let Some(pair) = format_collision_groups_pair(before, after)
    {
        return pair;
    }
    (
        format_generic_value(before),
        format_generic_value(after),
        None,
    )
}

fn is_material_colors_field(
    class_name: Option<&str>,
    name: &str,
    before: Option<&Value>,
    after: Option<&Value>,
) -> bool {
    (name == "MaterialColors" && matches!(class_name, None | Some("Terrain")))
        || is_typed(before, "MaterialColors")
        || is_typed(after, "MaterialColors")
}

fn is_typed(value: Option<&Value>, kind: &str) -> bool {
    value.and_then(|v| v.get("_type")).and_then(Value::as_str) == Some(kind)
}

fn decode_base64_value(value: Option<&Value>) -> Option<(&str, Vec<u8>)> {
    let map = value?.as_object()?;
    let kind = map.get("_type")?.as_str()?;
    let encoded = map.get("base64")?.as_str()?;
    let bytes = base64::decode(encoded).ok()?;
    Some((kind, bytes))
}

fn format_smooth_grid_pair(
    before: Option<&Value>,
    after: Option<&Value>,
) -> Option<(Value, Value, Option<Value>)> {
    let bytes = |side: Option<&Value>| match side {
        Some(_) => decode_base64_value(side).map(|(_, bytes)| bytes),
        None => Some(Vec::new()),
    };
    let (old, new) = (bytes(before)?, bytes(after)?);
    let old_chunks = smooth_grid_chunks(&old).ok()?;
    let new_chunks = smooth_grid_chunks(&new).ok()?;
    let side = |given: Option<&Value>, bytes: &[u8], chunks| {
        given.map_or(Value::Null, |_| smooth_grid_side_json(bytes.len(), chunks))
    };
    Some((
        side(before, &old, &old_chunks),
        side(after, &new, &new_chunks),
        Some(smooth_grid_diff_json(&old_chunks, &new_chunks)),
    ))
}

fn smooth_grid_side_json(byte_len: usize, chunks: &BTreeMap<[i32; 3], &[u8]>) -> Value {
    let mut obj = Map::new();
    obj.insert("format".into(), json!("Terrain.SmoothGrid"));
    obj.insert("bytes".into(), json!(byte_len));
    obj.insert("chunks".into(), json!(chunks.len()));
    if let Some(bounds) = chunk_bounds_studs(chunks.keys().copied()) {
        obj.insert("boundsStuds".into(), bounds);
    }
    Value::Object(obj)
}

fn smooth_grid_diff_json(
    old: &BTreeMap<[i32; 3], &[u8]>,
    new: &BTreeMap<[i32; 3], &[u8]>,
) -> Value {
    let mut added = 0usize;
    let mut removed = 0usize;
    let mut changed = 0usize;
    let mut touched = Vec::new();
    for (coord, payload) in new {
        match old.get(coord) {
            None => {
                added += 1;
                touched.push(*coord);
            }
            Some(prev) if prev != payload => {
                changed += 1;
                touched.push(*coord);
            }
            Some(_) => {}
        }
    }
    for coord in old.keys() {
        if !new.contains_key(coord) {
            removed += 1;
            touched.push(*coord);
        }
    }
    let mut obj = Map::new();
    obj.insert("addedChunks".into(), json!(added));
    obj.insert("removedChunks".into(), json!(removed));
    obj.insert("changedChunks".into(), json!(changed));
    if let Some(bounds) = chunk_bounds_studs(touched.into_iter()) {
        obj.insert("changedBoundsStuds".into(), bounds);
    }
    Value::Object(obj)
}

fn chunk_bounds_studs(coords: impl Iterator<Item = [i32; 3]>) -> Option<Value> {
    let mut min = [i64::MAX; 3];
    let mut max = [i64::MIN; 3];
    let mut any = false;
    for coord in coords {
        any = true;
        for axis in 0..3 {
            let start = i64::from(coord[axis]) * SMOOTH_GRID_CHUNK_STUDS;
            let end = start + SMOOTH_GRID_CHUNK_STUDS;
            min[axis] = min[axis].min(start);
            max[axis] = max[axis].max(end);
        }
    }
    any.then(|| json!([min, max]))
}

fn format_material_colors_pair(
    before: Option<&Value>,
    after: Option<&Value>,
) -> Option<(Value, Value, Option<Value>)> {
    let colors = |side: Option<&Value>| match side {
        Some(value) => decode_material_colors(value),
        None => Some(MaterialColors::new()),
    };
    let (old, new) = (colors(before)?, colors(after)?);
    let mut changed = Map::new();
    for material in ALL_TERRAIN_MATERIALS {
        let [a, b] = [&old, &new].map(|side| side.get_color(material));
        if a != b {
            changed.insert(
                format!("{material:?}"),
                json!({ "before": color3_u8_json(a), "after": color3_u8_json(b) }),
            );
        }
    }
    let side = |given: Option<&Value>, colors| {
        given.map_or(Value::Null, |_| material_colors_side_json(colors))
    };
    Some((
        side(before, &old),
        side(after, &new),
        (!changed.is_empty()).then_some(Value::Object(changed)),
    ))
}

pub(crate) fn decode_material_colors(value: &Value) -> Option<MaterialColors> {
    if let Some((_, bytes)) = decode_base64_value(Some(value)) {
        return MaterialColors::decode(&bytes).ok();
    }
    serde_json::from_value(value.clone()).ok()
}

fn material_colors_side_json(colors: &MaterialColors) -> Value {
    let mut custom = Map::new();
    for material in ALL_TERRAIN_MATERIALS {
        let color = colors.get_color(material);
        if color != material.default_color() {
            custom.insert(format!("{material:?}"), color3_u8_json(color));
        }
    }
    json!({
        "format": "Terrain.MaterialColors",
        "customColors": custom,
    })
}

fn color3_u8_json(color: Color3uint8) -> Value {
    json!([color.r, color.g, color.b])
}

#[derive(Debug, PartialEq, Eq)]
struct DecodedCollisionGroups {
    groups: Vec<String>,
    non_collidable_pairs: BTreeSet<(String, String)>,
}

/// Nothing where both have the same groups, under other numbers.
fn format_collision_groups_pair(
    before: Option<&Value>,
    after: Option<&Value>,
) -> Option<(Value, Value, Option<Value>)> {
    let decoded = |side: Option<&Value>| match side {
        Some(_) => decode_collision_groups(&decode_base64_value(side)?.1),
        None => Some(DecodedCollisionGroups {
            groups: vec!["Default".into()],
            non_collidable_pairs: BTreeSet::new(),
        }),
    };
    let (old, new) = (decoded(before)?, decoded(after)?);
    let diff = collision_groups_diff_json(&old, &new);
    let side = |given: Option<&Value>, groups| {
        given.map_or(Value::Null, |_| collision_groups_side_json(groups))
    };
    (diff != json!({})).then(|| (side(before, &old), side(after, &new), Some(diff)))
}

fn decode_collision_groups(bytes: &[u8]) -> Option<DecodedCollisionGroups> {
    if bytes.len() < 2 || bytes[0] != 1 {
        return None;
    }
    let count = usize::from(bytes[1]);
    if count == 0 || count > 32 {
        return None;
    }
    let mut cursor = 2usize;
    let mut entries = Vec::with_capacity(count);
    let mut seen_ids = BTreeSet::new();
    let mut seen_names = BTreeSet::new();
    for _ in 0..count {
        if cursor + 7 > bytes.len() {
            return None;
        }
        let id = bytes[cursor];
        let mask_type = bytes[cursor + 1];
        let mask = i32::from_le_bytes(bytes[cursor + 2..cursor + 6].try_into().ok()?);
        let name_len = usize::from(bytes[cursor + 6]);
        cursor += 7;
        if mask_type != 4 || id >= 32 || name_len == 0 || cursor + name_len > bytes.len() {
            return None;
        }
        let name = std::str::from_utf8(&bytes[cursor..cursor + name_len])
            .ok()?
            .to_string();
        cursor += name_len;
        if !seen_ids.insert(id) || !seen_names.insert(name.clone()) {
            return None;
        }
        entries.push((id, mask, name));
    }
    if cursor != bytes.len() {
        return None;
    }
    entries.sort_by_key(|(id, _, _)| *id);
    if entries.first().map(|(id, _, name)| (*id, name.as_str())) != Some((0, "Default")) {
        return None;
    }
    let mut non_collidable_pairs = BTreeSet::new();
    for (index, (id, mask, name)) in entries.iter().enumerate() {
        for (other_id, other_mask, other_name) in &entries[index..] {
            let a_hits_b = ((*mask as u32) & (1u32 << *other_id)) != 0;
            let b_hits_a = ((*other_mask as u32) & (1u32 << *id)) != 0;
            if a_hits_b != b_hits_a {
                return None;
            }
            if !a_hits_b {
                let pair = if name <= other_name {
                    (name.clone(), other_name.clone())
                } else {
                    (other_name.clone(), name.clone())
                };
                non_collidable_pairs.insert(pair);
            }
        }
    }
    let groups = entries.into_iter().map(|(_, _, name)| name).collect();
    Some(DecodedCollisionGroups {
        groups,
        non_collidable_pairs,
    })
}

fn collision_groups_side_json(decoded: &DecodedCollisionGroups) -> Value {
    let pairs = decoded
        .non_collidable_pairs
        .iter()
        .map(|(a, b)| json!([a, b]))
        .collect::<Vec<_>>();
    json!({
        "format": "CollisionGroups",
        "groups": decoded.groups,
        "nonCollidablePairs": pairs,
    })
}

fn collision_groups_diff_json(old: &DecodedCollisionGroups, new: &DecodedCollisionGroups) -> Value {
    let old_groups = old.groups.iter().collect::<BTreeSet<_>>();
    let new_groups = new.groups.iter().collect::<BTreeSet<_>>();
    let added_groups = new_groups
        .difference(&old_groups)
        .copied()
        .cloned()
        .collect::<Vec<_>>();
    let removed_groups = old_groups
        .difference(&new_groups)
        .copied()
        .cloned()
        .collect::<Vec<_>>();
    let added_pairs = new
        .non_collidable_pairs
        .difference(&old.non_collidable_pairs)
        .map(|(a, b)| json!([a, b]))
        .collect::<Vec<_>>();
    let removed_pairs = old
        .non_collidable_pairs
        .difference(&new.non_collidable_pairs)
        .map(|(a, b)| json!([a, b]))
        .collect::<Vec<_>>();

    let mut obj = Map::new();
    if !added_groups.is_empty() {
        obj.insert("addedGroups".into(), json!(added_groups));
    }
    if !removed_groups.is_empty() {
        obj.insert("removedGroups".into(), json!(removed_groups));
    }
    if !added_pairs.is_empty() {
        obj.insert("addedNonCollidablePairs".into(), json!(added_pairs));
    }
    if !removed_pairs.is_empty() {
        obj.insert("removedNonCollidablePairs".into(), json!(removed_pairs));
    }
    Value::Object(obj)
}

fn format_generic_value(value: Option<&Value>) -> Value {
    let Some(value) = value.map(crate::settings::held::resolve) else {
        return Value::Null;
    };
    let value = &*value;
    match value {
        Value::String(text) => json!(summarize_string(text)),
        Value::Object(_)
            if is_typed(Some(value), "BinaryString") || is_typed(Some(value), "SharedString") =>
        {
            if let Some((kind, bytes)) = decode_base64_value(Some(value)) {
                return format_binary_blob(kind, &bytes);
            }
            value.clone()
        }
        _ => value.clone(),
    }
}

fn format_binary_blob(kind: &str, bytes: &[u8]) -> Value {
    let mut obj = Map::new();
    obj.insert("_type".into(), json!(kind));
    obj.insert("bytes".into(), json!(bytes.len()));
    if bytes.is_empty() {
        return Value::Object(obj);
    }
    if let Ok(text) = std::str::from_utf8(bytes)
        && is_printable_text(text)
    {
        obj.insert("text".into(), json!(summarize_string(text)));
        return Value::Object(obj);
    }
    if let Some(format) = detect_binary_magic(bytes) {
        obj.insert("format".into(), json!(format));
    }
    obj.insert(
        "sha256".into(),
        json!(crate::system::files::hex(&Sha256::digest(bytes)[..8])),
    );
    Value::Object(obj)
}

fn is_printable_text(text: &str) -> bool {
    text.chars()
        .all(|ch| !ch.is_control() || matches!(ch, '\n' | '\r' | '\t'))
}

fn detect_binary_magic(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"CSGPHS") {
        Some("CSGPHS")
    } else if bytes.starts_with(b"CSGMDL") {
        Some("CSGMDL")
    } else if bytes.starts_with(b"version ") {
        Some("RobloxMesh")
    } else if bytes.starts_with(b"<roblox!") {
        Some("RBXM")
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("PNG")
    } else {
        None
    }
}

fn summarize_string(text: &str) -> String {
    if text.len() <= DIFF_VALUE_MAX_STRING_BYTES {
        return text.to_string();
    }
    let mut end = DIFF_VALUE_STRING_PREVIEW_BYTES.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}... ({} chars)", &text[..end], text.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_smooth_grid(chunks: &[([i32; 3], u8)]) -> Vec<u8> {
        let mut out = vec![1u8, 5u8];
        let mut prev = [0i32; 3];
        for &(coord, material_tag) in chunks {
            let delta = [
                (coord[0] - prev[0]) as u32,
                (coord[1] - prev[1]) as u32,
                (coord[2] - prev[2]) as u32,
            ];
            prev = coord;
            for shift in [24, 16, 8, 0] {
                for axis in delta {
                    out.push(((axis >> shift) & 0xff) as u8);
                }
            }
            let mut remaining = 32768usize;
            while remaining > 0 {
                let run = remaining.min(256);
                if run == 1 {
                    out.push(material_tag & 63);
                } else {
                    out.push((material_tag & 63) | 128);
                    out.push((run - 1) as u8);
                }
                remaining -= run;
            }
        }
        out
    }

    fn encode_collision_groups(groups: &[(u8, i32, &str)]) -> Vec<u8> {
        let mut out = vec![1u8, groups.len() as u8];
        for &(id, mask, name) in groups {
            out.push(id);
            out.push(4);
            out.extend_from_slice(&mask.to_le_bytes());
            out.push(name.len() as u8);
            out.extend_from_slice(name.as_bytes());
        }
        out
    }

    #[test]
    fn a_blob_is_told_as_text_only_where_it_can_be_read() {
        let told = |bytes: &[u8]| format_binary_blob("BinaryString", bytes);
        assert_eq!(told(b"a\n\tb")["text"], "a\n\tb");
        for bytes in [&b"a\0b"[..], b"\xff\xfe", b"CSGMDL\x01"] {
            let told = told(bytes);
            assert!(told["text"].is_null() && told["sha256"].is_string());
        }
        assert_eq!(told(b"CSGMDL\x01")["format"], "CSGMDL");
    }

    #[test]
    fn smooth_grid_diff_decodes_chunks_and_stud_bounds() {
        let before = json!({
            "_type": "BinaryString",
            "base64": base64::encode(encode_smooth_grid(&[([0, 0, 0], 1), ([1, 0, 0], 2)])),
        });
        let after = json!({
            "_type": "BinaryString",
            "base64": base64::encode(encode_smooth_grid(&[([0, 0, 0], 1), ([1, 0, 0], 3), ([2, 0, -1], 4)])),
        });

        let entry =
            format_changed_field(Some("Terrain"), "SmoothGrid", Some(&before), Some(&after));
        assert_eq!(entry["before"]["format"], "Terrain.SmoothGrid");
        assert_eq!(entry["before"]["chunks"], 2);
        assert_eq!(entry["after"]["chunks"], 3);
        assert_eq!(entry["diff"]["addedChunks"], 1);
        assert_eq!(entry["diff"]["removedChunks"], 0);
        assert_eq!(entry["diff"]["changedChunks"], 1);
        assert_eq!(
            entry["diff"]["changedBoundsStuds"],
            json!([[128, 0, -128], [384, 128, 128]])
        );
        assert!(entry["before"].get("base64").is_none());

        // A place leaves out what is the default there.
        let entry = format_changed_field(Some("Terrain"), "SmoothGrid", None, Some(&after));
        assert_eq!(entry["diff"]["addedChunks"], 3);
        let mut colors = MaterialColors::new();
        colors.set_color(TerrainMaterials::Grass, Color3uint8::new(10, 100, 20));
        let colors = json!({"_type": "MaterialColors", "base64": base64::encode(colors.encode())});
        let entry = format_changed_field(Some("Terrain"), "MaterialColors", None, Some(&colors));
        assert_eq!(
            entry["diff"],
            json!({"Grass": {"before": [106, 127, 63], "after": [10, 100, 20]}})
        );
    }

    #[test]
    fn collision_groups_diff_decodes_names_and_non_collidable_pairs() {
        let before = json!({
            "_type": "BinaryString",
            "base64": base64::encode(encode_collision_groups(&[
                (0, -1, "Default"),
                (1, -1, "Players"),
            ])),
        });
        let after = json!({
            "_type": "BinaryString",
            "base64": base64::encode(encode_collision_groups(&[
                (0, -1, "Default"),
                (1, !(1 << 1), "Players"),
                (2, -1, "Debris"),
            ])),
        });

        let entry = format_changed_field(
            Some("Workspace"),
            "CollisionGroupData",
            Some(&before),
            Some(&after),
        );
        assert_eq!(entry["after"]["format"], "CollisionGroups");
        assert_eq!(
            entry["after"]["groups"],
            json!(["Default", "Players", "Debris"])
        );
        assert_eq!(
            entry["after"]["nonCollidablePairs"],
            json!([["Players", "Players"]])
        );
        assert_eq!(entry["diff"]["addedGroups"], json!(["Debris"]));
        assert_eq!(
            entry["diff"]["addedNonCollidablePairs"],
            json!([["Players", "Players"]])
        );
        let of = |before, after| {
            format_changed_field(Some("Workspace"), "CollisionGroupData", before, after)
        };
        let removed = of(Some(&before), None);
        assert_eq!(removed["diff"], json!({"removedGroups": ["Players"]}));
        let moved = json!({
            "_type": "BinaryString",
            "base64": base64::encode(encode_collision_groups(&[
                (0, -1, "Default"),
                (2, -1, "Players"),
            ])),
        });
        let moved = of(Some(&before), Some(&moved));
        assert!(moved.get("diff").is_none() && moved["before"] != moved["after"]);
    }
}
