use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::rbx::encode::json_f64;
use crate::studio::bridge::BridgeServer;

const GENERATED_PROPERTIES: [&str; 5] = [
    "PhysicalConfigData",
    "UnscaledCofm",
    "UnscaledVolInertiaDiags",
    "UnscaledVolInertiaOffDiags",
    "UnscaledVolume",
];

// Cooking changes these serialized fields without corresponding Changed signals.
// Adopt only fields not explicitly changed in the requested saved state.
pub(crate) fn generated_properties(
    before: &crate::settings::bytecode::SettingsBytecodeInstance,
    desired: &crate::settings::bytecode::SettingsBytecodeInstance,
) -> Vec<String> {
    use crate::settings::equivalence::reconciliation_property_values_equal as equal;
    if before.class_name != "MeshPart"
        || desired.class_name != "MeshPart"
        || equal(
            "MeshPart",
            "CollisionFidelity",
            before.properties.get("CollisionFidelity"),
            desired.properties.get("CollisionFidelity"),
        )
    {
        return Vec::new();
    }
    // Studio makes the default hull itself of a mesh that holds none.
    let fidelity = desired.properties.get("CollisionFidelity");
    if fidelity.is_none_or(|fidelity| fidelity["name"] == "Default")
        && (GENERATED_PROPERTIES.iter()).all(|name| !desired.properties.contains_key(*name))
    {
        return Vec::new();
    }
    // The hull compares by its fidelity elsewhere, so a saved state that
    // supplies new hull bytes must keep them: only byte-identical hulls are
    // engine-generated here.
    GENERATED_PROPERTIES
        .into_iter()
        .filter(|name| {
            if *name == "PhysicalConfigData" {
                return before.properties.get(*name) == desired.properties.get(*name);
            }
            equal(
                "MeshPart",
                name,
                before.properties.get(*name),
                desired.properties.get(*name),
            )
        })
        .map(str::to_string)
        .collect()
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GeometryReadback {
    pub(crate) service: String,
    pub(crate) settings_id: String,
    pub(crate) path_segments: Vec<String>,
    pub(crate) path_ordinals: Vec<usize>,
    pub(crate) properties: Vec<String>,
}

pub(crate) fn capture_generated(
    bridge: &BridgeServer,
    changes: &mut super::types::EditorChangeSet,
    src_root: &std::path::Path,
    transaction_id: Option<&str>,
) -> Result<()> {
    if changes.geometry_readbacks.is_empty() {
        return Ok(());
    }
    let transaction_id = transaction_id.context("Mesh readback requires an active transaction")?;
    let runtime =
        bridge.cached_bridge_info_for_target(crate::studio::bridge::BridgeTarget::Edit)?;
    let mut services = std::collections::BTreeMap::<String, Vec<GeometryReadback>>::new();
    for target in std::mem::take(&mut changes.geometry_readbacks) {
        services
            .entry(target.service.clone())
            .or_default()
            .push(target);
    }
    for (service, targets) in services {
        let path = crate::system::files::service_settings_path(&src_root.join(&service));
        changes.edit_store_values(path.clone(), &path, |document, read| {
            let by_id = document
                .instances
                .iter()
                .enumerate()
                .map(|(index, instance)| (instance.settings_id.as_str(), index))
                .collect::<std::collections::HashMap<_, _>>();
            let targets = targets
                .into_iter()
                .map(|target| {
                    let index = *by_id
                        .get(target.settings_id.as_str())
                        .context("Mesh identity disappeared during sync")?;
                    ensure!(
                        document.instances[index].class_name == "MeshPart",
                        "Mesh identity changed class"
                    );
                    Ok((index, target))
                })
                .collect::<Result<Vec<_>>>()?;
            drop(by_id);
            let (rows, targets): (Vec<_>, Vec<_>) = targets.into_iter().unzip();
            read(document, &rows)?;
            let read = read_meshes(bridge, &runtime.runtime_id, transaction_id, &targets)?;
            let meshes = read.iter().flat_map(|meshes| {
                let roots = meshes.root().children().iter();
                roots.filter_map(|mesh| meshes.get_by_ref(*mesh))
            });
            for ((index, target), mesh) in rows.iter().zip(&targets).zip(meshes) {
                merge_geometry_readback(
                    &mut document.instances[*index].properties,
                    &target.properties,
                    mesh,
                )?;
            }
            Ok(true)
        })?;
    }
    Ok(())
}

/// The meshes at `targets` as Studio has them, in their order.
fn read_meshes(
    bridge: &BridgeServer,
    runtime_id: &str,
    transaction_id: &str,
    targets: &[GeometryReadback],
) -> Result<Vec<rbx_dom_weak::WeakDom>> {
    let many = bridge.takes_many_at_once();
    let requests = targets.chunks(if many { targets.len().max(1) } else { 1 });
    let meshes = requests.map(|targets| {
        let asked = match targets {
            [target] if !many => serde_json::json!(target),
            targets => serde_json::json!(targets),
        };
        let state = bridge.call_for_runtime_with_timeout(
            "getEditorTransactionState",
            serde_json::json!({"transactionId": transaction_id, "meshGeometry": asked}),
            crate::studio::bridge::BridgeTarget::Edit,
            runtime_id,
            Some(crate::studio::native::field_batch::NATIVE_LIMIT),
        )?;
        let encoded = state["meshGeometry"]
            .as_str()
            .context("Studio omitted mesh geometry readback")?;
        let bytes = base64::decode(encoded).context("Invalid mesh geometry encoding")?;
        let meshes = rbx_binary::from_reader(std::io::Cursor::new(bytes))
            .context("Invalid mesh geometry snapshot")?;
        ensure!(
            meshes.root().children().len() == targets.len(),
            "Mesh geometry snapshot must contain every mesh"
        );
        Ok(meshes)
    });
    meshes.collect()
}

fn merge_geometry_readback(
    properties: &mut Map<String, Value>,
    names: &[String],
    mesh: &rbx_dom_weak::Instance,
) -> Result<()> {
    use crate::rbx::{
        decode::rbx_variant_to_settings_json, encode::rbx_model_property_descriptor,
        model::BytecodeModelImportRefs,
    };
    ensure!(
        mesh.class.as_str() == "MeshPart" && mesh.children().is_empty(),
        "Unexpected mesh geometry snapshot contents"
    );
    let database = rbx_reflection_database::get()?;
    for name in names {
        ensure!(
            GENERATED_PROPERTIES.contains(&name.as_str()),
            "Unsupported generated mesh property"
        );
        if let Some(value) = mesh.properties.get(&name.as_str().into()) {
            let value = rbx_variant_to_settings_json(
                value,
                rbx_model_property_descriptor(database, "MeshPart", name),
                database,
                &BytecodeModelImportRefs::default(),
            )
            .with_context(|| format!("Could not decode generated mesh {name}"))?;
            properties.insert(name.clone(), value);
        } else {
            properties.remove(name);
        }
    }
    Ok(())
}

pub(crate) fn is_mesh_geometry_property(class: &str, name: &str) -> bool {
    class == "MeshPart" && crate::settings::equivalence::SHAPE_MEASURES.contains(&name)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GeometryWrite {
    class_name: String,
    path_segments: Vec<String>,
    path_ordinals: Vec<usize>,
    name: String,
    value: Value,
}

/// Whether `value` is what the engine has of a part without a mesh, where there
/// is nothing to set. It is no number there until the place is saved and opened
/// again, and tiny ones from then on.
pub(crate) fn is_unmeasured(value: &Value) -> bool {
    let is_nan = |value| json_f64(value).is_some_and(f64::is_nan);
    is_nan(value) || ["x", "y", "z"].iter().any(|axis| is_nan(&value[axis]))
}

impl GeometryWrite {
    fn text(&self) -> Result<String> {
        ensure!(
            is_mesh_geometry_property(&self.class_name, &self.name),
            "Unsupported native mesh property"
        );
        ensure!(
            self.path_segments.len() > 1
                && self.path_segments.len() == self.path_ordinals.len()
                && self.path_ordinals.iter().all(|ordinal| *ordinal > 0),
            "Invalid mesh geometry path"
        );
        let held = || {
            format!(
                "{}.{} holds {}",
                self.path_segments.join("."),
                self.name,
                self.value
            )
        };
        let number = |value: &Value| -> Result<f64> {
            let number = value
                .as_f64()
                .with_context(|| format!("Mesh geometry requires numeric values: {}", held()))?;
            ensure!(
                number.is_finite() && (number as f32).is_finite(),
                "Mesh geometry value is outside the finite Float32 range: {}",
                held()
            );
            Ok(number)
        };
        if self.name == "UnscaledVolume" {
            return Ok(number(&self.value)?.to_string());
        }
        ensure!(
            self.value["_type"] == "Vector3",
            "Mesh geometry requires a Vector3: {}",
            held()
        );
        Ok(format!(
            "{}, {}, {}",
            number(&self.value["x"])?,
            number(&self.value["y"])?,
            number(&self.value["z"])?
        ))
    }
}

pub(crate) fn apply(
    bridge: &BridgeServer,
    summary: &mut Map<String, Value>,
    transaction_id: Option<&str>,
) -> Result<()> {
    let Some(rows) = summary.remove("nativeGeometryWrites") else {
        return Ok(());
    };
    let mut writes: Vec<GeometryWrite> =
        serde_json::from_value(rows).context("Invalid mesh geometry writes from Studio")?;
    writes.retain(|write| !is_unmeasured(&write.value));
    if writes.is_empty() {
        return Ok(());
    }
    let transaction_id =
        transaction_id.context("Mesh geometry sync requires an active transaction")?;
    let texts = (writes.iter().map(GeometryWrite::text)).collect::<Result<Vec<_>>>()?;
    let state = bridge.call(
        "getEditorTransactionState",
        serde_json::json!({"transactionId": transaction_id}),
    )?;
    ensure!(
        matches!(state["state"].as_str(), Some("open" | "prepared")),
        "Mesh geometry transaction is no longer active"
    );
    write_all(bridge, &writes, &texts, state["historyRecording"].as_str())
}

fn write_all(
    bridge: &BridgeServer,
    writes: &[GeometryWrite],
    texts: &[String],
    recording: Option<&str>,
) -> Result<()> {
    use crate::studio::native::field_batch::{NativeField, NativePropertyPath};
    let paths = writes.iter().map(|write| NativePropertyPath {
        segments: &write.path_segments,
        ordinals: &write.path_ordinals,
    });
    let fields = writes.iter().zip(texts).enumerate();
    let fields = fields.map(|(target, (write, text))| NativeField {
        target,
        class: &write.class_name,
        property: &write.name,
        text: Some(text),
    });
    super::native_roots::set_native_fields(
        bridge,
        &paths.collect::<Vec<_>>(),
        &fields.collect::<Vec<_>>(),
        recording,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_plugin_of_an_older_renium_reads_one_mesh_at_a_time() {
        use rbx_dom_weak::{InstanceBuilder, WeakDom};
        let target = |name: &str| GeometryReadback {
            service: "Workspace".into(),
            settings_id: name.into(),
            path_segments: vec!["Workspace".into(), name.into()],
            path_ordinals: vec![1, 1],
            properties: Vec::new(),
        };
        let targets = ["One", "Two", "Three"].map(target);
        for (many_at_once, requests) in [
            (true, &[&["One", "Two", "Three"][..]][..]),
            (false, &[&["One"], &["Two"], &["Three"]]),
        ] {
            let answers = requests.iter().map(|names| {
                let meshes = names.iter();
                let meshes = meshes.map(|name| InstanceBuilder::new("MeshPart").with_name(*name));
                let dom = WeakDom::new(InstanceBuilder::new("DataModel").with_children(meshes));
                let mut bytes = Vec::new();
                rbx_binary::to_writer(&mut bytes, &dom, dom.root().children()).unwrap();
                let result = json!({"meshGeometry": base64::encode(bytes)});
                let answer = json!({"ok": true, "result": result});
                ("getEditorTransactionState", answer)
            });
            let (bridge, peer) = crate::editor::sync::transaction_recovery_tests::scripted_plugin(
                many_at_once,
                answers.collect(),
            );
            let read = read_meshes(&bridge, "transaction-recovery", "id", &targets).unwrap();
            let names = read.iter().flat_map(|dom| {
                let meshes = dom.root().children().iter();
                meshes.map(|mesh| dom.get_by_ref(*mesh).unwrap().name.as_str())
            });
            assert_eq!(names.collect::<Vec<_>>(), ["One", "Two", "Three"]);
            let asked = peer.join().unwrap();
            assert_eq!(asked[0]["meshGeometry"].is_array(), many_at_once);
        }
    }

    #[test]
    fn a_measure_that_mesh_data_cannot_hold_is_told_with_its_part_and_property() {
        let told = |name: &str, value: Value| {
            let write = GeometryWrite {
                class_name: "MeshPart".into(),
                path_segments: vec!["Workspace".into(), "Ship".into(), "Hull".into()],
                path_ordinals: vec![1, 1, 1],
                name: name.into(),
                value,
            };
            write.text().unwrap_err().to_string()
        };
        let vector = |x: Value| json!({"_type": "Vector3", "x": x, "y": 2.0, "z": 3.0});
        for (name, value, said) in [
            ("UnscaledVolume", json!("big"), "requires numeric values"),
            (
                "UnscaledVolume",
                json!(1e300),
                "outside the finite Float32 range",
            ),
            (
                "UnscaledCofm",
                vector(json!(null)),
                "requires numeric values",
            ),
            (
                "UnscaledCofm",
                vector(json!(1e39)),
                "outside the finite Float32 range",
            ),
            ("UnscaledCofm", json!(4), "requires a Vector3"),
        ] {
            let wrong = told(name, value.clone());
            let named = format!("Workspace.Ship.Hull.{name} holds {value}");
            assert!(wrong.contains(said) && wrong.contains(&named), "{wrong}");
        }
    }

    #[test]
    fn a_part_without_a_mesh_has_no_measures_to_set() {
        use crate::editor::native_roots::check_held;
        let float = |value: f64| crate::rbx::decode::json_number_f64(value);
        let vector = |x| json!({"_type": "Vector3", "x": float(x), "y": 2.0, "z": 3.0});
        for (name, value, held, unmeasured) in [
            ("UnscaledVolume", float(f64::NAN), "nan", true),
            ("UnscaledVolume", float(4.5), "4.5", false),
            ("UnscaledCofm", vector(f64::NAN), "nan, 2, 3", true),
            ("UnscaledCofm", vector(1.0), "1, 2, 3", false),
        ] {
            // Studio has tiny numbers for it once the place was opened again.
            for (text, holds) in [(held, true), ("7, 7, 7", unmeasured), ("1e-18", unmeasured)] {
                let checked = check_held("MeshPart", name, name, &value, text);
                assert_eq!(checked.is_ok(), holds, "{name} {text}");
            }
            let write = GeometryWrite {
                class_name: "MeshPart".into(),
                path_segments: vec!["Workspace".into(), "Part".into()],
                path_ordinals: vec![1, 1],
                name: name.into(),
                value,
            };
            assert_eq!(is_unmeasured(&write.value), unmeasured);
            assert_eq!(write.text().is_err(), unmeasured);
        }
    }

    #[test]
    fn collision_cooking_refreshes_only_unedited_geometry_fields() {
        use crate::settings::bytecode::SettingsBytecodeInstance;
        let before = SettingsBytecodeInstance {
            settings_id: "mesh".into(),
            name: "Mesh".into(),
            class_name: "MeshPart".into(),
            parent_index: Some(0),
            properties: Map::from_iter([("UnscaledVolume".into(), json!(7))]),
            attributes: Map::new(),
        };
        let mut desired = before.clone();
        assert!(generated_properties(&before, &desired).is_empty());
        desired.properties.insert(
            "CollisionFidelity".into(),
            json!({"_type":"EnumItem", "enumType":"CollisionFidelity", "name":"Hull"}),
        );
        assert_eq!(generated_properties(&before, &desired).len(), 5);
        desired.properties.insert("UnscaledVolume".into(), json!(9));
        let names = generated_properties(&before, &desired);
        assert_eq!(names.len(), 4);
        assert!(!names.iter().any(|name| name == "UnscaledVolume"));
        desired
            .properties
            .insert("PhysicalConfigData".into(), json!("explicit"));
        assert_eq!(generated_properties(&before, &desired).len(), 3);
        desired.class_name = "Part".into();
        assert!(generated_properties(&before, &desired).is_empty());
        // The default fidelity comes back to a mesh of the files without a hull.
        desired.class_name = "MeshPart".into();
        let fidelity = |name: &str| json!({"_type":"EnumItem", "name":name});
        let mut hull = before.clone();
        (hull.properties).insert("CollisionFidelity".into(), fidelity("Hull"));
        desired.properties = Map::from_iter([("CollisionFidelity".into(), fidelity("Default"))]);
        assert!(generated_properties(&hull, &desired).is_empty());
    }
}
