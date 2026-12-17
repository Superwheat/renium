use rbx_dom_weak::{types::Variant, InstanceBuilder, WeakDom};
use rbx_reflection::ReflectionDatabase;

use crate::{Deserializer, Serializer};

#[test]
fn legacy_camera_doubles_keep_their_values_when_reflection_requires_floats() {
    let mut tree = WeakDom::new(InstanceBuilder::new("DataModel"));
    for (name, size, stretch) in [("First", 300.0f64, 1.0f64), ("Second", 615.25, 1.5)] {
        tree.insert(
            tree.root_ref(),
            InstanceBuilder::new("Camera")
                .with_name(name)
                .with_property("OrthographicSize", size)
                .with_property("ViewStretch", stretch),
        );
    }
    // Reproduce files written before these properties were in the database.
    let old_database = ReflectionDatabase::new();
    let mut bytes = Vec::new();
    Serializer::new()
        .reflection_database(&old_database)
        .serialize(&mut bytes, &tree, tree.root().children())
        .unwrap();

    let decoded = Deserializer::new().deserialize(bytes.as_slice()).unwrap();
    let strict = Deserializer::new().strict_float_types(true);
    let error = strict
        .deserialize(bytes.as_slice())
        .unwrap_err()
        .to_string();
    assert!(error.contains("Camera.OrthographicSize"), "{}", error);
    assert!(
        error.contains("should be Float32, but it was Float64"),
        "{}",
        error
    );
    let flat_error = match strict.deserialize_flat(bytes.as_slice()) {
        Ok(_) => panic!("flat decoder silently normalized legacy float widths"),
        Err(error) => error.to_string(),
    };
    assert_eq!(error, flat_error);
    for (name, size, stretch) in [("First", 300.0f32, 1.0f32), ("Second", 615.25, 1.5)] {
        let camera = decoded
            .descendants()
            .find(|item| item.name == name)
            .unwrap();
        assert_eq!(
            camera.properties.get(&"OrthographicSize".into()),
            Some(&Variant::Float32(size)),
        );
        assert_eq!(
            camera.properties.get(&"ViewStretch".into()),
            Some(&Variant::Float32(stretch)),
        );
    }
}

#[test]
fn strict_width_checks_cover_filtered_and_nonserialized_float_properties() {
    // DiagonalFieldOfView is a known Float32 member that does not serialize;
    // an ordinary read drops it, so strict mode must check it beforehand.
    for (property, filtered) in [("DiagonalFieldOfView", false), ("OrthographicSize", true)] {
        let tree = WeakDom::new(
            InstanceBuilder::new("DataModel")
                .with_child(InstanceBuilder::new("Camera").with_property(property, 300.0f64)),
        );
        let old_database = ReflectionDatabase::new();
        let mut bytes = Vec::new();
        Serializer::new()
            .reflection_database(&old_database)
            .serialize(&mut bytes, &tree, tree.root().children())
            .unwrap();
        let strict = Deserializer::new().strict_float_types(true);
        let error = strict
            .deserialize(bytes.as_slice())
            .unwrap_err()
            .to_string();
        assert!(error.contains(&format!("Camera.{property}")), "{}", error);
        if filtered {
            let mut filter = std::collections::HashMap::new();
            filter.insert(
                "Camera".to_string(),
                std::iter::once("Name".to_string()).collect::<std::collections::HashSet<_>>(),
            );
            let filtered = Deserializer::new()
                .strict_float_types(true)
                .flat_property_filter(std::sync::Arc::new(filter));
            assert!(filtered.deserialize_flat(bytes.as_slice()).is_err());
        }
    }
}

#[test]
fn physical_properties_flagged_for_acoustics_alone_keep_the_values_they_carry() {
    use rbx_dom_weak::types::{CustomPhysicalProperties, PhysicalProperties};

    let custom = PhysicalProperties::Custom(CustomPhysicalProperties::new(
        1.25, 0.0, 0.0, 100.0, 1.0, 0.5,
    ));
    for (written, flag, read) in [
        (custom, 0b11, custom),
        (
            PhysicalProperties::Default,
            0b00,
            PhysicalProperties::Default,
        ),
    ] {
        let mut tree = WeakDom::new(InstanceBuilder::new("DataModel"));
        for value in [PhysicalProperties::Default, written] {
            tree.insert(
                tree.root_ref(),
                InstanceBuilder::new("Part").with_property("CustomPhysicalProperties", value),
            );
        }
        let mut bytes = Vec::new();
        Serializer::new()
            .compression_type(crate::serializer::CompressionType::None)
            .serialize(&mut bytes, &tree, tree.root().children())
            .unwrap();
        let marker = b"CustomPhysicalProperties\x19";
        let values = bytes
            .windows(marker.len())
            .position(|window| window == marker)
            .unwrap()
            + marker.len();
        assert_eq!(bytes[values..values + 2], [0b00, flag]);
        bytes[values + 1] = 0b10;

        let decoded = Deserializer::new().deserialize(bytes.as_slice()).unwrap();
        let values = decoded
            .root()
            .children()
            .iter()
            .map(|part| {
                decoded
                    .get_by_ref(*part)
                    .unwrap()
                    .properties
                    .get(&"CustomPhysicalProperties".into())
                    .cloned()
            })
            .collect::<Vec<_>>();
        assert_eq!(
            values,
            [
                Some(Variant::PhysicalProperties(PhysicalProperties::Default)),
                Some(Variant::PhysicalProperties(read)),
            ]
        );
    }
}

#[test]
fn compact_reader_preserves_signed_zero_in_direct_and_migrated_properties() {
    use rbx_dom_weak::types::UDim;

    let tree = WeakDom::new(
        InstanceBuilder::new("DataModel")
            .with_child(InstanceBuilder::new("NumberValue").with_property("Value", 0.0f64))
            .with_child(InstanceBuilder::new("NumberValue").with_property("Value", -0.0f64))
            .with_child(
                InstanceBuilder::new("UICorner").with_property("CornerRadius", UDim::new(-0.0, 8)),
            ),
    );
    let mut bytes = Vec::new();
    Serializer::new()
        .reflection_database(&ReflectionDatabase::new())
        .serialize(&mut bytes, &tree, tree.root().children())
        .unwrap();

    let flat = Deserializer::new()
        .elide_defaults(true)
        .deserialize_flat(bytes.as_slice())
        .unwrap();
    assert!(flat.instances[0].properties.is_empty());
    assert!(matches!(
        flat.instances[1].properties.as_slice(),
        [(_, Variant::Float64(value))] if value.to_bits() == (-0.0f64).to_bits()
    ));
    let corners = &flat.instances[2].properties;
    assert_eq!(corners.len(), 4);
    for (_, value) in corners {
        assert!(matches!(value, Variant::UDim(v) if v.scale.to_bits() == (-0.0f32).to_bits()));
    }
}
