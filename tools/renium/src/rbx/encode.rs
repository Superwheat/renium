use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

use ahash::{AHashMap, AHashSet};
use anyhow::{Context, Result, anyhow, bail};
use rayon::prelude::*;
use rbx_dom_weak::types::{
    Attributes as RbxAttributes, Axes as RbxAxes, BinaryString as RbxBinaryString,
    BrickColor as RbxBrickColor, CFrame as RbxCFrame, Color3 as RbxColor3,
    Color3uint8 as RbxColor3uint8, ColorSequence as RbxColorSequence,
    ColorSequenceKeypoint as RbxColorSequenceKeypoint, Content as RbxContent,
    ContentId as RbxContentId, CustomPhysicalProperties as RbxCustomPhysicalProperties,
    Enum as RbxEnum, EnumItem as RbxEnumItem, Faces as RbxFaces, Font as RbxFont,
    FontStyle as RbxFontStyle, FontWeight as RbxFontWeight, MaterialColors as RbxMaterialColors,
    Matrix3 as RbxMatrix3, NetAssetRef as RbxNetAssetRef, NumberRange as RbxNumberRange,
    NumberSequence as RbxNumberSequence, NumberSequenceKeypoint as RbxNumberSequenceKeypoint,
    PhysicalProperties as RbxPhysicalProperties, Ray as RbxRay, Rect as RbxRect, Ref as RbxRef,
    Region3 as RbxRegion3, Region3int16 as RbxRegion3int16,
    SecurityCapabilities as RbxSecurityCapabilities, SharedString as RbxSharedString,
    Tags as RbxTags, UDim as RbxUDim, UDim2 as RbxUDim2, UniqueId as RbxUniqueId,
    Variant as RbxVariant, VariantType as RbxVariantType, Vector2 as RbxVector2,
    Vector2int16 as RbxVector2int16, Vector3 as RbxVector3, Vector3int16 as RbxVector3int16,
};
use rbx_dom_weak::{InstanceBuilder as RbxInstanceBuilder, WeakDom as RbxWeakDom};
use rbx_reflection::{
    ClassDescriptor as RbxClassDescriptor, DataType as RbxDataType,
    PropertyDescriptor as RbxPropertyDescriptor, PropertyKind as RbxPropertyKind,
    PropertySerialization as RbxPropertySerialization, ReflectionDatabase,
};
use serde_json::{Map, Value, json};

use crate::bytecode::edit::{
    instance_path_key, instance_path_parts_key, path_ordinals_from_value, path_segments_from_value,
};
use crate::bytecode::target::path_texts;
use crate::editor::sync::is_lua_source_class;
use crate::project::config::lent::{read_script, stands};
use crate::project::package_links::LinkCFrame;
use crate::rbx::decode::{
    json_number_f64, nonfinite_float_from_json, rbx_attributes_to_settings_map,
    rbx_reflection_class_is_a, rbx_variant_to_persisted_settings_json,
};
use crate::rbx::given::{Reads, given_text, names_constructor, with_line_breaks};
use crate::rbx::model::{
    BytecodeExportClassMetadata, BytecodeExportMetadata, BytecodeExportPropertyMetadata,
    BytecodeModelExportRefs, BytecodeModelImportRefs,
};
use crate::roblox::classes::newer_list;
use crate::roblox::schema::{
    AXIS_NAMES, FACE_NAMES, MESH_INITIAL_SIZE_PROPERTY, MESH_SIZE_TRANSPORT_PROPERTY,
};
use crate::settings::EXTERNAL_SOURCE_MARKER;
use crate::settings::bytecode::{
    RawBlockValue, SettingsBytecode, SettingsBytecodeInstance, settings_reference_index,
    strict_reference_path,
};
use crate::settings::equivalence::{
    is_engine_managed_attribute, lacks_mesh_volume, legacy_property_migration,
    migrate_legacy_property,
};

#[cfg(test)]
#[path = "geometry_tests.rs"]
pub(super) mod geometry_tests;

#[derive(Default)]
pub(crate) struct BytecodeRbxBuildOptions<'a> {
    pub omitted_properties: Option<&'a mut HashSet<String>>,
    pub source_path: Option<&'a Path>,
    pub virtual_files: Option<&'a crate::editor::types::VirtualStageFiles>,
    pub omitted_properties_by_class: Option<&'a mut HashMap<String, HashSet<String>>>,
    pub logical_omitted_properties: Option<&'a mut HashMap<rbx_dom_weak::Ustr, RbxVariant>>,
    pub unresolved_reference_properties: Option<&'a mut HashSet<rbx_dom_weak::Ustr>>,
    pub outside_references: Option<&'a mut Vec<OutsideReference>>,
    pub skip_source: bool,
}

/// A reference that names no exported instance, left out of what was built.
pub(crate) struct OutsideReference {
    pub(crate) owner: RbxRef,
    pub(crate) property: rbx_dom_weak::Ustr,
    pub(crate) content: bool,
    pub(crate) path: Option<(Vec<String>, Vec<usize>)>,
    /// The row of the owner in its store, and of what the reference names if
    /// it names one.
    pub(crate) row: usize,
    pub(crate) to_row: Option<usize>,
    /// The property, after the owner's path once `name_outside_references`
    /// ran, and what the reference names.
    pub(crate) from: String,
    pub(crate) to: String,
}

impl OutsideReference {
    pub(crate) fn point_at(&self, target: RbxRef, dom: &mut RbxWeakDom) {
        let value = match self.content {
            true => RbxVariant::Content(RbxContent::from_referent(target)),
            false => RbxVariant::Ref(target),
        };
        if let Some(owner) = dom.get_by_ref_mut(self.owner) {
            owner.properties.insert(self.property, value);
        }
    }
}

/// Values detached from a prepared row. Structural metadata and reference
/// indexes remain available while each converted chunk releases these maps.
pub(crate) struct BytecodeRbxValues<'a> {
    pub(crate) properties: &'a Map<String, Value>,
    pub(crate) attributes: &'a Map<String, Value>,
    pub(crate) initial_size: Option<RbxVector3>,
}

pub(crate) struct BytecodeRbxEncoder<'a, 'db> {
    document: &'a SettingsBytecode,
    database: &'db ReflectionDatabase<'db>,
    metadata: &'a mut BytecodeExportMetadata<'a, 'db>,
    refs: &'a BytecodeModelExportRefs<'a>,
}

impl<'a, 'db> BytecodeRbxEncoder<'a, 'db> {
    pub fn new(
        document: &'a SettingsBytecode,
        database: &'db ReflectionDatabase<'db>,
        metadata: &'a mut BytecodeExportMetadata<'a, 'db>,
        refs: &'a BytecodeModelExportRefs<'a>,
    ) -> Self {
        Self {
            document,
            database,
            metadata,
            refs,
        }
    }

    pub fn build(
        &mut self,
        index: usize,
        options: BytecodeRbxBuildOptions<'_>,
    ) -> Result<RbxInstanceBuilder> {
        self.build_with_values(index, None, options)
    }

    pub(crate) fn build_with_values(
        &mut self,
        index: usize,
        values: Option<BytecodeRbxValues<'_>>,
        mut options: BytecodeRbxBuildOptions<'_>,
    ) -> Result<RbxInstanceBuilder> {
        let instance: &'a SettingsBytecodeInstance = &self.document.instances[index];
        let properties = values
            .as_ref()
            .map_or(&instance.properties, |values| values.properties);
        let attributes = values
            .as_ref()
            .map_or(&instance.attributes, |values| values.attributes);
        let referent = *self
            .refs
            .by_index
            .get(&index)
            .ok_or_else(|| anyhow::anyhow!("Missing export referent"))?;
        let class_metadata = self
            .metadata
            .entry(instance.class_name.as_str())
            .or_insert_with(|| BytecodeExportClassMetadata {
                name: rbx_dom_weak::Ustr::from(instance.class_name.as_str()),
                triangle_mesh_part: rbx_reflection_class_is_a(
                    self.database,
                    &instance.class_name,
                    "TriangleMeshPart",
                ),
                model: rbx_reflection_class_is_a(self.database, &instance.class_name, "Model"),
                decal: rbx_reflection_class_is_a(self.database, &instance.class_name, "Decal"),
                properties: AHashMap::new(),
            });
        let mut builder = RbxInstanceBuilder::with_referent_and_property_capacity(
            class_metadata.name,
            referent,
            properties.len() + usize::from(!attributes.is_empty()),
        )
        .with_name(instance.name.clone());
        let synthesized_initial_size = values.map_or_else(
            || {
                synthesized_mesh_initial_size_for_rbx_export_class(
                    self.document,
                    index,
                    class_metadata.triangle_mesh_part,
                )
            },
            |values| values.initial_size,
        );
        let decal = class_metadata.decal;
        let content_alias_pair = modern_content_uri_alias(&instance.class_name);
        let mut content_alias = ContentAliasState::default();

        for (name, value) in properties {
            let enabled = || properties.get("Enabled")?.as_bool();
            if saves_switch(
                &mut builder,
                self.database,
                &instance.class_name,
                name,
                enabled,
            ) {
                continue;
            }
            let property_metadata = class_metadata
                .properties
                .get(name.as_str())
                .copied()
                .unwrap_or_else(|| {
                    let serialized_name = if class_metadata.model && name == "WorldPivot" {
                        Some("WorldPivotData")
                    } else if class_metadata.decal && name == "ColorMapContent" {
                        Some("TextureContent")
                    } else {
                        None
                    };
                    let mut database = self.database;
                    let mut property =
                        rbx_property_descriptor(database, &instance.class_name, name);
                    if property.is_none()
                        && value.is_number()
                        && let Some(newer) = newer_list()
                    {
                        database = newer;
                        property = rbx_property_descriptor(database, &instance.class_name, name);
                    }
                    // Attribute maps (StyleRule.Properties) serialize under the
                    // canonical name; their binary alias is not a JSON target.
                    let descriptor = if matches!(
                        property.map(|property| &property.data_type),
                        Some(RbxDataType::Value(RbxVariantType::Attributes))
                    ) {
                        property
                    } else {
                        rbx_model_property_descriptor(
                            database,
                            &instance.class_name,
                            serialized_name.unwrap_or(name),
                        )
                    };
                    let metadata = BytecodeExportPropertyMetadata {
                        property,
                        descriptor,
                        serialized_name: rbx_dom_weak::Ustr::from(serialized_name.unwrap_or(name)),
                        logical: rbx_logical_property_name(database, &instance.class_name, name)
                            .filter(|logical| logical != name),
                        native_setter_property: class_metadata.triangle_mesh_part
                            && name == "CollisionFidelity",
                        skipped: model_property_value_is_skipped(&instance.class_name, name),
                    };
                    class_metadata.properties.insert(name.clone(), metadata);
                    metadata
                });
            let logical = property_metadata.logical;
            if property_metadata.skipped
                || logical.is_some_and(|logical| properties.contains_key(logical))
            {
                continue;
            }
            if synthesized_initial_size.is_some()
                && name.eq_ignore_ascii_case(MESH_INITIAL_SIZE_PROPERTY)
            {
                if let Some(logical) = options.logical_omitted_properties.as_deref_mut()
                    && let Some(variant) = json_to_rbx_property_variant(
                        value,
                        rbx_property_descriptor(self.database, &instance.class_name, name),
                        self.database,
                        self.refs,
                    )
                {
                    logical.insert(rbx_dom_weak::Ustr::from(name.as_str()), variant);
                }
                continue;
            }
            let unresolved_reference = unresolved_model_export_reference(value, self.refs)
                .with_context(|| {
                    format!(
                        "{} ({}) property {name} contains an invalid reference",
                        instance.name, instance.class_name
                    )
                })?;
            if let Some(reference) = unresolved_reference {
                let names = (name.as_str(), property_metadata.serialized_name);
                let content = holds_content(&property_metadata);
                let held = (referent, content);
                leave_reference_out(self.document, index, names, reference, held, &mut options)?;
                content_alias.note_present(content_alias_pair, names.1.as_str());
                continue;
            }
            let property = property_metadata.property;
            let serialized_name = property_metadata.serialized_name;
            let descriptor = property_metadata.descriptor;
            // A bare number for a member the reflection database does not know
            // (Camera.OrthographicSize before the database knew Studio 0.742)
            // has no type to write; a guessed type makes Studio refuse to open
            // the place, so the member is left out and named once in the log.
            let unknown_number = property.is_none() && descriptor.is_none() && value.is_number();
            let unsupported = property.is_some()
                && descriptor.is_none()
                && !property_metadata.native_setter_property
                || unknown_number;
            let compatibility_type = property
                .is_none()
                .then(|| compatibility_property_type(&instance.class_name, decal, name))
                .flatten();
            let variant = if let Some(target_type) = compatibility_type {
                json_to_rbx_variant_for_type(value, target_type, self.database, self.refs)
            } else if unsupported {
                None
            } else {
                json_to_rbx_property_variant(
                    value,
                    descriptor.or(property),
                    self.database,
                    self.refs,
                )
            };
            let Some(variant) = variant else {
                if unknown_number {
                    report_unknown_numeric_member(&instance.class_name, name);
                }
                if !unsupported && options.omitted_properties_by_class.is_none() {
                    bail!(
                        "{} ({}) property {name} holds a value a Roblox place cannot store; set it again with `rbx bs` or remove it with `--null`",
                        document_instance_path(self.document, index),
                        instance.class_name
                    );
                }
                let class_omission = options.omitted_properties_by_class.is_some()
                    && (unsupported && !unknown_number || options.omitted_properties.is_none());
                if !class_omission && let Some(omitted) = options.omitted_properties.as_deref_mut()
                {
                    omitted.insert(name.clone());
                }
                // A value-specific conversion failure belongs only to this
                // instance. Broadcasting it to its class would also request
                // fields that the payload already carries on other instances.
                if let Some(omitted) = options.omitted_properties_by_class.as_deref_mut()
                    && class_omission
                {
                    omitted
                        .entry(instance.class_name.clone())
                        .or_default()
                        .insert(name.clone());
                }
                if let Some(logical) = options.logical_omitted_properties.as_deref_mut()
                    && let Some(variant) =
                        json_to_rbx_property_variant(value, property, self.database, self.refs)
                {
                    logical.insert(rbx_dom_weak::Ustr::from(name.as_str()), variant);
                }
                continue;
            };
            content_alias.record(content_alias_pair, serialized_name.as_str(), &variant);
            builder.add_property(serialized_name, variant);
        }
        content_alias.apply(
            || document_instance_path(self.document, index),
            &mut builder,
            content_alias_pair,
        )?;

        add_format_flags(&mut builder, &instance.class_name, class_metadata.model);

        leave_mesh_to_load(
            &instance.class_name,
            |name| properties.contains_key(name),
            &mut options,
        );
        if let Some(initial_size) = synthesized_initial_size
            && !builder.has_property(MESH_INITIAL_SIZE_PROPERTY)
        {
            builder.add_property(
                MESH_INITIAL_SIZE_PROPERTY,
                RbxVariant::Vector3(initial_size),
            );
        }

        if is_lua_source_class(&instance.class_name) && !options.skip_source {
            builder.add_property(
                "Source",
                RbxVariant::String(studio_line_ends(bytecode_export_script_source_values(
                    instance,
                    properties,
                    options.source_path,
                    options.virtual_files,
                )?)),
            );
        }

        let mut attributes = json_attributes_to_rbx(attributes, self.database, self.refs)
            .with_context(|| {
                format!(
                    "{} ({}) attributes cannot be represented in a Roblox model",
                    document_instance_path(self.document, index),
                    instance.class_name
                )
            })?;
        if instance.class_name == "Lighting" {
            keep_lighting(&mut builder, &mut attributes);
        }
        if !attributes.is_empty() {
            builder.add_property("Attributes", RbxVariant::Attributes(attributes));
        }

        Ok(builder)
    }

    pub(crate) fn build_with_raw(
        &mut self,
        index: usize,
        raw_props: &[(&str, RawBlockValue<'_>)],
        raw_attrs: Option<&Map<String, Value>>,
        initial_size: Option<RbxVector3>,
        shared_cache: &mut AHashMap<usize, Option<RbxSharedString>>,
        mut options: BytecodeRbxBuildOptions<'_>,
    ) -> Result<RbxInstanceBuilder> {
        let instance: &'a SettingsBytecodeInstance = &self.document.instances[index];
        let referent = *self
            .refs
            .by_index
            .get(&index)
            .ok_or_else(|| anyhow::anyhow!("Missing export referent"))?;
        let class_metadata = self
            .metadata
            .entry(instance.class_name.as_str())
            .or_insert_with(|| BytecodeExportClassMetadata {
                name: rbx_dom_weak::Ustr::from(instance.class_name.as_str()),
                triangle_mesh_part: rbx_reflection_class_is_a(
                    self.database,
                    &instance.class_name,
                    "TriangleMeshPart",
                ),
                model: rbx_reflection_class_is_a(self.database, &instance.class_name, "Model"),
                decal: rbx_reflection_class_is_a(self.database, &instance.class_name, "Decal"),
                properties: AHashMap::new(),
            });
        let has_attrs = raw_attrs.is_some_and(|attrs| !attrs.is_empty());
        let mut builder = RbxInstanceBuilder::with_referent_and_property_capacity(
            class_metadata.name,
            referent,
            raw_props.len() + usize::from(has_attrs),
        )
        .with_name(instance.name.clone());
        let decal = class_metadata.decal;
        let content_alias_pair = modern_content_uri_alias(&instance.class_name);
        let mut content_alias = ContentAliasState::default();

        for (name, raw) in raw_props {
            let name = *name;
            let enabled = || {
                raw_props.iter().find_map(|prop| match prop {
                    ("Enabled", RawBlockValue::Bool(enabled)) => Some(*enabled),
                    _ => None,
                })
            };
            if saves_switch(
                &mut builder,
                self.database,
                &instance.class_name,
                name,
                enabled,
            ) {
                continue;
            }
            let property_metadata =
                class_metadata
                    .properties
                    .get(name)
                    .copied()
                    .unwrap_or_else(|| {
                        let serialized_name = if class_metadata.model && name == "WorldPivot" {
                            Some("WorldPivotData")
                        } else if class_metadata.decal && name == "ColorMapContent" {
                            Some("TextureContent")
                        } else {
                            None
                        };
                        let property =
                            rbx_property_descriptor(self.database, &instance.class_name, name);
                        let descriptor = if matches!(
                            property.map(|property| &property.data_type),
                            Some(RbxDataType::Value(RbxVariantType::Attributes))
                        ) {
                            property
                        } else {
                            rbx_model_property_descriptor(
                                self.database,
                                &instance.class_name,
                                serialized_name.unwrap_or(name),
                            )
                        };
                        let metadata = BytecodeExportPropertyMetadata {
                            property,
                            descriptor,
                            serialized_name: rbx_dom_weak::Ustr::from(
                                serialized_name.unwrap_or(name),
                            ),
                            logical: rbx_logical_property_name(
                                self.database,
                                &instance.class_name,
                                name,
                            )
                            .filter(|logical| *logical != name),
                            native_setter_property: class_metadata.triangle_mesh_part
                                && name == "CollisionFidelity",
                            skipped: model_property_value_is_skipped(&instance.class_name, name),
                        };
                        class_metadata.properties.insert(name.to_string(), metadata);
                        metadata
                    });
            let logical = property_metadata.logical;
            if property_metadata.skipped
                || logical.is_some_and(|logical| raw_props.iter().any(|(held, _)| *held == logical))
            {
                continue;
            }
            if initial_size.is_some() && name.eq_ignore_ascii_case(MESH_INITIAL_SIZE_PROPERTY) {
                if let Some(logical) = options.logical_omitted_properties.as_deref_mut()
                    && let Some(variant) = raw_to_rbx_property_variant(
                        raw,
                        rbx_property_descriptor(self.database, &instance.class_name, name),
                        self.database,
                        self.refs,
                        shared_cache,
                    )
                {
                    logical.insert(rbx_dom_weak::Ustr::from(name), variant);
                }
                continue;
            }
            let unresolved_reference = match raw {
                RawBlockValue::RefIndex(target) => {
                    if self.refs.by_index.contains_key(target) {
                        None
                    } else {
                        let json_val = raw.to_json();
                        unresolved_model_export_reference(&json_val, self.refs)
                            .with_context(|| {
                                format!(
                                    "{} ({}) property {name} contains an invalid reference",
                                    instance.name, instance.class_name
                                )
                            })?
                            .cloned()
                    }
                }
                RawBlockValue::Json(value) => unresolved_model_export_reference(value, self.refs)
                    .with_context(|| {
                        format!(
                            "{} ({}) property {name} contains an invalid reference",
                            instance.name, instance.class_name
                        )
                    })?
                    .cloned(),
                _ => None,
            };
            if let Some(reference) = unresolved_reference {
                let names = (name, property_metadata.serialized_name);
                let content = holds_content(&property_metadata);
                let held = (referent, content);
                leave_reference_out(self.document, index, names, &reference, held, &mut options)?;
                content_alias.note_present(content_alias_pair, names.1.as_str());
                continue;
            }
            let property = property_metadata.property;
            let serialized_name = property_metadata.serialized_name;
            let descriptor = property_metadata.descriptor;
            let unknown_number =
                property.is_none() && descriptor.is_none() && raw_value_is_json_number(raw);
            let unsupported = property.is_some()
                && descriptor.is_none()
                && !property_metadata.native_setter_property
                || unknown_number;
            let compatibility_type = property
                .is_none()
                .then(|| compatibility_property_type(&instance.class_name, decal, name))
                .flatten();
            let variant = if let Some(target_type) = compatibility_type {
                raw_to_rbx_variant_for_type(
                    raw,
                    target_type,
                    self.database,
                    self.refs,
                    shared_cache,
                )
            } else if unsupported {
                None
            } else {
                raw_to_rbx_property_variant(
                    raw,
                    descriptor.or(property),
                    self.database,
                    self.refs,
                    shared_cache,
                )
            };
            let Some(variant) = variant else {
                if unknown_number {
                    report_unknown_numeric_member(&instance.class_name, name);
                }
                if !unsupported && options.omitted_properties_by_class.is_none() {
                    bail!(
                        "{} ({}) property {name} holds a value a Roblox place cannot store; set it again with `rbx bs` or remove it with `--null`",
                        document_instance_path(self.document, index),
                        instance.class_name
                    );
                }
                let class_omission = options.omitted_properties_by_class.is_some()
                    && (unsupported && !unknown_number || options.omitted_properties.is_none());
                if !class_omission && let Some(omitted) = options.omitted_properties.as_deref_mut()
                {
                    omitted.insert(name.to_string());
                }
                if let Some(omitted) = options.omitted_properties_by_class.as_deref_mut()
                    && class_omission
                {
                    omitted
                        .entry(instance.class_name.clone())
                        .or_default()
                        .insert(name.to_string());
                }
                if let Some(logical) = options.logical_omitted_properties.as_deref_mut()
                    && let Some(variant) = raw_to_rbx_property_variant(
                        raw,
                        property,
                        self.database,
                        self.refs,
                        shared_cache,
                    )
                {
                    logical.insert(rbx_dom_weak::Ustr::from(name), variant);
                }
                continue;
            };
            content_alias.record(content_alias_pair, serialized_name.as_str(), &variant);
            builder.add_property(serialized_name, variant);
        }
        content_alias.apply(
            || document_instance_path(self.document, index),
            &mut builder,
            content_alias_pair,
        )?;

        add_format_flags(&mut builder, &instance.class_name, class_metadata.model);

        leave_mesh_to_load(
            &instance.class_name,
            |name| raw_props.iter().any(|(held, _)| *held == name),
            &mut options,
        );
        if let Some(initial_size) = initial_size
            && !builder.has_property(MESH_INITIAL_SIZE_PROPERTY)
        {
            builder.add_property(
                MESH_INITIAL_SIZE_PROPERTY,
                RbxVariant::Vector3(initial_size),
            );
        }

        if is_lua_source_class(&instance.class_name) && !options.skip_source {
            builder.add_property(
                "Source",
                RbxVariant::String(studio_line_ends(bytecode_export_script_source_raw(
                    instance,
                    raw_props,
                    options.source_path,
                    options.virtual_files,
                )?)),
            );
        }

        let mut attributes = if let Some(raw_attrs) = raw_attrs.filter(|a| !a.is_empty()) {
            json_attributes_to_rbx(raw_attrs, self.database, self.refs).with_context(|| {
                format!(
                    "{} ({}) attributes cannot be represented in a Roblox model",
                    document_instance_path(self.document, index),
                    instance.class_name
                )
            })?
        } else {
            RbxAttributes::new()
        };
        if instance.class_name == "Lighting" {
            keep_lighting(&mut builder, &mut attributes);
        }
        if !attributes.is_empty() {
            builder.add_property("Attributes", RbxVariant::Attributes(attributes));
        }

        Ok(builder)
    }
}

/// A part that names a mesh without the size of it gets its own size for that,
/// and the engine makes it a Box. One without the volume weighs nothing. Studio
/// loads such a mesh after the import.
fn leave_mesh_to_load(
    class_name: &str,
    has: impl Fn(&str) -> bool,
    options: &mut BytecodeRbxBuildOptions<'_>,
) {
    let mesh = ["MeshId", "MeshContent"];
    if (lacks_mesh_volume(class_name, &has)
        || class_name == "MeshPart"
            && !has(MESH_SIZE_TRANSPORT_PROPERTY)
            && mesh.into_iter().any(has))
        && let Some(omitted) = options.omitted_properties.as_deref_mut()
    {
        omitted.extend(mesh.map(String::from));
        omitted.insert("CollisionFidelity".into());
    }
}

/// Studio converts the lighting of a place it opens as one of an older
/// version, with another brightness and effects of its own. That is one
/// without a Technology, or a modern one without the mark of this conversion.
fn keep_lighting(builder: &mut RbxInstanceBuilder, attributes: &mut RbxAttributes) {
    if !builder.has_property("Technology") {
        builder.add_property("Technology", RbxVariant::Enum(RbxEnum::from_u32(5)));
    } else if !builder.has_property("LightingStyle")
        && !builder.has_property("PrioritizeLightingQuality")
    {
        return;
    }
    let marker = "RBX_LightingTechnologyUnifiedMigration";
    if attributes.get(marker).is_none() {
        attributes.insert(marker.to_string(), RbxVariant::Bool(true));
    }
}

/// The Lighting of a place whose files have none.
pub(crate) fn unconverted_lighting() -> RbxInstanceBuilder {
    let mut builder = RbxInstanceBuilder::new("Lighting");
    let mut attributes = RbxAttributes::new();
    keep_lighting(&mut builder, &mut attributes);
    builder.with_property("Attributes", RbxVariant::Attributes(attributes))
}

fn holds_content(metadata: &BytecodeExportPropertyMetadata<'_>) -> bool {
    (metadata.descriptor.or(metadata.property)).is_some_and(|descriptor| {
        matches!(
            descriptor.data_type,
            RbxDataType::Value(RbxVariantType::Content)
        )
    })
}

/// Notes a reference that names no exported instance for the caller that
/// takes such ones; for any other it is an error.
fn leave_reference_out(
    document: &SettingsBytecode,
    index: usize,
    (name, serialized_name): (&str, rbx_dom_weak::Ustr),
    reference: &Map<String, Value>,
    (owner, content): (RbxRef, bool),
    options: &mut BytecodeRbxBuildOptions<'_>,
) -> Result<()> {
    if let Some(properties) = options.unresolved_reference_properties.as_deref_mut() {
        properties.insert(rbx_dom_weak::Ustr::from(name));
        return Ok(());
    }
    let to = reference_target_label(document, reference);
    let Some(outside) = options.outside_references.as_deref_mut() else {
        bail!(
            "{} ({}) property {name} refers to {to}, which is not among the exported instances",
            document_instance_path(document, index),
            document.instances[index].class_name,
        );
    };
    outside.push(OutsideReference {
        owner,
        property: serialized_name,
        content,
        path: strict_reference_path(reference)?
            .map(|(segments, ordinals)| (segments, ordinals.unwrap_or_default())),
        row: index,
        to_row: reference_row(document, reference),
        from: name.to_string(),
        to,
    });
    Ok(())
}

fn raw_value_is_json_number(raw: &RawBlockValue<'_>) -> bool {
    match raw {
        RawBlockValue::I64(_) | RawBlockValue::U64(_) => true,
        RawBlockValue::F64(v) => v.is_finite(),
        RawBlockValue::F32(v) => v.is_finite(),
        RawBlockValue::Json(v) => v.is_number(),
        _ => false,
    }
}

fn raw_f64_to_i64(value: f64) -> Option<i64> {
    if !value.is_finite() {
        return None;
    }
    let truncated = value.trunc();
    ((truncated - value).abs() < f64::EPSILON).then_some(truncated as i64)
}

fn raw_f64_to_i32(value: f64) -> Option<i32> {
    raw_f64_to_i64(value).and_then(|v| i32::try_from(v).ok())
}

fn raw_cframe(c: [f32; 12]) -> RbxCFrame {
    RbxCFrame::new(
        RbxVector3::new(c[0], c[1], c[2]),
        RbxMatrix3::new(
            RbxVector3::new(c[3], c[4], c[5]),
            RbxVector3::new(c[6], c[7], c[8]),
            RbxVector3::new(c[9], c[10], c[11]),
        ),
    )
}

fn raw_shared_string(
    str_id: usize,
    b64: &str,
    shared_cache: &mut AHashMap<usize, Option<RbxSharedString>>,
) -> Option<RbxVariant> {
    let cached = shared_cache
        .entry(str_id)
        .or_insert_with(|| base64::decode(b64).ok().map(RbxSharedString::new));
    cached.clone().map(RbxVariant::SharedString)
}

fn raw_enum_variant(
    enum_name: Option<&str>,
    item_name: &str,
    database: &ReflectionDatabase<'_>,
) -> Option<RbxVariant> {
    let enum_name = enum_name.map(strip_enum_prefix);
    let tail = enum_tail(item_name);
    let numeric = tail
        .parse::<i64>()
        .ok()
        .and_then(|value| u32::try_from(value).ok());
    let value = numeric.or_else(|| enum_item_value_by_name(database, enum_name?, tail))?;
    if let Some(enum_name) = enum_name {
        Some(RbxVariant::EnumItem(RbxEnumItem {
            ty: enum_name.to_string(),
            value,
        }))
    } else {
        Some(RbxVariant::Enum(RbxEnum::from_u32(value)))
    }
}

fn raw_to_rbx_property_variant(
    raw: &RawBlockValue<'_>,
    descriptor: Option<&RbxPropertyDescriptor<'_>>,
    database: &ReflectionDatabase<'_>,
    refs: &BytecodeModelExportRefs,
    shared_cache: &mut AHashMap<usize, Option<RbxSharedString>>,
) -> Option<RbxVariant> {
    if matches!(raw, RawBlockValue::Null) {
        return matches!(
            descriptor.map(|descriptor| &descriptor.data_type),
            Some(RbxDataType::Value(RbxVariantType::OptionalCFrame))
        )
        .then_some(RbxVariant::OptionalCFrame(None));
    }
    match descriptor.map(|descriptor| &descriptor.data_type) {
        Some(RbxDataType::Enum(enum_name)) => match raw {
            RawBlockValue::EnumName(name) | RawBlockValue::Str(name) => {
                raw_enum_variant(Some(*enum_name), name, database)
            }
            RawBlockValue::NestedEnum(ty, name) => raw_enum_variant(Some(ty), name, database),
            RawBlockValue::I64(n) => u32::try_from(*n).ok().map(|value| {
                RbxVariant::EnumItem(RbxEnumItem {
                    ty: strip_enum_prefix(enum_name).to_string(),
                    value,
                })
            }),
            RawBlockValue::U64(n) => u32::try_from(*n).ok().map(|value| {
                RbxVariant::EnumItem(RbxEnumItem {
                    ty: strip_enum_prefix(enum_name).to_string(),
                    value,
                })
            }),
            _ => json_to_rbx_enum_variant(&raw.to_json(), Some(*enum_name), database),
        },
        Some(RbxDataType::Value(target_type)) => {
            raw_to_rbx_variant_for_type(raw, *target_type, database, refs, shared_cache)
        }
        Some(_) | None => match raw {
            RawBlockValue::I64(n) => Some(match i32::try_from(*n) {
                Ok(v) => RbxVariant::Int32(v),
                Err(_) => RbxVariant::Int64(*n),
            }),
            RawBlockValue::U64(n) => {
                let v = i64::try_from(*n).ok()?;
                Some(match i32::try_from(v) {
                    Ok(v) => RbxVariant::Int32(v),
                    Err(_) => RbxVariant::Int64(v),
                })
            }
            RawBlockValue::Bool(b) => Some(RbxVariant::Bool(*b)),
            RawBlockValue::F64(v) => Some(RbxVariant::Float64(*v)),
            RawBlockValue::F32(v) => Some(RbxVariant::Float64(f64::from(*v))),
            RawBlockValue::Str(s) => Some(RbxVariant::String((*s).to_string())),
            RawBlockValue::UniqueId(s) => s.parse().ok().map(RbxVariant::UniqueId),
            RawBlockValue::SharedString(id, b64) => raw_shared_string(*id, b64, shared_cache),
            _ => json_to_rbx_property_variant(&raw.to_json(), descriptor, database, refs),
        },
    }
}

fn raw_to_rbx_variant_for_type(
    raw: &RawBlockValue<'_>,
    target_type: RbxVariantType,
    database: &ReflectionDatabase<'_>,
    refs: &BytecodeModelExportRefs,
    shared_cache: &mut AHashMap<usize, Option<RbxSharedString>>,
) -> Option<RbxVariant> {
    match (target_type, raw) {
        (RbxVariantType::Bool, RawBlockValue::Bool(b)) => Some(RbxVariant::Bool(*b)),
        (RbxVariantType::Int32, RawBlockValue::I64(n)) => {
            i32::try_from(*n).ok().map(RbxVariant::Int32)
        }
        (RbxVariantType::Int32, RawBlockValue::U64(n)) => {
            i32::try_from(*n).ok().map(RbxVariant::Int32)
        }
        (RbxVariantType::Int32, RawBlockValue::F64(v)) => raw_f64_to_i32(*v).map(RbxVariant::Int32),
        (RbxVariantType::Int32, RawBlockValue::F32(v)) => {
            raw_f64_to_i32(f64::from(*v)).map(RbxVariant::Int32)
        }
        (RbxVariantType::Int64, RawBlockValue::I64(n)) => Some(RbxVariant::Int64(*n)),
        (RbxVariantType::Int64, RawBlockValue::U64(n)) => {
            i64::try_from(*n).ok().map(RbxVariant::Int64)
        }
        (RbxVariantType::Int64, RawBlockValue::F64(v)) => raw_f64_to_i64(*v).map(RbxVariant::Int64),
        (RbxVariantType::Int64, RawBlockValue::F32(v)) => {
            raw_f64_to_i64(f64::from(*v)).map(RbxVariant::Int64)
        }
        (RbxVariantType::Float32, RawBlockValue::F32(v)) => Some(RbxVariant::Float32(*v)),
        (RbxVariantType::Float32, RawBlockValue::F64(v)) => Some(RbxVariant::Float32(*v as f32)),
        (RbxVariantType::Float32, RawBlockValue::I64(n)) => Some(RbxVariant::Float32(*n as f32)),
        (RbxVariantType::Float32, RawBlockValue::U64(n)) => Some(RbxVariant::Float32(*n as f32)),
        (RbxVariantType::Float64, RawBlockValue::F64(v)) => Some(RbxVariant::Float64(*v)),
        (RbxVariantType::Float64, RawBlockValue::F32(v)) => {
            Some(RbxVariant::Float64(f64::from(*v)))
        }
        (RbxVariantType::Float64, RawBlockValue::I64(n)) => Some(RbxVariant::Float64(*n as f64)),
        (RbxVariantType::Float64, RawBlockValue::U64(n)) => Some(RbxVariant::Float64(*n as f64)),
        (RbxVariantType::String, RawBlockValue::Str(s)) => {
            Some(RbxVariant::String((*s).to_string()))
        }
        (RbxVariantType::BinaryString, RawBlockValue::Str(s)) => Some(RbxVariant::BinaryString(
            RbxBinaryString::from(s.as_bytes().to_vec()),
        )),
        (RbxVariantType::ContentId, RawBlockValue::Str(s)) => {
            Some(RbxVariant::ContentId(RbxContentId::from(*s)))
        }
        (RbxVariantType::Content, RawBlockValue::Str(s)) => {
            if s.is_empty() || s.eq_ignore_ascii_case("None") {
                Some(RbxVariant::Content(RbxContent::none()))
            } else {
                Some(RbxVariant::Content(RbxContent::from_uri(*s)))
            }
        }
        (RbxVariantType::Content, RawBlockValue::RefIndex(idx)) => Some(RbxVariant::Content(
            RbxContent::from_referent(refs.by_index.get(idx).copied().unwrap_or_else(RbxRef::none)),
        )),
        (RbxVariantType::Tags, RawBlockValue::Str(s)) => Some(RbxVariant::Tags(RbxTags::from(
            s.split('\0')
                .filter(|item| !item.is_empty())
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
        ))),
        (RbxVariantType::Ref, RawBlockValue::RefIndex(idx)) => Some(RbxVariant::Ref(
            refs.by_index.get(idx).copied().unwrap_or_else(RbxRef::none),
        )),
        (RbxVariantType::Vector2, RawBlockValue::Vector2(x, y)) => {
            Some(RbxVariant::Vector2(RbxVector2::new(*x, *y)))
        }
        (RbxVariantType::Vector3, RawBlockValue::Vector3(x, y, z)) => {
            Some(RbxVariant::Vector3(RbxVector3::new(*x, *y, *z)))
        }
        (RbxVariantType::UDim, RawBlockValue::UDim(s, o)) => {
            raw_f64_to_i32(f64::from(*o)).map(|o| RbxVariant::UDim(RbxUDim::new(*s, o)))
        }
        (RbxVariantType::UDim2, RawBlockValue::UDim2(xs, xo, ys, yo)) => {
            Some(RbxVariant::UDim2(RbxUDim2::new(
                RbxUDim::new(*xs, raw_f64_to_i32(f64::from(*xo))?),
                RbxUDim::new(*ys, raw_f64_to_i32(f64::from(*yo))?),
            )))
        }
        (RbxVariantType::Color3, RawBlockValue::Color3(r, g, b)) => {
            Some(RbxVariant::Color3(RbxColor3::new(*r, *g, *b)))
        }
        (RbxVariantType::Color3uint8, RawBlockValue::Color3(r, g, b)) => Some(
            RbxVariant::Color3uint8(RbxColor3uint8::from(RbxColor3::new(*r, *g, *b))),
        ),
        (RbxVariantType::BrickColor, RawBlockValue::I64(n)) => u16::try_from(*n)
            .ok()
            .and_then(RbxBrickColor::from_number)
            .map(RbxVariant::BrickColor),
        (RbxVariantType::BrickColor, RawBlockValue::U64(n)) => u16::try_from(*n)
            .ok()
            .and_then(RbxBrickColor::from_number)
            .map(RbxVariant::BrickColor),
        (RbxVariantType::BrickColor, RawBlockValue::Str(s)) => {
            RbxBrickColor::from_name(s).map(RbxVariant::BrickColor)
        }
        (RbxVariantType::CFrame, RawBlockValue::CFrame(c)) => {
            Some(RbxVariant::CFrame(raw_cframe(*c)))
        }
        (RbxVariantType::OptionalCFrame, RawBlockValue::Null) => {
            Some(RbxVariant::OptionalCFrame(None))
        }
        (RbxVariantType::OptionalCFrame, RawBlockValue::CFrame(c)) => {
            Some(RbxVariant::OptionalCFrame(Some(raw_cframe(*c))))
        }
        (RbxVariantType::Rect, RawBlockValue::Rect(a, b, c, d)) => Some(RbxVariant::Rect(
            RbxRect::new(RbxVector2::new(*a, *b), RbxVector2::new(*c, *d)),
        )),
        (RbxVariantType::Enum | RbxVariantType::EnumItem, RawBlockValue::NestedEnum(ty, name)) => {
            raw_enum_variant(Some(ty), name, database)
        }
        (RbxVariantType::UniqueId, RawBlockValue::UniqueId(s)) => {
            s.parse().ok().map(RbxVariant::UniqueId)
        }
        (RbxVariantType::SharedString, RawBlockValue::SharedString(id, b64)) => {
            raw_shared_string(*id, b64, shared_cache)
        }
        _ => json_to_rbx_variant_for_type(&raw.to_json(), target_type, database, refs),
    }
}

fn raw_vector3(raw: &RawBlockValue<'_>) -> Option<RbxVector3> {
    match raw {
        RawBlockValue::Vector3(x, y, z) => Some(RbxVector3::new(*x, *y, *z)),
        RawBlockValue::Json(v) => json_to_rbx_vector3(v),
        _ => None,
    }
}

/// Whether a part never got a mesh: Studio saves it without the size of one.
fn lacks_mesh(class_name: &str, holds: impl Fn(&str) -> bool) -> bool {
    class_name == "MeshPart" && !holds("MeshId") && !holds("MeshContent")
}

pub(crate) fn synthesized_mesh_initial_size_from_raw(
    class_name: &str,
    properties: &[(&str, RawBlockValue<'_>)],
    triangle_mesh_part: bool,
    ancestor_scale: impl FnOnce() -> Option<f32>,
) -> Option<RbxVector3> {
    if !triangle_mesh_part {
        return None;
    }
    let find = |a: &str, b: &str| {
        properties
            .iter()
            .find(|(k, _)| *k == a)
            .or_else(|| properties.iter().find(|(k, _)| *k == b))
            .map(|(_, v)| v)
    };
    if find(MESH_INITIAL_SIZE_PROPERTY, "initialSize")
        .and_then(raw_vector3)
        .is_some_and(|value| rbx_vector3_is_non_zero(&value))
    {
        return None;
    }
    if let Some(mesh_size) = find(MESH_SIZE_TRANSPORT_PROPERTY, "meshSize")
        .and_then(raw_vector3)
        .filter(rbx_vector3_is_non_zero)
    {
        return Some(mesh_size);
    }
    if lacks_mesh(class_name, |name| {
        properties.iter().any(|(k, _)| *k == name)
    }) {
        return None;
    }
    let size = find("Size", "size")
        .and_then(raw_vector3)
        .filter(rbx_vector3_is_non_zero)?;
    let scale = ancestor_scale().unwrap_or(1.0);
    if scale.is_finite() && scale.abs() > f32::EPSILON && (scale - 1.0).abs() > 1.0e-6 {
        return Some(RbxVector3::new(
            size.x / scale,
            size.y / scale,
            size.z / scale,
        ));
    }
    Some(size)
}

fn bytecode_export_script_source_raw(
    instance: &SettingsBytecodeInstance,
    properties: &[(&str, RawBlockValue<'_>)],
    source_path: Option<&Path>,
    virtual_files: Option<&crate::editor::types::VirtualStageFiles>,
) -> Result<String> {
    let stored_source = properties
        .iter()
        .find_map(|(k, v)| {
            (*k == "Source").then_some(match v {
                RawBlockValue::Str(s) => Some(*s),
                RawBlockValue::Json(val) => val.as_str(),
                _ => None,
            })
        })
        .flatten();
    script_text(instance, stored_source, source_path, virtual_files)
}

/// Studio takes a place or a model without these flags for one saved before
/// they were made: it stores a pivot in every model that has none, in a place
/// throughout the DataModel, including ServerStorage, and joins studded parts
/// that touch. What Renium captured is past both. A union whose center of mass a store leaves out as zero would have none.
fn add_format_flags(builder: &mut RbxInstanceBuilder, class_name: &str, is_model: bool) {
    let is_workspace = class_name == "Workspace";
    if (is_workspace || is_model) && !builder.has_property("NeedsPivotMigration") {
        builder.add_property("NeedsPivotMigration", RbxVariant::Bool(false));
    }
    if is_workspace && !builder.has_property("ExplicitAutoJoints") {
        builder.add_property("ExplicitAutoJoints", RbxVariant::Bool(true));
    }
    if builder.has_property("UnscaledVolume") {
        for name in ["UnscaledCofm", "UnscaledVolInertiaOffDiags"] {
            if !builder.has_property(name) {
                builder.add_property(name, RbxVariant::Vector3(RbxVector3::new(0.0, 0.0, 0.0)));
            }
        }
    }
}

pub(crate) fn modern_content_uri_alias(class_name: &str) -> Option<(&'static str, &'static str)> {
    match class_name {
        "PartOperation" | "UnionOperation" | "NegateOperation" | "IntersectOperation" => {
            Some(("Content", "AssetId"))
        }
        class if crate::roblox::schema::has_protected_texture_pack(class) => {
            Some(("TexturePackContent", "TexturePack"))
        }
        "Shirt" => Some(("ShirtTemplateContent", "ShirtTemplate")),
        "Pants" => Some(("PantsTemplateContent", "PantsTemplate")),
        "ShirtGraphic" => Some(("TextureContent", "Graphic")),
        "WrapLayer" | "WrapTarget" => Some(("HSRContent", "HSRAssetId")),
        _ => None,
    }
}

/// The other name of a content URI that a class holds under two.
pub(crate) fn other_content_uri_name(class_name: &str, name: &str) -> Option<&'static str> {
    let (modern, legacy) = modern_content_uri_alias(class_name)?;
    match name {
        _ if name == modern => Some(legacy),
        _ if name == legacy => Some(modern),
        _ => None,
    }
}

/// Whether `properties` states a content URI under the other name it has.
pub(crate) fn states_other_content_uri(
    class_name: &str,
    name: &str,
    properties: &Map<String, Value>,
) -> bool {
    other_content_uri_name(class_name, name).is_some_and(|other| properties.contains_key(other))
}

/// The refusal of an instance that holds two URIs under those names.
pub(crate) fn content_uri_conflict(
    path: &str,
    (legacy, legacy_uri): (&str, &str),
    (modern, uri): (&str, &str),
) -> anyhow::Error {
    anyhow!(
        "{path} holds conflicting values for one property, {legacy} {legacy_uri} and {modern} {uri}; set the one to keep: `rbx bs '{path}' -p {legacy}={uri}`"
    )
}

#[derive(Default)]
struct ContentAliasState {
    modern_present: bool,
    modern_uri: Option<String>,
    legacy_uri: Option<String>,
}

impl ContentAliasState {
    fn note_present(&mut self, pair: Option<(&str, &str)>, serialized_name: &str) {
        if let Some((modern, _)) = pair
            && serialized_name == modern
        {
            self.modern_present = true;
        }
    }

    fn record(&mut self, pair: Option<(&str, &str)>, serialized_name: &str, variant: &RbxVariant) {
        let Some((modern, legacy)) = pair else {
            return;
        };
        if serialized_name == modern {
            self.modern_present = true;
            if let RbxVariant::Content(content) = variant
                && let rbx_dom_weak::types::ContentType::Uri(uri) = content.value()
                && !uri.is_empty()
            {
                self.modern_uri = Some(uri.clone());
            }
        } else if serialized_name == legacy {
            match variant {
                RbxVariant::ContentId(id) if !id.as_str().is_empty() => {
                    self.legacy_uri = Some(id.as_str().to_string());
                }
                RbxVariant::String(s) if !s.is_empty() => self.legacy_uri = Some(s.clone()),
                _ => {}
            }
        }
    }

    fn apply(
        self,
        path: impl FnOnce() -> String,
        builder: &mut RbxInstanceBuilder,
        pair: Option<(&str, &str)>,
    ) -> Result<()> {
        let Some((modern, legacy)) = pair else {
            return Ok(());
        };
        if let Some(uri) = self.modern_uri {
            if let Some(legacy_uri) = self.legacy_uri.as_deref()
                && legacy_uri != uri.as_str()
            {
                return Err(content_uri_conflict(
                    &path(),
                    (legacy, legacy_uri),
                    (modern, &uri),
                ));
            }
            if self.legacy_uri.as_deref() != Some(uri.as_str()) {
                builder.add_property(legacy, RbxVariant::ContentId(RbxContentId::from(uri)));
            }
        } else if !self.modern_present
            && let Some(uri) = self.legacy_uri
            && !builder.has_property(modern)
        {
            builder.add_property(modern, RbxVariant::Content(RbxContent::from_uri(uri)));
        }
        Ok(())
    }
}

fn compatibility_property_type(
    class_name: &str,
    is_decal: bool,
    property_name: &str,
) -> Option<RbxVariantType> {
    if is_decal {
        match property_name {
            "EmissiveMaskContent" | "TexturePackContent" => return Some(RbxVariantType::Content),
            "EmissiveStrength" => return Some(RbxVariantType::Float32),
            "EmissiveTint" => return Some(RbxVariantType::Color3),
            _ => {}
        }
    }
    if property_name == "Content"
        && matches!(
            class_name,
            "PartOperation" | "UnionOperation" | "NegateOperation" | "IntersectOperation"
        )
    {
        return Some(RbxVariantType::Content);
    }
    None
}

pub(crate) fn synthesized_mesh_initial_size_for_rbx_export_class(
    document: &SettingsBytecode,
    index: usize,
    triangle_mesh_part: bool,
) -> Option<RbxVector3> {
    let instance = document.instances.get(index)?;
    synthesized_mesh_initial_size_from_values(
        &instance.class_name,
        &instance.properties,
        triangle_mesh_part,
        || cumulative_ancestor_model_scale(document, index),
    )
}

pub(crate) fn synthesized_mesh_initial_size_from_values(
    class_name: &str,
    properties: &Map<String, Value>,
    triangle_mesh_part: bool,
    ancestor_scale: impl FnOnce() -> Option<f32>,
) -> Option<RbxVector3> {
    if !triangle_mesh_part {
        return None;
    }
    if properties
        .get(MESH_INITIAL_SIZE_PROPERTY)
        .or_else(|| properties.get("initialSize"))
        .and_then(json_to_rbx_vector3)
        .is_some_and(|value| rbx_vector3_is_non_zero(&value))
    {
        return None;
    }

    if let Some(mesh_size) = properties
        .get(MESH_SIZE_TRANSPORT_PROPERTY)
        .or_else(|| properties.get("meshSize"))
        .and_then(json_to_rbx_vector3)
        .filter(rbx_vector3_is_non_zero)
    {
        return Some(mesh_size);
    }
    if lacks_mesh(class_name, |name| properties.contains_key(name)) {
        return None;
    }

    let size = properties
        .get("Size")
        .or_else(|| properties.get("size"))
        .and_then(json_to_rbx_vector3)
        .filter(rbx_vector3_is_non_zero)?;
    let scale = ancestor_scale().unwrap_or(1.0);
    if scale.is_finite() && scale.abs() > f32::EPSILON && (scale - 1.0).abs() > 1.0e-6 {
        return Some(RbxVector3::new(
            size.x / scale,
            size.y / scale,
            size.z / scale,
        ));
    }

    Some(size)
}

fn rbx_vector3_is_non_zero(value: &RbxVector3) -> bool {
    value.x.is_finite()
        && value.y.is_finite()
        && value.z.is_finite()
        && (value.x.abs() > f32::EPSILON
            || value.y.abs() > f32::EPSILON
            || value.z.abs() > f32::EPSILON)
}

// Existing logical name and stored alias, in the same precedence as before.
pub(crate) const ANCESTOR_MODEL_SCALE_PROPERTIES: [&str; 2] = ["Scale", "ScaleFactor"];

pub(crate) fn ancestor_scale_fact(
    instance: &SettingsBytecodeInstance,
    value: &Value,
) -> Option<Value> {
    matches!(instance.class_name.as_str(), "Model" | "WorldModel").then(|| {
        // Preserve presence even for an invalid Scale: it must still win over
        // ScaleFactor, exactly as the ordinary geometry conversion does.
        json_f32(value)
            .filter(|value| value.is_finite())
            .map_or(Value::Null, |value| json!(value))
    })
}

pub(crate) fn cumulative_ancestor_model_scale(
    document: &SettingsBytecode,
    index: usize,
) -> Option<f32> {
    let mut scale = 1.0_f32;
    let mut parent_index = document.instances.get(index)?.parent_index;
    let mut remaining = document.instances.len();

    while let Some(parent) = parent_index {
        if parent >= document.instances.len() || remaining == 0 {
            break;
        }
        remaining -= 1;
        let instance = &document.instances[parent];
        if matches!(instance.class_name.as_str(), "Model" | "WorldModel")
            && let Some(value) = ANCESTOR_MODEL_SCALE_PROPERTIES
                .iter()
                .find_map(|name| instance.properties.get(*name))
                .and_then(json_f32)
                .filter(|value| value.is_finite())
        {
            scale *= value;
        }
        parent_index = instance.parent_index;
    }

    Some(scale)
}

pub(crate) fn bytecode_export_script_source(
    instance: &SettingsBytecodeInstance,
    source_path: Option<&Path>,
) -> Result<String> {
    bytecode_export_script_source_values(instance, &instance.properties, source_path, None)
}

fn bytecode_export_script_source_values(
    instance: &SettingsBytecodeInstance,
    properties: &Map<String, Value>,
    source_path: Option<&Path>,
    virtual_files: Option<&crate::editor::types::VirtualStageFiles>,
) -> Result<String> {
    let stored_source = properties.get("Source").and_then(Value::as_str);
    script_text(instance, stored_source, source_path, virtual_files)
}

/// The text of a script: that of its file, or the `stored` one.
fn script_text(
    instance: &SettingsBytecodeInstance,
    stored: Option<&str>,
    source_path: Option<&Path>,
    virtual_files: Option<&crate::editor::types::VirtualStageFiles>,
) -> Result<String> {
    let is_external = stored == Some(EXTERNAL_SOURCE_MARKER);
    let Some(path) = source_path else {
        if is_external {
            bail!(
                "{} ({}) has external source but no source path",
                instance.name,
                instance.class_name
            );
        }
        return Ok(stored.unwrap_or("").to_string());
    };
    if let Some(text) = virtual_files.and_then(|files| files.read_to_string(path)) {
        return text;
    }
    if is_external {
        return read_script(path)
            .with_context(|| format!("Failed to read external source {}", path.display()));
    }
    Ok(read_source_file(path)?.unwrap_or_else(|| stored.unwrap_or("").to_string()))
}

/// The `text` of a script with the line ends that Studio and Rojo have in one,
/// also where Git gave its file those of Windows.
fn studio_line_ends(text: String) -> String {
    match text.contains('\r') {
        true => text.replace("\r\n", "\n"),
        false => text,
    }
}

/// The text of a script's file, where it has one.
fn read_source_file(path: &Path) -> Result<Option<String>> {
    match read_script(path) {
        Err(_) if !stands(path) => Ok(None),
        read => read.map(Some).with_context(|| {
            let file = crate::project::config::project_file_of(path);
            format!("Failed to read source {}", file.display())
        }),
    }
}

pub(crate) fn model_property_value_is_skipped(class_name: &str, name: &str) -> bool {
    model_property_name_is_skipped(name)
        || name.eq_ignore_ascii_case("Source") && is_lua_source_class(class_name)
}

pub(crate) fn model_property_name_is_skipped(name: &str) -> bool {
    if name.eq_ignore_ascii_case(MESH_SIZE_TRANSPORT_PROPERTY) {
        return true;
    }
    // The record's own fields by their exact names: Roblox property names are
    // case-sensitive, and `AnimationRigData` carries real `name` and `parent`
    // tables beside the instance's Name and Parent.
    matches!(
        name,
        "Name" | "ClassName" | "Parent" | "Attributes" | "AttributesSerialize"
    )
}

/// A class newer than the database still has what every instance has.
fn reflected_class<'db>(
    database: &'db ReflectionDatabase<'db>,
    class_name: &str,
) -> Option<&'db RbxClassDescriptor<'db>> {
    (database.classes.get(class_name)).or_else(|| database.classes.get("Instance"))
}

pub(crate) fn rbx_model_property_descriptor<'db>(
    database: &'db ReflectionDatabase<'db>,
    class_name: &str,
    property_name: &str,
) -> Option<&'db RbxPropertyDescriptor<'db>> {
    let (class, property) = rbx_class_property_descriptor(database, class_name, property_name)?;
    rbx_serialized_property_descriptor(class, property)
}

pub(crate) fn rbx_serialized_property_name_for_logical<'db>(
    database: &'db ReflectionDatabase<'db>,
    class_name: &str,
    property_name: &str,
) -> Option<&'db str> {
    let class_descriptor = reflected_class(database, class_name)?;
    let (class, property) = database
        .superclasses_iter(class_descriptor)
        .find_map(|class| {
            class
                .properties
                .get(property_name)
                .or_else(|| {
                    class
                        .properties
                        .values()
                        .find(|property| property.name.eq_ignore_ascii_case(property_name))
                })
                .map(|property| (class, property))
        })?;
    fn serialized_name<'db>(
        class: &'db RbxClassDescriptor<'db>,
        property: &'db RbxPropertyDescriptor<'db>,
    ) -> Option<&'db str> {
        match &property.kind {
            RbxPropertyKind::Canonical { serialization } => match serialization {
                RbxPropertySerialization::Serializes => Some(property.name),
                RbxPropertySerialization::SerializesAs(name) => Some(name),
                RbxPropertySerialization::Migrate(migration) => {
                    let names = migration.new_property_names();
                    (names.len() == 1).then(|| names[0])
                }
                _ => None,
            },
            RbxPropertyKind::Alias { alias_for } => class
                .properties
                .get(*alias_for)
                .and_then(|canonical| serialized_name(class, canonical)),
            _ => None,
        }
    }
    serialized_name(class, property)
}

pub(crate) fn rbx_canonical_property_descriptor_for_serialized_name<'db>(
    database: &'db ReflectionDatabase<'db>,
    class_name: &str,
    serialized_name: &str,
) -> Option<&'db RbxPropertyDescriptor<'db>> {
    let class_descriptor = reflected_class(database, class_name)?;
    let mut exact = None;
    for class in database.superclasses_iter(class_descriptor) {
        for property in class.properties.values() {
            let RbxPropertyKind::Canonical { serialization } = &property.kind else {
                continue;
            };
            match serialization {
                RbxPropertySerialization::Serializes if property.name == serialized_name => {
                    exact = Some(property);
                }
                RbxPropertySerialization::SerializesAs(name) if *name == serialized_name => {
                    return Some(property);
                }
                RbxPropertySerialization::Migrate(migration) => {
                    if migration.new_property_names().contains(&serialized_name) {
                        return Some(property);
                    }
                    if property.name == serialized_name {
                        exact = Some(property);
                    }
                }
                _ => {}
            }
        }
    }
    exact
}

pub(crate) fn rbx_logical_property_name<'db>(
    database: &'db ReflectionDatabase<'db>,
    class_name: &str,
    property_name: &str,
) -> Option<&'db str> {
    let class_descriptor = reflected_class(database, class_name)?;
    for class in database.superclasses_iter(class_descriptor) {
        let property = class.properties.get(property_name).or_else(|| {
            class
                .properties
                .values()
                .find(|property| property.name.eq_ignore_ascii_case(property_name))
        });
        if let Some(property) = property {
            return match &property.kind {
                RbxPropertyKind::Alias { alias_for } => class
                    .properties
                    .get(*alias_for)
                    .map(|property| property.name),
                RbxPropertyKind::Canonical { .. } => Some(property.name),
                _ => None,
            };
        }
    }
    rbx_canonical_property_descriptor_for_serialized_name(database, class_name, property_name)
        .map(|property| property.name)
}

pub(crate) fn rbx_property_descriptor<'db>(
    database: &'db ReflectionDatabase<'db>,
    class_name: &str,
    property_name: &str,
) -> Option<&'db RbxPropertyDescriptor<'db>> {
    rbx_class_property_descriptor(database, class_name, property_name).map(|(_, property)| property)
}

fn rbx_class_property_descriptor<'db>(
    database: &'db ReflectionDatabase<'db>,
    class_name: &str,
    property_name: &str,
) -> Option<(
    &'db RbxClassDescriptor<'db>,
    &'db RbxPropertyDescriptor<'db>,
)> {
    let class_descriptor = reflected_class(database, class_name)?;
    for class in database.superclasses_iter(class_descriptor) {
        if let Some(property) = class.properties.get(property_name) {
            return Some((class, property));
        }
    }
    None
}

fn rbx_serialized_property_descriptor<'db>(
    class: &'db RbxClassDescriptor<'db>,
    property: &'db RbxPropertyDescriptor<'db>,
) -> Option<&'db RbxPropertyDescriptor<'db>> {
    match &property.kind {
        RbxPropertyKind::Canonical { serialization } => match serialization {
            RbxPropertySerialization::Serializes | RbxPropertySerialization::Migrate(_) => {
                Some(property)
            }
            RbxPropertySerialization::SerializesAs(serialized_name) => {
                class.properties.get(*serialized_name)
            }
            _ => None,
        },
        RbxPropertyKind::Alias { alias_for } => class
            .properties
            .get(*alias_for)
            .and_then(|canonical| rbx_serialized_property_descriptor(class, canonical)),
        _ => None,
    }
}

/// A saved place carries one value per class member for every instance of the
/// class; Studio fills instances that lack a member with the engine default.
/// The binary writer fills from the reflection database instead and, for a
/// member it cannot default, from zero values, an invalid enum among them.
/// Fill those from the values the stores carry so a saved field unknown to
/// the database keeps the engine's value on every instance (`fill_members`).
/// Studio reads a StyleRule's property map strictly: an empty map must still
/// carry its zero count (four bytes), where the attribute writer emits
/// nothing and Studio then refuses the place ("Failed to read StyleRule
/// properties: Unexpected end of file"). Ordinary attribute maps accept both.
/// The examples of a LocalizationTable it saves under a name it does not read.
pub(crate) fn normalize_export_dom(
    dom: &mut RbxWeakDom,
    database: &ReflectionDatabase<'_>,
    fill_members: bool,
) {
    let mut by_class: AHashMap<rbx_dom_weak::Ustr, Vec<RbxRef>> = AHashMap::new();
    for instance in dom.descendants() {
        by_class
            .entry(instance.class)
            .or_default()
            .push(instance.referent());
    }
    if let Some(rules) = by_class.get(&rbx_dom_weak::Ustr::from("StyleRule")) {
        let name = rbx_dom_weak::Ustr::from("Properties");
        for referent in rules {
            if let Some(instance) = dom.get_by_ref_mut(*referent) {
                let empty = match instance.properties.get(&name) {
                    None => true,
                    Some(RbxVariant::Attributes(attributes)) => attributes.is_empty(),
                    Some(_) => false,
                };
                if empty {
                    instance.properties.insert(
                        name,
                        RbxVariant::BinaryString(RbxBinaryString::from(vec![0u8; 4])),
                    );
                }
            }
        }
    }
    for referent in (by_class.get(&rbx_dom_weak::Ustr::from("LocalizationTable")))
        .into_iter()
        .flatten()
    {
        let name = rbx_dom_weak::Ustr::from("Contents");
        if let Some(instance) = dom.get_by_ref_mut(*referent)
            && let Some(RbxVariant::String(contents)) = instance.properties.get_mut(&name)
            && let Some(readable) = crate::project::localization::with_examples_to_read(contents)
        {
            *contents = readable;
        }
    }
    let scanned = by_class
        .into_iter()
        .collect::<Vec<_>>()
        .into_par_iter()
        .map(|(class_name, referents)| {
            // Indexed collection and merging in traversal order preserve the
            // original first-seen tie breaker, independently of worker scheduling.
            let mut presence = AHashMap::<rbx_dom_weak::Ustr, ExportPresence>::new();
            // Keep only a worker batch of samples, even if unknown members
            // contain large strings in a service with millions of instances.
            let batch_rows = 2048usize.saturating_mul(rayon::current_num_threads());
            for batch in referents.chunks(batch_rows) {
                let chunks = batch
                    .par_chunks(2048)
                    .map(|chunk| scan_export_presence(dom, database, class_name, chunk))
                    .collect::<Vec<_>>();
                for chunk in chunks {
                    for (name, values) in chunk {
                        if let Some(values) = values {
                            presence.entry(name).or_default().merge(values);
                        }
                    }
                }
            }
            (referents, presence)
        })
        .collect::<Vec<_>>();
    for (referents, presence) in scanned {
        for (name, values) in presence {
            if !fill_members || values.present >= referents.len() {
                continue;
            }
            let Some(fill) = values.fill() else {
                continue;
            };
            for referent in &referents {
                if let Some(instance) = dom.get_by_ref_mut(*referent)
                    && !instance.properties.contains_key(&name)
                {
                    let fill = if name == "CollisionFidelity" && has_box_hull(instance) {
                        RbxVariant::Enum(RbxEnum::from_u32(COLLISION_FIDELITY_BOX))
                    } else {
                        fill.clone()
                    };
                    instance.properties.insert(name, fill);
                }
            }
        }
    }
}

fn scan_export_presence(
    dom: &RbxWeakDom,
    database: &ReflectionDatabase<'_>,
    class_name: rbx_dom_weak::Ustr,
    referents: &[RbxRef],
) -> AHashMap<rbx_dom_weak::Ustr, Option<ExportPresence>> {
    let class = database.classes.get(class_name.as_str());
    let mut presence = AHashMap::new();
    for referent in referents {
        let Some(instance) = dom.get_by_ref(*referent) else {
            continue;
        };
        for (name, value) in &instance.properties {
            // Reflected defaults already supply missing values. Resolve that
            // once per class member, and never clone values for unused counts.
            let values = presence.entry(*name).or_insert_with(|| {
                let has_default = class.is_some_and(|class| {
                    database
                        .find_default_property(class, name.as_str())
                        .is_some()
                        || rbx_logical_property_name(database, class_name.as_str(), name.as_str())
                            .is_some_and(|logical| {
                                database.find_default_property(class, logical).is_some()
                            })
                });
                (!has_default).then(ExportPresence::default)
            });
            if let Some(values) = values {
                values.record(value);
            }
        }
    }
    presence
}

const EXPORT_FILL_DISTINCT_LIMIT: usize = 64;

#[derive(Default)]
struct ExportPresence {
    present: usize,
    distinct: Vec<(RbxVariant, usize)>,
    overflowed: bool,
}

impl ExportPresence {
    fn merge(&mut self, other: Self) {
        self.present += other.present;
        self.overflowed |= other.overflowed;
        for (value, occurrences) in other.distinct {
            if let Some((_, count)) = self.distinct.iter_mut().find(|(seen, _)| *seen == value) {
                *count += occurrences;
            } else if self.distinct.len() < EXPORT_FILL_DISTINCT_LIMIT {
                self.distinct.push((value, occurrences));
            } else {
                self.overflowed = true;
            }
        }
    }

    fn record(&mut self, value: &RbxVariant) {
        self.present += 1;
        if let Some((_, count)) = self.distinct.iter_mut().find(|(seen, _)| seen == value) {
            *count += 1;
        } else if self.distinct.len() < EXPORT_FILL_DISTINCT_LIMIT {
            self.distinct.push((value.clone(), 1));
        } else {
            self.overflowed = true;
        }
    }

    fn fill(&self) -> Option<RbxVariant> {
        let sample = &self.distinct.first()?.0;
        let neutral = neutral_export_variant(sample)?;
        if self.overflowed {
            return Some(neutral);
        }
        self.distinct
            .iter()
            .max_by_key(|(_, count)| *count)
            .map(|(value, _)| value.clone())
    }
}

fn neutral_export_variant(sample: &RbxVariant) -> Option<RbxVariant> {
    Some(match sample {
        RbxVariant::Enum(_) => RbxVariant::Enum(RbxEnum::from_u32(0)),
        RbxVariant::EnumItem(item) => RbxVariant::EnumItem(RbxEnumItem {
            ty: item.ty.clone(),
            value: 0,
        }),
        RbxVariant::Int32(_) => RbxVariant::Int32(0),
        RbxVariant::Int64(_) => RbxVariant::Int64(0),
        RbxVariant::Float32(_) => RbxVariant::Float32(0.0),
        RbxVariant::Float64(_) => RbxVariant::Float64(0.0),
        RbxVariant::Bool(_) => RbxVariant::Bool(false),
        RbxVariant::String(_) => RbxVariant::String(String::new()),
        _ => return None,
    })
}

pub(crate) const COLLISION_HULL_PROPERTY: &str = "PhysicalConfigData";

/// Saved members an import keeps even at their reflection default: Studio
/// always writes them, and Open Cloud treats SurfaceAppearance as a type that
/// must round-trip byte for byte. A weld without its offset is a new one.
pub(crate) const RETAINED_DEFAULT_PROPERTIES: [&str; 3] =
    [COLLISION_HULL_PROPERTY, "SurfaceSlot", WELD_OFFSET_PROPERTY];

/// A union, negation or intersection: a part whose geometry is the result of
/// a CSG operation the engine stores as opaque data.
pub(crate) fn is_solid_model_operation(class: &str) -> bool {
    matches!(
        class,
        "UnionOperation" | "NegateOperation" | "IntersectOperation"
    )
}

/// Engine-built data a part carries opaquely: collision hulls and aero
/// meshes, a union's CSG tree, mesh and older mesh holder, and the terrain's
/// material table.
pub(crate) fn engine_geometry_properties(class: &str) -> &'static [&'static str] {
    match class {
        "MeshPart" => &[COLLISION_HULL_PROPERTY, "AeroMeshData"],
        "UnionOperation" | "NegateOperation" | "IntersectOperation" => &[
            "ChildData2",
            "MeshData2",
            "SolidMeshHolder",
            COLLISION_HULL_PROPERTY,
            "AeroMeshData",
        ],
        "Terrain" => &["Materials"],
        _ => &[],
    }
}

/// Every property `capture_engine_geometry` reads of an instance, which are those of
/// `engine_geometry_properties` and of `GeometrySources::of`, and the
/// UniqueId a place counts its instances by.
pub(crate) const BASE_GEOMETRY_PROPERTIES: [&str; 11] = [
    "UniqueId",
    COLLISION_HULL_PROPERTY,
    "AeroMeshData",
    "ChildData2",
    "MeshData2",
    "SolidMeshHolder",
    "Materials",
    "MeshContent",
    "MeshId",
    "AssetId",
    "CollisionFidelity",
];

fn has_data(instance: &rbx_dom_weak::Instance, name: &str) -> bool {
    matches!(
        instance.properties.get(&rbx_dom_weak::Ustr::from(name)),
        Some(
            RbxVariant::SharedString(_) | RbxVariant::BinaryString(_) | RbxVariant::NetAssetRef(_)
        )
    )
}

fn asset_identity(value: &RbxVariant) -> Option<String> {
    match value {
        RbxVariant::Content(content) => match content.value() {
            rbx_dom_weak::types::ContentType::Uri(uri) if !uri.is_empty() => Some(uri.clone()),
            _ => None,
        },
        RbxVariant::ContentId(id) if !id.as_str().is_empty() => Some(id.as_str().to_string()),
        _ => None,
    }
}

pub(crate) const ENGINE_GEOMETRY_IDENTITY_PROPERTIES: &[&str] =
    &["MeshContent", "MeshId", "AssetId"];

/// What a part's geometry was computed from: the base's data is reused for
/// a build part only when both agree. A place read from disk carries no
/// CollisionFidelity value, so fidelity counts only when both sides have one.
#[derive(Clone, Debug, PartialEq, Eq)]
struct GeometrySources {
    class: rbx_dom_weak::Ustr,
    identity: Option<String>,
    fidelity: Option<u32>,
}

impl GeometrySources {
    fn of(instance: &rbx_dom_weak::Instance) -> Self {
        let identity = ENGINE_GEOMETRY_IDENTITY_PROPERTIES.iter().find_map(|name| {
            instance
                .properties
                .get(&rbx_dom_weak::Ustr::from(name))
                .and_then(asset_identity)
        });
        let fidelity = instance
            .properties
            .get(&rbx_dom_weak::Ustr::from("CollisionFidelity"))
            .and_then(|value| match value {
                RbxVariant::Enum(value) => Some(value.to_u32()),
                RbxVariant::EnumItem(value) => Some(value.value),
                _ => None,
            });
        Self {
            class: instance.class,
            identity,
            fidelity,
        }
    }

    fn agrees_with(&self, other: &Self) -> bool {
        self.class == other.class
            && self.identity == other.identity
            && match (&self.fidelity, &other.fidelity) {
                (Some(a), Some(b)) => a == b,
                _ => true,
            }
    }
}

fn carries_collision_hull(class: &str) -> bool {
    engine_geometry_properties(class).contains(&COLLISION_HULL_PROPERTY)
}

/// The hull Studio stores for a part whose CollisionFidelity is Box.
const BOX_COLLISION_HULL: &[u8] = b"CSGPHS\0\0\0\0BLOCK";

/// Roblox serializes a MeshPart's CollisionFidelity only inside its cooked
/// hull: a version-8 `CSGPHS` blob carries the fidelity in byte 10 (1 Hull,
/// 2 Default, 3 PreciseConvexDecomposition; a Box part holds the `BLOCK`
/// hull, which an uncooked part holds too). A record that has the hull but
/// no fidelity gets the enum back from here, so a part recreated through
/// the plugin cooks at the fidelity it was saved with.
pub(crate) fn collision_fidelity_from_hull(value: &Value) -> Option<Value> {
    let value = crate::settings::held::resolve(value);
    let bytes = base64::decode(value.get("base64")?.as_str()?).ok()?;
    if bytes.len() < 12 || !bytes.starts_with(b"CSGPHS") {
        return None;
    }
    let version = u32::from_le_bytes([bytes[6], bytes[7], bytes[8], bytes[9]]);
    if version < 8 {
        return None;
    }
    let (name, value) = match bytes[10] {
        1 => ("Hull", 1),
        2 => ("Default", 0),
        3 => ("PreciseConvexDecomposition", 3),
        _ => return None,
    };
    Some(serde_json::json!({
        "_type": "EnumItem",
        "enumType": "CollisionFidelity",
        "name": name,
        "value": value,
    }))
}

/// Whether Studio knows the volume of a part by its hull alone: that of a box
/// is its size, and up to version 6 a hull carries it.
pub(crate) fn hull_tells_volume(value: &Value) -> bool {
    let value = crate::settings::held::resolve(value);
    let Some(text) = value.get("base64").and_then(Value::as_str) else {
        return false;
    };
    let head = base64::decode(text.get(..16).unwrap_or(text)).unwrap_or_default();
    head.get(6).is_none_or(|version| *version < 7)
}

/// The CollisionFidelity a record states: its own value, or the one its
/// hull was cooked at.
pub(crate) fn stated_collision_fidelity(properties: &Map<String, Value>) -> Option<String> {
    let name = |value: &Value| Some(value.get("name")?.as_str()?.to_string());
    match properties.get("CollisionFidelity") {
        Some(value) => name(value),
        None => name(&collision_fidelity_from_hull(
            properties.get(COLLISION_HULL_PROPERTY)?,
        )?),
    }
}

const COLLISION_FIDELITY_BOX: u32 = 2;

fn collides_as_box(instance: &rbx_dom_weak::Instance) -> bool {
    match instance
        .properties
        .get(&rbx_dom_weak::Ustr::from("CollisionFidelity"))
    {
        Some(RbxVariant::Enum(value)) => value.to_u32() == COLLISION_FIDELITY_BOX,
        Some(RbxVariant::EnumItem(item)) => item.value == COLLISION_FIDELITY_BOX,
        _ => false,
    }
}

fn has_box_hull(instance: &rbx_dom_weak::Instance) -> bool {
    matches!(
        instance.properties.get(&rbx_dom_weak::Ustr::from(COLLISION_HULL_PROPERTY)),
        Some(RbxVariant::SharedString(hull)) if hull.data() == BOX_COLLISION_HULL
    )
}

fn has_collision_hull(instance: &rbx_dom_weak::Instance) -> bool {
    has_data(instance, COLLISION_HULL_PROPERTY)
}

type GeometryValues = Vec<(rbx_dom_weak::Ustr, RbxVariant)>;
type GeometryCandidates = HashMap<Option<u32>, Option<RbxVariant>>;

fn matching_geometry(
    candidates: &GeometryCandidates,
    fidelity: Option<u32>,
) -> Option<&RbxVariant> {
    let mut matched = None;
    for (known_fidelity, value) in candidates {
        if fidelity.zip(*known_fidelity).is_some_and(|(a, b)| a != b) {
            continue;
        }
        let value = value.as_ref()?;
        if matched.is_some_and(|known| known != value) {
            return None;
        }
        matched = Some(value);
    }
    matched
}

/// The engine geometry a base place holds, by the key of its part's path and
/// by the asset it was built from.
#[derive(Default)]
pub(crate) struct EngineGeometry {
    by_path: AHashMap<u128, (GeometrySources, GeometryValues)>,
    by_identity:
        AHashMap<String, AHashMap<(rbx_dom_weak::Ustr, rbx_dom_weak::Ustr), GeometryCandidates>>,
}

pub(crate) fn capture_engine_geometry(base: &RbxWeakDom) -> EngineGeometry {
    let mut base_paths = crate::rbx::model::RbxDomPaths::new(base);
    let EngineGeometry {
        mut by_path,
        mut by_identity,
    } = EngineGeometry::default();
    for instance in base.descendants() {
        let values = engine_geometry_properties(instance.class.as_str())
            .iter()
            .filter(|name| has_data(instance, name))
            .map(|name| {
                let key = rbx_dom_weak::Ustr::from(name);
                (key, instance.properties.get(&key).cloned().unwrap())
            })
            .collect::<GeometryValues>();
        if values.is_empty() {
            continue;
        }
        let sources = GeometrySources::of(instance);
        if let Some(identity) = &sources.identity {
            let known = by_identity.entry(identity.clone()).or_default();
            for (key, value) in &values {
                known
                    .entry((instance.class, *key))
                    .or_default()
                    .entry(sources.fidelity)
                    .and_modify(|known| {
                        if known.as_ref() != Some(value) {
                            *known = None;
                        }
                    })
                    .or_insert(Some(value.clone()));
            }
        }
        by_path.insert(base_paths.key(instance.referent()), (sources, values));
    }
    EngineGeometry {
        by_path,
        by_identity,
    }
}

#[cfg(test)]
pub(crate) fn fill_engine_geometry_from(dom: &mut RbxWeakDom, base: &RbxWeakDom) -> Vec<String> {
    fill_engine_geometry_from_cache(dom, &capture_engine_geometry(base))
}

/// Gives every part the build lacks engine geometry for the data of the part
/// at the same path in the base when their sources agree, and otherwise the
/// one value the base holds for that asset, if there is exactly one. Tells what
/// it gave, and of the first parts that still lack some why.
pub(crate) fn fill_engine_geometry_from_cache(
    dom: &mut RbxWeakDom,
    geometry: &EngineGeometry,
) -> Vec<String> {
    let EngineGeometry {
        by_path,
        by_identity,
    } = geometry;
    if by_path.is_empty() {
        return Vec::new();
    }
    let mut paths = crate::rbx::model::RbxDomPaths::new(dom);
    let targets = dom
        .descendants()
        .filter(|instance| {
            engine_geometry_properties(instance.class.as_str())
                .iter()
                .any(|name| !has_data(instance, name))
        })
        .map(|instance| (instance.referent(), paths.key(instance.referent())))
        .collect::<Vec<_>>();
    let mut filled: HashMap<rbx_dom_weak::Ustr, usize> = HashMap::new();
    let mut missing: HashMap<rbx_dom_weak::Ustr, usize> = HashMap::new();
    let mut without = Vec::new();
    for (referent, path) in targets {
        let Some(instance) = dom.get_by_ref_mut(referent) else {
            continue;
        };
        let sources = GeometrySources::of(instance);
        let at_path = by_path.get(&path);
        let agreed = at_path.filter(|(base_sources, _)| base_sources.agrees_with(&sources));
        for name in engine_geometry_properties(instance.class.as_str()) {
            if has_data(instance, name)
                || *name == COLLISION_HULL_PROPERTY && collides_as_box(instance)
            {
                continue;
            }
            let key = rbx_dom_weak::Ustr::from(name);
            let value = agreed
                .and_then(|(_, values)| values.iter().find(|(known, _)| *known == key))
                .map(|(_, value)| value)
                .or_else(|| {
                    sources
                        .identity
                        .as_ref()
                        .and_then(|identity| by_identity.get(identity)?.get(&(instance.class, key)))
                        .and_then(|values| matching_geometry(values, sources.fidelity))
                });
            match value {
                Some(value) => {
                    *filled.entry(key).or_default() += 1;
                    instance.properties.insert(key, value.clone());
                }
                None => {
                    *missing.entry(key).or_default() += 1;
                    if without.len() < 20 {
                        let reason = match at_path {
                            Some((base_sources, _)) => format!("base part has {base_sources:?}"),
                            None => "no base part at this path".to_string(),
                        };
                        without.push((referent, name, format!("{sources:?}: {reason}")));
                    }
                }
            }
        }
    }
    let without = without.into_iter().map(|(referent, name, why)| {
        let path = crate::rbx::model::rbx_dom_instance_path_segments(dom, referent).join(".");
        format!("no {name} for {path} with {why}")
    });
    let given = filled.iter().map(|(key, count)| {
        let missing = missing.get(key).copied().unwrap_or_default();
        format!("the base place supplied {count} {key} values; {missing} parts still lack one")
    });
    without.chain(given).collect()
}

/// Whether a part lacks the collision hull its class carries.
pub(crate) fn needs_box_hull(instance: &rbx_dom_weak::Instance) -> bool {
    carries_collision_hull(instance.class.as_str()) && !has_collision_hull(instance)
}

/// The collision hull Studio stores for a Box part, with its property.
pub(crate) fn box_hull() -> (rbx_dom_weak::Ustr, RbxSharedString) {
    let key = rbx_dom_weak::Ustr::from(COLLISION_HULL_PROPERTY);
    (key, RbxSharedString::new(BOX_COLLISION_HULL.to_vec()))
}

fn give_box_hulls(dom: &mut RbxWeakDom, parts: Vec<RbxRef>) {
    let (key, hull) = box_hull();
    for part in parts {
        if let Some(part) = dom.get_by_ref_mut(part) {
            let hull = RbxVariant::SharedString(hull.clone());
            part.properties.insert(key, hull);
        }
    }
}

/// Where the property is that `name` is one number of.
pub(crate) fn physical_hint(name: &str) -> &'static str {
    match name {
        "Mass" | "Density" | "Friction" | "Elasticity" | "SpecificGravity" => {
            "; set density, friction and elasticity: `-p CustomPhysicalProperties=0.7,0.3,0.5`"
        }
        _ => "",
    }
}

/// Adds what Studio saves in place of `Enabled` for a script and a weld. Tells
/// whether the property `name` is dealt with: a weld's own State is older, and
/// one that is turned on takes the offset its parts stand at.
fn saves_switch(
    builder: &mut RbxInstanceBuilder,
    database: &ReflectionDatabase<'_>,
    class_name: &str,
    name: &str,
    enabled: impl Fn() -> Option<bool>,
) -> bool {
    let is_weld = class_name == "WeldConstraint";
    if name != "Enabled" && !(is_weld && name == "State") {
        return false;
    }
    match enabled() {
        Some(true) if is_weld => {}
        Some(false) if is_weld => builder.add_property("State", RbxVariant::Int32(0)),
        Some(enabled) if rbx_reflection_class_is_a(database, class_name, "BaseScript") => {
            builder.add_property("Disabled", RbxVariant::Bool(!enabled));
        }
        _ => return false,
    }
    true
}

const WELD_OFFSET_PROPERTY: &str = "CFrame0";
const WELD_PROPERTIES: [&str; 5] = [WELD_OFFSET_PROPERTY, "Part0", "Part1", "CFrame", "State"];

/// Where the second part of a weld stands from the first, by their CFrames,
/// and whether the offset it holds is another one.
pub(crate) fn weld_stand(offset: LinkCFrame, parts: [LinkCFrame; 2]) -> (LinkCFrame, bool) {
    let stands = parts[0].inverse().then(parts[1]);
    (stands, !offset.is_near(stands, 0.02))
}

/// Whether the parts of a weld stand in two services, by the classes of what
/// they stand under. Such a weld holds nothing, and as a capture of one service
/// cannot compare the two, it stays as it is everywhere.
fn in_two_services(tops: [rbx_dom_weak::Ustr; 2]) -> bool {
    let is_service = |class: &rbx_dom_weak::Ustr| {
        (rbx_reflection_database::get().ok())
            .and_then(|database| database.classes.get(class.as_str()))
            .is_some_and(|class| class.tags.contains(&rbx_reflection::ClassTag::Service))
    };
    tops[0] != tops[1] && tops.iter().all(is_service)
}

fn placed(value: Option<&RbxVariant>) -> LinkCFrame {
    match value {
        Some(RbxVariant::CFrame(place)) => LinkCFrame::from(place),
        _ => LinkCFrame::IDENTITY,
    }
}

/// The offset the two parts of a WeldConstraint stand at, where the weld does
/// not hold it: a new weld has none, and that of one whose part was moved in
/// the files is out of date. Studio holds the parts to the offset it finds
/// with a State of 3, which is the default, and takes it from where they stand
/// with any other. A State the files name is that of a weld to leave alone:
/// see `name_state_of_apart_welds`. `names` are those of `WELD_PROPERTIES`.
fn weld_offset(
    dom: &RbxWeakDom,
    weld: &rbx_dom_weak::Instance,
    [offset, part0, part1, cframe, state]: &[rbx_dom_weak::Ustr; 5],
) -> Option<LinkCFrame> {
    if weld.properties.contains_key(state) {
        return None;
    }
    let part = |name| match weld.properties.get(name)? {
        RbxVariant::Ref(part) => dom.get_by_ref(*part),
        _ => None,
    };
    let top = |part: &rbx_dom_weak::Instance| {
        let (mut class, mut above) = (part.class, part.parent());
        while let Some(instance) = dom
            .get_by_ref(above)
            .filter(|above| above.parent().is_some())
        {
            (class, above) = (instance.class, instance.parent());
        }
        class
    };
    let parts = [part(part0)?, part(part1)?];
    let held = weld.properties.get(offset);
    let places = parts.map(|part| placed(part.properties.get(cframe)));
    let (stands, apart) = weld_stand(placed(held), places);
    (held.is_none() || apart && !in_two_services(parts.map(top))).then_some(stands)
}

/// Names the State, else left out as the default, of each weld whose parts
/// stand elsewhere than its offset holds them. Studio saves such welds of parts
/// outside the world, and moves the parts once they come into it.
pub(crate) fn name_state_of_apart_welds(flat: &mut rbx_binary::FlatDom) {
    fn held<'v>(
        instance: &'v rbx_binary::FlatInstance,
        name: &rbx_dom_weak::Ustr,
    ) -> Option<&'v RbxVariant> {
        let mut properties = instance.properties.iter();
        properties.find_map(|(held, value)| (held == name).then_some(value))
    }
    let [offset, part0, part1, cframe, state] = &WELD_PROPERTIES.map(rbx_dom_weak::Ustr::from);
    let part = |weld, name| match held(weld, name)? {
        RbxVariant::Ref(part) => Some(*part),
        _ => None,
    };
    let welds = (flat.instances.iter().enumerate())
        .filter(|(_, weld)| weld.class == "WeldConstraint" && held(weld, state).is_none())
        .filter_map(|(at, weld)| Some((at, [part(weld, part0)?, part(weld, part1)?])))
        .collect::<Vec<_>>();
    let parts = (welds.iter())
        .flat_map(|(_, parts)| *parts)
        .collect::<AHashSet<_>>();
    if parts.is_empty() {
        return;
    }
    let places = (flat.instances.iter())
        .filter(|instance| parts.contains(&instance.referent))
        .map(|part| (part.referent, (part, placed(held(part, cframe)))))
        .collect::<AHashMap<_, _>>();
    let top = |part: &rbx_binary::FlatInstance| {
        let (mut class, mut above) = (part.class, part.parent_index);
        while let Some(instance) = above.map(|above| &flat.instances[above]) {
            (class, above) = (instance.class, instance.parent_index);
        }
        class
    };
    let apart = (welds.into_iter())
        .filter(|(at, [part0, part1])| {
            let places = (places.get(part0)).zip(places.get(part1));
            places.is_some_and(|((part0, place0), (part1, place1))| {
                let offset = placed(held(&flat.instances[*at], offset));
                weld_stand(offset, [*place0, *place1]).1
                    && !in_two_services([part0, part1].map(|part| top(part)))
            })
        })
        .map(|(at, _)| at)
        .collect::<Vec<_>>();
    for at in apart {
        let properties = &mut flat.instances[at].properties;
        properties.push((*state, RbxVariant::Int32(3)));
    }
}

/// The last step before a place or model is written: welds hold their parts as
/// they stand, and Box parts take their hull. Every other part keeps the hull
/// it has; one without a hull loads in Studio as a Box part whatever the file
/// says of it, since Studio reads the fidelity from the hull alone and cooks
/// none on load, so the parts left that way are counted in the log.
pub(crate) fn finish_place_dom(dom: &mut RbxWeakDom) {
    let weld_names = WELD_PROPERTIES.map(rbx_dom_weak::Ustr::from);
    let (mut welds, mut boxed) = (Vec::new(), Vec::new());
    let mut by_class = std::collections::BTreeMap::<&str, (usize, usize)>::new();
    for instance in dom.descendants() {
        if instance.class == "WeldConstraint" {
            let offset = weld_offset(dom, instance, &weld_names);
            welds.extend(offset.map(|offset| (instance.referent(), offset)));
        }
        if !carries_collision_hull(instance.class.as_str()) {
            continue;
        }
        let takes_box = !has_collision_hull(instance) && collides_as_box(instance);
        if takes_box {
            boxed.push(instance.referent());
        }
        let entry = by_class.entry(instance.class.as_str()).or_default();
        entry.0 += 1;
        entry.1 += usize::from(takes_box || has_collision_hull(instance));
    }
    let [offset, .., state] = weld_names;
    for (weld, stands) in welds {
        if let Some(weld) = dom.get_by_ref_mut(weld) {
            (weld.properties).insert(offset, RbxVariant::CFrame(stands.into()));
            weld.properties.insert(state, RbxVariant::Int32(3));
        }
    }
    give_box_hulls(dom, boxed);
    for (class, (parts, with_hull)) in by_class {
        if with_hull == parts {
            continue;
        }
        crate::app::output::log_global(
            3,
            format_args!(
                "[renium] {} of {parts} {class} parts have no collision hull in the files or the base: Studio loads those as Box parts, which collide as their bounding box until their CollisionFidelity is set in Studio; `rbx q` marks such values `(class default)`",
                parts - with_hull
            ),
        );
    }
}

fn report_unknown_numeric_member(class_name: &str, name: &str) {
    static REPORTED: std::sync::OnceLock<std::sync::Mutex<HashSet<String>>> =
        std::sync::OnceLock::new();
    let member = format!("{class_name}.{name}");
    let mut reported = REPORTED
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if reported.insert(member.clone()) {
        crate::app::output::log_global(
            3,
            format_args!(
                "[renium] {member} is a numeric member this Renium's Roblox reflection data does not know; it was left out of the written place or model so Studio can open it. Update Renium to carry it"
            ),
        );
    }
}

pub(crate) fn json_to_rbx_property_variant(
    value: &Value,
    descriptor: Option<&RbxPropertyDescriptor<'_>>,
    database: &ReflectionDatabase<'_>,
    refs: &BytecodeModelExportRefs,
) -> Option<RbxVariant> {
    if value.is_null() {
        return matches!(
            descriptor.map(|descriptor| &descriptor.data_type),
            Some(RbxDataType::Value(RbxVariantType::OptionalCFrame))
        )
        .then_some(RbxVariant::OptionalCFrame(None));
    }
    match descriptor.map(|descriptor| &descriptor.data_type) {
        Some(RbxDataType::Enum(enum_name)) => {
            json_to_rbx_enum_variant(value, Some(*enum_name), database)
        }
        Some(RbxDataType::Value(target_type)) => {
            json_to_rbx_variant_for_type(value, *target_type, database, refs)
        }
        // The stores keep integer and float values apart, and Studio refuses
        // an integer member (SurfaceAppearance.SurfaceSlot) saved as a double.
        Some(_) | None => match value {
            Value::Number(number) if number.is_i64() || number.is_u64() => {
                let value = json_i64(value)?;
                Some(match i32::try_from(value) {
                    Ok(value) => RbxVariant::Int32(value),
                    Err(_) => RbxVariant::Int64(value),
                })
            }
            _ => json_to_rbx_inferred_variant(value, database, refs),
        },
    }
}

pub(crate) fn json_to_rbx_variant_for_type(
    value: &Value,
    target_type: RbxVariantType,
    database: &ReflectionDatabase<'_>,
    refs: &BytecodeModelExportRefs,
) -> Option<RbxVariant> {
    match target_type {
        RbxVariantType::Bool => value.as_bool().map(RbxVariant::Bool),
        RbxVariantType::Int32 => json_i32(typed_number(value)).map(RbxVariant::Int32),
        RbxVariantType::Int64 => json_i64(typed_number(value)).map(RbxVariant::Int64),
        RbxVariantType::Float32 => json_f32(typed_number(value)).map(RbxVariant::Float32),
        RbxVariantType::Float64 => json_f64(typed_number(value)).map(RbxVariant::Float64),
        RbxVariantType::String => text_or_its_bytes(value, "String").map(RbxVariant::String),
        RbxVariantType::BinaryString => json_binary_string(value).map(RbxVariant::BinaryString),
        RbxVariantType::ContentId => json_asset_uri(value)
            .or_else(|| text_or_its_bytes(value, "ContentId"))
            .map(|text| RbxVariant::ContentId(RbxContentId::from(text))),
        RbxVariantType::Content => match json_asset_uri(value) {
            Some(uri) => Some(RbxVariant::Content(RbxContent::from_uri(uri))),
            None => json_to_rbx_content(value, refs).map(RbxVariant::Content),
        },
        RbxVariantType::Tags => json_to_rbx_tags(value).map(RbxVariant::Tags),
        RbxVariantType::Attributes => value
            .as_object()
            .and_then(|map| json_attributes_to_rbx(map, database, refs).ok())
            .map(RbxVariant::Attributes),
        RbxVariantType::Ref => Some(RbxVariant::Ref(json_to_rbx_ref(value, refs))),
        RbxVariantType::Vector2 => json_to_rbx_vector2(value).map(RbxVariant::Vector2),
        RbxVariantType::Vector3 => json_to_rbx_vector3(value).map(RbxVariant::Vector3),
        RbxVariantType::Vector2int16 => {
            json_to_rbx_vector2int16(value).map(RbxVariant::Vector2int16)
        }
        RbxVariantType::Vector3int16 => {
            json_to_rbx_vector3int16(value).map(RbxVariant::Vector3int16)
        }
        RbxVariantType::UDim => json_to_rbx_udim(value).map(RbxVariant::UDim),
        RbxVariantType::UDim2 => json_to_rbx_udim2(value).map(RbxVariant::UDim2),
        RbxVariantType::Color3 => json_to_rbx_color3(value).map(RbxVariant::Color3),
        RbxVariantType::Color3uint8 => json_to_rbx_color3(value)
            .map(RbxColor3uint8::from)
            .map(RbxVariant::Color3uint8),
        RbxVariantType::BrickColor => json_to_rbx_brick_color(value).map(RbxVariant::BrickColor),
        RbxVariantType::CFrame => json_to_rbx_cframe(value).map(RbxVariant::CFrame),
        RbxVariantType::OptionalCFrame => {
            if value.is_null() {
                Some(RbxVariant::OptionalCFrame(None))
            } else {
                json_to_rbx_cframe(value).map(|cframe| RbxVariant::OptionalCFrame(Some(cframe)))
            }
        }
        RbxVariantType::Rect => json_to_rbx_rect(value).map(RbxVariant::Rect),
        RbxVariantType::NumberRange => json_to_rbx_number_range(value).map(RbxVariant::NumberRange),
        RbxVariantType::NumberSequence => {
            json_to_rbx_number_sequence(value).map(RbxVariant::NumberSequence)
        }
        RbxVariantType::ColorSequence => {
            json_to_rbx_color_sequence(value).map(RbxVariant::ColorSequence)
        }
        RbxVariantType::Font => json_to_rbx_font(value).map(RbxVariant::Font),
        RbxVariantType::Enum | RbxVariantType::EnumItem => {
            json_to_rbx_enum_variant(value, None, database)
        }
        RbxVariantType::PhysicalProperties => {
            json_to_rbx_physical_properties(value).map(RbxVariant::PhysicalProperties)
        }
        RbxVariantType::Axes => json_to_rbx_axes(value).map(RbxVariant::Axes),
        RbxVariantType::Faces => json_to_rbx_faces(value).map(RbxVariant::Faces),
        RbxVariantType::Ray => json_to_rbx_ray(value).map(RbxVariant::Ray),
        RbxVariantType::MaterialColors => json_binary_payload(value, "MaterialColors")
            .and_then(|bytes| RbxMaterialColors::decode(&bytes).ok())
            .map(RbxVariant::MaterialColors),
        RbxVariantType::SharedString => json_binary_payload(value, "SharedString")
            .map(RbxSharedString::new)
            .map(RbxVariant::SharedString),
        RbxVariantType::NetAssetRef => json_binary_payload(value, "NetAssetRef")
            .map(RbxNetAssetRef::new)
            .map(RbxVariant::NetAssetRef),
        RbxVariantType::Region3 => json_to_rbx_region3(value).map(RbxVariant::Region3),
        RbxVariantType::Region3int16 => {
            json_to_rbx_region3int16(value).map(RbxVariant::Region3int16)
        }
        RbxVariantType::UniqueId => json_to_rbx_unique_id(value).map(RbxVariant::UniqueId),
        RbxVariantType::SecurityCapabilities => {
            json_to_rbx_security_capabilities(value).map(RbxVariant::SecurityCapabilities)
        }
        _ => None,
    }
}

/// The address of an asset given by its bare number.
fn json_asset_uri(value: &Value) -> Option<String> {
    let id = match value {
        Value::String(text) if text.bytes().all(|byte| byte.is_ascii_digit()) => text.parse().ok(),
        value => value.as_u64(),
    }?;
    Some(format!("rbxassetid://{id}"))
}

fn json_name_list_bits(value: &Value, key: &str, names: &[(u8, &str)]) -> Option<u8> {
    let mut bits = 0u8;
    for item in json_list(value.get(key).unwrap_or(value))?.iter() {
        let name = item.as_str()?;
        let (bit, _) = names.iter().find(|(_, candidate)| *candidate == name)?;
        bits |= bit;
    }
    Some(bits)
}

pub(crate) fn json_to_rbx_axes(value: &Value) -> Option<RbxAxes> {
    RbxAxes::from_bits(json_name_list_bits(value, "axes", &AXIS_NAMES)?)
}

pub(crate) fn json_to_rbx_faces(value: &Value) -> Option<RbxFaces> {
    RbxFaces::from_bits(json_name_list_bits(value, "faces", &FACE_NAMES)?)
}

pub(crate) fn json_to_rbx_ray(value: &Value) -> Option<RbxRay> {
    let Some(object) = value.as_object() else {
        let [x, y, z, dx, dy, dz] = json_number_list(value)?.try_into().ok()?;
        return Some(RbxRay::new(vector3([x, y, z]), vector3([dx, dy, dz])));
    };
    Some(RbxRay::new(
        json_to_rbx_vector3(object.get("origin")?)?,
        json_to_rbx_vector3(object.get("direction")?)?,
    ))
}

pub(crate) fn binary_payload_json(kind: &str, bytes: &[u8]) -> Value {
    json!({ "_type": kind, "base64": base64::encode(bytes) })
}

pub(crate) fn json_binary_payload(value: &Value, kind: &str) -> Option<Vec<u8>> {
    let held = crate::settings::held::resolve(value);
    let object = held.as_object()?;
    if object.get("_type").and_then(Value::as_str) != Some(kind) {
        return None;
    }
    base64::decode(object.get("base64")?.as_str()?).ok()
}

fn json_to_rbx_unique_id(value: &Value) -> Option<RbxUniqueId> {
    let object = value.as_object()?;
    if object.get("_type").and_then(Value::as_str) != Some("UniqueId") {
        return None;
    }
    object.get("value")?.as_str()?.parse().ok()
}

fn json_to_rbx_security_capabilities(value: &Value) -> Option<RbxSecurityCapabilities> {
    let object = value.as_object()?;
    if object.get("_type").and_then(Value::as_str) != Some("SecurityCapabilities") {
        return None;
    }
    let bits = object.get("bits")?;
    let bits = bits
        .as_str()
        .and_then(|bits| bits.parse::<u64>().ok())
        .or_else(|| bits.as_u64())?;
    Some(RbxSecurityCapabilities::from_bits(bits))
}

fn json_to_rbx_region3(value: &Value) -> Option<RbxRegion3> {
    let object = value.as_object()?;
    Some(RbxRegion3::new(
        json_to_rbx_vector3(object.get("min")?)?,
        json_to_rbx_vector3(object.get("max")?)?,
    ))
}

fn json_to_rbx_region3int16(value: &Value) -> Option<RbxRegion3int16> {
    let object = value.as_object()?;
    Some(RbxRegion3int16::new(
        json_to_rbx_vector3int16(object.get("min")?)?,
        json_to_rbx_vector3int16(object.get("max")?)?,
    ))
}

fn json_to_rbx_inferred_variant(
    value: &Value,
    database: &ReflectionDatabase<'_>,
    refs: &BytecodeModelExportRefs,
) -> Option<RbxVariant> {
    match value {
        Value::Bool(value) => Some(RbxVariant::Bool(*value)),
        Value::Number(_) => json_f64(value).map(RbxVariant::Float64),
        Value::String(value) => Some(RbxVariant::String(value.clone())),
        Value::Object(object) => match object.get("_type").and_then(Value::as_str) {
            Some("Int32") => json_i32(object.get("value")?).map(RbxVariant::Int32),
            Some("Int64") => json_i64(object.get("value")?).map(RbxVariant::Int64),
            Some("Float32") => json_f32(object.get("value")?).map(RbxVariant::Float32),
            Some("Float64") => json_f64(object.get("value")?).map(RbxVariant::Float64),
            Some("Float") => json_f64(value).map(RbxVariant::Float64),
            Some("ContentId") => json_string_or_wrapped(value, "ContentId")
                .map(|text| RbxVariant::ContentId(RbxContentId::from(text))),
            Some("Content") => json_to_rbx_content(value, refs).map(RbxVariant::Content),
            Some("Vector2") => json_to_rbx_vector2(value).map(RbxVariant::Vector2),
            Some("Vector3") => json_to_rbx_vector3(value).map(RbxVariant::Vector3),
            Some("Vector2int16") => json_to_rbx_vector2int16(value).map(RbxVariant::Vector2int16),
            Some("Vector3int16") => json_to_rbx_vector3int16(value).map(RbxVariant::Vector3int16),
            Some("BinaryString") => json_binary_string(value).map(RbxVariant::BinaryString),
            Some("UDim") => json_to_rbx_udim(value).map(RbxVariant::UDim),
            Some("UDim2") => json_to_rbx_udim2(value).map(RbxVariant::UDim2),
            Some("Color3") => json_to_rbx_color3(value).map(RbxVariant::Color3),
            Some("Color3uint8") => json_to_rbx_color3(value)
                .map(RbxColor3uint8::from)
                .map(RbxVariant::Color3uint8),
            Some("BrickColor") => json_to_rbx_brick_color(value).map(RbxVariant::BrickColor),
            Some("CFrame") => json_to_rbx_cframe(value).map(RbxVariant::CFrame),
            Some("OptionalCFrame") => {
                json_to_rbx_cframe(value).map(|value| RbxVariant::OptionalCFrame(Some(value)))
            }
            Some("Rect") => json_to_rbx_rect(value).map(RbxVariant::Rect),
            Some("NumberRange") => json_to_rbx_number_range(value).map(RbxVariant::NumberRange),
            Some("NumberSequence") => {
                json_to_rbx_number_sequence(value).map(RbxVariant::NumberSequence)
            }
            Some("ColorSequence") => {
                json_to_rbx_color_sequence(value).map(RbxVariant::ColorSequence)
            }
            Some("PhysicalProperties") => {
                json_to_rbx_physical_properties(value).map(RbxVariant::PhysicalProperties)
            }
            Some("Font") => json_to_rbx_font(value).map(RbxVariant::Font),
            Some("Axes") => json_to_rbx_axes(value).map(RbxVariant::Axes),
            Some("Faces") => json_to_rbx_faces(value).map(RbxVariant::Faces),
            Some("Ray") => json_to_rbx_ray(value).map(RbxVariant::Ray),
            Some("MaterialColors") => json_binary_payload(value, "MaterialColors")
                .and_then(|bytes| RbxMaterialColors::decode(&bytes).ok())
                .map(RbxVariant::MaterialColors),
            Some("SharedString") => json_binary_payload(value, "SharedString")
                .map(RbxSharedString::new)
                .map(RbxVariant::SharedString),
            Some("NetAssetRef") => json_binary_payload(value, "NetAssetRef")
                .map(RbxNetAssetRef::new)
                .map(RbxVariant::NetAssetRef),
            Some("Region3") => json_to_rbx_region3(value).map(RbxVariant::Region3),
            Some("Region3int16") => json_to_rbx_region3int16(value).map(RbxVariant::Region3int16),
            Some("UniqueId") => json_to_rbx_unique_id(value).map(RbxVariant::UniqueId),
            Some("SecurityCapabilities") => {
                json_to_rbx_security_capabilities(value).map(RbxVariant::SecurityCapabilities)
            }
            Some("Enum" | "EnumItem") => json_to_rbx_enum_variant(value, None, database),
            Some("Ref") => Some(RbxVariant::Ref(json_to_rbx_ref(value, refs))),
            // A store decodes a font without its type, and other values under
            // the name of theirs (`{"BrickColor":21}`).
            None if object.contains_key("family") => json_to_rbx_font(value).map(RbxVariant::Font),
            None if object.len() == 1 => {
                let (kind, value) = object.iter().next()?;
                let value_type = value_type_named(kind).filter(|value_type| {
                    is_composite_value_type(*value_type)
                        || ScalarType::of(*value_type).is_some()
                        || matches!(
                            value_type,
                            RbxVariantType::ContentId | RbxVariantType::EnumItem
                        )
                })?;
                json_to_rbx_variant_for_type(value, value_type, database, refs)
            }
            _ => None,
        },
        _ => None,
    }
}

fn value_type_named(name: &str) -> Option<RbxVariantType> {
    serde_json::from_value(name.into()).ok()
}

/// The value that a store keeps for a property, or for an attribute where no
/// class is given; none for a reference.
pub(crate) fn project_variant(
    class_name: Option<&str>,
    name: &str,
    value: &Value,
) -> Option<RbxVariant> {
    let database = rbx_reflection_database::get().ok()?;
    let descriptor =
        class_name.and_then(|class_name| rbx_property_descriptor(database, class_name, name));
    let refs = BytecodeModelExportRefs::default();
    json_to_rbx_property_variant(value, descriptor, database, &refs)
        .filter(|variant| !matches!(variant, RbxVariant::Ref(_)))
}

pub(crate) fn normalize_project_typed_value(
    class_name: Option<&str>,
    property_name: Option<&str>,
    value: &Value,
) -> Result<Value> {
    let database =
        rbx_reflection_database::get().context("Roblox reflection database is unavailable")?;
    let export_refs = BytecodeModelExportRefs::default();
    let descriptor = class_name
        .zip(property_name)
        .and_then(|(class_name, property_name)| {
            rbx_property_descriptor(database, class_name, property_name)
        });
    if value.is_string()
        && descriptor.is_some_and(|property| {
            matches!(property.data_type, RbxDataType::Value(RbxVariantType::Ref))
        })
    {
        return stored_reference(value).context("A reference needs the path of its instance");
    }
    let variant = json_to_rbx_property_variant(value, descriptor, database, &export_refs)
        .or_else(|| serde_json::from_value::<RbxVariant>(value.clone()).ok());
    let Some(variant) = variant else {
        if let (Some(class_name), Some(property_name)) = (class_name, property_name) {
            return typed_store_property_value(class_name, property_name, value.clone());
        }
        if value.is_null() || value.is_boolean() || value.is_number() || value.is_string() {
            return Ok(value.clone());
        }
        bail!("Value cannot be represented as a Roblox property literal");
    };
    let import_refs = BytecodeModelImportRefs::default();
    rbx_variant_to_persisted_settings_json(&variant, descriptor, database, &import_refs)
        .context("Roblox property literal isn't supported by Renium")
}

/// What a store keeps of an edit that sets `name`, the edited property first:
/// each property Studio saves the value under (a UICorner's CornerRadius as
/// four radii, a part's BrickColor as its Color), with its stored form. A null
/// removes them.
pub(crate) fn stored_property_values(
    class_name: &str,
    name: &str,
    value: Value,
) -> Result<Vec<(String, Value)>> {
    let database =
        rbx_reflection_database::get().context("Roblox reflection database is unavailable")?;
    let (saved, value) = saved_property(class_name, name, value)?;
    let value = typed_store_property_value(class_name, &saved, value)?;
    let mut stored = match legacy_property_migration(database, class_name, &saved) {
        Some((_, migration)) if value.is_null() => (migration.new_property_names().iter())
            .map(|name| (name.to_string(), Value::Null))
            .collect(),
        _ => {
            let mut values = Map::from_iter([(saved.clone(), value)]);
            migrate_legacy_property(database, class_name, &saved, &mut values);
            values.into_iter().collect::<Vec<_>>()
        }
    };
    if let [(name, value)] = stored.as_slice()
        && let Some(mirror) = crate::bytecode::decal_texture_mirror(class_name, name)
    {
        stored.push((mirror.to_string(), value.clone()));
    }
    if let Some(other) = other_content_uri_name(class_name, &saved) {
        stored.push((other.to_string(), Value::Null));
    }
    Ok(stored)
}

/// The property Studio saves an edit of `name` under, and the value for it.
/// An older property that Studio still takes and never saves gives its value
/// to the one that replaced it (a TextLabel's Font to FontFace), and an
/// Enum.Font item stands for its font.
pub(crate) fn saved_property(
    class_name: &str,
    name: &str,
    value: Value,
) -> Result<(String, Value)> {
    let database =
        rbx_reflection_database::get().context("Roblox reflection database is unavailable")?;
    let has = |name: &str| rbx_property_descriptor(database, class_name, name).is_some();
    let replacement = match name {
        "Font" => "FontFace",
        "FontSize" => "TextSize",
        "TextWrap" => "TextWrapped",
        "BackgroundColor" => "BackgroundColor3",
        "BorderColor" => "BorderColor3",
        "TextColor" => "TextColor3",
        "SurfaceColor" => "SurfaceColor3",
        "Color" if class_name == "Sparkles" => "SparkleColor",
        "Color" => "Color3",
        "Pitch" => "PlaybackSpeed",
        "MaxDistance" => "RollOffMaxDistance",
        "MinDistance" => "RollOffMinDistance",
        "Transparency" if !has("TextTransparency") && !has("ImageTransparency") => {
            "BackgroundTransparency"
        }
        _ => name,
    };
    let replaced = replacement != name
        && has(replacement)
        && crate::editor::review::is_engine_managed_editor_property(class_name, name, database);
    let saved = if replaced { replacement } else { name }.to_string();
    if value.is_null() {
        return Ok((saved, value));
    }
    let states_family = json_wrapped_value(&value, "Font").get("family").is_some()
        || value.as_str().is_some_and(|text| text.contains(','));
    let names_font = saved == "FontFace"
        && !states_family
        && (replaced || !value.is_object() || value.get("enumType").is_some());
    let value = if names_font {
        let mut font = Map::from_iter([("Font".to_string(), value.clone())]);
        migrate_legacy_property(database, "TextLabel", "Font", &mut font);
        font.remove("FontFace").unwrap_or(value)
    } else if name == "FontSize" {
        let size = value.as_str().or_else(|| value["name"].as_str());
        let pixels = size.and_then(|size| size.rsplit("Size").next()?.parse::<u32>().ok());
        pixels.map_or(value, |pixels| json!(pixels))
    } else if replaced
        && saved.ends_with("Color3")
        && let Some(color) = json_to_rbx_brick_color(&value)
    {
        let color = color.to_color3uint8();
        json!({ "_type": "Color3uint8", "r": color.r, "g": color.g, "b": color.b })
    } else {
        value
    };
    if replaced && saved == "FontFace" && json_to_rbx_font(&value).is_none() {
        return Err(refused_as(name, &value, RbxVariantType::Font));
    }
    Ok((saved, value))
}

/// Store writes keep property values in the form of the property's type. A
/// bare `{x,y,z}` for a Vector3 would reach Studio as a table and fail every
/// push, and a string in a number property would fail the place build.
pub(crate) fn typed_store_property_value(
    class_name: &str,
    property_name: &str,
    value: Value,
) -> Result<Value> {
    if value.is_null() {
        return Ok(value);
    }
    let database =
        rbx_reflection_database::get().context("Roblox reflection database is unavailable")?;
    let known = |database| rbx_property_descriptor(database, class_name, property_name);
    let descriptor = known(database).or_else(|| known(newer_list()?));
    let Some(descriptor) = descriptor else {
        if json_to_rbx_property_variant(&value, None, database, &Default::default()).is_none() {
            return Err(refused_value(
                property_name,
                &value,
                "its type stated, since Renium does not know this property",
                r#"{"Vector3":[1,2,3]}"#,
            ));
        }
        return Ok(value);
    };
    // A property the push skips (hidden, deprecated, read-only or engine
    // managed) would sit in the store and never reach Studio.
    if crate::editor::review::is_engine_managed_editor_property(class_name, property_name, database)
    {
        if property_name == "CanvasPosition" {
            bail!(
                "{class_name}.{property_name} is where the view happens to be scrolled in Studio, so Renium does not sync it; set it in a script: `list.CanvasPosition = Vector2.new(0, 20)`"
            );
        }
        let hint = match property_name {
            "Transparency" => "; set BackgroundTransparency, TextTransparency or ImageTransparency",
            "Position" | "Orientation" | "Rotation" => "; set CFrame",
            "Attributes" => "; set each attribute by its name, as in `-p @Price=5`",
            _ => physical_hint(property_name),
        };
        bail!(
            "{class_name}.{property_name} is hidden or engine-managed in Studio's API, so a push cannot set it{hint}"
        );
    }
    let value_type = match &descriptor.data_type {
        RbxDataType::Enum(enum_name) => {
            let stored = stored_enum_item(&value, enum_name, Some(descriptor), database);
            return stored
                .ok_or_else(|| refused_enum_item(property_name, &value, enum_name, database));
        }
        RbxDataType::Value(value_type) => *value_type,
        _ => return Ok(value),
    };
    // Name and Parent are the record's own fields, which a rename and a move
    // check.
    if matches!(property_name, "Name" | "Parent") {
        return Ok(value);
    }
    if crate::settings::equivalence::plugin_accesses_property_natively(
        database,
        class_name,
        property_name,
    ) {
        let curve = curve_bytes(&value);
        return curve
            .map(|bytes| binary_payload_json("BinaryString", &bytes))
            .ok_or_else(|| {
                let (needs, example) = match property_name.starts_with("Angle") {
                    true => (
                        "a curve of [degrees,volume] points",
                        "[[0,1],[60,1],[180,0.3]]",
                    ),
                    false => (
                        "a curve of [studs,volume] points",
                        "[[0,1],[20,0.5],[80,0]]",
                    ),
                };
                refused_value(property_name, &value, needs, example)
            });
    }
    let stored = if value_type == RbxVariantType::Ref {
        stored_reference(&value)
    } else {
        stored_value(&value, value_type, Some(descriptor), database)
    };
    stored.ok_or_else(|| refused_as(property_name, &value, value_type))
}

/// The bytes of the distance or angle curve of an AudioEmitter or
/// AudioListener: a version of 0, then each point's distance and volume.
fn curve_bytes(value: &Value) -> Option<Vec<u8>> {
    if let Some(bytes) = json_binary_payload(value, "BinaryString") {
        return Some(bytes);
    }
    let points = value
        .as_array()?
        .iter()
        .map(|point| match &point.as_array()?[..] {
            [at, volume] => Some([json_f32(at)?, json_f32(volume)?]),
            _ => None,
        });
    let mut points = points.collect::<Option<Vec<_>>>()?;
    points.sort_by(|left, right| left[0].total_cmp(&right[0]));
    let fits = |[at, volume]: &[f32; 2]| *at >= 0.0 && (0.0..=1.0).contains(volume);
    (points.iter().all(fits)).then(|| {
        [
            vec![0],
            points
                .concat()
                .into_iter()
                .flat_map(f32::to_le_bytes)
                .collect(),
        ]
        .concat()
    })
}

/// The points of a payload that is such a curve.
pub(crate) fn curve_points(value: &Value) -> Option<Vec<[f32; 2]>> {
    let bytes = json_binary_payload(value, "BinaryString")?;
    let (points, []) = bytes.strip_prefix(&[0])?.as_chunks::<8>() else {
        return None;
    };
    let part = |bytes: &[u8]| Some(f32::from_le_bytes(bytes.try_into().ok()?));
    let points = points
        .iter()
        .map(|point| Some([part(&point[..4])?, part(&point[4..])?]));
    let points = points.collect::<Option<Vec<_>>>()?;
    let rises = points.is_sorted_by(|left, right| left[0] < right[0]);
    let fits = |[at, volume]: &[f32; 2]| *at >= 0.0 && (0.0..=1.0).contains(volume);
    (!points.is_empty() && rises && points.iter().all(fits)).then_some(points)
}

/// An attribute as the store keeps it. An attribute has no declared type: one
/// the instance holds as `current` keeps its type unless the value states
/// another, and a new one takes the type the value states.
pub(crate) fn typed_store_attribute_value(
    name: &str,
    current: Option<&Value>,
    value: Value,
) -> Result<Value> {
    let database =
        rbx_reflection_database::get().context("Roblox reflection database is unavailable")?;
    let text = given_text(&value).map(str::to_string);
    if current.is_none()
        && let Some(digits) = text.as_deref().filter(|text| loses_digits(text))
    {
        return Ok(digits.into());
    }
    let name = format!("@{name}");
    let reads = match current {
        Some(Value::String(_)) => Reads::Text,
        Some(_) => Reads::Typed,
        None => Reads::Open,
    };
    let given = reads.read(value)?;
    if given.is_null() {
        return Ok(given);
    }
    let states_type = given.as_object().is_some_and(|object| {
        object.contains_key("_type")
            || object.len() == 1 && object.keys().all(|key| value_type_named(key).is_some())
    });
    if let Some(current) = current {
        match typed_like(&name, current, &given) {
            Err(_) if states_type => {}
            Err(error) if given.is_string() => bail!(
                "{error}, or `-p '{name}={}'` for a string",
                json!({ "String": given })
            ),
            stored => return stored,
        }
    }
    let typed = match given.as_str() {
        Some(string) if text.as_ref().is_some_and(|text| text.starts_with('"')) => {
            return Ok(string.into());
        }
        Some(string) => attribute_from_text(string, text.is_some()),
        None => Some(given.clone()),
    };
    if let Some(Value::Bool(_) | Value::Number(_) | Value::String(_)) = typed {
        return Ok(typed.unwrap_or_default());
    }
    let stored = typed.and_then(|typed| {
        let variant = json_to_rbx_attribute_variant(&typed, database, &Default::default())?;
        if let RbxVariant::EnumItem(item) = &variant
            && !is_item_of_enum(&variant, &item.ty, database)
        {
            return None;
        }
        let attributes = RbxAttributes::new().with(&*name, variant);
        attributes.to_writer(&mut std::io::sink()).ok()?;
        rbx_attributes_to_settings_map(&attributes, database, &Default::default(), false)
            .remove(&name)
    });
    stored.ok_or_else(|| {
        let stated = given.as_object().and_then(|object| {
            let only = object.keys().next().filter(|_| object.len() == 1);
            (object.get("_type").and_then(Value::as_str)).or(only.map(String::as_str))
        });
        let types = [
            "Vector3",
            "Color3",
            "Vector2",
            "UDim",
            "UDim2",
            "Rect",
            "NumberRange",
            "CFrame",
            "NumberSequence",
            "ColorSequence",
            "BrickColor",
            "Font",
            "EnumItem",
        ];
        if let Some(kind) = types.iter().find(|kind| stated == Some(**kind))
            && let Some(value_type) = value_type_named(kind)
        {
            let (_, example) = value_example(value_type);
            let example = format!("{{{kind:?}:{example}}}");
            return refused_value(&name, &given, &format!("a whole {kind}"), &example);
        }
        let needs = "a number, a string, true, false or a value with its type";
        if given.is_string() {
            let example = json!({ "String": given }).to_string();
            return refused_value(&name, &given, needs, &example);
        }
        let fitting = types[..7].iter().filter(|kind| {
            let typed = json!({ **kind: given });
            json_to_rbx_attribute_variant(&typed, database, &Default::default()).is_some()
        });
        let forms = fitting
            .map(|kind| format!("`-p '{name}={}'`", json!({ *kind: given })))
            .collect::<Vec<_>>();
        if forms.is_empty() {
            return refused_value(&name, &given, needs, r#"{"Vector3":[1,2,3]}"#);
        }
        anyhow!(
            "{name} cannot tell the type of {given}; write {}",
            forms.join(" or ")
        )
    })
}

/// Whether `text` is all digits and no number gives them back: `007`,
/// `+49123`, an id of 20 digits.
fn loses_digits(text: &str) -> bool {
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    digits.chars().all(|digit| digit.is_ascii_digit())
        && (text.parse::<f64>()).is_ok_and(|number| number.to_string() != text)
}

/// The type of `stored`, the value of a new attribute, where the text it was
/// `given` as could also be read as another: `5`, `true` and `1,2,3` as text,
/// `007` as a number.
pub(crate) fn guessed_type<'a>(given: &Value, stored: &'a Value) -> Option<&'a str> {
    let bare = given_text(given);
    let text = bare.or(given.as_str())?;
    if text.starts_with('"')
        || names_constructor(text)
        || serde_json::from_str::<Map<String, Value>>(text).is_ok()
    {
        return None;
    }
    match stored {
        Value::String(_) => (bare?.parse::<f64>()).is_ok().then_some("string"),
        Value::Number(_) => Some("number"),
        Value::Bool(_) => Some("boolean"),
        _ => stored["_type"].as_str(),
    }
}

/// The value the text of a new attribute stands for, as `value_text` prints
/// values: `1,2` a Vector2, `1,2,3` a Vector3, `#ff8800` a Color3,
/// `{.5,0},{.5,0}` a UDim2, `1,2,3;0,90,0` a CFrame, `Enum.Material.Neon` its
/// item, and other text a string; `bare` text, which no quotes make a string,
/// also a number. None for a list that says no type and for broken JSON.
fn attribute_from_text(text: &str, bare: bool) -> Option<Value> {
    if bare {
        if let Some(number) = number_from_text(text) {
            return Some(number);
        }
        if let Ok(number) = text.parse::<f64>() {
            return Some(json_number_f64(number));
        }
    }
    let given = Value::from(text);
    if let Some((enum_name, item)) = text.strip_prefix("Enum.").and_then(|t| t.split_once('.')) {
        return Some(json!({ "EnumItem": { "enumType": enum_name, "name": item } }));
    }
    let numbers = json_number_list(&given).map_or(0, |numbers| numbers.len());
    let kind = match numbers {
        0 if json_to_rbx_color3(&given).is_some() => "Color3",
        0 if text.starts_with(['[', '{']) && text.contains('"') => return None,
        0 | 1 => {
            return Some(with_line_breaks(text).into())
                .filter(|_| bare)
                .or(Some(given));
        }
        4 if text.starts_with('{') => "UDim2",
        _ if text.starts_with(['[', '{']) => return None,
        2 => "Vector2",
        3 => "Vector3",
        6 if text.contains(';') => "CFrame",
        _ => return None,
    };
    Some(json!({ kind: given }))
}

/// `given` in the stored form of the type that `current` has, or the refusal
/// of it as that type.
pub(crate) fn typed_like(name: &str, current: &Value, given: &Value) -> Result<Value> {
    let database =
        rbx_reflection_database::get().context("Roblox reflection database is unavailable")?;
    value_like(current, given).ok_or_else(|| {
        match json_to_rbx_inferred_variant(current, database, &Default::default()) {
            Some(RbxVariant::EnumItem(item)) => refused_enum_item(name, given, &item.ty, database),
            Some(variant) => refused_as(name, given, variant.ty()),
            None => refused_value(name, given, "a value of its type", &current.to_string()),
        }
    })
}

/// `given` in the stored form of the type that the stored value `current` has.
pub(crate) fn value_like(current: &Value, given: &Value) -> Option<Value> {
    let database = rbx_reflection_database::get().ok()?;
    match json_to_rbx_inferred_variant(current, database, &Default::default())? {
        RbxVariant::EnumItem(item) => {
            let mut stored = stored_enum_item(given, &item.ty, None, database)?;
            stored["enumType"] = current.get("enumType")?.clone();
            Some(stored)
        }
        variant => stored_value(given, variant.ty(), None, database),
    }
}

/// An instance reference written as a target ("SoundService.SFX",
/// "Lobby.Pad[2]" for the second of two pads of the same service, a name or an
/// id) becomes a path reference, which the store command then completes with
/// its target.
fn stored_reference(value: &Value) -> Option<Value> {
    let Some(path) = value.as_str() else {
        let is_reference = value["_type"] == "Ref" || value.get("Ref").is_some();
        return is_reference.then(|| value.clone());
    };
    let (segments, ordinals) = crate::bytecode::split_inline_ordinals(
        path.split('.')
            .filter(|segment| !segment.is_empty())
            .skip_while(|segment| *segment == "game")
            .map(str::to_string)
            .collect(),
    );
    if segments.is_empty() {
        return None;
    }
    let mut reference = json!({ "_type": "Ref", "pathSegments": segments });
    if !ordinals.is_empty() {
        reference["pathOrdinals"] = json!(ordinals);
    }
    Some(reference)
}

/// An enum item in its canonical form, so the stores and Studio compare equal,
/// of a plain item name, a number or a partial EnumItem object. A number that
/// is no item of the enum, or an item of another enum, would be written to the
/// place as it is, so both give None like an unknown name.
fn stored_enum_item(
    value: &Value,
    enum_name: &str,
    descriptor: Option<&RbxPropertyDescriptor<'_>>,
    database: &ReflectionDatabase<'_>,
) -> Option<Value> {
    let names_other = |text: &str| {
        let named = text
            .strip_prefix("Enum.")
            .and_then(|text| text.split_once('.'));
        named.is_some_and(|(named, _)| named != enum_name)
    };
    if value.as_str().is_some_and(names_other) {
        return None;
    }
    let value = json_wrapped_value(value, "EnumItem");
    let variant = json_to_rbx_enum_variant(value, Some(enum_name), database)
        .filter(|variant| is_item_of_enum(variant, enum_name, database))?;
    rbx_variant_to_persisted_settings_json(&variant, descriptor, database, &Default::default())
}

/// `value` as the store keeps it for a type, or None where the type cannot
/// take it.
fn stored_value(
    value: &Value,
    value_type: RbxVariantType,
    descriptor: Option<&RbxPropertyDescriptor<'_>>,
    database: &ReflectionDatabase<'_>,
) -> Option<Value> {
    if let Some(scalar) = ScalarType::of(value_type) {
        return scalar.stored(value);
    }
    let named = match (value_type, value.as_str()) {
        (RbxVariantType::Tags, Some(text)) => Some(tags_from_text(text)),
        _ => None,
    };
    let value = named
        .as_ref()
        .unwrap_or(json_wrapped_value(value, &format!("{value_type:?}")));
    let variant = json_to_rbx_variant_for_type(value, value_type, database, &Default::default())?;
    let whole = |mut times: Vec<f32>| {
        times.is_sorted() && times.first() == Some(&0.0) && times.pop() == Some(1.0)
    };
    let takes = match &variant {
        RbxVariant::NumberSequence(sequence) => whole(
            sequence
                .keypoints
                .iter()
                .map(|keypoint| keypoint.time)
                .collect(),
        ),
        RbxVariant::ColorSequence(sequence) => whole(
            sequence
                .keypoints
                .iter()
                .map(|keypoint| keypoint.time)
                .collect(),
        ),
        // What is no asset id reads as a reference that leads nowhere.
        RbxVariant::Content(content) => {
            !matches!(content.value(), rbx_dom_weak::types::ContentType::Object(_))
        }
        _ => true,
    };
    if !takes {
        return None;
    }
    let converted = is_composite_value_type(value_type)
        || matches!(
            value_type,
            RbxVariantType::Content | RbxVariantType::ContentId | RbxVariantType::Tags
        );
    if !converted {
        return Some(value.clone());
    }
    rbx_variant_to_persisted_settings_json(&variant, descriptor, database, &Default::default())
}

/// The refusal of a value, with one assignment the property takes.
pub(crate) fn refused_value(
    name: &str,
    value: &Value,
    needs: &str,
    example: &str,
) -> anyhow::Error {
    let word = serde_json::from_str::<String>(example)
        .ok()
        .filter(|word| word.chars().all(char::is_alphanumeric) && word != "text");
    let assignment = match word {
        Some(word) => format!("{name}={word}"),
        None if example.contains(['"', '[']) => format!("'{name}={example}'"),
        None => format!("{name}={example}"),
    };
    let name = name.trim_end_matches(['+', '-', '*', '/']);
    anyhow!("{name} needs {needs}, got {value}; for example `-p {assignment}`")
}

/// The refusal of a value a type does not take.
fn refused_as(name: &str, value: &Value, value_type: RbxVariantType) -> anyhow::Error {
    if value_type == RbxVariantType::Font {
        let text = value.as_str().and_then(|text| text.split(',').next());
        let font = json_wrapped_value(value, "Font");
        let family = text.or_else(|| font.get("family")?.as_str());
        if let Some(family) = family.filter(|family| !family.contains(':'))
            && font_family(family).is_none()
        {
            let nearest = crate::bytecode::closest_property_names(family, FONT_FAMILIES);
            let nearest = match nearest.as_slice() {
                [] => format!("for example `-p {name}=Montserrat,Bold`"),
                nearest => format!("nearest: {}", nearest.join(", ")),
            };
            return anyhow!("{name}: Roblox has no font family {family}; {nearest}");
        }
    }
    let (needs, example) = value_example(value_type);
    refused_value(name, value, needs, example)
}

fn refused_enum_item(
    name: &str,
    value: &Value,
    enum_name: &str,
    database: &ReflectionDatabase<'_>,
) -> anyhow::Error {
    let given = value.as_str().map(enum_tail).unwrap_or_default();
    let items = database.enums.get(enum_name).map(|item| &item.items);
    let names = items.into_iter().flatten().map(|(name, _)| &**name);
    let nearest = crate::bytecode::closest_property_names(given, names);
    let first = || {
        let first = items
            .into_iter()
            .flatten()
            .min_by_key(|(_, number)| **number);
        first.map(|(name, _)| name.to_string())
    };
    let example = nearest.into_iter().next().filter(|_| !given.is_empty());
    let example = example.or_else(first).unwrap_or_default();
    let needs = format!("an Enum.{enum_name} item");
    refused_value(name, value, &needs, &format!("{example:?}"))
}

/// What a value of a type is, in words, and one in JSON.
pub(crate) fn value_example(value_type: RbxVariantType) -> (&'static str, &'static str) {
    match value_type {
        RbxVariantType::Bool => ("true or false", "true"),
        RbxVariantType::Int32 => ("a whole number that fits 32 bits", "5"),
        RbxVariantType::Int64 => ("a whole number", "5"),
        RbxVariantType::Float32 | RbxVariantType::Float64 => ("a number", "0.5"),
        RbxVariantType::String | RbxVariantType::BinaryString => ("a string", r#""text""#),
        RbxVariantType::Content | RbxVariantType::ContentId => {
            ("an asset id", r#""rbxassetid://1818""#)
        }
        RbxVariantType::Tags => ("a list of tags", r#"["Enemy"]"#),
        RbxVariantType::Ref => (
            "the path of an instance, or null for none",
            r#""Workspace.Lobby.Pad""#,
        ),
        RbxVariantType::Vector2 | RbxVariantType::Vector2int16 => ("a Vector2", "[10,20]"),
        RbxVariantType::Vector3 | RbxVariantType::Vector3int16 => ("a Vector3", "[1,2,3]"),
        RbxVariantType::UDim => ("a UDim, scale and whole offset", "[0,12]"),
        RbxVariantType::UDim2 => (
            "a UDim2, scale and whole offset for x and y",
            "[0.5,0,0.5,-20]",
        ),
        RbxVariantType::Color3 | RbxVariantType::Color3uint8 => {
            ("a Color3, #ff8800 or r, g and b", "[255,136,0]")
        }
        RbxVariantType::BrickColor => ("the name or number of a BrickColor", r#""Bright red""#),
        RbxVariantType::CFrame | RbxVariantType::OptionalCFrame => (
            "a CFrame, a position and an orientation in degrees",
            "[[1,2,3],[0,90,0]]",
        ),
        RbxVariantType::Rect => ("a Rect, min x and y and max x and y", "[8,8,24,24]"),
        RbxVariantType::NumberRange => ("a NumberRange, min and max", "[1,2]"),
        RbxVariantType::NumberSequence => (
            "a NumberSequence, values or [time,value] from time 0 to 1",
            "[[0,1],[0.3,0],[1,1]]",
        ),
        RbxVariantType::ColorSequence => (
            "a ColorSequence, colors or [time,color] from time 0 to 1",
            "[[0,[255,0,0]],[1,[0,0,255]]]",
        ),
        RbxVariantType::PhysicalProperties => (
            "\"Default\" or density, friction, elasticity and the weights of the last two",
            "[0.7,0.3,0.5,1,1]",
        ),
        RbxVariantType::Font => ("a font family with its weight", r#""Montserrat,Bold""#),
        RbxVariantType::Axes => ("a list of axes", r#"["X","Y"]"#),
        RbxVariantType::Faces => ("a list of faces", r#"["Top","Front"]"#),
        RbxVariantType::Ray => ("a Ray, origin and direction", "[[0,0,0],[0,-1,0]]"),
        RbxVariantType::EnumItem => ("an enum item", r#"{"enumType":"Material","name":"Neon"}"#),
        RbxVariantType::MaterialColors => (
            "a color for each material to change",
            r##"{"Grass":"#6a7f3f"}"##,
        ),
        _ => ("binary data", r#"{"_type":"SharedString","base64":"AAAA"}"#),
    }
}

/// The property types a plain JSON bool, number or string is stored as.
#[derive(Clone, Copy)]
enum ScalarType {
    Bool,
    Int32,
    Int64,
    Float,
    String,
}

impl ScalarType {
    fn of(value_type: RbxVariantType) -> Option<Self> {
        match value_type {
            RbxVariantType::Bool => Some(Self::Bool),
            RbxVariantType::Int32 => Some(Self::Int32),
            RbxVariantType::Int64 => Some(Self::Int64),
            RbxVariantType::Float32 | RbxVariantType::Float64 => Some(Self::Float),
            RbxVariantType::String => Some(Self::String),
            _ => None,
        }
    }

    /// The value as the store keeps it for a property of this type, or None
    /// when the property cannot take it: a mistyped value in a store fails
    /// the place build and every push. The two conversions are the ones
    /// Studio's own setters make: a number becomes the text of a string
    /// property, and a string that is one finite number becomes the number
    /// of a number property. A typed number (`{"_type":"Int64","value":5}`)
    /// and a wrapped string (`{"String":"text"}`), which a place build reads
    /// as well, are stored as the number or the string they hold.
    fn stored(self, value: &Value) -> Option<Value> {
        let number = || match value {
            Value::String(text) => number_from_text(text),
            _ => Some(typed_number(value))
                .filter(|number| number.is_number())
                .cloned(),
        };
        match self {
            Self::Bool => value.is_boolean().then(|| value.clone()),
            Self::Int32 => json_i32(&number()?).map(Value::from),
            Self::Int64 => json_i64(&number()?).map(Value::from),
            // The stores keep a non-finite number as a typed object.
            Self::Float => number().or_else(|| {
                let endless = value.as_str().map(number_in_text);
                let endless = endless.unwrap_or_else(|| nonfinite_float_from_json(value));
                endless.map(json_number_f64)
            }),
            Self::String => match value {
                Value::Number(number) => Some(Value::String(match number.as_f64() {
                    Some(float) if number.is_f64() => float.to_string(),
                    _ => number.to_string(),
                })),
                _ => json_string_or_wrapped(value, "String").map(Value::from),
            },
        }
    }
}

/// The number a string holds when the whole string is one finite number.
fn number_from_text(text: &str) -> Option<Value> {
    if let Ok(integer) = text.parse::<i64>() {
        return Some(Value::from(integer));
    }
    text.parse::<f64>()
        .ok()
        .and_then(serde_json::Number::from_f64)
        .map(Value::Number)
}

fn is_composite_value_type(value_type: RbxVariantType) -> bool {
    matches!(
        value_type,
        RbxVariantType::Vector2
            | RbxVariantType::Vector3
            | RbxVariantType::Vector2int16
            | RbxVariantType::Vector3int16
            | RbxVariantType::UDim
            | RbxVariantType::UDim2
            | RbxVariantType::Color3
            | RbxVariantType::Color3uint8
            | RbxVariantType::CFrame
            | RbxVariantType::OptionalCFrame
            | RbxVariantType::Rect
            | RbxVariantType::NumberRange
            | RbxVariantType::NumberSequence
            | RbxVariantType::ColorSequence
            | RbxVariantType::PhysicalProperties
            | RbxVariantType::BrickColor
            | RbxVariantType::Font
            | RbxVariantType::Axes
            | RbxVariantType::Faces
            | RbxVariantType::Ray
    )
}

fn json_attributes_to_rbx(
    attributes: &Map<String, Value>,
    database: &ReflectionDatabase<'_>,
    refs: &BytecodeModelExportRefs,
) -> Result<RbxAttributes> {
    let mut out = RbxAttributes::new();
    for (name, value) in attributes {
        if unresolved_model_export_reference(value, refs)
            .with_context(|| format!("Attribute {name} contains an invalid reference"))?
            .is_some()
        {
            bail!("Attribute {name} contains a reference outside the model");
        }
        // Studio saves the whole numbers it marks a place with as integers.
        let marked = (is_engine_managed_attribute(name) && value.is_i64())
            .then(|| json_i32(value))
            .flatten();
        let variant = match marked {
            Some(number) => RbxVariant::Int32(number),
            None => json_to_rbx_attribute_variant(value, database, refs)
                .with_context(|| format!("Attribute {name} has an unsupported value"))?,
        };
        out.insert(name.clone(), variant);
    }
    Ok(out)
}

pub(crate) fn json_to_rbx_attribute_variant(
    value: &Value,
    database: &ReflectionDatabase<'_>,
    refs: &BytecodeModelExportRefs,
) -> Option<RbxVariant> {
    let variant = json_to_rbx_inferred_variant(value, database, refs)?;
    if matches!(
        variant,
        RbxVariant::Ref(_)
            | RbxVariant::Content(_)
            | RbxVariant::ContentId(_)
            | RbxVariant::Tags(_)
            | RbxVariant::Attributes(_)
    ) {
        None
    } else {
        Some(variant)
    }
}

fn json_object(value: &Value) -> Option<&Map<String, Value>> {
    value.as_object()
}

fn json_wrapped_value<'a>(value: &'a Value, wrapper_name: &str) -> &'a Value {
    value
        .as_object()
        .and_then(|object| object.get(wrapper_name))
        .unwrap_or(value)
}

fn json_string_or_wrapped<'a>(value: &'a Value, wrapper_name: &str) -> Option<&'a str> {
    value.as_str().or_else(|| {
        let object = value.as_object()?;
        object
            .get(wrapper_name)
            .and_then(Value::as_str)
            .or_else(|| object.get("value").and_then(Value::as_str))
    })
}

/// A text, also one that was stored as bytes: a place keeps both alike, so a
/// Renium that did not know the property yet could not tell which it is.
fn text_or_its_bytes(value: &Value, wrapper_name: &str) -> Option<String> {
    json_string_or_wrapped(value, wrapper_name)
        .map(str::to_string)
        .or_else(|| String::from_utf8(json_binary_payload(value, "BinaryString")?).ok())
}

pub(crate) fn json_f64(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .filter(|value| value.is_finite())
        .or_else(|| nonfinite_float_from_json(value))
}

/// Model imports keep numeric types as `{"_type":"Float32","value":n}`;
/// a typed descriptor already fixes the type, so only the number matters.
fn typed_number(value: &Value) -> &Value {
    value
        .as_object()
        .filter(|obj| {
            matches!(
                obj.get("_type").and_then(Value::as_str),
                Some("Int32" | "Int64" | "Float32" | "Float64")
            )
        })
        .and_then(|obj| obj.get("value"))
        .unwrap_or(value)
}

fn json_f32(value: &Value) -> Option<f32> {
    json_f64(value).map(|value| value as f32)
}

pub(crate) fn json_i64(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_u64().and_then(|value| i64::try_from(value).ok()))
        .or_else(|| {
            json_f64(value).and_then(|value| {
                let truncated = value.trunc();
                ((truncated - value).abs() < f64::EPSILON).then_some(truncated as i64)
            })
        })
}

fn json_i32(value: &Value) -> Option<i32> {
    json_i64(value).and_then(|value| i32::try_from(value).ok())
}

fn json_u8(value: &Value) -> Option<u8> {
    json_i64(value).and_then(|value| u8::try_from(value).ok())
}

fn json_binary_string(value: &Value) -> Option<RbxBinaryString> {
    if let Some(bytes) = json_binary_payload(value, "BinaryString") {
        return Some(RbxBinaryString::from(bytes));
    }
    if let Some(text) = value.as_str() {
        return Some(RbxBinaryString::from(text.as_bytes().to_vec()));
    }
    let bytes = value
        .as_array()?
        .iter()
        .map(json_u8)
        .collect::<Option<Vec<_>>>()?;
    Some(RbxBinaryString::from(bytes))
}

/// The items of a list, also of one written as text, as `value_text` prints
/// the parts of a value: `1,2,3`, `{.5,0},{.5,0}`, `1,2,3;0,90,0` or
/// `[#ff0000,#0000ff]`. One number is a list of it.
fn json_list(value: &Value) -> Option<Cow<'_, [Value]>> {
    if let Some(items) = value.as_array() {
        return Some(Cow::Borrowed(items));
    }
    if value.is_number() {
        return Some(Cow::Borrowed(std::slice::from_ref(value)));
    }
    let marks = ['[', ']', '{', '}', ',', ';'];
    let mut json = String::from("[");
    for piece in value.as_str()?.split_inclusive(marks) {
        let item = piece.trim_end_matches(marks);
        let mark = &piece[item.len()..];
        let item = item.trim().trim_matches('"');
        if !item.is_empty() {
            let item = number_in_text(item).map_or_else(|| Value::from(item), json_number_f64);
            json.push_str(&item.to_string());
        }
        json.push_str(match mark {
            "{" => "[",
            "}" => "]",
            ";" => ",",
            mark => mark,
        });
    }
    json.push(']');
    let mut items = serde_json::from_str::<Vec<Value>>(&json).ok()?;
    // Brackets around the whole text are those of the list itself.
    if let [Value::Array(inner)] = items.as_mut_slice() {
        items = std::mem::take(inner);
    }
    Some(Cow::Owned(items))
}

/// A number given as text, as `inf` has to be: JSON has none for it.
fn number_in_text(text: &str) -> Option<f64> {
    let number = text.trim().parse::<f64>().ok();
    number.filter(|number| !number.is_nan())
}

/// A number of a composite value.
fn json_component(value: &Value) -> Option<f64> {
    value
        .as_str()
        .map_or_else(|| json_f64(value), number_in_text)
}

/// The numbers of a list and of the lists in it.
pub(crate) fn json_number_list(value: &Value) -> Option<Vec<f64>> {
    fn add(value: &Value, numbers: &mut Vec<f64>) -> Option<()> {
        match value {
            Value::Array(items) => items.iter().try_for_each(|item| add(item, numbers)),
            _ => {
                numbers.push(json_component(value)?);
                Some(())
            }
        }
    }
    let mut numbers = Vec::new();
    (json_list(value)?.iter()).try_for_each(|item| add(item, &mut numbers))?;
    Some(numbers)
}

/// The numbers of a composite value: an object with the fields `names`, or a
/// list of as many numbers.
pub(crate) fn json_numbers<const N: usize>(
    value: &Value,
    kind: &str,
    names: [&str; N],
) -> Option<[f64; N]> {
    let value = json_wrapped_value(value, kind);
    let Some(object) = value.as_object() else {
        return json_number_list(value)?.try_into().ok();
    };
    let mut numbers = [0.0; N];
    for (number, name) in numbers.iter_mut().zip(names) {
        let field = object.get(name);
        *number = json_component(field.or_else(|| object.get(&name.to_uppercase()))?)?;
    }
    Some(numbers)
}

fn whole_number<T: TryFrom<i64>>(number: f64) -> Option<T> {
    T::try_from(json_i64(&number.into())?).ok()
}

fn vector3([x, y, z]: [f64; 3]) -> RbxVector3 {
    RbxVector3::new(x as f32, y as f32, z as f32)
}

fn json_to_rbx_vector2(value: &Value) -> Option<RbxVector2> {
    let [x, y] = json_numbers(value, "Vector2", ["x", "y"])?;
    Some(RbxVector2::new(x as f32, y as f32))
}

fn json_to_rbx_vector3(value: &Value) -> Option<RbxVector3> {
    json_numbers(value, "Vector3", ["x", "y", "z"]).map(vector3)
}

fn json_to_rbx_vector2int16(value: &Value) -> Option<RbxVector2int16> {
    let [x, y] = json_numbers(value, "Vector2int16", ["x", "y"])?;
    Some(RbxVector2int16::new(whole_number(x)?, whole_number(y)?))
}

fn json_to_rbx_vector3int16(value: &Value) -> Option<RbxVector3int16> {
    let [x, y, z] = json_numbers(value, "Vector3int16", ["x", "y", "z"])?;
    Some(RbxVector3int16::new(
        whole_number(x)?,
        whole_number(y)?,
        whole_number(z)?,
    ))
}

fn json_to_rbx_udim(value: &Value) -> Option<RbxUDim> {
    // One whole number is an offset: a padding or a corner radius in pixels.
    let pixels = value
        .as_i64()
        .or_else(|| value.as_str()?.trim().parse().ok());
    let [scale, offset] = match pixels {
        Some(pixels) => [0.0, pixels as f64],
        None => json_numbers(value, "UDim", ["scale", "offset"])?,
    };
    Some(RbxUDim::new(scale as f32, whole_number(offset)?))
}

fn json_to_rbx_udim2(value: &Value) -> Option<RbxUDim2> {
    let names = ["xScale", "xOffset", "yScale", "yOffset"];
    let [xs, xo, ys, yo] = json_numbers(value, "UDim2", names)?;
    Some(RbxUDim2::new(
        RbxUDim::new(xs as f32, whole_number(xo)?),
        RbxUDim::new(ys as f32, whole_number(yo)?),
    ))
}

#[test]
fn a_color_is_read_however_it_is_written() {
    let orange = json_to_rbx_color3(&json!("#ff8800"));
    assert!(orange.is_some());
    for form in [
        json!("#f80"),
        json!("rgb(255, 136, 0)"),
        json!("255, 136, 0"),
        json!([255, 136, 0]),
    ] {
        assert_eq!(json_to_rbx_color3(&form), orange, "{form}");
    }
    assert!(json_to_rbx_color3(&json!("rgb(255, 136)")).is_none());
}

/// `#rrggbb` or `#rgb`, or `[r, g, b]` as 0-1 floats, or as 0-255 bytes when any channel
/// is above 1, so `[255, 170, 0]` and `[1, 0.667, 0]` name the same color, as
/// does `rgb(255, 170, 0)`.
pub(crate) fn json_to_rbx_color3(value: &Value) -> Option<RbxColor3> {
    let value = json_wrapped_value(value, "Color3");
    let css = |text: &str| Some(text.strip_prefix("rgb(")?.strip_suffix(')')?.into());
    let channels: Option<Value> = value.as_str().and_then(css);
    let value = channels.as_ref().unwrap_or(value);
    if let Some(digits) = value.as_str().and_then(|text| text.strip_prefix('#')) {
        let color = u32::from_str_radix(digits, 16).ok()?;
        let [r, g, b] = match digits.len() {
            6 => [color >> 16, color >> 8, color].map(|channel| channel as u8),
            3 => [color >> 8, color >> 4, color].map(|channel| (channel & 15) as u8 * 17),
            _ => return None,
        };
        return Some(RbxColor3uint8::new(r, g, b).into());
    }
    let Some(obj) = json_object(value) else {
        let channels: [f64; 3] = json_number_list(value)?.try_into().ok()?;
        let bytes = channels.iter().any(|channel| *channel > 1.0);
        let scale = if bytes { 255.0 } else { 1.0 };
        let [r, g, b] = channels.map(|channel| channel as f32 / scale);
        return Some(RbxColor3::new(r, g, b));
    };
    if obj.get("r").is_none()
        && obj.get("g").is_none()
        && obj.get("b").is_none()
        && let Some(nested) = obj.get("value").or_else(|| obj.get("color"))
    {
        return json_to_rbx_color3(nested);
    }
    if obj.get("_type").and_then(Value::as_str) == Some("Color3uint8") {
        return Some(RbxColor3::from(RbxColor3uint8::new(
            json_u8(obj.get("r")?)?,
            json_u8(obj.get("g")?)?,
            json_u8(obj.get("b")?)?,
        )));
    }
    let [r, g, b] = json_numbers(value, "Color3", ["r", "g", "b"])?;
    Some(RbxColor3::new(r as f32, g as f32, b as f32))
}

/// `{"number": 21}`, a bare number, or a palette name such as "Bright red".
pub(crate) fn json_to_rbx_brick_color(value: &Value) -> Option<RbxBrickColor> {
    let value = json_wrapped_value(value, "BrickColor");
    if let Some(name) = value.as_str().or_else(|| {
        json_object(value)
            .and_then(|obj| obj.get("name"))
            .and_then(Value::as_str)
    }) {
        return RbxBrickColor::from_name(name);
    }
    let number = json_object(value)
        .and_then(|obj| obj.get("number"))
        .and_then(json_i64)
        .or_else(|| json_i64(value))?;
    let number = u16::try_from(number).ok()?;
    RbxBrickColor::from_number(number)
}

/// The 12 components, or a position with an optional rotation: Studio's
/// Orientation in degrees or the rows of the matrix.
fn json_to_rbx_cframe(value: &Value) -> Option<RbxCFrame> {
    let value = json_wrapped_value(value, "CFrame");
    let field = |names: [&str; 2]| names.into_iter().find_map(|name| value.get(name));
    let numbers = if let Some(components) = value.get("components") {
        json_number_list(components)?
    } else if let Some(position) = field(["position", "Position"]) {
        let mut numbers = json_numbers(position, "Vector3", ["x", "y", "z"])?.to_vec();
        if let Some(rotation) = field(["orientation", "rotation"]) {
            numbers.extend(json_number_list(rotation)?);
        }
        numbers
    } else {
        json_number_list(value)?
    };
    let (position, rotation) = numbers.split_first_chunk::<3>()?;
    let rows = match *rotation {
        [] => [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        [x, y, z] => crate::bytecode::edit::rotation_rows(
            [x, y, z],
            crate::bytecode::edit::ORIENTATION_ORDER,
        ),
        [a, b, c, d, e, f, g, h, i] => [[a, b, c], [d, e, f], [g, h, i]],
        _ => return None,
    };
    let [x, y, z] = rows.map(vector3);
    Some(RbxCFrame::new(vector3(*position), RbxMatrix3::new(x, y, z)))
}

/// `[minX, minY, maxX, maxY]`, or an object with those fields or with `min`
/// and `max`.
fn json_to_rbx_rect(value: &Value) -> Option<RbxRect> {
    let value = json_wrapped_value(value, "Rect");
    if let Some((min, max)) = value.get("min").zip(value.get("max")) {
        return Some(RbxRect::new(
            json_to_rbx_vector2(min)?,
            json_to_rbx_vector2(max)?,
        ));
    }
    let numbers = json_numbers(value, "Rect", ["minX", "minY", "maxX", "maxY"])?;
    let [left, top, right, bottom] = numbers.map(|number| number as f32);
    Some(RbxRect::new(
        RbxVector2::new(left, top),
        RbxVector2::new(right, bottom),
    ))
}

/// `{"min", "max"}` or `[min, max]`; one number is a fixed range.
fn json_to_rbx_number_range(value: &Value) -> Option<RbxNumberRange> {
    let value = json_wrapped_value(value, "NumberRange");
    if let Some([number]) = json_number_list(value).as_deref() {
        return Some(RbxNumberRange::new(*number as f32, *number as f32));
    }
    let [min, max] = json_numbers(value, "NumberRange", ["min", "max"])?;
    Some(RbxNumberRange::new(min as f32, max as f32))
}

/// The keypoints of a sequence as time, value and envelope, given as objects
/// under `keypoints`, as lists of those three, or as values alone, which stand
/// at even times; one value holds from time 0 to 1.
fn json_keypoints<T: Copy>(
    value: &Value,
    kind: &str,
    read: impl Fn(&Value) -> Option<T>,
) -> Option<Vec<(f32, T, f32)>> {
    let value = json_wrapped_value(value, kind);
    let items = json_list(value.get("keypoints").unwrap_or(value));
    let only = items.as_deref().filter(|items| items.len() == 1);
    if let Some(held) = read(value).or_else(|| read(&only?[0])) {
        return Some(vec![(0.0, held, 0.0), (1.0, held, 0.0)]);
    }
    let items = items?;
    let last = items.len().checked_sub(1)?.max(1) as f32;
    let keypoint = |(index, item): (usize, &Value)| {
        let envelope = |envelope: Option<&Value>| envelope.map_or(Some(0.0), json_f32);
        if let Some(time) = item.get("time") {
            let value = item.get("value").or_else(|| item.get("color"))?;
            let envelope = envelope(item.get("envelope").filter(|held| !held.is_null()))?;
            return Some((json_f32(time)?, read(value)?, envelope));
        }
        if let Some(value) = read(item) {
            return Some((index as f32 / last, value, 0.0));
        }
        match item.as_array()?.as_slice() {
            [time, value] => Some((json_f32(time)?, read(value)?, 0.0)),
            [time, value, height] => Some((json_f32(time)?, read(value)?, json_f32(height)?)),
            _ => None,
        }
    };
    items.iter().enumerate().map(keypoint).collect()
}

fn json_to_rbx_number_sequence(value: &Value) -> Option<RbxNumberSequence> {
    let keypoints = json_keypoints(value, "NumberSequence", json_f32)?
        .into_iter()
        .map(|(time, value, envelope)| RbxNumberSequenceKeypoint::new(time, value, envelope))
        .collect();
    Some(RbxNumberSequence { keypoints })
}

pub(crate) fn json_to_rbx_color_sequence(value: &Value) -> Option<RbxColorSequence> {
    let keypoints = json_keypoints(value, "ColorSequence", json_to_rbx_color3)?
        .into_iter()
        .map(|(time, color, _)| RbxColorSequenceKeypoint::new(time, color))
        .collect();
    Some(RbxColorSequence { keypoints })
}

/// `[density, friction, elasticity]`, also with the two weights and the
/// acoustic absorption after them, or an object with those fields; what is
/// left out is 1.
fn json_to_rbx_physical_properties(value: &Value) -> Option<RbxPhysicalProperties> {
    let value = json_wrapped_value(value, "PhysicalProperties");
    if value.as_bool() == Some(false)
        || value.get("customPhysics").and_then(Value::as_bool) == Some(false)
        || (value.as_str()).is_some_and(|text| text.eq_ignore_ascii_case("Default"))
    {
        return Some(RbxPhysicalProperties::Default);
    }
    let names = [
        "density",
        "friction",
        "elasticity",
        "frictionWeight",
        "elasticityWeight",
        "acousticAbsorption",
    ];
    let given = match value.as_object() {
        Some(object) => (names.iter().map_while(|name| object.get(*name)))
            .map(json_f64)
            .collect::<Option<Vec<_>>>()?,
        None => json_number_list(value)?,
    };
    if !matches!(given.len(), 3 | 5 | 6) {
        return None;
    }
    let mut numbers = [1.0; 6];
    for (number, given) in numbers.iter_mut().zip(given) {
        *number = given as f32;
    }
    let [
        density,
        friction,
        elasticity,
        friction_weight,
        elasticity_weight,
        absorption,
    ] = numbers;
    Some(RbxPhysicalProperties::Custom(
        RbxCustomPhysicalProperties::new(
            density,
            friction,
            elasticity,
            friction_weight,
            elasticity_weight,
            absorption,
        ),
    ))
}

/// The families Studio installs, as their files are named.
pub(crate) const FONT_FAMILIES: [&str; 45] = [
    "AccanthisADFStd",
    "AmaticSC",
    "Arial",
    "Arimo",
    "Balthazar",
    "Bangers",
    "BuilderExtended",
    "BuilderMono",
    "BuilderSans",
    "ComicNeueAngular",
    "Creepster",
    "DenkOne",
    "Fondamento",
    "FredokaOne",
    "GothamSSm",
    "GrenzeGotisch",
    "Guru",
    "HighwayGothic",
    "Inconsolata",
    "IndieFlower",
    "JosefinSans",
    "Jura",
    "Kalam",
    "LegacyArial",
    "LegacyArimo",
    "LuckiestGuy",
    "Merriweather",
    "Michroma",
    "Montserrat",
    "NotoSansCJKFallback",
    "Nunito",
    "Oswald",
    "PatrickHand",
    "PermanentMarker",
    "PressStart2P",
    "Roboto",
    "RobotoCondensed",
    "RobotoMono",
    "RomanAntique",
    "Sarpanch",
    "SourceSansPro",
    "SpecialElite",
    "TitilliumWeb",
    "Ubuntu",
    "Zekton",
];

/// The family of Roblox's own that `name` names in any case and spacing.
fn font_family(name: &str) -> Option<&'static str> {
    let name = name.replace(' ', "");
    let mut families = FONT_FAMILIES.into_iter();
    families.find(|family| family.eq_ignore_ascii_case(&name))
}

/// A font object, or `Family`, `Family,Weight` or `Family,Weight,Style` as
/// text. A family without an address is one of Roblox's own.
pub(crate) fn json_to_rbx_font(value: &Value) -> Option<RbxFont> {
    if let Some(text) = value.as_str() {
        let mut parts = text.split(',').map(str::trim);
        let family = parts.next()?;
        let (weight, style) = (parts.next(), parts.next());
        let font = json!({
            "family": family,
            "weight": weight.unwrap_or("Regular"),
            "style": style.unwrap_or("Normal"),
        });
        return json_to_rbx_font(&font).filter(|_| parts.next().is_none());
    }
    let obj = json_object(value)?;
    let family = obj.get("family")?.as_str()?;
    let family = if family.is_empty() || family.contains(':') {
        family.to_string()
    } else {
        format!("rbxasset://fonts/families/{}.json", font_family(family)?)
    };
    let weight = match obj.get("weight") {
        Some(value) => font_weight_from_json(value)?,
        None => RbxFontWeight::default(),
    };
    let style = match obj.get("style") {
        Some(value) => font_style_from_json(value)?,
        None => RbxFontStyle::default(),
    };
    let mut font = RbxFont::new(&family, weight, style);
    font.cached_face_id = obj
        .get("cachedFaceId")
        .or_else(|| obj.get("cached_face_id"))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string);
    Some(font)
}

fn font_weight_from_json(value: &Value) -> Option<RbxFontWeight> {
    if let Some(weight) = json_i64(value).and_then(|value| u16::try_from(value).ok()) {
        return RbxFontWeight::from_u16(weight);
    }
    match enum_tail(value.as_str()?).to_ascii_lowercase().as_str() {
        "thin" => RbxFontWeight::from_u16(100),
        "extralight" => RbxFontWeight::from_u16(200),
        "light" => RbxFontWeight::from_u16(300),
        "regular" => RbxFontWeight::from_u16(400),
        "medium" => RbxFontWeight::from_u16(500),
        "semibold" => RbxFontWeight::from_u16(600),
        "bold" => RbxFontWeight::from_u16(700),
        "extrabold" => RbxFontWeight::from_u16(800),
        "heavy" => RbxFontWeight::from_u16(900),
        other => other.parse::<u16>().ok().and_then(RbxFontWeight::from_u16),
    }
}

fn font_style_from_json(value: &Value) -> Option<RbxFontStyle> {
    if let Some(style) = json_i64(value).and_then(|value| u8::try_from(value).ok()) {
        return RbxFontStyle::from_u8(style);
    }
    match enum_tail(value.as_str()?).to_ascii_lowercase().as_str() {
        "normal" => RbxFontStyle::from_u8(0),
        "italic" => RbxFontStyle::from_u8(1),
        other => other.parse::<u8>().ok().and_then(RbxFontStyle::from_u8),
    }
}

/// Tags as a caller writes them, `Enemy, Boss`, or as `value_text` prints
/// them, `#Enemy #"Final Boss"`.
fn tags_from_text(text: &str) -> Value {
    if !text.starts_with('#') {
        let tags = text.split(',').map(str::trim);
        return tags.filter(|tag| !tag.is_empty()).collect();
    }
    let mut tags = Vec::new();
    let mut rest = text;
    while let Some(tag) = rest.trim_start_matches([' ', ',']).strip_prefix('#') {
        let mut quoted = serde_json::Deserializer::from_str(tag).into_iter::<String>();
        rest = match quoted.next() {
            Some(Ok(name)) => {
                tags.push(name);
                &tag[quoted.byte_offset()..]
            }
            _ => {
                let end = tag.find([' ', ',']).unwrap_or(tag.len());
                tags.push(tag[..end].to_string());
                &tag[end..]
            }
        };
    }
    json!(tags)
}

fn json_to_rbx_tags(value: &Value) -> Option<RbxTags> {
    if let Some(items) = value.as_array() {
        let tags = items.iter().map(|tag| tag.as_str().map(str::to_string));
        return tags.collect::<Option<Vec<_>>>().map(RbxTags::from);
    }
    value.as_str().map(|text| {
        RbxTags::from(
            text.split('\0')
                .filter(|item| !item.is_empty())
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
        )
    })
}

fn json_to_rbx_content(value: &Value, refs: &BytecodeModelExportRefs) -> Option<RbxContent> {
    if value.is_null() {
        return Some(RbxContent::none());
    }
    if let Some(text) = value.as_str() {
        return if text.is_empty() || text.eq_ignore_ascii_case("None") {
            Some(RbxContent::none())
        } else {
            Some(RbxContent::from_uri(text))
        };
    }
    if let Some(object) = value.as_object() {
        if object.get("_type").and_then(Value::as_str) == Some("Content") {
            return json_to_rbx_content(object.get("value")?, refs);
        }
        if let Some(wrapped) = object.get("Content") {
            return json_to_rbx_content(wrapped, refs);
        }
        if let Some(text) = object
            .get("Uri")
            .or_else(|| object.get("uri"))
            .and_then(Value::as_str)
        {
            return Some(RbxContent::from_uri(text));
        }
        if object.get("None").and_then(Value::as_bool) == Some(true) {
            return Some(RbxContent::none());
        }
        if let Some(object_ref) = object.get("Object").or_else(|| object.get("object")) {
            return Some(RbxContent::from_referent(json_to_rbx_ref(object_ref, refs)));
        }
        if object.get("_type").and_then(Value::as_str) == Some("Ref") || object.get("Ref").is_some()
        {
            return Some(RbxContent::from_referent(json_to_rbx_ref(value, refs)));
        }
    }
    Some(RbxContent::from_referent(json_to_rbx_ref(value, refs)))
}

/// The service a reference's path leads into, when it has a path.
fn reference_path_service(object: &Map<String, Value>) -> Option<&str> {
    object
        .get("pathSegments")
        .and_then(Value::as_array)
        .and_then(|segments| segments.first())
        .and_then(Value::as_str)
}

/// Whether a reference's path leads into another service than the one being
/// encoded. Settings ids are unique within a store only, so an id or index
/// of this store that happens to match says nothing about such a target.
fn names_another_service(object: &Map<String, Value>, refs: &BytecodeModelExportRefs) -> bool {
    refs.service
        .is_some_and(|own| reference_path_service(object).is_some_and(|service| service != own))
}

/// The exported instance a reference's settings id names. The id belongs
/// to the store of the service the reference's path leads into, so it is
/// looked up there and nowhere else: an instance of another service with
/// the same id is not the target, and a reference whose service is not
/// exported resolves by nothing. A reference without a path is one of the
/// encoded store, or else of the one store of the build that has the id.
fn model_export_ref_by_settings_id(
    refs: &BytecodeModelExportRefs,
    settings_id: &str,
    path_service: Option<&str>,
) -> Option<RbxRef> {
    let of_service = |service: &str| {
        refs.settings_ids_by_service
            .as_ref()
            .and_then(|by_service| by_service.get(service))
            .and_then(|ids| ids.get(settings_id))
            .copied()
    };
    if let Some(service) = path_service
        && refs.service.is_some_and(|own| own != service)
    {
        return of_service(service);
    }
    refs.by_settings_id
        .get(settings_id)
        .copied()
        .or_else(|| refs.service.and_then(of_service))
        .or_else(|| {
            refs.global_by_settings_id
                .as_ref()
                .filter(|_| path_service.is_none())
                .and_then(|global| global.get(settings_id).copied())
        })
}

fn model_export_ref_by_path_key(refs: &BytecodeModelExportRefs, path_key: &str) -> Option<RbxRef> {
    refs.by_path_key.get(path_key).copied().or_else(|| {
        refs.global_by_path_key
            .as_ref()
            .and_then(|global| global.get(path_key).copied())
    })
}

fn model_export_ref_by_path_segments_key(
    refs: &BytecodeModelExportRefs,
    path_key: &str,
) -> Option<RbxRef> {
    refs.by_path_segments_key
        .get(path_key)
        .copied()
        .flatten()
        .or_else(|| {
            refs.global_by_path_segments_key
                .as_ref()
                .and_then(|global| global.get(path_key).copied().flatten())
        })
}

fn model_export_ref_by_path(
    refs: &BytecodeModelExportRefs,
    segments: &[String],
    ordinals: Option<&[usize]>,
) -> Option<RbxRef> {
    let local = if let Some(ordinals) = ordinals {
        (!refs.by_path_key.is_empty())
            .then(|| instance_path_parts_key(segments, ordinals))
            .and_then(|key| refs.by_path_key.get(&key).copied())
    } else {
        (!refs.by_path_segments_key.is_empty())
            .then(|| instance_path_key(segments))
            .and_then(|key| refs.by_path_segments_key.get(&key).copied().flatten())
    };
    local
        .or_else(|| {
            refs.global_paths
                .as_ref()
                .and_then(|paths| paths.resolve(segments, ordinals))
        })
        .or_else(|| {
            if let Some(ordinals) = ordinals {
                model_export_ref_by_path_key(refs, &instance_path_parts_key(segments, ordinals))
            } else {
                model_export_ref_by_path_segments_key(refs, &instance_path_key(segments))
            }
        })
}

fn strict_model_export_ref(
    object: &Map<String, Value>,
    refs: &BytecodeModelExportRefs,
) -> Result<Option<RbxRef>> {
    let another_service = names_another_service(object, refs);
    let mut has_stable_selector = false;
    if let Some((selector, value)) = object
        .get("settingsId")
        .map(|value| ("settingsId", value))
        .or_else(|| object.get("instanceId").map(|value| ("instanceId", value)))
    {
        has_stable_selector = true;
        let id = value
            .as_str()
            .filter(|value| !value.is_empty())
            .with_context(|| format!("Ref {selector} must be a non-empty string"))?;
        if let Some(referent) =
            model_export_ref_by_settings_id(refs, id, reference_path_service(object))
        {
            return Ok(Some(referent));
        }
    }
    if let Some((segments, ordinals)) = strict_reference_path(object)? {
        has_stable_selector = true;
        let candidate = model_export_ref_by_path(refs, &segments, ordinals.as_deref());
        if candidate.is_some() {
            return Ok(candidate);
        }
    }
    if let Some(value) = object.get("instanceIndex") {
        has_stable_selector = true;
        let index = settings_reference_index(value).context("Ref instanceIndex must be 1-based")?;
        if let Some(referent) = refs.by_index.get(&index).copied()
            && !another_service
        {
            return Ok(Some(referent));
        }
    }
    for selector in ["referent", "ref"] {
        if let Some(value) = object.get(selector) {
            let referent = value
                .as_str()
                .and_then(|value| value.parse::<RbxRef>().ok())
                .with_context(|| format!("Ref {selector} must be a valid referent"))?;
            return Ok(Some(referent));
        }
    }
    if object.contains_key("debugId") && !has_stable_selector {
        bail!("Ref debugId cannot resolve without a stable model selector");
    }
    if has_stable_selector {
        Ok(None)
    } else {
        Ok(Some(RbxRef::none()))
    }
}

/// Gives the references that lead out of a store the paths of its rows, as
/// every command takes them.
pub(crate) fn name_outside_references<'a>(
    document: &SettingsBytecode,
    references: impl Iterator<Item = &'a mut OutsideReference>,
) {
    let references = references.collect::<Vec<_>>();
    let rows = references
        .iter()
        .flat_map(|one| [Some(one.row), one.to_row]);
    let rows = rows.flatten().collect::<BTreeSet<_>>();
    if rows.is_empty() {
        return;
    }
    let rows = rows.into_iter().collect::<Vec<_>>();
    let paths = path_texts(document, &rows);
    let paths = rows.into_iter().zip(paths).collect::<HashMap<_, _>>();
    for reference in references {
        if let Some(owner) = paths.get(&reference.row) {
            reference.from = format!("{owner}.{}", reference.from);
        }
        if let Some(target) = reference.to_row.and_then(|row| paths.get(&row)) {
            reference.to.clone_from(target);
        }
    }
}

/// The row that a reference without a path names.
fn reference_row(document: &SettingsBytecode, reference: &Map<String, Value>) -> Option<usize> {
    if reference.contains_key("pathSegments") {
        return None;
    }
    let index = settings_reference_index(reference.get("instanceIndex")?)?;
    (index < document.instances.len()).then_some(index)
}

/// What a reference names, for a message: its path, the path of the
/// instance of `document` it points at by index, or else its settings id.
fn reference_target_label(document: &SettingsBytecode, reference: &Map<String, Value>) -> String {
    if let Ok(Some((segments, ordinals))) = strict_reference_path(reference) {
        return crate::bytecode::explorer::compact_path_string(&segments, ordinals.as_deref())
            .unwrap_or_else(|| segments.join("."));
    }
    if let Some(row) = reference_row(document, reference) {
        return document_instance_path(document, row);
    }
    reference
        .get("settingsId")
        .or_else(|| reference.get("instanceId"))
        .and_then(Value::as_str)
        .map_or_else(
            || "an instance".to_string(),
            |settings_id| format!("the instance with id {settings_id}"),
        )
}

/// The dotted path of an instance from its store's root.
pub(crate) fn document_instance_path(document: &SettingsBytecode, index: usize) -> String {
    let mut names = Vec::new();
    let mut cursor = Some(index);
    while let Some(index) = cursor
        && names.len() <= document.instances.len()
    {
        names.push(document.instances[index].name.as_str());
        cursor = document.instances[index].parent_index;
    }
    names.reverse();
    names.join(".")
}

/// Checks every reference in a value and returns the first one that names
/// no exported instance, if any.
fn unresolved_model_export_reference<'a>(
    value: &'a Value,
    refs: &BytecodeModelExportRefs,
) -> Result<Option<&'a Map<String, Value>>> {
    model_export_reference_outside(value, refs, |_, target| target.is_some())
}

/// The selection planner maps included rows to the null sentinel and every
/// other row to a non-null sentinel. Use the encoder's selector precedence and
/// validation, including Content references, rather than a second resolver.
pub(crate) fn model_references_stay_in_selection(
    value: &Value,
    refs: &BytecodeModelExportRefs,
) -> Result<bool> {
    Ok(model_export_reference_outside(value, refs, |_, target| {
        target.is_some_and(|target| target.is_none())
    })?
    .is_none())
}

/// Whether the included rows alone, with the ordinals they have among the
/// others, tell which references lead to one of them: `refs` knows no other.
pub(crate) fn model_references_are_told_by_selection(
    value: &Value,
    refs: &BytecodeModelExportRefs,
) -> Result<bool> {
    let told = |reference: &Map<String, Value>, target: Option<RbxRef>| {
        let id = (reference.get("settingsId")).or_else(|| reference.get("instanceId"));
        match (target, id.and_then(Value::as_str)) {
            (Some(target), Some(id)) if target.is_none() => refs.by_settings_id.contains_key(id),
            (Some(target), None) if target.is_none() => {
                !reference.contains_key("pathSegments") || reference.contains_key("pathOrdinals")
            }
            _ => true,
        }
    };
    Ok(model_export_reference_outside(value, refs, told)?.is_none())
}

fn model_export_reference_outside<'a>(
    value: &'a Value,
    refs: &BytecodeModelExportRefs,
    accepts: impl Fn(&Map<String, Value>, Option<RbxRef>) -> bool + Copy,
) -> Result<Option<&'a Map<String, Value>>> {
    match value {
        Value::Array(values) => {
            let mut unresolved = None;
            for value in values {
                if matches!(value, Value::Array(_) | Value::Object(_)) {
                    let nested = model_export_reference_outside(value, refs, accepts)?;
                    unresolved = unresolved.or(nested);
                }
            }
            Ok(unresolved)
        }
        Value::Object(object) => {
            let reference = if object.get("_type").and_then(Value::as_str) == Some("Ref") {
                Some(object)
            } else {
                object.get("Ref").and_then(Value::as_object)
            };
            if let Some(reference) = reference
                && !accepts(reference, strict_model_export_ref(reference, refs)?)
            {
                return Ok(Some(reference));
            }
            if object.get("_type").and_then(Value::as_str) == Some("Ref") {
                return Ok(None);
            }
            let mut unresolved = None;
            for (name, value) in object {
                if name != "Ref" && matches!(value, Value::Array(_) | Value::Object(_)) {
                    let nested = model_export_reference_outside(value, refs, accepts)?;
                    unresolved = unresolved.or(nested);
                }
            }
            Ok(unresolved)
        }
        _ => Ok(None),
    }
}

#[test]
fn model_reference_validation_preserves_nested_targets_and_errors() {
    let mut refs = BytecodeModelExportRefs::default();
    refs.by_settings_id.insert("kept", RbxRef::new());
    let resolved = serde_json::json!({
        "components": [1, null, "scalar", {"_type": "Content", "Object": {
            "Ref": {"settingsId": "kept"}
        }}]
    });
    assert!(
        unresolved_model_export_reference(&resolved, &refs)
            .unwrap()
            .is_none()
    );
    let unresolved = serde_json::json!([
        {"_type": "Vector3", "x": 1, "y": 2, "z": 3},
        {"nested": [{"_type": "Ref", "settingsId": "missing"}]}
    ]);
    assert_eq!(
        unresolved_model_export_reference(&unresolved, &refs)
            .unwrap()
            .and_then(|reference| reference.get("settingsId")),
        Some(&serde_json::json!("missing"))
    );
    let invalid_after_unresolved = serde_json::json!([
        unresolved,
        {"nested": {"_type": "Ref", "instanceIndex": 0}}
    ]);
    assert!(unresolved_model_export_reference(&invalid_after_unresolved, &refs).is_err());
}

fn json_to_rbx_ref(value: &Value, refs: &BytecodeModelExportRefs) -> RbxRef {
    let Some(object) = value.as_object().and_then(|object| {
        if object.get("_type").and_then(Value::as_str) == Some("Ref") {
            Some(object)
        } else {
            object.get("Ref").and_then(Value::as_object)
        }
    }) else {
        return value
            .as_str()
            .and_then(|raw| raw.parse::<RbxRef>().ok())
            .unwrap_or_else(RbxRef::none);
    };

    let another_service = names_another_service(object, refs);
    object
        .get("settingsId")
        .or_else(|| object.get("instanceId"))
        .and_then(Value::as_str)
        .and_then(|settings_id| {
            model_export_ref_by_settings_id(refs, settings_id, reference_path_service(object))
        })
        .or_else(|| {
            let segments = object
                .get("pathSegments")
                .and_then(path_segments_from_value)?;
            if let Some(ordinals) = object
                .get("pathOrdinals")
                .and_then(path_ordinals_from_value)
            {
                return (segments.len() == ordinals.len())
                    .then(|| model_export_ref_by_path(refs, &segments, Some(&ordinals)))
                    .flatten();
            }
            model_export_ref_by_path(refs, &segments, None)
        })
        .or_else(|| {
            object
                .get("instanceIndex")
                .and_then(settings_reference_index)
                .filter(|_| !another_service)
                .and_then(|index| refs.by_index.get(&index).copied())
        })
        .or_else(|| {
            object
                .get("referent")
                .or_else(|| object.get("ref"))
                .and_then(Value::as_str)
                .and_then(|raw| raw.parse::<RbxRef>().ok())
        })
        .unwrap_or_else(RbxRef::none)
}

fn json_to_rbx_enum_variant(
    value: &Value,
    enum_name: Option<&str>,
    database: &ReflectionDatabase<'_>,
) -> Option<RbxVariant> {
    let object = value.as_object();
    let enum_name = object
        .and_then(|object| object.get("enumType").and_then(Value::as_str))
        .or(enum_name)
        .map(strip_enum_prefix);
    let item_name = object
        .and_then(|object| object.get("name").and_then(Value::as_str))
        .or_else(|| value.as_str())
        .map(enum_tail);
    let numeric = object
        .and_then(|object| object.get("value").or_else(|| object.get("number")))
        .and_then(json_i64)
        .or_else(|| json_i64(value))
        .or_else(|| item_name.and_then(|name| name.parse::<i64>().ok()))
        .and_then(|value| u32::try_from(value).ok());
    let value = numeric.or_else(|| {
        let enum_name = enum_name?;
        let item_name = item_name?;
        enum_item_value_by_name(database, enum_name, item_name)
    })?;
    if let Some(enum_name) = enum_name {
        Some(RbxVariant::EnumItem(RbxEnumItem {
            ty: enum_name.to_string(),
            value,
        }))
    } else {
        Some(RbxVariant::Enum(RbxEnum::from_u32(value)))
    }
}

/// Whether the value names `enum_name` and its number belongs to one of
/// that enum's items.
fn is_item_of_enum(
    variant: &RbxVariant,
    enum_name: &str,
    database: &ReflectionDatabase<'_>,
) -> bool {
    let RbxVariant::EnumItem(item) = variant else {
        return false;
    };
    item.ty == enum_name
        && database
            .enums
            .get(enum_name)
            .is_some_and(|descriptor| descriptor.items.values().any(|value| *value == item.value))
}

pub(crate) fn strip_enum_prefix(value: &str) -> &str {
    value.strip_prefix("Enum.").unwrap_or(value)
}

fn enum_tail(value: &str) -> &str {
    value.split('.').next_back().unwrap_or(value)
}

pub(crate) fn enum_item_value_by_name(
    database: &ReflectionDatabase<'_>,
    enum_name: &str,
    item_name: &str,
) -> Option<u32> {
    let descriptor = database.enums.get(strip_enum_prefix(enum_name))?;
    descriptor
        .items
        .get(item_name)
        .copied()
        .or_else(|| descriptor.items.get(enum_tail(item_name)).copied())
}

pub(crate) fn enum_item_name_by_value(
    database: &ReflectionDatabase<'_>,
    enum_name: &str,
    enum_value: u32,
) -> Option<String> {
    database
        .enums
        .get(strip_enum_prefix(enum_name))?
        .items
        .iter()
        .find_map(|(name, value)| (*value == enum_value).then(|| name.to_string()))
}

pub(crate) fn rbx_model_top_level_refs(dom: &RbxWeakDom) -> Vec<RbxRef> {
    if dom.root().class.as_str() == "DataModel" {
        dom.root().children().to_vec()
    } else {
        vec![dom.root_ref()]
    }
}

pub(crate) fn collect_rbx_subtree_preorder(
    dom: &RbxWeakDom,
    referent: RbxRef,
    out: &mut Vec<RbxRef>,
) {
    out.push(referent);
    if let Some(instance) = dom.get_by_ref(referent) {
        for child in instance.children() {
            collect_rbx_subtree_preorder(dom, *child, out);
        }
    }
}

pub(crate) fn settings_root_indices(document: &SettingsBytecode) -> Vec<usize> {
    document
        .instances
        .iter()
        .enumerate()
        .filter_map(|(index, instance)| instance.parent_index.is_none().then_some(index))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_whole_number_of_a_game_stays_the_number_its_scripts_know() {
        let given = json!({ "Price": 5, "RBX_Mark": 5 });
        let database = rbx_reflection_database::get().unwrap();
        let refs = BytecodeModelExportRefs::default();
        let made = json_attributes_to_rbx(given.as_object().unwrap(), database, &refs).unwrap();
        assert_eq!(made.get("Price"), Some(&RbxVariant::Float64(5.0)));
        assert_eq!(made.get("RBX_Mark"), Some(&RbxVariant::Int32(5)));
    }

    #[test]
    fn export_fills_undefaulted_members_from_the_stores() {
        let database = rbx_reflection_database::get().unwrap();
        let mut dom = RbxWeakDom::new(RbxInstanceBuilder::new("DataModel"));
        let workspace = dom.insert(dom.root_ref(), RbxInstanceBuilder::new("Workspace"));
        let slotted = dom.insert(
            workspace,
            RbxInstanceBuilder::new("SurfaceAppearance")
                .with_property("UndefaultedSlot", RbxVariant::Int32(-1)),
        );
        let bare = dom.insert(workspace, RbxInstanceBuilder::new("SurfaceAppearance"));
        dom.insert(
            workspace,
            RbxInstanceBuilder::new("Texture")
                .with_property("UndefaultedMode", RbxVariant::Enum(RbxEnum::from_u32(0))),
        );
        let plain_texture = dom.insert(workspace, RbxInstanceBuilder::new("Texture"));
        let blob = |bytes: &[u8]| RbxVariant::BinaryString(RbxBinaryString::from(bytes.to_vec()));
        let link = dom.insert(
            workspace,
            RbxInstanceBuilder::new("PackageLink")
                .with_property("SerializedDefaultAttributes", blob(&[])),
        );
        let part = dom.insert(
            workspace,
            RbxInstanceBuilder::new("Part").with_property("Transparency", RbxVariant::Float32(0.5)),
        );
        dom.insert(workspace, RbxInstanceBuilder::new("Part"));
        let mesh = |property: &str, value: RbxVariant| {
            RbxInstanceBuilder::new("MeshPart").with_property(property, value)
        };
        let fidelity = |value| RbxVariant::Enum(RbxEnum::from_u32(value));
        dom.insert(workspace, mesh("CollisionFidelity", fidelity(0)));
        let unstated = [b"CSGPHS-computed".as_slice(), BOX_COLLISION_HULL].map(|hull| {
            let hull = RbxVariant::SharedString(RbxSharedString::new(hull.to_vec()));
            dom.insert(workspace, mesh(COLLISION_HULL_PROPERTY, hull))
        });
        normalize_export_dom(&mut dom, database, true);
        let property = |referent: RbxRef, name: &str| {
            dom.get_by_ref(referent)
                .unwrap()
                .properties
                .get(&rbx_dom_weak::Ustr::from(name))
                .cloned()
        };
        assert_eq!(
            property(slotted, "UndefaultedSlot"),
            Some(RbxVariant::Int32(-1))
        );
        assert_eq!(
            property(bare, "UndefaultedSlot"),
            Some(RbxVariant::Int32(-1))
        );
        assert_eq!(
            property(plain_texture, "UndefaultedMode"),
            Some(RbxVariant::Enum(RbxEnum::from_u32(0)))
        );
        assert_eq!(
            unstated.map(|part| property(part, "CollisionFidelity")),
            [Some(fidelity(0)), Some(fidelity(COLLISION_FIDELITY_BOX))],
            "a part with the box hull is a Box part"
        );
        assert_eq!(
            property(link, "SerializedDefaultAttributes"),
            Some(blob(&[]))
        );
        assert_eq!(
            property(part, "Transparency"),
            Some(RbxVariant::Float32(0.5))
        );
        let parts = dom
            .descendants()
            .filter(|instance| instance.class == "Part")
            .filter(|instance| {
                instance
                    .properties
                    .contains_key(&rbx_dom_weak::Ustr::from("Transparency"))
            })
            .count();
        assert_eq!(
            parts, 1,
            "members the database defaults are left to the writer"
        );
    }

    #[test]
    fn export_fills_missing_hulls_from_the_base_place() {
        let database = rbx_reflection_database::get().unwrap();
        let hull = RbxVariant::SharedString(RbxSharedString::new(
            b"CSGPHS\x08\0\0\0\x02\0(hull bytes)".to_vec(),
        ));
        let mesh = |id: &str| {
            RbxInstanceBuilder::new("MeshPart")
                .with_property("MeshId", RbxVariant::ContentId(id.into()))
        };
        let mut base = RbxWeakDom::new(RbxInstanceBuilder::new("DataModel"));
        let base_workspace = base.insert(base.root_ref(), RbxInstanceBuilder::new("Workspace"));
        let base_map = base.insert(
            base_workspace,
            RbxInstanceBuilder::new("Folder").with_name("Map"),
        );
        for name in ["Tent", "Rock"] {
            base.insert(
                base_map,
                mesh("rbxassetid://1")
                    .with_name(name)
                    .with_property("PhysicalConfigData", hull.clone()),
            );
        }
        let mut dom = RbxWeakDom::new(RbxInstanceBuilder::new("DataModel"));
        let workspace = dom.insert(dom.root_ref(), RbxInstanceBuilder::new("Workspace"));
        let map = dom.insert(
            workspace,
            RbxInstanceBuilder::new("Folder").with_name("Map"),
        );
        let tent = dom.insert(map, mesh("rbxassetid://1").with_name("Tent"));
        let rock = dom.insert(map, mesh("rbxassetid://2").with_name("Rock"));
        let copy = dom.insert(map, mesh("rbxassetid://1").with_name("Copy"));
        let other = dom.insert(
            map,
            mesh("rbxassetid://1")
                .with_name("Other")
                .with_property("PhysicalConfigData", hull.clone()),
        );
        for name in 0..25 {
            dom.insert(map, mesh("rbxassetid://3").with_name(name.to_string()));
        }
        let told = fill_engine_geometry_from(&mut dom, &base);
        // Of many parts the first tell enough.
        assert_eq!(told.len(), 21, "{told:#?}");
        for [path, why] in [
            ["Rock", "base part has "],
            ["0", "no base part at this path"],
        ] {
            let path = format!("no PhysicalConfigData for Workspace.Map.{path} with ");
            let mut told = told.iter().filter(|line| line.starts_with(&path));
            assert!(told.next().is_some_and(|line| line.contains(why)), "{path}");
        }
        assert_eq!(
            told[20],
            "the base place supplied 2 PhysicalConfigData values; 26 parts still lack one"
        );
        let property = |dom: &RbxWeakDom, referent: RbxRef| {
            dom.get_by_ref(referent)
                .unwrap()
                .properties
                .get(&rbx_dom_weak::Ustr::from("PhysicalConfigData"))
                .cloned()
        };
        assert_eq!(
            property(&dom, tent),
            Some(hull.clone()),
            "same mesh at the same path"
        );
        assert_eq!(
            property(&dom, rock),
            None,
            "a changed mesh takes no stale hull"
        );
        assert_eq!(
            property(&dom, copy),
            Some(hull.clone()),
            "a new part takes the one hull the base holds for its mesh"
        );
        assert_eq!(property(&dom, other), Some(hull.clone()));
        normalize_export_dom(&mut dom, database, true);
        finish_place_dom(&mut dom);
        assert_eq!(
            property(&dom, tent),
            Some(hull.clone()),
            "the part without a hull leaves the others theirs"
        );
        assert_eq!(property(&dom, other), Some(hull));
        assert_eq!(property(&dom, rock), None);
    }

    #[test]
    fn geometry_recovery_respects_classes_and_fidelity_in_both_lookups() {
        let hull = RbxSharedString::new(b"CSGPHS-computed".to_vec());
        let mesh = |name: &str, fidelity: u32| {
            RbxInstanceBuilder::new("MeshPart")
                .with_name(name)
                .with_property("MeshId", RbxContentId::from("rbxassetid://1"))
                .with_property(
                    "CollisionFidelity",
                    rbx_dom_weak::types::Enum::from_u32(fidelity),
                )
        };
        let mut base = RbxWeakDom::new(RbxInstanceBuilder::new("DataModel"));
        let workspace = base.insert(base.root_ref(), RbxInstanceBuilder::new("Workspace"));
        base.insert(
            workspace,
            mesh("Changed", 0).with_property("PhysicalConfigData", hull.clone()),
        );
        base.insert(
            workspace,
            RbxInstanceBuilder::new("UnionOperation")
                .with_name("Replaced")
                .with_property("PhysicalConfigData", hull.clone()),
        );
        let mut dom = RbxWeakDom::new(RbxInstanceBuilder::new("DataModel"));
        let workspace = dom.insert(dom.root_ref(), RbxInstanceBuilder::new("Workspace"));
        let changed = dom.insert(workspace, mesh("Changed", 1));
        let moved = dom.insert(workspace, mesh("Moved", 1));
        let boxed = dom.insert(workspace, mesh("Box", 2));
        let same = dom.insert(
            workspace,
            mesh("Same", 0).with_property(
                "CollisionFidelity",
                RbxVariant::EnumItem(rbx_dom_weak::types::EnumItem {
                    ty: "CollisionFidelity".into(),
                    value: 0,
                }),
            ),
        );
        let replaced = dom.insert(
            workspace,
            RbxInstanceBuilder::new("MeshPart").with_name("Replaced"),
        );
        fill_engine_geometry_from(&mut dom, &base);
        let key = rbx_dom_weak::Ustr::from(COLLISION_HULL_PROPERTY);
        for referent in [changed, moved, boxed, replaced] {
            assert!(
                !dom.get_by_ref(referent)
                    .unwrap()
                    .properties
                    .contains_key(&key)
            );
        }
        assert_eq!(
            dom.get_by_ref(same).unwrap().properties.get(&key),
            Some(&RbxVariant::SharedString(hull))
        );
        dom.destroy(changed);
        dom.destroy(moved);
        dom.destroy(replaced);
        let turned = RbxMatrix3::new(
            RbxVector3::new(0.0, 0.0, 1.0),
            RbxVector3::new(0.0, 1.0, 0.0),
            RbxVector3::new(-1.0, 0.0, 0.0),
        );
        let [post, arm] = [[1.0, 5.0, 0.0], [1.0, 7.0, 2.0]].map(|[x, y, z]| {
            let place = RbxCFrame::new(RbxVector3::new(x, y, z), turned);
            let part = RbxInstanceBuilder::new("Part").with_property("CFrame", place);
            dom.insert(workspace, part)
        });
        let origin = dom.insert(workspace, RbxInstanceBuilder::new("Part"));
        let held = RbxCFrame::new(vector3([9.0; 3]), turned);
        let weld = |part0| {
            RbxInstanceBuilder::new("WeldConstraint")
                .with_property("Part0", RbxVariant::Ref(part0))
                .with_property("Part1", RbxVariant::Ref(arm))
        };
        let of_origin = dom.insert(workspace, weld(origin));
        let stored = [0, 1, 3].map(|state| {
            let weld = weld(post).with_property("CFrame0", held);
            dom.insert(workspace, weld.with_property("State", state))
        });
        let storage = dom.insert(dom.root_ref(), RbxInstanceBuilder::new("ReplicatedStorage"));
        let away = dom.insert(storage, RbxInstanceBuilder::new("Part"));
        let across = [weld(away), weld(away).with_property("CFrame0", held)]
            .map(|weld| dom.insert(workspace, weld));
        let weld = dom.insert(workspace, weld(post).with_property("CFrame0", held));
        normalize_export_dom(&mut dom, rbx_reflection_database::get().unwrap(), true);
        finish_place_dom(&mut dom);
        let offset = |weld| dom.get_by_ref(weld).unwrap().properties[&"CFrame0".into()].clone();
        assert_eq!(
            offset(weld),
            RbxVariant::CFrame(RbxCFrame::new(
                vector3([-2.0, 2.0, 0.0]),
                RbxMatrix3::identity()
            ))
        );
        let from_origin = RbxCFrame::new(vector3([1.0, 7.0, 2.0]), turned);
        assert_eq!(offset(of_origin), RbxVariant::CFrame(from_origin));
        // Of a weld between two services the offset it has stays.
        assert_eq!(
            across.map(offset),
            [from_origin, held].map(RbxVariant::CFrame)
        );
        assert_eq!(stored.map(offset), [held; 3].map(RbxVariant::CFrame));
        assert_eq!(
            dom.get_by_ref(boxed).unwrap().properties.get(&key),
            Some(&RbxVariant::SharedString(RbxSharedString::new(
                BOX_COLLISION_HULL.to_vec()
            )))
        );
    }

    #[test]
    fn style_rules_keep_a_counted_empty_property_map() {
        let database = rbx_reflection_database::get().unwrap();
        let mut dom = RbxWeakDom::new(RbxInstanceBuilder::new("DataModel"));
        let storage = dom.insert(dom.root_ref(), RbxInstanceBuilder::new("ReplicatedStorage"));
        let bare = dom.insert(storage, RbxInstanceBuilder::new("StyleRule"));
        let empty = dom.insert(
            storage,
            RbxInstanceBuilder::new("StyleRule")
                .with_property("Properties", RbxVariant::Attributes(RbxAttributes::new())),
        );
        let mut filled = RbxAttributes::new();
        filled.insert("Visible".to_string(), RbxVariant::Bool(false));
        let set = dom.insert(
            storage,
            RbxInstanceBuilder::new("StyleRule")
                .with_property("Properties", RbxVariant::Attributes(filled.clone())),
        );
        normalize_export_dom(&mut dom, database, true);
        let property = |referent: RbxRef| {
            dom.get_by_ref(referent)
                .unwrap()
                .properties
                .get(&rbx_dom_weak::Ustr::from("Properties"))
                .cloned()
        };
        let counted = Some(RbxVariant::BinaryString(RbxBinaryString::from(vec![
            0u8;
            4
        ])));
        assert_eq!(property(bare), counted);
        assert_eq!(property(empty), counted);
        assert_eq!(property(set), Some(RbxVariant::Attributes(filled)));
        let mut bytes = Vec::new();
        rbx_binary::to_writer(&mut bytes, &dom, &[storage]).unwrap();
        let decoded = rbx_binary::from_reader(std::io::Cursor::new(bytes)).unwrap();
        let rules = decoded
            .descendants()
            .filter(|instance| instance.class == "StyleRule")
            .map(|instance| {
                instance
                    .properties
                    .get(&rbx_dom_weak::Ustr::from("Properties"))
                    .cloned()
            })
            .collect::<Vec<_>>();
        assert_eq!(rules.len(), 3);
        assert!(
            rules
                .iter()
                .all(|value| matches!(value, Some(RbxVariant::Attributes(_))))
        );
    }

    /// Studio loses the example of a LocalizationTable it loads under the name it
    /// saves it with.
    #[test]
    fn a_table_goes_to_studio_with_the_examples_it_reads() {
        use crate::tests::support::{settings_document, settings_instance};

        let held = [
            r#"[{"key":"Hi","examples":"a greeting","values":{"de":"Hallo"}},{"key":"Bye"}]"#,
            r#"[{"example":"a greeting","key":"Hi","values":{}}]"#,
            "no table",
        ];
        let tables = held.iter().enumerate().map(|(at, contents)| {
            let id = format!("table{at}");
            let mut table = settings_instance(&id, &id, "LocalizationTable", None);
            table.properties.insert("Contents".into(), json!(contents));
            table
        });
        let document = settings_document(tables.collect());
        let bytes = crate::rbx::model::encode_settings_model(&document, true).unwrap();
        let sent = rbx_binary::from_reader(bytes.as_slice()).unwrap();
        let sent = (0..held.len()).map(|at| {
            let table = (sent.descendants()).find(|held| held.name == format!("table{at}"));
            match &table.unwrap().properties[&rbx_dom_weak::Ustr::from("Contents")] {
                RbxVariant::String(contents) => contents.clone(),
                other => panic!("{other:?}"),
            }
        });
        let sent = sent.collect::<Vec<_>>();
        let entries = serde_json::from_str::<Value>(&sent[0]).unwrap();
        assert_eq!(entries[0]["example"], json!("a greeting"));
        assert_eq!(entries[0]["examples"], Value::Null);
        assert_eq!(entries[1], json!({"key": "Bye"}));
        assert_eq!(sent[1..], held[1..]);
    }

    #[test]
    fn part_operation_content_encodes_as_content_variant_from_json_and_raw_blocks() {
        use crate::tests::support::{settings_document, settings_instance};
        use rbx_dom_weak::types::Content as RbxContent;

        let uri = "https://www.roblox.com//asset/?id=123456789";
        let mut union = settings_instance("union", "Union", "UnionOperation", None);
        union.properties.insert("AssetId".into(), json!(""));
        union.properties.insert("Content".into(), json!(uri));
        let document = settings_document(vec![union]);
        let wire_database = ReflectionDatabase::new();

        let bytes = crate::rbx::model::encode_settings_model(&document, true).unwrap();
        let decoded = rbx_binary::Deserializer::new()
            .reflection_database(&wire_database)
            .deserialize(bytes.as_slice())
            .unwrap();
        let node = decoded.get_by_ref(decoded.root().children()[0]).unwrap();
        assert_eq!(
            node.properties.get(&"Content".into()),
            Some(&RbxVariant::Content(RbxContent::from_uri(uri))),
        );
        let typed = rbx_binary::from_reader(bytes.as_slice()).unwrap();
        let typed_node = typed.get_by_ref(typed.root().children()[0]).unwrap();
        assert_eq!(
            typed_node.properties.get(&"AssetId".into()),
            Some(&RbxVariant::ContentId(RbxContentId::from(uri))),
        );

        let dir = crate::system::files::create_unique_directory(
            &std::env::temp_dir(),
            "renium-union-content-test",
        )
        .unwrap();
        let service_dir = dir.join("ReplicatedStorage");
        std::fs::create_dir_all(&service_dir).unwrap();
        let mut root_inst =
            settings_instance("root", "ReplicatedStorage", "ReplicatedStorage", None);
        root_inst.parent_index = None;
        let mut child_union = settings_instance("union", "Union", "UnionOperation", Some(0));
        child_union.properties.insert("AssetId".into(), json!(""));
        child_union.properties.insert("Content".into(), json!(uri));
        let service_doc = settings_document(vec![root_inst, child_union]);
        let service_store =
            crate::settings::bytecode::encode_settings_bytecode(&service_doc).unwrap();
        let store_path = crate::system::files::service_settings_path(&service_dir);
        std::fs::create_dir_all(store_path.parent().unwrap()).unwrap();
        std::fs::write(&store_path, &service_store).unwrap();
        let prepared = crate::rbx::model::prepare_rbx_place(
            (&dir).into(),
            vec!["ReplicatedStorage".to_string()],
            std::collections::HashMap::new(),
            true,
            false,
            crate::rbx::model::PlaceBuildTuning::default(),
        )
        .unwrap();
        let build = prepared(crate::rbx::model::PlaceImportProperties::default()).unwrap();
        let svc_ref = build.service_roots[0].1;
        let child_ref = build.dom.get_by_ref(svc_ref).unwrap().children()[0];
        let child_node = build.dom.get_by_ref(child_ref).unwrap();
        assert_eq!(
            child_node.properties.get(&"Content".into()),
            Some(&RbxVariant::Content(RbxContent::from_uri(uri))),
        );
        assert_eq!(
            child_node.properties.get(&"AssetId".into()),
            Some(&RbxVariant::ContentId(RbxContentId::from(uri))),
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn part_operation_content_alias_reconciles_conflicts_and_preserves_explicit_or_deferred_content()
     {
        use crate::tests::support::{settings_document, settings_instance};
        use rbx_dom_weak::types::Content as RbxContent;

        let database = rbx_reflection_database::get().unwrap();
        let uri_modern = "rbxassetid://111111";
        let uri_legacy = "rbxassetid://222222";

        let make_refs = || {
            let mut refs = BytecodeModelExportRefs::default();
            refs.by_index.insert(0, RbxRef::new());
            refs
        };

        for class in [
            "PartOperation",
            "UnionOperation",
            "NegateOperation",
            "IntersectOperation",
        ] {
            let mut inst = settings_instance("solid", "Solid", class, None);
            inst.properties.insert("AssetId".into(), json!(uri_legacy));
            let doc = settings_document(vec![inst]);
            let refs = make_refs();
            let mut metadata = AHashMap::new();
            let mut encoder = BytecodeRbxEncoder::new(&doc, database, &mut metadata, &refs);
            let builder = encoder
                .build(0, BytecodeRbxBuildOptions::default())
                .unwrap();
            let mut dom = rbx_dom_weak::WeakDom::new(RbxInstanceBuilder::new("DataModel"));
            let root = dom.root_ref();
            let r = dom.insert(root, builder);
            let node = dom.get_by_ref(r).unwrap();
            assert_eq!(
                node.properties.get(&"Content".into()),
                Some(&RbxVariant::Content(RbxContent::from_uri(uri_legacy))),
                "Settings 4: {class} must synthesize Content from AssetId when Content is absent"
            );
        }

        let mut conflict = settings_instance("u1", "U1", "UnionOperation", None);
        conflict
            .properties
            .insert("Content".into(), json!(uri_modern));
        conflict
            .properties
            .insert("AssetId".into(), json!(uri_legacy));
        let doc = settings_document(vec![conflict]);
        let refs = make_refs();
        let mut metadata = AHashMap::new();
        let mut encoder = BytecodeRbxEncoder::new(&doc, database, &mut metadata, &refs);
        let err_build = encoder
            .build(0, BytecodeRbxBuildOptions::default())
            .expect_err("build must refuse conflicting AssetId and Content");
        assert!(
            format!("{err_build:#}").contains("conflicting values for one property"),
            "unexpected build conflict error: {err_build:#}"
        );
        let raw_props = [
            ("AssetId", RawBlockValue::Str(uri_legacy)),
            ("Content", RawBlockValue::Str(uri_modern)),
        ];
        let mut shared_cache = AHashMap::new();
        let err_raw = encoder
            .build_with_raw(
                0,
                &raw_props,
                None,
                None,
                &mut shared_cache,
                BytecodeRbxBuildOptions::default(),
            )
            .expect_err("build_with_raw must refuse conflicting AssetId and Content");
        assert!(
            format!("{err_raw:#}").contains("conflicting values for one property"),
            "unexpected build_with_raw conflict error: {err_raw:#}"
        );

        let mut raw_legacy = settings_instance("u1b", "U1b", "UnionOperation", None);
        raw_legacy
            .properties
            .insert("AssetId".into(), json!(uri_legacy));
        let doc_legacy = settings_document(vec![raw_legacy]);
        let refs_legacy = make_refs();
        let mut metadata_legacy = AHashMap::new();
        let mut encoder =
            BytecodeRbxEncoder::new(&doc_legacy, database, &mut metadata_legacy, &refs_legacy);
        let builder_raw = encoder
            .build_with_raw(
                0,
                &[("AssetId", RawBlockValue::Str(uri_legacy))],
                None,
                None,
                &mut AHashMap::new(),
                BytecodeRbxBuildOptions::default(),
            )
            .unwrap();
        let mut dom = rbx_dom_weak::WeakDom::new(RbxInstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let r = dom.insert(root, builder_raw);
        let node = dom.get_by_ref(r).unwrap();
        assert_eq!(
            node.properties.get(&"Content".into()),
            Some(&RbxVariant::Content(RbxContent::from_uri(uri_legacy))),
            "Settings 4: build_with_raw must synthesize Content from legacy AssetId"
        );

        let mut empty_modern = settings_instance("u2", "U2", "UnionOperation", None);
        empty_modern
            .properties
            .insert("Content".into(), json!({"_type": "Content", "value": null}));
        empty_modern
            .properties
            .insert("AssetId".into(), json!(uri_legacy));
        let doc = settings_document(vec![empty_modern]);
        let refs = make_refs();
        let mut metadata = AHashMap::new();
        let mut encoder = BytecodeRbxEncoder::new(&doc, database, &mut metadata, &refs);
        let builder = encoder
            .build(0, BytecodeRbxBuildOptions::default())
            .unwrap();
        let mut dom = rbx_dom_weak::WeakDom::new(RbxInstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let r = dom.insert(root, builder);
        let node = dom.get_by_ref(r).unwrap();
        assert_eq!(
            node.properties.get(&"Content".into()),
            Some(&RbxVariant::Content(RbxContent::none())),
            "Settings 4: explicit empty Content must not be overwritten with URI from AssetId"
        );

        let mut deferred = settings_instance("u3", "U3", "UnionOperation", None);
        deferred.properties.insert(
            "Content".into(),
            json!({"_type": "Content", "object": {"_type": "Ref", "settingsId": "missing-obj"}}),
        );
        deferred
            .properties
            .insert("AssetId".into(), json!(uri_legacy));
        let doc = settings_document(vec![deferred]);
        let refs = make_refs();
        let mut metadata = AHashMap::new();
        let mut encoder = BytecodeRbxEncoder::new(&doc, database, &mut metadata, &refs);
        let mut unresolved = std::collections::HashSet::new();
        let builder = encoder
            .build(
                0,
                BytecodeRbxBuildOptions {
                    unresolved_reference_properties: Some(&mut unresolved),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(unresolved.contains(&rbx_dom_weak::Ustr::from("Content")));
        let mut dom = rbx_dom_weak::WeakDom::new(RbxInstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let r = dom.insert(root, builder);
        let node = dom.get_by_ref(r).unwrap();
        assert!(
            !node.properties.contains_key(&"Content".into()),
            "Settings 4: deferred object-backed Content must not be replaced by a URI Content from AssetId"
        );

        let deferred_content_val =
            json!({"_type": "Content", "object": {"_type": "Ref", "settingsId": "missing-obj"}});
        let mut unresolved_raw = std::collections::HashSet::new();
        let builder_raw = encoder
            .build_with_raw(
                0,
                &[
                    ("Content", RawBlockValue::Json(deferred_content_val)),
                    ("AssetId", RawBlockValue::Str(uri_legacy)),
                ],
                None,
                None,
                &mut AHashMap::new(),
                BytecodeRbxBuildOptions {
                    unresolved_reference_properties: Some(&mut unresolved_raw),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(unresolved_raw.contains(&rbx_dom_weak::Ustr::from("Content")));
        let mut dom_raw = rbx_dom_weak::WeakDom::new(RbxInstanceBuilder::new("DataModel"));
        let root_raw = dom_raw.root_ref();
        let r_raw = dom_raw.insert(root_raw, builder_raw);
        let node_raw = dom_raw.get_by_ref(r_raw).unwrap();
        assert!(
            !node_raw.properties.contains_key(&"Content".into()),
            "Settings 4: build_with_raw must not replace deferred object-backed Content with URI from AssetId"
        );
    }

    #[test]
    fn rbx_binary_deserializer_elides_only_unmigrated_defaults_and_rejects_truncated_strings() {
        let mut dom = rbx_dom_weak::WeakDom::new(RbxInstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let val_default = dom.insert(
            root,
            RbxInstanceBuilder::new("StringValue")
                .with_name("DefaultVal")
                .with_property("Value", RbxVariant::String(String::new()))
                .with_property("Tags", RbxVariant::Tags(rbx_dom_weak::types::Tags::new()))
                .with_property(
                    "Attributes",
                    RbxVariant::Attributes(rbx_dom_weak::types::Attributes::new()),
                ),
        );
        let mut non_empty_tags = rbx_dom_weak::types::Tags::new();
        non_empty_tags.push("Tagged");
        let mut non_empty_attrs = rbx_dom_weak::types::Attributes::new();
        non_empty_attrs.insert("Key".into(), RbxVariant::String("Val".into()));
        let val_custom = dom.insert(
            root,
            RbxInstanceBuilder::new("StringValue")
                .with_name("CustomVal")
                .with_property("Value", RbxVariant::String("hello".into()))
                .with_property("Tags", RbxVariant::Tags(non_empty_tags))
                .with_property("Attributes", RbxVariant::Attributes(non_empty_attrs)),
        );
        let mut bytes = Vec::new();
        rbx_binary::to_writer(&mut bytes, &dom, &[val_default, val_custom]).unwrap();

        let elided = rbx_binary::Deserializer::new()
            .elide_defaults(true)
            .deserialize(bytes.as_slice())
            .unwrap();
        let children = elided.root().children();
        assert_eq!(children.len(), 2);
        let d0 = elided.get_by_ref(children[0]).unwrap();
        let d1 = elided.get_by_ref(children[1]).unwrap();
        assert!(!d0.properties.contains_key(&"Value".into()));
        assert!(!d0.properties.contains_key(&"Tags".into()));
        assert!(!d0.properties.contains_key(&"Attributes".into()));
        assert_eq!(
            d1.properties.get(&"Value".into()),
            Some(&RbxVariant::String("hello".into()))
        );
        assert!(d1.properties.contains_key(&"Tags".into()));
        assert!(d1.properties.contains_key(&"Attributes".into()));

        let sparse = rbx_binary::Deserializer::new()
            .deserialize_sparse(bytes.as_slice())
            .unwrap();
        let sparse_children = sparse.dom.root().children();
        let recorded = sparse
            .elided_defaults
            .get(&sparse_children[0])
            .expect("deserialize_sparse must record elided default fields");
        assert!(recorded.iter().any(|name| name == "Value"));
        assert!(recorded.iter().any(|name| name == "Tags"));
        assert!(recorded.iter().any(|name| name == "Attributes"));

        let truncated = &bytes[..bytes.len().saturating_sub(12)];
        assert!(
            rbx_binary::Deserializer::new()
                .elide_defaults(true)
                .deserialize(truncated)
                .is_err()
        );
    }

    #[test]
    fn camera_export_writes_float32_for_bare_and_legacy_typed_numbers() {
        use crate::tests::support::{settings_document, settings_instance};

        for (size, stretch) in [
            (json!(300), json!(1)),
            (json!(300.0), json!(1.0)),
            (
                json!({"_type": "Float64", "value": 300.0}),
                json!({"_type": "Float64", "value": 1.0}),
            ),
        ] {
            let mut camera = settings_instance("camera", "Camera", "Camera", None);
            camera.properties.insert("OrthographicSize".into(), size);
            camera.properties.insert("ViewStretch".into(), stretch);
            let document = settings_document(vec![camera]);
            let bytes = crate::rbx::model::encode_settings_model(&document, true).unwrap();
            // An empty database exposes the actual serialized types without
            // letting a reader's schema conversions hide incorrect wire widths.
            let wire_database = ReflectionDatabase::new();
            let decoded = rbx_binary::Deserializer::new()
                .reflection_database(&wire_database)
                .deserialize(bytes.as_slice())
                .unwrap();
            let camera = decoded.get_by_ref(decoded.root().children()[0]).unwrap();
            assert_eq!(
                camera.properties.get(&"OrthographicSize".into()),
                Some(&RbxVariant::Float32(300.0)),
            );
            assert_eq!(
                camera.properties.get(&"ViewStretch".into()),
                Some(&RbxVariant::Float32(1.0)),
            );
        }
    }

    #[test]
    fn unknown_numeric_properties_export_only_with_an_explicit_type() {
        use crate::tests::support::{settings_document, settings_instance};

        let mut camera = settings_instance("camera", "Camera", "Camera", None);
        camera.properties.insert("FutureInteger".into(), json!(300));
        camera.properties.insert("FutureFloat".into(), json!(1.5));
        camera.properties.insert(
            "FutureTypedFloat".into(),
            json!({"_type": "Float32", "value": 4.0}),
        );
        let document = settings_document(vec![camera]);
        let bytes = crate::rbx::model::encode_settings_model(&document, true).unwrap();
        let decoded = rbx_binary::from_reader(bytes.as_slice()).unwrap();
        let camera = decoded.get_by_ref(decoded.root().children()[0]).unwrap();
        assert!(!camera.properties.contains_key(&"FutureInteger".into()));
        assert!(!camera.properties.contains_key(&"FutureFloat".into()));
        assert_eq!(
            camera.properties.get(&"FutureTypedFloat".into()),
            Some(&RbxVariant::Float32(4.0)),
        );
    }

    #[test]
    fn untyped_integers_export_as_integers_and_load_back_as_such() {
        let database = rbx_reflection_database::get().unwrap();
        let refs = BytecodeModelExportRefs::default();
        assert_eq!(
            json_to_rbx_property_variant(&json!(-1), None, database, &refs),
            Some(RbxVariant::Int32(-1))
        );
        assert_eq!(
            json_to_rbx_property_variant(&json!(5_000_000_000i64), None, database, &refs),
            Some(RbxVariant::Int64(5_000_000_000))
        );
        assert_eq!(
            json_to_rbx_property_variant(&json!(1.5), None, database, &refs),
            Some(RbxVariant::Float64(1.5))
        );
        let mut dom = RbxWeakDom::new(RbxInstanceBuilder::new("DataModel"));
        let appearance = dom.insert(
            dom.root_ref(),
            RbxInstanceBuilder::new("SurfaceAppearance")
                .with_property("SurfaceSlot", RbxVariant::Int32(-1)),
        );
        let mut bytes = Vec::new();
        rbx_binary::to_writer(&mut bytes, &dom, &[appearance]).unwrap();
        let decoded = rbx_binary::from_reader(std::io::Cursor::new(bytes)).unwrap();
        let decoded = decoded.get_by_ref(decoded.root().children()[0]).unwrap();
        assert_eq!(
            decoded
                .properties
                .get(&rbx_dom_weak::Ustr::from("SurfaceSlot")),
            Some(&RbxVariant::Int32(-1))
        );
    }

    #[test]
    fn a_number_and_the_text_of_one_are_stored_as_the_type_has_them() {
        let text = |value: Value| ScalarType::String.stored(&value).unwrap();
        assert_eq!(text(json!(5.0)), "5");
        assert_eq!(text(json!(9_007_199_254_740_993_i64)), "9007199254740993");
        assert_eq!(ScalarType::Int32.stored(&json!("12")), Some(json!(12)));
        assert_eq!(ScalarType::Float.stored(&json!("0.5")), Some(json!(0.5)));
        assert_eq!(ScalarType::Int32.stored(&json!("twelve")), None);
    }

    #[test]
    fn typed_numbers_convert_with_a_descriptor() {
        let database = rbx_reflection_database::get().unwrap();
        let refs = BytecodeModelExportRefs::default();
        let descriptor = rbx_property_descriptor(database, "Part", "Transparency");
        let value = json!({"_type": "Float32", "value": 1.0});
        assert_eq!(
            json_to_rbx_property_variant(&value, descriptor, database, &refs),
            Some(RbxVariant::Float32(1.0))
        );
        let descriptor = rbx_property_descriptor(database, "IntValue", "Value");
        let value = json!({"_type": "Int64", "value": 7});
        assert_eq!(
            json_to_rbx_property_variant(&value, descriptor, database, &refs),
            Some(RbxVariant::Int64(7))
        );
    }

    /// Renium 0.8.1 did not know the collision group of a prompt, and no place
    /// with one could be built from its files any more.
    #[test]
    fn a_text_stored_before_its_property_was_known_is_built_into_a_place() {
        use crate::tests::support::{settings_document, settings_instance};

        let bytes = |held: &[u8]| json!({"_type": "BinaryString", "base64": base64::encode(held)});
        let mut prompt = settings_instance("prompt", "Open", "ProximityPrompt", None);
        (prompt.properties).insert("CollisionGroup".into(), bytes(b"Doors"));
        let document = settings_document(vec![prompt]);
        let built = crate::rbx::model::encode_settings_model(&document, true).unwrap();
        let built = rbx_binary::from_reader(built.as_slice()).unwrap();
        let prompt = built.get_by_ref(built.root().children()[0]).unwrap();
        assert_eq!(
            prompt
                .properties
                .get(&rbx_dom_weak::Ustr::from("CollisionGroup")),
            Some(&RbxVariant::String("Doors".into()))
        );

        let database = rbx_reflection_database::get().unwrap();
        let read = |held: &[u8], kind| {
            json_to_rbx_variant_for_type(&bytes(held), kind, database, &Default::default())
        };
        assert_eq!(
            read(b"rbxasset://sky.png", RbxVariantType::ContentId),
            Some(RbxVariant::ContentId("rbxasset://sky.png".into()))
        );
        assert_eq!(read(b"\xff", RbxVariantType::String), None, "no text");
    }

    /// Beside the value of a store, a place built over one from Studio would
    /// hold it twice.
    #[test]
    fn the_name_a_value_is_saved_under_is_no_value_of_its_own() {
        let database = rbx_reflection_database::get().unwrap();
        for class in database.classes.values() {
            for property in class.properties.values() {
                if let RbxPropertyKind::Canonical {
                    serialization: RbxPropertySerialization::SerializesAs(name),
                } = &property.kind
                    && let Some(saved) = class.properties.get(*name)
                {
                    let is_alias = matches!(saved.kind, RbxPropertyKind::Alias { .. });
                    assert!(is_alias, "{}.{name}", class.name);
                }
            }
        }
    }

    #[test]
    fn of_two_names_an_older_store_holds_the_logical_one_is_written() {
        use crate::tests::support::{settings_document, settings_instance};

        let database = rbx_reflection_database::get().unwrap();
        let mut humanoid = settings_instance("row", "Row", "Humanoid", None);
        (humanoid.properties).extend([
            ("Health".to_string(), json!(40)),
            ("Health_XML".to_string(), json!(60)),
        ]);
        let document = settings_document(vec![humanoid]);
        let mut refs = BytecodeModelExportRefs::default();
        refs.by_index.insert(0, RbxRef::new());
        let mut metadata = AHashMap::new();
        let mut encoder = BytecodeRbxEncoder::new(&document, database, &mut metadata, &refs);
        let raw = [
            ("Health", RawBlockValue::I64(40)),
            ("Health_XML", RawBlockValue::I64(60)),
        ];
        let from_json = encoder.build(0, BytecodeRbxBuildOptions::default());
        let options = BytecodeRbxBuildOptions::default();
        let from_raw = encoder.build_with_raw(0, &raw, None, None, &mut AHashMap::new(), options);
        for builder in [from_json, from_raw] {
            let mut dom = rbx_dom_weak::WeakDom::new(RbxInstanceBuilder::new("DataModel"));
            let row = dom.insert(dom.root_ref(), builder.unwrap());
            let held = &dom.get_by_ref(row).unwrap().properties;
            assert_eq!(held.get(&"Health".into()), Some(&RbxVariant::Float32(40.0)));
            assert_eq!(held.get(&"Health_XML".into()), None);
        }
    }

    #[test]
    fn a_template_under_its_older_name_is_written_under_both() {
        use crate::tests::support::{settings_document, settings_instance};
        use rbx_dom_weak::types::Content as RbxContent;

        let database = rbx_reflection_database::get().unwrap();
        let uri = "rbxassetid://111111";
        for (class, modern, legacy) in [
            ("Pants", "PantsTemplateContent", "PantsTemplate"),
            ("Shirt", "ShirtTemplateContent", "ShirtTemplate"),
            ("SurfaceAppearance", "TexturePackContent", "TexturePack"),
        ] {
            for stored in [legacy, modern] {
                let mut instance = settings_instance("row", "Row", class, None);
                instance.properties.insert(stored.into(), json!(uri));
                let document = settings_document(vec![instance]);
                let mut refs = BytecodeModelExportRefs::default();
                refs.by_index.insert(0, RbxRef::new());
                let mut metadata = AHashMap::new();
                let mut encoder =
                    BytecodeRbxEncoder::new(&document, database, &mut metadata, &refs);
                let builder = encoder
                    .build(0, BytecodeRbxBuildOptions::default())
                    .unwrap();
                let mut dom = rbx_dom_weak::WeakDom::new(RbxInstanceBuilder::new("DataModel"));
                let root = dom.root_ref();
                let row = dom.insert(root, builder);
                let node = dom.get_by_ref(row).unwrap();
                assert_eq!(
                    node.properties.get(&modern.into()),
                    Some(&RbxVariant::Content(RbxContent::from_uri(uri))),
                    "{class} stored as {stored}"
                );
                assert_eq!(
                    node.properties.get(&legacy.into()),
                    Some(&RbxVariant::ContentId(RbxContentId::from(uri))),
                    "{class} stored as {stored}"
                );
            }
        }
    }
}

#[cfg(test)]
mod hull_fidelity_tests {
    use super::*;

    fn hull(bytes: &[u8]) -> Value {
        serde_json::json!({"_type": "SharedString", "base64": base64::encode(bytes)})
    }

    #[test]
    fn collision_fidelity_is_read_from_the_cooked_hull_header() {
        assert_eq!(
            collision_fidelity_from_hull(&hull(b"CSGPHS\x08\0\0\0\x01\0(hull bytes)")).unwrap()["name"],
            "Hull"
        );
        assert_eq!(
            collision_fidelity_from_hull(&hull(b"CSGPHS\x08\0\0\0\x02\0(hull bytes)")).unwrap(),
            serde_json::json!({"_type": "EnumItem", "enumType": "CollisionFidelity", "name": "Default", "value": 0})
        );
        assert_eq!(
            collision_fidelity_from_hull(&hull(b"CSGPHS\x08\0\0\0\x03\0(hull bytes)")).unwrap()["value"],
            3
        );
        assert!(collision_fidelity_from_hull(&hull(b"CSGPHS\0\0\0\0BLOCK")).is_none());
        assert!(collision_fidelity_from_hull(&hull(b"CSGPHS\x08\0\0\0\x09\0x")).is_none());
        assert!(
            collision_fidelity_from_hull(&hull(b"CSGPHS\x07\0\0\0\x01\0(hull bytes)")).is_none()
        );
        for short in [&b"short"[..], b"CSGPHS\x08\0\0\0"] {
            assert!(collision_fidelity_from_hull(&hull(short)).is_none());
        }
        assert!(collision_fidelity_from_hull(&serde_json::json!("not an object")).is_none());
    }

    #[test]
    fn only_a_part_with_a_hull_of_its_own_needs_one() {
        for (class, needs) in [
            ("MeshPart", true),
            ("UnionOperation", true),
            ("Part", false),
            ("Folder", false),
        ] {
            let dom = RbxWeakDom::new(rbx_dom_weak::InstanceBuilder::new(class));
            assert_eq!(needs_box_hull(dom.root()), needs, "{class}");
        }
        for class in ["UnionOperation", "NegateOperation", "IntersectOperation"] {
            assert!(is_solid_model_operation(class), "{class}");
        }
        assert!(!is_solid_model_operation("MeshPart"));
    }

    #[test]
    fn a_row_number_names_no_target_in_another_service() {
        let own = RbxRef::new();
        let mut refs = BytecodeModelExportRefs {
            service: Some("Workspace"),
            ..Default::default()
        };
        refs.by_index.insert(1, own);
        for (service, found) in [("Workspace", own), ("ServerStorage", RbxRef::none())] {
            let reference = serde_json::json!({
                "_type": "Ref", "instanceIndex": 2, "pathSegments": [service, "Gone"],
            });
            assert_eq!(json_to_rbx_ref(&reference, &refs), found, "{service}");
            let strict = strict_model_export_ref(reference.as_object().unwrap(), &refs).unwrap();
            assert_eq!(strict.unwrap_or_else(RbxRef::none), found, "{service}");
        }
    }
}
