use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::HashMap;

use crate::studio::bridge::BridgeServer;

#[cfg(any(windows, target_os = "macos", test))]
#[path = "native_root_access.rs"]
mod access;

#[cfg(target_os = "macos")]
pub(crate) fn available(bridge: &BridgeServer) -> Result<bool> {
    use crate::studio::{bridge::BridgeTarget, native::serializer};
    let info = bridge.cached_bridge_info_for_target(BridgeTarget::Edit)?;
    let pid = bridge.studio_pid_for_runtime(BridgeTarget::Edit, &info.runtime_id)?;
    let title = serializer::target_name(pid, &info.place_name)?;
    Ok(serializer::optional_native(serializer::probes::run(
        pid,
        &title,
        serializer::probes::NativeOperation::DescriptorBinding,
    ))?
    .is_some())
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn available(_bridge: &BridgeServer) -> Result<bool> {
    Ok(true)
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

pub(crate) fn decode_service_property(class: &str, name: &str, text: &str) -> Result<Value> {
    use rbx_dom_weak::types::{Enum, Variant};
    ensure!(
        capture_properties(class).contains(&name),
        "Unsupported native service field"
    );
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
        let not_creatable = class_is_not_creatable(database, &change.class_name);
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
                change.properties.entry(name.clone()).or_insert(value);
                change.reset_properties.retain(|other| other != &name);
            }
        }
    }
    Ok(())
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn terrain_default_grid(name: &str) -> Result<Value> {
    default_value("Terrain", name)
}

fn default_value(class: &str, name: &str) -> Result<Value> {
    // Scale is a virtual plugin property; reflection does not carry its default.
    if matches!(class, "Model" | "WorldModel") && name == "Scale" {
        return Ok(serde_json::json!(1.0));
    }
    let database = rbx_reflection_database::get()?;
    let saved_name =
        crate::rbx::encode::rbx_serialized_property_name_for_logical(database, class, name)
            .unwrap_or(name);
    let value = database
        .classes
        .get(class)
        .and_then(|class| database.find_default_property(class, saved_name))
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
                "MeshPart" | "SurfaceAppearance" | "Model" | "WorldModel" => {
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
                && is_property(&self.class_name, &self.name),
            "Unsupported native root property or target"
        );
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

    #[cfg(any(windows, target_os = "macos", test))]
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

#[cfg(any(windows, target_os = "macos", test))]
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

#[cfg(any(windows, target_os = "macos", test))]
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
#[cfg(any(windows, target_os = "macos", test))]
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

#[cfg(any(windows, target_os = "macos", test))]
fn try_verify_terrain_grids_after_import(
    bridge: &BridgeServer,
    pre_import_changes: &[crate::editor::types::EditorPropertyChange],
) -> Result<NativeRootVerification> {
    #[cfg(any(windows, target_os = "macos"))]
    use crate::studio::bridge::BridgeTarget;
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
    #[cfg(test)]
    let mocked = access::TEST_ACCESS.with_borrow(Option::is_some);
    #[cfg(not(test))]
    let mocked = false;
    let (pid, title) = if mocked {
        (0, String::new())
    } else {
        #[cfg(any(windows, target_os = "macos"))]
        {
            let info = bridge.cached_bridge_info_for_target(BridgeTarget::Edit)?;
            let pid = bridge.studio_pid_for_runtime(BridgeTarget::Edit, &info.runtime_id)?;
            let title = crate::studio::native::serializer::target_name(pid, &info.place_name)?;
            (pid, title)
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = bridge;
            anyhow::bail!("Native Terrain verification is not supported on this platform");
        }
    };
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
        let mut terrain = access::prepare_terrain(
            pid,
            &title,
            &row.path_segments,
            &ordinals,
            std::time::Duration::from_secs(3),
        )?;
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

#[cfg(not(any(windows, target_os = "macos", test)))]
pub(crate) fn verify_terrain_grids_after_import(
    _bridge: &BridgeServer,
    _pre_import_changes: &[crate::editor::types::EditorPropertyChange],
) -> NativeRootVerification {
    NativeRootVerification::default()
}

#[cfg(any(windows, target_os = "macos", test))]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PreparedRootTarget {
    index: usize,
    class_name: String,
    path_segments: Vec<String>,
    path_ordinals: Vec<usize>,
    #[cfg(any(target_os = "macos", test))]
    #[serde(default)]
    debug_id: Option<String>,
}

#[cfg(any(windows, target_os = "macos", test))]
fn prepared_targets(response: Value, writes: &[RootWrite]) -> Result<Vec<PreparedRootTarget>> {
    let targets: Vec<PreparedRootTarget> = serde_json::from_value(response["nativeRootTargets"].clone())
        .context("Studio did not return the native target batch; update the Renium plugin and reopen the selected place")?;
    ensure!(
        targets.len() == writes.len(),
        "Studio returned an incomplete native target batch; retry the push"
    );
    let mut by_index = HashMap::new();
    for target in targets {
        ensure!(
            by_index.insert(target.index, target).is_none(),
            "Studio returned a duplicate native target; retry the push"
        );
    }
    writes
        .iter()
        .map(|write| {
            let target = by_index
                .remove(&write.index)
                .context("Studio omitted a queued native target; retry the push")?;
            ensure!(
                target.class_name == write.class_name
                    && !target.path_segments.is_empty()
                    && target.path_segments.len() == target.path_ordinals.len()
                    && target.path_segments.iter().all(|name| !name.is_empty())
                    && target.path_ordinals.iter().all(|ordinal| *ordinal > 0),
                "Studio returned a changed or invalid native target; retry the push"
            );
            Ok(target)
        })
        .collect()
}

#[cfg(any(windows, target_os = "macos", test))]
struct PreparedRootWrites {
    runtime_id: String,
    pid: u32,
    title: String,
    targets: Vec<PreparedRootTarget>,
    positions: HashMap<usize, usize>,
    #[cfg(windows)]
    properties: Option<crate::studio::native::serializer::NativePropertyBatch>,
    identities: Option<Vec<String>>,
}

#[cfg(any(windows, target_os = "macos"))]
impl PreparedRootWrites {
    fn new(
        bridge: &BridgeServer,
        transaction_id: &str,
        writes: &[RootWrite],
        inline_targets: Option<Value>,
    ) -> Result<Self> {
        use crate::studio::{bridge::BridgeTarget, native::serializer};
        let info = bridge.cached_bridge_info_for_target(BridgeTarget::Edit)?;
        let pid = bridge.studio_pid_for_runtime(BridgeTarget::Edit, &info.runtime_id)?;
        let title = serializer::target_name(pid, &info.place_name)?;
        let inline = inline_targets
            .filter(|_| {
                supports_target_batch(&info, cfg!(target_os = "macos"))
                    && (!cfg!(target_os = "macos")
                        || identity_batch_scope_supported(writes, cfg!(target_arch = "aarch64"))
                            .unwrap_or(false))
            })
            .and_then(|targets| {
                prepared_targets(serde_json::json!({ "nativeRootTargets": targets }), writes).ok()
            });
        let mut targets = match inline {
            Some(targets) => targets,
            None => describe_root_batch(bridge, &info, transaction_id, writes)?,
        };
        #[cfg(target_os = "macos")]
        let identities = prepare_identity_batch(&mut targets, |services| {
            capture_target_identities(pid, &title, services)
        });
        #[cfg(not(target_os = "macos"))]
        let identities = {
            let _ = &mut targets;
            None
        };
        let positions = targets
            .iter()
            .enumerate()
            .map(|(index, target)| (target.index, index))
            .collect();
        #[cfg(windows)]
        let properties = if targets.is_empty() {
            None
        } else {
            Some(serializer::NativePropertyBatch::new(
                pid,
                &title,
                &targets
                    .iter()
                    .map(|target| serializer::NativePropertyPath {
                        segments: &target.path_segments,
                        ordinals: &target.path_ordinals,
                    })
                    .collect::<Vec<_>>(),
                std::time::Duration::from_secs(30),
                None,
            )?)
        };
        Ok(Self {
            runtime_id: info.runtime_id,
            pid,
            title,
            targets,
            positions,
            #[cfg(windows)]
            properties,
            identities,
        })
    }
}

#[cfg(any(windows, target_os = "macos", test))]
fn check_prepared_identity(expected: &str, actual: &str) -> Result<()> {
    ensure!(
        !expected.is_empty() && expected == actual,
        "Native target identity changed after batch preparation; retry the push after Studio settles"
    );
    Ok(())
}

#[cfg(target_os = "macos")]
fn capture_target_identities(
    pid: u32,
    title: &str,
    services: &[String],
) -> Result<Option<HashMap<String, rbx_dom_weak::types::UniqueId>>> {
    #[cfg(target_arch = "aarch64")]
    {
        crate::studio::native::serializer::capture_identities(
            pid,
            title,
            services,
            std::time::Duration::from_secs(30),
        )
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let _ = (pid, title, services);
        Ok(None)
    }
}

#[cfg(any(target_os = "macos", test))]
fn prepare_identity_batch(
    targets: &mut Vec<PreparedRootTarget>,
    capture: impl FnOnce(&[String]) -> Result<Option<HashMap<String, rbx_dom_weak::types::UniqueId>>>,
) -> Option<Vec<String>> {
    if targets.is_empty() {
        return None;
    }
    let services = targets
        .iter()
        .map(|target| target.path_segments[0].clone())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let result = capture(&services).and_then(|identities| {
        bind_target_identities(
            targets,
            &identities.context("Native identity capture is unavailable")?,
        )
    });
    match result {
        Ok(identities) => Some(identities),
        Err(error) => {
            log_batch_fallback(&error);
            targets.clear();
            None
        }
    }
}

#[cfg(any(windows, target_os = "macos", test))]
fn log_batch_fallback(error: &anyhow::Error) {
    crate::app::output::log_global(
        3,
        format_args!(
            "[renium] native target batch unavailable: {error:#}; using per-write target lookup"
        ),
    );
}

#[cfg(any(windows, target_os = "macos", test))]
fn identity_batch_scope_supported(writes: &[RootWrite], capture_available: bool) -> Result<bool> {
    let database = rbx_reflection_database::get()?;
    Ok(capture_available
        && writes.iter().all(|write| {
            write
                .path_segments
                .first()
                .and_then(|name| database.classes.get(name.as_str()))
                .is_some_and(|class| class.tags.contains(&rbx_reflection::ClassTag::Service))
        }))
}

#[cfg(any(target_os = "macos", test))]
fn bind_target_identities(
    targets: &[PreparedRootTarget],
    identities: &HashMap<String, rbx_dom_weak::types::UniqueId>,
) -> Result<Vec<String>> {
    targets.iter().map(|target| {
        let id = target.debug_id.as_deref().filter(|id| !id.is_empty())
            .and_then(|id| identities.get(id))
            .context("A queued native target has no matching engine identity; retry the push after Studio settles")?;
        ensure!(!id.is_nil(), "A queued native target has an empty engine identity; retry after Studio settles");
        // The native getter returns four LE words in display order, the same
        // wire convention decoded by macos_identity_rows. No object offset is used.
        Ok([(id.random() as u64 >> 32) as u32, id.random() as u32, id.time(), id.index()]
            .into_iter().flat_map(u32::to_le_bytes).map(|byte| format!("{byte:02x}")).collect())
    }).collect()
}

#[cfg(any(windows, target_os = "macos", test))]
fn supports_target_batch(
    info: &crate::studio::bridge::BridgeInfoPayload,
    needs_identity: bool,
) -> bool {
    info.native_root_target_batch && (!needs_identity || info.native_root_target_ids)
}

#[cfg(any(windows, target_os = "macos", test))]
fn describe_root_batch(
    bridge: &BridgeServer,
    info: &crate::studio::bridge::BridgeInfoPayload,
    transaction_id: &str,
    writes: &[RootWrite],
) -> Result<Vec<PreparedRootTarget>> {
    if writes.is_empty() || !supports_target_batch(info, cfg!(target_os = "macos")) {
        return Ok(Vec::new());
    }
    // The native identity capture is service-scoped. Keep this policy compiled
    // on every platform; only the capture call itself is platform-specific.
    if cfg!(target_os = "macos")
        && !identity_batch_scope_supported(writes, cfg!(target_arch = "aarch64"))?
    {
        return Ok(Vec::new());
    }
    let response = bridge.call_for_runtime_with_timeout(
        "getEditorTransactionState",
        serde_json::json!({"transactionId":transaction_id, "describeNativeRootWrites":writes.iter().map(|write| write.index).collect::<Vec<_>>(), "nativeRootTargetIds":cfg!(target_os = "macos")}),
        crate::studio::bridge::BridgeTarget::Edit,
        &info.runtime_id,
        Some(std::time::Duration::from_secs(30)),
    ).and_then(|response| prepared_targets(response, writes));
    match response {
        Ok(targets) => Ok(targets),
        Err(error) => {
            log_batch_fallback(&error);
            Ok(Vec::new())
        }
    }
}

#[cfg(any(windows, target_os = "macos", test))]
fn describe_root_write(
    bridge: &BridgeServer,
    runtime_id: &str,
    transaction_id: &str,
    write: &RootWrite,
) -> Result<PreparedRootTarget> {
    let response = bridge.call_for_runtime_with_timeout(
        "getEditorTransactionState",
        serde_json::json!({"transactionId":transaction_id, "nativeRootWrite":write.index, "describeNativeRootWrite":true}),
        crate::studio::bridge::BridgeTarget::Edit,
        runtime_id,
        Some(std::time::Duration::from_secs(2)),
    )?;
    // The released per-write protocol has no class field. The native property
    // preparation below checks the class against the queued write as before.
    let mut targets = prepared_targets(
        serde_json::json!({"nativeRootTargets":[{
            "index":response["nativeRootWrite"], "className":write.class_name,
            "pathSegments":response["pathSegments"], "pathOrdinals":response["pathOrdinals"]
        }]}),
        std::slice::from_ref(write),
    )?;
    Ok(targets.remove(0))
}

pub(crate) fn apply(
    bridge: &BridgeServer,
    summary: &mut Map<String, Value>,
    transaction_id: Option<&str>,
) -> Result<NativeRootVerification> {
    let mut verified = NativeRootVerification::default();
    let inline_targets = summary.remove("nativeRootTargets");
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
    let mocked = RECORDED_WRITES.with_borrow(Option::is_some);
    #[cfg(not(test))]
    let mocked = false;
    #[cfg(any(windows, target_os = "macos"))]
    let mut prepared = if writes.is_empty() || mocked {
        None
    } else {
        Some(PreparedRootWrites::new(
            bridge,
            transaction_id,
            &writes,
            inline_targets,
        )?)
    };
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = (mocked, inline_targets);
    for (write, text) in writes.into_iter().zip(texts) {
        #[cfg(test)]
        if record_test_write(&write) {
            verified.record(write);
            continue;
        }
        #[cfg(any(windows, target_os = "macos"))]
        if let Some(before) = apply_write(
            bridge,
            transaction_id,
            &write,
            &text,
            prepared
                .as_mut()
                .context("Native target batch is unavailable; retry the push")?,
        )? {
            verified.before_terrain_grids = Some(before);
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = (bridge, transaction_id, text);
            unavailable_root_write()?;
        }
        // Keep exact native readback local to this transaction and requested
        // values. Terrain also rechecks both grids at the native commit boundary.
        verified.record(write);
    }
    Ok(verified)
}

#[cfg(not(any(windows, target_os = "macos")))]
fn unavailable_root_write() -> Result<()> {
    anyhow::bail!("Native root property sync requires Windows or macOS")
}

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

#[cfg(any(windows, target_os = "macos", test))]
fn removed_smooth_grid_chunks(before: &[u8], target: &[u8]) -> Result<Vec<[i32; 3]>> {
    let old = smooth_grid_chunks(before)?;
    let desired = smooth_grid_chunks(target)?;
    Ok(old
        .keys()
        .filter(|coord| !desired.contains_key(*coord))
        .copied()
        .collect())
}

#[cfg(any(windows, target_os = "macos", test))]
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

#[cfg(any(windows, target_os = "macos", test))]
fn apply_write(
    bridge: &BridgeServer,
    transaction_id: &str,
    write: &RootWrite,
    text: &str,
    prepared: &mut PreparedRootWrites,
) -> Result<Option<Value>> {
    use crate::studio::bridge::BridgeTarget;
    let started = std::time::Instant::now();
    let pid = prepared.pid;
    let title = &prepared.title;
    let runtime_id = &prepared.runtime_id;
    let position = prepared.positions.get(&write.index).copied();
    let described;
    let target = if let Some(position) = position {
        &prepared.targets[position]
    } else {
        described = describe_root_write(bridge, runtime_id, transaction_id, write)?;
        &described
    };
    let path_segments = target.path_segments.clone();
    let path_ordinals = target.path_ordinals.clone();
    let property_name = match (write.class_name.as_str(), write.name.as_str()) {
        ("MeshPart", "MeshContent") => "MeshId",
        ("MeshPart", "MeshSize") => "InitialSize",
        ("Model" | "WorldModel", "Scale") => "ScaleFactor",
        _ => &write.name,
    };
    let is_terrain = write.class_name == "Terrain" && write.name == "SmoothGrid";
    let grid = |name: &str| -> Result<Option<Vec<u8>>> {
        write
            .value
            .get(name)
            .map(|value| {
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
            })
            .transpose()
    };
    let smooth = if is_terrain {
        grid("SmoothGrid")?
    } else {
        None
    };
    let physics = if is_terrain {
        grid("PhysicsGrid")?
    } else {
        None
    };
    ensure!(
        !is_terrain || smooth.is_some() || physics.is_some(),
        "Terrain transfer has no grids"
    );
    let mut terrain = if is_terrain {
        #[cfg(windows)]
        let terrain = if let Some(properties) = &mut prepared.properties {
            properties
                .prepare_terrain(
                    position.context("Native target is missing from its batch; retry the push")?,
                    title,
                    std::time::Duration::from_secs(3),
                )
                .map(Box::new)
                .map(access::Terrain::Engine)?
        } else {
            access::prepare_terrain(
                pid,
                title,
                &path_segments,
                &path_ordinals,
                std::time::Duration::from_secs(3),
            )?
        };
        #[cfg(not(windows))]
        let terrain = access::prepare_terrain(
            pid,
            title,
            &path_segments,
            &path_ordinals,
            std::time::Duration::from_secs(3),
        )?;
        Some(terrain)
    } else {
        None
    };
    let mut property = if is_terrain {
        None
    } else {
        #[cfg(windows)]
        let property = if let Some(properties) = &mut prepared.properties {
            properties
                .prepare(
                    position.context("Native target is missing from its batch; retry the push")?,
                    property_name,
                    std::time::Duration::from_secs(2),
                )
                .map(Box::new)
                .map(access::Property::Engine)
        } else {
            access::prepare_property(
                pid,
                title,
                &path_segments,
                &path_ordinals,
                property_name,
                std::time::Duration::from_secs(2),
            )
        };
        #[cfg(not(windows))]
        let property = access::prepare_property(
            pid,
            title,
            &path_segments,
            &path_ordinals,
            property_name,
            std::time::Duration::from_secs(2),
        );
        Some(property.with_context(|| {
            format!(
                "Preparing native sync of {}.{}",
                path_segments.join("."),
                write.name
            )
        })?)
    };
    let discovered = std::time::Instant::now();
    if let Some(identities) = &prepared.identities {
        let position =
            position.context("Native target is missing from its identity batch; retry the push")?;
        let actual = if let Some(property) = &property {
            property.instance_id()
        } else {
            terrain
                .as_ref()
                .context("Native Terrain target is missing")?
                .instance_id()
        };
        check_prepared_identity(
            identities
                .get(position)
                .context("Native target has no batch identity; retry the push")?,
            actual,
        )?;
    }
    if let Some(property) = &property {
        ensure!(
            property.class_name() == write.class_name,
            "Native root target changed class"
        );
        property.ensure_writable()?;
    }
    let state = |finish: bool, changed: bool, terrain_baseline: Option<String>| {
        let mut params = serde_json::json!({"transactionId":transaction_id, "nativeRootWrite":write.index, "finishNativeRootWrite":finish, "nativeRootChanged":changed, "nativeTerrainBaseline":terrain_baseline});
        if !finish && is_terrain {
            params["captureTerrainPayload"] = Value::Bool(true);
        }
        bridge.call_for_runtime_with_timeout(
            "getEditorTransactionState",
            params,
            BridgeTarget::Edit,
            runtime_id,
            Some(std::time::Duration::from_secs(2)),
        )
    };
    let begin = state(false, false, None)?;
    let decoded_before = begin
        .get("terrainPayload")
        .and_then(Value::as_str)
        .map(decode_before_terrain_grids)
        .transpose()?;
    let (before_terrain, before_smooth_raw) = match decoded_before {
        Some((json_val, raw)) => (Some(json_val), raw),
        None => (None, None),
    };
    let fenced = std::time::Instant::now();
    ensure!(
        begin["nativeRootWrite"] == write.index,
        "Studio did not prepare the native root write"
    );
    let mut changed = false;
    let result: Result<()> = (|| {
        let token = begin["historyRecording"]
            .as_str()
            .context("Studio omitted the native write recording")?;
        // A native import can start a new recording after its insertion phase.
        #[cfg(windows)]
        if let Some(properties) = &mut prepared.properties {
            properties.register_history_token(pid, title, token, is_terrain)?;
        } else {
            access::register_history(pid, title, token, is_terrain)?;
        }
        #[cfg(not(windows))]
        access::register_history(pid, title, token, is_terrain)?;
        if let Some(terrain) = &mut terrain {
            terrain.expect(
                begin["terrainBaseline"]
                    .as_str()
                    .context("Studio omitted the Terrain baseline")?,
            )?;
            let removed = match (before_smooth_raw.as_deref(), smooth.as_deref()) {
                (Some(before_bytes), Some(target_bytes)) => {
                    removed_smooth_grid_chunks(before_bytes, target_bytes)
                        .ok()
                        .filter(|chunks| !chunks.is_empty() && chunks.len() <= 64)
                }
                _ => None,
            };
            if let Some(chunks) = removed {
                terrain.lock_baseline(token)?;
                let _ = bridge.call_for_runtime_with_timeout(
                    "getEditorTransactionState",
                    serde_json::json!({
                        "transactionId": transaction_id,
                        "nativeRootWrite": write.index,
                        "clearTerrainChunks": chunks,
                    }),
                    BridgeTarget::Edit,
                    runtime_id,
                    Some(std::time::Duration::from_secs(2)),
                );
                changed =
                    terrain.write_after_clear(token, smooth.as_deref(), physics.as_deref())?;
                return Ok(());
            }
            changed = terrain.write(token, smooth.as_deref(), physics.as_deref())?;
            return Ok(());
        }
        let property = property.as_mut().unwrap();
        // The plugin cancels the recording when the fence outlives
        // NATIVE_WRITE_FENCE; every engine call and retry stays inside it.
        let fence_deadline = fenced + NATIVE_WRITE_FENCE;
        let remaining = fence_deadline.saturating_duration_since(std::time::Instant::now());
        ensure!(
            remaining >= std::time::Duration::from_millis(500),
            "Studio was too busy to start the native write of {}.{} inside its fence",
            path_segments.join("."),
            write.name
        );
        property.restart_deadline(remaining);
        let target_id = property.instance_id().to_string();
        let mut skipped = 0;
        loop {
            let error =
                match write_native_property(property, write, property_name, text, &mut changed) {
                    Ok(()) => return Ok(()),
                    Err(error) => error,
                };
            // A busy Studio main thread can leave the queued engine task unrun
            // past its deadline. The helper refuses a late task before it touches
            // the target, and a task that squeezed in just before the deadline
            // wrote the same value the retry reads back, so one retry with a
            // fresh target lookup is safe while the fence still has time.
            let remaining = fence_deadline.saturating_duration_since(std::time::Instant::now());
            if skipped >= SKIPPED_NATIVE_TASK_RETRIES
                || remaining < std::time::Duration::from_millis(1200)
                || !studio_skipped_native_task(&error)
            {
                return Err(error);
            }
            skipped += 1;
            *property = access::prepare_property(
                pid,
                title,
                &path_segments,
                &path_ordinals,
                property_name,
                remaining,
            )
            .with_context(|| {
                format!(
                    "Retrying native sync of {}.{}",
                    path_segments.join("."),
                    write.name
                )
            })?;
            ensure!(
                property.class_name() == write.class_name && property.instance_id() == target_id,
                "Native root target was replaced before the retry"
            );
            property.ensure_writable()?;
        }
    })();
    let mutated = std::time::Instant::now();
    // Release the plugin's operation fence even after a failed read/write. If
    // the daemon dies, the bounded plugin fence expires and cancels the recording.
    let finish = state(
        true,
        changed,
        if result.is_ok() {
            terrain.as_ref().map(|terrain| terrain.fingerprint())
        } else {
            None
        },
    );
    crate::app::output::log_global(
        5,
        format_args!(
            "[renium] native root phases: index={} property={} prepare_ms={:.3} fence_ms={:.3} mutate_ms={:.3} finish_ms={:.3}",
            write.index,
            property_name,
            discovered.duration_since(started).as_secs_f64() * 1000.0,
            fenced.duration_since(discovered).as_secs_f64() * 1000.0,
            mutated.duration_since(fenced).as_secs_f64() * 1000.0,
            mutated.elapsed().as_secs_f64() * 1000.0,
        ),
    );
    result?;
    let finish = finish?;
    ensure!(
        finish["nativeRootWrite"] == write.index,
        "Studio dropped the native write of {}.{} before it finished",
        path_segments.join("."),
        write.name
    );
    // A natively written MeshId skips the engine's mesh load; Studio loads the
    // asset and applies it so the part stops rendering at its native scale.
    if finish["needsMeshCook"] == true {
        let cooked = bridge.call_for_runtime_with_timeout(
            "getEditorTransactionState",
            serde_json::json!({"transactionId": transaction_id, "nativeRootWrite": write.index, "cookNativeRootWrite": true}),
            BridgeTarget::Edit,
            runtime_id,
            Some(std::time::Duration::from_secs(90)),
        )?;
        ensure!(
            cooked["cooked"] == true,
            "Studio could not load the mesh {text} for {}.{}, which would leave it rendered at the asset's native size: {}",
            path_segments.join("."),
            write.name,
            cooked["cookError"].as_str().unwrap_or("unknown error")
        );
    }
    Ok(before_terrain)
}

#[cfg(any(windows, target_os = "macos", test))]
const SKIPPED_NATIVE_TASK_RETRIES: usize = 1;

// The plugin's rollback fence around one native write (BridgeEditorSync
// task.delay(5, ...)), less the time its expiry callback needs.
#[cfg(any(windows, target_os = "macos", test))]
const NATIVE_WRITE_FENCE: std::time::Duration = std::time::Duration::from_millis(4500);

#[cfg(any(windows, target_os = "macos", test))]
fn write_native_property(
    property: &mut access::Property,
    write: &RootWrite,
    property_name: &str,
    text: &str,
    changed: &mut bool,
) -> Result<()> {
    use crate::automation::property_access::property_text_matches;
    let current = property.read()?;
    if property_text_matches(&write.class_name, property_name, text, &current) {
        return Ok(());
    }
    *changed = true;
    let actual = property.write(text)?;
    ensure!(
        property_text_matches(&write.class_name, property_name, text, &actual),
        "Studio did not retain {}.{} before commit",
        write.path_segments.join("."),
        write.name,
    );
    Ok(())
}

/// The helper reports 0xE40F when Studio never ran the queued task before its
/// deadline, as the status of a discarded task or as the wait's own exit code.
#[cfg(any(windows, target_os = "macos", test))]
pub(crate) fn studio_skipped_native_task(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(|cause| cause.to_string().contains("0xE40F"))
}

#[cfg(test)]
thread_local! {
    pub(crate) static RECORDED_WRITES: std::cell::RefCell<Option<Vec<serde_json::Value>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn record_test_write(write: &RootWrite) -> bool {
    RECORDED_WRITES.with_borrow_mut(|writes| {
        if let Some(writes) = writes {
            writes.push(serde_json::json!([
                write.path_segments,
                write.name,
                write.value
            ]));
            return true;
        }
        false
    })
}

#[cfg(test)]
#[path = "native_root_write_tests.rs"]
mod write_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_identity_batch_binds_plugin_instances_and_negotiates_old_plugins() -> Result<()> {
        use crate::studio::bridge::BridgeInfoPayload;
        use rbx_dom_weak::types::UniqueId;
        let mut info = BridgeInfoPayload {
            native_root_target_batch: true,
            ..Default::default()
        };
        assert!(supports_target_batch(&info, false));
        assert!(!supports_target_batch(&info, true));
        info.native_root_target_ids = true;
        assert!(supports_target_batch(&info, true));
        let target = |id: Value| -> PreparedRootTarget {
            serde_json::from_value(json!({"index":1,"className":"Part","pathSegments":["Workspace","same"],"pathOrdinals":[1,2],"debugId":id})).unwrap()
        };
        let identities = HashMap::from([(
            "queued-instance".into(),
            UniqueId::new(20, 10, 0x1234567887654321),
        )]);
        let tokens = bind_target_identities(&[target(json!("queued-instance"))], &identities)?;
        assert_eq!(tokens, ["78563412214365870a00000014000000"]);
        for id in [Value::Null, json!(""), json!("shifted-sibling")] {
            assert!(bind_target_identities(&[target(id)], &identities).is_err());
        }
        assert!(
            bind_target_identities(
                &[target(json!("nil"))],
                &HashMap::from([("nil".into(), UniqueId::new(0, 0, 0))])
            )
            .is_err()
        );
        Ok(())
    }
    use serde_json::json;

    #[test]
    fn released_plugin_keeps_per_write_target_lookup_and_empty_pushes_do_not_negotiate()
    -> Result<()> {
        use crate::studio::bridge::{BridgeInfoPayload, routing_tests};
        use tungstenite::{Message, WebSocket, protocol::Role};
        let bridge = routing_tests::fixture();
        let info = routing_tests::edit_info("released-plugin", 20);
        let stream = routing_tests::connect(&bridge, 0, info);
        let plugin = std::thread::spawn(move || {
            let mut socket = WebSocket::from_raw_socket(stream, Role::Client, None);
            for index in 1..=2 {
                let Message::Text(text) = socket.read().unwrap() else {
                    panic!("missing describe")
                };
                let request: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(request["method"], "getEditorTransactionState");
                assert_eq!(request["params"]["describeNativeRootWrite"], true);
                assert_eq!(request["params"]["nativeRootWrite"], index);
                assert!(request["params"].get("describeNativeRootWrites").is_none());
                socket.send(Message::Text(json!({"id":request["id"],"ok":true,"result":{
                    "nativeRootWrite":index,"pathSegments":["Workspace","moved"],"pathOrdinals":[1,index+1]
                }}).to_string().into())).unwrap();
            }
        });
        let info = BridgeInfoPayload {
            runtime_id: "released-plugin".into(),
            ..Default::default()
        };
        let writes: Vec<RootWrite> = (1..=2)
            .map(|index| {
                serde_json::from_value(json!({
            "index":index,"className":"SurfaceAppearance","pathSegments":["Workspace","planned"],
            "pathOrdinals":[1,index],"name":"TexturePack","value":"saved"
        })).unwrap()
            })
            .collect();
        assert!(describe_root_batch(&bridge, &info, "transaction", &writes)?.is_empty());
        for write in &writes {
            let target = describe_root_write(&bridge, &info.runtime_id, "transaction", write)?;
            assert_eq!(target.path_segments, ["Workspace", "moved"]);
            assert_eq!(target.path_ordinals, [1, write.index + 1]);
        }
        plugin.join().unwrap();
        // No bridge connection is necessary when the reader handled every field.
        let empty = routing_tests::fixture();
        let info = BridgeInfoPayload {
            native_root_target_batch: true,
            ..Default::default()
        };
        assert!(describe_root_batch(&empty, &info, "transaction", &[])?.is_empty());
        let mut summary = Map::from_iter([("nativeRootWrites".into(), json!([]))]);
        apply(&empty, &mut summary, Some("transaction"))?;
        Ok(())
    }

    #[test]
    fn batch_targets_bind_every_queued_index_and_class() {
        let write: RootWrite = serde_json::from_value(json!({"index":7,"className":"SurfaceAppearance","pathSegments":["Workspace","material"],"pathOrdinals":[1,1],"name":"TexturePack","value":"saved"})).unwrap();
        let row = json!({"index":7,"className":"SurfaceAppearance","pathSegments":["Workspace","renamed"],"pathOrdinals":[1,2]});
        let writes = [write];
        let valid = prepared_targets(json!({"nativeRootTargets":[row.clone()]}), &writes).unwrap();
        assert_eq!(valid[0].path_segments[1], "renamed");
        assert_eq!(valid[0].path_ordinals, [1, 2]);
        for bad in [
            Value::Null,
            json!([]),
            json!([row.clone(), row.clone()]),
            json!([{"index":8,"className":"SurfaceAppearance","pathSegments":["Workspace","x"],"pathOrdinals":[1,1]}]),
            json!([{"index":7,"className":"Part","pathSegments":["Workspace","x"],"pathOrdinals":[1,1]}]),
            json!([{"index":7,"className":"SurfaceAppearance","pathSegments":["Workspace","x"],"pathOrdinals":[1,0]}]),
        ] {
            assert!(prepared_targets(json!({"nativeRootTargets":bad}), &writes).is_err());
        }
    }

    #[test]
    fn early_and_late_native_proofs_keep_exact_targets_and_values() {
        let mut early = NativeRootVerification::default();
        let mut late = NativeRootVerification::default();
        for (proof, name, value) in [
            (&mut early, "LightingStyle", json!("Realistic")),
            (&mut late, "PrioritizeLightingQuality", json!(true)),
        ] {
            proof.record(RootWrite {
                index: 1,
                class_name: "Lighting".into(),
                path_segments: vec!["Lighting".into()],
                path_ordinals: vec![1],
                name: name.into(),
                value,
            });
        }
        late.extend(early);
        assert_eq!(late.completed_dispatches, 2);
        let mut row = crate::editor::types::EditorPropertyChange {
            class_name: "Lighting".into(),
            path_segments: vec!["Lighting".into()],
            path_ordinals: vec![1],
            properties: serde_json::from_value(json!({
                "LightingStyle": "Realistic", "PrioritizeLightingQuality": true
            }))
            .unwrap(),
            ..Default::default()
        };
        assert_eq!(late.verified_fields(&row), 2);
        row.properties.insert("LightingStyle".into(), json!("Soft"));
        assert_eq!(late.verified_fields(&row), 1);
        row.path_ordinals = vec![2];
        assert_eq!(late.verified_fields(&row), 0);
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
        for (class, name) in [
            ("Workspace", "SignalBehavior"),
            ("Lighting", "Technology"),
            ("Lighting", "Outlines"),
        ] {
            assert!(!is_property(class, name));
            assert!(decode_service_property(class, name, "Default").is_err());
        }
    }

    #[test]
    fn saved_lighting_technology_is_captured_without_enabling_an_unverified_undo_setter() {
        assert_eq!(capture_properties("Lighting"), ["Technology"]);
        for name in ["Voxel", "Future"] {
            let value = decode_service_property("Lighting", "Technology", name).unwrap();
            assert_eq!(value["_type"], "EnumItem");
            assert_eq!(value["name"], name);
            assert_eq!(
                crate::studio::automation::property_access::saved_field_text(
                    &value,
                    "Lighting",
                    "Technology",
                )
                .unwrap(),
                name,
            );
        }
        assert!(!is_property("Lighting", "Technology"));
        assert!(decode_service_property("Lighting", "Technology", "Invalid").is_err());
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
                    reset_properties: vec!["WaterWaveSize".into(), "Tags".into()],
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
            ],
            ..Default::default()
        };
        normalize_resets(&mut changes).unwrap();
        assert!(
            changes.property_changes[0]
                .properties
                .contains_key("WaterWaveSize")
        );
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
            class: "Terrain".into(),
            identity: "terrain-1".into(),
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
            class: "Terrain".into(),
            identity: "terrain-1".into(),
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
            class: "Terrain".into(),
            identity: "terrain-1".into(),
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
}
