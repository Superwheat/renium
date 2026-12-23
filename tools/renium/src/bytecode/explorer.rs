use std::collections::{BTreeSet, HashMap, HashSet};
#[cfg(test)]
#[path = "explorer_tests.rs"]
mod workload_tests;
use std::fs;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

use crate::app::output::{OutputMode, print_json_output};
use crate::app::timing::elapsed_ms;
use crate::bytecode::answer::Refusals;
use crate::bytecode::edit::has_direct_package_link_child;
use crate::bytecode::query::{bytecode_selector, parse_property_predicates};
use crate::bytecode::value_text::is_stored_value;
use crate::bytecode::{
    bytecode_input_looks_like_settings_file, ensure_bytecode_service_path_segments, fill_rows,
    read_store, resolve_bytecode_read_input, visit_rows,
};
use crate::cli::{
    BytecodeBatchFields, BytecodeExplorerBatchArgs, BytecodeExplorerBatchOp,
    BytecodeExplorerBatchRequest, ExplorerDaemonArgs,
};
use crate::daemon::transport::{BoundedLineRead, MAX_DAEMON_LINE_BYTES, read_bounded_line};
use crate::editor::document::is_protected_engine_container;
use crate::editor::paths::{
    build_editor_instance_path_parts, build_editor_instance_paths,
    build_editor_source_paths_by_index, document_instance_index_by_path,
};
use crate::project::commands::load_structural_project;
use crate::project::config;
use crate::project::layout::apply_configured_project_layout;
use crate::rbx::encode::{rbx_logical_property_name, rbx_serialized_property_name_for_logical};
use crate::roblox::services::{DEFAULT_SYNC_SERVICES, explorer_service_order};
use crate::settings::bytecode::blocks::RowReader;
use crate::settings::bytecode::{
    SETTINGS_BINARY_VERSION, SettingsBytecode, SettingsBytecodeInstance,
};
use crate::settings::equivalence::{
    legacy_property_migration, reconciliation_property_value_is_default,
};
use crate::settings::instance::{self as instance_api, InstanceQuery};
use crate::settings::tree::{editor_service_root_index, settings_children_by_parent};
use crate::snapshot::import::{is_import_stage_name, parse_services};
use crate::system::files::{
    absolutize_under, service_settings_path, validate_filesystem_instance_name,
};

pub(crate) fn parse_requested_fields(raw: Option<&str>) -> Option<HashSet<String>> {
    let mut fields = HashSet::new();
    for field in raw
        .unwrap_or("")
        .split(',')
        .map(|field| field.trim().to_ascii_lowercase())
        .filter(|field| !field.is_empty())
    {
        match field.as_str() {
            "lookup" | "select" | "sel" => {
                fields.extend(
                    ["id", "n", "c", "path"]
                        .into_iter()
                        .map(std::string::ToString::to_string),
                );
            }
            "tree" | "expand" | "kids" => {
                fields.extend(
                    ["id", "n", "c", "cc", "ch"]
                        .into_iter()
                        .map(std::string::ToString::to_string),
                );
            }
            "brief" | "node" => {
                fields.extend(
                    ["id", "n", "c", "path", "cc"]
                        .into_iter()
                        .map(std::string::ToString::to_string),
                );
            }
            _ => {
                fields.insert(field);
            }
        }
    }
    (!fields.is_empty()).then_some(fields)
}

pub(crate) const UI_PROPERTIES: &[&str] = &[
    "ActivatedCursorIconContent",
    "AlwaysOnTop",
    "Ambient",
    "AnchorPoint",
    "ApplyStrokeMode",
    "AspectRatio",
    "AspectType",
    "AutomaticCanvasSize",
    "AutomaticSize",
    "BackgroundColor3",
    "BackgroundTransparency",
    "BlurRadius",
    "BorderColor3",
    "BorderMode",
    "BorderOffset",
    "BorderSizePixel",
    "BorderStrokePosition",
    "BottomImageContent",
    "BottomLeftRadius",
    "BottomRightRadius",
    "CanvasSize",
    "CellPadding",
    "CellSize",
    "ClipsDescendants",
    "Color",
    "CursorIconContent",
    "DisplayOrder",
    "DominantAxis",
    "Enabled",
    "ExtentsOffset",
    "ExtentsOffsetWorldSpace",
    "Face",
    "FallbackImageContent",
    "FillDirection",
    "FillDirectionMaxCells",
    "FillEmptySpaceColumns",
    "FillEmptySpaceRows",
    "FlexMode",
    "FontFace",
    "GroupColor3",
    "GroupTransparency",
    "GrowRatio",
    "HorizontalAlignment",
    "HorizontalFlex",
    "HorizontalScrollBarInset",
    "HoverImageContent",
    "ImageColor3",
    "ImageContent",
    "ImageRectOffset",
    "ImageRectSize",
    "ImageTransparency",
    "Inset",
    "ItemLineAlignment",
    "LayoutOrder",
    "LightColor",
    "LightDirection",
    "LineHeight",
    "LineJoinMode",
    "MajorAxis",
    "MaxDistance",
    "MaxSize",
    "MaxTextSize",
    "MidImageContent",
    "MinSize",
    "MinTextSize",
    "Mode",
    "Offset",
    "Padding",
    "PaddingBottom",
    "PaddingLeft",
    "PaddingRight",
    "PaddingTop",
    "PixelsPerStud",
    "PlaceholderColor3",
    "PlaceholderText",
    "Position",
    "PressedImageContent",
    "ResampleMode",
    "ResetOnSpawn",
    "RichText",
    "Rotation",
    "Scale",
    "ScaleType",
    "ScreenInsets",
    "ScrollBarImageColor3",
    "ScrollBarImageTransparency",
    "ScrollBarThickness",
    "ScrollingDirection",
    "ShowBehindParent",
    "ShrinkRatio",
    "Size",
    "SizeConstraint",
    "SizeOffset",
    "SizingMode",
    "SliceCenter",
    "SliceScale",
    "SortOrder",
    "Spread",
    "StartCorner",
    "Strength",
    "StrokeSizingMode",
    "StudsOffset",
    "StudsOffsetWorldSpace",
    "Style",
    "Text",
    "TextColor3",
    "TextDirection",
    "TextScaled",
    "TextSize",
    "TextStrokeColor3",
    "TextStrokeTransparency",
    "TextTransparency",
    "TextTruncate",
    "TextWrapped",
    "TextXAlignment",
    "TextYAlignment",
    "Thickness",
    "TileMode",
    "TileSize",
    "TopImageContent",
    "TopLeftRadius",
    "TopRightRadius",
    "Transparency",
    "Type",
    "VerticalAlignment",
    "VerticalFlex",
    "VerticalScrollBarInset",
    "VerticalScrollBarPosition",
    "VideoColor3",
    "VideoContent",
    "VideoRectOffset",
    "VideoRectSize",
    "VideoTransparency",
    "Visible",
    "Wraps",
    "ZIndex",
    "ZIndexBehavior",
    "ZOffset",
];

/// A text form of instance records and what its lines state by themselves.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum TextForm {
    /// `rbx tr`: name, class, nesting and child counts.
    Tree,
    /// `rbx f` and `rbx in`: path and class.
    Paths,
}

/// The long key of every field a record can carry.
const RECORD_FIELD_KEYS: [&str; 16] = [
    "settingsId",
    "index",
    "name",
    "className",
    "parentId",
    "parentIndex",
    "childCount",
    "hasPackageLink",
    "children",
    "pathSegments",
    "pathOrdinals",
    "sourcePath",
    "settingsFile",
    "canonicalSettingsId",
    "properties",
    "attributes",
];

/// Where a text form has a requested field.
enum TextField {
    /// Its lines state it already.
    Line,
    /// A property, attribute or tag printed after the line.
    Value,
    /// Only the JSON records carry it.
    RecordOnly,
}

/// Whether a text form prints everything a field request asks for: fields
/// its lines state already, plus at least one property, attribute or tag to
/// print after them. A preset counts as the form's own line; a record field
/// named by itself that the lines do not state (an id, an index, a source
/// path, a script's Source) is only in the JSON records.
pub(crate) fn text_form_prints_fields(raw: &str, form: TextForm) -> bool {
    let mut values = false;
    for field in raw
        .split(',')
        .map(|field| field.trim().to_ascii_lowercase())
        .filter(|field| !field.is_empty())
    {
        match text_field(&field, form) {
            TextField::Line => {}
            TextField::Value => values = true,
            TextField::RecordOnly => return false,
        }
    }
    values
}

fn text_field(field: &str, form: TextForm) -> TextField {
    let tree_line = || {
        if form == TextForm::Tree {
            TextField::Line
        } else {
            TextField::RecordOnly
        }
    };
    match field {
        "lookup" | "select" | "sel" => return TextField::Line,
        "tree" | "expand" | "kids" | "brief" | "node" => return tree_line(),
        _ => {}
    }
    let key = RECORD_FIELD_KEYS
        .into_iter()
        .find(|key| field.eq_ignore_ascii_case(key) || node_field_aliases(key).contains(&field));
    match key {
        Some("name" | "className" | "pathSegments" | "pathOrdinals") => TextField::Line,
        Some("childCount" | "children") => tree_line(),
        Some("properties" | "attributes") => TextField::Value,
        Some(_) => TextField::RecordOnly,
        None if ["p:", "prop:", "property:"]
            .iter()
            .any(|prefix| field.strip_prefix(prefix) == Some("source")) =>
        {
            TextField::RecordOnly
        }
        None => TextField::Value,
    }
}

struct BytecodeExplorerBatchContext<'a> {
    document: &'a mut SettingsBytecode,
    rows: Option<&'a mut RowReader>,
    service: &'a str,
    children_by_parent: &'a [Vec<usize>],
    service_path_segments_by_index: &'a [Option<Vec<String>>],
    service_path_ordinals_by_index: &'a [Option<Vec<usize>>],
    service_source_paths_by_index: &'a [Option<PathBuf>],
    service_settings_files_by_index: &'a [Option<PathBuf>],
    service_canonical_settings_ids_by_index: &'a [Option<String>],
    global_path_segments_by_index: &'a [Option<Vec<String>>],
    global_path_ordinals_by_index: &'a [Option<Vec<usize>>],
    global_source_paths_by_index: &'a [Option<PathBuf>],
    default_output: Option<&'a str>,
    default_fields: Option<&'a str>,
}

impl BytecodeExplorerBatchContext<'_> {
    /// Gives the instances at `indices` their stored values where a node of
    /// `mode` and `fields` shows values.
    fn fill(
        &mut self,
        indices: &[usize],
        mode: OutputMode,
        fields: Option<&HashSet<String>>,
    ) -> Result<()> {
        if fields.is_none() && !matches!(mode, OutputMode::Full) {
            return Ok(());
        }
        fill_rows(self.document, self.rows.as_deref_mut(), indices)
    }

    fn service_projection<'s>(
        &'s self,
        mode: OutputMode,
        fields: Option<&'s HashSet<String>>,
    ) -> BytecodeNodeProjection<'s> {
        BytecodeNodeProjection {
            document: self.document,
            children_by_parent: self.children_by_parent,
            path_segments_by_index: self.service_path_segments_by_index,
            path_ordinals_by_index: self.service_path_ordinals_by_index,
            canonical_settings_ids_by_index: self.service_canonical_settings_ids_by_index,
            source_paths_by_index: self.service_source_paths_by_index,
            mode,
            fields,
        }
    }

    fn global_projection<'s>(
        &'s self,
        mode: OutputMode,
        fields: Option<&'s HashSet<String>>,
    ) -> BytecodeNodeProjection<'s> {
        BytecodeNodeProjection {
            document: self.document,
            children_by_parent: self.children_by_parent,
            path_segments_by_index: self.global_path_segments_by_index,
            path_ordinals_by_index: self.global_path_ordinals_by_index,
            canonical_settings_ids_by_index: self.service_canonical_settings_ids_by_index,
            source_paths_by_index: self.global_source_paths_by_index,
            mode,
            fields,
        }
    }
}

fn bytecode_project_explorer_node_json(
    ctx: &BytecodeExplorerBatchContext<'_>,
    index: usize,
    include_children: bool,
    mode: OutputMode,
    fields: Option<&HashSet<String>>,
) -> Value {
    let mut node = ctx
        .service_projection(mode, fields)
        .node(index, include_children);
    if let Some(map) = node.as_object_mut() {
        insert_project_node_metadata(ctx, index, map, fields);
    }
    node
}

fn insert_project_node_metadata(
    ctx: &BytecodeExplorerBatchContext<'_>,
    index: usize,
    node: &mut Map<String, Value>,
    fields: Option<&HashSet<String>>,
) {
    if fields.is_none() || requested_field(fields, "settingsFile", &["f", "settingsfile"]) {
        node.insert(
            "settingsFile".to_string(),
            json!(
                ctx.service_settings_files_by_index
                    .get(index)
                    .and_then(|path| path.as_ref())
            ),
        );
    }
    if fields.is_none()
        || requested_field(
            fields,
            "canonicalSettingsId",
            &["canonical", "canonicalsettingsid"],
        )
    {
        node.insert(
            "canonicalSettingsId".to_string(),
            json!(
                ctx.service_canonical_settings_ids_by_index
                    .get(index)
                    .and_then(|settings_id| settings_id.as_deref())
            ),
        );
    }
}

fn read_bytecode_explorer_batch_ops(
    args: &BytecodeExplorerBatchArgs,
) -> Result<Vec<BytecodeExplorerBatchOp>> {
    let raw = if let Some(raw) = args.ops_json.as_deref() {
        raw.to_string()
    } else if let Some(path) = args.ops_file.as_deref() {
        let inline = path.to_str().map(str::trim_start);
        if path == Path::new("-") {
            crate::app::context::read_stdin_to_string()?
        } else if let Some(inline) = inline.filter(|text| text.starts_with(['{', '['])) {
            inline.to_string()
        } else {
            fs::read_to_string(path)
                .with_context(|| format!("Failed to read {}", path.display()))?
        }
    } else {
        bail!("Provide -j/--ops, --ops-json, or -J/--ops-file")
    };
    parse_bytecode_explorer_batch_ops(&raw)
}

fn parse_bytecode_explorer_batch_ops(raw: &str) -> Result<Vec<BytecodeExplorerBatchOp>> {
    let raw = raw.trim_start_matches('\u{feff}');
    // Select the envelope before decoding. Retrying a malformed object as an
    // array discards the actual field error and reports a misleading type error.
    let items = match raw.trim_start().chars().next() {
        Some('{') => {
            serde_json::from_str::<BytecodeExplorerBatchRequest>(raw).map(|request| request.ops)
        }
        _ => serde_json::from_str::<Vec<Value>>(raw),
    }
    .context("Invalid batch ops JSON; expected {\"ops\":[...]} or [...]")?;
    let mut refusals = Refusals::default();
    let mut ops = Vec::with_capacity(items.len());
    for (position, item) in items.into_iter().enumerate() {
        let op = serde_json::from_value::<BytecodeExplorerBatchOp>(item)
            .map_err(anyhow::Error::from)
            .and_then(|op| normalize_bytecode_batch_op(&op.op).map(|_| op));
        match op {
            Ok(op) => ops.push(op),
            Err(error) => refusals.add(position, &format!("Batch op {position}"), &error),
        }
    }
    refusals.check()?;
    Ok(ops)
}

fn parse_batch_requested_fields(
    fields: Option<&BytecodeBatchFields>,
    fallback: Option<&str>,
) -> Option<HashSet<String>> {
    match fields {
        Some(BytecodeBatchFields::Csv(raw)) => parse_requested_fields(Some(raw.as_str())),
        Some(BytecodeBatchFields::List(items)) => {
            let raw = items.join(",");
            parse_requested_fields(Some(raw.as_str()))
        }
        None => parse_requested_fields(fallback),
    }
}

fn normalize_bytecode_batch_op(raw: &str) -> Result<&'static str> {
    match raw.to_ascii_lowercase().as_str() {
        "counts" | "count" | "bc" => Ok("counts"),
        "sources" => Ok("sources"),
        "children" | "child" | "bch" => Ok("children"),
        "service" | "svc" | "bsvc" => Ok("service"),
        "search" | "query" | "bq" => Ok("search"),
        "instance" | "node" | "bi" => Ok("instance"),
        "find" | "match" | "bf" => Ok("find"),
        other => bail!(
            "Unsupported batch op type: {other}. Use counts, sources, children, service, search, instance, or find."
        ),
    }
}

fn bytecode_batch_selector_specified(op: &BytecodeExplorerBatchOp) -> bool {
    op.index.is_some()
        || op
            .settings_id
            .as_deref()
            .is_some_and(|value| !value.is_empty())
        || op.name.as_deref().is_some_and(|value| !value.is_empty())
        || op
            .class_name
            .as_deref()
            .is_some_and(|value| !value.is_empty())
}

fn bytecode_batch_instance_index(
    document: &SettingsBytecode,
    service: &str,
    op: &BytecodeExplorerBatchOp,
    default_to_service_root: bool,
) -> Result<Option<usize>> {
    if let Some(path_segments) = op.path_segments.as_deref() {
        if bytecode_batch_selector_specified(op) {
            bail!("pathSegments cannot be combined with another selector");
        }
        let path_segments = ensure_bytecode_service_path_segments(path_segments, service);
        return document_instance_index_by_path(document, &path_segments, &op.path_ordinals);
    }
    if !bytecode_batch_selector_specified(op) {
        if default_to_service_root {
            return Ok(editor_service_root_index(document, service));
        }
        bail!("Select the instance: id, path, index, name or className")
    }
    let selector = bytecode_selector(
        op.index,
        op.settings_id.as_deref(),
        op.name.as_deref(),
        op.class_name.as_deref(),
    )?;
    instance_api::find_unique_instance_index(document, selector)
}

/// Saved fields a reader does not ask for: what the engine recomputes on
/// load or owns (cached mesh and physics numbers, file-local ids) and values
/// that are only a binary payload. A read leaves them out unless they are
/// named or everything is asked for.
fn hidden_by_default(name: &str, value: &Value) -> bool {
    crate::settings::equivalence::reconciliation_property_is_derived(name)
        || matches!(name, "UniqueId" | "HistoryId" | "MeshSize")
        || crate::settings::held::resolve(value)
            .get("base64")
            .is_some_and(Value::is_string)
}

/// Compact output prints a path as one dotted string with `[n]` after any
/// duplicate-name segment, the same form every path argument accepts. Names
/// holding a separator or bracket keep the array form so they stay parseable.
pub(crate) fn compact_path_string(
    segments: &[String],
    ordinals: Option<&[usize]>,
) -> Option<String> {
    if segments.is_empty()
        || segments
            .iter()
            .any(|segment| segment.contains(['.', '/', '\\', '[', ']']))
    {
        return None;
    }
    let mut path = String::new();
    for (index, segment) in segments.iter().enumerate() {
        if index > 0 {
            path.push('.');
        }
        path.push_str(segment);
        let ordinal = ordinals
            .and_then(|ordinals| ordinals.get(index))
            .copied()
            .unwrap_or(1);
        if ordinal > 1 {
            path.push('[');
            path.push_str(&ordinal.to_string());
            path.push(']');
        }
    }
    Some(path)
}

/// `compact_path_string`, or the names as a JSON array where it has no form.
pub(crate) fn display_path(segments: &[String], ordinals: Option<&[usize]>) -> String {
    compact_path_string(segments, ordinals)
        .unwrap_or_else(|| serde_json::json!(segments).to_string())
}

fn node_field_aliases(key: &str) -> &'static [&'static str] {
    match key {
        "settingsId" => &["id", "settingsid"],
        "index" => &["x"],
        "name" => &["n"],
        "className" => &["c", "class", "classname"],
        "parentId" => &["pid", "parentid"],
        "parentIndex" => &["px", "parentindex"],
        "childCount" => &["cc", "childcount"],
        "hasPackageLink" => &["hpl", "package", "packagelink"],
        "children" => &["ch"],
        "pathSegments" => &["path", "segments", "pathsegments"],
        "pathOrdinals" => &["ords", "ordinals", "pathordinals"],
        "sourcePath" => &["src", "source", "sourcepath"],
        "settingsFile" => &["f", "settingsfile"],
        "canonicalSettingsId" => &["canonical", "canonicalsettingsid"],
        "properties" => &["props", "p", "properties"],
        "attributes" => &["attrs", "a", "attributes"],
        _ => &[],
    }
}

fn node_output_key(mode: OutputMode, key: &str) -> &str {
    if !mode.uses_short_keys() {
        return key;
    }
    match key {
        "settingsId" => "id",
        "index" => "x",
        "name" => "n",
        "className" => "c",
        "parentId" => "pid",
        "parentIndex" => "px",
        "childCount" => "cc",
        "hasPackageLink" => "hpl",
        "children" => "ch",
        "pathSegments" => "path",
        "pathOrdinals" => "ords",
        "sourcePath" => "src",
        "properties" => "props",
        "attributes" => "attrs",
        _ => key,
    }
}

fn top_output_key(mode: OutputMode, key: &str) -> &str {
    if !mode.uses_short_keys() {
        return key;
    }
    match key {
        "settingsFile" => "f",
        "service" => "s",
        "rootId" | "rootIds" => "r",
        "rootChildren" => "rc",
        "descendants" => "d",
        "instances" => "n",
        "matches" | "matchIds" => "m",
        "visibleIds" => "v",
        "nodes" => "ns",
        "results" => "rs",
        "requestId" => "q",
        "type" => "t",
        "parent" | "property" => "p",
        "children" => "ch",
        "removedIndexes" => "rm",
        "settingsIds" => "ids",
        "rootSettingsId" | "settingsId" => "id",
        "sourceCopies" | "sourcePath" => "src",
        "index" => "x",
        "error" => "e",
        "count" => "ct",
        "truncated" => "tr",
        "ok" => "ok",
        _ => key,
    }
}

pub(crate) fn insert_top_field(
    map: &mut Map<String, Value>,
    mode: OutputMode,
    key: &str,
    value: Value,
) {
    map.insert(top_output_key(mode, key).to_string(), value);
}

fn requested_field(fields: Option<&HashSet<String>>, key: &str, aliases: &[&str]) -> bool {
    fields.is_some_and(|fields| {
        fields.iter().any(|field| field.eq_ignore_ascii_case(key))
            || aliases.iter().any(|alias| fields.contains(*alias))
    })
}

fn requested_property_field(fields: Option<&HashSet<String>>, key: &str) -> bool {
    fields.is_some_and(|fields| {
        fields.iter().any(|field| {
            field.eq_ignore_ascii_case(key)
                || ["p:", "prop:", "property:"].iter().any(|prefix| {
                    field
                        .strip_prefix(prefix)
                        .is_some_and(|name| name.eq_ignore_ascii_case(key))
                })
        })
    })
}

/// The names a store keeps the property `requested` of a class under, where
/// they are not its own: Studio saves an ImageLabel's Image as ImageContent
/// and a UICorner's CornerRadius as four radii.
fn saved_property_names(class_name: &str, requested: &str) -> Vec<&'static str> {
    let Ok(database) = rbx_reflection_database::get() else {
        return Vec::new();
    };
    let migration = rbx_logical_property_name(database, class_name, requested)
        .and_then(|logical| legacy_property_migration(database, class_name, logical));
    match migration {
        Some((_, migration)) => migration.new_property_names().to_vec(),
        None => rbx_serialized_property_name_for_logical(database, class_name, requested)
            .into_iter()
            .collect(),
    }
}

fn requested_attribute_field(fields: Option<&HashSet<String>>, key: &str) -> bool {
    fields.is_some_and(|fields| {
        fields.iter().any(|field| {
            field.eq_ignore_ascii_case(key)
                || ["a:", "attr:", "attribute:"].iter().any(|prefix| {
                    field
                        .strip_prefix(prefix)
                        .is_some_and(|name| name.eq_ignore_ascii_case(key))
                })
        })
    })
}

fn include_default_node_field(mode: OutputMode, key: &str) -> bool {
    match key {
        "index" | "parentId" | "parentIndex" | "pathSegments" | "pathOrdinals" | "sourcePath" => {
            matches!(mode, OutputMode::Detail | OutputMode::Full)
        }
        "properties" | "attributes" => matches!(mode, OutputMode::Full),
        _ => true,
    }
}

fn should_include_node_field(
    mode: OutputMode,
    fields: Option<&HashSet<String>>,
    key: &str,
) -> bool {
    if fields.is_some() {
        return requested_field(fields, key, node_field_aliases(key));
    }
    include_default_node_field(mode, key)
}

fn filtered_record(
    record: &Map<String, Value>,
    fields: Option<&HashSet<String>>,
    include_all: bool,
    attribute_record: bool,
    class_name: Option<&str>,
) -> Option<Value> {
    let Some(fields) = fields else {
        return include_all.then(|| Value::Object(record.clone()));
    };
    let include_all_key = if attribute_record {
        requested_field(Some(fields), "attributes", node_field_aliases("attributes"))
    } else {
        requested_field(Some(fields), "properties", node_field_aliases("properties"))
    };
    let properties_of = class_name.filter(|_| !attribute_record);
    let requested = properties_of.map_or_else(Vec::new, |class_name| {
        let named = fields.iter().map(|field| {
            let prefixes = ["p:", "prop:", "property:"];
            let mut stripped = prefixes
                .iter()
                .filter_map(|prefix| field.strip_prefix(prefix));
            stripped.next().unwrap_or(field)
        });
        named
            .map(|field| (field, saved_property_names(class_name, field)))
            .collect::<Vec<_>>()
    });
    let stands_for = |(field, saved): &(&str, Vec<&str>), name: &str| {
        field.eq_ignore_ascii_case(name)
            || saved.iter().any(|saved| saved.eq_ignore_ascii_case(name))
    };
    let mut filtered = record
        .iter()
        .filter(|(name, value)| {
            if include_all || include_all_key {
                true
            } else if attribute_record {
                requested_attribute_field(Some(fields), name)
            } else {
                properties_of.is_some_and(|class_name| {
                    requested.iter().any(|field| stands_for(field, name))
                        || fields.contains("ui")
                            && UI_PROPERTIES.contains(&name.as_str())
                            && !reconciliation_property_value_is_default(class_name, name, value)
                })
            }
        })
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect::<Map<String, Value>>();
    if let Some(class_name) = properties_of {
        for field in &requested {
            if !record.keys().any(|name| stands_for(field, name))
                && let Some((name, value)) = super::reflected_property_default(class_name, field.0)
            {
                filtered.entry(name).or_insert(value);
            }
        }
    }
    (include_all || include_all_key || !filtered.is_empty()).then_some(Value::Object(filtered))
}

pub(crate) fn bytecode_explorer_batch(args: BytecodeExplorerBatchArgs) -> Result<()> {
    let pretty = args.pretty;
    print_json_output(&bytecode_explorer_batch_result(args)?, pretty)
}

pub(crate) fn bytecode_explorer_batch_result(mut args: BytecodeExplorerBatchArgs) -> Result<Value> {
    let ops = read_bytecode_explorer_batch_ops(&args)?;
    if ops.is_empty() {
        bail!("Batch request is empty")
    }
    if args.project_root.is_none() && args.input.settings_file.is_none() {
        let positional_service = args
            .input
            .service_or_file
            .as_deref()
            .filter(|value| !bytecode_input_looks_like_settings_file(value));
        let explicit_service = (!args.service.trim().is_empty()).then(|| args.service.clone());
        let service = match (explicit_service, positional_service) {
            (Some(service), None) => Some(service),
            (None, Some(service)) => Some(service.to_string()),
            _ => None,
        };
        if let (Some(service), Some(loaded)) = (service, config::try_load_project(None, None)?) {
            args.project_root = Some(loaded.root);
            args.service = service;
            args.input.service_or_file = None;
        }
    }

    let mut loaded_project = None;
    let mut projection = None;
    let (settings_file, mut document, mut rows, service) = if let Some(project_root) =
        args.project_root.as_deref()
    {
        if args.input.settings_file.is_some() || args.input.service_or_file.is_some() {
            bail!("--project-root cannot be combined with a settings file");
        }
        if args.service.trim().is_empty() {
            bail!("--project-root requires --service");
        }
        let loaded = load_structural_project(None, project_root)?;
        let staged = config::stage_project(&loaded)?;
        let service = canonical_explorer_service_name(&args.service);
        let staged_settings = service_settings_path(&staged.root().join(&service));
        let (document, rows) = if staged_settings.is_file() {
            read_store(&staged_settings)?
        } else {
            let document = SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances: vec![SettingsBytecodeInstance::new(
                    format!("service:{service}"),
                    service.clone(),
                    service.clone(),
                    None,
                )],
            };
            (document, None)
        };
        let display_settings =
            service_settings_path(&loaded.root.join(&loaded.project.source_root).join(&service));
        loaded_project = Some(loaded);
        projection = Some(staged);
        (display_settings, document, rows, service)
    } else {
        resolve_bytecode_read_input(
            args.input.settings_file.as_deref(),
            args.input.service_or_file.as_deref(),
            Some(args.service.as_str()),
        )?
    };
    let children_by_parent = settings_children_by_parent(&document);
    let default_fields = args.fields.join(",");
    let needs_field = |field: &str| -> Result<bool> {
        for op in &ops {
            let kind = normalize_bytecode_batch_op(&op.op)?;
            if kind == "counts" {
                continue;
            }
            if kind == "sources" {
                if field == "sourcePath" {
                    return Ok(true);
                }
                continue;
            }
            let mode = OutputMode::parse(
                op.output
                    .as_deref()
                    .or(args.output.as_deref())
                    .unwrap_or("compact"),
            )?;
            let fields = parse_batch_requested_fields(op.fields.as_ref(), Some(&default_fields));
            // Property/attribute reference output also needs canonical paths even
            // when callers do not request the node's path fields explicitly.
            let records = matches!(mode, OutputMode::Full)
                || fields.as_ref().is_some_and(|fields| {
                    fields.iter().any(|requested| {
                        ![
                            "index",
                            "settingsId",
                            "name",
                            "className",
                            "parentId",
                            "parentIndex",
                            "children",
                            "childCount",
                            "hasPackageLink",
                            "pathSegments",
                            "pathOrdinals",
                            "sourcePath",
                            "settingsFile",
                            "canonicalSettingsId",
                        ]
                        .iter()
                        .any(|key| {
                            requested.eq_ignore_ascii_case(key)
                                || node_field_aliases(key).contains(&requested.as_str())
                        })
                    })
                });
            if records
                && matches!(
                    field,
                    "pathSegments" | "pathOrdinals" | "canonicalSettingsId"
                )
            {
                return Ok(true);
            }
            if field == "sourcePath" && requested_property_field(fields.as_ref(), "Source") {
                return Ok(true);
            }
            if (kind == "search" && matches!(field, "pathSegments" | "pathOrdinals"))
                || should_include_node_field(mode, fields.as_ref(), field)
            {
                return Ok(true);
            }
        }
        Ok(false)
    };
    let (service_path_segments_by_index, service_path_ordinals_by_index) =
        if needs_field("pathSegments")? || needs_field("pathOrdinals")? {
            build_editor_instance_path_parts(&document, &service)
        } else {
            (Vec::new(), Vec::new())
        };
    let staged_settings_file = projection.as_ref().map_or_else(
        || settings_file.clone(),
        |stage| service_settings_path(&stage.root().join(&service)),
    );
    let mut service_source_paths_by_index = if needs_field("sourcePath")? {
        build_editor_source_paths_by_index(
            &document,
            &service,
            &crate::project::storage::source_directory(&staged_settings_file),
        )
    } else {
        Vec::new()
    };
    if let (Some(loaded), Some(stage)) = (loaded_project.as_ref(), projection.as_ref()) {
        for source in &mut service_source_paths_by_index {
            let Some(path) = source.as_ref() else {
                continue;
            };
            let Ok(relative) = path.strip_prefix(stage.root()) else {
                *source = None;
                continue;
            };
            *source = config::staged_path_to_project_source(loaded, relative)
                .ok()
                .flatten();
        }
    }
    let response_settings_file = editor_service_root_index(&document, &service)
        .and_then(|index| {
            projection
                .as_ref()?
                .canonical_identity(&document.instances[index].settings_id)
        })
        .map(|(path, _)| path.to_path_buf())
        .or_else(|| {
            let loaded = loaded_project.as_ref()?;
            let stage = projection.as_ref()?;
            let relative = staged_settings_file.strip_prefix(stage.root()).ok()?;
            config::project_staged_path_to_source(loaded, relative).ok()
        })
        .unwrap_or_else(|| settings_file.clone());
    let mut service_settings_files_by_index = if needs_field("settingsFile")? {
        vec![Some(staged_settings_file); document.instances.len()]
    } else {
        Vec::new()
    };
    let mut service_canonical_settings_ids_by_index = if needs_field("canonicalSettingsId")? {
        document
            .instances
            .iter()
            .map(|instance| Some(instance.settings_id.clone()))
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    if let (Some(loaded), Some(stage)) = (loaded_project.as_ref(), projection.as_ref()) {
        for settings_file in &mut service_settings_files_by_index {
            let Some(path) = settings_file.as_ref() else {
                continue;
            };
            let Ok(relative) = path.strip_prefix(stage.root()) else {
                continue;
            };
            *settings_file = config::project_staged_path_to_source(loaded, relative)
                .ok()
                .map(|path| project_store_path(&path));
        }
        for (index, instance) in document.instances.iter().enumerate() {
            if let Some((settings_file, settings_id)) =
                stage.canonical_identity(&instance.settings_id)
            {
                if let Some(target) = service_settings_files_by_index.get_mut(index) {
                    *target = Some(settings_file.to_path_buf());
                }
                if let Some(target) = service_canonical_settings_ids_by_index.get_mut(index) {
                    *target = Some(settings_id.to_string());
                }
            }
        }
    }
    let global_source_paths_by_index = Vec::new();
    let mut ctx = BytecodeExplorerBatchContext {
        document: &mut document,
        rows: rows.as_mut(),
        service: &service,
        children_by_parent: &children_by_parent,
        service_path_segments_by_index: &service_path_segments_by_index,
        service_path_ordinals_by_index: &service_path_ordinals_by_index,
        service_source_paths_by_index: &service_source_paths_by_index,
        service_settings_files_by_index: &service_settings_files_by_index,
        service_canonical_settings_ids_by_index: &service_canonical_settings_ids_by_index,
        global_path_segments_by_index: &service_path_segments_by_index,
        global_path_ordinals_by_index: &service_path_ordinals_by_index,
        global_source_paths_by_index: &global_source_paths_by_index,
        default_output: args.output.as_deref(),
        default_fields: Some(&default_fields),
    };

    let top_mode = OutputMode::parse(args.output.as_deref().unwrap_or("compact"))?;
    let mut results = Vec::with_capacity(ops.len());
    for op in &ops {
        results.push(bytecode_explorer_batch_op_json(&mut ctx, op)?);
    }
    let mut response = Map::new();
    insert_top_field(
        &mut response,
        top_mode,
        "settingsFile",
        json!(response_settings_file),
    );
    insert_top_field(&mut response, top_mode, "service", Value::String(service));
    insert_top_field(&mut response, top_mode, "results", Value::Array(results));
    Ok(Value::Object(response))
}

/// A staged store maps back to the legacy in-source file name; the project's
/// own store for that service lives where the store layout says.
fn project_store_path(path: &Path) -> PathBuf {
    match path.parent() {
        Some(service_dir)
            if path
                .file_name()
                .is_some_and(|name| name == crate::system::files::SERVICE_SETTINGS_FILE_NAME) =>
        {
            service_settings_path(service_dir)
        }
        _ => path.to_path_buf(),
    }
}

fn bytecode_explorer_batch_op_json(
    ctx: &mut BytecodeExplorerBatchContext<'_>,
    op: &BytecodeExplorerBatchOp,
) -> Result<Value> {
    let kind = normalize_bytecode_batch_op(&op.op)?;
    let mode = OutputMode::parse(
        op.output
            .as_deref()
            .or(ctx.default_output)
            .unwrap_or("compact"),
    )?;
    let fields = parse_batch_requested_fields(op.fields.as_ref(), ctx.default_fields);
    let mut response = Map::new();
    insert_top_field(&mut response, mode, "type", Value::String(kind.to_string()));
    if let Some(request_id) = op.request_id.as_deref() {
        insert_top_field(
            &mut response,
            mode,
            "requestId",
            Value::String(request_id.to_string()),
        );
    }

    match kind {
        "sources" => {
            let root = bytecode_batch_instance_index(ctx.document, ctx.service, op, true)?;
            let mut pending = root.into_iter().collect::<Vec<_>>();
            let mut visited = HashSet::new();
            let mut sources = BTreeSet::new();
            while let Some(index) = pending.pop() {
                if !visited.insert(index) {
                    continue;
                }
                if let Some(Some(source)) = ctx.service_source_paths_by_index.get(index) {
                    sources.insert(source);
                }
                if let Some(children) = ctx.children_by_parent.get(index) {
                    pending.extend(children.iter().copied());
                }
            }
            insert_top_field(&mut response, mode, "sourcePaths", json!(sources));
            insert_top_field(&mut response, mode, "found", json!(root.is_some()));
        }
        "counts" => {
            let root_index = bytecode_batch_instance_index(ctx.document, ctx.service, op, true)?;
            if root_index.is_none() {
                insert_top_field(&mut response, mode, "found", Value::Bool(false));
                return Ok(Value::Object(response));
            }
            let (root_id, root_children, descendants) = if let Some(index) = root_index {
                let root_children = ctx
                    .children_by_parent
                    .get(index)
                    .map(Vec::len)
                    .unwrap_or_default();
                (
                    ctx.document
                        .instances
                        .get(index)
                        .map(|instance| instance.settings_id.clone()),
                    root_children,
                    count_settings_descendants(ctx.children_by_parent, index),
                )
            } else {
                (None, 0, 0)
            };
            insert_top_field(&mut response, mode, "rootId", json!(root_id));
            insert_top_field(&mut response, mode, "rootChildren", json!(root_children));
            insert_top_field(&mut response, mode, "descendants", json!(descendants));
            insert_top_field(
                &mut response,
                mode,
                "instances",
                json!(ctx.document.instances.len()),
            );
        }
        "children" => {
            let Some(parent_index) =
                bytecode_batch_instance_index(ctx.document, ctx.service, op, true)?
            else {
                insert_top_field(&mut response, mode, "found", Value::Bool(false));
                return Ok(Value::Object(response));
            };
            let children = ctx
                .children_by_parent
                .get(parent_index)
                .map_or(&[][..], Vec::as_slice);
            ctx.fill(&[&[parent_index], children].concat(), mode, fields.as_ref())?;
            let child_nodes = children
                .iter()
                .filter_map(|child_index| {
                    ctx.document.instances.get(*child_index)?;
                    Some(bytecode_project_explorer_node_json(
                        ctx,
                        *child_index,
                        false,
                        mode,
                        fields.as_ref(),
                    ))
                })
                .collect::<Vec<_>>();
            insert_top_field(
                &mut response,
                mode,
                "parent",
                bytecode_project_explorer_node_json(ctx, parent_index, true, mode, fields.as_ref()),
            );
            insert_top_field(&mut response, mode, "children", Value::Array(child_nodes));
        }
        "service" => {
            let all = (0..ctx.document.instances.len()).collect::<Vec<_>>();
            ctx.fill(&all, mode, fields.as_ref())?;
            let nodes = ctx
                .document
                .instances
                .iter()
                .enumerate()
                .map(|(index, _)| {
                    bytecode_project_explorer_node_json(ctx, index, true, mode, fields.as_ref())
                })
                .collect::<Vec<_>>();
            let root_ids = ctx
                .document
                .instances
                .iter()
                .filter(|instance| instance.parent_index.is_none())
                .map(|instance| Value::String(instance.settings_id.clone()))
                .collect::<Vec<_>>();
            insert_top_field(&mut response, mode, "rootIds", Value::Array(root_ids));
            insert_top_field(&mut response, mode, "nodes", Value::Array(nodes));
        }
        "search" => {
            let query = op.query.as_deref().unwrap_or_default();
            let limit = op.limit.unwrap_or(20);
            let root_index = bytecode_batch_instance_index(ctx.document, ctx.service, op, true)?;
            let Some(root_index) = root_index else {
                insert_top_field(&mut response, mode, "found", Value::Bool(false));
                return Ok(Value::Object(response));
            };
            let groups = explorer_search_groups(query);
            let mut match_indices = Vec::new();
            let mut truncated = false;
            let mut visible_indices = HashSet::new();
            {
                let mut candidates = vec![root_index];
                let mut cursor = 0usize;
                while cursor < candidates.len() {
                    if let Some(children) = ctx.children_by_parent.get(candidates[cursor]) {
                        candidates.extend(children.iter().copied());
                    }
                    cursor += 1;
                }
                // A search of values reads them in the order of the store,
                // and the matches are taken in the order of the tree.
                let paths = ctx.service_path_segments_by_index;
                let compared = explorer_search_value_names(&groups, []);
                let mut matched = None;
                if !query.trim().is_empty() && !compared.is_empty() {
                    let mut rows = candidates.clone();
                    rows.sort_unstable();
                    let mut found = HashSet::new();
                    visit_rows(
                        ctx.document,
                        ctx.rows.as_deref(),
                        &rows,
                        Some(|name: &str| explorer_search_reads(&compared, name)),
                        |document, index| {
                            if explorer_search_instance_matches(document, paths, index, &groups) {
                                found.insert(index);
                            }
                            true
                        },
                    )?;
                    matched = Some(found);
                }
                for index in candidates {
                    if query.trim().is_empty()
                        || matched.as_ref().map_or_else(
                            || {
                                explorer_search_instance_matches(
                                    ctx.document,
                                    paths,
                                    index,
                                    &groups,
                                )
                            },
                            |found| found.contains(&index),
                        )
                    {
                        if limit > 0 && match_indices.len() >= limit {
                            truncated = true;
                            break;
                        }
                        match_indices.push(index);
                        let mut current = Some(index);
                        while let Some(ancestor_index) = current {
                            if !visible_indices.insert(ancestor_index)
                                || ancestor_index == root_index
                            {
                                break;
                            }
                            current = ctx.document.instances[ancestor_index].parent_index;
                        }
                    }
                }
            }
            visible_indices.insert(root_index);
            let mut visible_sorted = visible_indices.iter().copied().collect::<Vec<_>>();
            visible_sorted.sort_unstable();
            ctx.fill(&visible_sorted, mode, fields.as_ref())?;
            let projection = ctx.service_projection(mode, fields.as_ref());
            let nodes = (0..ctx.document.instances.len())
                .filter(|index| visible_indices.contains(index))
                .map(|index| {
                    let mut node = projection.search_node(index, &visible_indices);
                    if let Some(map) = node.as_object_mut() {
                        insert_project_node_metadata(ctx, index, map, fields.as_ref());
                    }
                    node
                })
                .collect::<Vec<_>>();
            let root_ids = ctx
                .document
                .instances
                .get(root_index)
                .map(|instance| vec![Value::String(instance.settings_id.clone())])
                .unwrap_or_default();
            let match_ids = match_indices
                .iter()
                .filter_map(|index| ctx.document.instances.get(*index))
                .map(|instance| Value::String(instance.settings_id.clone()))
                .collect::<Vec<_>>();
            let visible_ids = visible_sorted
                .iter()
                .filter_map(|index| ctx.document.instances.get(*index))
                .map(|instance| Value::String(instance.settings_id.clone()))
                .collect::<Vec<_>>();
            insert_top_field(&mut response, mode, "rootIds", Value::Array(root_ids));
            insert_top_field(&mut response, mode, "matchIds", Value::Array(match_ids));
            insert_top_field(&mut response, mode, "truncated", Value::Bool(truncated));
            insert_top_field(&mut response, mode, "visibleIds", Value::Array(visible_ids));
            insert_top_field(&mut response, mode, "nodes", Value::Array(nodes));
        }
        "instance" => {
            let Some(index) = bytecode_batch_instance_index(ctx.document, ctx.service, op, false)?
            else {
                insert_top_field(&mut response, mode, "found", Value::Bool(false));
                return Ok(Value::Object(response));
            };
            ctx.fill(&[index], mode, fields.as_ref())?;
            let node = bytecode_project_explorer_node_json(ctx, index, true, mode, fields.as_ref());
            if let Some(node) = node.as_object() {
                response.extend(node.clone());
            }
        }
        "find" => {
            let query = InstanceQuery {
                name: op.name.clone(),
                class_name: op.class_name.clone(),
                parent_settings_id: op.parent_settings_id.clone(),
                tag: op.tag.clone(),
                properties: parse_property_predicates(&op.properties)?,
                attributes: parse_property_predicates(&op.attributes)?,
            };
            let limit = op.limit.unwrap_or(20);
            let all = (0..ctx.document.instances.len()).collect::<Vec<_>>();
            let mut match_indices = Vec::new();
            let compared = explorer_search_value_names(&[], query.value_names());
            visit_rows(
                ctx.document,
                ctx.rows.as_deref(),
                &all,
                (!compared.is_empty())
                    .then_some(|name: &str| explorer_search_reads(&compared, name)),
                |document, index| {
                    if instance_api::matches_query(document, &document.instances[index], &query) {
                        match_indices.push(index);
                    }
                    true
                },
            )?;
            let truncated = limit > 0 && match_indices.len() > limit;
            if limit > 0 {
                match_indices.truncate(limit);
            }
            ctx.fill(&match_indices, mode, fields.as_ref())?;
            let projection = ctx.global_projection(mode, fields.as_ref());
            let matches = match_indices
                .into_iter()
                .map(|index| projection.node(index, false))
                .collect::<Vec<_>>();
            insert_top_field(&mut response, mode, "matches", Value::Array(matches));
            insert_top_field(&mut response, mode, "truncated", Value::Bool(truncated));
        }
        _ => unreachable!("normalized batch op is exhaustive"),
    }

    Ok(Value::Object(response))
}

fn count_settings_descendants(children_by_parent: &[Vec<usize>], root_index: usize) -> usize {
    let mut count = 0usize;
    let mut stack = children_by_parent
        .get(root_index)
        .cloned()
        .unwrap_or_default();
    while let Some(index) = stack.pop() {
        count += 1;
        if let Some(children) = children_by_parent.get(index) {
            stack.extend(children.iter().copied());
        }
    }
    count
}

pub(crate) struct BytecodeNodeProjection<'a> {
    pub document: &'a SettingsBytecode,
    pub children_by_parent: &'a [Vec<usize>],
    pub path_segments_by_index: &'a [Option<Vec<String>>],
    pub path_ordinals_by_index: &'a [Option<Vec<usize>>],
    pub canonical_settings_ids_by_index: &'a [Option<String>],
    pub source_paths_by_index: &'a [Option<PathBuf>],
    pub mode: OutputMode,
    pub fields: Option<&'a HashSet<String>>,
}

impl BytecodeNodeProjection<'_> {
    pub fn node(&self, index: usize, include_children: bool) -> Value {
        let instance = &self.document.instances[index];
        let mut node = Map::new();

        if should_include_node_field(self.mode, self.fields, "settingsId") {
            node.insert(
                node_output_key(self.mode, "settingsId").to_string(),
                Value::String(instance.settings_id.clone()),
            );
        }
        if should_include_node_field(self.mode, self.fields, "index") {
            node.insert(
                node_output_key(self.mode, "index").to_string(),
                json!(index as u64),
            );
        }
        if should_include_node_field(self.mode, self.fields, "name") {
            node.insert(
                node_output_key(self.mode, "name").to_string(),
                Value::String(instance.name.clone()),
            );
        }
        if should_include_node_field(self.mode, self.fields, "className") {
            node.insert(
                node_output_key(self.mode, "className").to_string(),
                Value::String(instance.class_name.clone()),
            );
        }
        if should_include_node_field(self.mode, self.fields, "parentId")
            && let Some(parent_id) = instance.parent_index.and_then(|parent_index| {
                self.document
                    .instances
                    .get(parent_index)
                    .map(|parent| parent.settings_id.clone())
            })
        {
            node.insert(
                node_output_key(self.mode, "parentId").to_string(),
                Value::String(parent_id),
            );
        }
        if should_include_node_field(self.mode, self.fields, "parentIndex") {
            node.insert(
                node_output_key(self.mode, "parentIndex").to_string(),
                instance
                    .parent_index
                    .map_or(Value::Null, |parent_index| json!(parent_index as u64)),
            );
        }

        let children = self
            .children_by_parent
            .get(index)
            .map_or(&[][..], Vec::as_slice);
        if should_include_node_field(self.mode, self.fields, "childCount") {
            node.insert(
                node_output_key(self.mode, "childCount").to_string(),
                json!(children.len() as u64),
            );
        }
        if should_include_node_field(self.mode, self.fields, "hasPackageLink") {
            node.insert(
                node_output_key(self.mode, "hasPackageLink").to_string(),
                Value::Bool(has_direct_package_link_child(
                    self.document,
                    self.children_by_parent,
                    index,
                )),
            );
        }
        if include_children
            && !children.is_empty()
            && should_include_node_field(self.mode, self.fields, "children")
        {
            node.insert(
                node_output_key(self.mode, "children").to_string(),
                Value::Array(
                    children
                        .iter()
                        .filter_map(|child_index| {
                            self.document
                                .instances
                                .get(*child_index)
                                .map(|child| Value::String(child.settings_id.clone()))
                        })
                        .collect(),
                ),
            );
        }
        let mut path_rendered_inline = false;
        if should_include_node_field(self.mode, self.fields, "pathSegments")
            && let Some(Some(path_segments)) = self.path_segments_by_index.get(index)
        {
            let ordinals = self
                .path_ordinals_by_index
                .get(index)
                .and_then(|ordinals| ordinals.as_deref());
            // Machine consumers (--output-mode json) keep the two arrays.
            let inline = if self.mode.uses_short_keys() || !crate::app::output::global_json_output()
            {
                compact_path_string(path_segments, ordinals)
            } else {
                None
            };
            match inline {
                Some(path) => {
                    path_rendered_inline = true;
                    node.insert("path".to_string(), Value::String(path));
                }
                None => {
                    node.insert(
                        node_output_key(self.mode, "pathSegments").to_string(),
                        Value::Array(
                            path_segments
                                .iter()
                                .map(|segment| Value::String(segment.clone()))
                                .collect(),
                        ),
                    );
                }
            }
        }
        if !path_rendered_inline
            && should_include_node_field(self.mode, self.fields, "pathOrdinals")
            && let Some(Some(path_ordinals)) = self.path_ordinals_by_index.get(index)
        {
            node.insert(
                node_output_key(self.mode, "pathOrdinals").to_string(),
                Value::Array(
                    path_ordinals
                        .iter()
                        .map(|ordinal| json!(*ordinal as u64))
                        .collect(),
                ),
            );
        }
        if should_include_node_field(self.mode, self.fields, "sourcePath")
            && let Some(Some(source_path)) = self.source_paths_by_index.get(index)
        {
            node.insert(
                node_output_key(self.mode, "sourcePath").to_string(),
                Value::String(source_path.to_string_lossy().into_owned()),
            );
        }
        if let Some(properties) = self.properties(index) {
            node.insert(
                node_output_key(self.mode, "properties").to_string(),
                properties,
            );
        }
        if let Some(attributes) = self.attributes(index) {
            node.insert(
                node_output_key(self.mode, "attributes").to_string(),
                attributes,
            );
        }

        Value::Object(node)
    }

    /// The properties of one instance that the mode and the requested fields
    /// show, with references resolved to paths; `None` when none are shown.
    pub fn shows_all_properties(&self) -> bool {
        requested_field(self.fields, "properties", node_field_aliases("properties"))
    }

    pub fn properties(&self, index: usize) -> Option<Value> {
        let instance = &self.document.instances[index];
        let mut properties = filtered_record(
            &instance.properties,
            self.fields,
            matches!(self.mode, OutputMode::Full),
            false,
            Some(&instance.class_name),
        );
        if requested_property_field(self.fields, "Source")
            && let Some(Some(source_path)) = self.source_paths_by_index.get(index)
            && let Ok(source) = fs::read_to_string(source_path)
        {
            properties
                .get_or_insert_with(|| Value::Object(Map::new()))
                .as_object_mut()
                .expect("filtered records are objects")
                .insert("Source".to_string(), Value::String(source));
        }
        if let Some(Value::Object(properties)) = properties.as_mut() {
            super::stabilize_reference_output(
                self.document,
                self.path_segments_by_index,
                self.path_ordinals_by_index,
                self.canonical_settings_ids_by_index,
                properties,
            );
            // Text output leaves out what nobody reads by default. `-o full`
            // with the properties asked for shows every stored field, and so
            // does naming one.
            let everything = matches!(self.mode, OutputMode::Full)
                && requested_field(self.fields, "properties", node_field_aliases("properties"));
            if !everything && !crate::app::output::global_json_output() {
                properties.retain(|name, value| {
                    !hidden_by_default(name, value) || requested_property_field(self.fields, name)
                });
            }
        }
        properties
    }

    /// The attributes of one instance that the mode and the requested fields
    /// show, with references resolved to paths; `None` when none are shown.
    pub fn attributes(&self, index: usize) -> Option<Value> {
        let mut attributes = filtered_record(
            &self.document.instances[index].attributes,
            self.fields,
            matches!(self.mode, OutputMode::Full),
            true,
            None,
        );
        if let Some(Value::Object(attributes)) = attributes.as_mut() {
            super::stabilize_reference_output(
                self.document,
                self.path_segments_by_index,
                self.path_ordinals_by_index,
                self.canonical_settings_ids_by_index,
                attributes,
            );
        }
        attributes
    }
}

impl BytecodeNodeProjection<'_> {
    pub fn search_node(&self, index: usize, visible_indices: &HashSet<usize>) -> Value {
        let mut node = self.node(index, false);
        let Some(map) = node.as_object_mut() else {
            return node;
        };
        let visible_children = self
            .children_by_parent
            .get(index)
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .filter(|child_index| visible_indices.contains(child_index))
            .filter_map(|child_index| {
                self.document
                    .instances
                    .get(*child_index)
                    .map(|child| Value::String(child.settings_id.clone()))
            })
            .collect::<Vec<_>>();
        if !visible_children.is_empty()
            && should_include_node_field(self.mode, self.fields, "children")
        {
            map.insert(
                node_output_key(self.mode, "children").to_string(),
                Value::Array(visible_children),
            );
        }
        node
    }
}

pub(crate) fn explorer_search_groups(query: &str) -> Vec<Vec<String>> {
    let mut groups = vec![Vec::new()];
    for token in query.split_whitespace() {
        if token.eq_ignore_ascii_case("or") {
            groups.push(Vec::new());
        } else if !token.eq_ignore_ascii_case("and") {
            let trimmed = token.trim_matches(|c| c == '(' || c == ')');
            if !trimmed.is_empty() {
                groups
                    .last_mut()
                    .expect("search groups starts with one group")
                    .push(trimmed.to_string());
            }
        }
    }
    groups
        .into_iter()
        .filter(|group| !group.is_empty())
        .collect()
}

pub(crate) fn explorer_search_instance_matches(
    document: &SettingsBytecode,
    path_segments_by_index: &[Option<Vec<String>>],
    index: usize,
    groups: &[Vec<String>],
) -> bool {
    groups.iter().any(|group| {
        let mut token_index = 0usize;
        while token_index < group.len() {
            let token = &group[token_index];
            let next = group.get(token_index + 1).map(String::as_str);
            let next_value = group.get(token_index + 2).map_or("", String::as_str);
            if let Some(operator) = next.filter(|next| SEARCH_OPERATORS.contains(next)) {
                if !explorer_search_property_matches(document, index, token, operator, next_value) {
                    return false;
                }
                token_index += 3;
                continue;
            }
            if !explorer_search_token_matches(document, path_segments_by_index, index, token) {
                return false;
            }
            token_index += 1;
        }
        true
    })
}

/// What a search token compares a property by, in the order a token is
/// split at them.
const SEARCH_OPERATORS: [&str; 8] = ["==", "!=", "~=", "<=", ">=", "=", "<", ">"];

/// The compacted names Studio saves the property `name` of a class under
/// instead of its own.
fn explorer_saved_names(name: &str) -> &'static [String] {
    static SAVED: LazyLock<HashMap<String, Vec<String>>> = LazyLock::new(|| {
        let mut saved = HashMap::<_, Vec<_>>::new();
        let classes = rbx_reflection_database::get().map(|database| database.classes.values());
        for property in (classes.into_iter().flatten()).flat_map(|class| class.properties.values())
        {
            if let rbx_reflection::PropertyKind::Canonical {
                serialization: rbx_reflection::PropertySerialization::Migrate(migration),
            } = &property.kind
            {
                let names = migration.new_property_names().iter();
                let held = saved.entry(explorer_search_compact(property.name));
                (held.or_default()).extend(names.map(|name| explorer_search_compact(name)));
            }
        }
        saved
    });
    SAVED.get(name).map_or(&[], Vec::as_slice)
}

/// The compacted names a search reads stored values of: the properties and
/// attributes its groups compare, with `tags` for a tag, and those in `named`,
/// each also as Studio saves it.
pub(crate) fn explorer_search_value_names<'a>(
    groups: &[Vec<String>],
    named: impl IntoIterator<Item = &'a str>,
) -> HashSet<String> {
    let mut names = (named.into_iter().map(explorer_search_compact)).collect::<HashSet<_>>();
    for group in groups {
        let mut index = 0;
        while index < group.len() {
            let token = group[index].as_str();
            if (group.get(index + 1)).is_some_and(|next| SEARCH_OPERATORS.contains(&next.as_str()))
            {
                names.insert(explorer_search_compact(token));
                index += 3;
                continue;
            }
            index += 1;
            match token.split_once(':') {
                Some((prefix, _)) if prefix.eq_ignore_ascii_case("is") => {}
                Some((prefix, _)) if prefix.eq_ignore_ascii_case("tag") => {
                    names.insert("tags".to_string());
                }
                _ => {
                    let compared =
                        (SEARCH_OPERATORS.iter()).find_map(|operator| token.split_once(operator));
                    names.extend(compared.map(|(name, _)| explorer_search_compact(name)));
                }
            }
        }
    }
    let saved = names.iter().flat_map(|name| explorer_saved_names(name));
    let saved = saved.cloned().collect::<Vec<_>>();
    names.extend(saved);
    names
}

/// Whether a search that compares the properties `names` reads the stored
/// property `name`: one of those, or the attributes.
pub(crate) fn explorer_search_reads(names: &HashSet<String>, name: &str) -> bool {
    name == "Attributes" || names.contains(&explorer_search_compact(name))
}

fn explorer_search_token_matches(
    document: &SettingsBytecode,
    path_segments_by_index: &[Option<Vec<String>>],
    index: usize,
    token: &str,
) -> bool {
    if let Some((prefix, value)) = token.split_once(':') {
        if prefix.eq_ignore_ascii_case("is") {
            return explorer_search_compact(&document.instances[index].class_name)
                == explorer_search_compact(value);
        }
        if prefix.eq_ignore_ascii_case("tag") {
            return explorer_search_tags(&document.instances[index])
                .iter()
                .any(|tag| tag.contains(&explorer_search_compact(value)));
        }
    }
    for operator in SEARCH_OPERATORS {
        if let Some((property_name, expected)) = token.split_once(operator) {
            return explorer_search_property_matches(
                document,
                index,
                property_name,
                operator,
                expected,
            );
        }
    }
    if token.contains('.') || token == "*" || token == "**" {
        return explorer_search_path_matches(path_segments_by_index, index, token);
    }
    explorer_search_compact(&document.instances[index].name)
        .contains(&explorer_search_compact(token))
}

fn explorer_search_path_matches(
    path_segments_by_index: &[Option<Vec<String>>],
    index: usize,
    pattern: &str,
) -> bool {
    let Some(Some(path_segments)) = path_segments_by_index.get(index) else {
        return false;
    };
    let path = path_segments
        .iter()
        .map(|segment| explorer_search_compact(segment))
        .collect::<Vec<_>>();
    let parts = pattern
        .split('.')
        .filter(|part| !part.is_empty())
        .map(explorer_search_compact)
        .collect::<Vec<_>>();
    if parts.is_empty() {
        return false;
    }
    fn at(parts: &[String], path: &[String], part_index: usize, path_index: usize) -> bool {
        if part_index == parts.len() {
            return path_index == path.len();
        }
        if parts[part_index] == "**" {
            return true;
        }
        if path_index >= path.len() {
            return false;
        }
        if parts[part_index] == "*" || parts[part_index] == path[path_index] {
            return at(parts, path, part_index + 1, path_index + 1);
        }
        false
    }
    (0..path.len()).any(|start| at(&parts, &path, 0, start))
}

fn explorer_search_property_matches(
    document: &SettingsBytecode,
    index: usize,
    property_name: &str,
    operator: &str,
    expected: &str,
) -> bool {
    let Some(actual) = explorer_search_property_value(document, index, property_name) else {
        return false;
    };
    let actual_text = explorer_search_value_text(&actual);
    let actual_number = actual_text.parse::<f64>().ok();
    let expected_number = expected.parse::<f64>().ok();
    if matches!(operator, "<" | ">" | "<=" | ">=") {
        let (Some(actual_number), Some(expected_number)) = (actual_number, expected_number) else {
            return false;
        };
        return match operator {
            "<" => actual_number < expected_number,
            ">" => actual_number > expected_number,
            "<=" => actual_number <= expected_number,
            _ => actual_number >= expected_number,
        };
    }
    // Text matches by what it holds; a number or a flag is the one given.
    let holds = !actual.is_number()
        && !actual.is_boolean()
        && explorer_search_compact(&actual_text).contains(&explorer_search_compact(expected));
    let is = holds
        || crate::rbx::encode::given_value(expected, false)
            .is_ok_and(|given| is_stored_value(&actual, &given));
    is != matches!(operator, "!=" | "~=")
}

/// What an instance stores of a property named in any case, also where Studio
/// saves it under another name.
pub(crate) fn stored_property<'a>(
    instance: &'a SettingsBytecodeInstance,
    name: &str,
) -> Option<&'a Value> {
    let wanted = explorer_search_compact(name);
    let held = |wanted: &str| {
        let mut properties = instance.properties.iter();
        properties
            .find_map(|(name, value)| (explorer_search_compact(name) == wanted).then_some(value))
    };
    held(&wanted).or_else(|| {
        explorer_saved_names(&wanted)
            .iter()
            .find_map(|name| held(name))
    })
}

fn explorer_search_property_value(
    document: &SettingsBytecode,
    index: usize,
    property_name: &str,
) -> Option<Value> {
    let instance = document.instances.get(index)?;
    let wanted = explorer_search_compact(property_name);
    match wanted.as_str() {
        "name" => return Some(Value::String(instance.name.clone())),
        "classname" | "class" => return Some(Value::String(instance.class_name.clone())),
        "parent" => {
            return Some(
                instance
                    .parent_index
                    .and_then(|parent_index| document.instances.get(parent_index))
                    .map_or(Value::Null, |parent| Value::String(parent.name.clone())),
            );
        }
        _ => {}
    }
    let mut attributes = instance.attributes.iter();
    stored_property(instance, property_name)
        .or_else(|| {
            attributes.find_map(|(name, value)| {
                (explorer_search_compact(name) == wanted).then_some(value)
            })
        })
        .cloned()
        .or_else(|| {
            super::reflected_property_default(&instance.class_name, property_name)
                .map(|(_, value)| value)
        })
}

fn explorer_search_tags(instance: &SettingsBytecodeInstance) -> Vec<String> {
    ["Tags", "tags"]
        .iter()
        .find_map(|name| {
            instance
                .properties
                .get(*name)
                .or_else(|| instance.attributes.get(*name))
        })
        .map(|value| {
            if let Value::Array(values) = value {
                values
                    .iter()
                    .map(explorer_search_value_text)
                    .map(|text| explorer_search_compact(&text))
                    .filter(|text| !text.is_empty())
                    .collect()
            } else {
                let text = explorer_search_compact(&explorer_search_value_text(value));
                if text.is_empty() {
                    Vec::new()
                } else {
                    vec![text]
                }
            }
        })
        .unwrap_or_default()
}

fn explorer_search_value_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(value) => value.to_string(),
        Value::Number(value) => value.to_string(),
        Value::String(value) => value.clone(),
        Value::Object(map) => map.get("name").and_then(Value::as_str).map_or_else(
            || serde_json::to_string(value).unwrap_or_default(),
            str::to_string,
        ),
        Value::Array(_) => serde_json::to_string(value).unwrap_or_default(),
    }
}

fn explorer_search_compact(value: &str) -> String {
    value
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

#[derive(Clone, Copy, PartialEq)]
enum ExplorerViewMode {
    Normal,
    Search,
}

impl ExplorerViewMode {
    fn parse(value: Option<&str>) -> Self {
        match value {
            Some("search") => Self::Search,
            _ => Self::Normal,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Search => "search",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ExplorerFlatRow {
    service_index: usize,
    instance_index: Option<usize>,
    depth: usize,
}

const EXPLORER_ROW_SERVICE: u16 = 1 << 0;
const EXPLORER_ROW_HAS_CHILDREN: u16 = 1 << 1;
const EXPLORER_ROW_HAS_PACKAGE_LINK: u16 = 1 << 2;
const EXPLORER_ROW_EXPANDED: u16 = 1 << 3;
const EXPLORER_ROW_MATCHED: u16 = 1 << 4;
const EXPLORER_ROW_DISABLED: u16 = 1 << 5;
const EXPLORER_ROW_CAN_RENAME: u16 = 1 << 6;
const EXPLORER_ROW_CAN_MOVE: u16 = 1 << 7;
const EXPLORER_ROW_CAN_DELETE: u16 = 1 << 8;

struct ExplorerSearchService {
    visible: Vec<bool>,
    matches: Vec<bool>,
}

struct ExplorerSearchView {
    search_id: u64,
    query: String,
    services: HashMap<String, ExplorerSearchService>,
    match_count: usize,
}

#[derive(Default)]
struct ExplorerServiceState {
    service: String,
    document: Option<SettingsBytecode>,
    children_by_parent: Vec<Vec<usize>>,
    path_segments_by_index: Vec<Option<Vec<String>>>,
    path_ordinals_by_index: Vec<Option<Vec<usize>>>,
    source_paths_by_index: Vec<Option<PathBuf>>,
    settings_files_by_index: Vec<Option<PathBuf>>,
    canonical_settings_ids_by_index: Vec<Option<String>>,
    index_by_settings_id: HashMap<String, usize>,
    root_index: Option<usize>,
    name_search_text: Vec<String>,
}

#[derive(Default)]
struct ExplorerDaemonState {
    project_root: PathBuf,
    src_root: PathBuf,
    services: Vec<String>,
    service_states: HashMap<String, ExplorerServiceState>,
    expanded: HashSet<String>,
    search_collapsed: HashSet<String>,
    search: Option<ExplorerSearchView>,
    normal_rows: Vec<ExplorerFlatRow>,
    search_rows: Vec<ExplorerFlatRow>,
    snapshot_version: u64,
    view_version: u64,
}

impl ExplorerDaemonState {
    fn new(mut args: ExplorerDaemonArgs) -> Result<Self> {
        apply_configured_project_layout(
            &mut args.project.project_root,
            &mut args.project.src_root,
        )?;
        let project_root = args.project.project_root;
        let src_root = absolutize_under(&project_root, &args.project.src_root);
        let services = explorer_daemon_services(&src_root, &args.services)?;
        Ok(Self {
            project_root,
            src_root,
            services,
            ..Default::default()
        })
    }

    fn initialize(&mut self) -> Result<()> {
        let services = self.services.clone();
        self.reload_services(&services)?;
        Ok(())
    }

    fn reload_services(&mut self, services: &[String]) -> Result<()> {
        let loaded = config::try_load_project(None, Some(&self.project_root))?;
        let changed_sources = loaded
            .as_ref()
            .filter(|_| !services.is_empty())
            .map(|loaded| {
                let mut paths = Vec::new();
                for requested in services {
                    if let Some((_, state)) = self
                        .service_states
                        .iter()
                        .find(|(service, _)| service.eq_ignore_ascii_case(requested))
                    {
                        paths.extend(state.settings_files_by_index.iter().flatten().cloned());
                        paths.extend(state.source_paths_by_index.iter().flatten().cloned());
                    }
                    paths.push(
                        loaded
                            .root
                            .join(&loaded.project.source_root)
                            .join(canonical_explorer_service_name(requested)),
                    );
                }
                paths.sort();
                paths.dedup();
                paths
            })
            .unwrap_or_default();
        let projection = loaded
            .as_ref()
            .map(|loaded| config::stage_project_cached(loaded, &changed_sources))
            .transpose()?;
        let active_root = projection
            .as_ref()
            .map_or(self.src_root.as_path(), config::ProjectionStage::root);
        let requested = if services.is_empty() {
            explorer_daemon_services(active_root, &[])?
        } else {
            services.to_vec()
        };
        let mut reload_list = Vec::with_capacity(requested.len());
        for service in requested {
            if is_import_stage_name(&service) {
                continue;
            }
            let canonical = self
                .services
                .iter()
                .find(|existing| existing.eq_ignore_ascii_case(&service))
                .cloned()
                .unwrap_or_else(|| canonical_explorer_service_name(&service));
            if !reload_list
                .iter()
                .any(|existing: &String| existing.eq_ignore_ascii_case(&canonical))
            {
                reload_list.push(canonical);
            }
        }
        let mut loaded_states = Vec::with_capacity(reload_list.len());
        for service in &reload_list {
            match ExplorerServiceState::load(active_root, service) {
                Ok(mut state) => {
                    if let (Some(loaded), Some(projection)) = (loaded.as_ref(), projection.as_ref())
                    {
                        for source in &mut state.source_paths_by_index {
                            let Some(path) = source.as_ref() else {
                                continue;
                            };
                            let Ok(relative) = path.strip_prefix(projection.root()) else {
                                *source = None;
                                continue;
                            };
                            *source = config::staged_path_to_project_source(loaded, relative)
                                .ok()
                                .flatten();
                        }
                        for settings_file in &mut state.settings_files_by_index {
                            let Some(path) = settings_file.as_ref() else {
                                continue;
                            };
                            let Ok(relative) = path.strip_prefix(projection.root()) else {
                                *settings_file = None;
                                continue;
                            };
                            *settings_file =
                                config::project_staged_path_to_source(loaded, relative).ok();
                        }
                        if let Some(document) = state.document.as_ref() {
                            for (index, instance) in document.instances.iter().enumerate() {
                                if let Some((settings_file, settings_id)) =
                                    projection.canonical_identity(&instance.settings_id)
                                {
                                    state.settings_files_by_index[index] =
                                        Some(settings_file.to_path_buf());
                                    state.canonical_settings_ids_by_index[index] =
                                        Some(settings_id.to_string());
                                }
                            }
                        }
                    }
                    loaded_states.push((service.clone(), state));
                }
                Err(error) => {
                    bail!(
                        "Could not load {service}: {error:#}. Repair the store and refresh Explorer."
                    );
                }
            }
        }
        // Publish a complete reload only. A damaged store must not look empty
        // or leave rows built from a mixture of old and partially loaded data.
        for (service, state) in loaded_states {
            if !self
                .services
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&service))
            {
                self.services.push(service.clone());
            }
            self.service_states.insert(service, state);
        }
        self.sort_services();
        self.snapshot_version += 1;
        self.view_version += 1;
        if let Some(search) = self.search.take() {
            self.search = Some(self.build_search_view(search.search_id, &search.query));
        }
        self.rebuild_rows(ExplorerViewMode::Normal);
        if self.search.is_some() {
            self.rebuild_rows(ExplorerViewMode::Search);
        } else {
            self.search_rows.clear();
        }
        Ok(())
    }

    fn sort_services(&mut self) {
        self.services
            .retain(|service| !is_import_stage_name(service));
        self.service_states
            .retain(|service, _| !is_import_stage_name(service));
        self.services
            .sort_by(|a, b| explorer_compare_nodes(a, a, b, b));
        let mut seen = HashSet::new();
        self.services
            .retain(|service| seen.insert(service.to_ascii_lowercase()));
    }

    fn total_rows(&self, mode: ExplorerViewMode) -> usize {
        self.rows(mode).len()
    }

    fn rows_window(
        &self,
        request_id: u64,
        mode: ExplorerViewMode,
        start: usize,
        count: usize,
    ) -> Value {
        let started = Instant::now();
        let flat_rows = self.rows(mode);
        let total_rows = flat_rows.len();
        let safe_start = start.min(total_rows);
        let safe_end = safe_start.saturating_add(count).min(total_rows);
        let mut window = Vec::with_capacity(safe_end - safe_start);
        for row in &flat_rows[safe_start..safe_end] {
            let Some(service) = self.services.get(row.service_index) else {
                continue;
            };
            let state = self.service_states.get(service);
            if let (Some(state), Some(instance_index)) = (state, row.instance_index) {
                self.push_instance_row(&mut window, state, instance_index, row.depth, mode);
            } else {
                self.push_service_row(&mut window, service, state, row.depth, mode);
            }
        }
        let match_count = if mode == ExplorerViewMode::Search {
            self.search
                .as_ref()
                .map(|search| search.match_count)
                .unwrap_or_default()
        } else {
            0
        };
        json!({
            "type": "rowsWindow",
            "requestId": request_id,
            "snapshotVersion": self.snapshot_version,
            "viewVersion": self.view_version,
            "mode": mode.as_str(),
            "start": safe_start,
            "totalRows": total_rows,
            "rows": window,
            "matchCount": match_count,
            "metrics": {
                "backendMs": elapsed_ms(started),
                "rowCount": window.len(),
            },
        })
    }

    fn expand(&mut self, node_id: &str, mode: ExplorerViewMode) {
        self.set_expanded(node_id, mode, true);
    }

    fn collapse(&mut self, node_id: &str, mode: ExplorerViewMode) {
        self.set_expanded(node_id, mode, false);
    }

    fn set_expanded(&mut self, node_id: &str, mode: ExplorerViewMode, expanded: bool) {
        let changed = match (mode, expanded) {
            (ExplorerViewMode::Search, true) => self.search_collapsed.remove(node_id),
            (ExplorerViewMode::Search, false) => self.search_collapsed.insert(node_id.to_string()),
            (ExplorerViewMode::Normal, true) => self.expanded.insert(node_id.to_string()),
            (ExplorerViewMode::Normal, false) => self.expanded.remove(node_id),
        };
        if !changed {
            return;
        }
        if let Some(position) = self.row_index(mode, node_id) {
            let row = &self.rows(mode)[position];
            let (service_index, instance_index, depth) =
                (row.service_index, row.instance_index, row.depth);
            let end = self.rows(mode)[position + 1..]
                .iter()
                .position(|next| next.depth <= depth)
                .map_or(self.rows(mode).len(), |offset| position + 1 + offset);
            let mut children = Vec::new();
            if expanded
                && let Some(state) = self
                    .services
                    .get(service_index)
                    .and_then(|service| self.service_states.get(service))
                && let Some(parent) = instance_index.or(state.root_index)
            {
                self.collect_instance_rows(
                    state,
                    service_index,
                    parent,
                    depth + 1,
                    mode,
                    &mut children,
                );
            }
            let rows = match mode {
                ExplorerViewMode::Normal => &mut self.normal_rows,
                ExplorerViewMode::Search => &mut self.search_rows,
            };
            rows.splice(position + 1..end, children);
        }
        self.view_version += 1;
    }

    fn clear_search(&mut self) {
        self.search = None;
        self.search_collapsed.clear();
        self.search_rows.clear();
        self.view_version += 1;
    }

    fn start_search(&mut self, request_id: u64, search_id: u64, query: &str) -> Value {
        let started = Instant::now();
        self.search = Some(self.build_search_view(search_id, query));
        self.search_collapsed.clear();
        self.rebuild_rows(ExplorerViewMode::Search);
        self.view_version += 1;
        let match_count = self.search.as_ref().map_or(0, |search| search.match_count);
        json!({
            "type": "searchStatus",
            "requestId": request_id,
            "searchId": search_id,
            "state": "complete",
            "loaded": self.services.len(),
            "total": self.services.len(),
            "matchCount": match_count,
            "metrics": {
                "backendMs": elapsed_ms(started),
            },
        })
    }

    fn build_search_view(&self, search_id: u64, query: &str) -> ExplorerSearchView {
        let groups = explorer_search_groups(query);
        let fast_name_groups = explorer_search_fast_name_groups(&groups);
        let mut services = HashMap::new();
        let mut match_count = 0;
        if !groups.is_empty() {
            for service in &self.services {
                let Some(state) = self.service_states.get(service) else {
                    continue;
                };
                let Some(document) = state.document.as_ref() else {
                    continue;
                };
                let mut visible = vec![false; document.instances.len()];
                let mut matches_by_index = vec![false; document.instances.len()];
                for (index, match_entry) in matches_by_index.iter_mut().enumerate() {
                    let matches = if let Some(fast_groups) = fast_name_groups.as_ref() {
                        explorer_search_fast_name_matches(
                            state.name_search_text.get(index).map_or("", String::as_str),
                            fast_groups,
                        )
                    } else {
                        explorer_search_instance_matches(
                            document,
                            &state.path_segments_by_index,
                            index,
                            &groups,
                        )
                    };
                    if !matches {
                        continue;
                    }
                    *match_entry = true;
                    match_count += 1;
                    let mut current = Some(index);
                    while let Some(ancestor_index) = current {
                        if visible[ancestor_index] {
                            break;
                        }
                        visible[ancestor_index] = true;
                        current = document.instances[ancestor_index].parent_index;
                    }
                }
                if matches_by_index.iter().any(|matches| *matches) {
                    services.insert(
                        service.clone(),
                        ExplorerSearchService {
                            visible,
                            matches: matches_by_index,
                        },
                    );
                }
            }
        }
        ExplorerSearchView {
            search_id,
            query: query.to_string(),
            services,
            match_count,
        }
    }

    fn details(&self, request_id: u64, node_id: &str) -> Value {
        if let Some(service) = node_id.strip_prefix("service:") {
            let Some(state) = self.service_states.get(service) else {
                return explorer_error(request_id, "not_found", "Service not found");
            };
            if state.root_index.is_none() {
                return json!({
                    "type": "details",
                    "requestId": request_id,
                    "snapshotVersion": self.snapshot_version,
                    "details": {
                        "id": node_id,
                        "settingsFile": service_settings_path(&self.src_root.join(service)),
                        "kind": "service",
                        "service": service,
                        "name": service,
                        "className": service,
                        "parentId": Value::Null,
                        "pathSegments": [service],
                        "pathOrdinals": [1],
                        "childCount": 0,
                        "properties": {},
                        "attributes": {},
                    },
                });
            }
        }
        let Some((service, index)) = self.resolve_node_index(node_id) else {
            return explorer_error(request_id, "not_found", "Node not found");
        };
        let Some(state) = self.service_states.get(&service) else {
            return explorer_error(request_id, "not_found", "Service not found");
        };
        let Some(document) = state.document.as_ref() else {
            return explorer_error(request_id, "not_found", "Service settings are not loaded");
        };
        let Some(instance) = document.instances.get(index) else {
            return explorer_error(request_id, "not_found", "Instance not found");
        };
        let parent_id = explorer_parent_tree_id(&service, document, state.root_index, index);
        let path_segments = state
            .path_segments_by_index
            .get(index)
            .and_then(std::clone::Clone::clone)
            .unwrap_or_else(|| vec![instance.name.clone()]);
        let path_ordinals = state
            .path_ordinals_by_index
            .get(index)
            .and_then(std::clone::Clone::clone)
            .unwrap_or_default();
        let source_path = state
            .source_paths_by_index
            .get(index)
            .and_then(|path| path.as_ref())
            .map(|path| path.to_string_lossy().into_owned());
        let settings_file = state
            .settings_files_by_index
            .get(index)
            .and_then(|path| path.as_ref())
            .map(|path| path.to_string_lossy().into_owned());
        let settings_id = state
            .canonical_settings_ids_by_index
            .get(index)
            .and_then(|settings_id| settings_id.as_deref())
            .unwrap_or(&instance.settings_id);
        json!({
            "type": "details",
            "requestId": request_id,
            "snapshotVersion": self.snapshot_version,
            "nodeId": node_id,
            "details": {
                "id": node_id,
                "settingsId": settings_id,
                "settingsFile": settings_file,
                "index": index,
                "kind": if Some(index) == state.root_index { "service" } else { "instance" },
                "service": service,
                "name": instance.name,
                "className": instance.class_name,
                "parentId": parent_id,
                "pathSegments": path_segments,
                "pathOrdinals": path_ordinals,
                "sourcePath": source_path,
                "properties": instance.properties,
                "attributes": instance.attributes,
            },
        })
    }

    fn resolve_node_index(&self, node_id: &str) -> Option<(String, usize)> {
        if let Some(service) = node_id.strip_prefix("service:") {
            let state = self.service_states.get(service)?;
            return state.root_index.map(|index| (service.to_string(), index));
        }
        let (service, settings_id) = node_id.split_once(':')?;
        let state = self.service_states.get(service)?;
        state
            .index_by_settings_id
            .get(settings_id)
            .copied()
            .map(|index| (service.to_string(), index))
    }

    fn rows(&self, mode: ExplorerViewMode) -> &[ExplorerFlatRow] {
        match mode {
            ExplorerViewMode::Normal => &self.normal_rows,
            ExplorerViewMode::Search => &self.search_rows,
        }
    }

    fn rebuild_rows(&mut self, mode: ExplorerViewMode) {
        let rows = self.build_rows(mode);
        match mode {
            ExplorerViewMode::Normal => self.normal_rows = rows,
            ExplorerViewMode::Search => self.search_rows = rows,
        }
    }

    fn build_rows(&self, mode: ExplorerViewMode) -> Vec<ExplorerFlatRow> {
        let mut rows = Vec::new();
        for (service_index, service) in self.services.iter().enumerate() {
            let state = self.service_states.get(service);
            if mode == ExplorerViewMode::Search
                && !self
                    .search
                    .as_ref()
                    .is_some_and(|search| search.services.contains_key(service))
            {
                continue;
            }
            rows.push(ExplorerFlatRow {
                service_index,
                instance_index: None,
                depth: 0,
            });
            let service_id = explorer_service_tree_id(service);
            let expanded = match mode {
                ExplorerViewMode::Search => !self.search_collapsed.contains(&service_id),
                ExplorerViewMode::Normal => self.expanded.contains(&service_id),
            };
            if expanded
                && let Some(state) = state
                && let Some(root_index) = state.root_index
            {
                self.collect_instance_rows(state, service_index, root_index, 1, mode, &mut rows);
            }
        }
        rows
    }

    fn collect_instance_rows(
        &self,
        state: &ExplorerServiceState,
        service_index: usize,
        parent_index: usize,
        depth: usize,
        mode: ExplorerViewMode,
        rows: &mut Vec<ExplorerFlatRow>,
    ) {
        let children = state
            .children_by_parent
            .get(parent_index)
            .map_or(&[][..], Vec::as_slice);
        for child_index in children {
            if mode == ExplorerViewMode::Search
                && !self.search_contains(&state.service, *child_index)
            {
                continue;
            }
            rows.push(ExplorerFlatRow {
                service_index,
                instance_index: Some(*child_index),
                depth,
            });
            let node_id = state
                .document
                .as_ref()
                .and_then(|document| document.instances.get(*child_index))
                .map(|instance| explorer_instance_tree_id(&state.service, &instance.settings_id));
            let is_open = match (mode, node_id.as_deref()) {
                (ExplorerViewMode::Search, Some(node_id)) => {
                    !self.search_collapsed.contains(node_id)
                }
                (ExplorerViewMode::Normal, Some(node_id)) => self.expanded.contains(node_id),
                _ => false,
            };
            if is_open {
                self.collect_instance_rows(
                    state,
                    service_index,
                    *child_index,
                    depth + 1,
                    mode,
                    rows,
                );
            }
        }
    }

    fn search_match(&self, request_id: u64, current_id: Option<&str>, delta: i64) -> Value {
        let current_index =
            current_id.and_then(|node_id| self.row_index(ExplorerViewMode::Search, node_id));
        let target = if delta < 0 {
            self.search_rows
                .iter()
                .enumerate()
                .take(current_index.unwrap_or(self.search_rows.len()))
                .rev()
                .find(|(_, row)| self.flat_row_matches(row))
                .or_else(|| {
                    self.search_rows
                        .iter()
                        .enumerate()
                        .rev()
                        .find(|(_, row)| self.flat_row_matches(row))
                })
        } else {
            self.search_rows
                .iter()
                .enumerate()
                .skip(current_index.map_or(0, |index| index + 1))
                .find(|(_, row)| self.flat_row_matches(row))
                .or_else(|| {
                    self.search_rows
                        .iter()
                        .enumerate()
                        .find(|(_, row)| self.flat_row_matches(row))
                })
        };
        let (row_index, node_id) = target
            .and_then(|(index, row)| self.flat_row_id(row).map(|node_id| (index, node_id)))
            .map_or((Value::Null, Value::Null), |(index, node_id)| {
                (json!(index), json!(node_id))
            });
        json!({
            "type": "searchMatch",
            "requestId": request_id,
            "rowIndex": row_index,
            "nodeId": node_id,
        })
    }

    fn flat_row_matches(&self, row: &ExplorerFlatRow) -> bool {
        let Some(service) = self.services.get(row.service_index) else {
            return false;
        };
        let Some(search_service) = self
            .search
            .as_ref()
            .and_then(|search| search.services.get(service))
        else {
            return false;
        };
        let index = row.instance_index.or_else(|| {
            self.service_states
                .get(service)
                .and_then(|state| state.root_index)
        });
        index
            .and_then(|index| search_service.matches.get(index))
            .copied()
            .unwrap_or(false)
    }

    fn flat_row_id(&self, row: &ExplorerFlatRow) -> Option<String> {
        let service = self.services.get(row.service_index)?;
        let Some(index) = row.instance_index else {
            return Some(explorer_service_tree_id(service));
        };
        self.service_states
            .get(service)?
            .document
            .as_ref()?
            .instances
            .get(index)
            .map(|instance| explorer_instance_tree_id(service, &instance.settings_id))
    }

    fn row_index(&self, mode: ExplorerViewMode, node_id: &str) -> Option<usize> {
        let (service, instance_index) = if let Some(service) = node_id.strip_prefix("service:") {
            (service, None)
        } else {
            let (service, index) = self.resolve_node_index(node_id)?;
            return self.rows(mode).iter().position(|row| {
                row.instance_index == Some(index)
                    && self
                        .services
                        .get(row.service_index)
                        .is_some_and(|name| name == &service)
            });
        };
        self.rows(mode).iter().position(|row| {
            row.instance_index == instance_index
                && self
                    .services
                    .get(row.service_index)
                    .is_some_and(|name| name == service)
        })
    }

    fn push_service_row(
        &self,
        rows: &mut Vec<Value>,
        service: &str,
        state: Option<&ExplorerServiceState>,
        depth: usize,
        mode: ExplorerViewMode,
    ) {
        let id = explorer_service_tree_id(service);
        let (index, child_count, matched) = if let Some(state) = state {
            let root_index = state.root_index;
            let child_count = root_index.map_or(0, |root_index| {
                self.visible_child_count(state, root_index, mode)
            });
            let matched = self
                .search
                .as_ref()
                .and_then(|search| search.services.get(service))
                .zip(root_index)
                .is_some_and(|(search_service, root_index)| {
                    search_service
                        .matches
                        .get(root_index)
                        .copied()
                        .unwrap_or(false)
                });
            (root_index, child_count, matched)
        } else {
            (None, 0, false)
        };
        let expanded = match mode {
            ExplorerViewMode::Search => child_count > 0 && !self.search_collapsed.contains(&id),
            ExplorerViewMode::Normal => child_count > 0 && self.expanded.contains(&id),
        };
        let mut flags = EXPLORER_ROW_SERVICE | EXPLORER_ROW_CAN_RENAME;
        if child_count > 0 {
            flags |= EXPLORER_ROW_HAS_CHILDREN;
        }
        if expanded {
            flags |= EXPLORER_ROW_EXPANDED;
        }
        if matched {
            flags |= EXPLORER_ROW_MATCHED;
        }
        rows.push(json!([
            id,
            service,
            service,
            service,
            Value::Null,
            depth,
            index,
            flags,
            Value::Null,
        ]));
    }

    fn push_instance_row(
        &self,
        rows: &mut Vec<Value>,
        state: &ExplorerServiceState,
        index: usize,
        depth: usize,
        mode: ExplorerViewMode,
    ) {
        let Some(document) = state.document.as_ref() else {
            return;
        };
        let Some(instance) = document.instances.get(index) else {
            return;
        };
        let id = explorer_instance_tree_id(&state.service, &instance.settings_id);
        let child_count = self.visible_child_count(state, index, mode);
        let expanded = match mode {
            ExplorerViewMode::Search => child_count > 0 && !self.search_collapsed.contains(&id),
            ExplorerViewMode::Normal => child_count > 0 && self.expanded.contains(&id),
        };
        let matched = self
            .search
            .as_ref()
            .and_then(|search| search.services.get(&state.service))
            .and_then(|search_service| search_service.matches.get(index))
            .copied()
            .unwrap_or(false);
        let disabled = matches!(instance.class_name.as_str(), "Script" | "LocalScript")
            && (instance
                .properties
                .get("Enabled")
                .and_then(Value::as_bool)
                .is_some_and(|enabled| !enabled)
                || instance
                    .properties
                    .get("Disabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false));
        let parent_id = explorer_parent_tree_id(&state.service, document, state.root_index, index);
        let has_package_link =
            has_direct_package_link_child(document, &state.children_by_parent, index);
        let is_package_link = instance.class_name == "PackageLink";
        let protected = is_protected_engine_container(document, index);
        let link_path_key = state
            .path_segments_by_index
            .get(index)
            .and_then(|path| path.as_ref())
            .filter(|path| path.len() > 1)
            .map(|path| format!("{}\u{1}{}", path[0], path[1..].join("/")));
        let mut flags = 0;
        if child_count > 0 {
            flags |= EXPLORER_ROW_HAS_CHILDREN;
        }
        if has_package_link {
            flags |= EXPLORER_ROW_HAS_PACKAGE_LINK;
        }
        if expanded {
            flags |= EXPLORER_ROW_EXPANDED;
        }
        if matched {
            flags |= EXPLORER_ROW_MATCHED;
        }
        if disabled {
            flags |= EXPLORER_ROW_DISABLED;
        }
        if !is_package_link {
            flags |= EXPLORER_ROW_CAN_RENAME;
            if !protected {
                flags |= EXPLORER_ROW_CAN_MOVE | EXPLORER_ROW_CAN_DELETE;
            }
        }
        rows.push(json!([
            id,
            state.service,
            instance.name,
            instance.class_name,
            parent_id,
            depth,
            index,
            flags,
            link_path_key,
        ]));
    }

    fn search_contains(&self, service: &str, index: usize) -> bool {
        self.search
            .as_ref()
            .and_then(|search| search.services.get(service))
            .and_then(|search_service| search_service.visible.get(index))
            .copied()
            .unwrap_or(false)
    }

    fn visible_child_count(
        &self,
        state: &ExplorerServiceState,
        index: usize,
        mode: ExplorerViewMode,
    ) -> usize {
        let children = state
            .children_by_parent
            .get(index)
            .map_or(&[][..], Vec::as_slice);
        match mode {
            ExplorerViewMode::Normal => children.len(),
            ExplorerViewMode::Search => children
                .iter()
                .filter(|child_index| self.search_contains(&state.service, **child_index))
                .count(),
        }
    }
}

impl ExplorerServiceState {
    fn empty(service: &str) -> Self {
        Self {
            service: service.to_string(),
            ..Default::default()
        }
    }

    fn load(src_root: &Path, service: &str) -> Result<Self> {
        validate_filesystem_instance_name(service, "service")?;
        let service_dir = src_root.join(service);
        let settings_file = service_settings_path(&service_dir);
        if !settings_file.exists() {
            return Ok(Self::empty(service));
        }
        let document = SettingsBytecode::read_file(&settings_file)?;
        let mut children_by_parent = settings_children_by_parent(&document);
        let lower_names = document
            .instances
            .iter()
            .map(|instance| instance.name.to_lowercase())
            .collect::<Vec<_>>();
        for children in &mut children_by_parent {
            children.sort_unstable_by(|a, b| {
                explorer_compare_ranked(
                    &document.instances[*a].class_name,
                    &lower_names[*a],
                    &document.instances[*b].class_name,
                    &lower_names[*b],
                )
                .then_with(|| a.cmp(b))
            });
        }
        let paths_by_index = build_editor_instance_paths(&document, service);
        let path_segments_by_index = paths_by_index
            .iter()
            .map(|path| path.as_ref().map(|path| path.path_segments.clone()))
            .collect::<Vec<_>>();
        let path_ordinals_by_index = paths_by_index
            .iter()
            .map(|path| path.as_ref().map(|path| path.path_ordinals.clone()))
            .collect::<Vec<_>>();
        let source_paths_by_index =
            build_editor_source_paths_by_index(&document, service, &service_dir);
        let settings_files_by_index = vec![Some(settings_file); document.instances.len()];
        let canonical_settings_ids_by_index = document
            .instances
            .iter()
            .map(|instance| Some(instance.settings_id.clone()))
            .collect();
        let index_by_settings_id = document
            .instances
            .iter()
            .enumerate()
            .map(|(index, instance)| (instance.settings_id.clone(), index))
            .collect::<HashMap<_, _>>();
        let root_index = editor_service_root_index(&document, service);
        let name_search_text = document
            .instances
            .iter()
            .map(|instance| explorer_search_compact(&instance.name))
            .collect();
        Ok(Self {
            service: service.to_string(),
            document: Some(document),
            children_by_parent,
            path_segments_by_index,
            path_ordinals_by_index,
            source_paths_by_index,
            settings_files_by_index,
            canonical_settings_ids_by_index,
            index_by_settings_id,
            root_index,
            name_search_text,
        })
    }
}

pub(crate) fn explorer_daemon_services(
    src_root: &Path,
    requested: &[String],
) -> Result<Vec<String>> {
    let mut services = Vec::new();
    for service in parse_services(requested)? {
        push_explorer_service(&mut services, &service);
    }
    for entry in crate::project::storage::service_directories(src_root)? {
        let service = entry
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        push_explorer_service(&mut services, &service);
    }
    for service in &services {
        validate_filesystem_instance_name(service, "service")?;
    }
    services.sort_by(|a, b| explorer_compare_nodes(a, a, b, b));
    services.dedup();
    Ok(services)
}

fn canonical_explorer_service_name(service: &str) -> String {
    DEFAULT_SYNC_SERVICES
        .iter()
        .find(|candidate| candidate.eq_ignore_ascii_case(service))
        .copied()
        .unwrap_or(service)
        .to_string()
}

fn push_explorer_service(services: &mut Vec<String>, service: &str) {
    if is_import_stage_name(service) {
        return;
    }
    let canonical = canonical_explorer_service_name(service);
    if !services
        .iter()
        .any(|existing| existing.eq_ignore_ascii_case(&canonical))
    {
        services.push(canonical);
    }
}

fn explorer_compare_nodes(
    a_class: &str,
    a_name: &str,
    b_class: &str,
    b_name: &str,
) -> std::cmp::Ordering {
    explorer_compare_ranked(
        a_class,
        &a_name.to_lowercase(),
        b_class,
        &b_name.to_lowercase(),
    )
}

fn explorer_compare_ranked(
    a_class: &str,
    a_name_lower: &str,
    b_class: &str,
    b_name_lower: &str,
) -> std::cmp::Ordering {
    let a_service_order = explorer_service_order(a_class);
    let b_service_order = explorer_service_order(b_class);
    match (a_service_order, b_service_order) {
        (Some(a), Some(b)) => return a.cmp(&b),
        (Some(_), None) => return std::cmp::Ordering::Less,
        (None, Some(_)) => return std::cmp::Ordering::Greater,
        _ => {}
    }
    explorer_class_rank(a_class)
        .cmp(&explorer_class_rank(b_class))
        .then_with(|| a_name_lower.cmp(b_name_lower))
}

fn explorer_class_rank(class_name: &str) -> usize {
    match class_name {
        "PackageLink" => 0,
        "Camera" => 1,
        "Terrain" => 2,
        "Folder" => 3,
        "SpawnLocation" => 4,
        _ => 5,
    }
}

fn explorer_service_tree_id(service: &str) -> String {
    format!("service:{service}")
}

fn explorer_instance_tree_id(service: &str, settings_id: &str) -> String {
    format!("{service}:{settings_id}")
}

fn explorer_parent_tree_id(
    service: &str,
    document: &SettingsBytecode,
    root_index: Option<usize>,
    index: usize,
) -> Value {
    let Some(instance) = document.instances.get(index) else {
        return Value::Null;
    };
    let Some(parent_index) = instance.parent_index else {
        return Value::String(explorer_service_tree_id(service));
    };
    if Some(parent_index) == root_index {
        return Value::String(explorer_service_tree_id(service));
    }
    document.instances.get(parent_index).map_or_else(
        || Value::String(explorer_service_tree_id(service)),
        |parent| Value::String(explorer_instance_tree_id(service, &parent.settings_id)),
    )
}

fn explorer_search_fast_name_groups(groups: &[Vec<String>]) -> Option<Vec<Vec<String>>> {
    if groups.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    for group in groups {
        let mut terms = Vec::new();
        for token in group {
            if token.contains(':')
                || token.contains('.')
                || matches!(token.as_str(), "*" | "**")
                || token
                    .chars()
                    .any(|ch| matches!(ch, '=' | '!' | '<' | '>' | '~'))
            {
                return None;
            }
            terms.push(explorer_search_compact(token));
        }
        if terms.is_empty() {
            return None;
        }
        out.push(terms);
    }
    Some(out)
}

fn explorer_search_fast_name_matches(name: &str, groups: &[Vec<String>]) -> bool {
    groups
        .iter()
        .any(|group| group.iter().all(|term| name.contains(term)))
}

fn explorer_error(request_id: u64, code: &str, message: &str) -> Value {
    json!({
        "type": "error",
        "requestId": request_id,
        "code": code,
        "message": message,
    })
}

fn explorer_request_id(request: &Value) -> u64 {
    request
        .get("requestId")
        .or_else(|| request.get("id"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

fn normalize_explorer_request_type(raw: &str) -> &str {
    match raw {
        "init" => "initialize",
        "rows" => "getRows",
        "exp" => "expand",
        "col" => "collapse",
        "det" => "selectDetails",
        "ss" => "searchStart",
        "sr" => "searchRows",
        "sm" => "searchMatch",
        "cs" => "clearSearch",
        "rl" | "reload" => "reloadServices",
        "rv" | "reveal" => "revealNode",
        "quit" => "shutdown",
        other => other,
    }
}

fn explorer_request_type(request: &Value) -> &str {
    normalize_explorer_request_type(
        request
            .get("type")
            .or_else(|| request.get("command"))
            .or_else(|| request.get("t"))
            .and_then(Value::as_str)
            .unwrap_or(""),
    )
}

fn explorer_str<'a>(request: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| request.get(*key).and_then(Value::as_str))
}

fn explorer_u64(request: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter()
        .find_map(|key| request.get(*key).and_then(Value::as_u64))
}

fn explorer_i64(request: &Value, keys: &[&str]) -> Option<i64> {
    keys.iter()
        .find_map(|key| request.get(*key).and_then(Value::as_i64))
}

fn explorer_array<'a>(request: &'a Value, keys: &[&str]) -> Option<&'a Vec<Value>> {
    keys.iter()
        .find_map(|key| request.get(*key).and_then(Value::as_array))
}

pub(crate) fn watch_parent_and_exit(parent_pid: u32) {
    std::thread::spawn(move || {
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::System::Threading::{
                INFINITE, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
            };
            let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, parent_pid);
            if !handle.is_null() {
                WaitForSingleObject(handle, INFINITE);
                CloseHandle(handle);
            }
            std::process::exit(0);
        }
        #[cfg(not(windows))]
        loop {
            let alive = unsafe { libc::kill(parent_pid as libc::pid_t, 0) } == 0
                || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
            if !alive {
                std::process::exit(0);
            }
            std::thread::sleep(std::time::Duration::from_secs(5));
        }
    });
}

pub(crate) fn explorer_daemon(args: ExplorerDaemonArgs) -> Result<()> {
    if let Some(parent_pid) = args.parent_pid {
        watch_parent_and_exit(parent_pid);
    }
    let mut state = ExplorerDaemonState::new(args)?;
    let stdin = io::stdin();
    let mut stdin = stdin.lock();
    let mut stdout = BufWriter::new(io::stdout());
    let mut line = String::new();
    loop {
        match read_bounded_line(&mut stdin, &mut line, MAX_DAEMON_LINE_BYTES)? {
            BoundedLineRead::Eof => break,
            BoundedLineRead::Line => {}
            BoundedLineRead::TooLong => {
                writeln!(
                    stdout,
                    "{}",
                    serde_json::to_string(&explorer_error(
                        0,
                        "request_too_large",
                        &format!("Explorer request exceeds {MAX_DAEMON_LINE_BYTES} bytes"),
                    ))?
                )?;
                stdout.flush()?;
                continue;
            }
        }
        if line.trim().is_empty() {
            continue;
        }
        let request: Value = match serde_json::from_str(&line) {
            Ok(value) => value,
            Err(error) => {
                writeln!(
                    stdout,
                    "{}",
                    serde_json::to_string(&explorer_error(0, "bad_json", &error.to_string()))?
                )?;
                stdout.flush()?;
                continue;
            }
        };
        let request_id = explorer_request_id(&request);
        let request_type = explorer_request_type(&request);
        let response = match request_type {
            "initialize" => match state.initialize() {
                Ok(()) => json!({
                    "type": "ready",
                    "requestId": request_id,
                    "snapshotVersion": state.snapshot_version,
                    "viewVersion": state.view_version,
                    "totalRows": state.total_rows(ExplorerViewMode::Normal),
                    "projectRoot": state.project_root,
                }),
                Err(error) => explorer_error(request_id, "initialize_failed", &error.to_string()),
            },
            "getRows" => {
                let mode = ExplorerViewMode::parse(explorer_str(&request, &["mode", "m"]));
                let start = explorer_u64(&request, &["start", "a"]).unwrap_or(0) as usize;
                let count = explorer_u64(&request, &["count", "c"])
                    .unwrap_or(80)
                    .min(2500) as usize;
                state.rows_window(request_id, mode, start, count)
            }
            "expand" | "collapse" => {
                let mode = ExplorerViewMode::parse(explorer_str(&request, &["mode", "m"]));
                let start = explorer_u64(&request, &["start", "a"]).unwrap_or(0) as usize;
                let count = explorer_u64(&request, &["count", "c"])
                    .unwrap_or(80)
                    .min(2500) as usize;
                if let Some(node_id) = explorer_str(&request, &["nodeId", "n"]) {
                    if request_type == "expand" {
                        state.expand(node_id, mode);
                    } else {
                        state.collapse(node_id, mode);
                    }
                    state.rows_window(request_id, mode, start, count)
                } else {
                    explorer_error(
                        request_id,
                        "bad_request",
                        &format!("{request_type} requires nodeId"),
                    )
                }
            }
            "selectDetails" => {
                let node_id = explorer_str(&request, &["nodeId", "n"]).unwrap_or("");
                state.details(request_id, node_id)
            }
            "searchStart" => {
                let query = explorer_str(&request, &["query", "q"]).unwrap_or("");
                let search_id = explorer_u64(&request, &["searchId", "sid"]).unwrap_or(request_id);
                state.start_search(request_id, search_id, query)
            }
            "searchRows" => {
                let start = explorer_u64(&request, &["start", "a"]).unwrap_or(0) as usize;
                let count = explorer_u64(&request, &["count", "c"])
                    .unwrap_or(80)
                    .min(25000) as usize;
                state.rows_window(request_id, ExplorerViewMode::Search, start, count)
            }
            "searchMatch" => {
                let node_id = explorer_str(&request, &["nodeId", "n"]);
                let delta = explorer_i64(&request, &["delta", "d"]).unwrap_or(1);
                state.search_match(request_id, node_id, delta)
            }
            "clearSearch" => {
                state.clear_search();
                json!({
                    "type": "ready",
                    "requestId": request_id,
                    "snapshotVersion": state.snapshot_version,
                    "viewVersion": state.view_version,
                    "totalRows": state.total_rows(ExplorerViewMode::Normal),
                })
            }
            "reloadServices" => {
                let services = explorer_array(&request, &["services", "s"])
                    .map(|values| {
                        values
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                match state.reload_services(&services) {
                    Ok(()) => json!({
                        "type": "ready",
                        "requestId": request_id,
                        "snapshotVersion": state.snapshot_version,
                        "viewVersion": state.view_version,
                        "totalRows": state.total_rows(if state.search.is_some() { ExplorerViewMode::Search } else { ExplorerViewMode::Normal }),
                    }),
                    Err(error) => explorer_error(request_id, "reload_failed", &error.to_string()),
                }
            }
            "revealNode" => {
                let revealed_node_id = if let Some(node_id) =
                    explorer_str(&request, &["nodeId", "n"])
                    && let Some((service, index)) = state.resolve_node_index(node_id)
                    && let Some(service_state) = state.service_states.get(&service)
                {
                    let mut current = Some(index);
                    while let Some(current_index) = current {
                        let Some(instance) = service_state
                            .document
                            .as_ref()
                            .and_then(|document| document.instances.get(current_index))
                        else {
                            break;
                        };
                        state
                            .expanded
                            .insert(explorer_instance_tree_id(&service, &instance.settings_id));
                        current = instance.parent_index;
                    }
                    state.expanded.insert(explorer_service_tree_id(&service));
                    state.rebuild_rows(ExplorerViewMode::Normal);
                    state.view_version += 1;
                    Some(node_id.to_string())
                } else {
                    None
                };
                let total_rows = state.total_rows(ExplorerViewMode::Normal);
                let row_index = revealed_node_id
                    .as_deref()
                    .and_then(|node_id| state.row_index(ExplorerViewMode::Normal, node_id));
                json!({
                    "type": "invalidateRows",
                    "requestId": request_id,
                    "snapshotVersion": state.snapshot_version,
                    "viewVersion": state.view_version,
                    "start": 0,
                    "end": total_rows,
                    "totalRows": total_rows,
                    "rowIndex": row_index,
                })
            }
            "cancel" => json!({
                "type": "error",
                "requestId": explorer_u64(&request, &["cancelRequestId", "cid"]).unwrap_or(request_id),
                "code": "cancelled",
                "message": "Request cancelled",
                "stale": true,
            }),
            "shutdown" => {
                writeln!(
                    stdout,
                    "{}",
                    serde_json::to_string(&json!({
                        "type": "ready",
                        "requestId": request_id,
                        "snapshotVersion": state.snapshot_version,
                        "viewVersion": state.view_version,
                        "totalRows": state.total_rows(ExplorerViewMode::Normal),
                    }))?
                )?;
                stdout.flush()?;
                break;
            }
            other => explorer_error(
                request_id,
                "unknown_request",
                &format!("Unknown request: {other}"),
            ),
        };
        writeln!(stdout, "{}", serde_json::to_string(&response)?)?;
        stdout.flush()?;
    }
    Ok(())
}
