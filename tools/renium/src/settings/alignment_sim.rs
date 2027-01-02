use super::*;
use crate::tests::support::{settings_document, settings_instance};
use serde_json::json;

struct Rng(u64);

impl Rng {
    fn below(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 as usize % bound
    }
}

fn generated(seed: u64, count: usize) -> SettingsBytecode {
    let mut rng = Rng(seed);
    let mut root = settings_instance("root", "Workspace", "Workspace", None);
    root.properties.insert(
        "CurrentCamera".into(),
        json!({"_type": "Ref", "instanceIndex": 2}),
    );
    let camera = settings_instance("camera", "Camera", "Camera", Some(0));
    let mut instances = vec![root, camera];
    for index in 2..count {
        let id = match seed % 3 {
            0 => format!("debug:0_{index}"),
            1 => format!("{index:x}"),
            _ => format!("editor:{index}"),
        };
        let name = match rng.below(4) {
            0 => "duplicate".to_string(),
            1 => "".to_string(),
            _ => format!("child-{index}"),
        };
        let mut instance = settings_instance(&id, &name, "Part", Some(0));
        instance
            .properties
            .insert("Transparency".into(), json!(rng.below(8) as f64 / 8.0));
        instance.properties.insert(
            "UniqueId".into(),
            json!({"_type":"UniqueId", "value":format!("{:032x}", index + 1)}),
        );
        instance.properties.insert(
            "Nested".into(),
            json!({"array":[index, {"_type":"Ref", "instanceIndex":1 + rng.below(count)}]}),
        );
        instances.push(instance);
    }
    settings_document(instances)
}

/// A pull that holds both stores decoded answers what one that holds their
/// bytes answers.
fn documents_answer_like_bytes(reference: &[u8], observed: &[u8]) {
    let from_bytes = align_settings_bytes(reference, observed, true);
    let stored = reference;
    let from_documents = decode_settings_bytecode(reference).and_then(|reference| {
        align_pulled_settings_documents_to_reference(
            reference,
            decode_settings_bytecode(observed)?,
            &|| Ok(observed.to_vec()),
            std::time::Instant::now(),
            stored,
        )
        .map(|pulled| pulled.alignment)
    });
    match (from_bytes, from_documents) {
        (Ok(SettingsAlignment::Equivalent), Ok(SettingsAlignment::Equivalent)) => {}
        (Ok(SettingsAlignment::Changed(bytes)), Ok(SettingsAlignment::Changed(documents))) => {
            assert!(bytes == documents, "the two entries write different stores")
        }
        (Err(bytes), Err(documents)) => assert_eq!(bytes.to_string(), documents.to_string()),
        _ => panic!("the document entry answers differently"),
    }
}

fn same_result(reference: &[u8], observed: &[u8], keep_camera: bool) {
    if keep_camera {
        documents_answer_like_bytes(reference, observed);
    }
    let expected = align_settings_bytes_oracle(reference, observed, keep_camera);
    let actual = align_settings_bytes(reference, observed, keep_camera);
    match (expected, actual) {
        (Ok(SettingsAlignment::Equivalent), Ok(SettingsAlignment::Equivalent)) => {}
        (Ok(SettingsAlignment::Changed(expected)), Ok(SettingsAlignment::Changed(actual))) => {
            assert_eq!(expected, actual)
        }
        (Err(expected), Err(actual)) => assert_eq!(expected.to_string(), actual.to_string()),
        _ => panic!("alignment outcome differs"),
    }
}

#[test]
fn pulled_alignment_matches_eager_encoder_on_seeded_edits() {
    let (mut accepted, mut rejected) = (0, 0);
    for seed in 1..=20 {
        let count = if seed == 1 { 2_052 } else { 12 + seed as usize };
        let reference = generated(seed, count);
        let reference_bytes = encode_settings_bytecode(&reference).unwrap();
        for edit in 0..10 {
            let mut observed = reference.clone();
            match edit {
                0 => {}
                1 => {
                    observed.instances[1]
                        .properties
                        .insert("FieldOfView".into(), json!(55));
                }
                2 => {
                    observed.instances[0]
                        .properties
                        .insert("Gravity".into(), json!(197.25));
                }
                3 => {
                    observed.instances[2]
                        .properties
                        .insert("Transparency".into(), json!(0.375));
                }
                4 => {
                    let first = observed.instances[2].properties.remove("UniqueId").unwrap();
                    let second = observed.instances[3]
                        .properties
                        .insert("UniqueId".into(), first)
                        .unwrap();
                    observed.instances[2]
                        .properties
                        .insert("UniqueId".into(), second);
                }
                5 => {
                    observed.instances[2].name.push('x');
                }
                6 => {
                    observed.instances[3].parent_index = Some(2);
                }
                7 => {
                    for (index, instance) in observed.instances.iter_mut().enumerate() {
                        instance.settings_id = format!("debug:0_{}", index + count);
                    }
                    observed.instances[1]
                        .attributes
                        .insert("view".into(), json!(seed));
                }
                8 => {
                    observed.instances[2].properties.insert(
                        "External".into(),
                        json!({"_type":"Ref", "settingsId":"root", "pathSegments":["Lighting"]}),
                    );
                }
                _ => {
                    observed.instances[3].properties.insert(
                        "Enum".into(),
                        json!({"_type":"EnumItem", "name":"Plastic", "enumType":"Material"}),
                    );
                }
            }
            if identities_already_aligned(&reference, &observed, Placed::default()) {
                accepted += 1;
                let mut matched = observed.clone();
                assert!(align_settings_ids_by_matching(&reference, &mut matched));
                stabilize_settings_reference_ids(&mut matched);
                let mut expected = observed.clone();
                stabilize_settings_reference_ids(&mut expected);
                assert_eq!(matched, expected);
            } else {
                rejected += 1;
            }
            let observed = encode_settings_bytecode(&observed).unwrap();
            same_result(&reference_bytes, &observed, true);
            same_result(&reference_bytes, &observed, false);
        }
    }
    assert!(accepted > 50 && rejected > 50);
}

/// A store whose camera alone moved is unchanged to a pull, whatever else it
/// holds; one with another edit goes the way it went before.
#[test]
fn a_pull_whose_camera_alone_moved_is_unchanged_under_any_property_spelling() {
    for (class, fields) in [
        ("Part", json!({"Color":[1,0,0], "Color3uint8":[0,1,0]})),
        (
            "Model",
            json!({"WorldPivotData":{"_type":"CFrame", "components":[0,0,0,1,0,0,0,1,0,0,0,1]}}),
        ),
        ("Script", json!({"Disabled":true})),
        (
            "Shirt",
            json!({"ShirtTemplateContent":{"_type":"Content", "value":"rbxassetid://1"}}),
        ),
        (
            "Shirt",
            json!({"ShirtTemplate":"rbxassetid://2", "ShirtTemplateContent":"rbxassetid://1"}),
        ),
    ] {
        let mut reference = generated(3, 5);
        reference.instances[2].class_name = class.into();
        reference.instances[2].properties = fields.as_object().unwrap().clone();
        for edited in [false, true] {
            let mut observed = reference.clone();
            observed.instances[1]
                .properties
                .insert("FieldOfView".into(), json!(65));
            if edited {
                observed.instances[0]
                    .properties
                    .insert("Gravity".into(), json!(198));
                same_result(
                    &encode_settings_bytecode(&reference).unwrap(),
                    &encode_settings_bytecode(&observed).unwrap(),
                    true,
                );
            } else {
                assert!(matches!(
                    pulled(&reference, &observed),
                    SettingsAlignment::Equivalent
                ));
            }
        }
    }
}

fn align_settings_bytes_oracle(
    reference_bytes: &[u8],
    observed_bytes: &[u8],
    keep_viewport_camera: bool,
) -> Result<SettingsAlignment> {
    if reference_bytes == observed_bytes {
        return Ok(SettingsAlignment::Equivalent);
    }
    let cache_key = settings_alignment_cache_key(reference_bytes, observed_bytes);
    if cache_key.is_some_and(settings_alignment_is_cached) {
        return Ok(SettingsAlignment::Equivalent);
    }
    let (reference, observed) = if reference_bytes.len().saturating_add(observed_bytes.len())
        >= SETTINGS_PARALLEL_DECODE_MIN_BYTES
    {
        rayon::join(
            || decode_settings_bytecode(reference_bytes),
            || decode_settings_bytecode(observed_bytes),
        )
    } else {
        (
            decode_settings_bytecode(reference_bytes),
            decode_settings_bytecode(observed_bytes),
        )
    };
    let mut reference = reference?;
    let mut observed = observed?;
    // Taken before alignment rewrites either document.
    let viewport_camera = keep_viewport_camera
        .then(|| reference_viewport_camera(&reference))
        .flatten();
    let keep_camera = |observed: &mut SettingsBytecode| {
        viewport_camera
            .as_ref()
            .is_some_and(|camera| keep_reference_viewport_camera(camera, observed, true))
    };
    let topology_matches = settings_topology_matches(&reference, &observed);
    let positionally_equivalent = topology_matches
        && positional_values_equivalent(&reference, &observed, None, false, Placed::default());
    if positionally_equivalent {
        if document_adds_values(&reference, &observed) {
            if !align_settings_ids_oracle(&reference, &mut observed) {
                bail!("duplicate instance identity is ambiguous after comparing references");
            }
            keep_camera(&mut observed);
            let upgraded = encode_settings_bytecode(&observed)?;
            drop_settings_documents(reference, observed);
            return Ok(SettingsAlignment::Changed(upgraded));
        }
        if let Some(key) = cache_key {
            cache_settings_alignment(key);
        }
        drop_settings_documents(reference, observed);
        return Ok(SettingsAlignment::Equivalent);
    }
    let viewport_camera = viewport_camera.map(|camera| camera.naming_by_ids(&reference));
    let keep_camera = |observed: &mut SettingsBytecode| {
        viewport_camera
            .as_ref()
            .is_some_and(|camera| keep_reference_viewport_camera(camera, observed, true))
    };
    // A store whose instances stand where the reference's stand, under the
    // same ids, already carries the reference's identities: nothing is left
    // to align, and its own bytes are what the encoder writes for it again.
    // This is a pull after values changed in Studio, the common one.
    if topology_matches && identities_already_aligned_oracle(&reference, &observed) {
        rayon::join(
            || stabilize_settings_reference_ids(&mut reference),
            || stabilize_settings_reference_ids(&mut observed),
        );
        let camera_kept = keep_camera(&mut observed);
        let aligned = if camera_kept {
            encode_settings_bytecode(&observed)?
        } else {
            observed_bytes.to_vec()
        };
        return finish_settings_alignment_oracle(
            reference,
            observed,
            aligned,
            cache_key,
            camera_kept,
        );
    }
    match align_settings_ids_for_contiguous_structural_change(&mut reference, &mut observed) {
        ContiguousStructuralAlignment::Aligned { .. } => {
            let aligned = match keep_camera(&mut observed) {
                true => encode_settings_bytecode(&observed)?,
                false => encode_settings_bytecode_with_dense_references(&observed)?,
            };
            drop_settings_documents(reference, observed);
            return Ok(SettingsAlignment::Changed(aligned));
        }
        ContiguousStructuralAlignment::NotApplicable => {
            rayon::join(
                || stabilize_settings_reference_ids(&mut reference),
                || stabilize_settings_reference_ids(&mut observed),
            );
        }
    }
    if !align_settings_ids_oracle(&reference, &mut observed) {
        bail!("duplicate instance identity is ambiguous after comparing references");
    }
    let camera_kept = keep_camera(&mut observed);
    let aligned = encode_settings_bytecode(&observed)?;
    finish_settings_alignment_oracle(reference, observed, aligned, cache_key, camera_kept)
}

fn finish_settings_alignment_oracle(
    mut reference: SettingsBytecode,
    mut observed: SettingsBytecode,
    aligned: Vec<u8>,
    cache_key: Option<SettingsAlignmentCacheKey>,
    camera_kept: bool,
) -> Result<SettingsAlignment> {
    canonicalize_settings_property_names(&mut reference)?;
    canonicalize_settings_property_names(&mut observed)?;
    let result = if settings_documents_match(&reference, &observed, false)
        && !document_adds_values(&reference, &observed)
    {
        // The cache answers for the bytes alone, also to a caller that keeps
        // no camera: a pair that only matches with the camera kept stays out.
        if let Some(key) = cache_key.filter(|_| !camera_kept) {
            cache_settings_alignment(key);
        }
        SettingsAlignment::Equivalent
    } else {
        SettingsAlignment::Changed(aligned)
    };
    drop_settings_documents(reference, observed);
    Ok(result)
}

fn identities_already_aligned_oracle(
    reference: &SettingsBytecode,
    observed: &SettingsBytecode,
) -> bool {
    let mut seen = AHashSet::with_capacity(reference.instances.len());
    reference.instances.len() == observed.instances.len()
        && reference
            .instances
            .iter()
            .zip(&observed.instances)
            .all(|(reference, observed)| {
                reference.settings_id == observed.settings_id
                    && is_store_identity(&reference.settings_id)
                    && seen.insert(reference.settings_id.as_str())
            })
        && workspace_current_camera_index(reference) == workspace_current_camera_index(observed)
        && persistent_identities_follow_mapping(reference, observed, Some)
}

fn align_settings_ids_oracle(
    reference: &SettingsBytecode,
    observed: &mut SettingsBytecode,
) -> bool {
    if identities_already_aligned_oracle(reference, observed)
        && settings_topology_matches(reference, observed)
    {
        return true;
    }
    align_settings_ids_by_matching(reference, observed)
}

fn pulled(reference: &SettingsBytecode, observed: &SettingsBytecode) -> SettingsAlignment {
    let (reference, observed) = (
        encode_settings_bytecode(reference).unwrap(),
        encode_settings_bytecode(observed).unwrap(),
    );
    documents_answer_like_bytes(&reference, &observed);
    align_settings_bytes(&reference, &observed, true).unwrap()
}
