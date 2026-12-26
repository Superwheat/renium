use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::HashMap;

use crate::editor::types::EditorChangeSet;
use crate::studio::bridge::BridgeServer;

#[path = "native_root_access.rs"]
mod access;
#[path = "native_root_writer.rs"]
mod writer;
#[cfg(all(test, not(target_os = "macos")))]
pub(super) use access::{TEST_ACCESS, TestAccess};
#[cfg(test)]
pub(super) use writer::check_held;
pub(crate) use writer::held_fields;
pub(super) use writer::set_native_fields;

pub(crate) fn available(bridge: &BridgeServer) -> Result<bool> {
    #[cfg(test)]
    if RECORDED_WRITES.with_borrow(Option::is_some) {
        return Ok(true);
    }
    Ok(crate::studio::native::serializer::optional_native(binding(bridge))?.is_some())
}

/// Why `available` says no.
pub(crate) fn why_unavailable(bridge: &BridgeServer) -> String {
    binding(bridge).err().map_or_else(
        || "Renium could not write it then".into(),
        |error| format!("{error:#}"),
    )
}

fn binding(bridge: &BridgeServer) -> Result<()> {
    use crate::studio::{bridge::BridgeTarget, native::serializer};
    let operation = serializer::probes::NativeOperation::DescriptorBinding;
    let info = bridge.cached_bridge_info_for_target(BridgeTarget::Edit)?;
    let pid = bridge.studio_pid_for_runtime(BridgeTarget::Edit, &info.runtime_id)?;
    #[cfg(not(target_os = "macos"))]
    if serializer::probes::has_passed(pid, operation) {
        return Ok(());
    }
    let title = serializer::target_name(pid, &info.place_name)?;
    serializer::probes::run(pid, &title, operation).map(|_| ())
}

// Saved service fields unavailable to plugin property reads. Technology must
// also be captured when native identities fall back to a plugin export;
// otherwise a successful native write is overwritten by the old saved base.
pub(crate) fn capture_properties(class: &str) -> &'static [&'static str] {
    match class {
        "Lighting" => &["Technology"],
        _ => history_capture_properties(class),
    }
}

// These setters have also been checked for exact Studio history cancellation.
fn history_capture_properties(class: &str) -> &'static [&'static str] {
    match class {
        "MaterialService" => &["Use2022Materials"],
        "Workspace" => &[
            "ModelStreamingBehavior",
            "StreamOutBehavior",
            "StreamingIntegrityMode",
            "StreamingTargetRadius",
            "UseNewLuauTypeSolver",
        ],
        "StarterPlayer" => &["GameSettingsAvatar"],
        "Terrain" => &["AcquisitionMethod"],
        _ => &[],
    }
}

/// Every saved field of a service that plugins cannot read.
pub(crate) fn root_fields(class: &str) -> Result<std::collections::BTreeSet<&'static str>> {
    let database = rbx_reflection_database::get()?;
    let mut fields = crate::rbx::decode::unscriptable_root_names(database, class);
    fields.extend(capture_properties(class));
    Ok(fields)
}

/// The fields of a service that neither the plugin nor a native read gave,
/// where `read` has those they did.
pub(crate) fn unread_root_fields(
    class: &str,
    read: &Map<String, Value>,
) -> Result<Vec<&'static str>> {
    let database = rbx_reflection_database::get()?;
    let mut fields = capture_properties(class).to_vec();
    let unscriptable = crate::rbx::decode::unscriptable_root_fields(database, class);
    fields.extend(unscriptable.map(|field| field.name));
    fields.retain(|name| !read.contains_key(*name));
    Ok(fields)
}

pub(crate) fn decode_service_property(class: &str, name: &str, text: &str) -> Result<Value> {
    use rbx_dom_weak::types::{Enum, Variant};
    let database = rbx_reflection_database::get()?;
    let descriptor = crate::rbx::encode::rbx_model_property_descriptor(database, class, name)
        .context("Native service field is missing reflection metadata")?;
    let value = match &descriptor.data_type {
        rbx_reflection::DataType::Enum(enum_name) => {
            let number = database
                .enums
                .get(*enum_name)
                .and_then(|items| items.items.get(text))
                .with_context(|| format!("Invalid {class}.{name} enum value: {text}"))?;
            Variant::Enum(Enum::from_u32(*number))
        }
        rbx_reflection::DataType::Value(rbx_dom_weak::types::VariantType::Bool) => {
            Variant::Bool(text.parse().context("Invalid native service boolean")?)
        }
        rbx_reflection::DataType::Value(rbx_dom_weak::types::VariantType::Int32) => {
            Variant::Int32(text.parse().context("Invalid native service integer")?)
        }
        _ => anyhow::bail!("Unsupported native service field type"),
    };
    crate::rbx::decode::rbx_variant_to_settings_json(
        &value,
        Some(descriptor),
        database,
        &crate::rbx::model::BytecodeModelImportRefs::default(),
    )
    .context("Could not decode native service field")
}

// These engine setters participate in Studio's undo recording. Mesh fields use
// their saved setters, avoiding asset downloads and ApplyMesh's coupled writes.
// Player limits are managed through Roblox Game Settings, not Studio sync.
pub(crate) fn is_property(class: &str, name: &str) -> bool {
    name == "SourceAssetId"
        || history_capture_properties(class).contains(&name)
        || matches!(
            (class, name),
            ("Lighting", "LightingStyle" | "PrioritizeLightingQuality")
                | ("Model" | "WorldModel", "Scale")
                | ("Terrain", "Decoration" | "SmoothGrid" | "PhysicsGrid")
                | ("TextChatService", "ChatVersion")
                | ("SurfaceAppearance", "TexturePack")
                | (
                    "MeshPart",
                    "MeshId"
                        | "MeshContent"
                        | "MeshSize"
                        | "CollisionFidelity"
                        | "RenderFidelity"
                        | "FluidFidelity"
                )
        )
}

/// Whether `name` is the State of a weld outside the world that holds its parts
/// elsewhere than they stand. Studio resets it as it sets the parts of a new
/// weld, and would take the offset from where they stand.
pub(crate) fn is_weld_state(service: &str, class: &str, name: &str, value: &Value) -> bool {
    (class, name) == ("WeldConstraint", "State")
        && service != "Workspace"
        && crate::rbx::encode::json_i64(value) == Some(3)
}

/// The name under which the engine keeps what a file calls `name`.
pub(crate) fn native_name<'a>(class: &str, name: &'a str) -> &'a str {
    match (class, name) {
        ("MeshPart", "MeshContent") => "MeshId",
        ("MeshPart", "MeshSize") => "InitialSize",
        ("Model" | "WorldModel", "Scale") => "ScaleFactor",
        _ => name,
    }
}

pub(crate) fn is_creatable(class_name: &str) -> bool {
    rbx_reflection_database::get()
        .is_ok_and(|database| !class_is_not_creatable(database, class_name))
}

fn class_is_not_creatable(
    database: &rbx_reflection::ReflectionDatabase<'_>,
    class_name: &str,
) -> bool {
    matches!(class_name, "Player" | "Terrain" | "DataModel")
        || database.classes.get(class_name).is_some_and(|class| {
            class.tags.contains(&rbx_reflection::ClassTag::NotCreatable)
                || class.tags.contains(&rbx_reflection::ClassTag::Service)
        })
}

pub(crate) fn normalize_resets(changes: &mut super::types::EditorChangeSet) -> Result<()> {
    let database = rbx_reflection_database::get()?;
    for change in &mut changes.property_changes {
        let class = &change.class_name;
        // Roblox works these out of the mesh.
        (change.reset_properties).retain(|name| {
            !super::native_geometry::is_mesh_geometry_property(class, name)
                && (class != "MeshPart" || name != "MeshSize")
        });
        let not_creatable = class_is_not_creatable(database, class);
        let names = change
            .reset_properties
            .iter()
            .filter(|name| {
                is_property(&change.class_name, name) || (not_creatable && name.as_str() != "Tags")
            })
            .cloned()
            .collect::<Vec<_>>();
        for name in names {
            if change.class_name == "MeshPart" && name == "CollisionFidelity" {
                continue;
            }
            if is_property(&change.class_name, &name) {
                let value = default_value(&change.class_name, &name)?;
                change.properties.entry(name.clone()).or_insert(value);
                change.reset_properties.retain(|other| other != &name);
            } else if let Some(value) =
                crate::settings::equivalence::reflection_default_settings_value(
                    database,
                    &change.class_name,
                    &name,
                )
            {
                let value = super::review::normalize_editor_bridge_value(
                    &value,
                    None,
                    &[],
                    &super::review::EditorReferenceIds::default(),
                );
                change.properties.entry(name.clone()).or_insert(value);
                change.reset_properties.retain(|other| other != &name);
            }
        }
    }
    Ok(())
}

pub(crate) fn terrain_default_grid(name: &str) -> Result<Value> {
    default_value("Terrain", name)
}

pub(crate) fn default_value(class: &str, name: &str) -> Result<Value> {
    // Scale is a virtual plugin property; reflection does not carry its default.
    if matches!(class, "Model" | "WorldModel") && name == "Scale" {
        return Ok(serde_json::json!(1.0));
    }
    // Nor that of a fidelity, which Roblox saves with the hull it cooks at it.
    if name == "CollisionFidelity" {
        return Ok(serde_json::json!({ "_type": "EnumItem", "name": "Default" }));
    }
    let database = rbx_reflection_database::get()?;
    let saved_name =
        crate::rbx::encode::rbx_serialized_property_name_for_logical(database, class, name)
            .unwrap_or(name);
    let default = |class| {
        let default = database.find_default_property(class, saved_name);
        default.or_else(|| database.find_default_property(class, name))
    };
    let value = (database.classes.get(class))
        .and_then(default)
        .with_context(|| format!("No saved default is available for {class}.{name}"))?;
    crate::rbx::decode::rbx_variant_to_settings_json(
        value,
        crate::rbx::encode::rbx_model_property_descriptor(database, class, name),
        database,
        &crate::rbx::model::BytecodeModelImportRefs::default(),
    )
    .with_context(|| format!("Could not decode the saved default of {class}.{name}"))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RootWrite {
    index: usize,
    class_name: String,
    path_segments: Vec<String>,
    path_ordinals: Vec<usize>,
    name: String,
    value: Value,
}

impl RootWrite {
    /// The name the engine's own setter has.
    fn native_name(&self) -> &str {
        native_name(&self.class_name, &self.name)
    }

    fn is_weld_state(&self) -> bool {
        let service = self.path_segments.first().map_or("", String::as_str);
        is_weld_state(service, &self.class_name, &self.name, &self.value)
    }

    fn text(&self) -> Result<String> {
        let valid_path = if self.name == "SourceAssetId" {
            !self.path_segments.is_empty()
                && self.path_segments.iter().all(|part| !part.is_empty())
                && (self.path_segments.len() > 1 || self.path_segments[0] == self.class_name)
        } else {
            match self.class_name.as_str() {
                "Lighting" | "TextChatService" | "MaterialService" | "Workspace"
                | "StarterPlayer" => self.path_segments == [self.class_name.as_str()],
                "Terrain" => {
                    self.path_segments.len() == 2
                        && self.path_segments[0] == "Workspace"
                        && !self.path_segments[1].is_empty()
                }
                "MeshPart" | "SurfaceAppearance" | "Model" | "WorldModel" | "WeldConstraint" => {
                    self.path_segments.len() > 1
                        && self.path_segments.iter().all(|part| !part.is_empty())
                }
                _ => false,
            }
        };
        ensure!(
            self.index > 0
                && valid_path
                && self.path_ordinals.len() == self.path_segments.len()
                && self.path_ordinals.first() == Some(&1)
                && self.path_ordinals.iter().all(|ordinal| *ordinal > 0)
                && (is_property(&self.class_name, &self.name) || self.is_weld_state()),
            "Unsupported native root property or target"
        );
        if self.is_weld_state() {
            return Ok("3".into());
        }
        if self.name == "SourceAssetId" {
            let value = self
                .value
                .as_i64()
                .context("SourceAssetId requires an integer")?;
            // The plugin transports numbers as doubles; reject values it cannot
            // represent exactly rather than silently assigning another asset.
            ensure!(
                (-1..=9_007_199_254_740_991).contains(&value),
                "SourceAssetId is outside the exact transport range"
            );
            return Ok(value.to_string());
        }
        if matches!(self.class_name.as_str(), "Model" | "WorldModel") && self.name == "Scale" {
            let value = self
                .value
                .as_f64()
                .context("Model scale requires a number")?;
            ensure!(
                value.is_finite()
                    && value > 0.0
                    && (value as f32).is_finite()
                    && (value as f32) > 0.0,
                "Model scale must be finite and positive"
            );
            return Ok(value.to_string());
        }
        if self.class_name == "Terrain" && self.name == "SmoothGrid" {
            ensure!(
                self.value.is_object(),
                "Terrain sync requires native grid fields"
            );
            return Ok(String::new());
        }
        if matches!(self.class_name.as_str(), "Workspace" | "StarterPlayer")
            || self.class_name == "Terrain" && self.name == "AcquisitionMethod"
        {
            let text = if self.name == "StreamingTargetRadius" {
                let number = self
                    .value
                    .as_i64()
                    .context("StreamingTargetRadius requires an integer")?;
                ensure!(
                    (0..=i64::from(i32::MAX)).contains(&number),
                    "Invalid streaming radius"
                );
                number.to_string()
            } else {
                ensure!(
                    self.value["_type"] == "EnumItem",
                    "Native service field requires a typed enum"
                );
                self.value["name"]
                    .as_str()
                    .context("Native service enum omitted its name")?
                    .to_owned()
            };
            let decoded = decode_service_property(&self.class_name, &self.name, &text)?;
            if let Some(enum_type) = self.value.get("enumType") {
                ensure!(
                    enum_type.as_str().is_some_and(|name| {
                        name.strip_prefix("Enum.").unwrap_or(name)
                            == decoded["enumType"]
                                .as_str()
                                .unwrap_or("")
                                .trim_start_matches("Enum.")
                    }),
                    "Native service enum has the wrong type"
                );
            }
            if let Some(number) = self.value.get("value") {
                ensure!(
                    number == &decoded["value"],
                    "Native service enum has a conflicting numeric value"
                );
            }
            return Ok(text);
        }
        if self.class_name == "SurfaceAppearance" {
            return Ok(self
                .value
                .as_str()
                .context("TexturePack requires a URI string")?
                .to_owned());
        }
        if self.class_name == "MeshPart" {
            return match self.name.as_str() {
                "MeshId" | "MeshContent" => Ok(self
                    .value
                    .as_str()
                    .context("Mesh content requires a URI string")?
                    .to_owned()),
                "MeshSize" => {
                    ensure!(
                        self.value["_type"] == "Vector3",
                        "MeshSize requires a Vector3"
                    );
                    let number = |key: &str| -> Result<String> {
                        let n = self.value[key]
                            .as_f64()
                            .context("MeshSize requires three numbers")?;
                        ensure!(
                            n.is_finite() && n >= 0.0 && (n as f32).is_finite(),
                            "MeshSize must be finite and nonnegative"
                        );
                        Ok(n.to_string())
                    };
                    Ok(format!(
                        "{}, {}, {}",
                        number("x")?,
                        number("y")?,
                        number("z")?
                    ))
                }
                _ => {
                    ensure!(
                        self.value["_type"] == "EnumItem"
                            && self.value.get("enumType").is_none_or(|value| {
                                value.as_str().is_some_and(|name| {
                                    name.strip_prefix("Enum.").unwrap_or(name) == self.name
                                })
                            }),
                        "Mesh fidelity requires its typed enum value"
                    );
                    let name = self.value["name"]
                        .as_str()
                        .context("Missing mesh fidelity name")?;
                    let database = rbx_reflection_database::get()?;
                    ensure!(
                        database
                            .enums
                            .get(self.name.as_str())
                            .is_some_and(|items| items.items.contains_key(name)),
                        "Unsupported mesh fidelity value"
                    );
                    Ok(name.to_owned())
                }
            };
        }
        let enum_names: Option<&[&str]> = match self.name.as_str() {
            "LightingStyle" => Some(&["Soft", "Realistic"]),
            "ChatVersion" => Some(&["LegacyChatService", "TextChatService"]),
            _ => None,
        };
        if let Some(enum_names) = enum_names {
            ensure!(
                self.value["_type"] == "EnumItem"
                    && self
                        .value
                        .get("enumType")
                        .is_none_or(|value| value
                            .as_str()
                            .is_some_and(
                                |name| name.strip_prefix("Enum.").unwrap_or(name) == self.name
                            )),
                "{} requires its typed enum value",
                self.name
            );
            let name = self.value["name"]
                .as_str()
                .context("Missing native root enum name")?;
            ensure!(enum_names.contains(&name), "Unsupported {}", self.name);
            return Ok(name.to_string());
        }
        Ok(self
            .value
            .as_bool()
            .context("Root property requires a boolean")?
            .to_string())
    }
}

#[derive(Default)]
pub(crate) struct NativeRootVerification {
    pub(crate) completed_dispatches: usize,
    fields: HashMap<(String, String), Map<String, Value>>,
    pub(crate) before_terrain_grids: Option<Value>,
}

impl NativeRootVerification {
    pub(crate) fn extend(&mut self, other: Self) {
        self.completed_dispatches += other.completed_dispatches;
        for (key, fields) in other.fields {
            self.fields.entry(key).or_default().extend(fields);
        }
        if self.before_terrain_grids.is_none() {
            self.before_terrain_grids = other.before_terrain_grids;
        }
    }

    fn record_verified_field(
        &mut self,
        class_name: &str,
        path_segments: &[String],
        path_ordinals: &[usize],
        name: &str,
        value: Value,
    ) {
        let key = Self::target_key(class_name, path_segments, path_ordinals);
        self.fields
            .entry(key)
            .or_default()
            .insert(name.to_string(), value);
    }

    fn target_key(class: &str, path: &[String], ordinals: &[usize]) -> (String, String) {
        let mut ordinals = ordinals.to_vec();
        ordinals.resize(path.len(), 1);
        (
            class.to_string(),
            crate::bytecode::edit::instance_path_parts_key(path, &ordinals),
        )
    }

    fn record(&mut self, write: RootWrite) {
        self.completed_dispatches += 1;
        let key = Self::target_key(
            &write.class_name,
            &write.path_segments,
            &write.path_ordinals,
        );
        let fields = self.fields.entry(key).or_default();
        match write.value {
            Value::Object(values)
                if write.class_name == "Terrain" && write.name == "SmoothGrid" =>
            {
                fields.extend(values)
            }
            value => {
                fields.insert(write.name, value);
            }
        }
    }

    pub(crate) fn verified_fields(&self, row: &crate::editor::types::EditorPropertyChange) -> u64 {
        let key = Self::target_key(&row.class_name, &row.path_segments, &row.path_ordinals);
        let Some(fields) = self.fields.get(&key) else {
            return 0;
        };
        row.properties
            .iter()
            .filter(|(name, value)| fields.get(*name) == Some(*value))
            .count() as u64
    }

    pub(crate) fn remove_verified_properties(
        &self,
        row: &mut crate::editor::types::EditorPropertyChange,
    ) {
        let key = Self::target_key(&row.class_name, &row.path_segments, &row.path_ordinals);
        if let Some(fields) = self.fields.get(&key) {
            row.properties
                .retain(|name, value| fields.get(name) != Some(value));
        }
    }
}

fn decode_terrain_grid_value(value: &Value) -> Result<Vec<u8>> {
    let value = crate::settings::held::resolve(value);
    ensure!(
        value["_type"] == "BinaryString",
        "Terrain grid requires a BinaryString"
    );
    base64::decode(
        value["base64"]
            .as_str()
            .context("Terrain grid omitted its bytes")?,
    )
    .context("Invalid Terrain grid encoding")
}

fn terrain_fingerprint_matches(
    fingerprint_base64: &str,
    expected_smooth: Option<&[u8]>,
    expected_physics: Option<&[u8]>,
) -> Result<(bool, bool)> {
    use sha2::{Digest, Sha256};
    let bytes = base64::decode(fingerprint_base64).context("Invalid Terrain fingerprint")?;
    ensure!(bytes.len() == 64, "Invalid Terrain fingerprint length");
    let smooth_ok =
        expected_smooth.is_some_and(|grid| Sha256::digest(grid).as_slice() == &bytes[..32]);
    let physics_ok =
        expected_physics.is_some_and(|grid| Sha256::digest(grid).as_slice() == &bytes[32..64]);
    Ok((smooth_ok, physics_ok))
}

/// `Terrain.SmoothGrid` and `PhysicsGrid` are applied before the native loader
/// runs, so pre-import writes cannot be credited before import completes. This
/// re-reads their live SHA-256 fingerprint after the loader finishes; any
/// mismatch or query error leaves them uncredited so full readback decides.
pub(crate) fn verify_terrain_grids_after_import(
    bridge: &BridgeServer,
    pre_import_changes: &[crate::editor::types::EditorPropertyChange],
) -> NativeRootVerification {
    match try_verify_terrain_grids_after_import(bridge, pre_import_changes) {
        Ok(verified) => verified,
        Err(error) => {
            crate::app::output::log_global(
                4,
                format_args!(
                    "[renium] post-import terrain verification unavailable; leaving to readback: {error:#}"
                ),
            );
            NativeRootVerification::default()
        }
    }
}

fn try_verify_terrain_grids_after_import(
    bridge: &BridgeServer,
    pre_import_changes: &[crate::editor::types::EditorPropertyChange],
) -> Result<NativeRootVerification> {
    let mut verified = NativeRootVerification::default();
    let terrain_rows = pre_import_changes
        .iter()
        .filter(|row| {
            row.class_name == "Terrain"
                && (row.properties.contains_key("SmoothGrid")
                    || row.properties.contains_key("PhysicsGrid"))
        })
        .collect::<Vec<_>>();
    if terrain_rows.is_empty() {
        return Ok(verified);
    }
    let (_, pid, title) = access::studio(bridge)?;
    for row in terrain_rows {
        let mut ordinals = row.path_ordinals.clone();
        ordinals.resize(row.path_segments.len(), 1);
        let expected_smooth = row
            .properties
            .get("SmoothGrid")
            .map(decode_terrain_grid_value)
            .transpose()?;
        let expected_physics = row
            .properties
            .get("PhysicsGrid")
            .map(decode_terrain_grid_value)
            .transpose()?;
        let mut terrain = access::prepare_terrain(pid, &title, &row.path_segments, &ordinals)?;
        let _ = terrain.write("renium-verify-terrain", None, None)?;
        let (smooth_ok, physics_ok) = terrain_fingerprint_matches(
            &terrain.fingerprint(),
            expected_smooth.as_deref(),
            expected_physics.as_deref(),
        )?;
        if (expected_smooth.is_some() && !smooth_ok) || (expected_physics.is_some() && !physics_ok)
        {
            crate::app::output::log_global(
                4,
                format_args!(
                    "[renium] post-import terrain verification mismatch: smooth_ok={smooth_ok} physics_ok={physics_ok}"
                ),
            );
        }
        if smooth_ok && let Some(val) = row.properties.get("SmoothGrid") {
            verified.record_verified_field(
                &row.class_name,
                &row.path_segments,
                &ordinals,
                "SmoothGrid",
                val.clone(),
            );
        }
        if physics_ok && let Some(val) = row.properties.get("PhysicsGrid") {
            verified.record_verified_field(
                &row.class_name,
                &row.path_segments,
                &ordinals,
                "PhysicsGrid",
                val.clone(),
            );
        }
    }
    Ok(verified)
}

pub(crate) fn apply(
    bridge: &BridgeServer,
    summary: &mut Map<String, Value>,
    transaction_id: Option<&str>,
    changes: &EditorChangeSet,
) -> Result<NativeRootVerification> {
    changes.give_grids_back(summary);
    let mut verified = NativeRootVerification::default();
    let Some(rows) = summary.remove("nativeRootWrites") else {
        return Ok(verified);
    };
    let mut writes: Vec<RootWrite> =
        serde_json::from_value(rows).context("Invalid native root writes")?;
    writes.sort_by_key(|write| write.class_name == "Terrain" && write.name == "SmoothGrid");
    let transaction_id = transaction_id.context("Native root writes require a transaction")?;
    let texts = writes
        .iter()
        .map(RootWrite::text)
        .collect::<Result<Vec<_>>>()?;
    #[cfg(test)]
    let writing = !writes.is_empty() && !record_test_writes(&writes);
    #[cfg(not(test))]
    let writing = !writes.is_empty();
    if writing {
        let known_before_terrain = changes.known_before_terrain();
        verified.before_terrain_grids = write_all(
            bridge,
            transaction_id,
            &writes,
            &texts,
            known_before_terrain,
        )?;
    }
    // Keep exact native readback local to this transaction and requested
    // values. Terrain also rechecks both grids at the native commit boundary.
    for write in writes {
        verified.record(write);
    }
    Ok(verified)
}

use writer::apply as write_all;

pub(crate) fn smooth_grid_chunks(
    bytes: &[u8],
) -> Result<std::collections::BTreeMap<[i32; 3], &[u8]>> {
    let mut chunks = std::collections::BTreeMap::new();
    if bytes.is_empty() {
        return Ok(chunks);
    }
    ensure!(
        bytes.len() >= 2 && bytes[0] == 1 && bytes[1] == 5,
        "Unsupported Terrain SmoothGrid version or chunk size"
    );
    let mut offset = 2usize;
    let mut prev = [0i64; 3];
    while offset < bytes.len() {
        ensure!(offset + 12 <= bytes.len(), "Truncated Terrain SmoothGrid");
        let mut delta = [0u32; 3];
        for _ in 0..4 {
            for slot in &mut delta {
                *slot = (*slot << 8) | u32::from(bytes[offset]);
                offset += 1;
            }
        }
        let mut coord = [0i32; 3];
        for axis in 0..3 {
            let signed = i64::from(delta[axis] as i32);
            let next = prev[axis] + signed;
            ensure!(
                next >= i64::from(i32::MIN) && next <= i64::from(i32::MAX),
                "Terrain chunk coordinate overflow"
            );
            coord[axis] = next as i32;
            prev[axis] = next;
        }
        let payload_start = offset;
        let mut cell = 0usize;
        while cell < 32768 {
            ensure!(offset < bytes.len(), "Truncated Terrain SmoothGrid");
            let tag = bytes[offset];
            offset += 1;
            if (tag & 64) != 0 {
                ensure!(offset < bytes.len(), "Truncated Terrain SmoothGrid");
                offset += 1;
            }
            let mut count = 1usize;
            if (tag & 128) != 0 {
                ensure!(offset < bytes.len(), "Truncated Terrain SmoothGrid");
                let repeat = bytes[offset];
                offset += 1;
                if repeat != 0 {
                    count += usize::from(repeat);
                } else {
                    ensure!(offset < bytes.len(), "Truncated Terrain SmoothGrid");
                    offset += 1;
                }
            }
            ensure!(count <= 32768 - cell, "Terrain run exceeds its chunk");
            cell += count;
        }
        chunks.insert(coord, &bytes[payload_start..offset]);
    }
    Ok(chunks)
}

/// A chunk whose cells all hold no material, occupancy or water. Studio
/// drops such a chunk from a grid it loads.
fn air_chunk(raw: &[u8]) -> bool {
    let mut bytes = raw.iter();
    while let Some(tag) = bytes.next() {
        if tag & 63 != 0 || (tag & 64 != 0 && bytes.next() != Some(&0)) {
            return false;
        }
        // A run length of zero is followed by the cell's water level.
        if tag & 128 != 0 && bytes.next() == Some(&0) && bytes.next() != Some(&0) {
            return false;
        }
    }
    true
}

/// Whether two grids hold the same voxels: the same chunks, those of air
/// alone aside.
pub(crate) fn smooth_grids_match(left: &[u8], right: &[u8]) -> bool {
    let solid = |grid| {
        smooth_grid_chunks(grid).map(|mut chunks| {
            chunks.retain(|_, raw| !air_chunk(raw));
            chunks
        })
    };
    left == right || matches!((solid(left), solid(right)), (Ok(left), Ok(right)) if left == right)
}

fn removed_smooth_grid_chunks(before: &[u8], target: &[u8]) -> Result<Vec<[i32; 3]>> {
    let old = smooth_grid_chunks(before)?;
    let desired = smooth_grid_chunks(target)?;
    Ok(old
        .iter()
        .filter(|(coord, raw)| {
            !air_chunk(raw) && desired.get(*coord).is_none_or(|raw| air_chunk(raw))
        })
        .map(|(coord, _)| *coord)
        .collect())
}

fn decode_before_terrain_grids(payload_b64: &str) -> Result<(Value, Option<Vec<u8>>)> {
    use rbx_dom_weak::types::Variant;
    let bytes = base64::decode(payload_b64).context("Invalid before-Terrain payload base64")?;
    let dom = rbx_binary::from_reader(std::io::Cursor::new(&bytes))
        .context("Invalid before-Terrain RBXM payload")?;
    let terrain = dom
        .root()
        .children()
        .iter()
        .filter_map(|id| dom.get_by_ref(*id))
        .find(|inst| inst.class == "Terrain")
        .context("Before-Terrain payload omitted Terrain")?;
    let mut map = Map::new();
    let mut smooth_raw = None;
    for name in ["SmoothGrid", "PhysicsGrid"] {
        if let Some(Variant::BinaryString(grid)) =
            terrain.properties.get(&rbx_dom_weak::Ustr::from(name))
        {
            let slice: &[u8] = grid.as_ref();
            if name == "SmoothGrid" {
                smooth_raw = Some(slice.to_vec());
            }
            map.insert(
                name.to_string(),
                serde_json::json!({
                    "_type": "BinaryString",
                    "base64": base64::encode(slice),
                }),
            );
        }
    }
    Ok((Value::Object(map), smooth_raw))
}

#[cfg(test)]
thread_local! {
    pub(crate) static RECORDED_WRITES: std::cell::RefCell<Option<Vec<serde_json::Value>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn record_test_writes(writes: &[RootWrite]) -> bool {
    RECORDED_WRITES.with_borrow_mut(|recorded| {
        let Some(recorded) = recorded else {
            return false;
        };
        recorded.extend(
            writes
                .iter()
                .map(|write| serde_json::json!([write.path_segments, write.name, write.value])),
        );
        true
    })
}

#[cfg(test)]
#[path = "native_root_write_tests.rs"]
mod write_tests;

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::json;

    #[test]
    fn terrain_receipt_only_verifies_the_written_target_and_bytes() {
        use crate::editor::types::EditorPropertyChange;
        let grid = json!({"_type": "BinaryString", "base64": "YWJj"});
        let mut row = EditorPropertyChange {
            service: "Workspace".into(),
            settings_id: None,
            path_segments: vec!["Workspace".into(), "Terrain".into()],
            path_ordinals: vec![],
            class_name: "Terrain".into(),
            properties: Map::from_iter([
                ("SmoothGrid".into(), grid.clone()),
                ("PhysicsGrid".into(), grid.clone()),
            ]),
            reset_properties: vec![],
            attributes: Map::new(),
            deleted_attributes: vec![],
            attributes_complete: false,
        };
        assert_eq!(NativeRootVerification::default().verified_fields(&row), 0);
        let mut verified = NativeRootVerification::default();
        verified.record(RootWrite {
            index: 1,
            class_name: "Terrain".into(),
            path_segments: row.path_segments.clone(),
            path_ordinals: vec![1, 1],
            name: "SmoothGrid".into(),
            value: json!({"SmoothGrid": grid}),
        });
        assert_eq!(verified.verified_fields(&row), 1);
        let mut remaining = row.clone();
        verified.remove_verified_properties(&mut remaining);
        assert!(!remaining.properties.contains_key("SmoothGrid"));
        assert!(remaining.properties.contains_key("PhysicsGrid"));
        row.properties.insert(
            "SmoothGrid".into(),
            json!({"_type": "BinaryString", "base64": "ZA=="}),
        );
        assert_eq!(verified.verified_fields(&row), 0);
        let mut remaining = row.clone();
        verified.remove_verified_properties(&mut remaining);
        assert_eq!(remaining.properties, row.properties);
        row.properties.insert("SmoothGrid".into(), grid);
        row.path_ordinals = vec![1, 2];
        assert_eq!(verified.verified_fields(&row), 0);
        row.path_ordinals.clear();
        row.class_name = "TerrainRegion".into();
        assert_eq!(verified.verified_fields(&row), 0);
    }

    #[test]
    fn captured_service_fields_roundtrip_through_typed_native_writes() {
        for (class, name, text) in [
            ("Workspace", "ModelStreamingBehavior", "Improved"),
            ("Workspace", "StreamOutBehavior", "Opportunistic"),
            (
                "Workspace",
                "StreamingIntegrityMode",
                "PauseOutsideLoadedArea",
            ),
            ("Workspace", "StreamingTargetRadius", "900"),
            ("Workspace", "UseNewLuauTypeSolver", "Disabled"),
            ("StarterPlayer", "GameSettingsAvatar", "R6"),
        ] {
            let mut write = RootWrite {
                index: 1,
                class_name: class.into(),
                path_segments: vec![class.into()],
                path_ordinals: vec![1],
                name: name.into(),
                value: decode_service_property(class, name, text).unwrap(),
            };
            assert_eq!(write.text().unwrap(), text, "{class}.{name}");
            write.value = default_value(class, name).unwrap();
            assert!(
                write.text().is_ok(),
                "Default {class}.{name}: {:?}",
                write.value
            );
            if name != "StreamingTargetRadius" {
                write.value["enumType"] = json!("WrongType");
                assert!(write.text().is_err());
                write.value = decode_service_property(class, name, text).unwrap();
                write.value["value"] = json!(9999);
                assert!(write.text().is_err());
                assert!(decode_service_property(class, name, "MissingValue").is_err());
            } else {
                for invalid in [json!(-1), json!(1.5), json!(2147483648_i64), json!("900")] {
                    write.value = invalid;
                    assert!(write.text().is_err());
                }
            }
            write.path_segments.push("Foreign".into());
            write.path_ordinals.push(1);
            assert!(write.text().is_err());
        }
        for (class, name, text) in [
            ("Workspace", "SignalBehavior", "Deferred"),
            ("Lighting", "Technology", "Future"),
            ("Players", "BanningEnabled", "true"),
        ] {
            assert!(!is_property(class, name));
            assert!(root_fields(class).unwrap().contains(name));
            assert!(decode_service_property(class, name, text).is_ok());
            assert!(decode_service_property(class, name, "MissingValue").is_err());
        }
        let read = Map::from_iter([("StreamingTargetRadius".into(), json!(1024))]);
        let unread = unread_root_fields("Workspace", &read).unwrap();
        assert!(unread.contains(&"ModelStreamingBehavior"));
        assert!(!unread.contains(&"StreamingTargetRadius"));
        assert!(!root_fields("Lighting").unwrap().contains("Outlines"));
    }

    #[test]
    fn post_import_terrain_verification_checks_live_fingerprint_and_rejects_mismatch() {
        use sha2::{Digest, Sha256};

        let smooth_bytes = b"\x01\x05smooth-grid-bytes";
        let physics_bytes = b"physics-grid-bytes";
        let mut matching_fp = Vec::with_capacity(64);
        matching_fp.extend_from_slice(&Sha256::digest(smooth_bytes));
        matching_fp.extend_from_slice(&Sha256::digest(physics_bytes));

        let terrain_row = crate::editor::types::EditorPropertyChange {
            service: "Workspace".into(),
            class_name: "Terrain".into(),
            path_segments: vec!["Workspace".into(), "Terrain".into()],
            path_ordinals: vec![1, 1],
            properties: serde_json::from_value(json!({
                "SmoothGrid": {"_type": "BinaryString", "base64": base64::encode(smooth_bytes)},
                "PhysicsGrid": {"_type": "BinaryString", "base64": base64::encode(physics_bytes)},
                "Decoration": true,
            }))
            .unwrap(),
            ..Default::default()
        };
        let bridge = crate::studio::bridge::routing_tests::fixture();

        let state = std::rc::Rc::new(std::cell::RefCell::new(access::TestAccess {
            fingerprint: base64::encode(&matching_fp),
            ..Default::default()
        }));
        access::TEST_ACCESS.with(|slot| *slot.borrow_mut() = Some(std::rc::Rc::clone(&state)));
        let verified =
            verify_terrain_grids_after_import(&bridge, std::slice::from_ref(&terrain_row));
        access::TEST_ACCESS.with(|slot| *slot.borrow_mut() = None);
        assert_eq!(state.borrow().writes, 0);
        assert_eq!(verified.verified_fields(&terrain_row), 2);
        let mut remaining = terrain_row.clone();
        verified.remove_verified_properties(&mut remaining);
        assert!(!remaining.properties.contains_key("SmoothGrid"));
        assert!(!remaining.properties.contains_key("PhysicsGrid"));
        assert!(remaining.properties.contains_key("Decoration"));

        let mut mismatched_fp = Vec::with_capacity(64);
        mismatched_fp.extend_from_slice(&Sha256::digest(b"different-smooth"));
        mismatched_fp.extend_from_slice(&Sha256::digest(b"different-physics"));
        let bad_state = std::rc::Rc::new(std::cell::RefCell::new(access::TestAccess {
            fingerprint: base64::encode(&mismatched_fp),
            ..Default::default()
        }));
        access::TEST_ACCESS.with(|slot| *slot.borrow_mut() = Some(std::rc::Rc::clone(&bad_state)));
        let rejected =
            verify_terrain_grids_after_import(&bridge, std::slice::from_ref(&terrain_row));
        access::TEST_ACCESS.with(|slot| *slot.borrow_mut() = None);
        assert_eq!(bad_state.borrow().writes, 0);
        assert_eq!(rejected.verified_fields(&terrain_row), 0);

        let failed_state = std::rc::Rc::new(std::cell::RefCell::new(access::TestAccess {
            fingerprint: "not-valid-base64!!!".into(),
            ..Default::default()
        }));
        access::TEST_ACCESS
            .with(|slot| *slot.borrow_mut() = Some(std::rc::Rc::clone(&failed_state)));
        let failed = verify_terrain_grids_after_import(&bridge, std::slice::from_ref(&terrain_row));
        access::TEST_ACCESS.with(|slot| *slot.borrow_mut() = None);
        assert_eq!(failed.verified_fields(&terrain_row), 0);
    }

    #[test]
    fn mesh_setters_validate_content_dimensions_and_fidelity() {
        let mut write = RootWrite {
            index: 1,
            class_name: "MeshPart".into(),
            path_segments: vec!["TestService".into(), "Mesh".into()],
            path_ordinals: vec![1, 1],
            name: "MeshContent".into(),
            value: json!("rbxassetid://140047959108196"),
        };
        assert_eq!(write.text().unwrap(), "rbxassetid://140047959108196");
        write.value = json!({"_type":"Content", "Object":"foreign"});
        assert!(write.text().is_err());
        write.name = "MeshSize".into();
        write.value = json!({"_type":"Vector3","x":1.5,"y":0,"z":3});
        assert_eq!(write.text().unwrap(), "1.5, 0, 3");
        write.value["x"] = json!(-1);
        assert!(write.text().is_err());
        write.name = "CollisionFidelity".into();
        write.value = json!({"_type":"EnumItem","name":"Hull"});
        assert_eq!(write.text().unwrap(), "Hull");
        write.value["enumType"] = json!("Material");
        assert!(write.text().is_err());
        write.value = json!({"_type":"EnumItem","name":"Missing"});
        assert!(write.text().is_err());
        write.path_segments.clear();
        assert!(write.text().is_err());
    }

    #[test]
    fn native_root_writes_validate_scope_and_exact_value_types() {
        let mut write = RootWrite {
            index: 1,
            class_name: "Terrain".into(),
            path_segments: vec!["Workspace".into(), "Terrain".into()],
            path_ordinals: vec![1, 1],
            name: "Decoration".into(),
            value: json!(true),
        };
        assert_eq!(write.text().unwrap(), "true");
        write.value = json!("true");
        assert!(write.text().is_err());
        write.value = json!(false);
        write.path_ordinals[1] = 0;
        assert!(write.text().is_err());
        write.path_ordinals[1] = 1;
        write.path_segments[1] = "Other".into();
        write.path_ordinals[1] = 2;
        assert_eq!(write.text().unwrap(), "false");
        write.path_segments[0] = "OtherService".into();
        assert!(write.text().is_err());
        write.class_name = "Lighting".into();
        write.path_segments = vec!["Lighting".into()];
        write.path_ordinals = vec![1];
        write.name = "LightingStyle".into();
        write.value = json!({"_type":"EnumItem","enumType":"LightingStyle","name":"Realistic"});
        assert_eq!(write.text().unwrap(), "Realistic");
        write.value["enumType"] = json!("Material");
        assert!(write.text().is_err());
        write.value.as_object_mut().unwrap().remove("enumType");
        assert_eq!(write.text().unwrap(), "Realistic");
        assert!(!is_property("Players", "PreferredPlayersInternal"));
        write.class_name = "TextChatService".into();
        write.path_segments = vec!["TextChatService".into()];
        write.name = "ChatVersion".into();
        write.value =
            json!({"_type":"EnumItem","enumType":"Enum.ChatVersion","name":"TextChatService"});
        assert_eq!(write.text().unwrap(), "TextChatService");
        write.value["name"] = json!("Realistic");
        assert!(write.text().is_err());
        write.path_segments.push("Foreign".into());
        write.value["name"] = json!("LegacyChatService");
        assert!(write.text().is_err());
    }

    #[test]
    fn model_scale_uses_validated_native_metadata() {
        for class in ["Model", "WorldModel"] {
            let mut write = RootWrite {
                index: 1,
                class_name: class.into(),
                path_segments: vec!["ServerStorage".into(), "Car".into()],
                path_ordinals: vec![1, 1],
                name: "Scale".into(),
                value: json!(0.95),
            };
            assert_eq!(write.text().unwrap(), "0.95");
            assert_eq!(default_value(class, "Scale").unwrap(), json!(1.0));
            for invalid in [
                json!(0),
                json!(-1),
                json!("0.95"),
                json!(1e100),
                json!(1e-100),
            ] {
                write.value = invalid;
                assert!(write.text().is_err());
            }
        }
        assert!(!is_property("Part", "Scale"));
    }

    #[test]
    fn source_asset_ids_preserve_inherited_metadata_and_validate_transport() {
        let mut write = RootWrite {
            index: 1,
            class_name: "Sky".into(),
            path_segments: vec!["Lighting".into(), "Sky".into()],
            path_ordinals: vec![1, 1],
            name: "SourceAssetId".into(),
            value: json!(9562541253_i64),
        };
        assert_eq!(write.text().unwrap(), "9562541253");
        write.value = default_value("Sky", "SourceAssetId").unwrap();
        assert_eq!(write.text().unwrap(), "-1");
        for invalid in [
            json!(-2),
            json!(1.5),
            json!("123"),
            json!(9_007_199_254_740_992_i64),
        ] {
            write.value = invalid;
            assert!(write.text().is_err());
        }
        let database = rbx_reflection_database::get().unwrap();
        for class in ["Sky", "Model", "Part", "Lighting"] {
            assert!(is_property(class, "SourceAssetId"));
            assert!(!super::super::review::is_engine_managed_editor_property(
                class,
                "SourceAssetId",
                database
            ));
        }
    }

    #[test]
    fn only_a_weld_that_holds_its_parts_elsewhere_gets_its_state_back() {
        let write = |service: &str, value| RootWrite {
            index: 1,
            class_name: "WeldConstraint".into(),
            path_segments: [service, "Part", "Weld"].map(String::from).to_vec(),
            path_ordinals: vec![1; 3],
            name: "State".into(),
            value,
        };
        assert_eq!(write("ServerStorage", json!(3)).text().unwrap(), "3");
        for (service, state) in [("Workspace", 3), ("ServerStorage", 1), ("ServerStorage", 0)] {
            assert!(write(service, json!(state)).text().is_err());
        }
        assert!(!is_property("WeldConstraint", "State"), "no edit sets it");
    }

    #[test]
    fn material_mode_preserves_boolean_values_and_serialized_default() {
        let mut write = RootWrite {
            index: 1,
            class_name: "MaterialService".into(),
            path_segments: vec!["MaterialService".into()],
            path_ordinals: vec![1],
            name: "Use2022Materials".into(),
            value: json!(true),
        };
        assert_eq!(write.text().unwrap(), "true");
        write.value = json!(false);
        assert_eq!(write.text().unwrap(), "false");
        assert_eq!(
            default_value("MaterialService", "Use2022Materials").unwrap(),
            json!(false)
        );
        write.value = json!("false");
        assert!(write.text().is_err());
        write.value = json!(true);
        write.path_segments.push("Foreign".into());
        write.path_ordinals.push(1);
        assert!(write.text().is_err());
        assert!(!is_property("MaterialService", "Use2022MaterialsXml"));
        assert!(!is_property("Folder", "Use2022Materials"));
    }

    #[test]
    fn a_mesh_gets_its_fluid_fidelity_back_by_its_default() {
        let default = default_value("MeshPart", "FluidFidelity").unwrap();
        assert_eq!(default["name"], "Automatic");
    }

    #[test]
    fn texture_pack_setter_requires_exact_class_uri_and_instance_path() {
        let mut write = RootWrite {
            index: 1,
            class_name: "SurfaceAppearance".into(),
            path_segments: vec![
                "Workspace".into(),
                "Mesh".into(),
                "SurfaceAppearance".into(),
            ],
            path_ordinals: vec![1, 2, 1],
            name: "TexturePack".into(),
            value: json!("rbxassetid://101329920584785"),
        };
        assert_eq!(write.text().unwrap(), "rbxassetid://101329920584785");
        write.value = json!("");
        assert_eq!(write.text().unwrap(), "");
        assert_eq!(
            default_value("SurfaceAppearance", "TexturePack").unwrap(),
            ""
        );
        write.value = json!({"_type":"Content", "Object":"foreign"});
        assert!(write.text().is_err());
        write.value = json!("rbxassetid://101329920584785");
        write.class_name = "Folder".into();
        assert!(write.text().is_err());
        write.class_name = "SurfaceAppearance".into();
        write.path_segments.truncate(1);
        write.path_ordinals.truncate(1);
        assert!(write.text().is_err());
        assert!(!is_property("MaterialVariant", "TexturePack"));
    }

    #[test]
    fn normalize_resets_resolves_non_creatable_and_service_defaults() {
        let mut changes = super::super::types::EditorChangeSet {
            property_changes: vec![
                super::super::types::EditorPropertyChange {
                    service: "Workspace".into(),
                    settings_id: None,
                    path_segments: vec!["Workspace".into(), "Terrain".into()],
                    path_ordinals: vec![1, 1],
                    class_name: "Terrain".into(),
                    properties: Map::new(),
                    reset_properties: ["WaterWaveSize", "MaterialColors", "Tags"]
                        .map(String::from)
                        .into(),
                    attributes: Map::new(),
                    deleted_attributes: vec![],
                    attributes_complete: false,
                },
                super::super::types::EditorPropertyChange {
                    service: "Workspace".into(),
                    settings_id: None,
                    path_segments: vec!["Workspace".into()],
                    path_ordinals: vec![1],
                    class_name: "Workspace".into(),
                    properties: Map::new(),
                    reset_properties: vec!["Gravity".into()],
                    attributes: Map::new(),
                    deleted_attributes: vec![],
                    attributes_complete: false,
                },
                super::super::types::EditorPropertyChange {
                    service: "Workspace".into(),
                    settings_id: None,
                    path_segments: vec!["Workspace".into(), "Part".into()],
                    path_ordinals: vec![1, 1],
                    class_name: "Part".into(),
                    properties: Map::new(),
                    reset_properties: vec!["Transparency".into()],
                    attributes: Map::new(),
                    deleted_attributes: vec![],
                    attributes_complete: false,
                },
                super::super::types::EditorPropertyChange {
                    service: "Workspace".into(),
                    path_segments: vec!["Workspace".into(), "Mesh".into()],
                    path_ordinals: vec![1, 1],
                    class_name: "MeshPart".into(),
                    reset_properties: ["MeshSize", "Transparency", "UnscaledVolume"]
                        .map(String::from)
                        .into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        normalize_resets(&mut changes).unwrap();
        assert_eq!(
            changes.property_changes[3].reset_properties,
            vec!["Transparency"]
        );
        assert!(
            changes.property_changes[0]
                .properties
                .contains_key("WaterWaveSize")
        );
        assert!(changes.property_changes[0].properties["MaterialColors"]["colors"].is_object());
        assert_eq!(changes.property_changes[0].reset_properties, vec!["Tags"]);
        assert!(
            changes.property_changes[1]
                .properties
                .contains_key("Gravity")
        );
        assert!(changes.property_changes[1].reset_properties.is_empty());
        assert!(changes.property_changes[2].properties.is_empty());
        assert_eq!(
            changes.property_changes[2].reset_properties,
            vec!["Transparency"]
        );
    }

    #[test]
    fn grids_match_but_for_chunks_of_air_alone() {
        // A chunk is its coordinate's twelve bytes and 128 runs of 256 cells.
        let chunk = |x: u8, material: u8| {
            let mut bytes = vec![0; 12];
            bytes[9] = x;
            bytes.extend([material | 128, 255].repeat(128));
            bytes
        };
        let grid = |chunks: &[Vec<u8>]| [&[1, 5][..], &chunks.concat()].concat();
        let rock = grid(&[chunk(0, 1), chunk(1, 5)]);
        let air = grid(&[chunk(0, 1), chunk(1, 0)]);
        let pruned = grid(&[chunk(0, 1)]);
        assert!(smooth_grids_match(&air, &pruned) && smooth_grids_match(&pruned, &air));
        assert!(!smooth_grids_match(&rock, &air));
        assert_eq!(
            removed_smooth_grid_chunks(&rock, &air).unwrap(),
            vec![[1, 0, 0]]
        );
        assert!(
            removed_smooth_grid_chunks(&air, &pruned)
                .unwrap()
                .is_empty()
        );
    }
}
