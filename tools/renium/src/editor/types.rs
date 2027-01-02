use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::cli::PushEditorChangesArgs;
use crate::rbx::encode::rbx_logical_property_name;
use crate::roblox::schema::{
    EnumValueNameMap, MATERIAL_SERVICE_CLASS, PropertySchemaMap, TEXTURE_PACK_PROPERTY,
    USE_2022_MATERIALS_PROPERTY, has_protected_texture_pack,
};
use crate::settings::bytecode::{SettingsBytecode, SettingsBytecodeInstance};
use crate::settings::equivalence::SavedFieldDifference;

fn is_false(value: &bool) -> bool {
    !*value
}

/// Exact values a committed import could not apply in its deferred transaction.
/// Verification may tolerate these fields only on this target and at this value.
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PendingImportFields {
    pub(crate) service: String,
    pub(crate) settings_id: Option<String>,
    pub(crate) class_name: String,
    pub(crate) path_segments: Vec<String>,
    pub(crate) path_ordinals: Vec<usize>,
    pub(crate) properties: Map<String, Value>,
}

impl PendingImportFields {
    /// The field of a write that is given as a row of a push's summary.
    pub(crate) fn of_write(row: &Value) -> Option<Self> {
        let path_segments = Vec::<String>::deserialize(&row["pathSegments"]).ok()?;
        let name = row["name"].as_str()?.to_string();
        Some(Self {
            service: path_segments.first()?.clone(),
            settings_id: row["settingsId"].as_str().map(str::to_string),
            class_name: row["className"].as_str()?.to_string(),
            path_ordinals: Vec::deserialize(&row["pathOrdinals"]).unwrap_or_default(),
            path_segments,
            properties: Map::from_iter([(name, row["value"].clone())]),
        })
    }
}

impl From<&EditorPropertyChange> for PendingImportFields {
    fn from(row: &EditorPropertyChange) -> Self {
        Self {
            service: row.service.clone(),
            settings_id: row.settings_id.clone(),
            class_name: row.class_name.clone(),
            path_segments: row.path_segments.clone(),
            path_ordinals: row.path_ordinals.clone(),
            properties: row.properties.clone(),
        }
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EditorSourceChange {
    pub(crate) service: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) settings_id: Option<String>,
    pub(crate) path_segments: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) path_ordinals: Vec<usize>,
    pub(crate) class_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) source: Option<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub(crate) deleted: bool,
}

pub(crate) const TERRAIN_GRIDS: [&str; 2] = ["SmoothGrid", "PhysicsGrid"];

#[derive(Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EditorPropertyChange {
    pub(crate) service: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) settings_id: Option<String>,
    pub(crate) path_segments: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) path_ordinals: Vec<usize>,
    pub(crate) class_name: String,
    #[serde(
        skip_serializing_if = "Map::is_empty",
        serialize_with = "serialize_bridge_properties"
    )]
    pub(crate) properties: Map<String, Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) reset_properties: Vec<String>,
    #[serde(skip_serializing_if = "Map::is_empty")]
    pub(crate) attributes: Map<String, Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) deleted_attributes: Vec<String>,
    /// `attributes` is the whole map; Studio drops attributes absent from it.
    #[serde(skip_serializing_if = "is_false")]
    pub(crate) attributes_complete: bool,
    /// Values of a new instance that Studio is only asked whether it kept
    /// them: what it did not is read back.
    #[serde(skip_serializing_if = "is_false")]
    pub(crate) extremes: bool,
}

// Font.new cannot carry the serializer's cached face, and even a missing cache
// must replace a previous cached value. Keep native values transport-only: the
// change plan and saved settings remain ordinary, readable property JSON.
// A plugin cannot write the grids of Terrain, whose bytes outgrow a request
// in a large world: it names them, and `give_grids_back` puts them into what
// it answers.
fn serialize_bridge_properties<S: serde::Serializer>(
    properties: &Map<String, Value>,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    use rbx_dom_weak::{InstanceBuilder, WeakDom};
    use serde::ser::{Error, SerializeMap};
    let mut map = serializer.serialize_map(Some(properties.len()))?;
    for (name, value) in properties {
        if value.get("_type").and_then(Value::as_str) == Some("Font")
            || name == "FontFace" && value.get("family").is_some()
        {
            let Some(font) = crate::rbx::encode::json_to_rbx_font(value) else {
                // Leave invalid input for the ordinary property validator,
                // rather than converting an invalid enum to a default Font.
                map.serialize_entry(name, value)?;
                continue;
            };
            let mut native = crate::rbx::decode::rbx_font_to_settings_json(&font);
            let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
            let carrier = dom.insert(
                dom.root_ref(),
                InstanceBuilder::new("TextLabel").with_property("FontFace", font),
            );
            let mut bytes = Vec::new();
            rbx_binary::to_writer(&mut bytes, &dom, &[carrier]).map_err(S::Error::custom)?;
            native["_nativeFont"] = Value::String(base64::encode(bytes));
            map.serialize_entry(name, &native)?;
        } else if TERRAIN_GRIDS.contains(&name.as_str()) {
            map.serialize_entry(name, &json!({"_type": "BinaryString", "base64": ""}))?;
        } else {
            map.serialize_entry(name, value)?;
        }
    }
    map.end()
}

#[derive(Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EditorInstanceDescriptor {
    pub(crate) settings_id: String,
    /// Studio finds the parent by it, wherever the parent stands there among
    /// its siblings.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) parent_settings_id: Option<String>,
    pub(crate) path_segments: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) path_ordinals: Vec<usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) previous_path_segments: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) previous_path_ordinals: Vec<usize>,
    pub(crate) class_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) previous_class_name: Option<String>,
    /// The identity Studio's own capture gave the instance this entry
    /// replaces or removes: a matched identity, or `debug:` plus the debug id
    /// of an instance no push has identified. Studio resolves it before the
    /// previous path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) previous_settings_id: Option<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub(crate) ambiguous_siblings: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub(crate) anchor_only: bool,
    /// The reconciler found no Studio counterpart for this identity. Studio
    /// creates the instance instead of adopting a same-named sibling that no
    /// other entry claimed.
    #[serde(skip_serializing_if = "is_false")]
    pub(crate) recreate: bool,
    #[serde(skip_serializing_if = "Map::is_empty")]
    pub(crate) match_properties: Map<String, Value>,
    #[serde(skip_serializing_if = "Map::is_empty")]
    pub(crate) match_attributes: Map<String, Value>,
    /// The row Studio loads the instance from when it makes it: the request
    /// has a model of these.
    #[serde(skip)]
    pub(crate) loaded: Option<Box<SettingsBytecodeInstance>>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EditorPreserveDescriptor {
    pub(crate) path_segments: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) path_ordinals: Vec<usize>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EditorInstanceChange {
    pub(crate) mode: String,
    pub(crate) service: String,
    pub(crate) allow_deletes: bool,
    pub(crate) instances: Vec<EditorInstanceDescriptor>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) preserve_instances: Vec<EditorPreserveDescriptor>,
}
#[derive(Clone)]
pub(crate) struct EditorSourceTarget {
    pub(crate) service: String,
    pub(crate) settings_id: Option<String>,
    pub(crate) path_segments: Vec<String>,
    pub(crate) path_ordinals: Vec<usize>,
    pub(crate) class_name: String,
}
#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EditorInstancePath {
    pub(crate) path_segments: Vec<String>,
    pub(crate) path_ordinals: Vec<usize>,
    /// The id of a stored instance to find in Studio: siblings of one name
    /// can stand in another order there.
    #[serde(default)]
    pub(crate) settings_id: Option<String>,
}

impl EditorInstancePath {
    /// Starts it with the names `above` its first one.
    pub(crate) fn put_below(&mut self, above: &[String]) {
        (self.path_segments).splice(0..0, above.iter().cloned());
        (self.path_ordinals).splice(0..0, above.iter().map(|_| 1));
    }

    pub(crate) fn is_descendant_of(&self, service: &str) -> bool {
        self.path_segments.len() > 1
            && self
                .path_segments
                .first()
                .is_some_and(|segment| segment == service)
    }
}

#[derive(Default, Clone)]
pub(crate) struct EditorPropertyFilter {
    /// Ids given without a service; they select that instance in every store.
    pub(crate) settings_ids: HashSet<String>,
    /// Ids given as `Service/ID`; stores number instances from their own
    /// size, so the same id names unrelated instances in other services.
    pub(crate) service_settings_ids: std::collections::HashMap<String, HashSet<String>>,
    pub(crate) property_names: HashSet<String>,
}

impl EditorPropertyFilter {
    pub(crate) fn from_args(args: &PushEditorChangesArgs) -> Result<Self> {
        let targets = expand_editor_target_settings_ids(args)?;
        Ok(Self {
            settings_ids: targets.any,
            service_settings_ids: targets.by_service,
            property_names: args
                .target_properties
                .iter()
                .map(|value| value.trim().to_ascii_lowercase())
                .filter(|value| !value.is_empty())
                .collect(),
        })
    }

    pub(crate) fn is_active(&self) -> bool {
        self.has_target_ids() || !self.property_names.is_empty()
    }

    pub(crate) fn has_target_ids(&self) -> bool {
        !self.settings_ids.is_empty() || !self.service_settings_ids.is_empty()
    }

    pub(crate) fn includes_instance_in(&self, service: &str, settings_id: &str) -> bool {
        !self.has_target_ids()
            || self.settings_ids.contains(settings_id)
            || self
                .service_settings_ids
                .get(service)
                .is_some_and(|ids| ids.contains(settings_id))
    }

    /// Every id that selects instances of this service.
    pub(crate) fn ids_for_service(&self, service: &str) -> HashSet<String> {
        let mut ids = self.settings_ids.clone();
        if let Some(scoped) = self.service_settings_ids.get(service) {
            ids.extend(scoped.iter().cloned());
        }
        ids
    }

    pub(crate) fn add_service_ids(&mut self, service: &str, ids: impl IntoIterator<Item = String>) {
        self.service_settings_ids
            .entry(service.to_string())
            .or_default()
            .extend(ids);
    }

    pub(crate) fn includes_property(&self, property_name: &str) -> bool {
        self.property_names.is_empty()
            || self
                .property_names
                .contains(&property_name.to_ascii_lowercase())
    }
}

#[derive(Default)]
pub(crate) struct EditorTargetIds {
    pub(crate) any: HashSet<String>,
    pub(crate) by_service: std::collections::HashMap<String, HashSet<String>>,
}

impl EditorTargetIds {
    /// `Service/ID` binds the id to one store; a bare id applies everywhere.
    fn insert(&mut self, entry: &str) {
        match entry.split_once('/') {
            Some((service, id)) if !service.is_empty() && !id.is_empty() => {
                self.by_service
                    .entry(service.to_string())
                    .or_default()
                    .insert(id.to_string());
            }
            _ => {
                self.any.insert(entry.to_string());
            }
        }
    }
}

pub(crate) fn expand_editor_target_settings_ids(
    args: &PushEditorChangesArgs,
) -> Result<EditorTargetIds> {
    let mut ids = EditorTargetIds::default();
    for value in &args.target_settings_ids {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            ids.insert(trimmed);
        }
    }
    Ok(ids)
}

pub(crate) struct EditorSourceEnsureResult {
    pub(crate) target: EditorSourceTarget,
    pub(crate) upsert_instances: Vec<EditorInstanceDescriptor>,
    pub(crate) replace_instances: Vec<EditorInstanceDescriptor>,
    pub(crate) changed: bool,
}

pub(crate) struct EditorSourcePathSpec {
    pub(crate) service: String,
    pub(crate) class_name: String,
    pub(crate) run_context: Option<String>,
    pub(crate) is_init: bool,
    pub(crate) instance_name: String,
    pub(crate) instance_stem: String,
    pub(crate) parent_components: Vec<String>,
    pub(crate) path_segments: Vec<String>,
    /// The folder of the service and the file, where each file of one name is
    /// an instance.
    pub(crate) apart: Option<(PathBuf, PathBuf)>,
}

#[derive(Default)]
pub(crate) struct VirtualStageFiles {
    stage_root_keys: Vec<String>,
    files: HashMap<String, crate::system::contents::FileBytes>,
    dirs: HashSet<String>,
}

impl VirtualStageFiles {
    fn normalized_root_key(path: &Path) -> String {
        let stripped = crate::system::files::strip_extended_prefix(path.to_path_buf());
        crate::system::files::path_key(&stripped)
            .trim_end_matches('/')
            .to_string()
    }

    fn normalized_rel_key(rel: &Path) -> String {
        crate::system::files::path_key(rel)
            .trim_start_matches('/')
            .trim_end_matches('/')
            .to_string()
    }

    pub(crate) fn new(stage_root: &Path) -> Self {
        let mut stage_root_keys = Vec::with_capacity(2);
        let raw_key = Self::normalized_root_key(stage_root);
        if !raw_key.is_empty() {
            stage_root_keys.push(raw_key);
        }
        if let Ok(canonical) = crate::system::files::canonical_path(stage_root) {
            let canon_key = Self::normalized_root_key(&canonical);
            if !canon_key.is_empty() && !stage_root_keys.contains(&canon_key) {
                stage_root_keys.push(canon_key);
            }
        }
        Self {
            stage_root_keys,
            files: HashMap::new(),
            dirs: HashSet::new(),
        }
    }

    pub(crate) fn insert_file(&mut self, rel: &Path, bytes: crate::system::contents::FileBytes) {
        self.files.insert(Self::normalized_rel_key(rel), bytes);
    }

    pub(crate) fn insert_dir(&mut self, rel: &Path) {
        self.dirs.insert(Self::normalized_rel_key(rel));
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.files.is_empty() && self.dirs.is_empty()
    }

    pub(crate) fn relative_key(&self, path: &Path) -> Option<String> {
        let stripped = crate::system::files::strip_extended_prefix(path.to_path_buf());
        let key = crate::system::files::path_key(&stripped);
        let trimmed = key.trim_end_matches('/');
        for root_key in &self.stage_root_keys {
            if let Some(rest) = trimmed.strip_prefix(root_key.as_str())
                && let Some(after) = rest.strip_prefix('/')
                && !after.is_empty()
            {
                return Some(after.to_string());
            }
        }
        None
    }

    pub(crate) fn is_dir_key(&self, rel_key: &str) -> bool {
        self.dirs.contains(rel_key)
    }

    pub(crate) fn file_bytes_by_key(&self, rel_key: &str) -> Option<&[u8]> {
        self.files.get(rel_key).map(|bytes| bytes.as_slice())
    }

    pub(crate) fn file_bytes(&self, path: &Path) -> Option<&[u8]> {
        let rel = self.relative_key(path)?;
        self.files.get(&rel).map(|bytes| bytes.as_slice())
    }

    pub(crate) fn read_to_string(&self, path: &Path) -> Option<anyhow::Result<String>> {
        let bytes = self.file_bytes(path)?;
        Some(
            String::from_utf8(bytes.to_vec())
                .with_context(|| format!("File {} is not valid UTF-8", path.display())),
        )
    }
}

#[cfg(test)]
mod virtual_stage_files_tests {
    use super::*;
    use std::fs;

    #[test]
    fn virtual_stage_files_matches_extended_prefix_separators_and_dirs() {
        let dir =
            crate::system::files::create_unique_directory(&std::env::temp_dir(), "renium-vf-test-")
                .unwrap();
        let mut vf = VirtualStageFiles::new(&dir);
        vf.insert_dir(Path::new("src/ReplicatedStorage/Sub"));
        vf.insert_file(
            Path::new("src/ReplicatedStorage/Sub/init.server.luau"),
            b"print(1)".to_vec().into(),
        );
        let joined = dir
            .join("src")
            .join("ReplicatedStorage")
            .join("Sub")
            .join("init.server.luau");
        assert_eq!(vf.file_bytes(&joined), Some(b"print(1)".as_slice()));
        let dir_path = dir.join("src").join("ReplicatedStorage").join("Sub");
        let dir_key = vf.relative_key(&dir_path).expect("dir key");
        assert!(vf.is_dir_key(&dir_key));
        #[cfg(windows)]
        {
            let ext = PathBuf::from(format!(r"\\?\{}", joined.display()));
            assert_eq!(vf.file_bytes(&ext), Some(b"print(1)".as_slice()));
            let upper = PathBuf::from(joined.to_string_lossy().to_uppercase());
            assert_eq!(vf.file_bytes(&upper), Some(b"print(1)".as_slice()));
        }
        let _ = fs::remove_dir_all(&dir);
    }
}

#[derive(Default)]
pub(crate) struct PreparedEditorDocuments {
    pub(crate) documents: HashMap<String, Arc<SettingsBytecode>>,
    pub(crate) native_services: HashSet<String>,
    /// Those of them whose instances Studio has too.
    pub(crate) replaced_services: HashSet<String>,
    /// Instances the last sync did not have, by service, whose values may be
    /// left to the import that brings them.
    pub(crate) created: Arc<HashMap<String, HashSet<String>>>,
    /// Changed paths that name an instance by its place in a service and are
    /// pushed as that instance and what it holds, as a folder is; no folder
    /// needs to stand there.
    pub(crate) instance_paths: HashSet<String>,
    /// Of those, the instances a file defines in full: what Studio holds
    /// below one and the file does not make is removed with the push.
    pub(crate) whole_instance_paths: HashSet<String>,
    /// Instances only the project's folders and files stand for: a push makes
    /// those above what it sends where Studio lacks them.
    pub(crate) adopted: HashSet<String>,
    /// Scripts whose files make them another kind than they are in Studio, each
    /// as it is there, by service.
    pub(crate) turned: HashMap<String, crate::project::config::ScriptKinds>,
    /// Script files and directories kept in memory instead of copied onto the
    /// temporary push stage on disk.
    pub(crate) virtual_files: Option<Arc<VirtualStageFiles>>,
}

#[derive(Clone, Debug)]
pub(crate) struct BulkTreeNode {
    /// 0 for direct child of service root; 1-based index into `nodes` otherwise.
    pub(crate) parent: u32,
    /// 1-based ordinal among siblings with the same `(parent, name)`.
    pub(crate) ordinal: u32,
    /// 0-based index into `EditorBulkPropertyPatch::strings`.
    pub(crate) name_idx: u32,
    /// 0-based index into `EditorBulkPropertyPatch::strings`.
    pub(crate) class_idx: u32,
}

#[derive(Clone, Debug)]
pub(crate) enum BulkPropertyValues {
    F32Const(f32),
    F64Const(f64),
    BoolConst(bool),
    F32(Vec<f32>),
    F64(Vec<f64>),
    Bool(Vec<u8>),
    I32(Vec<i32>),
    Vector3(Vec<[f32; 3]>),
    Color3(Vec<[f32; 3]>),
    CFrame(Vec<[f32; 12]>),
    Indexed {
        palette: Vec<Value>,
        indices: Vec<u32>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BulkColumnKind {
    Property,
    Attribute,
    AttributesReplace,
    Tag,
    AssertModelScale,
    AssertModelPivot,
}

#[derive(Clone, Debug)]
pub(crate) struct BulkPropertyColumn {
    pub(crate) kind: BulkColumnKind,
    pub(crate) property_name: String,
    /// 1-based indices into `EditorBulkPropertyPatch::nodes` (0 = service root).
    pub(crate) rows: Vec<u32>,
    pub(crate) values: BulkPropertyValues,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BulkPackageTarget {
    pub(crate) path_segments: Vec<String>,
    pub(crate) path_ordinals: Vec<usize>,
}

#[derive(Clone, Debug)]
pub(crate) struct EditorBulkPropertyPatch {
    pub(crate) service: String,
    pub(crate) strings: Vec<String>,
    pub(crate) nodes: Vec<BulkTreeNode>,
    pub(crate) columns: Vec<BulkPropertyColumn>,
    pub(crate) field_count: usize,
    pub(crate) instance_count: usize,
    pub(crate) expected_terrain_digest: Option<String>,
    pub(crate) return_old_values: bool,
    pub(crate) package_targets: Vec<BulkPackageTarget>,
    /// Whether an instance of the files has another UniqueId than Studio's,
    /// which no push sends and a pull writes.
    pub(crate) other_ids: bool,
}

/// The names and ordinals that lead to an instance from its service down.
type PathAndOrdinals = (Vec<String>, Vec<usize>);

impl EditorBulkPropertyPatch {
    pub(crate) fn places_instances(&self) -> bool {
        (self.columns.iter()).any(|column| column.property_name == "CFrame")
    }

    /// Whether it may take more than one request (`BULK_PROPERTY_CHUNK_RAW_BYTES`).
    pub(crate) fn may_split(&self) -> bool {
        self.field_count + self.nodes.len() > 100_000
    }

    /// Where the service and each of the `nodes` after it stand.
    pub(crate) fn paths(&self) -> Vec<PathAndOrdinals> {
        let mut paths = vec![(vec![self.service.clone()], vec![1])];
        for node in &self.nodes {
            let (mut names, mut ordinals) = paths[node.parent as usize].clone();
            names.push(self.strings[node.name_idx as usize].clone());
            ordinals.push(node.ordinal as usize);
            paths.push((names, ordinals));
        }
        paths
    }

    /// The joints it writes to, as changes that unfasten them.
    pub(crate) fn joints(&self) -> Vec<EditorPropertyChange> {
        let class = |row: u32| &self.strings[self.nodes[row as usize - 1].class_idx as usize];
        let rows = (self.columns.iter())
            .filter(|column| matches!(column.property_name.as_str(), "C0" | "C1" | "Enabled"))
            .filter(|column| column.kind == BulkColumnKind::Property)
            .flat_map(|column| column.rows.iter().copied())
            .filter(|row| *row > 0 && joins_parts(class(*row)))
            .collect::<BTreeSet<_>>();
        if rows.is_empty() {
            return Vec::new();
        }
        let paths = self.paths();
        let unfastened = rows.into_iter().map(|row| EditorPropertyChange {
            service: self.service.clone(),
            path_segments: paths[row as usize].0.clone(),
            path_ordinals: paths[row as usize].1.clone(),
            class_name: class(row).clone(),
            reset_properties: vec!["Part1".into()],
            ..Default::default()
        });
        unfastened.collect()
    }
}

/// Whether an instance of this class holds two parts to each other.
pub(crate) fn joins_parts(class_name: &str) -> bool {
    class_name == "WeldConstraint" || crate::bytecode::inherits(class_name, "JointInstance")
}

#[derive(Default)]
pub(crate) struct EditorChangeSet {
    pub(crate) instance_changes: Vec<EditorInstanceChange>,
    pub(crate) source_changes: Vec<EditorSourceChange>,
    pub(crate) property_changes: Vec<EditorPropertyChange>,
    pub(crate) bulk_property_patches: Vec<EditorBulkPropertyPatch>,
    /// The joints among and below the removed instances. Where a patch places
    /// parts before the instances change, Studio unfastens these first.
    pub(crate) removed_joints: Vec<EditorPropertyChange>,
    pub(crate) history_entries: Vec<EditorHistoryEntry>,
    /// What Studio holds of the scripts that the push changes, by service and
    /// source key; none of one it lacks.
    pub(crate) live_sources: HashMap<(String, String), Option<String>>,
    /// The project's script files by where the staged copy has them.
    pub(crate) staged_scripts: HashMap<String, PathBuf>,
    pub(crate) settings_writes: Vec<EditorSettingsWrite>,
    /// The services whose stores are still to come (`write_pushed_services`).
    pub(crate) pushed_services: Option<crate::project::config::PushedServices>,
    pub(crate) geometry_readbacks: Vec<super::native_geometry::GeometryReadback>,
    pub(crate) files_to_studio_filters_active: bool,
    // Full native replacements need only serializer omissions as property
    // edits. Keep the accepted document until the binary plan identifies them.
    pub(crate) native_property_documents: HashMap<String, Arc<SettingsBytecode>>,
    /// The stores read for the pushed instances alone where some may be new:
    /// an import takes those from here.
    pub(crate) partly_read: HashMap<String, Arc<SettingsBytecode>>,
    /// The services where a push of named files or instances sends one without
    /// all that stands below it, which an import would take along.
    pub(crate) partly_sent: HashSet<String>,
    /// New instances the push has not told all of: once the import is built,
    /// what it leaves out of them is.
    pub(crate) created: CreatedStores,
    /// By service, the ids of the new folders with attributes or tags whose
    /// values are left in the store file.
    pub(crate) marked_folders: HashMap<String, HashSet<String>>,
    /// Engine-set fields of imported instances, written in a follow-up
    /// transaction of the same push once the import has joined its service.
    pub(crate) deferred_native_rows: Vec<EditorPropertyChange>,
    /// Pushed instances, each with its service, that a file defines in full.
    /// The push creates and updates what the file makes; what Studio holds
    /// below such an instance beyond that is found and removed before it runs.
    pub(crate) whole_instances: Vec<(String, EditorInstancePath)>,
    pub(crate) virtual_files: Option<Arc<VirtualStageFiles>>,
    pub(crate) capture_before_terrain: bool,
    pub(crate) before_terrain_smooth: Option<Vec<u8>>,
    pub(crate) unchanged_native_root_properties: HashMap<(String, String), Vec<String>>,
    /// The places by which the push names instances that have other ones in
    /// the files.
    pub(crate) places: crate::automation::reconcile::Places,
}

#[derive(Default)]
pub(crate) struct CreatedStores {
    /// By service; none has rows for its values.
    pub(crate) ids: Arc<HashMap<String, HashSet<String>>>,
    pub(crate) stores: Vec<CreatedStore>,
    /// What the push names, those among it.
    pub(crate) filter: EditorPropertyFilter,
}

pub(crate) struct CreatedStore {
    pub(crate) service: String,
    pub(crate) document: Arc<SettingsBytecode>,
    /// Which of its instances have no upsert either: those below a new one.
    pub(crate) untold: Vec<bool>,
    /// Which of its instances stand in a new one.
    pub(crate) below: Vec<bool>,
}

impl CreatedStore {
    pub(crate) fn untold_ids(&self) -> impl Iterator<Item = &str> {
        let rows = self.document.instances.iter().zip(&self.untold);
        rows.filter_map(|(row, untold)| untold.then_some(&*row.settings_id))
    }
}

impl EditorPropertyChange {
    /// `properties` of the same instance, and nothing else of it.
    pub(crate) fn only(&self, properties: Map<String, Value>) -> Self {
        Self {
            service: self.service.clone(),
            settings_id: self.settings_id.clone(),
            path_segments: self.path_segments.clone(),
            path_ordinals: self.path_ordinals.clone(),
            class_name: self.class_name.clone(),
            properties,
            ..Self::default()
        }
    }

    fn names(&self, name: &str) -> bool {
        self.properties.contains_key(name) || self.reset_properties.iter().any(|held| held == name)
    }

    pub(crate) fn places_part(&self) -> bool {
        self.names("CFrame") && crate::bytecode::inherits(&self.class_name, "BasePart")
    }

    /// Whether it changes what a joint holds, or where.
    pub(crate) fn fits_joint(&self) -> bool {
        let names = ["Part0", "Part1", "C0", "C1", "Enabled"];
        names.iter().any(|name| self.names(name)) && joins_parts(&self.class_name)
    }

    /// Whether it gives and takes no value by its name.
    pub(crate) fn is_empty(&self) -> bool {
        self.properties.is_empty()
            && self.reset_properties.is_empty()
            && self.attributes.is_empty()
            && self.deleted_attributes.is_empty()
    }

    /// Drops the values `names` lists, but what a mesh is cooked into anew
    /// when another value of the row cooks it.
    fn leave_out(&mut self, names: &[String]) {
        use crate::editor::native_geometry::is_mesh_geometry_property as generated;
        use crate::editor::native_roots::is_property as cooks;
        let cooked = (self.properties.keys())
            .filter(|name| !names.contains(name))
            .chain(&self.reset_properties)
            .any(|name| cooks(&self.class_name, name));
        for name in names {
            if !cooked || !generated(&self.class_name, name) {
                self.properties.remove(name);
            }
        }
    }
}

/// What a push sends of what its arguments name, or finds in Studio already.
#[derive(Default)]
pub(crate) struct SentParts {
    /// The script files, by the keys of their paths in the project.
    pub(crate) scripts: HashSet<String>,
    /// The instances by their service and id, with the names of the values it
    /// sends, `@` before an attribute's, or `None` for all of them.
    pub(crate) instances: HashMap<(String, String), Option<HashSet<String>>>,
    /// Whether filters of the project may have left out some of an edit.
    pub(crate) filtered: bool,
}

/// Values an edit gave to instances of a store.
#[derive(Clone, Default, Deserialize, Serialize)]
pub(crate) struct EditedValues {
    /// As the store names them, an attribute with `@` before its name.
    pub(crate) names: BTreeSet<String>,
    pub(crate) ids: Vec<String>,
}

impl EditedValues {
    pub(crate) fn names_by_id(edited: &[Self]) -> HashMap<&str, &BTreeSet<String>> {
        (edited.iter())
            .flat_map(|edit| edit.ids.iter().map(|id| (id.as_str(), &edit.names)))
            .collect()
    }

    /// Whether the edit gave its instances other names and parents and nothing
    /// else, which Studio takes ahead of a push.
    pub(crate) fn are_places(edited: &[Self]) -> bool {
        let is_place = |name: &String| matches!(name.as_str(), "Name" | "Parent");
        let mut names = edited.iter().map(|edit| &edit.names);
        !edited.is_empty() && names.all(|names| !names.is_empty() && names.iter().all(is_place))
    }
}

/// Gives instances of a store read for an edit their stored values.
pub(crate) type ReadRows<'a> = dyn FnMut(&mut SettingsBytecode, &[usize]) -> Result<()> + 'a;

impl EditorChangeSet {
    pub(crate) fn strip_unchanged_native_root_properties(&mut self) {
        if self.unchanged_native_root_properties.is_empty() {
            return;
        }
        for change in &mut self.property_changes {
            if let Some(id) = &change.settings_id
                && let Some(names) = self
                    .unchanged_native_root_properties
                    .get(&(change.service.clone(), id.clone()))
            {
                change.leave_out(names);
            }
        }
        self.drop_empty_rows();
    }

    pub(crate) fn drop_empty_rows(&mut self) {
        self.property_changes.retain(|change| !change.is_empty());
    }

    /// Leaves of the rows of `edited` instances the values the edit gave
    /// them; one the files hold no more goes back to its default.
    pub(crate) fn keep_edited(&mut self, edited: &[EditedValues]) {
        let edited = EditedValues::names_by_id(edited);
        let Some(database) = (!edited.is_empty())
            .then(|| rbx_reflection_database::get().ok())
            .flatten()
        else {
            return;
        };
        for change in &mut self.property_changes {
            let Some(names) = (change.settings_id.as_deref()).and_then(|id| edited.get(id)) else {
                continue;
            };
            let (attributes, properties) = names
                .iter()
                .partition::<Vec<_>, _>(|name| name.starts_with('@'));
            let class = change.class_name.as_str();
            let properties = (properties.into_iter())
                .map(|name| rbx_logical_property_name(database, class, name).unwrap_or(name))
                .collect::<HashSet<_>>();
            let others = (change.properties.keys())
                .filter(|name| !properties.contains(name.as_str()))
                .cloned()
                .collect::<Vec<_>>();
            let gone = |name: &&&str| {
                !change.properties.contains_key(**name)
                    && !matches!(**name, "Name" | "Parent" | "Source")
                    && !super::review::is_engine_managed_editor_property(class, name, database)
                    && !crate::rbx::encode::states_other_content_uri(
                        class,
                        name,
                        &change.properties,
                    )
            };
            let gone = properties
                .iter()
                .filter(gone)
                .map(|name| (*name).to_string());
            change.reset_properties = gone.collect();
            change.leave_out(&others);
            let held = std::mem::take(&mut change.attributes);
            change.attributes_complete = false;
            for name in attributes.into_iter().map(|name| &name[1..]) {
                match held.get(name) {
                    Some(value) => drop(change.attributes.insert(name.to_string(), value.clone())),
                    None => change.deleted_attributes.push(name.to_string()),
                }
            }
        }
        // A whole row takes Studio's attributes away, also without a value.
        (self.property_changes).retain(|change| change.attributes_complete || !change.is_empty());
    }

    /// Makes each `edited` instance a mere lookup.
    pub(crate) fn look_up_edited(&mut self, edited: &[EditedValues]) {
        let edited = EditedValues::names_by_id(edited);
        for instance in self
            .instance_changes
            .iter_mut()
            .flat_map(|change| &mut change.instances)
        {
            instance.anchor_only |= edited.contains_key(instance.settings_id.as_str());
        }
    }

    /// Takes out of the rows the values no plugin API sets, for the native
    /// property writer to write once the push is through.
    pub(crate) fn take_saved_fields(
        &mut self,
        project: &Path,
        runtime: impl FnOnce() -> Result<String>,
    ) -> Result<Option<PushSavedFields>> {
        let database = rbx_reflection_database::get()?;
        let mut fields = Vec::new();
        for change in &mut self.property_changes {
            let class = &change.class_name;
            let names = (change.properties.keys())
                .filter(|name| super::review::plugin_cannot_write_property(database, class, name))
                .cloned()
                .collect::<Vec<_>>();
            fields.extend(names.iter().map(|name| SavedFieldDifference {
                path_segments: change.path_segments.clone(),
                path_ordinals: change.path_ordinals.clone(),
                class_name: change.class_name.clone(),
                property: name.clone(),
                value: change.properties[name].clone(),
                ambiguous: false,
            }));
            change.leave_out(&names);
        }
        if fields.is_empty() {
            return Ok(None);
        }
        self.drop_empty_rows();
        Ok(Some(PushSavedFields {
            project: project.to_path_buf(),
            runtime: runtime()?,
            fields,
        }))
    }

    /// Loads only the instances Studio creates from this push: those at a path
    /// of `missing` and those made anew, unless `import` brings them.
    pub(crate) fn load_created(
        &mut self,
        missing: &HashSet<(Vec<String>, Vec<usize>)>,
        import: Option<&EditorBinaryImport>,
    ) {
        for change in &mut self.instance_changes {
            for instance in &mut change.instances {
                let (segments, ordinals) = (&instance.path_segments, &instance.path_ordinals);
                if instance.loaded.is_some()
                    && (!instance.recreate
                        && !missing.contains(&(segments.clone(), ordinals.clone()))
                        || import.is_some_and(|import| {
                            import.imports_path(&change.service, segments, ordinals)
                        }))
                {
                    instance.loaded = None;
                }
            }
        }
    }

    /// Gives a few instances of the store at `path` values read from Studio, in
    /// what this push writes there, or as it is `held` where it writes nothing:
    /// `edit` reads each instance it changes whole first, and says whether it
    /// changed any. The store is never whole in memory.
    pub(crate) fn edit_store_values(
        &mut self,
        path: PathBuf,
        held: &Path,
        edit: impl FnOnce(&mut SettingsBytecode, &mut ReadRows<'_>) -> Result<bool>,
    ) -> Result<()> {
        use crate::settings::bytecode::property_edit::{
            decode_for_property_edit, read_for_property_edit,
        };
        let at = (self.settings_writes.iter()).position(|write| write.path == path);
        let write = at.map(|at| self.settings_writes.swap_remove(at));
        let written = write.is_some();
        let read_before = write.as_ref().is_some_and(|write| write.reads_studio);
        let (expected_hash, mut document, mut rows) = match write {
            Some(write) if !write.is_partial => (write.expected_hash, write.document, None),
            Some(write) => {
                let (document, rows) = decode_for_property_edit(write.store_bytes()?)?;
                (write.expected_hash, document.into(), Some(rows))
            }
            None => {
                let expected_hash = super::sync::settings_file_hash(held)?;
                let (document, rows) = read_for_property_edit(held)?;
                (expected_hash, document.into(), Some(rows))
            }
        };
        let edited = Arc::make_mut(&mut document);
        let changed = edit(edited, &mut |document, indices| match &mut rows {
            Some(rows) => rows.materialize(document, indices),
            None => Ok(()),
        })?;
        if written || changed {
            let encoded = rows.map(|rows| rows.encode(edited)).transpose()?;
            self.settings_writes.push(EditorSettingsWrite {
                is_partial: encoded.is_some(),
                reads_studio: read_before || changed,
                bytes: encoded.map_or_else(OnceLock::new, OnceLock::from),
                ..EditorSettingsWrite::whole(path, expected_hash, document)
            });
        }
        Ok(())
    }

    /// The grids of Terrain in the rows Studio left to the host.
    pub(crate) fn give_grids_back(&self, summary: &mut Map<String, Value>) {
        let terrain = (self.property_changes.iter()).find(|change| change.class_name == "Terrain");
        let Some(terrain) = terrain else { return };
        for key in ["nativeRootWrites", "protectedWrites"] {
            let rows = summary.get_mut(key).and_then(Value::as_array_mut);
            for row in rows.into_iter().flatten() {
                let name = row["name"].as_str().unwrap_or_default().to_string();
                let Some(value) = terrain.properties.get(&name) else {
                    continue;
                };
                if row["className"] != "Terrain" || !TERRAIN_GRIDS.contains(&name.as_str()) {
                    continue;
                }
                if key == "protectedWrites" {
                    row["value"] = value.clone();
                    continue;
                }
                for grid in row["value"].as_object_mut().into_iter().flatten() {
                    if let Some(value) = terrain.properties.get(grid.0) {
                        *grid.1 = value.clone();
                    }
                }
            }
        }
    }

    pub(crate) fn known_before_terrain(&self) -> Option<&[u8]> {
        (!self.capture_before_terrain)
            .then_some(self.before_terrain_smooth.as_deref())
            .flatten()
    }
    pub(crate) fn services(&self) -> impl Iterator<Item = &str> {
        self.instance_changes
            .iter()
            .map(|change| change.service.as_str())
            .chain(
                self.source_changes
                    .iter()
                    .map(|change| change.service.as_str()),
            )
            .chain(
                self.property_changes
                    .iter()
                    .map(|change| change.service.as_str()),
            )
            .chain(
                self.bulk_property_patches
                    .iter()
                    .map(|patch| patch.service.as_str()),
            )
    }
}

/// `missing` are the places of the instances that Studio does not have yet: a
/// new one holds no texture pack, which is then nothing to write.
pub(crate) fn take_pre_routed_protected_writes(
    changes: &mut EditorChangeSet,
    binary_import: Option<&EditorBinaryImport>,
    missing: &HashSet<(Vec<String>, Vec<usize>)>,
) -> Vec<Value> {
    let mut rows = Vec::new();
    for change in &mut changes.property_changes {
        let property_name = if change.service == MATERIAL_SERVICE_CLASS
            && change.class_name == MATERIAL_SERVICE_CLASS
            && change.path_segments.len() == 1
            && change.path_segments[0] == MATERIAL_SERVICE_CLASS
        {
            USE_2022_MATERIALS_PROPERTY
        } else if has_protected_texture_pack(&change.class_name) {
            TEXTURE_PACK_PROPERTY
        } else {
            continue;
        };
        if super::native_roots::is_property(&change.class_name, property_name) {
            // Verified transactional setters must reach the plugin's native
            // queue instead of forcing a whole-place snapshot and reopen.
            continue;
        }
        if property_name == TEXTURE_PACK_PROPERTY
            && binary_import.is_some_and(|import| {
                import.imports_path(
                    &change.service,
                    &change.path_segments,
                    &change.path_ordinals,
                ) && !import.left_out(change)(property_name)
            })
        {
            // The staged binary already carries this saved texture pack. Keep
            // the normal native post-apply filter; an offline rewrite would
            // target the old live hierarchy and discard the staged import.
            continue;
        }
        let Some(value) = change.properties.remove(property_name) else {
            continue;
        };
        let place = || (change.path_segments.clone(), change.path_ordinals.clone());
        let is_imported = |import: &EditorBinaryImport| {
            import.imports_path(
                &change.service,
                &change.path_segments,
                &change.path_ordinals,
            )
        };
        if value == "" && (binary_import.is_some_and(is_imported) || missing.contains(&place())) {
            continue;
        }
        rows.push(json!({
            "kind": "property",
            "service": &change.service,
            "settingsId": &change.settings_id,
            "pathSegments": &change.path_segments,
            "pathOrdinals": &change.path_ordinals,
            "className": &change.class_name,
            "name": property_name,
            "value": value,
        }));
    }
    changes.property_changes.retain(|change| {
        !change.properties.is_empty()
            || !change.reset_properties.is_empty()
            || !change.attributes.is_empty()
            || !change.deleted_attributes.is_empty()
    });
    rows
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EditorBinaryExportGroup {
    pub(crate) service: String,
    pub(crate) target_path: Vec<String>,
    pub(crate) count: usize,
    pub(crate) instance_count: usize,
    #[serde(default)]
    pub(crate) identity_carrier_class: String,
    #[serde(default)]
    pub(crate) identity_carrier_prefix: String,
    #[serde(default)]
    pub(crate) identity_carrier_slots: Vec<String>,
    #[serde(default)]
    pub(crate) identity_carrier_count: usize,
    pub(crate) class_names: Vec<String>,
    #[serde(default)]
    pub(crate) non_archivable_indices: Vec<usize>,
    #[serde(default, deserialize_with = "deserialize_json_object_or_empty_array")]
    pub(crate) root_properties: Map<String, Value>,
    /// The payloads of a service too large for one, in the order of its instances.
    #[serde(default)]
    pub(crate) parts: Vec<EditorBinaryExportPart>,
    #[serde(skip)]
    pub(crate) unread_root_fields: Vec<&'static str>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EditorBinaryExportPart {
    pub(crate) count: usize,
    pub(crate) instance_count: usize,
    pub(crate) identity_carrier_count: usize,
    /// The one-based index of the parent of each run of its roots, and the run's length.
    pub(crate) parents: Vec<(usize, usize)>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EditorBinaryImportGroup {
    pub(crate) service: String,
    #[serde(skip_serializing_if = "is_false")]
    pub(crate) additive: bool,
    pub(crate) target_path: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) target_ordinals: Vec<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) target_settings_id: Option<String>,
    pub(crate) count: usize,
    pub(crate) payload_root_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) expected_structure: Option<EditorBinaryStructure>,
    pub(crate) root_paths: Vec<EditorBinaryRootPath>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) root_settings_ids: Vec<String>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_identity_text"
    )]
    pub(crate) instance_identities: Option<EditorBinaryStructure>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) viewport_camera: Option<EditorBinaryRootPath>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) retained_roots: Vec<EditorBinaryRetainedRoot>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) package_roots: Vec<EditorBinaryPackageRoot>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) mutation_package_roots: Vec<EditorBinaryPackageRoot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) change_generation: Option<u64>,
}

#[derive(Serialize)]
pub(crate) struct EditorBinaryStructure {
    pub(crate) strings: Vec<String>,
    pub(crate) nodes: String,
}

/// Identity strings travel as one base64 text joined by NUL with their count,
/// which Studio splits in one call instead of reading a JSON array element by
/// element. A string that holds NUL keeps the array.
fn serialize_identity_text<S: serde::Serializer>(
    identities: &Option<EditorBinaryStructure>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    use serde::ser::SerializeStruct;
    let Some(identities) = identities else {
        return serializer.serialize_none();
    };
    if identities.strings.iter().any(|text| text.contains('\0')) {
        return identities.serialize(serializer);
    }
    let mut fields = serializer.serialize_struct("EditorBinaryStructure", 3)?;
    fields.serialize_field("stringText", &base64::encode(identities.strings.join("\0")))?;
    fields.serialize_field("stringCount", &identities.strings.len())?;
    fields.serialize_field("nodes", &identities.nodes)?;
    fields.end()
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EditorBinaryRootPath {
    pub(crate) path_segments: Vec<String>,
    pub(crate) path_ordinals: Vec<usize>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EditorBinaryRetainedRoot {
    pub(crate) path_segments: Vec<String>,
    pub(crate) path_ordinals: Vec<usize>,
    pub(crate) class_name: String,
    pub(crate) payload_index: usize,
    pub(crate) instance_count: usize,
    pub(crate) payload_omitted: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EditorBinaryPackageRoot {
    pub(crate) path_segments: Vec<String>,
    pub(crate) path_ordinals: Vec<usize>,
    pub(crate) class_name: String,
}

fn deserialize_json_object_or_empty_array<'de, D>(
    deserializer: D,
) -> std::result::Result<Map<String, Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    match Value::deserialize(deserializer)? {
        Value::Object(value) => Ok(value),
        Value::Array(value) if value.is_empty() => Ok(Map::new()),
        _ => Err(serde::de::Error::custom("expected a map")),
    }
}

#[derive(Deserialize)]
pub(crate) struct EditorBinarySerializationBatch {
    pub(crate) id: String,
    pub(crate) services: Vec<String>,
}

pub(crate) struct EditorBinaryExport {
    #[cfg(not(target_os = "macos"))]
    pub(crate) attribute_guard: Option<crate::studio::native::serializer::AttributeGuard>,
    pub(crate) bytes: Vec<u8>,
    pub(crate) native_capture: bool,
    pub(crate) groups: Vec<EditorBinaryExportGroup>,
    pub(crate) serialization_batches: Vec<EditorBinarySerializationBatch>,
    pub(crate) export_id: Option<String>,
    pub(crate) property_schema_by_class: PropertySchemaMap,
    pub(crate) enum_value_names_by_type: EnumValueNameMap,
}

#[derive(Debug)]
pub(crate) enum ServiceReaderFallback {
    Disabled,
    Platform,
    PackageRoots,
    NestedRoots,
    DiscoveryFailed(String),
}

#[derive(Clone)]
pub(crate) struct PushSavedFields {
    pub(crate) project: PathBuf,
    pub(crate) runtime: String,
    pub(crate) fields: Vec<SavedFieldDifference>,
}

impl PushSavedFields {
    pub(crate) fn validate(&self, project: &std::path::Path, runtime: &str) -> Result<()> {
        anyhow::ensure!(
            self.project == project && self.runtime == runtime,
            "Saved fields belong to a different project or Studio runtime; retry the push in its original place"
        );
        Ok(())
    }
}

impl ServiceReaderFallback {
    pub(crate) fn reason(&self) -> &str {
        match self {
            Self::Disabled => {
                "the native service reader was disabled by RENIUM_NATIVE_SERVICE_IMPORT"
            }
            Self::Platform => "the native service reader is unavailable on this platform",
            Self::PackageRoots => "the import must preserve live package roots",
            Self::NestedRoots => "the new instances go below others than a service",
            Self::DiscoveryFailed(reason) => reason,
        }
    }
}

/// The existing post-import pivot rule, shared by selection and row retention.
pub(crate) const IMPORT_MODEL_PIVOT: (&str, &str) = ("Model", "WorldPivot");

pub(crate) fn import_property_omissions(
    mut omitted: HashMap<String, HashSet<String>>,
    native_reader: bool,
) -> HashMap<String, HashSet<String>> {
    if !native_reader {
        omitted
            .entry(IMPORT_MODEL_PIVOT.0.into())
            .or_default()
            .insert(IMPORT_MODEL_PIVOT.1.into());
        omitted
            .entry("SurfaceAppearance".into())
            .or_default()
            .insert(crate::roblox::schema::TEXTURE_PACK_PROPERTY.into());
    }
    omitted
}

type NativeImportEncodeOutput = anyhow::Result<(Vec<u8>, EditorNativeReplacement, usize)>;

pub(crate) struct PendingNativeImportEncode {
    handle: std::sync::Mutex<Option<std::thread::JoinHandle<NativeImportEncodeOutput>>>,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl PendingNativeImportEncode {
    pub(crate) fn new(
        handle: std::thread::JoinHandle<NativeImportEncodeOutput>,
        cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        Self {
            handle: std::sync::Mutex::new(Some(handle)),
            cancelled,
        }
    }

    pub(crate) fn finish(mut self) -> NativeImportEncodeOutput {
        let Some(handle) = self
            .handle
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        else {
            anyhow::bail!("Native import payload encoder already finished");
        };
        handle
            .join()
            .map_err(|_| anyhow::anyhow!("Native import payload encoder panicked"))?
    }
}

impl Drop for PendingNativeImportEncode {
    fn drop(&mut self) {
        self.cancelled
            .store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(handle) = self
            .handle
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            let _ = handle.join();
        }
    }
}

pub(crate) struct EditorBinaryImport {
    /// Host-only decoded rows. The explicit wire payload never includes them.
    pub(crate) kept_rows: HashMap<String, crate::rbx::import_rows::KeptImportRows>,
    pub(crate) bytes: Vec<u8>,
    pub(crate) groups: Vec<EditorBinaryImportGroup>,
    pub(crate) native_replacement: Option<EditorNativeReplacement>,
    pub(crate) pending_encode: Option<PendingNativeImportEncode>,
    /// Why this plan uses Studio's plugin deserializer instead of the service reader.
    pub(crate) fallback_reason: Option<ServiceReaderFallback>,
    pub(crate) instance_count: usize,
    pub(crate) post_apply_properties_by_class: HashMap<String, HashSet<String>>,
    pub(crate) post_apply_properties_by_path: HashMap<String, HashSet<String>>,
    pub(crate) external_references_post_applied: bool,
    pub(crate) viewport_references_post_applied: bool,
    /// The outermost values of the new instances.
    pub(crate) extremes: Vec<EditorPropertyChange>,
    pub(crate) imported: OnceLock<ImportedPlaces>,
}

/// What an import covers, to look up many places in.
pub(crate) struct ImportedPlaces {
    /// The services it replaces.
    services: HashSet<String>,
    /// The places of its new roots, sorted; none is below another.
    roots: Vec<EditorBinaryRootPath>,
    retains: bool,
}

/// The names of a path with their ordinals: a place sorts right before what is
/// below it.
fn steps<'a>(
    segments: &'a [String],
    ordinals: &'a [usize],
) -> impl Iterator<Item = (&'a String, &'a usize)> {
    segments.iter().zip(ordinals)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EditorNativeReplacement {
    #[serde(flatten)]
    pub(crate) plan: EditorNativePlan,
    #[cfg(any(not(target_os = "macos"), test))]
    #[serde(skip)]
    pub(crate) batches: Vec<EditorNativeBatch>,
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(crate) struct EditorNativeBatch {
    pub(crate) bytes: std::ops::Range<usize>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EditorNativePlan {
    pub(crate) bindings: Vec<EditorNativeBinding>,
    pub(crate) classes: Vec<EditorNativeClass>,
    pub(crate) aliases: Vec<EditorNativeAlias>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EditorNativeAlias {
    pub(crate) class_index: u32,
    pub(crate) ordinal: u32,
    pub(crate) source_ordinal: u32,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EditorNativeClass {
    pub(crate) name: String,
    pub(crate) count: u32,
    pub(crate) tags_absent: bool,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EditorNativeBinding {
    pub(crate) path_segments: Vec<String>,
    pub(crate) path_ordinals: Vec<usize>,
    pub(crate) class_name: String,
    pub(crate) binary_referent: i32,
    pub(crate) ordinal: u32,
    pub(crate) class_count: u32,
    pub(crate) reference_only: bool,
}

impl EditorBinaryImport {
    /// Whether it only brings new instances beside those that Studio has, which
    /// the plugin loads.
    pub(crate) fn only_adds(&self) -> bool {
        !self.is_native_replacement() && self.groups.iter().all(|group| group.additive)
    }

    pub(crate) fn has_packages(&self) -> bool {
        (self.groups.iter()).any(|group| !group.package_roots.is_empty())
    }

    pub(crate) fn is_native_replacement(&self) -> bool {
        self.native_replacement.is_some() || self.pending_encode.is_some()
    }

    pub(crate) fn finish_encode(&mut self) -> anyhow::Result<()> {
        let Some(pending) = self.pending_encode.take() else {
            return Ok(());
        };
        let (bytes, replacement, instance_count) = pending.finish()?;
        self.bytes = bytes;
        self.native_replacement = Some(replacement);
        self.instance_count = instance_count;
        Ok(())
    }

    pub(crate) fn carries_container_settings(&self, service: &str, segments: &[String]) -> bool {
        self.is_native_replacement()
            && self.groups.iter().any(|group| {
                !group.additive && group.service == service && group.target_path == segments
            })
    }

    /// Whether the path lies in a package root the import creates or retains.
    pub(crate) fn imports_package_path(&self, service: &str, segments: &[String]) -> bool {
        self.groups.iter().any(|group| {
            group.service == service
                && group
                    .package_roots
                    .iter()
                    .chain(&group.mutation_package_roots)
                    .any(|root| segments.starts_with(&root.path_segments))
        })
    }

    fn imported(&self) -> &ImportedPlaces {
        self.imported.get_or_init(|| {
            let (added, replaced) =
                (self.groups.iter()).partition::<Vec<_>, _>(|group| group.additive);
            let mut roots = (added.iter())
                .flat_map(|group| group.root_paths.iter().cloned())
                .collect::<Vec<_>>();
            roots.sort_unstable_by(|a, b| {
                steps(&a.path_segments, &a.path_ordinals)
                    .cmp(steps(&b.path_segments, &b.path_ordinals))
            });
            ImportedPlaces {
                services: replaced.iter().map(|group| group.service.clone()).collect(),
                roots,
                retains: self
                    .groups
                    .iter()
                    .any(|group| !group.retained_roots.is_empty()),
            }
        })
    }

    pub(crate) fn imports_service(&self, service: &str) -> bool {
        self.imported().services.contains(service)
    }

    /// Which values of an instance the binary brings are left to set afterwards.
    pub(crate) fn left_out<'a>(
        &'a self,
        change: &EditorPropertyChange,
    ) -> impl Fn(&str) -> bool + 'a {
        let place = crate::bytecode::edit::instance_path_parts_key(
            &change.path_segments,
            &change.path_ordinals,
        );
        let names = [
            (self.post_apply_properties_by_class).get(&change.class_name),
            self.post_apply_properties_by_path.get(&place),
        ];
        move |name| names.iter().flatten().any(|names| names.contains(name))
    }

    pub(crate) fn imports_path(
        &self,
        service: &str,
        segments: &[String],
        ordinals: &[usize],
    ) -> bool {
        let roots = &self.imported().roots;
        let after = roots.partition_point(|root| {
            steps(&root.path_segments, &root.path_ordinals)
                .cmp(steps(segments, ordinals))
                .is_le()
        });
        self.imports_service(service)
            || roots[..after].last().is_some_and(|root| {
                segments.starts_with(&root.path_segments)
                    && ordinals.starts_with(&root.path_ordinals)
            })
    }

    pub(crate) fn retains_path(
        &self,
        service: &str,
        segments: &[String],
        ordinals: &[usize],
    ) -> bool {
        self.imported().retains
            && self
                .groups
                .iter()
                .filter(|group| group.service == service)
                .flat_map(|group| &group.retained_roots)
                .any(|root| {
                    root.payload_omitted
                        && segments.starts_with(&root.path_segments)
                        && ordinals.starts_with(&root.path_ordinals)
                })
    }
}

/// What was there before a push: of a script the text Studio held, of a store
/// what the file held.
pub(crate) type ReplacedFiles = std::collections::BTreeMap<PathBuf, Option<Vec<u8>>>;

/// What Studio held where an edit gives values: its copy of the store, or the
/// values by the ids of what has them and the names a push sends them under.
#[derive(Default)]
pub(crate) struct FoundValues {
    /// Where alone Studio may hold other values than the last sync, if that is
    /// known.
    pub(crate) own_places: Option<HashSet<Vec<String>>>,
    /// By service, the parents whose children Studio may have in another order
    /// than the files name them in, and `None` where any may have that.
    pub(crate) reordered: HashMap<String, Option<Vec<Vec<String>>>>,
    pub(crate) store: Option<Vec<u8>>,
    pub(crate) values: HashMap<(String, String), Option<Value>>,
    /// The ids of what told that, also where none of it could be read.
    pub(crate) told: HashSet<String>,
}

impl FoundValues {
    /// Whether Studio is known to have changed nothing of the instance at
    /// `path` since the last sync.
    pub(crate) fn leaves(&self, path: &[String]) -> bool {
        (self.own_places.as_ref()).is_some_and(|places| !places.contains(path))
    }
}

pub(crate) struct StoreWrite {
    pub(crate) path: PathBuf,
    pub(crate) before: Option<[u8; 32]>,
    pub(crate) after: Option<[u8; 32]>,
}

impl StoreWrite {
    /// The digests of the store before and after.
    pub(crate) fn digests(&self) -> [Option<String>; 2] {
        [self.before, self.after]
            .map(|hash| Some(hash?.iter().map(|byte| format!("{byte:02x}")).collect()))
    }
}

pub(crate) struct EditorSettingsWrite {
    pub(crate) path: PathBuf,
    pub(crate) expected_hash: Option<[u8; 32]>,
    /// Shared with the collection that wrote it until one of them changes it.
    pub(crate) document: Arc<SettingsBytecode>,
    /// Whether the write changed values of a few instances of the file:
    /// `document` then holds those instances whole and every other one bare,
    /// and `bytes` came with it.
    is_partial: bool,
    /// Whether it holds values that this push read from Studio.
    pub(crate) reads_studio: bool,
    /// The store as it is written, once something asked for it.
    bytes: OnceLock<Vec<u8>>,
}

impl EditorSettingsWrite {
    /// Writes the whole `document` to `path`, which has the digest
    /// `expected_hash` until then.
    pub(crate) fn whole(
        path: PathBuf,
        expected_hash: Option<[u8; 32]>,
        document: Arc<SettingsBytecode>,
    ) -> Self {
        Self {
            path,
            expected_hash,
            document,
            is_partial: false,
            reads_studio: false,
            bytes: OnceLock::new(),
        }
    }

    /// Writes `store` instead, which is more than the `document` says.
    pub(crate) fn take_store(&mut self, store: Vec<u8>) {
        self.is_partial = true;
        self.bytes = store.into();
    }

    /// The bytes of the store this write publishes.
    pub(crate) fn store_bytes(&self) -> anyhow::Result<&[u8]> {
        if let Some(bytes) = self.bytes.get() {
            return Ok(bytes);
        }
        let bytes = crate::settings::bytecode::encode_settings_bytecode(&self.document)?;
        Ok(self.bytes.get_or_init(|| bytes))
    }
}

pub(crate) struct EditorHistoryEntry {
    pub(crate) service: String,
    pub(crate) source_path: Option<PathBuf>,
    pub(crate) settings_id: Option<String>,
    pub(crate) path_segments: Vec<String>,
    pub(crate) path_ordinals: Vec<usize>,
    pub(crate) class_name: String,
    pub(crate) source_key: Option<String>,
    /// The bytes of the store as undoing the change reads it from before the
    /// change: entries share one copy where undoing each reads the same from
    /// it.
    pub(crate) settings_before: Option<Arc<Vec<u8>>>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EditorRevertManifest {
    pub(crate) version: u8,
    pub(crate) created_unix_ms: u128,
    pub(crate) service: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) source_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) settings_id: Option<String>,
    pub(crate) path_segments: Vec<String>,
    pub(crate) class_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) settings_backup: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) source_backup: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rows by the instance each is for, as `change` leaves them.
    fn left_by(change: impl FnOnce(&mut EditorChangeSet)) -> Vec<String> {
        let row = |id: &str, of: &dyn Fn(&mut EditorPropertyChange)| {
            let mut row = EditorPropertyChange {
                settings_id: Some(id.into()),
                class_name: "Part".into(),
                ..Default::default()
            };
            of(&mut row);
            row
        };
        let mut changes = EditorChangeSet {
            property_changes: vec![
                row("nothing", &|_| {}),
                row("value", &|row| {
                    row.properties.insert("Transparency".into(), 1.into());
                }),
                row("default", &|row| {
                    row.reset_properties.push("Transparency".into());
                }),
                row("attribute", &|row| {
                    row.attributes.insert("Owner".into(), "Ann".into());
                }),
                row("gone", &|row| row.deleted_attributes.push("Owner".into())),
                row("whole", &|row| row.attributes_complete = true),
            ],
            ..Default::default()
        };
        change(&mut changes);
        let left = changes.property_changes.into_iter();
        left.filter_map(|row| row.settings_id).collect()
    }

    #[test]
    fn a_row_that_only_takes_attributes_away_is_sent() {
        let left = left_by(EditorChangeSet::drop_empty_rows);
        assert_eq!(left, ["value", "default", "attribute", "gone"]);
        let edited = EditedValues {
            names: ["Transparency".to_string()].into(),
            ids: vec!["somebody".into()],
        };
        let left = left_by(|changes| changes.keep_edited(&[edited]));
        assert_eq!(left, ["value", "default", "attribute", "gone", "whole"]);
    }
}
