use rbx_dom_weak::{
    types::{
        BrickColor, CFrame, Color3, Color3uint8, Content, Enum, Font, Ref, Region3, SharedString,
        UDim, Variant, Vector3,
    },
    InstanceBuilder, WeakDom,
};

use crate::{
    text_deserializer::DecodedModel, to_writer, CompressionType, Deserializer, Serializer,
};

#[test]
fn native_bindings_preserve_only_the_selected_identity() {
    use crate::{
        text_deserializer::{DecodedChunk, DecodedValues},
        InstanceBindingMode as Mode,
    };
    use std::collections::HashMap;
    let mut tree = WeakDom::new(InstanceBuilder::new("DataModel"));
    let workspace = tree.insert(tree.root_ref(), InstanceBuilder::new("Workspace"));
    let camera = tree.insert(
        workspace,
        InstanceBuilder::new("Camera")
            .with_name("Camera")
            .with_property("FieldOfView", 42.0f32),
    );
    let child = tree.insert(
        camera,
        InstanceBuilder::new("Folder").with_name("CameraChild"),
    );
    let other = tree.insert(
        workspace,
        InstanceBuilder::new("Camera")
            .with_name("Camera")
            .with_property("FieldOfView", 81.0f32),
    );
    tree.insert(
        workspace,
        InstanceBuilder::new("ObjectValue").with_property("Value", camera),
    );
    let refs = &[workspace];
    let mut normal = Vec::new();
    Serializer::new()
        .serialize(&mut normal, &tree, refs)
        .unwrap();
    let mut replace = Vec::new();
    Serializer::new()
        .serialize_with_bindings(
            &mut replace,
            &tree,
            refs,
            &HashMap::from([(camera, Mode::Replace), (other, Mode::Replace)]),
        )
        .unwrap();
    assert_eq!(
        normal, replace,
        "Identity binding must not alter ordinary bytes"
    );

    let mut payload = Vec::new();
    let bindings = Serializer::new()
        .serialize_with_bindings(
            &mut payload,
            &tree,
            refs,
            &HashMap::from([
                (camera, Mode::ReferenceOnly),
                (other, Mode::Replace),
                (child, Mode::Replace),
            ]),
        )
        .unwrap();
    let find = |id| {
        bindings
            .iter()
            .find(|binding| binding.referent == id)
            .unwrap()
    };
    assert_eq!((find(camera).ordinal, find(other).ordinal), (1, 0));
    assert_eq!(find(camera).class_count, 2);
    let camera_id = find(camera).binary_referent;
    let child_id = find(child).binary_referent;
    let decoded = DecodedModel::from_reader(payload.as_slice());
    assert_eq!(decoded.num_instances, 5);
    let camera_type = decoded
        .chunks
        .iter()
        .find_map(|chunk| match chunk {
            DecodedChunk::Inst {
                type_id, referents, ..
            } if referents.contains(&camera_id) => Some(*type_id),
            _ => None,
        })
        .unwrap();
    assert!(!decoded.chunks.iter().any(|chunk| matches!(chunk,
        DecodedChunk::Prop { type_id, .. } if *type_id == camera_type)));
    assert!(decoded.chunks.iter().any(|chunk| matches!(chunk,
        DecodedChunk::Prop { prop_name, values: Some(DecodedValues::Float32(values)), .. }
            if prop_name == "FieldOfView" && values == &[81.0])));
    assert!(decoded.chunks.iter().any(|chunk| matches!(chunk,
        DecodedChunk::Prop { prop_name, values: Some(DecodedValues::Ref(values)), .. }
            if prop_name == "Value" && values == &[camera_id])));
    let links = decoded
        .chunks
        .iter()
        .find_map(|chunk| match chunk {
            DecodedChunk::Prnt { links, .. } => Some(links),
            _ => None,
        })
        .unwrap();
    assert_eq!(links.len(), 4);
    assert!(!links.iter().any(|(id, _)| *id == camera_id));
    assert!(links.contains(&(child_id, camera_id)));

    let mut after = Vec::new();
    Serializer::new()
        .serialize(&mut after, &tree, refs)
        .unwrap();
    assert_eq!(normal, after, "Insertion must not mutate the source DOM");
    let mut invalid = Vec::new();
    assert!(Serializer::new()
        .serialize_with_bindings(
            &mut invalid,
            &tree,
            refs,
            &HashMap::from([(Ref::new(), Mode::Replace)])
        )
        .is_err());
    assert!(
        invalid.is_empty(),
        "Invalid bindings must fail before writing output"
    );
}

/// A basic test to make sure we can serialize the simplest instance: a Folder.
#[test]
fn just_folder() {
    let tree = WeakDom::new(InstanceBuilder::new("Folder"));
    let mut buffer = Vec::new();

    to_writer(&mut buffer, &tree, &[tree.root_ref()]).expect("failed to encode model");

    let decoded = DecodedModel::from_reader(buffer.as_slice());
    insta::assert_yaml_snapshot!(decoded);
}

/// Ensures that a tree containing some instances with a value and others
/// without will correctly fall back to (some) default value.
#[test]
fn partially_present() {
    let tree = WeakDom::new(InstanceBuilder::new("Folder").with_children(vec![
        // This instance's `Value` property should be preserved.
        InstanceBuilder::new("StringValue").with_property("Value", "Hello"),
        // This instance's `Value` property should be the empty string.
        InstanceBuilder::new("StringValue"),
    ]));

    let root_refs = tree.root().children();

    let mut buffer = Vec::new();
    to_writer(&mut buffer, &tree, root_refs).expect("failed to encode model");

    let decoded = DecodedModel::from_reader(buffer.as_slice());
    insta::assert_yaml_snapshot!(decoded);
}

/// Ensures that unknown properties get serialized on instances.
#[test]
fn unknown_property() {
    let tree =
        WeakDom::new(InstanceBuilder::new("Folder").with_property("WILL_NEVER_EXIST", "Hi, mom!"));

    let mut buffer = Vec::new();
    to_writer(&mut buffer, &tree, &[tree.root_ref()]).expect("failed to encode model");

    let decoded = DecodedModel::from_reader(buffer.as_slice());
    insta::assert_yaml_snapshot!(decoded);
}

/// Ensures that serializing a tree with an unimplemented property type returns
/// an error instead of panicking.
///
/// This test will need to be updated once we implement the type used here.
#[test]
fn unimplemented_type_known_property() {
    let tree = WeakDom::new(InstanceBuilder::new("UIListLayout").with_property(
        "Padding",
        Region3::new(Vector3::new(0.0, 0.0, 50.0), Vector3::new(0.0, 0.0, 50.0)),
    ));

    let mut buffer = Vec::new();
    let result = to_writer(&mut buffer, &tree, &[tree.root_ref()]);

    assert!(result.is_err());
}

/// Ensures that serializing a tree with an unimplemented property type AND an
/// unknown property descriptor returns an error instead of panicking.
///
/// Because rbx_binary has additional logic for falling back to values with no
/// known property descriptor, we should make sure that logic works.
///
/// This test will need to be updated once we implement the type used here.
#[test]
fn unimplemented_type_unknown_property() {
    let tree = WeakDom::new(InstanceBuilder::new("Folder").with_property(
        "WILL_NEVER_EXIST",
        Region3::new(Vector3::new(0.0, 0.0, 50.0), Vector3::new(0.0, 0.0, 50.0)),
    ));

    let mut buffer = Vec::new();
    let result = to_writer(&mut buffer, &tree, &[tree.root_ref()]);

    assert!(result.is_err());
}

/// Ensures that the serializer returns an error instead of panicking if we give
/// it an ID not present in the tree.
#[test]
fn unknown_id() {
    let tree = WeakDom::new(InstanceBuilder::new("Folder"));

    let mut buffer = Vec::new();
    let result = to_writer(&mut buffer, &tree, &[Ref::new()]);

    assert!(result.is_err());
}

#[test]
fn migrated_properties() {
    let tree = WeakDom::new(InstanceBuilder::new("Folder").with_children([
        InstanceBuilder::new("ScreenGui").with_property("ScreenInsets", Enum::from_u32(0)),
        InstanceBuilder::new("ScreenGui").with_property("IgnoreGuiInset", true),
        InstanceBuilder::new("Part").with_property("Color", Color3::new(1.0, 1.0, 1.0)),
        InstanceBuilder::new("Part").with_property("BrickColor", BrickColor::Alder),
        InstanceBuilder::new("Part").with_property("brickColor", BrickColor::Alder),
        InstanceBuilder::new("TextLabel").with_property("FontFace", Font::default()),
        InstanceBuilder::new("TextLabel").with_property("Font", Enum::from_u32(8)),
    ]));

    let mut buffer = Vec::new();

    to_writer(&mut buffer, &tree, &[tree.root_ref()]).expect("failed to encode model");

    let decoded = DecodedModel::from_reader(buffer.as_slice());
    insta::assert_yaml_snapshot!(decoded);
}

#[test]
fn one_to_many_migrated_properties() {
    let tree = WeakDom::new(
        InstanceBuilder::new("UICorner").with_property("CornerRadius", UDim::new(0.5, 12)),
    );

    let mut buffer = Vec::new();
    Serializer::new()
        .serialize(&mut buffer, &tree, &[tree.root_ref()])
        .expect("failed to encode model");

    let decoded = DecodedModel::from_reader(buffer.as_slice());
    insta::assert_yaml_snapshot!(decoded);
}

#[test]
fn one_to_many_migrated_properties_deserialize() {
    let tree = WeakDom::new(
        InstanceBuilder::new("UICorner").with_property("CornerRadius", UDim::new(0.5, 12)),
    );

    let mut buffer = Vec::new();
    Serializer::new()
        .serialize(&mut buffer, &tree, &[tree.root_ref()])
        .expect("failed to encode model");

    let decoded = Deserializer::new()
        .deserialize(buffer.as_slice())
        .expect("failed to decode model");

    let ui_corner = decoded
        .get_by_ref(decoded.root().children()[0])
        .expect("missing UICorner");
    let expected = Variant::UDim(UDim::new(0.5, 12));

    for property_name in [
        "BottomLeftRadius",
        "BottomRightRadius",
        "TopLeftRadius",
        "TopRightRadius",
    ] {
        assert_eq!(
            ui_corner.properties.get(&property_name.into()),
            Some(&expected),
            "{property_name} should receive the migrated CornerRadius value",
        );
    }
    assert!(!ui_corner.properties.contains_key(&"CornerRadius".into()));
}

#[test]
fn one_to_many_migrated_properties_preserve_explicit_targets() {
    let migrated = UDim::new(0.5, 12);
    let explicit = UDim::new(0.25, 4);
    let tree = WeakDom::new(
        InstanceBuilder::new("UICorner")
            .with_property("CornerRadius", migrated)
            .with_property("BottomLeftRadius", explicit),
    );

    let mut buffer = Vec::new();
    Serializer::new()
        .serialize(&mut buffer, &tree, &[tree.root_ref()])
        .expect("failed to encode model");

    let decoded = Deserializer::new()
        .deserialize(buffer.as_slice())
        .expect("failed to decode model");

    let ui_corner = decoded
        .get_by_ref(decoded.root().children()[0])
        .expect("missing UICorner");

    assert_eq!(
        ui_corner.properties.get(&"BottomLeftRadius".into()),
        Some(&Variant::UDim(explicit)),
    );

    for property_name in ["BottomRightRadius", "TopLeftRadius", "TopRightRadius"] {
        assert_eq!(
            ui_corner.properties.get(&property_name.into()),
            Some(&Variant::UDim(migrated)),
            "{property_name} should receive the migrated CornerRadius value",
        );
    }

    assert!(!ui_corner.properties.contains_key(&"CornerRadius".into()));
}

/// Ensures that only one name for each logical property is serialized to a
/// file. Here, we use BasePart.Size and BasePart.size, which alias and both
/// serialize to BasePart.size.
///
/// For fun, we also have a part with no size property at all. It should default
/// to (4.0, 1.2, 2.0), a relic of Roblox's distant past.
#[test]
fn logical_properties_basepart_size() {
    let tree = WeakDom::new(
        InstanceBuilder::new("Folder")
            .with_child(
                InstanceBuilder::new("Part").with_property("Size", Vector3::new(1.0, 2.0, 3.0)),
            )
            .with_child(
                InstanceBuilder::new("Part").with_property("size", Vector3::new(4.0, 5.0, 6.0)),
            )
            .with_child(InstanceBuilder::new("Part")),
    );

    let mut buffer = Vec::new();
    to_writer(&mut buffer, &tree, tree.root().children()).expect("failed to encode model");

    let decoded = DecodedModel::from_reader(buffer.as_slice());
    insta::assert_yaml_snapshot!(decoded);
}

/// Ensures that all valid combinations of color property names and
/// value types are properly handled.
#[test]
fn part_color() {
    let tree = WeakDom::new(
        InstanceBuilder::new("Folder")
            .with_child(
                InstanceBuilder::new("Part")
                    .with_property("Color3uint8", Color3::new(-0.25, 0.5, 1.2)),
            )
            .with_child(
                InstanceBuilder::new("Part")
                    .with_property("Color3uint8", Color3uint8::new(25, 86, 254)),
            )
            .with_child(
                InstanceBuilder::new("Part").with_property("Color", Color3::new(0.0, 0.5, 1.0)),
            )
            .with_child(
                InstanceBuilder::new("Part").with_property("Color", Color3uint8::new(1, 30, 100)),
            ),
    );

    let mut buf = Vec::new();
    let _ = to_writer(&mut buf, &tree, tree.root().children());

    let decoded = DecodedModel::from_reader(buf.as_slice());
    insta::assert_yaml_snapshot!(decoded);
}

#[test]
fn default_shared_string() {
    let mut tree = WeakDom::new(InstanceBuilder::new("Folder"));
    let ref_1 = tree.insert(
        tree.root_ref(),
        InstanceBuilder::new("Model").with_property(
            // This is the first SharedString property I saw in the database
            "ModelMeshData",
            SharedString::new(b"arbitrary string".to_vec()),
        ),
    );
    let ref_2 = tree.insert(tree.root_ref(), InstanceBuilder::new("Model"));

    let mut buf = Vec::new();
    let _ = to_writer(&mut buf, &tree, &[ref_1, ref_2]);

    let decoded = DecodedModel::from_reader(buf.as_slice());
    insta::assert_yaml_snapshot!(decoded);
}

#[test]
fn does_not_serialize() {
    let default_vector3 = Vector3::new(0.0, 0.0, 0.0);
    let default_cframe = CFrame::identity();

    let root = InstanceBuilder::new("Folder").with_children([
        InstanceBuilder::new("Motor6D").with_property("ChildName", String::new()),
        InstanceBuilder::new("FaceControls").with_property("RightCheekRaiser", 0.0f32),
        InstanceBuilder::new("Motor6D").with_property("ReplicateCurrentOffset6D", default_vector3),
        InstanceBuilder::new("GuiService").with_property("MenuIsOpen", false),
        InstanceBuilder::new("PVInstance").with_property("Origin", default_cframe),
        InstanceBuilder::new("Stats").with_property("RenderCPUFrameTime", 0.0f32),
        InstanceBuilder::new("VRService").with_property("VREnabled", false),
        InstanceBuilder::new("TorsionSpringConstraint").with_property("CurrentAngle", 0.0f32),
        InstanceBuilder::new("Lighting").with_property("ShadowColor", Color3::new(0.0, 0.0, 0.0)),
        InstanceBuilder::new("BasePart").with_property("ExtentsCFrame", default_cframe),
    ]);

    let tree = WeakDom::new(root);

    let mut buf = Vec::new();
    let _ = to_writer(&mut buf, &tree, tree.root().children());

    let decoded = DecodedModel::from_reader(buf.as_slice());
    insta::assert_yaml_snapshot!(decoded);
}

/// Studio reads the address of what only its session holds under a kind of its
/// own, and as nothing under the kind of an asset.
#[test]
fn content_of_a_session_keeps_its_kind() {
    let given = ["rbxassetid://1", "rbxruntime://RBX2"].map(Content::from_uri);
    let mut tree = WeakDom::new(InstanceBuilder::new("Folder"));
    for content in given.clone() {
        let decal = InstanceBuilder::new("Decal").with_property("TextureContent", content);
        tree.insert(tree.root_ref(), decal);
    }

    let mut buf = Vec::new();
    Serializer::new()
        .compression_type(CompressionType::None)
        .serialize(&mut buf, &tree, tree.root().children())
        .unwrap();
    let kinds = b"TextureContent\x22\0\0\0\0\0\0\x02\x06";
    assert!(buf.windows(kinds.len()).any(|bytes| bytes == kinds));

    let read = Deserializer::new().deserialize(buf.as_slice()).unwrap();
    let held = (read.root().children().iter())
        .map(|decal| &read.get_by_ref(*decal).unwrap().properties[&"TextureContent".into()]);
    assert!(held.eq(given.map(Variant::from).iter()));
}
