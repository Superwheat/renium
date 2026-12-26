use super::*;

fn plain_state(count: usize) -> ServiceState {
    ServiceState {
        instances: (0..count)
            .map(|index| SnapshotInstance {
                name: "node".into(),
                class_name: "Folder".into(),
                instance_index: Some(index + 1),
                parent_index: (index != 0).then_some(1),
                debug_id: Some(format!("0_{}", index + 1)),
                ..Default::default()
            })
            .collect(),
        native_properties_by_instance: None,
        children_by_index: vec![Vec::new(); count],
        source_in_subtree: vec![false; count],
        service_root_index: 0,
        class_defaults_by_class: HashMap::new(),
        properties_default_elided: true,
        dense_index_topology: true,
    }
}

fn pools() -> [rayon::ThreadPool; 3] {
    [1, 4, 64].map(|workers| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(workers)
            .build()
            .unwrap()
    })
}

#[test]
fn native_identities_keep_the_json_wire_format_and_conversion_limits() {
    let pools = pools();
    let ids = ["0".repeat(32), "0123456789abcdef0123456789abcdef".into()];
    let mut json_state = plain_state(ids.len());
    for (row, id) in json_state.instances.iter_mut().zip(&ids) {
        row.properties
            .insert("UniqueId".into(), json!({"_type": "UniqueId", "value": id}));
    }
    let expected = encode_service_settings_binary(&json_state).unwrap();
    let mut native = json_state.clone();
    native.native_properties_by_instance = Some(
        ids.into_iter()
            .map(|id| {
                vec![NativeSettingsProperty {
                    name: "UniqueId".into(),
                    value: NativeSettingsValue::UniqueId(id),
                }]
            })
            .collect(),
    );
    for row in &mut native.instances {
        row.properties.clear();
    }
    assert_eq!(encode_service_settings_binary(&native).unwrap(), expected);
    assert!(oracle(&native, &pools).unwrap());
    for elided in [false, true] {
        for state in [&mut native, &mut json_state] {
            state.properties_default_elided = elided;
            state.class_defaults_by_class.insert(
                "Folder".into(),
                Map::from_iter([(
                    "UniqueId".into(),
                    json!({"_type": "UniqueId", "value": "0".repeat(32)}),
                )]),
            );
        }
        assert_eq!(
            encode_service_settings_binary(&native).unwrap(),
            encode_service_settings_binary(&json_state).unwrap()
        );
        assert!(oracle(&native, &pools).unwrap());
    }
    // The reported JSON value still wins when both representations are present.
    native.instances[1]
        .properties
        .clone_from(&json_state.instances[0].properties);
    json_state.instances[1]
        .properties
        .clone_from(&native.instances[1].properties);
    assert_eq!(
        encode_service_settings_binary(&native).unwrap(),
        encode_service_settings_binary(&json_state).unwrap()
    );
    assert!(oracle(&native, &pools).unwrap());
}

fn rejected(state: &ServiceState, message: &str, pools: &[rayon::ThreadPool]) {
    let error = pools[0].install(|| {
        encode_service_settings_binary(state)
            .and_then(|bytes| decode_settings_bytecode(&bytes))
            .unwrap_err()
    });
    assert_eq!(format!("{error:#}"), message);
    assert!(!oracle(state, pools).unwrap());
}

#[test]
fn captured_conversion_takes_values_of_any_size_and_number() {
    let pools = [rayon::ThreadPoolBuilder::new().build().unwrap()];
    let mut state = plain_state(500_001);
    let properties = &mut state.instances[0].properties;
    properties.insert("Doubles".into(), Value::Array(vec![json!(0.1); 500_001]));
    properties.insert("Floats".into(), Value::Array(vec![json!(0.125); 500_001]));
    properties.insert(
        "Texts".into(),
        (0..500_001).map(|index| json!(index.to_string())).collect(),
    );
    properties.insert("String".into(), json!("x".repeat((32 << 20) + 1)));
    assert!(oracle(&state, &pools).unwrap());
}

#[test]
fn captured_conversion_preserves_hierarchy_and_value_errors() {
    let pools = pools();
    let mut state = plain_state(2);
    state.instances[1].parent_index = None;
    rejected(
        &state,
        "Settings bytecode must contain exactly one root, found 2",
        &pools,
    );
    let mut state = plain_state(MAX_SETTINGS_HIERARCHY_DEPTH + 1);
    for (index, row) in state.instances.iter_mut().enumerate().skip(1) {
        row.parent_index = Some(index);
    }
    rejected(
        &state,
        "Settings bytecode hierarchy exceeds safe depth of 512",
        &pools,
    );
    let mut state = plain_state(1);
    state.instances[0]
        .properties
        .insert("Vector".into(), json!({"_type":"Vector3", "x":1}));
    rejected(&state, "Expected numeric field y", &pools);
    state.instances[0].properties.clear();
    let mut value = json!(true);
    for _ in 0..MAX_SETTINGS_VALUE_DEPTH + 2 {
        value = json!([value]);
    }
    state.instances[0].properties.insert("Deep".into(), value);
    rejected(
        &state,
        "Settings bytecode value nesting exceeds safe depth of 128",
        &pools,
    );
}

#[test]
fn captured_conversion_keeps_raw_attributes_and_column_precedence() {
    let pools = pools();
    run_seeds(12, |seed, _| {
        let mut state = generated_state(seed, 4 + seed as usize % 8);
        for row in &mut state.instances {
            row.properties.remove("Attributes");
            row.attributes.clear();
        }
        let raw_values = [
            json!({"ColorSequence":{"keypoints":[]}}),
            json!({"ColorSequence":{"keypoints":[{"time":0.5,"color":[0.1,0.2,0.3]}]}}),
            json!({"NumberSequence":{"keypoints":[{"time":0.5,"value":1,"envelope":0.2}]}}),
            json!({"BrickColor":42}),
            json!({"Font":{"family":"asset://font","weight":"Bold","style":"Italic"}}),
            json!({"EnumItem":{"enumType":"FutureEnum","name":"Item"}}),
        ];
        for (index, value) in raw_values.into_iter().enumerate() {
            state.instances[0]
                .attributes
                .insert(format!("Raw{index}"), value);
        }
        add_native_properties(&mut state, seed);
        assert!(oracle(&state, &pools)?);
        state.instances[0].attributes.clear();
        state.instances[0]
            .properties
            .insert("Attributes".into(), json!({"Held": {"Bool":true}}));
        assert!(oracle(&state, &pools)?);
        let document = settings_bytecode_from_service_state(&state).unwrap();
        assert_eq!(
            document.instances[0].attributes.get("Held"),
            Some(&json!(true))
        );
        state.instances[0]
            .attributes
            .insert("Held".into(), json!(false));
        assert!(!oracle(&state, &pools)?);
        Ok(())
    });
}
