use super::*;
use crate::snapshot::types::NativeSettingsProperty;
use crate::tests::support::{SimRng, run_seeds};

#[path = "captured_changed_sim.rs"]
mod changed;
#[path = "captured_limits_sim.rs"]
mod limits;

pub(crate) fn captured_state(document: &SettingsBytecode, native: bool) -> ServiceState {
    let mut children = vec![Vec::new(); document.instances.len()];
    let mut native_rows = Vec::new();
    let instances = document
        .instances
        .iter()
        .enumerate()
        .map(|(index, row)| {
            if let Some(parent) = row.parent_index {
                children[parent].push(index);
            }
            let mut properties = row.properties.clone();
            let native_values = if native {
                properties
                    .iter()
                    .filter_map(|(name, value)| {
                        if matches!(
                            name.as_str(),
                            "Source" | "Name" | "ClassName" | "Parent" | "RobloxLocked"
                        ) {
                            return None;
                        }
                        native_value(value).map(|value| {
                            crate::snapshot::types::NativeSettingsProperty {
                                name: name.as_str().into(),
                                value,
                            }
                        })
                    })
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            for property in &native_values {
                properties.remove(property.name.as_str());
            }
            native_rows.push(native_values);
            SnapshotInstance {
                name: row.name.clone(),
                class_name: row.class_name.as_str().into(),
                properties,
                attributes: row.attributes.clone(),
                transported_settings_id: Some(row.settings_id.clone()),
                instance_index: Some(index + 1),
                parent_index: row.parent_index.map(|index| index + 1),
                ..Default::default()
            }
        })
        .collect();
    ServiceState {
        instances,
        native_properties_by_instance: native.then_some(native_rows),
        children_by_index: children,
        source_in_subtree: vec![false; document.instances.len()],
        service_root_index: document
            .instances
            .iter()
            .position(|row| row.parent_index.is_none())
            .unwrap_or(0),
        class_defaults_by_class: HashMap::new(),
        properties_default_elided: true,
        dense_index_topology: true,
    }
}

fn native_value(value: &Value) -> Option<NativeSettingsValue> {
    match value {
        Value::Bool(value) => Some(NativeSettingsValue::Bool(*value)),
        Value::String(value) => Some(NativeSettingsValue::String(value.clone())),
        Value::Number(value) => value
            .as_i64()
            .map(NativeSettingsValue::Int)
            .or_else(|| value.as_f64().map(NativeSettingsValue::Float64)),
        Value::Object(fields) => match fields.get("_type")?.as_str()? {
            "UniqueId" => Some(NativeSettingsValue::UniqueId(
                fields.get("value")?.as_str()?.into(),
            )),
            // A payload the capture holds once for every instance that has it.
            "SharedString" | "BinaryString" => Some(NativeSettingsValue::Shared(
                std::sync::Arc::new(value.clone()),
            )),
            "Ref" => {
                settings_reference_index(fields.get("instanceIndex")?).map(NativeSettingsValue::Ref)
            }
            "EnumItem" => Some(NativeSettingsValue::Enum(
                fields.get("name")?.as_str()?.into(),
            )),
            "Vector2" => Some(NativeSettingsValue::Vector2(native_components(
                fields,
                ["x", "y"],
            )?)),
            "Vector3" => Some(NativeSettingsValue::Vector3(native_components(
                fields,
                ["x", "y", "z"],
            )?)),
            "UDim" => Some(NativeSettingsValue::UDim(native_components(
                fields,
                ["scale", "offset"],
            )?)),
            "UDim2" => Some(NativeSettingsValue::UDim2(native_components(
                fields,
                ["xScale", "xOffset", "yScale", "yOffset"],
            )?)),
            "Color3" => Some(NativeSettingsValue::Color3(native_components(
                fields,
                ["r", "g", "b"],
            )?)),
            "Rect" => Some(NativeSettingsValue::Rect(native_components(
                fields,
                ["minX", "minY", "maxX", "maxY"],
            )?)),
            "CFrame" => Some(NativeSettingsValue::CFrame(Box::new(
                cframe_component_bits(value).ok()?.map(f32::from_bits),
            ))),
            _ => None,
        },
        _ => None,
    }
}

fn native_components<const N: usize>(
    fields: &Map<String, Value>,
    names: [&str; N],
) -> Option<[f32; N]> {
    let mut values = [0_f32; N];
    for (index, name) in names.into_iter().enumerate() {
        values[index] = settings_number(fields.get(name)?)? as f32;
    }
    Some(values)
}

fn values(seed: u64) -> Vec<Value> {
    let mut rng = SimRng(seed);
    let mut values = vec![
        Value::Null,
        json!(false),
        json!(true),
        json!(i64::MIN),
        json!(u64::MAX),
        json!(-0.0),
        json!(1.125),
        json!(0.1),
        json!("Unicode \u{2603}\0"),
        json!([]),
        json!([1, -0.0, 0.125]),
        json!([0.1, 1e39]),
        json!([1, {"t":"numeric", "v":"inf"}, {"_type":"Float", "value":"nan"}]),
        json!([false, null, {"_type":"EnumItem", "name":"A"},
            {"_type":"EnumItem", "enumType":"FutureEnum", "name":"B"}]),
        json!({"_type":"EnumItem", "name":"Plastic", "enumType":"Material", "value":256}),
        json!({"_type":"EnumItem", "name":false}),
        json!({"_type":"BrickColor", "number":21, "discarded":true}),
        json!({"_type":"Font", "family":"asset://font", "weight":"Enum.FontWeight.Bold", "style":"Enum.FontStyle.Italic", "extra":12}),
        json!({"_type":"ColorSequence", "keypoints":[false, {}, {"time":0.5, "color":{"_type":"Color3", "r":1,"g":0.1,"b":0}, "extra":true}]}),
        json!({"_type":"NumberSequence", "keypoints":[false, {}, {"time":0.5, "value":2,"envelope":0.1, "extra":true}]}),
        json!({"_type":"NumberRange", "min":0,"max":5}),
        json!({"_type":"BinaryString", "base64":"AAEC"}),
        json!({"_type":"FutureType", "child":[null, {"_type":"EnumItem", "enumType":"FutureEnum", "name":"B"}]}),
        json!({"_type":"Ref", "instanceIndex":1}),
        json!({"Ref":{"instanceIndex":2}}),
        json!({"_type":"Ref", "settingsId":"unresolved", "pathSegments":["OtherService","A"], "pathOrdinals":[1,2]}),
        json!({"_type":"Ref"}),
        json!({"_type":"Float", "value":"-inf"}),
        json!({"_type":"Float64", "value":0.1}),
        json!({"_type":"Int64", "value":42}),
        json!({"EnumItem":{"enumType":"FutureEnum", "name":"B"}}),
        json!({"_type":"Ref", "debugId":"0_999"}),
        json!({"ColorSequence":{"keypoints":[]}}),
        json!({"NumberSequence":{"keypoints":[]}}),
        json!({"Font":{"family":"asset://font","weight":"Bold","style":"Italic"}}),
    ];
    for (kind, fields) in [
        ("Vector2", &["x", "y"][..]),
        ("Vector3", &["x", "y", "z"]),
        ("UDim", &["scale", "offset"]),
        ("UDim2", &["xScale", "xOffset", "yScale", "yOffset"]),
        ("Color3", &["r", "g", "b"]),
        ("Rect", &["minX", "minY", "maxX", "maxY"]),
    ] {
        let mut fields: Map<String, Value> = fields
            .iter()
            .enumerate()
            .map(|(index, name)| {
                let number = [
                    json!(1e39),
                    json!(-0.0),
                    json!(0.1),
                    json!({"t":"numeric", "v":"nan"}),
                ][(index + seed as usize) % 4]
                    .clone();
                ((*name).into(), number)
            })
            .collect();
        fields.insert("_type".into(), json!(kind));
        fields.insert("extra".into(), json!(rng.next()));
        let value = Value::Object(fields);
        values.push(json!({kind: value.clone()}));
        values.push(value);
    }
    values.push(
        json!({"_type":"CFrame", "components":[0.1,-0.0,1e39,1,0,0,0,1,0,0,0,1], "extra":true}),
    );
    values
}

fn native_values(seed: u64, count: usize) -> Vec<NativeSettingsValue> {
    let mut rng = SimRng(seed);
    let number = f32::from_bits(rng.next() as u32);
    vec![
        NativeSettingsValue::Bool(false),
        NativeSettingsValue::Bool(true),
        NativeSettingsValue::Int(rng.next() as i64),
        NativeSettingsValue::Float32(number),
        NativeSettingsValue::Float32(-0.0),
        NativeSettingsValue::Float32(f32::NAN),
        NativeSettingsValue::Float64(f64::from_bits(rng.next())),
        NativeSettingsValue::Float64(f64::NEG_INFINITY),
        NativeSettingsValue::Float64(0.1),
        NativeSettingsValue::String("text \u{2603}\0".into()),
        NativeSettingsValue::UniqueId(format!("{seed:032x}")),
        NativeSettingsValue::Enum("FutureEnum.Item".into()),
        NativeSettingsValue::Ref(rng.below(count)),
        NativeSettingsValue::Vector2([number, -0.0]),
        NativeSettingsValue::Vector3([0.1, number, f32::INFINITY]),
        NativeSettingsValue::UDim([number, 1.0]),
        NativeSettingsValue::UDim2([0.1, number, 0.0, -0.0]),
        NativeSettingsValue::Color3([0.1, number, f32::NEG_INFINITY]),
        NativeSettingsValue::Rect([0.1, number, 0.0, -0.0]),
        NativeSettingsValue::CFrame(Box::new([
            number, -0.0, 0.1, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0,
        ])),
    ]
}

fn generated_state(seed: u64, count: usize) -> ServiceState {
    let mut rng = SimRng(seed);
    let mut ids = (0..count)
        .map(|index| format!("debug:0_{}", index + 1))
        .collect::<Vec<_>>();
    rng.shuffle(&mut ids);
    let document = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: ids
            .into_iter()
            .enumerate()
            .map(|(index, id)| {
                let parent = (index + 1 < count).then(|| index + 1 + rng.below(count - index - 1));
                let mut row =
                    SettingsBytecodeInstance::new(id, "duplicate".into(), "Folder".into(), parent);
                row.properties.insert("UniqueId".into(), json!("duplicate"));
                row.properties.insert("Scalar".into(), json!(rng.next()));
                row.properties.insert(
                    "Target".into(),
                    json!({"_type":"Ref", "instanceIndex":1 + rng.below(count)}),
                );
                if index == 0 {
                    row.class_name = "Camera".into();
                }
                if index == 1 {
                    row.class_name = if seed.is_multiple_of(2) {
                        "Script"
                    } else {
                        "LocalScript"
                    }
                    .into();
                    row.properties.insert(
                        "RunContext".into(),
                        json!({"_type":"EnumItem", "name":"Server"}),
                    );
                }
                if index + 1 == count {
                    row.name = "Workspace".into();
                    row.class_name = "Workspace".into();
                    row.properties.insert(
                        "CurrentCamera".into(),
                        json!({"_type":"Ref", "instanceIndex":1}),
                    );
                    for (at, value) in values(seed).into_iter().enumerate() {
                        row.properties.insert(format!("Value{at}"), value.clone());
                        let attribute = value.is_boolean()
                            || value.is_number()
                            || value.is_string()
                            || value.as_object().is_some_and(|fields| {
                                !matches!(
                                    fields.get("_type").and_then(Value::as_str),
                                    Some("FutureType" | "Ref")
                                ) && !fields.contains_key("Ref")
                            });
                        if attribute {
                            row.attributes.insert(format!("Attribute{at}"), value);
                        }
                    }
                    for name in [
                        "Source",
                        "Name",
                        "ClassName",
                        "Parent",
                        "RobloxLocked",
                        "RunContext",
                        "name",
                        "parent",
                    ] {
                        row.properties
                            .insert(name.into(), json!("not a record field"));
                    }
                    for (name, value) in [
                        ("Archivable", json!(true)),
                        ("CharacterAutoLoads", json!(true)),
                        ("Sandboxed", json!(false)),
                        ("Default", json!(42)),
                    ] {
                        row.properties.insert(name.into(), value);
                    }
                }
                row
            })
            .collect(),
    };
    let mut state = captured_state(&document, false);
    state.class_defaults_by_class.insert(
        "Workspace".into(),
        Map::from_iter([("Default".into(), json!(42))]),
    );
    // Transported ids, debug ids and the fallback all have distinct precedence.
    for (index, row) in state.instances.iter_mut().enumerate() {
        if seed.is_multiple_of(4) {
            row.transported_settings_id = Some(format!("store:{index}"));
            continue;
        }
        match (index + seed as usize) % 5 {
            0 => row.transported_settings_id = Some(format!("editor:{index}")),
            1 => {
                row.transported_settings_id = None;
                row.debug_id = Some(format!("0_{}", count + index + 1));
            }
            2 => {
                row.transported_settings_id = Some(String::new());
                row.debug_id = Some(format!("0_0{index}"));
            }
            _ => {}
        }
    }
    if let Some(row) = state.instances.first_mut() {
        row.properties
            .insert("Attributes".into(), json!({"Raw": false}));
    }
    if let Some(debug_id) = state.instances.iter().find_map(|row| row.debug_id.clone()) {
        state.instances[state.service_root_index].properties.insert(
            "DebugTarget".into(),
            json!({"_type":"Ref","debugId":debug_id}),
        );
    }
    state
}

fn add_native_properties(state: &mut ServiceState, seed: u64) {
    let count = state.instances.len();
    if count == 0 {
        state.native_properties_by_instance = Some(Vec::new());
        return;
    }
    let mut rows = vec![Vec::new(); count];
    let row = &mut rows[state.service_root_index];
    row.extend(
        native_values(seed, count)
            .into_iter()
            .enumerate()
            .map(|(at, value)| NativeSettingsProperty {
                name: format!("Native{at}").into(),
                value,
            }),
    );
    for (name, value) in [
        ("Scalar", NativeSettingsValue::String("JSON wins".into())),
        ("Name", NativeSettingsValue::String("record wins".into())),
        ("RunContext", NativeSettingsValue::Int(1)),
        ("Mixed", NativeSettingsValue::Bool(true)),
        (
            "Mixed",
            NativeSettingsValue::String("higher kind wins".into()),
        ),
    ] {
        row.push(NativeSettingsProperty {
            name: name.into(),
            value,
        });
    }
    if count > 1 {
        state.instances[1].properties.remove("RunContext");
        rows[1].push(NativeSettingsProperty {
            name: "RunContext".into(),
            value: NativeSettingsValue::Enum("Server".into()),
        });
    }
    state.native_properties_by_instance = Some(rows);
}

fn oracle(state: &ServiceState, pools: &[rayon::ThreadPool]) -> Result<bool, String> {
    let expected = pools[0].install(|| {
        encode_service_settings_binary(state).and_then(|bytes| decode_settings_bytecode(&bytes))
    });
    for pool in pools {
        let actual = pool.install(|| settings_bytecode_from_service_state(state));
        match (&expected, actual) {
            (Ok(expected), Ok(actual)) => {
                if !crate::settings::codec_sim::same_document(expected, &actual) {
                    let differing = expected
                        .instances
                        .iter()
                        .zip(&actual.instances)
                        .position(|(left, right)| left != right);
                    return Err(format!("captured conversion differs at row {differing:?}"));
                }
                let output = |document| {
                    encode_settings_bytecode(document).map_err(|error| format!("{error:#}"))
                };
                if output(expected) != output(&actual) {
                    return Err("captured conversion changed encoded bytes".into());
                }
                // The digest is the same on every pool, and says of the
                // viewport camera what the document says.
                let digest = |pool: &rayon::ThreadPool| {
                    pool.install(|| pulled_digest_from_service_state(state))
                        .map(|pulled| (pulled.digest, pulled.viewport_camera_lacks_enum_types))
                        .map_err(|error| format!("{error:#}"))
                };
                let pulled = digest(pool);
                if pulled != digest(&pools[0]) {
                    return Err("captured digest differs between pools".into());
                }
                if pulled.is_ok_and(|(_, lacks)| {
                    lacks != crate::settings::equivalence::viewport_camera_lacks_enum_types(&actual)
                }) {
                    return Err("captured digest differs from its document on the camera".into());
                }
            }
            (Err(expected), Err(actual)) => {
                if format!("{expected:#}") != format!("{actual:#}") {
                    return Err(format!(
                        "captured conversion error differs: {expected:#} vs {actual:#}"
                    ));
                }
            }
            (Ok(_), Err(error)) => {
                return Err(format!(
                    "captured conversion rejected accepted state: {error:#}"
                ));
            }
            (Err(error), Ok(_)) => {
                return Err(format!(
                    "captured conversion accepted rejected state: {error:#}"
                ));
            }
        }
    }
    Ok(expected.is_ok())
}

fn sparse_indices(state: &mut ServiceState) {
    let sparse = |index: usize| index * 7 + 11;
    for row in &mut state.instances {
        row.instance_index = row.instance_index.map(sparse);
        row.parent_index = row.parent_index.map(sparse);
        visit_reference_objects_mut(&mut row.properties, |reference| {
            if let Some(index) = reference.get("instanceIndex").and_then(Value::as_u64) {
                reference.insert("instanceIndex".into(), json!(sparse(index as usize)));
            }
        });
    }
}

/// A Workspace state with a viewport camera, a spare camera and parts, with
/// every field of an instance and of the state in use.
fn digested_state(native: bool) -> ServiceState {
    let instance = |id: &str, class: &str, parent| {
        SettingsBytecodeInstance::new(id.into(), id.into(), class.into(), parent)
    };
    let mut root = instance("Workspace", "Workspace", None);
    root.properties.insert(
        "CurrentCamera".into(),
        json!({"_type": "Ref", "instanceIndex": 2}),
    );
    let mut camera = instance("Camera", "Camera", Some(0));
    camera.properties.insert("FieldOfView".into(), json!(70.0));
    let mut spare = instance("Spare", "Camera", Some(0));
    spare.properties.insert("FieldOfView".into(), json!(70.0));
    let mut part = instance("Part", "Part", Some(0));
    part.properties.insert("Transparency".into(), json!(0.5));
    part.attributes.insert("Level".into(), json!(1));
    let mut state = captured_state(
        &SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![root, camera, spare, part],
        },
        native,
    );
    for (index, row) in state.instances.iter_mut().enumerate() {
        row.path = format!("Workspace/{index}");
        row.path_segments = vec!["Workspace".into(), index.to_string()];
        row.source_key = Some(format!("source{index}"));
        row.parent_path = Some("Workspace".into());
        row.debug_id = Some(format!("0_{}", index + 1));
        row.parent_debug_id = Some("0_1".into());
        row.instance_id = Some(format!("instance{index}"));
        row.parent_instance_id = Some("instance0".into());
    }
    state.class_defaults_by_class.insert(
        "Part".into(),
        Map::from_iter([("Anchored".into(), json!(false))]),
    );
    state
}

/// Every field of a captured state changes its digest, and of the cameras
/// only the viewport's values do not.
#[test]
fn a_captured_digest_follows_every_field_of_the_state() {
    type Edit = fn(&mut ServiceState);
    let edits: &[Edit] = &[
        |state| state.instances[3].path.push('x'),
        |state| state.instances[3].path_segments.push("x".into()),
        |state| state.instances[3].path_segments[1].push('x'),
        |state| state.instances[3].name.push('x'),
        |state| state.instances[3].class_name = "Folder".into(),
        |state| {
            state.instances[3]
                .properties
                .insert("Reflectance".into(), json!(0.25));
        },
        |state| state.instances[3].source_key = None,
        |state| state.instances[3].source_key = Some("other".into()),
        |state| state.instances[3].parent_path = None,
        |state| {
            state.instances[3]
                .attributes
                .insert("Level".into(), json!(2));
        },
        |state| state.instances[3].debug_id = Some("0_9".into()),
        |state| state.instances[3].parent_debug_id = None,
        |state| state.instances[3].transported_settings_id = Some("other".into()),
        |state| state.instances[3].instance_id = None,
        |state| state.instances[3].parent_instance_id = Some("other".into()),
        |state| state.instances[3].instance_index = None,
        |state| state.instances[3].parent_index = Some(3),
        |state| state.instances[1].name.push('x'),
        |state| {
            state.instances[2]
                .attributes
                .insert("Seen".into(), json!(true));
        },
        |state| state.children_by_index[0].push(3),
        |state| state.children_by_index.push(Vec::new()),
        |state| state.source_in_subtree[3] = !state.source_in_subtree[3],
        |state| state.service_root_index = 1,
        |state| {
            state
                .class_defaults_by_class
                .insert("Folder".into(), Map::new());
        },
        |state| {
            state.class_defaults_by_class.get_mut("Part").unwrap()["Anchored"] = json!(true);
        },
        |state| state.properties_default_elided = !state.properties_default_elided,
        |state| state.dense_index_topology = !state.dense_index_topology,
        |state| {
            state.instances.pop();
        },
    ];
    for native in [false, true] {
        let state = digested_state(native);
        let digest = |state: &ServiceState| captured::state_digest(state, Some(1));
        let unchanged = digest(&state);
        assert!(unchanged == digest(&state.clone()));
        for (index, edit) in edits.iter().enumerate() {
            let mut edited = state.clone();
            edit(&mut edited);
            assert!(
                digest(&edited) != unchanged,
                "edit {index} left the digest as it was (native={native})"
            );
        }
        let mut moved = state.clone();
        moved.instances[1]
            .properties
            .insert("FieldOfView".into(), json!(55.0));
        moved.instances[1]
            .attributes
            .insert("Seen".into(), json!(true));
        if let Some(rows) = &mut moved.native_properties_by_instance {
            rows[1].push(NativeSettingsProperty {
                name: "Focus".into(),
                value: NativeSettingsValue::Vector3([1.0, 2.0, 3.0]),
            });
        }
        assert!(digest(&moved) == unchanged, "native={native}");
        assert!(captured::state_digest(&moved, None) != captured::state_digest(&state, None));
        assert!(captured::state_digest(&state, None) != unchanged);
        assert!(
            pulled_digest_from_service_state(&state).unwrap().digest == unchanged,
            "the viewport camera is the one the root names (native={native})"
        );
    }
    let mut state = digested_state(false);
    let rows = vec![Vec::new(); state.instances.len()];
    let without = captured::state_digest(&state, Some(1));
    state.native_properties_by_instance = Some(rows.clone());
    let with_empty_rows = captured::state_digest(&state, Some(1));
    assert!(without != with_empty_rows);
    state
        .native_properties_by_instance
        .as_mut()
        .unwrap()
        .push(Vec::new());
    assert!(captured::state_digest(&state, Some(1)) != with_empty_rows);
}

/// A state says whether its own encoding is its document's: not with a label
/// scaled and not wrapped, an attribute in a wrapped form or one a store has
/// no form for, or a reference by an id or a path into its own service,
/// wherever such a value stands, the viewport camera included.
#[test]
fn a_state_the_two_encoders_write_apart_says_so() {
    type Edit = Box<dyn Fn(&mut ServiceState)>;
    let alike = |edit: &dyn Fn(&mut ServiceState)| {
        [false, true].map(|native| {
            let mut state = digested_state(native);
            edit(&mut state);
            pulled_digest_from_service_state(&state)
                .unwrap()
                .rows
                .encodes_as_its_document()
        })
    };
    assert_eq!(alike(&|_| {}), [true, true]);
    let property = |row: usize, name: &'static str, value: Value| {
        move |state: &mut ServiceState| {
            state.instances[row]
                .properties
                .insert(name.into(), value.clone());
        }
    };
    let attribute = |row: usize, value: Value| {
        move |state: &mut ServiceState| {
            state.instances[row]
                .attributes
                .insert("Look".into(), value.clone());
        }
    };
    let apart: Vec<Edit> = vec![
        Box::new(property(3, "TextScaled", json!(true))),
        Box::new(|state| {
            state.instances[3]
                .properties
                .insert("TextScaled".into(), json!(true));
            state.instances[3]
                .properties
                .insert("TextWrapped".into(), json!(false));
        }),
        Box::new(attribute(3, json!({"BrickColor": 21}))),
        Box::new(attribute(1, json!({"BrickColor": 21}))),
        Box::new(attribute(
            3,
            json!({"family": "a", "weight": 400, "style": "Normal"}),
        )),
        Box::new(attribute(3, json!([1, 2]))),
        Box::new(property(
            3,
            "Target",
            json!({"_type": "Ref", "settingsId": "Part"}),
        )),
        Box::new(property(
            3,
            "Target",
            json!({"_type": "Ref", "referent": "Part"}),
        )),
        Box::new(property(
            3,
            "Target",
            json!({"_type": "Ref", "pathSegments": ["Workspace", "Part"]}),
        )),
        Box::new(property(
            3,
            "Nested",
            json!({"list": [{"Ref": {"instanceIndex": 2}}]}),
        )),
        Box::new(property(3, "Attributes", json!({"Raw": false}))),
    ];
    for (index, edit) in apart.iter().enumerate() {
        assert_eq!(alike(edit.as_ref()), [false, false], "edit {index}");
    }
    let still: Vec<Edit> = vec![
        Box::new(|state| {
            state.instances[3]
                .properties
                .insert("TextScaled".into(), json!(true));
            state.instances[3]
                .properties
                .insert("TextWrapped".into(), json!(true));
        }),
        Box::new(attribute(3, json!({"_type": "BrickColor", "number": 21}))),
        Box::new(attribute(3, json!("text"))),
        Box::new(property(
            3,
            "Target",
            json!({"_type": "Ref", "instanceIndex": 2}),
        )),
        Box::new(property(
            3,
            "Target",
            json!({"_type": "Ref", "pathSegments": ["Lighting", "Sun"], "pathOrdinals": [1, 1]}),
        )),
    ];
    for (index, edit) in still.iter().enumerate() {
        assert_eq!(alike(edit.as_ref()), [true, true], "edit {index}");
    }
    // The typed values of a capture count like the others.
    let mut state = digested_state(true);
    state.native_properties_by_instance.as_mut().unwrap()[3].push(NativeSettingsProperty {
        name: "TextScaled".into(),
        value: NativeSettingsValue::Bool(true),
    });
    let pulled = |state: &ServiceState| {
        pulled_digest_from_service_state(state)
            .unwrap()
            .rows
            .encodes_as_its_document()
    };
    assert!(!pulled(&state));
    state.native_properties_by_instance.as_mut().unwrap()[3].push(NativeSettingsProperty {
        name: "TextWrapped".into(),
        value: NativeSettingsValue::Bool(true),
    });
    assert!(pulled(&state));
}

/// Two captured states with one digest give one document: whatever an edit
/// changes in the document changes the digest.
#[test]
fn captured_states_with_one_digest_give_one_document() {
    let seen = std::sync::atomic::AtomicUsize::new(0);
    run_seeds(96, |seed, _| {
        let mut rng = SimRng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let mut state = generated_state(seed, 8 + seed as usize % 24);
        if seed % 2 == 0 {
            add_native_properties(&mut state, seed);
        }
        state.properties_default_elided = seed % 3 != 0;
        state.dense_index_topology = seed % 5 != 0;
        if !state.dense_index_topology {
            sparse_indices(&mut state);
        }
        for _ in 0..6 {
            let mut edited = state.clone();
            let at = rng.below(edited.instances.len());
            match rng.below(9) {
                0 => {
                    edited.instances[at]
                        .properties
                        .insert("Scalar".into(), json!(rng.next()));
                }
                1 => {
                    edited.instances[at]
                        .attributes
                        .insert("Edited".into(), json!(rng.below(4)));
                }
                2 => edited.instances[at].name.push('x'),
                3 => edited.instances[at].class_name = "Part".into(),
                4 => {
                    edited.instances[at].properties.remove("Scalar");
                }
                5 => {
                    let count = edited.instances.len();
                    edited.instances[at].properties.insert(
                        "Target".into(),
                        json!({"_type":"Ref", "instanceIndex":1 + rng.below(count)}),
                    );
                }
                6 => {
                    if let Some(row) = edited
                        .native_properties_by_instance
                        .as_mut()
                        .and_then(|rows| rows.get_mut(at))
                    {
                        match row.first_mut() {
                            Some(property) => {
                                property.value = NativeSettingsValue::Int(rng.next() as i64);
                            }
                            None => row.push(NativeSettingsProperty {
                                name: "Added".into(),
                                value: NativeSettingsValue::Bool(true),
                            }),
                        }
                    }
                }
                7 => {
                    edited.instances[at]
                        .properties
                        .insert("RobloxLocked".into(), json!(true));
                }
                _ => edited.properties_default_elided = !edited.properties_default_elided,
            }
            let documents = (
                settings_bytecode_from_service_state(&state),
                settings_bytecode_from_service_state(&edited),
            );
            let (Ok(mut before), Ok(mut after)) = documents else {
                continue;
            };
            // What the viewport camera holds is no part of the digest.
            for document in [&mut before, &mut after] {
                if let Some(camera) =
                    crate::settings::equivalence::workspace_current_camera_index(document)
                {
                    document.instances[camera].properties.clear();
                    document.instances[camera].attributes.clear();
                }
            }
            let digests = (
                pulled_digest_from_service_state(&state),
                pulled_digest_from_service_state(&edited),
            );
            let (Ok(left), Ok(right)) = digests else {
                return Err("a state with a document has no digest".into());
            };
            if !crate::settings::codec_sim::same_document(&before, &after) {
                seen.fetch_add(1, Ordering::Relaxed);
                if left.digest == right.digest {
                    return Err("two documents under one digest".into());
                }
            }
        }
        Ok(())
    });
    if std::env::var_os("RENIUM_SIM_SEED").is_none() {
        assert!(seen.load(Ordering::Relaxed) >= 96);
    }
}

#[test]
fn captured_documents_equal_encoding_then_decoding() {
    let pools = [1, 4, 64].map(|workers| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(workers)
            .build()
            .unwrap()
    });
    run_seeds(24, |seed, _| {
        for native in [false, true] {
            for elided in [false, true] {
                for dense in [false, true] {
                    let mut state = generated_state(seed, 8 + seed as usize % 24);
                    if native {
                        add_native_properties(&mut state, seed);
                    }
                    state.properties_default_elided = elided;
                    state.dense_index_topology = dense;
                    if !dense {
                        sparse_indices(&mut state);
                    }
                    if !oracle(&state, &pools)? {
                        let error = encode_service_settings_binary(&state)
                            .and_then(|bytes| decode_settings_bytecode(&bytes))
                            .unwrap_err();
                        return Err(format!(
                            "generated coverage state was rejected (native={native}, elided={elided}, dense={dense}): {error:#}"
                        ));
                    }
                }
            }
        }
        let input = crate::settings::codec_sim::captured_input(seed);
        let mut state = captured_state(&input, seed % 2 == 0);
        state.properties_default_elided = seed % 3 != 0;
        state.dense_index_topology = seed % 3 != 1;
        oracle(&state, &pools)?;
        Ok(())
    });
}
