//! The values of new instances that tell whether Studio kept those of all.

use super::*;
use crate::editor::types::EditorPropertyChange;
use crate::rbx::decode::rbx_variant_to_settings_json;
use crate::rbx::encode::{
    rbx_canonical_property_descriptor_for_serialized_name, rbx_property_descriptor,
};
use ahash::AHashMap;
use rbx_dom_weak::Ustr;
use rbx_reflection::{PropertyKind, PropertySerialization};

/// The numbers of a value that Studio may hold to a range.
fn numbers(value: &RbxVariant) -> ([f64; 3], usize) {
    let of = |numbers: &[f32]| {
        let mut all = [0.0; 3];
        for (number, place) in numbers.iter().zip(&mut all) {
            *place = f64::from(*number);
        }
        (all, numbers.len())
    };
    match value {
        RbxVariant::Float32(value) => of(&[*value]),
        RbxVariant::Float64(value) => ([*value, 0.0, 0.0], 1),
        RbxVariant::Int32(value) => ([f64::from(*value), 0.0, 0.0], 1),
        RbxVariant::Int64(value) => ([*value as f64, 0.0, 0.0], 1),
        RbxVariant::Vector2(value) => of(&[value.x, value.y]),
        RbxVariant::Vector3(value) => of(&[value.x, value.y, value.z]),
        RbxVariant::NumberRange(value) => of(&[value.min, value.max]),
        _ => ([0.0; 3], 0),
    }
}

/// The smallest and the largest number of each property of a class among the
/// instances below `roots`, each with the instance that has it. Studio holds a
/// number to a range, so where it kept both, it kept all between them.
pub(super) fn extremes(
    dom: &RbxWeakDom,
    roots: impl Iterator<Item = RbxRef>,
    settings_ids: &HashMap<RbxRef, String>,
) -> Vec<EditorPropertyChange> {
    let mut instances = Vec::new();
    for root in roots {
        collect_rbx_subtree_preorder(dom, root, &mut instances);
    }
    let instances = (instances.into_iter())
        .filter_map(|referent| Some((referent, dom.get_by_ref(referent)?)))
        .collect::<Vec<_>>();
    let mut ends = AHashMap::<(Ustr, Ustr, usize), [(f64, usize); 2]>::new();
    for (at, (_, instance)) in instances.iter().enumerate() {
        for (name, value) in &instance.properties {
            let (numbers, count) = numbers(value);
            for (part, &number) in numbers[..count].iter().enumerate() {
                let [least, most] = ends
                    .entry((instance.class, *name, part))
                    .or_insert([(number, at); 2]);
                if number < least.0 {
                    *least = (number, at);
                }
                if number > most.0 {
                    *most = (number, at);
                }
            }
        }
    }
    let mut asked = BTreeMap::<usize, HashSet<Ustr>>::new();
    for ((_, name, _), ends) in ends {
        for (_, at) in ends {
            asked.entry(at).or_default().insert(name);
        }
    }
    let Ok(database) = rbx_reflection_database::get() else {
        return Vec::new();
    };
    let refs = BytecodeModelImportRefs::default();
    let mut paths = crate::rbx::model::RbxDomPaths::new(dom);
    let rows = asked.into_iter().map(|(at, names)| {
        let (referent, instance) = instances[at];
        let class = instance.class.as_str();
        let properties = names.into_iter().filter_map(|name| {
            // Values stand by the name a place saves them with, or a project's.
            let descriptor =
                rbx_canonical_property_descriptor_for_serialized_name(database, class, &name)
                    .or_else(|| rbx_property_descriptor(database, class, &name))?;
            let as_declared = matches!(
                &descriptor.kind,
                PropertyKind::Canonical {
                    serialization: PropertySerialization::Serializes
                        | PropertySerialization::SerializesAs(_)
                }
            );
            let value = instance.properties.get(&name).filter(|_| as_declared)?;
            let value = rbx_variant_to_settings_json(value, Some(descriptor), database, &refs)?;
            Some((descriptor.name.to_string(), value))
        });
        let (path_segments, path_ordinals) = paths.parts(referent);
        EditorPropertyChange {
            service: path_segments.first().cloned().unwrap_or_default(),
            settings_id: settings_ids.get(&referent).cloned(),
            path_segments,
            path_ordinals,
            class_name: class.to_string(),
            properties: properties.collect(),
            extremes: true,
            ..Default::default()
        }
    });
    rows.filter(|row| !row.is_empty()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::types::{Vector3, Vector3int16};

    /// Of many new parts Studio is asked for those with the smallest and the
    /// largest numbers alone, by the names a project gives their values.
    #[test]
    fn the_outermost_values_of_new_instances_are_asked_for() {
        for name in ["size", "Size"] {
            asks_for_the_outermost(name);
        }
    }

    fn asks_for_the_outermost(name: &str) {
        let part = |n: u8, size: Vector3| {
            RbxInstanceBuilder::new("Part")
                .with_name(format!("P{n}"))
                .with_property(name, size)
                .with_property("Transparency", 0.5_f32)
                .with_property("Anchored", true)
                .with_property("Odd", RbxVariant::Vector3int16(Vector3int16::new(1, 2, 3)))
        };
        let sizes = [(4.0, 1.0), (5000.0, 1.0), (6.0, 0.5), (7.0, 1.0)];
        let parts = (1..).zip(sizes);
        let parts = parts.map(|(n, (x, y))| part(n, Vector3::new(x, y, 1.0)));
        let light = RbxInstanceBuilder::new("PointLight").with_property("Range", 90.0_f32);
        let row = RbxInstanceBuilder::new("Folder")
            .with_name("Row")
            .with_children(parts)
            .with_child(light);
        let workspace = RbxInstanceBuilder::new("Workspace").with_child(row);
        let dom = RbxWeakDom::new(RbxInstanceBuilder::new("DataModel").with_child(workspace));
        let workspace = dom.get_by_ref(dom.root().children()[0]).unwrap();
        let row = workspace.children()[0];
        let first = dom.get_by_ref(row).unwrap().children()[0];
        let ids = HashMap::from([(first, "editor:7".to_string())]);

        let asked = extremes(&dom, [row].into_iter(), &ids);
        assert!(
            asked
                .iter()
                .all(|row| row.extremes && row.service == "Workspace")
        );
        let named = asked.iter().map(|row| {
            let size = row.properties.get("Size").map(|size| size["x"].clone());
            let mut names = row
                .properties
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>();
            names.sort_unstable();
            (row.path_segments[2..].join("."), names.join(" "), size)
        });
        let expected = [
            ("P1", "Size Transparency", Some(json!(4.0))),
            ("P2", "Size", Some(json!(5000.0))),
            ("P3", "Size", Some(json!(6.0))),
            ("PointLight", "Range", None),
        ];
        let expected = expected.map(|(at, names, size)| (at.to_string(), names.to_string(), size));
        assert_eq!(named.collect::<Vec<_>>(), expected);
        assert_eq!(asked[0].settings_id.as_deref(), Some("editor:7"));
    }
}
