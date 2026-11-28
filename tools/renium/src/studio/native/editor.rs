use std::collections::{HashMap, HashSet, VecDeque};
#[cfg(any(windows, target_os = "macos"))]
use std::fs;
use std::io::{self, Write};
#[cfg(any(windows, target_os = "macos"))]
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use ahash::{AHashMap, AHashSet};
use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use rbx_dom_weak::WeakDom as RbxWeakDom;
use rbx_dom_weak::types::{ContentType as RbxContentType, Ref as RbxRef, Variant as RbxVariant};
#[cfg(any(windows, target_os = "macos", test))]
use rbx_reflection::ReflectionDatabase;
use serde_json::{Map, Value, json};

use crate::bytecode::edit::instance_path_parts_key;
#[cfg(any(windows, target_os = "macos"))]
use crate::bytecode::edit::{insert_unique_rbx_path, instance_path_key};
#[cfg(any(windows, target_os = "macos"))]
use crate::cli::PushEditorChangesArgs;
#[cfg(any(windows, target_os = "macos", test))]
use crate::editor::review::is_externally_managed_editor_property;
#[cfg(any(windows, target_os = "macos"))]
use crate::editor::review::{studio_pid_for_bridge, studio_title_for_bridge};
use crate::editor::types::{
    EditorBinaryExport, EditorBinaryExportGroup, EditorBinaryImport,
    EditorBinarySerializationBatch, EditorChangeSet, EditorPropertyChange, EditorSourceChange,
};
#[cfg(any(windows, target_os = "macos", test))]
use crate::rbx::decode::rbx_variant_to_settings_json;
use crate::rbx::decode::{
    NativeOverlayRequest, conditional_ref_overlay_request, fetch_native_overlay_batches,
    merge_native_overlay_items, native_overlay_property_schemas, native_property_filter,
    overlay_property_names_value, rbx_properties_to_native_settings_records,
};
#[cfg(any(windows, target_os = "macos", test))]
use crate::rbx::encode::collect_rbx_subtree_preorder;
use crate::rbx::encode::json_i64;
#[cfg(any(windows, target_os = "macos", test))]
use crate::rbx::encode::json_to_rbx_property_variant;
#[cfg(any(windows, target_os = "macos", test))]
use crate::rbx::encode::rbx_canonical_property_descriptor_for_serialized_name;
#[cfg(any(windows, target_os = "macos", test))]
use crate::rbx::encode::{rbx_model_property_descriptor, rbx_model_top_level_refs};
#[cfg(any(windows, target_os = "macos", test))]
use crate::rbx::model::BytecodeModelExportRefs;
use crate::rbx::model::BytecodeModelImportRefs;
#[cfg(any(windows, target_os = "macos"))]
use crate::rbx::model::RbxPlaceFormat;
#[cfg(any(windows, target_os = "macos"))]
use crate::rbx::model::{RbxPlaceBuild, build_rbx_place};
use crate::roblox::schema::{
    EnumValueNameMap, parse_enum_value_name_map, parse_property_schema_map,
};
use crate::snapshot::export::{log_chunk_fetch_metrics, merge_chunk_fetch_metrics};
use crate::snapshot::import::{
    fetch_script_sources, merge_script_sources, resolve_source_worker_count,
};
use crate::snapshot::types::{
    ExportedSnapshotParts, NativeConditionalOverlayFetch, NativeConditionalOverlayRequest,
    NativeOverlayFetch, NativeOverlayItem, NativeServiceFetch, NativeServiceFinishDependencies,
    NativeServiceFinishInput, NativeSettingsProperty, NativeSettingsValue, ServiceExecutionSpan,
    ServiceExportOutput, SnapshotInstance,
};
use crate::studio::bridge::{
    BridgeChunk, BridgeServer, ChunkFetchMetrics, DEFAULT_EXPORT_CHUNK_SIZE,
    MAX_BRIDGE_CHUNK_BYTES, SourceBatchMap,
};
#[cfg(any(windows, target_os = "macos"))]
use crate::system::files::sanitize_name;
use crate::system::files::{OnDrop, fnv1a_hex};
#[cfg(any(windows, target_os = "macos"))]
use crate::system::files::{
    absolutize_under, path_extension_is, resolve_project_root_if_present, service_settings_path,
};

use crate::app::timing::{current_millis, elapsed_ms, log_timing, verbose_timing_logs};
#[cfg(any(windows, target_os = "macos"))]
use crate::studio::native::serializer;
use crate::system::LockRecover;

#[cfg(windows)]
use super::capture::CaptureUnavailable;
#[cfg(any(windows, all(target_os = "macos", any(target_arch = "aarch64", test))))]
use super::capture::capture_join_error;
use super::capture::{
    AmbiguousCaptureUniqueIds, CaptureReport, export_with_fallback, record_report,
};

const NATIVE_SERIALIZATION_SERVICE_LIMIT: usize = 4_096;
const NATIVE_SERIALIZATION_BATCH_LIMIT: usize = 8_192;

#[derive(Clone, Copy, PartialEq)]
enum BinaryExportMode {
    Snapshot,
    NativeCapture,
    PluginSerialization,
}

pub(crate) fn property_change_needs_post_native_apply(change: &EditorPropertyChange) -> bool {
    change.path_segments.as_slice() == [change.service.as_str()]
        || change.path_segments.len() == 2
            && crate::roblox::services::is_engine_managed_container(
                &change.service,
                &change.class_name,
            )
}

#[cfg(any(windows, target_os = "macos"))]
fn write_rbx_place_build(
    output_path: &Path,
    build: &mut RbxPlaceBuild,
    format: RbxPlaceFormat,
) -> Result<()> {
    crate::rbx::encode::finish_place_dom(&mut build.dom);
    let top_level_refs = build
        .service_roots
        .iter()
        .map(|(_, referent)| *referent)
        .collect::<Vec<_>>();
    format.write(output_path, &build.dom, &top_level_refs)
}

pub(crate) fn begin_editor_binary_export(
    bridge: &BridgeServer,
    service_filter: Option<&[String]>,
) -> Result<EditorBinaryExport> {
    begin_editor_binary_export_for_runtime(
        bridge,
        false,
        None,
        service_filter,
        false,
        None,
        BinaryExportMode::Snapshot,
    )
}

fn begin_editor_binary_export_for_runtime(
    bridge: &BridgeServer,
    partitioned: bool,
    service_order: Option<&[String]>,
    service_filter: Option<&[String]>,
    metadata_only: bool,
    runtime_id: Option<&str>,
    mode: BinaryExportMode,
) -> Result<EditorBinaryExport> {
    let export_id = format!("{}-{}", current_millis(), std::process::id());
    let request_native_capture =
        cfg!(windows) && partitioned && !metadata_only && mode == BinaryExportMode::NativeCapture;
    #[cfg(windows)]
    let request_native_capture = request_native_capture
        && studio_pid_for_bridge(bridge).is_ok_and(serializer::native_capture_verified);
    #[cfg(windows)]
    let mut attribute_guard = if request_native_capture && runtime_id.is_none() {
        let prepared = (|| {
            let pid = studio_pid_for_bridge(bridge)?;
            let title = studio_title_for_bridge(bridge, pid)?;
            serializer::begin_attribute_guard(
                pid,
                &title,
                service_filter.context("Native export service filter missing")?,
                Duration::from_secs(120),
            )
        })();
        match prepared {
            Ok(guard) => Some(guard),
            Err(error) => {
                crate::app::output::log_global(
                    5,
                    format_args!("[renium] using plugin attribute observation: {error:#}"),
                );
                None
            }
        }
    } else {
        None
    };
    #[cfg(windows)]
    let native_attribute_guard = attribute_guard.is_some();
    #[cfg(not(windows))]
    let native_attribute_guard = false;
    let parameters = json!({
        "exportId": &export_id,
        "partitioned": partitioned,
        "serviceOrder": service_order,
        "serviceFilter": service_filter,
        "serializationWorkers": partitioned.then_some(4),
        "metadataOnly": metadata_only,
        "nativeCapture": request_native_capture,
        "nativeAttributeGuard": native_attribute_guard,
    });
    let begin = if let Some(runtime_id) = runtime_id {
        bridge.call_for_runtime_with_timeout(
            "beginEditorBinaryExport",
            parameters,
            crate::studio::bridge::BridgeTarget::Edit,
            runtime_id,
            None,
        )?
    } else {
        bridge.call("beginEditorBinaryExport", parameters)?
    };
    let result = (|| -> Result<EditorBinaryExport> {
        if begin.get("supported").and_then(Value::as_bool) == Some(false) {
            let reason = begin
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("Studio cannot represent this place with native serialization");
            bail!("{reason}");
        }
        let groups = serde_json::from_value::<Vec<EditorBinaryExportGroup>>(
            begin
                .get("groups")
                .cloned()
                .context("Studio native export omitted its service groups")?,
        )
        .context("Studio returned invalid native export groups")?;
        if groups.is_empty()
            || groups.iter().any(|group| {
                group.service.is_empty()
                    || group.target_path.len() != 1
                    || group.target_path[0] != group.service
                    || group.instance_count == 0
            })
        {
            bail!("Studio returned invalid native export groups");
        }
        let native_capture = begin
            .get("nativeCapture")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        anyhow::ensure!(
            !native_capture || request_native_capture,
            "Studio returned an unrequested native capture"
        );
        if !metadata_only && !native_capture {
            for group in &groups {
                native_identity_carrier_count(group)?;
            }
        }
        let serialization_batches = serde_json::from_value::<Vec<EditorBinarySerializationBatch>>(
            begin
                .get("serializationBatches")
                .cloned()
                .unwrap_or_else(|| Value::Array(Vec::new())),
        )
        .context("Studio returned invalid native serialization batches")?;
        anyhow::ensure!(
            !native_capture || serialization_batches.is_empty(),
            "Native capture cannot include plugin serialization jobs"
        );
        {
            let group_by_service = groups
                .iter()
                .map(|group| (group.service.as_str(), group))
                .collect::<HashMap<_, _>>();
            let mut batch_ids = HashSet::new();
            let mut batched_services = HashSet::new();
            for batch in &serialization_batches {
                if batch.id.is_empty()
                    || group_by_service.contains_key(batch.id.as_str())
                    || !batch_ids.insert(batch.id.as_str())
                    || batch.services.len() < 2
                {
                    bail!("Studio returned an invalid native serialization batch");
                }
                let mut batch_instances = 0_usize;
                let mut batch_services = HashSet::new();
                for service in &batch.services {
                    let group = group_by_service.get(service.as_str()).with_context(|| {
                        format!(
                            "Studio native serialization batch {} included unknown service {}",
                            batch.id, service
                        )
                    })?;
                    if !batch_services.insert(service.as_str())
                        || !batched_services.insert(service.as_str())
                        || group.instance_count >= NATIVE_SERIALIZATION_SERVICE_LIMIT
                    {
                        bail!("Studio returned an invalid native serialization batch");
                    }
                    batch_instances = batch_instances
                        .checked_add(group.instance_count)
                        .context("Studio native serialization batch is too large")?;
                }
                if batch_instances > NATIVE_SERIALIZATION_BATCH_LIMIT {
                    bail!("Studio returned an invalid native serialization batch");
                }
            }
            if !partitioned && !serialization_batches.is_empty() {
                bail!("Studio returned serialization batches for an unpartitioned export");
            }
        }
        let property_schema_by_class =
            parse_property_schema_map(begin.get("propertySchemaByClass"))?;
        let enum_value_names_by_type =
            parse_enum_value_name_map(begin.get("enumValueNamesByType"))?;
        if property_schema_by_class.is_empty() {
            bail!("Studio native export omitted its property schema");
        }
        #[cfg(any(windows, target_os = "macos"))]
        let groups = {
            let mut groups = groups;
            if mode == BinaryExportMode::Snapshot {
                capture_native_service_root_properties(bridge, runtime_id, &mut groups)?;
            }
            groups
        };
        Ok(EditorBinaryExport {
            #[cfg(windows)]
            attribute_guard: attribute_guard.take(),
            native_capture,
            #[cfg(any(windows, target_os = "macos"))]
            bytes: Vec::new(),
            groups,
            serialization_batches,
            export_id: Some(export_id.clone()),
            property_schema_by_class,
            enum_value_names_by_type,
        })
    })();
    if result.is_err() {
        let _ = bridge.call("finishEditorBinaryExport", json!({ "exportId": export_id }));
    }
    result
}

#[cfg(any(windows, target_os = "macos"))]
fn capture_native_service_root_properties(
    bridge: &BridgeServer,
    runtime_id: Option<&str>,
    groups: &mut [EditorBinaryExportGroup],
) -> Result<()> {
    use crate::editor::native_roots::{capture_properties, decode_service_property};
    use crate::studio::bridge::BridgeTarget;

    if !groups
        .iter()
        .any(|group| !capture_properties(&group.service).is_empty())
    {
        return Ok(());
    }
    let started = Instant::now();
    let info = if let Some(runtime_id) = runtime_id {
        bridge.cached_bridge_info_for_runtime(BridgeTarget::Edit, runtime_id)?
    } else {
        bridge.cached_bridge_info_for_target(BridgeTarget::Edit)?
    };
    let pid = bridge.studio_pid_for_runtime(BridgeTarget::Edit, &info.runtime_id)?;
    let title = serializer::target_name(pid, &info.place_name)?;
    // Service roots cannot enter SerializeInstancesAsync. Capture these blocked
    // saved settings through existing identity-checked reads, not a second
    // whole-place export. The active export guard still fences outside edits.
    // macOS queues both the ownership probe and the read on the DataModel;
    // give saved fields the same load budget as its standalone native probe.
    let read_timeout = if cfg!(target_os = "macos") {
        Duration::from_secs(10)
    } else {
        Duration::from_secs(2)
    };
    for group in groups {
        for &name in capture_properties(&group.service) {
            let text = match serializer::optional_native(serializer::read_property(
                pid,
                &title,
                &group.target_path,
                &[1],
                &group.service,
                name,
                read_timeout,
            ))? {
                Some(text) => text,
                None => {
                    // Without the native read these saved fields stay as the
                    // files have them, as on a plugin-only capture.
                    crate::app::output::log_global(
                        3,
                        format_args!(
                            "[renium] native service root capture unavailable; preserving saved fields"
                        ),
                    );
                    return Ok(());
                }
            };
            let value = decode_service_property(&group.service, name, &text)?;
            group.root_properties.insert(name.into(), value);
        }
    }
    log_timing("native service root capture", started);
    Ok(())
}

pub(crate) fn decode_bridge_buffer(
    value: &Value,
    expected_len: usize,
    label: &str,
) -> Result<Vec<u8>> {
    let encoded = if let Some(encoded) = value.as_str() {
        let bytes =
            base64::decode(encoded).with_context(|| format!("{label} is not valid base64"))?;
        if bytes.len() != expected_len {
            bail!("{label} has {} bytes; expected {expected_len}", bytes.len());
        }
        return Ok(bytes);
    } else {
        let object = value
            .as_object()
            .with_context(|| format!("{label} is not a string or buffer"))?;
        if object.get("t").and_then(Value::as_str) != Some("buffer") {
            bail!("{label} has an invalid buffer type");
        }
        object
    };
    if let Some(raw) = encoded.get("base64").and_then(Value::as_str) {
        let bytes = base64::decode(raw).with_context(|| format!("{label} is not valid base64"))?;
        if bytes.len() != expected_len {
            bail!("{label} has {} bytes; expected {expected_len}", bytes.len());
        }
        return Ok(bytes);
    }
    let compressed = encoded
        .get("zbase64")
        .and_then(Value::as_str)
        .with_context(|| format!("{label} buffer omitted its data"))?;
    let compressed =
        base64::decode(compressed).with_context(|| format!("{label} is not valid zbase64"))?;
    let bytes = zstd::bulk::decompress(&compressed, expected_len)
        .with_context(|| format!("{label} has invalid zstd data"))?;
    if bytes.len() != expected_len {
        bail!("{label} has {} bytes; expected {expected_len}", bytes.len());
    }
    Ok(bytes)
}

const NATIVE_BINARY_CHUNK_BYTES: usize = 4 * 1024 * 1024;

const NATIVE_PAYLOAD_CACHE_MAX_BYTES: usize = 48 * 1024 * 1024;
const NATIVE_PAYLOAD_CACHE_MAX_ENTRIES: usize = 12;

#[derive(Default)]
struct NativePayloadCache {
    entries: VecDeque<(String, Arc<[u8]>)>,
    last_hash_by_slot: AHashMap<String, String>,
    total_bytes: usize,
}

fn native_payload_cache() -> &'static Mutex<NativePayloadCache> {
    static CACHE: OnceLock<Mutex<NativePayloadCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(NativePayloadCache::default()))
}

pub(crate) fn drop_native_payload_cache() -> usize {
    let mut cache = native_payload_cache().lock_recover();
    let dropped = cache.total_bytes;
    *cache = NativePayloadCache::default();
    dropped
}

fn native_payload_cache_for_slot(slot: &str) -> Option<(String, Arc<[u8]>)> {
    let cache = native_payload_cache().lock_recover();
    let hash = cache.last_hash_by_slot.get(slot)?;
    cache
        .entries
        .iter()
        .find_map(|(entry_hash, bytes)| (entry_hash == hash).then(|| (hash.clone(), bytes.clone())))
}

fn native_payload_cache_insert(slot: String, hash: String, bytes: &[u8]) {
    if bytes.len() > NATIVE_PAYLOAD_CACHE_MAX_BYTES {
        return;
    }
    let mut cache = native_payload_cache().lock_recover();
    cache.last_hash_by_slot.insert(slot, hash.clone());
    if cache
        .entries
        .iter()
        .any(|(entry_hash, _)| entry_hash == &hash)
    {
        return;
    }
    while cache.entries.len() >= NATIVE_PAYLOAD_CACHE_MAX_ENTRIES
        || cache.total_bytes.saturating_add(bytes.len()) > NATIVE_PAYLOAD_CACHE_MAX_BYTES
    {
        let Some((_, removed)) = cache.entries.pop_front() else {
            break;
        };
        cache.total_bytes = cache.total_bytes.saturating_sub(removed.len());
    }
    cache.total_bytes = cache.total_bytes.saturating_add(bytes.len());
    cache.entries.push_back((hash, Arc::from(bytes)));
}

fn observe_native_serialization_complete(
    chunk: &BridgeChunk,
    serialization_complete: Option<&AtomicBool>,
) {
    if chunk.serialization_complete
        && let Some(serialization_complete) = serialization_complete
    {
        serialization_complete.store(true, Ordering::Release);
    }
}

pub(crate) fn receive_editor_binary_export_bytes(
    bridge: &BridgeServer,
    export_id: &str,
    service: Option<&str>,
    serialization_complete: Option<&AtomicBool>,
) -> Result<Vec<u8>> {
    receive_editor_binary_export_bytes_for_runtime(
        bridge,
        export_id,
        service,
        serialization_complete,
        None,
    )
}

fn receive_editor_binary_export_bytes_for_runtime(
    bridge: &BridgeServer,
    export_id: &str,
    service: Option<&str>,
    serialization_complete: Option<&AtomicBool>,
    runtime_id: Option<&str>,
) -> Result<Vec<u8>> {
    let cache_slot = format!(
        "{}:{}",
        runtime_id.unwrap_or("current"),
        service.unwrap_or("full")
    );
    receive_editor_binary_export_bytes_with_cache(
        export_id,
        service,
        serialization_complete,
        &cache_slot,
        |parameters| {
            if let Some(runtime_id) = runtime_id {
                bridge.call_chunk_for_runtime(
                    "readEditorBinaryExport",
                    parameters,
                    crate::studio::bridge::BridgeTarget::Edit,
                    runtime_id,
                )
            } else {
                bridge.call_chunk("readEditorBinaryExport", parameters)
            }
        },
    )
}

fn receive_editor_binary_export_bytes_with_cache(
    export_id: &str,
    service: Option<&str>,
    serialization_complete: Option<&AtomicBool>,
    cache_slot: &str,
    read: impl Fn(Value) -> Result<BridgeChunk> + Sync,
) -> Result<Vec<u8>> {
    const MAX_EXPORT_BYTES: usize = 512 * 1024 * 1024;
    let service_label = service.map_or(String::new(), |value| format!("{value} "));
    // Retain the advertised allocation until Studio replies. Parallel service
    // exports may evict it from the bounded shared cache during this request.
    let known_payload = native_payload_cache_for_slot(cache_slot);
    let known_payload_hash = known_payload.as_ref().map(|(hash, _)| hash.as_str());
    let raw_chunk_bytes = NATIVE_BINARY_CHUNK_BYTES;
    let read_started = Instant::now();
    let first_parameters = json!({
        "exportId": export_id,
        "service": service,
        "offset": 0,
        "length": raw_chunk_bytes,
        "clampLength": true,
        "waitForReady": true,
        "timeoutSeconds": 80,
        "rawBase64": true,
        "supportsPayloadCache": true,
        "knownPayloadHash": known_payload_hash,
    });
    let first = read(first_parameters)?;
    observe_native_serialization_complete(&first, serialization_complete);
    let total_bytes = first.total;
    if total_bytes == 0 || total_bytes > MAX_EXPORT_BYTES {
        bail!("Studio returned an invalid native export size");
    }
    if first.payload_cache_hit {
        let payload_hash = first
            .payload_hash
            .as_deref()
            .context("Studio native export cache hit omitted its payload hash")?;
        if known_payload_hash != Some(payload_hash) {
            bail!("Studio native export returned an unexpected payload cache hit");
        }
        let (_, bytes) =
            known_payload.context("Studio native export payload cache entry is missing")?;
        if bytes.len() != total_bytes {
            bail!("Studio native export payload cache entry has the wrong size");
        }
        log_timing(
            &format!("native editor {service_label}binary cache hit"),
            read_started,
        );
        return Ok(bytes.to_vec());
    }
    let first_length = raw_chunk_bytes.min(total_bytes);
    if first.start != 1 || first.next_start != first_length + 1 {
        bail!("Studio native export first chunk returned an invalid range");
    }
    if verbose_timing_logs() {
        println!(
            "[renium] native editor {service_label}binary payload: bytes={total_bytes}, chunk_bytes={raw_chunk_bytes}"
        );
    }
    let mut bytes = vec![0_u8; total_bytes];
    let first_decoded = base64::decode_config_slice(
        first.chunk.as_bytes(),
        base64::STANDARD,
        &mut bytes[..first_length],
    )
    .context("Studio native export first chunk is not valid base64")?;
    if first_decoded != first_length {
        bail!(
            "Studio native export first chunk has {first_decoded} bytes; expected {first_length}"
        );
    }
    bytes[first_length..]
        .par_chunks_mut(raw_chunk_bytes)
        .enumerate()
        .map(|(chunk_index, target)| -> Result<()> {
            let offset = first_length + chunk_index * raw_chunk_bytes;
            let length = target.len();
            let parameters = json!({
                "exportId": export_id,
                "service": service,
                "offset": offset,
                "length": length,
                "rawBase64": true,
            });
            let response = read(parameters)?;
            observe_native_serialization_complete(&response, serialization_complete);
            if response.start != offset + 1
                || response.next_start != offset + length + 1
                || response.total != total_bytes
            {
                bail!("Studio native export chunk returned an invalid range");
            }
            let decoded =
                base64::decode_config_slice(response.chunk.as_bytes(), base64::STANDARD, target)
                    .context("Studio native export chunk is not valid base64")?;
            if decoded != length {
                bail!("Studio native export chunk has {decoded} bytes; expected {length}");
            }
            Ok(())
        })
        .collect::<Result<()>>()?;
    if let Some(payload_hash) = first.payload_hash {
        native_payload_cache_insert(cache_slot.to_owned(), payload_hash, &bytes);
    }
    log_timing(
        &format!("native editor {service_label}binary transfer"),
        read_started,
    );
    Ok(bytes)
}

struct NativeBinaryBatchPart {
    bytes: Arc<[u8]>,
    start: usize,
    end: usize,
}

struct NativeBinaryBatches {
    parts: HashMap<String, NativeBinaryBatchPart>,
}

fn receive_editor_binary_export_batch_payload(
    bridge: &BridgeServer,
    export_id: &str,
    services: &[String],
    serialization_complete: Option<&AtomicBool>,
) -> Result<Vec<u8>> {
    const MAX_BATCH_BYTES: usize = 512 * 1024 * 1024 + 1024;
    let raw_chunk_bytes = NATIVE_BINARY_CHUNK_BYTES;
    let first = bridge.call_chunk(
        "readEditorBinaryExportBatch",
        json!({
            "exportId": export_id,
            "services": services,
            "offset": 0,
            "length": raw_chunk_bytes,
            "clampLength": true,
            "timeoutSeconds": 80,
        }),
    )?;
    observe_native_serialization_complete(&first, serialization_complete);
    let total_bytes = first.total;
    if total_bytes == 0 || total_bytes > MAX_BATCH_BYTES {
        bail!("Studio returned an invalid native export batch size");
    }
    let first_length = raw_chunk_bytes.min(total_bytes);
    if first.start != 1 || first.next_start != first_length + 1 {
        bail!("Studio native export batch first chunk returned an invalid range");
    }
    let mut bytes = vec![0_u8; total_bytes];
    let decoded = base64::decode_config_slice(
        first.chunk.as_bytes(),
        base64::STANDARD,
        &mut bytes[..first_length],
    )
    .context("Studio native export batch first chunk is not valid base64")?;
    if decoded != first_length {
        bail!(
            "Studio native export batch first chunk has {decoded} bytes; expected {first_length}"
        );
    }
    bytes[first_length..]
        .par_chunks_mut(raw_chunk_bytes)
        .enumerate()
        .map(|(chunk_index, target)| -> Result<()> {
            let offset = first_length + chunk_index * raw_chunk_bytes;
            let length = target.len();
            let response = bridge.call_chunk(
                "readEditorBinaryExportBatch",
                json!({
                    "exportId": export_id,
                    "services": services,
                    "offset": offset,
                    "length": length,
                }),
            )?;
            observe_native_serialization_complete(&response, serialization_complete);
            if response.start != offset + 1
                || response.next_start != offset + length + 1
                || response.total != total_bytes
            {
                bail!("Studio native export batch chunk returned an invalid range");
            }
            let decoded =
                base64::decode_config_slice(response.chunk.as_bytes(), base64::STANDARD, target)
                    .context("Studio native export batch chunk is not valid base64")?;
            if decoded != length {
                bail!("Studio native export batch chunk has {decoded} bytes; expected {length}");
            }
            Ok(())
        })
        .collect::<Result<()>>()?;
    Ok(bytes)
}

fn receive_editor_binary_export_batches(
    bridge: &BridgeServer,
    export_id: &str,
    services: &[String],
    serialization_complete: Option<&AtomicBool>,
) -> Result<NativeBinaryBatches> {
    let started = Instant::now();
    let mut parts = HashMap::with_capacity(services.len());
    let mut service_offset = 0;
    let mut payload_bytes = 0;
    while service_offset < services.len() {
        let remaining = &services[service_offset..];
        let bytes = receive_editor_binary_export_batch_payload(
            bridge,
            export_id,
            remaining,
            serialization_complete,
        )?;
        if bytes.len() < 4 {
            bail!("Studio native export batch omitted its header");
        }
        let batch_count =
            u32::from_le_bytes(bytes[0..4].try_into().expect("four-byte batch count")) as usize;
        if batch_count == 0 || batch_count > remaining.len() {
            bail!("Studio native export batch returned an invalid service count");
        }
        let header_bytes = 4 + batch_count * 4;
        if header_bytes > bytes.len() {
            bail!("Studio native export batch has a truncated header");
        }
        let bytes = Arc::<[u8]>::from(bytes);
        let mut byte_offset = header_bytes;
        for (index, service) in remaining.iter().take(batch_count).enumerate() {
            let length_offset = 4 + index * 4;
            let length = u32::from_le_bytes(
                bytes[length_offset..length_offset + 4]
                    .try_into()
                    .expect("four-byte batch length"),
            ) as usize;
            if length == 0 {
                bail!("Studio native export batch contains an empty service payload");
            }
            let end = byte_offset
                .checked_add(length)
                .filter(|end| *end <= bytes.len())
                .context("Studio native export batch contains an invalid service length")?;
            if parts
                .insert(
                    service.clone(),
                    NativeBinaryBatchPart {
                        bytes: Arc::clone(&bytes),
                        start: byte_offset,
                        end,
                    },
                )
                .is_some()
            {
                bail!("Studio native export batch duplicated a service");
            }
            payload_bytes += length;
            byte_offset = end;
        }
        if byte_offset != bytes.len() {
            bail!("Studio native export batch contains trailing data");
        }
        service_offset += batch_count;
    }
    if verbose_timing_logs() {
        println!(
            "[renium] native editor binary batch: services={}, payload_bytes={payload_bytes}",
            parts.len()
        );
    }
    log_timing("native editor batched binary transfer", started);
    Ok(NativeBinaryBatches { parts })
}

pub(crate) struct EditorBinaryExportFinishGuard<'a> {
    pub(crate) bridge: &'a BridgeServer,
    pub(crate) export_id: Option<String>,
    #[cfg(windows)]
    pub(crate) attribute_guard: Option<serializer::AttributeGuard>,
}

fn validate_native_export_finished(result: &Value) -> Result<()> {
    anyhow::ensure!(
        result.get("found").and_then(Value::as_bool) == Some(true),
        "Studio native export expired before its snapshot could be validated; retry the sync"
    );
    Ok(())
}

impl EditorBinaryExportFinishGuard<'_> {
    pub(crate) fn finish(&mut self, record_sync_completion: bool) -> Result<bool> {
        let Some(export_id) = self.export_id.as_deref() else {
            return Ok(false);
        };
        #[cfg(windows)]
        if let Some(mut guard) = self.attribute_guard.take()
            && let Err(error) = guard.finish()
        {
            let _ = self.bridge.call(
                "finishEditorBinaryExport",
                json!({"exportId":export_id, "nativeAttributeGuardFailed":true}),
            );
            self.export_id = None;
            return Err(error);
        }
        let result = self.bridge.call(
            "finishEditorBinaryExport",
            json!({
                "exportId": export_id,
                "recordSyncCompletion": record_sync_completion,
            }),
        )?;
        self.export_id = None;
        validate_native_export_finished(&result)?;
        Ok(result
            .get("syncCompletionRecorded")
            .and_then(Value::as_bool)
            == Some(true))
    }
}

impl Drop for EditorBinaryExportFinishGuard<'_> {
    fn drop(&mut self) {
        let _ = self.finish(false);
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn receive_editor_binary_export(bridge: &BridgeServer) -> Result<EditorBinaryExport> {
    let mut export = begin_editor_binary_export(bridge, None)?;
    let mut finish_guard = EditorBinaryExportFinishGuard {
        bridge,
        export_id: export.export_id.clone(),
        #[cfg(windows)]
        attribute_guard: export.attribute_guard.take(),
    };
    export.bytes = receive_editor_binary_export_bytes(
        bridge,
        export
            .export_id
            .as_deref()
            .context("Native export id is missing")?,
        None,
        None,
    )?;
    finish_guard.finish(false)?;
    Ok(export)
}

#[cfg(any(windows, target_os = "macos"))]
fn receive_editor_binary_export_for_runtime(
    bridge: &BridgeServer,
    runtime_id: &str,
) -> Result<EditorBinaryExport> {
    let mut export = begin_editor_binary_export_for_runtime(
        bridge,
        false,
        None,
        None,
        false,
        Some(runtime_id),
        BinaryExportMode::Snapshot,
    )?;
    let result = receive_editor_binary_export_bytes_for_runtime(
        bridge,
        export
            .export_id
            .as_deref()
            .context("Native export id is missing")?,
        None,
        None,
        Some(runtime_id),
    );
    let finish = bridge.call_for_runtime_with_timeout(
        "finishEditorBinaryExport",
        json!({
            "exportId": export.export_id.as_deref(),
            "recordSyncCompletion": false,
        }),
        crate::studio::bridge::BridgeTarget::Edit,
        runtime_id,
        None,
    );
    export.bytes = result?;
    validate_native_export_finished(&finish?)?;
    Ok(export)
}

pub(crate) fn rbx_variant_referent(value: &RbxVariant) -> Option<RbxRef> {
    match value {
        RbxVariant::Ref(referent) => Some(*referent),
        RbxVariant::Content(content) => match content.value() {
            RbxContentType::Object(referent) => Some(*referent),
            _ => None,
        },
        _ => None,
    }
}

pub(crate) struct NativeServiceDom {
    instances: Vec<rbx_binary::FlatInstance>,
    new_index_by_dense_ref: Option<Vec<usize>>,
    native_index_by_overlay_index: Vec<usize>,
    captured_debug_ids: Option<Vec<String>>,
    captured_root_properties: Map<String, Value>,
    path_segments_by_ref: Arc<HashMap<RbxRef, Vec<String>>>,
    path_ordinals_by_ref: Arc<HashMap<RbxRef, Vec<usize>>>,
}

struct NativeIdentityOutput {
    instances: Vec<rbx_binary::FlatInstance>,
    native_index_by_overlay_index: Vec<usize>,
    new_index_by_dense_ref: Vec<usize>,
}

// Native capture joins by engine identity, never by names or sibling order.
// Its raw traversal can include engine-only descendants omitted by serialization.
// The caller checks the serialized graph against the plugin's managed graph;
// every serialized instance still needs one exact identity and matching parent.
fn native_capture_debug_ids(
    instances: &[rbx_binary::FlatInstance],
    rows: &[u8],
) -> Result<Vec<String>> {
    use rbx_dom_weak::types::UniqueId;
    anyhow::ensure!(
        rows.len().is_multiple_of(72) && rows.len() / 72 >= instances.len(),
        "Native identity capture has {} bytes for {} serialized instances",
        rows.len(),
        instances.len()
    );
    let parsed_rows: Vec<(UniqueId, &str, Option<usize>)> = rows
        .par_chunks_exact(72)
        .enumerate()
        .map(|(index, row)| {
            let word = |offset| u32::from_le_bytes(row[offset..offset + 4].try_into().unwrap());
            let id = UniqueId::new(
                word(12),
                word(8),
                ((u64::from(word(0)) << 32) | u64::from(word(4))) as i64,
            );
            let text = &row[16..64];
            let length = text
                .iter()
                .position(|byte| *byte == 0)
                .context("Native debug identity is unterminated")?;
            let debug_id = std::str::from_utf8(&text[..length])
                .context("Native debug identity is not UTF-8")?;
            anyhow::ensure!(
                length > 0 && text[length..].iter().all(|byte| *byte == 0),
                "Native debug identity is empty, duplicated, or has invalid padding"
            );
            let parent = word(64);
            anyhow::ensure!(
                word(68) == 0 && (parent == u32::MAX || (parent as usize) < index),
                "Native identity capture has an invalid parent or reserved field"
            );
            let parent = (parent != u32::MAX).then_some(parent as usize);
            Ok((id, debug_id, parent))
        })
        .collect::<Result<Vec<_>>>()?;

    const SHARDS: usize = 16;
    let shard_of_uid = |id: &UniqueId| -> usize {
        let mut h = id.index() as u64 ^ ((id.time() as u64) << 16) ^ (id.random() as u64);
        h ^= h >> 33;
        h = h.wrapping_mul(0xff51afd7ed558ccd);
        ((h >> 32) as usize) & (SHARDS - 1)
    };
    let shard_of_str = |s: &str| -> usize {
        let bytes = s.as_bytes();
        let mut h = bytes.len() as u64;
        for &b in bytes {
            h = h.wrapping_mul(0x100000001b3) ^ u64::from(b);
        }
        ((h >> 8) as usize) & (SHARDS - 1)
    };
    let ((unique_shards, ambiguous), debug_ids_unique) = rayon::join(
        || {
            let mut uid_buckets: Vec<Vec<(UniqueId, usize)>> = (0..SHARDS)
                .map(|_| Vec::with_capacity(parsed_rows.len() / SHARDS + 64))
                .collect();
            let mut nil_count = 0usize;
            for (index, &(id, _, _)) in parsed_rows.iter().enumerate() {
                if id.is_nil() {
                    nil_count += 1;
                } else {
                    uid_buckets[shard_of_uid(&id)].push((id, index));
                }
            }
            let shard_results: Vec<(AHashMap<UniqueId, Option<usize>>, usize)> = uid_buckets
                .into_par_iter()
                .map(|bucket| {
                    let mut map: AHashMap<UniqueId, Option<usize>> =
                        AHashMap::with_capacity(bucket.len());
                    let mut dupes = 0usize;
                    for (id, index) in bucket {
                        match map.entry(id) {
                            std::collections::hash_map::Entry::Vacant(e) => {
                                e.insert(Some(index));
                            }
                            std::collections::hash_map::Entry::Occupied(mut e) => {
                                dupes += 1;
                                e.insert(None);
                            }
                        }
                    }
                    (map, dupes)
                })
                .collect();
            let mut maps = Vec::with_capacity(SHARDS);
            let mut dupes = 0usize;
            for (map, d) in shard_results {
                maps.push(map);
                dupes += d;
            }
            (
                maps,
                AmbiguousCaptureUniqueIds {
                    nil: nil_count,
                    duplicates: dupes,
                },
            )
        },
        || {
            let mut dbg_buckets: Vec<Vec<&str>> = (0..SHARDS)
                .map(|_| Vec::with_capacity(parsed_rows.len() / SHARDS + 64))
                .collect();
            for &(_, debug_id, _) in &parsed_rows {
                dbg_buckets[shard_of_str(debug_id)].push(debug_id);
            }
            dbg_buckets.into_par_iter().all(|bucket| {
                let mut seen = AHashSet::with_capacity(bucket.len());
                bucket.into_iter().all(|s| seen.insert(s))
            })
        },
    );
    anyhow::ensure!(
        debug_ids_unique,
        "Native debug identity is empty, duplicated, or has invalid padding"
    );
    crate::app::output::log_global(
        3,
        format_args!(
            "[renium] native identity join: {} captured, {} serialized, {} nil, {} duplicate instances beyond the first",
            parsed_rows.len(),
            instances.len(),
            ambiguous.nil,
            ambiguous.duplicates
        ),
    );
    let row_by_native_index = if ambiguous.nil == 0 && ambiguous.duplicates == 0 {
        let matched: Vec<usize> = instances
            .par_iter()
            .map(|instance| {
                let id = instance
                    .properties
                    .iter()
                    .find_map(|(name, value)| {
                        if name.as_str() == "UniqueId"
                            && let RbxVariant::UniqueId(id) = value
                        {
                            return Some(*id);
                        }
                        None
                    })
                    .unwrap_or_else(UniqueId::nil);
                match unique_shards[shard_of_uid(&id)].get(&id) {
                    Some(Some(row)) => Ok(*row),
                    Some(None) => Err(AmbiguousCaptureUniqueIds {
                        nil: ambiguous.nil,
                        duplicates: ambiguous.duplicates,
                    }
                    .into()),
                    None => bail!("Serialized identity or parent is absent from native capture"),
                }
            })
            .collect::<Result<Vec<_>>>()?;
        let mut seen_rows = vec![false; parsed_rows.len()];
        for (native_index, (instance, &row)) in instances.iter().zip(&matched).enumerate() {
            let expected_parent = match instance.parent_index {
                Some(parent) => {
                    anyhow::ensure!(
                        parent < native_index,
                        "Native serialized parent is not before its child"
                    );
                    Some(matched[parent])
                }
                None => None,
            };
            anyhow::ensure!(
                parsed_rows[row].2 == expected_parent,
                "Serialized identity or parent is absent from native capture"
            );
            anyhow::ensure!(
                !std::mem::replace(&mut seen_rows[row], true),
                "Serialized snapshot repeats a captured identity"
            );
        }
        matched
    } else {
        drop(unique_shards);
        let mut row_by_identity = AHashMap::with_capacity(parsed_rows.len());
        for (index, &(id, _, parent)) in parsed_rows.iter().enumerate() {
            match row_by_identity.entry((id, parent)) {
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(Some(index));
                }
                std::collections::hash_map::Entry::Occupied(mut entry) => {
                    entry.insert(None);
                }
            }
        }
        let mut row_by_native_index = Vec::with_capacity(instances.len());
        let mut seen_rows = vec![false; parsed_rows.len()];
        for instance in instances {
            let id = instance.properties.iter().find_map(|(name, value)| {
                if name.as_str() == "UniqueId"
                    && let RbxVariant::UniqueId(id) = value
                {
                    return Some(*id);
                }
                None
            });
            let parent = instance
                .parent_index
                .map(|parent| {
                    row_by_native_index
                        .get(parent)
                        .copied()
                        .context("Native serialized parent is not before its child")
                })
                .transpose()?;
            let row = match row_by_identity.get(&(id.unwrap_or_else(UniqueId::nil), parent)) {
                Some(Some(row)) => *row,
                Some(None) => return Err(ambiguous.into()),
                None => bail!("Serialized identity or parent is absent from native capture"),
            };
            anyhow::ensure!(
                !std::mem::replace(&mut seen_rows[row], true),
                "Serialized snapshot repeats a captured identity"
            );
            row_by_native_index.push(row);
        }
        row_by_native_index
    };
    let debug_ids = row_by_native_index
        .par_iter()
        .map(|&row| parsed_rows[row].1.to_string())
        .collect();
    Ok(debug_ids)
}

fn native_identity_carrier_count(group: &EditorBinaryExportGroup) -> Result<usize> {
    if group.identity_carrier_class.is_empty()
        || group.identity_carrier_prefix.is_empty()
        || group.identity_carrier_slots.is_empty()
        || group.identity_carrier_slots.iter().any(String::is_empty)
        || group
            .identity_carrier_slots
            .iter()
            .collect::<HashSet<_>>()
            .len()
            != group.identity_carrier_slots.len()
    {
        bail!("Studio native {} identity schema is invalid", group.service);
    }
    let expected = group
        .instance_count
        .saturating_sub(1)
        .div_ceil(group.identity_carrier_slots.len());
    if group.identity_carrier_count != expected {
        bail!(
            "Studio native {} identity carrier count is invalid",
            group.service
        );
    }
    Ok(expected)
}

fn native_serialized_instance_count(group: &EditorBinaryExportGroup) -> Result<usize> {
    group
        .instance_count
        .checked_add(native_identity_carrier_count(group)?)
        .context("Native serialized instance count overflowed")
}

fn native_serialized_root_count(group: &EditorBinaryExportGroup) -> Result<usize> {
    group
        .count
        .checked_add(native_identity_carrier_count(group)?)
        .and_then(|count| count.checked_add(1))
        .context("Native serialized root count overflowed")
}

pub(super) fn serialized_service_roots(
    dom: &mut RbxWeakDom,
    groups: &[EditorBinaryExportGroup],
) -> Result<Vec<(RbxRef, Vec<RbxRef>)>> {
    let roots = dom.root().children().to_vec();
    let expected_roots = groups.iter().try_fold(0_usize, |total, group| {
        total
            .checked_add(native_serialized_root_count(group)?)
            .context("Studio plugin place snapshot root count overflowed")
    })?;
    if roots.len() != expected_roots {
        bail!(
            "Studio plugin place snapshot has {} roots; expected {expected_roots}",
            roots.len()
        );
    }

    let mut cursor = 0;
    let mut carrier_refs = Vec::new();
    let mut service_roots = Vec::with_capacity(groups.len());
    for group in groups {
        let marker_ref = roots[cursor];
        cursor += 1;
        let children_end = cursor + group.count;
        let child_refs = roots[cursor..children_end].to_vec();
        cursor = children_end;

        let carrier_count = native_identity_carrier_count(group)?;
        let carriers_end = cursor + carrier_count;
        for (index, carrier_ref) in roots[cursor..carriers_end].iter().copied().enumerate() {
            let carrier = dom
                .get_by_ref(carrier_ref)
                .context("Studio plugin place snapshot lost an identity carrier")?;
            let expected_name = format!(
                "{}{ordinal}",
                group.identity_carrier_prefix,
                ordinal = index + 1
            );
            if carrier.class.as_str() != group.identity_carrier_class
                || carrier.name != expected_name
                || !carrier.children().is_empty()
            {
                bail!(
                    "Studio plugin {} identity carrier {} is invalid",
                    group.service,
                    index + 1
                );
            }
            carrier_refs.push(carrier_ref);
        }
        cursor = carriers_end;
        service_roots.push((marker_ref, child_refs));
    }
    for carrier_ref in carrier_refs {
        dom.destroy(carrier_ref);
    }
    Ok(service_roots)
}

fn decode_native_identity(
    instances: Vec<rbx_binary::FlatInstance>,
    group: &EditorBinaryExportGroup,
    dense_ref_count: usize,
) -> Result<NativeIdentityOutput> {
    if instances.len() != native_serialized_instance_count(group)? || instances.is_empty() {
        bail!(
            "Studio native {} identity payload has the wrong size",
            group.service
        );
    }
    let mut instance_index_by_ref = AHashMap::with_capacity(instances.len());
    for (index, instance) in instances.iter().enumerate() {
        if instance_index_by_ref
            .insert(instance.referent, index)
            .is_some()
        {
            bail!(
                "Studio native {} snapshot contains duplicate referents",
                group.service
            );
        }
    }
    let carrier_count = native_identity_carrier_count(group)?;
    let mut carrier_index_by_name = AHashMap::with_capacity(carrier_count);
    for (index, instance) in instances.iter().enumerate() {
        if instance.parent_index.is_none()
            && instance.class.as_str() == group.identity_carrier_class
            && instance.name.starts_with(&group.identity_carrier_prefix)
            && carrier_index_by_name
                .insert(instance.name.as_str(), index)
                .is_some()
        {
            bail!(
                "Studio native {} identity carrier is duplicated",
                group.service
            );
        }
    }
    let mut carrier_indices = Vec::with_capacity(carrier_count);
    for ordinal in 1..=carrier_count {
        let expected_name = format!("{}{ordinal}", group.identity_carrier_prefix);
        let index = carrier_index_by_name
            .remove(expected_name.as_str())
            .with_context(|| {
                format!(
                    "Studio native {} identity carrier {ordinal} is missing",
                    group.service
                )
            })?;
        carrier_indices.push(index);
    }
    if !carrier_index_by_name.is_empty() {
        bail!(
            "Studio native {} identity carrier is unexpected",
            group.service
        );
    }
    let carrier_index_set = carrier_indices.iter().copied().collect::<AHashSet<_>>();
    let mut old_index_by_overlay_index = Vec::with_capacity(group.instance_count);
    old_index_by_overlay_index.push(0);
    for carrier_index in carrier_indices {
        let carrier = &instances[carrier_index];
        for property_name in &group.identity_carrier_slots {
            if old_index_by_overlay_index.len() == group.instance_count {
                break;
            }
            let target = carrier
                .properties
                .iter()
                .find(|(name, _)| name.as_str() == property_name)
                .and_then(|(_, value)| rbx_variant_referent(value))
                .with_context(|| {
                    format!(
                        "Studio native {} identity carrier omitted {}",
                        group.service, property_name
                    )
                })?;
            let target_index = instance_index_by_ref
                .get(&target)
                .copied()
                .context("Native identity carrier points outside its snapshot")?;
            if carrier_index_set.contains(&target_index) {
                bail!("Native identity carrier points to another carrier");
            }
            old_index_by_overlay_index.push(target_index);
        }
    }
    if old_index_by_overlay_index.len() != group.instance_count
        || old_index_by_overlay_index
            .iter()
            .copied()
            .collect::<AHashSet<_>>()
            .len()
            != group.instance_count
    {
        bail!(
            "Studio native {} identity mapping is incomplete",
            group.service
        );
    }
    let mut old_to_new = vec![usize::MAX; instances.len()];
    let mut next_index = 0;
    for (old_index, new_index) in old_to_new.iter_mut().enumerate() {
        if !carrier_index_set.contains(&old_index) {
            *new_index = next_index;
            next_index += 1;
        }
    }
    if next_index != group.instance_count {
        bail!(
            "Studio native {} identity payload contains extra instances",
            group.service
        );
    }
    let native_index_by_overlay_index = old_index_by_overlay_index
        .into_iter()
        .map(|old_index| {
            old_to_new[old_index]
                .ne(&usize::MAX)
                .then_some(old_to_new[old_index])
                .context("Native identity resolved to a removed carrier")
        })
        .collect::<Result<Vec<_>>>()?;
    let mut new_index_by_dense_ref = vec![usize::MAX; dense_ref_count];
    let mut output = Vec::with_capacity(group.instance_count);
    for (old_index, mut instance) in instances.into_iter().enumerate() {
        if carrier_index_set.contains(&old_index) {
            continue;
        }
        if let Some(parent_index) = instance.parent_index {
            instance.parent_index = Some(
                old_to_new
                    .get(parent_index)
                    .copied()
                    .filter(|index| *index != usize::MAX)
                    .context("Native instance parent resolved to an identity carrier")?,
            );
        }
        let dense_index = instance
            .referent
            .as_u128()
            .and_then(|value| usize::try_from(value).ok())
            .and_then(|value| value.checked_sub(1))
            .filter(|index| *index < dense_ref_count)
            .context("Native snapshot contains an invalid dense referent")?;
        new_index_by_dense_ref[dense_index] = output.len();
        output.push(instance);
    }
    Ok(NativeIdentityOutput {
        instances: output,
        native_index_by_overlay_index,
        new_index_by_dense_ref,
    })
}

// These focused identity tests stay beside the transformation they characterize.
#[allow(clippy::items_after_test_module)]
#[cfg(test)]
mod native_identity_tests {
    use super::*;

    #[test]
    fn native_export_finalization_requires_a_live_guard() {
        assert!(validate_native_export_finished(&json!({"found": true})).is_ok());
        for result in [json!({"found": false}), json!({}), json!({"found": "true"})] {
            assert!(validate_native_export_finished(&result).is_err());
        }
    }
    use rbx_dom_weak::InstanceBuilder;

    fn capture_row(serial: u32, parent: u32, debug_id: &str) -> [u8; 72] {
        let mut row = [0; 72];
        row[..4].copy_from_slice(&0x12345678u32.to_le_bytes());
        row[4..8].copy_from_slice(&0x90abcdefu32.to_le_bytes());
        row[8..12].copy_from_slice(&0x10203040u32.to_le_bytes());
        row[12..16].copy_from_slice(&serial.to_le_bytes());
        row[16..16 + debug_id.len()].copy_from_slice(debug_id.as_bytes());
        row[64..68].copy_from_slice(&parent.to_le_bytes());
        row
    }

    #[test]
    fn capture_qualifies_reused_and_nil_ids_by_the_proven_parent() {
        let make = |referent, serial: Option<u32>, parent| {
            let properties = serial
                .map(|serial| {
                    vec![(
                        "UniqueId".into(),
                        RbxVariant::UniqueId(rbx_dom_weak::types::UniqueId::new(
                            serial,
                            0x10203040,
                            0x1234567890abcdef,
                        )),
                    )]
                })
                .unwrap_or_default();
            flat_instance(referent, parent, "Same", "Folder", properties)
        };
        for nil in [false, true] {
            let child = (!nil).then_some(7);
            let instances = vec![
                make(1, Some(1), None),
                make(2, Some(2), Some(0)),
                make(3, child, Some(1)),
                make(4, Some(3), Some(0)),
                make(5, child, Some(3)),
            ];
            let mut rows = [
                capture_row(1, u32::MAX, "root"),
                capture_row(3, 0, "right"),
                capture_row(2, 0, "left"),
                capture_row(7, 1, "right-child"),
                capture_row(7, 2, "left-child"),
            ];
            if nil {
                rows[3][..16].fill(0);
                rows[4][..16].fill(0);
            }
            assert_eq!(
                native_capture_debug_ids(&instances, &rows.concat()).unwrap(),
                ["root", "left", "left-child", "right", "right-child"]
            );
            // Even an omitted native sibling makes that parent's ID ambiguous.
            let mut extra = rows[4];
            extra[16..64].fill(0);
            extra[16..27].copy_from_slice(b"engine-only");
            let mut ambiguous_rows = rows.concat();
            ambiguous_rows.extend_from_slice(&extra);
            assert!(
                native_capture_debug_ids(&instances, &ambiguous_rows)
                    .unwrap_err()
                    .is::<AmbiguousCaptureUniqueIds>()
            );
        }
    }

    #[test]
    #[cfg(any(windows, target_os = "macos"))]
    fn ambiguous_unique_ids_restart_with_plugin_identities_and_report_the_reason() {
        for nil in [false, true] {
            let instances = (0..3)
                .map(|index| {
                    let id = if nil && index > 0 {
                        rbx_dom_weak::types::UniqueId::nil()
                    } else {
                        rbx_dom_weak::types::UniqueId::new(
                            if index == 0 { 1 } else { 2 },
                            0x10203040,
                            0x1234567890abcdef,
                        )
                    };
                    flat_instance(
                        index + 1,
                        (index > 0).then_some(0),
                        "Same",
                        "Folder",
                        vec![("UniqueId".into(), RbxVariant::UniqueId(id))],
                    )
                })
                .collect::<Vec<_>>();
            let mut rows = [
                capture_row(1, u32::MAX, "0_001"),
                capture_row(2, 0, "0_002"),
                capture_row(2, 0, "0_003"),
            ];
            if nil {
                rows[1][..16].fill(0);
                rows[2][..16].fill(0);
            }
            let rows = rows.concat();
            let error = native_capture_debug_ids(&instances, &rows).unwrap_err();
            let ambiguity = error.downcast_ref::<AmbiguousCaptureUniqueIds>().unwrap();
            assert_eq!(ambiguity.nil, if nil { 2 } else { 0 });
            assert_eq!(ambiguity.duplicates, if nil { 0 } else { 1 });

            // Keep operation evidence separate from probes testing this process.
            let pid = u32::MAX;
            let mut modes = Vec::new();
            let (ids, unavailable) = export_with_fallback(
                |native| {
                    modes.push(native);
                    if native {
                        native_capture_debug_ids(&instances, &rows)
                            .map_err(|error| capture_join_error(pid, 2, error))
                    } else {
                        Ok(vec!["0_001".into(), "0_003".into(), "0_002".into()])
                    }
                },
                |unavailable| assert_eq!(unavailable.attempts, 2),
            )
            .unwrap();
            assert_eq!(modes, [true, false]);
            assert_eq!(ids, ["0_001", "0_003", "0_002"]);
            let unavailable = unavailable.unwrap();
            let status = super::super::serializer::probes::cached(pid);
            let capture = status["operations"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["operation"] == "capture")
                .unwrap();
            assert_eq!(capture["verdict"], "degraded");
            assert_eq!(capture["reason"], unavailable.reason);

            // Ambiguity must not hide a malformed row or an invalid graph.
            for (offset, byte) in [(72 + 16, 0), (144 + 64, 2), (144 + 68, 1)] {
                let mut corrupt = rows.clone();
                corrupt[offset] = byte;
                let error = native_capture_debug_ids(&instances, &corrupt).unwrap_err();
                assert!(
                    !capture_join_error(pid, 2, error)
                        .is::<super::super::capture::CaptureUnavailable>()
                );
            }
        }
    }

    #[test]
    fn native_capture_joins_by_identity_not_same_named_sibling_order() {
        let make = |serial, parent| {
            flat_instance(
                u128::from(serial),
                parent,
                "Same",
                "Folder",
                vec![(
                    "UniqueId".into(),
                    RbxVariant::UniqueId(rbx_dom_weak::types::UniqueId::new(
                        serial,
                        0x10203040,
                        0x1234567890abcdef,
                    )),
                )],
            )
        };
        let instances = vec![make(1, None), make(3, Some(0)), make(2, Some(0))];
        let rows = [
            capture_row(1, u32::MAX, "0_001"),
            capture_row(2, 0, "0_002"),
            capture_row(3, 0, "0_003"),
        ]
        .concat();
        assert_eq!(
            native_capture_debug_ids(&instances, &rows).unwrap(),
            ["0_001", "0_003", "0_002"]
        );
        // Native traversal includes an omitted subtree before serialized rows.
        let extra_rows = [
            capture_row(1, u32::MAX, "0_001"),
            capture_row(4, 0, "engine-only"),
            capture_row(2, 0, "0_002"),
            capture_row(3, 0, "0_003"),
            capture_row(5, 1, "engine-only-child"),
        ]
        .concat();
        assert_eq!(
            native_capture_debug_ids(&instances, &extra_rows).unwrap(),
            ["0_001", "0_003", "0_002"]
        );
        // Omitted engine rows can repeat one another's IDs or have no ID.
        // They must not disable an otherwise exact serialized join.
        let mut nil_row = capture_row(0, 1, "engine-only-nil");
        nil_row[..16].fill(0);
        let mut ambiguous_extra_rows = extra_rows.clone();
        ambiguous_extra_rows.extend_from_slice(&capture_row(4, 0, "engine-only-duplicate"));
        ambiguous_extra_rows.extend_from_slice(&nil_row);
        assert_eq!(
            native_capture_debug_ids(&instances, &ambiguous_extra_rows).unwrap(),
            ["0_001", "0_003", "0_002"]
        );
        for (offset, bytes) in [
            (72 + 12, 1u32.to_le_bytes()),  // duplicate UniqueId
            (72 + 64, 1u32.to_le_bytes()),  // cyclic parent
            (144 + 64, 1u32.to_le_bytes()), // valid but wrong parent
            (144 + 68, 1u32.to_le_bytes()), // unknown row layout
        ] {
            let mut changed = rows.clone();
            changed[offset..offset + 4].copy_from_slice(&bytes);
            assert!(native_capture_debug_ids(&instances, &changed).is_err());
        }
        let mut duplicate_debug_id = rows.clone();
        duplicate_debug_id[72 + 16..72 + 64].copy_from_slice(&rows[16..64]);
        assert!(native_capture_debug_ids(&instances, &duplicate_debug_id).is_err());
        let mut unterminated = rows.clone();
        unterminated[16..64].fill(b'a');
        assert!(native_capture_debug_ids(&instances, &unterminated).is_err());
        assert!(native_capture_debug_ids(&instances, &rows[..rows.len() - 1]).is_err());
        let missing = vec![make(1, None), make(4, Some(0)), make(2, Some(0))];
        assert!(native_capture_debug_ids(&missing, &rows).is_err());
        let duplicated = vec![make(1, None), make(2, Some(0)), make(2, Some(0))];
        assert!(native_capture_debug_ids(&duplicated, &rows).is_err());
    }

    fn captured_test_groups(
        flat: &rbx_binary::FlatDom,
    ) -> (Vec<EditorBinaryExportGroup>, EditorBinarySerializationBatch) {
        let groups = flat.root_indices.iter().enumerate().map(|(index, start)| {
            let root = &flat.instances[*start];
            let end = flat.root_indices.get(index + 1).copied().unwrap_or(flat.instances.len());
            serde_json::from_value(json!({"service": root.class.as_str(), "targetPath": [root.class.as_str()],
                "count": flat.instances[*start..end].iter().filter(|item| item.parent_index == Some(*start)).count(),
                "instanceCount": end - start, "classNames": []})).unwrap()
        }).collect::<Vec<EditorBinaryExportGroup>>();
        let batch = EditorBinarySerializationBatch {
            id: "capture".into(),
            services: groups.iter().map(|group| group.service.clone()).collect(),
        };
        (groups, batch)
    }

    #[test]
    fn native_capture_partitions_preserve_cross_service_and_duplicate_identity() {
        let mut dom = RbxWeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let make = |class: &str, name: &str, serial| {
            InstanceBuilder::new(class).with_name(name).with_property(
                "UniqueId",
                rbx_dom_weak::types::UniqueId::new(serial, 0x10203040, 0x1234567890abcdef),
            )
        };
        let workspace = dom.insert(
            root,
            make("Workspace", "Renamed workspace", 1)
                .with_property(
                    "ModelStreamingBehavior",
                    rbx_dom_weak::types::Enum::from_u32(0),
                )
                .with_property("StreamOutBehavior", rbx_dom_weak::types::Enum::from_u32(0))
                .with_property(
                    "StreamingIntegrityMode",
                    rbx_dom_weak::types::Enum::from_u32(0),
                )
                .with_property("StreamingTargetRadius", 1024i32)
                .with_property(
                    "UseNewLuauTypeSolver",
                    rbx_dom_weak::types::Enum::from_u32(0),
                ),
        );
        let storage = dom.insert(root, make("ReplicatedStorage", "ReplicatedStorage", 2));
        let first = dom.insert(workspace, make("Folder", "Same", 3));
        let second = dom.insert(workspace, make("Folder", "Same", 4));
        dom.insert(
            first,
            make("Part", "Payload", 5).with_property("Transparency", 0.0f32),
        );
        let target = dom.insert(
            second,
            make("Part", "Payload", 6).with_property("Transparency", 0.0f32),
        );
        dom.insert(
            storage,
            make("ObjectValue", "Target", 7).with_property("Value", target),
        );
        let mut bytes = Vec::new();
        rbx_binary::to_writer(&mut bytes, &dom, &[workspace, storage]).unwrap();
        let flat = rbx_binary::Deserializer::new()
            .elide_defaults(true)
            .deserialize_flat(bytes.as_slice())
            .unwrap();
        let (groups, batch) = captured_test_groups(&flat);
        let rows = [u32::MAX, u32::MAX, 0, 0, 2, 3, 1]
            .iter()
            .enumerate()
            .flat_map(|(index, parent)| {
                capture_row(index as u32 + 1, *parent, &format!("id{index}"))
            })
            .collect::<Vec<_>>();
        let decode = || {
            decode_native_serialization_batch(
                bytes.clone(),
                &batch,
                &groups,
                Arc::default(),
                Some(rows.clone()),
            )
            .unwrap()
        };
        let mut missing_managed_instance = groups.clone();
        missing_managed_instance[0].instance_count += 1;
        let extra_rows = [rows.clone(), capture_row(8, 0, "engine-only").to_vec()].concat();
        let error = decode_native_serialization_batch(
            bytes.clone(),
            &batch,
            &missing_managed_instance,
            Arc::default(),
            Some(extra_rows),
        )
        .err()
        .expect("An extra native identity cannot replace a missing managed instance");
        assert!(
            error
                .to_string()
                .contains("contains 7 instances; expected 8")
        );
        let mut services = decode();
        assert_eq!(
            services["Workspace"].captured_debug_ids.as_deref().unwrap(),
            ["id0", "id2", "id4", "id3", "id5"]
        );
        assert_eq!(
            services["ReplicatedStorage"]
                .captured_debug_ids
                .as_deref()
                .unwrap(),
            ["id1", "id6"]
        );
        assert_eq!(services["Workspace"].captured_root_properties.len(), 5);
        for instance in &services["Workspace"].instances {
            if instance.class.as_str() == "Part" {
                assert!(
                    !instance
                        .properties
                        .iter()
                        .any(|(name, _)| name.as_str() == "Transparency"),
                    "Keeping service defaults must not expand ordinary instance defaults"
                );
            }
        }
        let storage = &services["ReplicatedStorage"];
        let target = storage.instances[1]
            .properties
            .iter()
            .find(|(name, _)| name.as_str() == "Value")
            .unwrap()
            .1
            .clone();
        let target = rbx_variant_referent(&target).unwrap();
        assert_eq!(
            storage.path_segments_by_ref[&target],
            ["Workspace", "Same", "Payload"]
        );
        assert_eq!(storage.path_ordinals_by_ref[&target], [1, 2, 1]);
        let workspace = services.get_mut("Workspace").unwrap();
        assert_eq!(workspace.instances[0].class.as_str(), "Workspace");
        let captured = workspace.captured_debug_ids.clone().unwrap();
        let order = [0, 4, 3, 2, 1];
        let overlay = order
            .iter()
            .map(|index| Some(captured[*index].clone()))
            .collect::<Vec<_>>();
        match_native_capture_overlay(workspace, &overlay).unwrap();
        assert_eq!(workspace.native_index_by_overlay_index, order);
        for broken in [
            vec![None; 5],
            vec![Some("unknown".into()); 5],
            vec![overlay[0].clone(); 5],
            overlay[..4].to_vec(),
        ] {
            let mut services = decode();
            assert!(
                match_native_capture_overlay(services.get_mut("Workspace").unwrap(), &broken)
                    .is_err()
            );
        }
    }

    #[test]
    fn native_conversion_shares_value_envelopes_without_changing_the_store() -> Result<()> {
        let bridge = crate::studio::bridge::routing_tests::fixture();
        let database = rbx_reflection_database::get()?;
        let dependencies = NativeServiceFinishDependencies {
            bridge: &bridge,
            export_id: "enum-test",
            enum_value_names_by_type: &HashMap::new(),
            database,
            native_filters: &HashMap::new(),
            run_started: Instant::now(),
        };
        let enum_value =
            json!({"_type":"EnumItem","enumType":"Enum.Future","name":"Chosen","value":7});
        let run_context =
            json!({"_type":"EnumItem","enumType":"Enum.RunContext","name":"Client","value":2});
        let group: EditorBinaryExportGroup = serde_json::from_value(json!({
            "service":"Workspace", "targetPath":["Workspace"], "count":3, "instanceCount":4,
            "classNames":["Workspace","Folder","Script"], "rootProperties":{"RootEnum":enum_value},
        }))?;
        let native = NativeServiceDom {
            instances: vec![
                flat_instance(1, None, "Workspace", "Workspace", Vec::new()),
                flat_instance(2, Some(0), "First", "Folder", Vec::new()),
                flat_instance(3, Some(0), "Second", "Folder", Vec::new()),
                flat_instance(4, Some(0), "Script", "Script", Vec::new()),
            ],
            new_index_by_dense_ref: Some(vec![0, 1, 2, 3]),
            native_index_by_overlay_index: vec![0, 1, 2, 3],
            captured_debug_ids: None,
            captured_root_properties: Map::new(),
            path_segments_by_ref: Arc::default(),
            path_ordinals_by_ref: Arc::default(),
        };
        let overlays = (0..4)
            .map(|index| NativeOverlayItem {
                instance_index: index + 1,
                class_index: [0, 1, 1, 2][index],
                properties: if index == 3 {
                    Map::from_iter([("RunContext".into(), run_context.clone())])
                } else if index == 0 {
                    Map::new()
                } else {
                    Map::from_iter([
                        ("FutureProperty".into(), enum_value.clone()),
                        ("FutureFloat".into(), json!({"_type":"Float","value":"inf"})),
                        (
                            "FutureContent".into(),
                            json!({"_type":"Content","value":"rbxassetid://123"}),
                        ),
                    ])
                },
                attributes: Map::new(),
            })
            .collect();
        let (output, _) = convert_native_service_output(
            &dependencies,
            &group,
            native,
            overlays,
            (0..4).map(|index| Some(format!("id{index}"))).collect(),
            Vec::new(),
            0.0,
        )?;
        let state =
            crate::snapshot::export::exported_parts_to_service_state("Workspace", output.parts)?;
        assert_eq!(state.instances[0].properties["RootEnum"], enum_value);
        assert_eq!(state.instances[3].properties["RunContext"], run_context);
        let shared = |index: usize, name: &str| {
            let row = state.native_properties_by_instance.as_ref().unwrap()[index]
                .iter()
                .find(|row| row.name == name)
                .unwrap();
            match &row.value {
                NativeSettingsValue::Shared(value) => value,
                _ => panic!("shared value"),
            }
        };
        for name in ["FutureProperty", "FutureFloat", "FutureContent"] {
            assert!(!state.instances[1].properties.contains_key(name));
            assert!(Arc::ptr_eq(shared(1, name), shared(2, name)));
        }
        let mut json_state = state.clone();
        for (instance, rows) in json_state
            .instances
            .iter_mut()
            .zip(json_state.native_properties_by_instance.as_mut().unwrap())
        {
            rows.retain(|row| {
                if let NativeSettingsValue::Shared(value) = &row.value {
                    instance
                        .properties
                        .insert(row.name.as_str().to_owned(), value.as_ref().clone());
                    false
                } else {
                    true
                }
            });
        }
        assert_eq!(
            crate::settings::bytecode::encode_service_settings_binary(&state)?,
            crate::settings::bytecode::encode_service_settings_binary(&json_state)?,
        );
        Ok(())
    }

    fn flat_instance(
        referent: u128,
        parent_index: Option<usize>,
        name: &str,
        class: &str,
        properties: Vec<(rbx_dom_weak::Ustr, RbxVariant)>,
    ) -> rbx_binary::FlatInstance {
        rbx_binary::FlatInstance {
            referent: RbxRef::some(referent),
            parent_index,
            name: name.to_string(),
            class: class.into(),
            properties,
        }
    }

    #[test]
    fn identity_carriers_map_overlay_rows_to_native_order() {
        let group = EditorBinaryExportGroup {
            service: "Workspace".to_string(),
            target_path: vec!["Workspace".to_string()],
            count: 2,
            instance_count: 3,
            identity_carrier_class: "HumanoidRigDescription".to_string(),
            identity_carrier_prefix: "__ReniumNativeIdentity:test:Workspace:".to_string(),
            identity_carrier_slots: vec!["Chest".to_string(), "HeadBase".to_string()],
            identity_carrier_count: 1,
            script_count: 0,
            class_names: vec!["Folder".to_string()],
            non_archivable_indices: Vec::new(),
            root_properties: Map::new(),
        };
        let identity = decode_native_identity(
            vec![
                flat_instance(1, None, "Workspace", "Folder", Vec::new()),
                flat_instance(2, Some(0), "Second", "Folder", Vec::new()),
                flat_instance(
                    3,
                    None,
                    "__ReniumNativeIdentity:test:Workspace:1",
                    "HumanoidRigDescription",
                    vec![
                        ("Chest".into(), RbxVariant::Ref(RbxRef::some(4))),
                        ("HeadBase".into(), RbxVariant::Ref(RbxRef::some(2))),
                    ],
                ),
                flat_instance(4, Some(0), "First", "Folder", Vec::new()),
            ],
            &group,
            4,
        )
        .unwrap();

        assert_eq!(identity.native_index_by_overlay_index, vec![0, 2, 1]);
        assert_eq!(identity.new_index_by_dense_ref, vec![0, 1, usize::MAX, 2]);
        assert_eq!(
            identity
                .instances
                .iter()
                .map(|instance| instance.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Workspace", "Second", "First"]
        );
    }

    #[test]
    fn script_sources_follow_identity_remapping() {
        let mut sources = SourceBatchMap::default();
        sources.by_index.insert(2, "first".to_string());
        sources.by_index.insert(3, "second".to_string());

        remap_script_source_indices(&mut sources, &[0, 2, 1]).unwrap();

        assert_eq!(sources.by_index.get(&2).map(String::as_str), Some("second"));
        assert_eq!(sources.by_index.get(&3).map(String::as_str), Some("first"));
    }

    #[test]
    fn root_camera_reference_uses_native_order_like_other_overlay_references() {
        let mut root = Map::from_iter([
            (
                "CurrentCamera".into(),
                json!({"_type": "Ref", "debugId": "viewport", "pathSegments": ["Workspace", "Camera"]}),
            ),
            (
                "External".into(),
                json!({"_type": "Ref", "debugId": "other-service"}),
            ),
        ]);
        // Debug IDs have already been reordered from the plugin's traversal.
        normalize_native_overlay_internal_references(
            &mut [],
            Some(&mut root),
            [Some("root"), Some("extra"), Some("viewport")],
        );
        assert_eq!(
            root["CurrentCamera"],
            json!({"_type": "Ref", "instanceIndex": 3})
        );
        assert_eq!(root["External"]["debugId"], "other-service");
    }

    fn plugin_place_group(
        count: usize,
        instance_count: usize,
        carrier_count: usize,
    ) -> EditorBinaryExportGroup {
        EditorBinaryExportGroup {
            service: "Workspace".to_string(),
            target_path: vec!["Workspace".to_string()],
            count,
            instance_count,
            identity_carrier_class: "HumanoidRigDescription".to_string(),
            identity_carrier_prefix: "__ReniumNativeIdentity:Workspace:".to_string(),
            identity_carrier_slots: (1..=22).map(|index| format!("Slot{index}")).collect(),
            identity_carrier_count: carrier_count,
            script_count: 0,
            class_names: vec!["Folder".to_string(), "Part".to_string()],
            non_archivable_indices: Vec::new(),
            root_properties: Map::new(),
        }
    }

    #[test]
    fn large_plugin_place_count_includes_identity_carriers() {
        let group = plugin_place_group(86, 95_855, 4_357);

        assert_eq!(group.count + 1, 87);
        assert_eq!(native_serialized_root_count(&group).unwrap(), 4_444);
    }

    #[test]
    fn plugin_place_reconstruction_removes_only_identity_carrier_roots() {
        let mut source = RbxWeakDom::new(InstanceBuilder::new("DataModel"));
        let data_model = source.root_ref();
        let marker = source.insert(
            data_model,
            InstanceBuilder::new("Folder").with_name("Workspace"),
        );
        let mut top_level_refs = vec![marker];
        for index in 1..=17 {
            let child_builder = if index == 17 {
                InstanceBuilder::new("HumanoidRigDescription")
                    .with_name("__ReniumNativeIdentity:Workspace:1")
            } else {
                InstanceBuilder::new("Folder").with_name(format!("Root{index}"))
            };
            let child = source.insert(data_model, child_builder);
            top_level_refs.push(child);
            if index == 1 {
                for descendant in 1..=6 {
                    source.insert(
                        child,
                        InstanceBuilder::new("Part").with_name(format!("Descendant{descendant}")),
                    );
                }
            }
        }
        for index in 1..=2 {
            let carrier = source.insert(
                data_model,
                InstanceBuilder::new("HumanoidRigDescription")
                    .with_name(format!("__ReniumNativeIdentity:Workspace:{index}")),
            );
            top_level_refs.push(carrier);
        }
        let mut bytes = Vec::new();
        rbx_binary::to_writer(&mut bytes, &source, &top_level_refs).unwrap();
        let mut reconstructed = rbx_binary::from_reader(std::io::Cursor::new(bytes)).unwrap();
        assert_eq!(reconstructed.root().children().len(), 20);

        let groups =
            serialized_service_roots(&mut reconstructed, &[plugin_place_group(17, 24, 2)]).unwrap();
        let (marker_ref, child_refs) = &groups[0];
        for child_ref in child_refs {
            reconstructed.transfer_within(*child_ref, *marker_ref);
        }

        assert_eq!(reconstructed.root().children(), &[*marker_ref]);
        assert_eq!(
            reconstructed
                .get_by_ref(*marker_ref)
                .unwrap()
                .children()
                .len(),
            17
        );
        assert_eq!(reconstructed.descendants_of(*marker_ref).count(), 24);
        assert_eq!(
            reconstructed
                .descendants_of(*marker_ref)
                .filter(|instance| {
                    instance.class.as_str() == "HumanoidRigDescription"
                        && instance.name == "__ReniumNativeIdentity:Workspace:1"
                })
                .count(),
            1
        );
    }
}

struct NativeServiceExportResult {
    output: ServiceExportOutput,
    native_index_by_overlay_index: Vec<usize>,
    metrics: ChunkFetchMetrics,
    compact_expand_ms: f64,
}

struct NativePriorityWorkerGate {
    released: Mutex<bool>,
    ready: Condvar,
}

impl NativePriorityWorkerGate {
    fn new(released: bool) -> Self {
        Self {
            released: Mutex::new(released),
            ready: Condvar::new(),
        }
    }

    fn wait(&self) {
        let mut released = self.released.lock_recover();
        while !*released {
            released = self
                .ready
                .wait(released)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn release(&self) {
        let mut released = self.released.lock_recover();
        if *released {
            return;
        }
        *released = true;
        drop(released);
        self.ready.notify_all();
    }
}

fn decode_native_service_dom(
    bytes: &[u8],
    group: &EditorBinaryExportGroup,
    property_filter: Arc<HashMap<String, HashSet<String>>>,
) -> Result<NativeServiceDom> {
    let decode_started = Instant::now();
    let mut flat = rbx_binary::Deserializer::new()
        .elide_defaults(true)
        .retain_defaults_for_properties(
            crate::rbx::encode::RETAINED_DEFAULT_PROPERTIES
                .iter()
                .map(|name| name.to_string())
                .collect(),
        )
        .retain_defaults_for_classes(HashSet::from([group.service.clone()]))
        .flat_property_filter(property_filter)
        .deserialize_flat(std::io::Cursor::new(bytes))
        .with_context(|| {
            format!(
                "Studio returned an invalid native {} snapshot",
                group.service
            )
        })?;
    log_timing(
        &format!("{}: native binary decode", group.service),
        decode_started,
    );
    if flat.root_indices.len() != native_serialized_root_count(group)? {
        bail!(
            "Studio native {} snapshot contains {} roots; expected {}: Studio changed {} during native export; retry the sync",
            group.service,
            flat.root_indices.len(),
            native_serialized_root_count(group)?,
            group.service
        );
    }
    let marker_index = flat.root_indices[0];
    if marker_index != 0 {
        bail!("Studio native {} marker is out of order", group.service);
    }
    flat.instances[marker_index].class = group.service.as_str().into();
    flat.instances[marker_index].name.clone_from(&group.service);
    for root_index in flat.root_indices.iter().skip(1) {
        let instance = &mut flat.instances[*root_index];
        if instance.class.as_str() != group.identity_carrier_class
            || !instance.name.starts_with(&group.identity_carrier_prefix)
        {
            instance.parent_index = Some(marker_index);
        }
    }
    let serialized_instance_count = native_serialized_instance_count(group)?;
    if flat.instances.len() != serialized_instance_count {
        bail!(
            "Studio native {} snapshot contains {} instances; expected {}: Studio changed {} during native export; retry the sync",
            group.service,
            flat.instances.len(),
            serialized_instance_count,
            group.service
        );
    }
    let identity = decode_native_identity(flat.instances, group, serialized_instance_count)?;
    Ok(NativeServiceDom {
        instances: identity.instances,
        new_index_by_dense_ref: Some(identity.new_index_by_dense_ref),
        native_index_by_overlay_index: identity.native_index_by_overlay_index,
        captured_debug_ids: None,
        captured_root_properties: Map::new(),
        path_segments_by_ref: Arc::new(HashMap::new()),
        path_ordinals_by_ref: Arc::new(HashMap::new()),
    })
}

fn expected_batch_counts(
    groups: &[&EditorBinaryExportGroup],
    captured: bool,
) -> Result<(usize, usize)> {
    let expected_roots = groups.iter().try_fold(0_usize, |total, group| {
        total
            .checked_add(if captured {
                1
            } else {
                native_serialized_root_count(group)?
            })
            .context("Native serialization batch root count overflowed")
    })?;
    let expected_instances = groups.iter().try_fold(0_usize, |total, group| {
        total
            .checked_add(if captured {
                group.instance_count
            } else {
                native_serialized_instance_count(group)?
            })
            .context("Native serialization batch instance count overflowed")
    })?;
    Ok((expected_roots, expected_instances))
}

type CrossServicePaths = (HashMap<RbxRef, Vec<String>>, HashMap<RbxRef, Vec<usize>>);

fn compute_cross_service_paths(
    instances: &[rbx_binary::FlatInstance],
    spans: &[(usize, usize, usize, usize)],
    global_index_by_dense_ref: &[usize],
    owner_by_dense_ref: &[usize],
) -> CrossServicePaths {
    let total_instances = instances.len();
    let mut cross_service_targets = HashSet::new();
    if spans.len() > 1 {
        for (group_index, (start, end, _, _)) in spans.iter().copied().enumerate() {
            for instance in &instances[start..end] {
                for (_, value) in &instance.properties {
                    let Some(dense_index) = rbx_variant_referent(value)
                        .and_then(RbxRef::as_u128)
                        .and_then(|value| usize::try_from(value).ok())
                        .and_then(|value| value.checked_sub(1))
                        .filter(|value| *value < total_instances)
                    else {
                        continue;
                    };
                    if owner_by_dense_ref[dense_index] != group_index {
                        cross_service_targets.insert(global_index_by_dense_ref[dense_index]);
                    }
                }
            }
        }
    }
    let mut path_segments_by_ref = HashMap::with_capacity(cross_service_targets.len());
    let mut path_ordinals_by_ref = HashMap::with_capacity(cross_service_targets.len());
    if !cross_service_targets.is_empty() {
        let mut sibling_counts = AHashMap::<(Option<usize>, &str), usize>::new();
        let mut ordinal_by_global_index = Vec::with_capacity(total_instances);
        for instance in instances {
            let key = (instance.parent_index, instance.name.as_str());
            let ordinal = sibling_counts.entry(key).or_insert(0);
            *ordinal += 1;
            ordinal_by_global_index.push(*ordinal);
        }
        drop(sibling_counts);
        for global_index in cross_service_targets {
            let mut path_segments = Vec::new();
            let mut path_ordinals = Vec::new();
            let mut current_index = Some(global_index);
            while let Some(index) = current_index {
                let instance = &instances[index];
                path_segments.push(instance.name.clone());
                path_ordinals.push(ordinal_by_global_index[index]);
                current_index = instance.parent_index;
            }
            path_segments.reverse();
            path_ordinals.reverse();
            path_segments_by_ref.insert(instances[global_index].referent, path_segments);
            path_ordinals_by_ref.insert(instances[global_index].referent, path_ordinals);
        }
    }
    (path_segments_by_ref, path_ordinals_by_ref)
}

fn decode_native_serialization_batch(
    bytes: Vec<u8>,
    batch: &EditorBinarySerializationBatch,
    service_groups: &[EditorBinaryExportGroup],
    property_filter: Arc<HashMap<String, HashSet<String>>>,
    identity_rows: Option<Vec<u8>>,
) -> Result<HashMap<String, NativeServiceDom>> {
    let _profile = crate::app::profile::span(&format!(
        "{}: decode and partition {} bytes",
        batch.id,
        bytes.len()
    ));
    let groups = batch
        .services
        .iter()
        .map(|service| {
            service_groups
                .iter()
                .find(|group| group.service == *service)
                .with_context(|| {
                    format!(
                        "Native serialization batch {} omitted service {}",
                        batch.id, service
                    )
                })
        })
        .collect::<Result<Vec<_>>>()?;
    let captured = identity_rows.is_some();
    let (expected_roots, expected_instances) = expected_batch_counts(&groups, captured)?;
    let decode_started = Instant::now();
    // Service roots keep their defaults: a saved field without a plugin API is
    // known only through this capture, so its default must arrive explicitly
    // for a stale file value to be corrected.
    let mut flat = match rbx_binary::Deserializer::new()
        .elide_defaults(true)
        .retain_defaults_for_properties(
            crate::rbx::encode::RETAINED_DEFAULT_PROPERTIES
                .iter()
                .map(|name| name.to_string())
                .collect(),
        )
        .retain_defaults_for_classes(groups.iter().map(|group| group.service.clone()).collect())
        .flat_property_filter(property_filter)
        .deserialize_flat(std::io::Cursor::new(bytes.as_slice()))
    {
        Ok(flat) => flat,
        Err(error) => bail!(
            "Studio returned an invalid native serialization batch {}: {}",
            batch.id,
            error
        ),
    };
    log_timing(
        &format!("{}: native binary decode", batch.id),
        decode_started,
    );
    // The flat decoder owns its values. Release the serialized copy before
    // identity joins and partition allocation overlap the overlay workers.
    drop(bytes);
    if flat.root_indices.len() != expected_roots {
        bail!(
            "Studio native serialization batch {} contains {} roots; expected {}: Studio changed the place during native export; retry the sync",
            batch.id,
            flat.root_indices.len(),
            expected_roots
        );
    }
    if flat.instances.len() != expected_instances {
        bail!(
            "Studio native serialization batch {} contains {} instances; expected {}: Studio changed the place during native export; retry the sync",
            batch.id,
            flat.instances.len(),
            expected_instances
        );
    }
    let identities = crate::app::profile::span("native capture validate every identity");
    let captured_debug_ids = identity_rows
        .as_deref()
        .map(|rows| native_capture_debug_ids(&flat.instances, rows))
        .transpose()?;
    drop(identity_rows);
    drop(identities);
    let references =
        crate::app::profile::span("native capture partition bounds and cross-service references");
    let mut spans = Vec::with_capacity(groups.len());
    let mut root_offset = 0;
    let mut expected_start = 0;
    for group in &groups {
        let root_end = root_offset
            + if captured {
                1
            } else {
                native_serialized_root_count(group)?
            };
        let start = flat.root_indices[root_offset];
        let end = flat
            .root_indices
            .get(root_end)
            .copied()
            .unwrap_or(flat.instances.len());
        if start != expected_start
            || end <= start
            || flat.root_indices[root_offset..root_end]
                .iter()
                .any(|root| *root < start || *root >= end)
        {
            bail!(
                "Studio native {} batch partition is out of order",
                group.service
            );
        }
        let serialized_instance_count = if captured {
            group.instance_count
        } else {
            native_serialized_instance_count(group)?
        };
        if end - start != serialized_instance_count {
            bail!(
                "Studio native {} batch partition contains {} instances; expected {}",
                group.service,
                end - start,
                serialized_instance_count
            );
        }
        let marker = &flat.instances[start];
        if marker.parent_index.is_some()
            || marker.class.as_str()
                != if captured {
                    group.service.as_str()
                } else {
                    "Folder"
                }
            || !captured && marker.name != group.service
        {
            bail!("Studio native {} batch marker is invalid", group.service);
        }
        if captured {
            flat.instances[start].name.clone_from(&group.service);
        }
        spans.push((start, end, root_offset, root_end));
        root_offset = root_end;
        expected_start = end;
    }
    let total_instances = flat.instances.len();
    let mut global_index_by_dense_ref = vec![usize::MAX; total_instances];
    let mut owner_by_dense_ref = vec![usize::MAX; total_instances];
    for (group_index, (start, end, _, _)) in spans.iter().copied().enumerate() {
        for global_index in start..end {
            let dense_index = flat.instances[global_index]
                .referent
                .as_u128()
                .and_then(|value| usize::try_from(value).ok())
                .and_then(|value| value.checked_sub(1))
                .filter(|value| *value < total_instances)
                .context("Native serialization batch contains an invalid dense referent")?;
            if global_index_by_dense_ref[dense_index] != usize::MAX {
                bail!("Native serialization batch contains a duplicate dense referent");
            }
            global_index_by_dense_ref[dense_index] = global_index;
            owner_by_dense_ref[dense_index] = group_index;
        }
    }
    if global_index_by_dense_ref.contains(&usize::MAX) {
        bail!("Native serialization batch has an incomplete dense referent map");
    }
    let (path_segments_by_ref, path_ordinals_by_ref) = compute_cross_service_paths(
        &flat.instances,
        &spans,
        &global_index_by_dense_ref,
        &owner_by_dense_ref,
    );
    let path_segments_by_ref = Arc::new(path_segments_by_ref);
    let path_ordinals_by_ref = Arc::new(path_ordinals_by_ref);
    drop(global_index_by_dense_ref);
    drop(owner_by_dense_ref);
    drop(references);
    let root_indices = flat.root_indices;
    let mut source_instances = flat.instances.into_iter();
    let mut captured_debug_ids = captured_debug_ids.map(Vec::into_iter);
    let mut doms = HashMap::with_capacity(groups.len());
    for (group_index, group) in groups.into_iter().enumerate() {
        let _service = crate::app::profile::span(&format!(
            "{}: partition {} native instances",
            group.service, group.instance_count
        ));
        let (start, end, root_start, root_end) = spans[group_index];
        let mut instances = source_instances
            .by_ref()
            .take(end - start)
            .collect::<Vec<_>>();
        if instances.len() != end - start {
            bail!(
                "Studio native {} batch partition is incomplete",
                group.service
            );
        }
        let partition_len = instances.len();
        for instance in &mut instances {
            if let Some(parent_index) = instance.parent_index {
                instance.parent_index = Some(
                    parent_index
                        .checked_sub(start)
                        .filter(|parent| *parent < partition_len)
                        .with_context(|| {
                            format!(
                                "Studio native {} batch parent leaves its partition",
                                group.service
                            )
                        })?,
                );
            }
        }
        instances[0].class = group.service.as_str().into();
        instances[0].name.clone_from(&group.service);
        for root_index in &root_indices[root_start + 1..root_end] {
            let instance = &mut instances[*root_index - start];
            if instance.class.as_str() != group.identity_carrier_class
                || !instance.name.starts_with(&group.identity_carrier_prefix)
            {
                instance.parent_index = Some(0);
            }
        }
        let (identity, captured_debug_ids) = if let Some(ids) = &mut captured_debug_ids {
            anyhow::ensure!(
                instances.len() == group.instance_count,
                "Native captured {} instance count changed",
                group.service
            );
            let mut new_index_by_dense_ref = vec![usize::MAX; total_instances];
            for (index, instance) in instances.iter().enumerate() {
                // The complete dense map was validated before partitioning.
                new_index_by_dense_ref[instance.referent.as_u128().unwrap() as usize - 1] = index;
            }
            (
                NativeIdentityOutput {
                    instances,
                    native_index_by_overlay_index: Vec::new(),
                    new_index_by_dense_ref,
                },
                Some(ids.by_ref().take(end - start).collect()),
            )
        } else {
            (
                decode_native_identity(instances, group, total_instances)?,
                None,
            )
        };
        let mut captured_root_properties = Map::new();
        if captured {
            let database = rbx_reflection_database::get()?;
            for &name in crate::editor::native_roots::capture_properties(&group.service) {
                let saved_name = crate::rbx::encode::rbx_serialized_property_name_for_logical(
                    database,
                    &group.service,
                    name,
                )
                .unwrap_or(name);
                let value = identity.instances[0]
                    .properties
                    .iter()
                    .find(|(property, _)| property.as_str() == saved_name)
                    .with_context(|| format!("Native capture omitted {}.{name}", group.service))?;
                let descriptor = crate::rbx::encode::rbx_model_property_descriptor(
                    database,
                    &group.service,
                    name,
                )
                .with_context(|| {
                    format!("Native capture has no schema for {}.{name}", group.service)
                })?;
                let value = crate::rbx::decode::rbx_variant_to_settings_json(
                    &value.1,
                    Some(descriptor),
                    database,
                    &BytecodeModelImportRefs::default(),
                )
                .with_context(|| {
                    format!("Native capture cannot decode {}.{name}", group.service)
                })?;
                captured_root_properties.insert(name.into(), value);
            }
        }
        if doms
            .insert(
                group.service.clone(),
                NativeServiceDom {
                    instances: identity.instances,
                    new_index_by_dense_ref: Some(identity.new_index_by_dense_ref),
                    native_index_by_overlay_index: identity.native_index_by_overlay_index,
                    captured_debug_ids,
                    captured_root_properties,
                    path_segments_by_ref: Arc::clone(&path_segments_by_ref),
                    path_ordinals_by_ref: Arc::clone(&path_ordinals_by_ref),
                },
            )
            .is_some()
        {
            bail!("Native serialization batch duplicated {}", group.service);
        }
    }
    if source_instances.next().is_some() {
        bail!("Native serialization batch contains trailing instances");
    }
    anyhow::ensure!(
        captured_debug_ids.is_none_or(|mut ids| ids.next().is_none()),
        "Native serialization batch contains trailing identities"
    );
    Ok(doms)
}

fn match_native_capture_overlay(
    native: &mut NativeServiceDom,
    debug_ids: &[Option<String>],
) -> Result<()> {
    let Some(captured) = native.captured_debug_ids.take() else {
        return Ok(());
    };
    let _profile = crate::app::profile::span(&format!(
        "native overlay join {} captured identities",
        captured.len()
    ));
    anyhow::ensure!(
        debug_ids.len() == captured.len(),
        "Native capture overlay identity count changed"
    );
    let mut by_id = captured
        .iter()
        .enumerate()
        .map(|(index, id)| (id.as_str(), index))
        .collect::<AHashMap<_, _>>();
    let indices = debug_ids
        .iter()
        .map(|id| {
            let id = id
                .as_deref()
                .context("Native capture overlay omitted an identity")?;
            by_id
                .remove(id)
                .context("Native capture overlay contains an unknown or duplicate identity")
        })
        .collect::<Result<Vec<_>>>()?;
    anyhow::ensure!(by_id.is_empty(), "Native capture overlay omitted instances");
    native.native_index_by_overlay_index = indices;
    Ok(())
}

fn native_overlay_reference_debug_id(value: &Value) -> Option<&str> {
    let object = value.as_object()?;
    (object.get("_type").and_then(Value::as_str) == Some("Ref"))
        .then(|| object.get("debugId").and_then(Value::as_str))
        .flatten()
}

fn normalize_native_overlay_internal_references<'a>(
    overlays: &mut [NativeOverlayItem],
    root_properties: Option<&mut Map<String, Value>>,
    debug_ids: impl IntoIterator<Item = Option<&'a str>>,
) {
    let requested = overlays
        .iter()
        .flat_map(|overlay| overlay.properties.values())
        .chain(root_properties.as_deref().into_iter().flat_map(Map::values))
        .filter_map(native_overlay_reference_debug_id)
        .collect::<HashSet<_>>();
    if requested.is_empty() {
        return;
    }
    let internal_indices = debug_ids
        .into_iter()
        .enumerate()
        .filter_map(|(index, debug_id)| {
            let debug_id = debug_id?;
            requested
                .contains(debug_id)
                .then(|| (debug_id.to_string(), index + 1))
        })
        .collect::<HashMap<_, _>>();
    drop(requested);
    if internal_indices.is_empty() {
        return;
    }
    for value in overlays
        .iter_mut()
        .flat_map(|overlay| overlay.properties.values_mut())
        .chain(root_properties.into_iter().flat_map(Map::values_mut))
    {
        let Some(instance_index) = native_overlay_reference_debug_id(value)
            .and_then(|debug_id| internal_indices.get(debug_id))
            .copied()
        else {
            continue;
        };
        *value = json!({
            "_type": "Ref",
            "instanceIndex": instance_index,
        });
    }
}

fn reorder_overlay_items<T>(
    items: Vec<T>,
    native_index_by_overlay_index: &[usize],
    label: &str,
) -> Result<Vec<T>> {
    if items.len() != native_index_by_overlay_index.len() {
        bail!("Native {label} index map has the wrong length");
    }
    let mut reordered = Vec::with_capacity(items.len());
    reordered.resize_with(items.len(), || None);
    for (overlay_index, item) in items.into_iter().enumerate() {
        let slot = native_index_by_overlay_index
            .get(overlay_index)
            .and_then(|index| reordered.get_mut(*index))
            .with_context(|| format!("Native {label} index map is out of range"))?;
        if slot.replace(item).is_some() {
            bail!("Native {label} index map contains a duplicate index");
        }
    }
    reordered
        .into_iter()
        .map(|item| item.with_context(|| format!("Native {label} index map is incomplete")))
        .collect()
}

fn remap_native_overlay_items(
    items: &mut [NativeOverlayItem],
    native_index_by_overlay_index: &[usize],
) -> Result<()> {
    for item in items {
        let overlay_index = item
            .instance_index
            .checked_sub(1)
            .context("Native overlay instance index is zero")?;
        item.instance_index = native_index_by_overlay_index
            .get(overlay_index)
            .copied()
            .context("Native overlay instance index is out of range")?
            + 1;
    }
    Ok(())
}

fn remap_script_source_indices(
    source_map: &mut SourceBatchMap,
    native_index_by_overlay_index: &[usize],
) -> Result<()> {
    let by_overlay_index = std::mem::take(&mut source_map.by_index);
    source_map.by_index.reserve(by_overlay_index.len());
    for (overlay_index, source) in by_overlay_index {
        let native_index = overlay_index
            .checked_sub(1)
            .and_then(|index| native_index_by_overlay_index.get(index))
            .copied()
            .context("Script source instance index is out of range")?
            + 1;
        if source_map.by_index.insert(native_index, source).is_some() {
            bail!("Script source identity map contains a duplicate index");
        }
    }
    Ok(())
}

fn convert_native_service_output(
    dependencies: &NativeServiceFinishDependencies<'_, '_>,
    group: &EditorBinaryExportGroup,
    native: NativeServiceDom,
    mut overlay_instances: Vec<NativeOverlayItem>,
    debug_ids: Vec<Option<String>>,
    settings_ids: Vec<(usize, String)>,
    export_started_ms: f64,
) -> Result<(ServiceExportOutput, Vec<usize>)> {
    let prepare = crate::app::profile::span(&format!(
        "{}: prepare overlay identity and reference maps",
        group.service
    ));
    let NativeServiceDom {
        instances: native_instances,
        new_index_by_dense_ref,
        native_index_by_overlay_index,
        path_segments_by_ref,
        path_ordinals_by_ref,
        captured_debug_ids,
        captured_root_properties,
    } = native;
    // The overlay identity join is complete; conversion keeps the overlay's
    // owned identities, not a second copy from the native capture.
    drop(captured_debug_ids);
    if debug_ids.len() != native_instances.len() {
        bail!(
            "Native debug ids contain {} {} instances; expected {}",
            debug_ids.len(),
            group.service,
            native_instances.len()
        );
    }
    let debug_ids = reorder_overlay_items(debug_ids, &native_index_by_overlay_index, "debug id")?;
    let mut root_properties = group.root_properties.clone();
    root_properties.extend(captured_root_properties);
    normalize_native_overlay_internal_references(
        &mut overlay_instances,
        Some(&mut root_properties),
        debug_ids.iter().map(|debug_id| debug_id.as_deref()),
    );
    let new_index_by_dense_ref =
        new_index_by_dense_ref.context("Native snapshot omitted its dense referent map")?;
    let mut settings_id_by_dense_index = vec![None; native_instances.len()];
    for (index, settings_id) in settings_ids {
        let slot = settings_id_by_dense_index
            .get_mut(index)
            .context("Native settings id index is out of range")?;
        if slot.replace(settings_id).is_some() {
            bail!("Native settings id index {} is duplicated", index + 1);
        }
    }
    let settings_id_by_index = reorder_overlay_items(
        settings_id_by_dense_index,
        &native_index_by_overlay_index,
        "settings id",
    )?;
    let mut non_archivable_by_dense_index = vec![false; native_instances.len()];
    for &instance_index in &group.non_archivable_indices {
        let index = instance_index
            .checked_sub(1)
            .filter(|index| *index < non_archivable_by_dense_index.len())
            .context("Native non-Archivable instance index is out of range")?;
        if std::mem::replace(&mut non_archivable_by_dense_index[index], true) {
            bail!("Native non-Archivable instance index {instance_index} is duplicated");
        }
    }
    let non_archivable_by_index = reorder_overlay_items(
        non_archivable_by_dense_index,
        &native_index_by_overlay_index,
        "non-Archivable",
    )?;
    let mut overlay_by_dense_index = Vec::with_capacity(native_instances.len());
    overlay_by_dense_index.resize_with(native_instances.len(), || None);
    for overlay in overlay_instances {
        let index = overlay
            .instance_index
            .checked_sub(1)
            .filter(|index| *index < overlay_by_dense_index.len())
            .context("Native overlay instance index is out of range")?;
        if overlay_by_dense_index[index].replace(overlay).is_some() {
            bail!("Native overlay instance index {} is duplicated", index + 1);
        }
    }
    let overlay_by_index = reorder_overlay_items(
        overlay_by_dense_index,
        &native_index_by_overlay_index,
        "overlay",
    )?;
    let refs = BytecodeModelImportRefs {
        settings_id_by_ref: HashMap::new(),
        path_segments_by_ref,
        path_ordinals_by_ref,
        new_index_by_ref: HashMap::new(),
        new_index_by_dense_ref: Some(new_index_by_dense_ref),
        path_segments_by_index: Vec::new(),
    };
    drop(prepare);
    let conversion_started = Instant::now();
    let shared_values = crate::snapshot::native_values::NativeValuePool::default();
    type NativeOverlayZipItem = (
        (
            (rbx_binary::FlatInstance, Option<NativeOverlayItem>),
            Option<String>,
        ),
        Option<String>,
    );
    let convert_one =
        |shared_values: &mut crate::snapshot::native_values::NativeValueCache<'_>,
         (index, (((rbx_instance, overlay), debug_id), transported_settings_id)): (
            usize,
            NativeOverlayZipItem,
        )|
         -> Result<(SnapshotInstance, Vec<NativeSettingsProperty>)> {
            let parent_index = rbx_instance.parent_index.map(|parent| parent + 1);
            let native_filter = dependencies.native_filters.get(rbx_instance.class.as_str());
            let unscriptable_root_fields = if index == 0 {
                crate::rbx::decode::native_unscriptable_root_fields(
                    rbx_instance.class.as_str(),
                    rbx_instance
                        .properties
                        .iter()
                        .map(|(property_name, variant)| (property_name, variant)),
                    dependencies.database,
                    &refs,
                )
            } else {
                Map::new()
            };
            let (mut native_properties, mut properties, mut attributes, source) =
                rbx_properties_to_native_settings_records(
                    rbx_instance.class.as_str(),
                    rbx_instance
                        .properties
                        .iter()
                        .map(|(property_name, variant)| (property_name, variant)),
                    dependencies.database,
                    &refs,
                    native_filter,
                );
            if native_filter.is_some_and(|filter| filter.reconstruct_decal_color_map) {
                let value = properties
                    .get("TextureContent")
                    .cloned()
                    .unwrap_or_else(|| Value::String(String::new()));
                properties.insert("ColorMapContent".to_string(), value);
            }
            if native_filter.is_some_and(|filter| filter.reconstruct_weld_enabled)
                && let Some(raw_state) = properties.remove("State")
            {
                let state =
                    json_i64(&raw_state).context("WeldConstraint.State was not an integer")?;
                native_properties.push(NativeSettingsProperty {
                    name: "State".into(),
                    value: NativeSettingsValue::Int(state),
                });
                if state == 0 {
                    properties.insert("Enabled".to_string(), Value::Bool(false));
                }
            }
            if index == 0 {
                native_properties.clear();
                attributes.retain(|name, _| !name.starts_with("RBX"));
                let tags = properties.remove("Tags");
                properties.clone_from(&root_properties);
                if let Some(tags) = tags {
                    properties.insert("Tags".to_string(), tags);
                }
                for (name, value) in unscriptable_root_fields {
                    properties.entry(name).or_insert(value);
                }
            }
            if let Some(source) = source {
                properties.insert("Source".to_string(), Value::String(source));
            }
            if let Some(overlay) = overlay {
                let overlay_class = group
                    .class_names
                    .get(overlay.class_index)
                    .context("Native overlay class index is out of range")?;
                if overlay_class.as_str() != rbx_instance.class.as_str() {
                    let native_unique_id = rbx_instance
                        .properties
                        .iter()
                        .find(|(name, _)| name.as_str() == "UniqueId")
                        .map(|(_, value)| format!("{value:?}"));
                    bail!(
                        "Native snapshot and overlay disagree at {} flat instance {}: native class {}, overlay class {}, overlay instance {}, native unique id {:?}, overlay debug id {:?}",
                        group.service,
                        index + 1,
                        rbx_instance.class,
                        overlay_class,
                        overlay.instance_index,
                        native_unique_id,
                        debug_id,
                    );
                }
                let mut overlay_properties = overlay.properties;
                overlay_properties.remove("Source");
                if !overlay_properties.is_empty() {
                    native_properties.retain(|property| {
                        !overlay_properties.contains_key(property.name.as_str())
                    });
                }
                properties.extend(overlay_properties);
                attributes.extend(overlay.attributes);
            }
            if non_archivable_by_index[index] {
                native_properties.retain(|property| property.name != "Archivable");
                properties.insert("Archivable".to_string(), Value::Bool(false));
            }
            if index != 0 {
                shared_values.compact(&mut properties, &mut native_properties, |name| {
                    crate::rbx::decode::native_property_keeps_json(
                        rbx_instance.class.as_str(),
                        name,
                        native_filter,
                    )
                });
            }
            native_properties.shrink_to_fit();
            Ok((
                SnapshotInstance {
                    name: rbx_instance.name,
                    class_name: rbx_instance.class,
                    properties,
                    attributes,
                    debug_id: debug_id.filter(|value| !value.is_empty()),
                    transported_settings_id,
                    instance_index: Some(index + 1),
                    parent_index,
                    ..Default::default()
                },
                native_properties,
            ))
        };
    let (instances, native_properties_by_instance): (
        Vec<SnapshotInstance>,
        Vec<Vec<NativeSettingsProperty>>,
    ) = if native_instances.len() < 4096 {
        let mut local = shared_values.local();
        let mut instances = Vec::with_capacity(native_instances.len());
        let mut native_properties_by_instance = Vec::with_capacity(native_instances.len());
        for item in native_instances
            .into_iter()
            .zip(overlay_by_index)
            .zip(debug_ids)
            .zip(settings_id_by_index)
            .enumerate()
        {
            let (inst, props) = convert_one(&mut local, item)?;
            instances.push(inst);
            native_properties_by_instance.push(props);
        }
        (instances, native_properties_by_instance)
    } else {
        native_instances
            .into_par_iter()
            .zip(overlay_by_index.into_par_iter())
            .zip(debug_ids.into_par_iter())
            .zip(settings_id_by_index.into_par_iter())
            .enumerate()
            .map_init(|| shared_values.local(), convert_one)
            .collect::<Result<_>>()?
    };
    log_timing(
        &format!("{}: native instance conversion", group.service),
        conversion_started,
    );
    let export_end_ms = elapsed_ms(dependencies.run_started);
    Ok((
        ServiceExportOutput {
            parts: ExportedSnapshotParts {
                class_defaults: Value::Object(Map::new()),
                instances,
                native_properties_by_instance: Some(native_properties_by_instance),
            },
            span: ServiceExecutionSpan {
                service: group.service.clone(),
                export_start_ms: export_started_ms,
                export_end_ms,
            },
        },
        native_index_by_overlay_index,
    ))
}

pub(crate) fn editor_binary_export_parts<'a>(
    bridge: &'a BridgeServer,
    requested_services: &[String],
    run_started: Instant,
    on_output: &mut (impl FnMut(ServiceExportOutput) -> Result<()> + Send),
    on_serialization_complete: &mut (impl FnMut() -> Result<()> + Send),
) -> Result<EditorBinaryExportFinishGuard<'a>> {
    let ((guard, mut report), unavailable) = export_with_fallback(
        |native| {
            editor_binary_export_parts_once(
                bridge,
                requested_services,
                run_started,
                on_output,
                on_serialization_complete,
                if native {
                    BinaryExportMode::NativeCapture
                } else {
                    BinaryExportMode::PluginSerialization
                },
            )
        },
        |error| {
            crate::app::output::log_global(
                3,
                format_args!(
                    "[renium] native capture unavailable after {} attempt(s); using Studio export fallback: {}",
                    error.attempts, error.reason
                ),
            )
        },
    )?;
    if let Some(unavailable) = unavailable {
        report = Some(CaptureReport {
            attempts: unavailable.attempts,
            verdict: "degraded",
            fallback: Some("plugin-export"),
            reason: Some(unavailable.reason),
        });
    }
    if let Some(report) = report {
        record_report(report);
    }
    Ok(guard)
}

fn editor_binary_export_parts_once<'a>(
    bridge: &'a BridgeServer,
    requested_services: &[String],
    run_started: Instant,
    on_output: &mut (impl FnMut(ServiceExportOutput) -> Result<()> + Send),
    on_serialization_complete: &mut (impl FnMut() -> Result<()> + Send),
    mode: BinaryExportMode,
) -> Result<(EditorBinaryExportFinishGuard<'a>, Option<CaptureReport>)> {
    let export_started_ms = elapsed_ms(run_started);
    let begin_started = Instant::now();
    let export = begin_editor_binary_export_for_runtime(
        bridge,
        true,
        Some(requested_services),
        Some(requested_services),
        false,
        None,
        mode,
    )?;
    let finish_guard = EditorBinaryExportFinishGuard {
        bridge,
        export_id: export.export_id.clone(),
        #[cfg(windows)]
        attribute_guard: export.attribute_guard,
    };
    log_timing("native editor export begin", begin_started);

    let database = rbx_reflection_database::get().context("Failed to load Roblox reflection DB")?;
    let native_filters = export
        .property_schema_by_class
        .keys()
        .map(|class_name| {
            (
                class_name.clone(),
                native_property_filter(database, class_name),
            )
        })
        .collect::<HashMap<_, _>>();
    let native_decode_filter = Arc::new(HashMap::new());
    let (overlay_schema, direct_overlay_schema, conditional_ref_schema) =
        native_overlay_property_schemas(
            database,
            &export.property_schema_by_class,
            &native_filters,
        );
    if verbose_timing_logs() {
        let property_count = overlay_schema.values().map(Vec::len).sum::<usize>();
        let mesh_part = overlay_schema
            .get("MeshPart")
            .map(|entries| {
                entries
                    .iter()
                    .map(|entry| entry.name.as_str())
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .unwrap_or_default();
        println!(
            "[renium] native editor overlay schema: classes={}, properties={}, MeshPart=[{}]",
            overlay_schema.len(),
            property_count,
            mesh_part
        );
    }
    let stream_started = Instant::now();
    let export_id = export
        .export_id
        .as_deref()
        .context("Native export id is missing")?;
    let overlay_names = overlay_property_names_value(&overlay_schema, &native_filters);
    let direct_overlay_names =
        overlay_property_names_value(&direct_overlay_schema, &native_filters);
    let requested_groups = requested_services
        .iter()
        .map(|service| {
            export
                .groups
                .iter()
                .find(|group| group.service == *service)
                .with_context(|| format!("Native export omitted {service}"))
        })
        .collect::<Result<Vec<_>>>()?;
    let worker_count = bridge
        .channel_count()
        .max(1)
        .min(requested_groups.len().max(1));
    let serialization_batch_by_service = export
        .serialization_batches
        .iter()
        .flat_map(|batch| {
            batch
                .services
                .iter()
                .map(move |service| (service.as_str(), batch))
        })
        .collect::<HashMap<_, _>>();
    let native_serialization_batches = export
        .serialization_batches
        .iter()
        .map(|batch| {
            (
                batch.id.as_str(),
                OnceLock::<Result<Mutex<HashMap<String, NativeServiceDom>>, String>>::new(),
            )
        })
        .collect::<HashMap<_, _>>();
    #[cfg(windows)]
    let captured_native_services =
        OnceLock::<Result<Mutex<HashMap<String, NativeServiceDom>>, Arc<anyhow::Error>>>::new();
    #[cfg(windows)]
    let capture_attempts = std::sync::atomic::AtomicUsize::new(0);
    let native_capture = export.native_capture;
    let fetch_overlay = |group: &EditorBinaryExportGroup| {
        let _profile = crate::app::profile::span(&format!(
            "{}: fetch and decode native overlay",
            group.service
        ));
        let selective_refs = group.instance_count >= NATIVE_SERIALIZATION_SERVICE_LIMIT
            && group
                .class_names
                .iter()
                .any(|class_name| conditional_ref_schema.contains_key(class_name));
        fetch_native_overlay_batches(
            bridge,
            NativeOverlayRequest {
                service: &group.service,
                start_index: 1,
                take_count: group.instance_count,
                instance_count: group.instance_count,
                overlay_id: export_id,
                overlay_variant: if selective_refs { "direct" } else { "combined" },
                include_debug_ids: true,
                overlay_names: if selective_refs {
                    &direct_overlay_names
                } else {
                    &overlay_names
                },
                overlay_schema: if selective_refs {
                    &direct_overlay_schema
                } else {
                    &overlay_schema
                },
                enum_value_names_by_type: &export.enum_value_names_by_type,
                class_names: &group.class_names,
            },
        )
    };
    // The whole capture has no per-service transport to overlap. Keep the
    // existing bounded overlay workers busy instead of waiting for that capture
    // after each service. Receivers retain errors and the export guard's lifetime.
    let mut overlay_queue = VecDeque::new();
    let mut overlay_receivers = HashMap::new();
    if native_capture {
        for group in &requested_groups {
            let (sender, receiver) = mpsc::sync_channel::<Result<NativeOverlayFetch>>(1);
            overlay_queue.push_back((*group, sender));
            overlay_receivers.insert(group.service.as_str(), Mutex::new(receiver));
        }
    }
    let overlay_queue = Mutex::new(overlay_queue);
    let mut batched_groups = requested_groups
        .iter()
        .filter(|group| {
            group.instance_count < NATIVE_SERIALIZATION_SERVICE_LIMIT
                && !serialization_batch_by_service.contains_key(group.service.as_str())
        })
        .copied()
        .collect::<Vec<_>>();
    if native_capture || batched_groups.len() < 2 {
        batched_groups.clear();
    }
    let batched_service_names = batched_groups
        .iter()
        .map(|group| group.service.clone())
        .collect::<Vec<_>>();
    let batched_service_set = batched_service_names
        .iter()
        .cloned()
        .collect::<HashSet<_>>();
    let native_binary_batches = OnceLock::<Result<Arc<NativeBinaryBatches>, String>>::new();
    let finish_dependencies = NativeServiceFinishDependencies {
        bridge,
        export_id,
        enum_value_names_by_type: &export.enum_value_names_by_type,
        database,
        native_filters: &native_filters,
        run_started,
    };
    let mut metrics = ChunkFetchMetrics::default();
    let mut compact_expand_ms = 0.0;
    let serialization_complete_signal = AtomicBool::new(false);
    let mut serialization_complete = false;
    let priority_worker_count = if !native_capture
        && worker_count == 4
        && requested_groups
            .first()
            .is_some_and(|group| group.instance_count >= 25_000)
    {
        2
    } else {
        worker_count
    };
    let requested_groups_empty = requested_groups.is_empty();
    let priority_groups = requested_groups
        .iter()
        .take(priority_worker_count)
        .copied()
        .collect::<Vec<_>>();
    let service_queue = Mutex::new(
        requested_groups
            .into_iter()
            .skip(priority_worker_count)
            .collect::<VecDeque<_>>(),
    );
    let priority_gate = NativePriorityWorkerGate::new(priority_worker_count == worker_count);
    #[cfg(windows)]
    let capture_serialized = CaptureSignal::new(!native_capture || requested_groups_empty);
    let dispatch_overlay = |(group, sender): (
        &EditorBinaryExportGroup,
        mpsc::SyncSender<Result<NativeOverlayFetch>>,
    )| {
        let _ = sender.send(fetch_overlay(group));
    };
    thread::scope(|overlay_scope| {
        #[cfg_attr(not(windows), allow(clippy::let_unit_value))]
        let _capture_signal_guard = begin_capture_overlay_workers(
            overlay_scope,
            native_capture,
            requested_groups_empty,
            worker_count,
            #[cfg(windows)]
            &capture_serialized,
            &overlay_queue,
            &dispatch_overlay,
        );
        // Identity and binary reads share the existing export fence. Start both
        // before waiting so a queued native identity read does not idle all the
        // binary/overlay workers. A verified-unavailable locator or a validated
        // capture with ambiguous UniqueIds, or a verified identity-read deadline,
        // permits a fresh plugin export with its fallback reason recorded.
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let identity_worker = overlay_scope.spawn(move || {
            if mode == BinaryExportMode::PluginSerialization {
                return Ok(None);
            }
            let pid = studio_pid_for_bridge(bridge)?;
            let title = studio_title_for_bridge(bridge, pid)?;
            serializer::capture_identities(pid, &title, requested_services, Duration::from_secs(3))
                .map_err(|error| capture_join_error(pid, 1, error))
        });
        let fetch_overlay = &fetch_overlay;
        let overlay_receivers = &overlay_receivers;
        let conditional_ref_schema = &conditional_ref_schema;
        let enum_value_names_by_type = &export.enum_value_names_by_type;
        let native_decode_filter = &native_decode_filter;
        let priority_groups = &priority_groups;
        let service_queue = &service_queue;
        let priority_gate = &priority_gate;
        let batched_service_names = &batched_service_names;
        let batched_service_set = &batched_service_set;
        let native_binary_batches = &native_binary_batches;
        let serialization_batch_by_service = &serialization_batch_by_service;
        let native_serialization_batches = &native_serialization_batches;
        #[cfg(windows)]
        let captured_native_services = &captured_native_services;
        #[cfg(windows)]
        let capture_attempts = &capture_attempts;
        #[cfg(windows)]
        let capture_serialized = &capture_serialized;
        let serialization_complete_signal = &serialization_complete_signal;
        let service_groups = &export.groups;
        let finish_dependencies = &finish_dependencies;
        run_workers_and_drain(
            worker_count,
            |worker_index, sender: mpsc::Sender<Result<NativeServiceExportResult>>| {
                if worker_index >= priority_worker_count {
                    priority_gate.wait();
                }
                let mut priority_release = OnDrop::new(|| {
                    if priority_worker_count < worker_count && worker_index == 0 {
                        priority_gate.release();
                    }
                });
                let mut priority_service = priority_groups.get(worker_index).copied();
                loop {
                    let service = priority_service
                        .take()
                        .or_else(|| service_queue.lock_recover().pop_front());
                    let Some(group) = service else {
                        break;
                    };
                    let result = thread::scope(
                        |reference_scope| -> Result<NativeServiceExportResult> {
                            // Root reads use the same active export guard, but must
                            // not hold up unrelated binary decoding and file writes.
                            #[cfg(any(windows, target_os = "macos"))]
                            let root_capture = (!native_capture
                                && !crate::editor::native_roots::capture_properties(
                                    &group.service,
                                )
                                .is_empty())
                            .then(|| {
                                reference_scope.spawn(move || -> Result<EditorBinaryExportGroup> {
                                    let mut captured = group.clone();
                                    capture_native_service_root_properties(
                                        bridge,
                                        None,
                                        std::slice::from_mut(&mut captured),
                                    )?;
                                    Ok(captured)
                                })
                            });
                            let selective_refs = group.instance_count
                                >= NATIVE_SERIALIZATION_SERVICE_LIMIT
                                && group.class_names.iter().any(|class_name| {
                                    conditional_ref_schema.contains_key(class_name)
                                });
                            let (reference_sender, reference_receiver) = mpsc::sync_channel(1);
                            let (native, overlay) = rayon::join(
                                || -> Result<NativeServiceFetch> {
                                    let (native, one_chunk) = if native_capture {
                                        #[cfg(windows)]
                                        {
                                            let captured =
                                                captured_native_services.get_or_init(|| {
                                                    capture_native_export(
                                                        bridge,
                                                        service_groups,
                                                        Arc::clone(native_decode_filter),
                                                        serialization_complete_signal,
                                                        capture_attempts,
                                                        capture_serialized,
                                                    )
                                                    .map_err(Arc::new)
                                                });
                                            let captured = match captured {
                                                Ok(captured) => captured,
                                                Err(error) => {
                                                    return Err(shared_capture_error(error));
                                                }
                                            };
                                            let native = captured
                                                .lock_recover()
                                                .remove(&group.service)
                                                .with_context(|| {
                                                    format!(
                                                        "Native capture omitted {}",
                                                        group.service
                                                    )
                                                })?;
                                            (native, false)
                                        }
                                        #[cfg(not(windows))]
                                        {
                                            bail!(
                                                "Native service capture is unavailable on this platform"
                                            );
                                        }
                                    } else if let Some(batch) =
                                        serialization_batch_by_service.get(group.service.as_str())
                                    {
                                        let batch_doms = native_serialization_batches
                                            .get(batch.id.as_str())
                                            .context("Native serialization batch state is missing")?
                                            .get_or_init(|| {
                                                (|| -> Result<_> {
                                                    let bytes = receive_editor_binary_export_bytes(
                                                        bridge,
                                                        export_id,
                                                        Some(&batch.id),
                                                        Some(serialization_complete_signal),
                                                    )?;
                                                    decode_native_serialization_batch(
                                                        bytes,
                                                        batch,
                                                        service_groups,
                                                        Arc::clone(native_decode_filter),
                                                        None,
                                                    )
                                                    .map(Mutex::new)
                                                })()
                                                .map_err(|error| format!("{error:#}"))
                                            });
                                        let batch_doms = match batch_doms {
                                            Ok(batch_doms) => batch_doms,
                                            Err(error) => bail!("{error}"),
                                        };
                                        let native = batch_doms
                                            .lock_recover()
                                            .remove(&group.service)
                                            .with_context(|| {
                                                format!(
                                                    "Native serialization batch {} omitted {}",
                                                    batch.id, group.service
                                                )
                                            })?;
                                        (native, false)
                                    } else if batched_service_set.contains(group.service.as_str()) {
                                        let batches = native_binary_batches.get_or_init(|| {
                                            receive_editor_binary_export_batches(
                                                bridge,
                                                export_id,
                                                batched_service_names,
                                                Some(serialization_complete_signal),
                                            )
                                            .map(Arc::new)
                                            .map_err(|error| format!("{error:#}"))
                                        });
                                        let batches = match batches {
                                            Ok(batches) => batches,
                                            Err(error) => bail!("{error}"),
                                        };
                                        let part = batches.parts.get(&group.service).with_context(
                                            || {
                                                format!(
                                                    "Native binary batch omitted {}",
                                                    group.service
                                                )
                                            },
                                        )?;
                                        (
                                            decode_native_service_dom(
                                                &part.bytes[part.start..part.end],
                                                group,
                                                Arc::clone(native_decode_filter),
                                            )?,
                                            false,
                                        )
                                    } else {
                                        let bytes = receive_editor_binary_export_bytes(
                                            bridge,
                                            export_id,
                                            Some(&group.service),
                                            Some(serialization_complete_signal),
                                        )?;
                                        let one_chunk = bytes.len() <= NATIVE_BINARY_CHUNK_BYTES;
                                        (
                                            decode_native_service_dom(
                                                &bytes,
                                                group,
                                                Arc::clone(native_decode_filter),
                                            )?,
                                            one_chunk,
                                        )
                                    };
                                    let reference_request = (selective_refs && !native_capture)
                                        .then(|| {
                                            conditional_ref_overlay_request(
                                                &native.instances,
                                                conditional_ref_schema,
                                                &native.native_index_by_overlay_index,
                                            )
                                        })
                                        .filter(|request| request.2 > 0);
                                    let reference_prefetched =
                                        one_chunk && reference_request.is_some();
                                    if reference_prefetched {
                                        let request = reference_request.clone().context(
                                            "Native conditional-reference request is missing",
                                        )?;
                                        reference_scope.spawn(move || {
                                            let result = fetch_native_conditional_overlay(
                                                bridge,
                                                export_id,
                                                group,
                                                enum_value_names_by_type,
                                                request,
                                            );
                                            let _ = reference_sender.send(result);
                                        });
                                    }
                                    Ok((
                                        native,
                                        reference_prefetched,
                                        (!reference_prefetched)
                                            .then_some(reference_request)
                                            .flatten(),
                                    ))
                                },
                                || {
                                    if let Some(receiver) =
                                        overlay_receivers.get(group.service.as_str())
                                    {
                                        receiver.lock_recover().recv().context(
                                            "Native overlay worker ended without a result",
                                        )?
                                    } else {
                                        fetch_overlay(group)
                                    }
                                },
                            );
                            if let Ok(overlay) = &overlay
                                && verbose_timing_logs()
                            {
                                println!(
                                    "[renium] timing: native editor {} overlay fetch took {:.1}ms -> bytes={}, chunks={}, parse_ms={:.1}, expand_ms={:.1}",
                                    group.service,
                                    overlay.request_ms,
                                    overlay.metrics.bytes,
                                    overlay.metrics.chunks,
                                    overlay.metrics.json_parse_ms,
                                    overlay.compact_expand_ms
                                );
                            }
                            let (mut native, reference_prefetched, mut reference_request) = native?;
                            let mut overlay = overlay?;
                            let debug_ids = std::mem::take(&mut overlay.debug_ids);
                            if native_capture {
                                match_native_capture_overlay(&mut native, &debug_ids)?;
                                reference_request = selective_refs
                                    .then(|| {
                                        conditional_ref_overlay_request(
                                            &native.instances,
                                            conditional_ref_schema,
                                            &native.native_index_by_overlay_index,
                                        )
                                    })
                                    .filter(|request| request.2 > 0);
                            }
                            let settings_ids = std::mem::take(&mut overlay.settings_ids);
                            #[cfg(any(windows, target_os = "macos"))]
                            let captured_group = root_capture
                                .map(|task| task.join().expect("native root capture panicked"))
                                .transpose()?;
                            #[cfg(any(windows, target_os = "macos"))]
                            let group = captured_group.as_ref().unwrap_or(group);
                            let mut result = finish_native_service_export(
                                finish_dependencies,
                                group,
                                NativeServiceFinishInput {
                                    native,
                                    debug_ids,
                                    settings_ids,
                                    overlay,
                                    reference_prefetch: reference_prefetched
                                        .then_some(reference_receiver),
                                    reference_request,
                                    export_started_ms,
                                },
                            )?;
                            if group.script_count > 0 {
                                let worker_count = resolve_source_worker_count(
                                    bridge.channel_count(),
                                    group.script_count,
                                    group.instance_count,
                                );
                                let mut sources = fetch_script_sources(
                                    bridge,
                                    &group.service,
                                    DEFAULT_EXPORT_CHUNK_SIZE,
                                    group.script_count,
                                    worker_count,
                                    Some(export_id),
                                )?;
                                remap_script_source_indices(
                                    &mut sources,
                                    &result.native_index_by_overlay_index,
                                )?;
                                merge_script_sources(&mut result.output.parts.instances, &sources);
                            }
                            Ok(result)
                        },
                    );
                    priority_release.run();
                    if sender.send(result).is_err() {
                        break;
                    }
                }
            },
            |receiver| -> Result<()> {
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                let persistent_identities = identity_worker
                    .join()
                    .map_err(|_| anyhow::anyhow!("Native identity capture worker panicked"))??;
                for _ in 0..requested_services.len() {
                    let result = receiver
                        .recv()
                        .context("Native service export worker closed")??;
                    merge_chunk_fetch_metrics(&mut metrics, result.metrics);
                    compact_expand_ms += result.compact_expand_ms;
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    let result = {
                        let mut result = result;
                        if let Some(persistent_identities) = &persistent_identities {
                            for instance in &mut result.output.parts.instances {
                                let id = instance
                                    .debug_id
                                    .as_deref()
                                    .and_then(|id| persistent_identities.get(id))
                                    .context(
                                        "Exported instance is missing from native identity capture",
                                    )?;
                                // Use the existing metadata codec. The final export guard
                                // covers the whole interval from identity read to publication.
                                instance.properties.insert(
                                    "UniqueId".into(),
                                    json!({"_type": "UniqueId", "value": id.to_string()}),
                                );
                            }
                        }
                        result
                    };
                    on_output(result.output)?;
                    if !serialization_complete
                        && serialization_complete_signal.load(Ordering::Acquire)
                    {
                        serialization_complete = true;
                        on_serialization_complete()?;
                        if verbose_timing_logs() {
                            println!(
                                "[renium] native editor serialization complete at {:.1}ms",
                                elapsed_ms(run_started)
                            );
                        }
                    }
                }
                Ok(())
            },
        )
    })?;
    log_chunk_fetch_metrics("native editor overlay payloads", metrics);
    crate::app::output::log_global(
        4,
        format_args!(
            "[renium] native editor overlay compact expansion: cumulative_ms={compact_expand_ms:.1}"
        ),
    );
    log_timing("native editor streaming export", stream_started);
    #[cfg(windows)]
    let report = native_capture.then(|| CaptureReport {
        attempts: capture_attempts.load(Ordering::Acquire),
        verdict: "native",
        fallback: None,
        reason: None,
    });
    #[cfg(not(windows))]
    let report = None;
    Ok((finish_guard, report))
}

#[cfg(windows)]
fn shared_capture_error(error: &anyhow::Error) -> anyhow::Error {
    // OnceLock shares the one capture between services. Preserve the typed
    // refusal through worker fanout; never classify decode/identity errors by
    // their text or restart an export that could already have emitted output.
    match error.downcast_ref::<CaptureUnavailable>() {
        Some(unavailable) => unavailable.clone().into(),
        None => anyhow::anyhow!("{error:#}"),
    }
}

#[cfg(windows)]
struct CaptureSignal {
    ready: Mutex<bool>,
    cvar: std::sync::Condvar,
}

#[cfg(windows)]
impl CaptureSignal {
    fn new(initially_ready: bool) -> Self {
        Self {
            ready: Mutex::new(initially_ready),
            cvar: std::sync::Condvar::new(),
        }
    }

    fn signal(&self) {
        let mut ready = self.ready.lock_recover();
        if !*ready {
            *ready = true;
            self.cvar.notify_all();
        }
    }

    fn wait(&self) {
        let mut ready = self.ready.lock_recover();
        while !*ready {
            ready = self.cvar.wait(ready).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn guard(&self) -> CaptureSignalGuard<'_> {
        CaptureSignalGuard(self)
    }
}

#[cfg(windows)]
struct CaptureSignalGuard<'a>(&'a CaptureSignal);

#[cfg(windows)]
impl Drop for CaptureSignalGuard<'_> {
    fn drop(&mut self) {
        self.0.signal();
    }
}

fn should_spawn_overlay_workers(native_capture: bool, requested_groups_empty: bool) -> bool {
    native_capture && !requested_groups_empty
}

#[cfg(windows)]
fn begin_capture_overlay_workers<'scope, 'env, T: Send + 'env>(
    scope: &'scope thread::Scope<'scope, 'env>,
    native_capture: bool,
    requested_groups_empty: bool,
    worker_count: usize,
    capture_serialized: &'env CaptureSignal,
    overlay_queue: &'env Mutex<VecDeque<T>>,
    fetch: &'env (impl Fn(T) + Sync),
) -> CaptureSignalGuard<'env> {
    let guard = capture_serialized.guard();
    if should_spawn_overlay_workers(native_capture, requested_groups_empty) {
        for _ in 0..worker_count {
            scope.spawn(move || {
                capture_serialized.wait();
                loop {
                    let next = overlay_queue.lock_recover().pop_front();
                    let Some(item) = next else {
                        break;
                    };
                    fetch(item);
                }
            });
        }
    }
    guard
}

#[cfg(not(windows))]
fn begin_capture_overlay_workers<'scope, 'env, T: Send + 'env>(
    scope: &'scope thread::Scope<'scope, 'env>,
    native_capture: bool,
    requested_groups_empty: bool,
    worker_count: usize,
    overlay_queue: &'env Mutex<VecDeque<T>>,
    fetch: &'env (impl Fn(T) + Sync),
) {
    if should_spawn_overlay_workers(native_capture, requested_groups_empty) {
        for _ in 0..worker_count {
            scope.spawn(move || {
                loop {
                    let next = overlay_queue.lock_recover().pop_front();
                    let Some(item) = next else {
                        break;
                    };
                    fetch(item);
                }
            });
        }
    }
}

#[cfg(windows)]
fn capture_native_export(
    bridge: &BridgeServer,
    groups: &[EditorBinaryExportGroup],
    filter: Arc<HashMap<String, HashSet<String>>>,
    serialization_complete: &AtomicBool,
    attempts: &std::sync::atomic::AtomicUsize,
    capture_serialized: &CaptureSignal,
) -> Result<Mutex<HashMap<String, NativeServiceDom>>> {
    let _profile = crate::app::profile::span("native capture pipeline");
    let mut notify_overlays = OnDrop::new(|| capture_serialized.signal());
    let info = bridge.cached_bridge_info_for_target(crate::studio::bridge::BridgeTarget::Edit)?;
    let pid = bridge
        .studio_pid_for_runtime(crate::studio::bridge::BridgeTarget::Edit, &info.runtime_id)?;
    let title = serializer::target_name(pid, &info.place_name)?;
    let services = groups
        .iter()
        .map(|group| group.service.clone())
        .collect::<Vec<_>>();
    let captured =
        serializer::capture_live_services(pid, &title, &services, Duration::from_secs(15))?;
    attempts.store(captured.attempts, Ordering::Release);
    serialization_complete.store(true, Ordering::Release);
    notify_overlays.run();
    let batch = EditorBinarySerializationBatch {
        id: "native-capture".into(),
        services,
    };
    let decoded = decode_native_serialization_batch(
        captured.bytes,
        &batch,
        groups,
        filter,
        Some(captured.identities),
    );
    let capture_attempts = captured.attempts;
    decoded
        .map(Mutex::new)
        .map_err(|error| capture_join_error(pid, capture_attempts, error))
}

pub(crate) fn run_workers_and_drain<T: Send, R>(
    worker_count: usize,
    work: impl Fn(usize, mpsc::Sender<T>) + Sync,
    drain: impl FnOnce(&mpsc::Receiver<T>) -> R,
) -> R {
    let (sender, receiver) = mpsc::channel();
    thread::scope(|scope| {
        for worker_index in 0..worker_count {
            let sender = sender.clone();
            let work = &work;
            scope.spawn(move || work(worker_index, sender));
        }
        drop(sender);
        drain(&receiver)
    })
}

#[cfg(any(windows, target_os = "macos"))]
fn rbx_dom_path_export_refs(dom: &RbxWeakDom) -> BytecodeModelExportRefs<'static> {
    let mut refs_preorder = Vec::new();
    for referent in rbx_model_top_level_refs(dom) {
        collect_rbx_subtree_preorder(dom, referent, &mut refs_preorder);
    }
    let mut by_path_key = HashMap::with_capacity(refs_preorder.len());
    let mut by_path_segments_key = HashMap::with_capacity(refs_preorder.len());
    let mut paths = crate::rbx::model::RbxDomPaths::new(dom);
    for referent in refs_preorder {
        let (segments, ordinals) = paths.parts(referent);
        insert_unique_rbx_path(
            &mut by_path_segments_key,
            instance_path_key(&segments),
            referent,
        );
        by_path_key.insert(instance_path_parts_key(&segments, &ordinals), referent);
    }
    BytecodeModelExportRefs {
        by_path_key,
        by_path_segments_key,
        ..Default::default()
    }
}

#[cfg(any(windows, target_os = "macos", test))]
pub(crate) fn rbx_dom_service_root_property_values(
    dom: &RbxWeakDom,
    service_names: &HashSet<String>,
    database: &ReflectionDatabase<'_>,
) -> HashMap<String, Map<String, Value>> {
    // Root settings need paths only for their reference targets, not copies of
    // every path (and a second indexed copy) in the entire base place.
    let targets = rbx_model_top_level_refs(dom)
        .into_iter()
        .filter_map(|referent| dom.get_by_ref(referent))
        .filter(|instance| service_names.contains(instance.class.as_str()))
        .flat_map(|instance| instance.properties.values())
        .filter_map(|value| match value {
            RbxVariant::Ref(referent) => Some(*referent),
            RbxVariant::Content(content) => match content.value() {
                RbxContentType::Object(referent) => Some(*referent),
                _ => None,
            },
            _ => None,
        })
        .collect::<HashSet<_>>();
    let mut refs = BytecodeModelImportRefs::default();
    if !targets.is_empty() {
        let mut preorder = Vec::new();
        for root in rbx_model_top_level_refs(dom) {
            collect_rbx_subtree_preorder(dom, root, &mut preorder);
        }
        let mut paths = crate::rbx::model::RbxDomPaths::new(dom);
        for (index, referent) in preorder.into_iter().enumerate() {
            if targets.contains(&referent) {
                let (segments, ordinals) = paths.parts(referent);
                refs.new_index_by_ref.insert(referent, index);
                Arc::make_mut(&mut refs.path_segments_by_ref).insert(referent, segments);
                Arc::make_mut(&mut refs.path_ordinals_by_ref).insert(referent, ordinals);
            }
        }
    }
    let mut result = HashMap::new();
    for referent in rbx_model_top_level_refs(dom) {
        let Some(instance) = dom.get_by_ref(referent) else {
            continue;
        };
        let service = instance.class.as_str();
        if !service_names.contains(service) {
            continue;
        }
        let mut values = Map::new();
        for (name, value) in &instance.properties {
            if matches!(name.as_str(), "Attributes" | "Tags") {
                continue;
            }
            let descriptor =
                rbx_model_property_descriptor(database, instance.class.as_str(), name.as_str());
            if let Some(value) = rbx_variant_to_settings_json(value, descriptor, database, &refs) {
                values.insert(name.to_string(), value);
            }
        }
        result.insert(service.to_string(), values);
    }
    result
}

fn fetch_native_conditional_overlay(
    bridge: &BridgeServer,
    export_id: &str,
    group: &EditorBinaryExportGroup,
    enum_value_names_by_type: &EnumValueNameMap,
    request: NativeConditionalOverlayRequest,
) -> Result<Option<NativeConditionalOverlayFetch>> {
    let (reference_schema, reference_names, candidate_count) = request;
    if candidate_count == 0 {
        return Ok(None);
    }
    let overlay = fetch_native_overlay_batches(
        bridge,
        NativeOverlayRequest {
            service: &group.service,
            start_index: 1,
            take_count: group.instance_count,
            instance_count: group.instance_count,
            overlay_id: export_id,
            overlay_variant: "conditional-references",
            include_debug_ids: false,
            overlay_names: &reference_names,
            overlay_schema: &reference_schema,
            enum_value_names_by_type,
            class_names: &group.class_names,
        },
    )?;
    Ok(Some(NativeConditionalOverlayFetch {
        candidate_count,
        overlay,
    }))
}

fn finish_native_service_export(
    dependencies: &NativeServiceFinishDependencies<'_, '_>,
    group: &EditorBinaryExportGroup,
    input: NativeServiceFinishInput,
) -> Result<NativeServiceExportResult> {
    let NativeServiceFinishInput {
        mut native,
        debug_ids,
        settings_ids,
        overlay,
        reference_prefetch,
        reference_request,
        export_started_ms,
    } = input;
    match_native_capture_overlay(&mut native, &debug_ids)?;
    let mut service_metrics = overlay.metrics;
    let mut service_compact_expand_ms = overlay.compact_expand_ms;
    let has_reference_work = reference_prefetch.is_some() || reference_request.is_some();
    let convert = move || {
        convert_native_service_output(
            dependencies,
            group,
            native,
            overlay.items,
            debug_ids,
            settings_ids,
            export_started_ms,
        )
    };
    let (output, native_index_by_overlay_index) = if has_reference_work {
        let (output, reference_overlay) = rayon::join(convert, || {
            if let Some(receiver) = reference_prefetch {
                return receiver
                    .recv()
                    .context("Native conditional-reference prefetch worker closed")?;
            }
            fetch_native_conditional_overlay(
                dependencies.bridge,
                dependencies.export_id,
                group,
                dependencies.enum_value_names_by_type,
                reference_request.context("Native conditional-reference request is missing")?,
            )
        });
        let (mut output, native_index_by_overlay_index) = output?;
        if let Some(reference_fetch) = reference_overlay? {
            let reference_overlay = reference_fetch.overlay;
            if verbose_timing_logs() {
                println!(
                    "[renium] timing: native editor {} conditional reference overlay took {:.1}ms -> candidates={}, bytes={}, chunks={}",
                    group.service,
                    reference_overlay.request_ms,
                    reference_fetch.candidate_count,
                    reference_overlay.metrics.bytes,
                    reference_overlay.metrics.chunks
                );
            }
            let mut items = reference_overlay.items;
            remap_native_overlay_items(&mut items, &native_index_by_overlay_index)?;
            normalize_native_overlay_internal_references(
                &mut items,
                None,
                output
                    .parts
                    .instances
                    .iter()
                    .map(|instance| instance.debug_id.as_deref()),
            );
            merge_native_overlay_items(&mut output.parts.instances, items, &group.class_names)?;
            merge_chunk_fetch_metrics(&mut service_metrics, reference_overlay.metrics);
            service_compact_expand_ms += reference_overlay.compact_expand_ms;
        }
        (output, native_index_by_overlay_index)
    } else {
        convert()?
    };
    Ok(NativeServiceExportResult {
        output,
        native_index_by_overlay_index,
        metrics: service_metrics,
        compact_expand_ms: service_compact_expand_ms,
    })
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn read_place_service_root_property_values(
    path: &Path,
    service_names: &HashSet<String>,
    database: &ReflectionDatabase<'_>,
) -> Result<HashMap<String, Map<String, Value>>> {
    let dom = RbxPlaceFormat::from_path(path)?.read(path)?;
    Ok(rbx_dom_service_root_property_values(
        &dom,
        service_names,
        database,
    ))
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn read_live_service_root_property_values(
    bridge: &BridgeServer,
    service: &str,
    database: &ReflectionDatabase<'_>,
) -> Result<Map<String, Value>> {
    let pid = studio_pid_for_bridge(bridge)?;
    let title = studio_title_for_bridge(bridge, pid)?;
    let path = std::env::temp_dir().join("renium-native").join(format!(
        ".renium-service-{pid}-{}-{}.rbxl",
        sanitize_name(service),
        current_millis()
    ));
    let started = Instant::now();
    let result = (|| -> Result<Map<String, Value>> {
        let snapshot = serializer::write_live_service(pid, &title, service, &path)?;
        let service_names = HashSet::from([service.to_string()]);
        let mut values = read_place_service_root_property_values(&path, &service_names, database)?;
        let values = values
            .remove(service)
            .with_context(|| format!("Native snapshot omitted {service} root properties"))?;
        if verbose_timing_logs() {
            eprintln!(
                "[renium] native {service} root: total={:.1}ms invoke={:.1}ms serialize={:.1}ms instances={} bytes={}",
                snapshot.elapsed_ms,
                snapshot.invoke_ms,
                snapshot.serialize_ms,
                snapshot.instance_count,
                snapshot.output_size
            );
        }
        Ok(values)
    })();
    let _ = fs::remove_file(&path);
    if let Some(parent) = path.parent() {
        let _ = fs::remove_dir(parent);
    }
    log_timing(&format!("{service}: native service-root read"), started);
    result
}

#[cfg(any(windows, target_os = "macos", test))]
pub(crate) fn merge_live_service_root_property_values(
    service: &str,
    values: &mut Map<String, Value>,
    live_values: &Map<String, Value>,
    database: &ReflectionDatabase<'_>,
) {
    let path_segments = [service.to_string()];
    for (name, value) in live_values {
        if is_externally_managed_editor_property(service, service, &path_segments, name) {
            continue;
        }
        let Some(descriptor) =
            rbx_canonical_property_descriptor_for_serialized_name(database, service, name)
                .or_else(|| rbx_model_property_descriptor(database, service, name))
        else {
            continue;
        };
        values.insert(descriptor.name.to_string(), value.clone());
    }
}

#[cfg(any(windows, target_os = "macos", test))]
pub(crate) fn encode_service_root_property_values(
    service: &str,
    values: &Map<String, Value>,
    database: &ReflectionDatabase<'_>,
    refs: &BytecodeModelExportRefs,
) -> rbx_dom_weak::UstrMap<RbxVariant> {
    values
        .iter()
        .filter_map(|(name, value)| {
            let descriptor = rbx_model_property_descriptor(database, service, name)?;
            let value = json_to_rbx_property_variant(value, Some(descriptor), database, refs)?;
            Some((descriptor.name.into(), value))
        })
        .collect()
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn write_live_editor_place_snapshot(
    bridge: &BridgeServer,
    args: &PushEditorChangesArgs,
    output_path: &Path,
    existing_place: Option<&Path>,
) -> Result<usize> {
    write_editor_place_snapshot(bridge, Some(args), output_path, existing_place, None, true)
}

/// The open place of a connected Edit runtime as Studio itself serializes it,
/// written to `output_path` without any place file to merge from.
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn write_edit_place_snapshot(
    bridge: &BridgeServer,
    runtime_id: &str,
    output_path: &Path,
    base_place: Option<&Path>,
) -> Result<usize> {
    write_editor_place_snapshot(
        bridge,
        None,
        output_path,
        base_place,
        Some(runtime_id),
        true,
    )
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn write_connected_editor_place_snapshot(
    bridge: &BridgeServer,
    runtime_id: &str,
    output_path: &Path,
    existing_place: &Path,
) -> Result<usize> {
    write_editor_place_snapshot(
        bridge,
        None,
        output_path,
        Some(existing_place),
        Some(runtime_id),
        true,
    )
}

#[cfg(any(windows, target_os = "macos"))]
fn write_editor_place_snapshot(
    bridge: &BridgeServer,
    args: Option<&PushEditorChangesArgs>,
    output_path: &Path,
    existing_place: Option<&Path>,
    runtime_id: Option<&str>,
    try_native: bool,
) -> Result<usize> {
    let format_path = existing_place.unwrap_or(output_path);
    let existing_is_xml = existing_place
        .and_then(|path| fs::File::open(path).ok())
        .and_then(|file| {
            let mut reader = std::io::BufReader::new(file);
            std::io::BufRead::fill_buf(&mut reader)
                .ok()
                .and_then(RbxPlaceFormat::sniff)
        })
        == Some(RbxPlaceFormat::Xml);
    if try_native && !existing_is_xml && path_extension_is(format_path, &["rbxl"]) {
        let pid = match runtime_id {
            Some(runtime_id) => {
                bridge.studio_pid_for_runtime(crate::studio::bridge::BridgeTarget::Edit, runtime_id)
            }
            None => studio_pid_for_bridge(bridge),
        };
        match pid.and_then(|pid| Ok((pid, studio_title_for_bridge(bridge, pid)?))) {
            Err(error) => eprintln!(
                "[renium] native snapshot unavailable; using Studio export fallback: {error:#}"
            ),
            Ok((pid, title)) => {
                let build = serializer::studio_build_number(pid)
                    .map(|build| format!("0.{build}"))
                    .unwrap_or_else(|_| "unknown".into());
                let _native = crate::app::profile::span("save native live place");
                match serializer::write_live_place(pid, &title, output_path) {
                    Ok(snapshot) => {
                        eprintln!(
                            "[renium] native snapshot: pid={pid} build={build} title={title:?} total={:.1}ms trace={:.1}ms discover={:.1}ms helper={:.1}ms invoke={:.1}ms validate={:.1}ms context={:.1}ms roots={:.1}ms serialize={:.1}ms write={:.1}ms bytes={}",
                            snapshot.elapsed_ms,
                            snapshot.trace_ms,
                            snapshot.discover_ms,
                            snapshot.helper_ms,
                            snapshot.invoke_ms,
                            snapshot.validate_ms,
                            snapshot.context_ms,
                            snapshot.collect_ms,
                            snapshot.serialize_ms,
                            snapshot.write_ms,
                            snapshot.output_size
                        );
                        return Ok(snapshot.instance_count);
                    }
                    Err(error) => {
                        eprintln!(
                            "[renium] native snapshot unavailable for pid={pid} build={build} title={title:?}; using Studio export fallback: {error:#}"
                        );
                    }
                }
            }
        }
    }
    let receive = crate::app::profile::span("save receive Studio export");
    let export = match runtime_id {
        Some(runtime_id) => receive_editor_binary_export_for_runtime(bridge, runtime_id)?,
        None => receive_editor_binary_export(bridge)?,
    };
    drop(receive);
    write_editor_export_snapshot(export, args, output_path, existing_place)
}

#[cfg(any(windows, target_os = "macos"))]
fn save_service_roots(
    dom: &mut RbxWeakDom,
    groups: &[EditorBinaryExportGroup],
) -> Result<Vec<(RbxRef, Vec<RbxRef>)>> {
    let mut services = HashSet::new();
    anyhow::ensure!(
        !groups.is_empty()
            && groups.iter().all(|group| {
                !group.service.is_empty()
                    && group.target_path == [group.service.clone()]
                    && group.instance_count > 0
                    && services.insert(&group.service)
            }),
        "Studio save export has invalid or duplicate service groups; original file was not changed"
    );
    let roots = serialized_service_roots(dom, groups)?;
    for (group, (marker_ref, child_refs)) in groups.iter().zip(&roots) {
        let marker = dom
            .get_by_ref(*marker_ref)
            .context("Studio save marker is missing")?;
        anyhow::ensure!(
            marker.class.as_str() == "Folder"
                && marker.name == group.service
                && marker.children().is_empty(),
            "Studio save export marker contract changed; original file was not changed"
        );
        let instance_count = child_refs.iter().try_fold(1_usize, |count, child| {
            count
                .checked_add(dom.descendants_of(*child).count())
                .context("Studio save instance count overflowed")
        })?;
        anyhow::ensure!(
            instance_count == group.instance_count,
            "Studio save export instance count changed: received {instance_count}, expected {}; original file was not changed",
            group.instance_count
        );
    }
    Ok(roots)
}

/// Keep roots, markers, carriers and geometry explicit. Ordinary defaults are
/// represented by the sparse reader's field-presence ledger until writing.
#[cfg(any(windows, target_os = "macos"))]
fn save_snapshot_decoder(
    groups: &[EditorBinaryExportGroup],
) -> Result<rbx_binary::Deserializer<'static>> {
    let database = rbx_reflection_database::get().context("Failed to load Roblox reflection DB")?;
    let classes = groups
        .iter()
        .flat_map(|group| [group.service.clone(), group.identity_carrier_class.clone()])
        .chain(std::iter::once("Folder".to_string()))
        .collect();
    let properties = database
        .classes
        .keys()
        .flat_map(|class| {
            crate::rbx::encode::engine_geometry_properties(class)
                .iter()
                .copied()
        })
        .chain(
            crate::rbx::encode::ENGINE_GEOMETRY_IDENTITY_PROPERTIES
                .iter()
                .copied(),
        )
        .chain(["CollisionFidelity"])
        .map(str::to_string)
        .collect();
    Ok(rbx_binary::Deserializer::new()
        .elide_defaults(true)
        .retain_defaults_for_classes(classes)
        .retain_defaults_for_properties(properties))
}

#[cfg(any(windows, target_os = "macos"))]
struct SaveBase {
    dom: RbxWeakDom,
    root_properties: HashMap<String, Map<String, Value>>,
    geometry: crate::rbx::encode::EngineGeometry,
}

#[cfg(any(windows, target_os = "macos"))]
fn read_save_base(
    path: &Path,
    groups: &[EditorBinaryExportGroup],
    database: &ReflectionDatabase<'_>,
) -> Result<SaveBase> {
    use std::io::BufRead;
    let mut reader = std::io::BufReader::new(fs::File::open(path)?);
    let format =
        RbxPlaceFormat::sniff(reader.fill_buf()?).unwrap_or(RbxPlaceFormat::from_path(path)?);
    let decode = crate::app::profile::span("save decode sparse base");
    let sparse = match format {
        RbxPlaceFormat::Binary => save_snapshot_decoder(groups)?
            .deserialize_sparse(reader)
            .context("Invalid saved place snapshot")?,
        RbxPlaceFormat::Xml => rbx_binary::SparseDom {
            dom: format.read(path)?,
            elided_defaults: HashMap::new(),
        },
    };
    drop(decode);
    let prepare = crate::app::profile::span("save retain base roots services and geometry");
    let mut dom = sparse.dom;
    let services = groups
        .iter()
        .map(|group| group.service.clone())
        .collect::<HashSet<_>>();
    let mut replaced = HashSet::new();
    let mut keep = dom
        .root()
        .children()
        .iter()
        .copied()
        .collect::<HashSet<_>>();
    let mut prune = Vec::new();
    for root in dom.root().children() {
        let class = dom
            .get_by_ref(*root)
            .context("Saved place root is missing")?
            .class;
        if services.contains(class.as_str()) && replaced.insert(class) {
            prune.push(*root);
        } else {
            keep.extend(
                dom.descendants_of(*root)
                    .map(|instance| instance.referent()),
            );
        }
    }
    // Restore only retained services/roots. This ledger preserves field presence
    // even when separate INST groups of one class carried different columns.
    for (referent, names) in sparse.elided_defaults {
        if !keep.contains(&referent) {
            continue;
        }
        let instance = dom
            .get_by_ref_mut(referent)
            .context("Saved default target is missing")?;
        let class = database
            .classes
            .get(instance.class.as_str())
            .context("Saved default class is missing")?;
        for name in names {
            let value = database
                .find_default_property(class, name.as_str())
                .context("Saved default schema changed; original file was not changed")?;
            instance
                .properties
                .entry(name)
                .or_insert_with(|| value.clone());
        }
    }
    let root_properties = rbx_dom_service_root_property_values(&dom, &services, database);
    let geometry = crate::rbx::encode::capture_engine_geometry(&dom);
    for root in prune {
        let children = dom
            .get_by_ref(root)
            .context("Saved service root is missing")?
            .children()
            .to_vec();
        for child in children {
            dom.destroy(child);
        }
    }
    drop(prepare);
    Ok(SaveBase {
        dom,
        root_properties,
        geometry,
    })
}

/// One explicit sample makes the existing writer emit the same class column;
/// its missing entries use the exact defaults proven by the sparse reader.
#[cfg(any(windows, target_os = "macos"))]
fn seed_save_default_columns(
    dom: &mut RbxWeakDom,
    elided: HashMap<RbxRef, Vec<rbx_dom_weak::Ustr>>,
    database: &ReflectionDatabase<'_>,
) -> Result<()> {
    let mut columns = HashMap::<_, HashSet<_>>::new();
    for instance in dom.descendants() {
        columns
            .entry(instance.class)
            .or_default()
            .extend(instance.properties.keys().copied());
    }
    for (referent, names) in elided {
        let instance = dom
            .get_by_ref_mut(referent)
            .context("Studio save lost a default target; original file was not changed")?;
        let class = database
            .classes
            .get(instance.class.as_str())
            .context("Studio save default class is missing")?;
        for name in names {
            if columns.entry(instance.class).or_default().insert(name) {
                let value = database
                    .find_default_property(class, name.as_str())
                    .context("Studio save default schema changed; original file was not changed")?;
                instance.properties.insert(name, value.clone());
            }
        }
    }
    Ok(())
}

#[cfg(any(windows, target_os = "macos"))]
fn write_editor_export_snapshot(
    mut export: EditorBinaryExport,
    args: Option<&PushEditorChangesArgs>,
    output_path: &Path,
    existing_place: Option<&Path>,
) -> Result<usize> {
    let _save = crate::app::profile::span("save reconstruct and stream snapshot");
    let format = RbxPlaceFormat::from_path(existing_place.unwrap_or(output_path))?;
    let service_names = export
        .groups
        .iter()
        .map(|group| group.service.clone())
        .collect::<Vec<_>>();
    let service_name_set = service_names.iter().cloned().collect::<HashSet<_>>();
    let database = rbx_reflection_database::get().context("Failed to load Roblox reflection DB")?;
    // Retire the base's replaced instances before allocating the export DOM.
    let read_base = crate::app::profile::span("save prepare base before export");
    let mut base = existing_place
        .map(|path| read_save_base(path, &export.groups, database))
        .transpose()?;
    drop(read_base);
    let decode = crate::app::profile::span("save decode export");
    let sparse = match format {
        RbxPlaceFormat::Binary => {
            save_snapshot_decoder(&export.groups)?.deserialize_sparse(export.bytes.as_slice())
        }
        // XML has no class columns to supply omitted per-instance defaults.
        RbxPlaceFormat::Xml => {
            rbx_binary::from_reader(export.bytes.as_slice()).map(|dom| rbx_binary::SparseDom {
                dom,
                elided_defaults: HashMap::new(),
            })
        }
    }
    .context("Studio returned an invalid native place snapshot; original file was not changed")?;
    let mut dom = sparse.dom;
    drop(std::mem::take(&mut export.bytes));
    drop(decode);
    let validate = crate::app::profile::span("save validate export contract and remove carriers");
    let plugin_service_roots = save_service_roots(&mut dom, &export.groups)?;
    drop(validate);
    let columns = crate::app::profile::span("save preserve exported property columns");
    seed_save_default_columns(&mut dom, sparse.elided_defaults, database)?;
    drop(columns);
    let root_settings = crate::app::profile::span("save base root properties");
    let mut root_property_values = base.as_mut().map_or_else(HashMap::new, |base| {
        std::mem::take(&mut base.root_properties)
    });
    if let Some(args) = args {
        let project_root = resolve_project_root_if_present(&args.project.project_root)?;
        let src_root = absolutize_under(&project_root, &args.project.src_root);
        let project_services = service_names
            .iter()
            .filter(|service| !root_property_values.contains_key(*service))
            .filter(|service| service_settings_path(&src_root.join(service)).exists())
            .cloned()
            .collect::<Vec<_>>();
        if !project_services.is_empty() {
            let base = build_rbx_place(&src_root, project_services, None, false, false, false)?;
            for (service, values) in
                rbx_dom_service_root_property_values(&base.dom, &service_name_set, database)
            {
                root_property_values.entry(service).or_insert(values);
            }
        }
    }
    drop(root_settings);
    let reconstruct = crate::app::profile::span("save reconstruct service roots");
    let attributes_key = rbx_dom_weak::Ustr::from("Attributes");
    let tags_key = rbx_dom_weak::Ustr::from("Tags");
    let mut service_roots = Vec::with_capacity(export.groups.len());
    let mut live_metadata = Vec::with_capacity(export.groups.len());
    for (group, (marker_ref, child_refs)) in export.groups.iter().zip(plugin_service_roots) {
        let marker = dom
            .get_by_ref_mut(marker_ref)
            .context("Studio native place snapshot lost a service marker")?;
        let live_attributes = marker.properties.get(&attributes_key).cloned();
        let live_tags = marker.properties.get(&tags_key).cloned();
        marker.class = group.service.as_str().into();
        marker.name.clone_from(&group.service);
        for child_ref in child_refs {
            dom.transfer_within(child_ref, marker_ref);
        }
        service_roots.push((group.service.clone(), marker_ref));
        live_metadata.push((live_attributes, live_tags));
    }
    drop(reconstruct);
    let index = crate::app::profile::span("save index root reference paths");
    let target_refs = rbx_dom_path_export_refs(&dom);
    drop(index);
    let root_encode = crate::app::profile::span("save encode root properties");
    for ((group, (_, marker_ref)), (live_attributes, live_tags)) in export
        .groups
        .iter()
        .zip(service_roots.iter())
        .zip(live_metadata)
    {
        let values = root_property_values
            .entry(group.service.clone())
            .or_default();
        merge_live_service_root_property_values(
            &group.service,
            values,
            &group.root_properties,
            database,
        );
        let mut properties =
            encode_service_root_property_values(&group.service, values, database, &target_refs);
        if let Some(value) = live_attributes {
            properties.insert(attributes_key, value);
        }
        if let Some(value) = live_tags {
            properties.insert(tags_key, value);
        }
        dom.get_by_ref_mut(*marker_ref)
            .context("Studio native place snapshot lost a service root")?
            .properties = properties;
    }
    drop(target_refs);
    drop(root_property_values);
    drop(root_encode);
    let prepare = crate::app::profile::span("save prepare merge");
    let mut total_instances = 0;
    let mut has_package_links = false;
    for instance in dom.descendants() {
        total_instances += 1;
        has_package_links |= instance.class.as_str() == "PackageLink";
    }
    let mut build = RbxPlaceBuild {
        import_rows: Default::default(),
        omitted_properties_by_ref: HashMap::new(),
        dom,
        settings_ids_by_ref: HashMap::new(),
        service_roots,
        total_instances,
        has_package_links,
        omitted_properties_by_class: HashMap::new(),
        logical_properties_by_ref: HashMap::new(),
        unresolved_reference_properties_by_ref: HashMap::new(),
    };
    // Without Studio's own serializer the export carries only the tracked
    // services; the base place supplies the rest and the root fields the
    // plugin cannot read, with Studio's values on top.
    drop(prepare);
    if let Some(base) = base {
        let merge = crate::app::profile::span("save merge base");
        let exported = std::mem::replace(
            &mut build.dom,
            rbx_dom_weak::WeakDom::new(rbx_dom_weak::InstanceBuilder::new("DataModel")),
        );
        let (merged, roots) =
            crate::rbx::model::merge_build_into_base_dom(&build, exported, base.dom, base.geometry);
        drop(merge);
        let write = crate::app::profile::span("save stream encode and flush");
        format.write(output_path, &merged, &roots)?;
        drop(write);
        let cleanup = crate::app::profile::span("save release snapshot");
        let count = merged.descendants().count();
        drop(merged);
        drop(build);
        drop(cleanup);
        return Ok(count);
    }
    let write = crate::app::profile::span("save stream encode and flush");
    write_rbx_place_build(output_path, &mut build, format)?;
    drop(write);
    let cleanup = crate::app::profile::span("save release snapshot");
    let count = build.total_instances;
    drop(build);
    drop(cleanup);
    Ok(count)
}

pub(crate) fn wait_for_editor_review_decision(
    bridge: &BridgeServer,
    response: Value,
    change_count: u64,
    label: &str,
) -> Result<bool> {
    if response.get("required").and_then(Value::as_bool) != Some(true) {
        return Ok(true);
    }
    let Some(review_id) = response
        .get("reviewId")
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        bail!("Studio required a review but did not return a review id");
    };
    eprintln!(
        "[renium] {label} held for review in Studio (id={review_id}, changes={change_count}); `rbx rv apply` or `rbx rv skip` decides, an unanswered review is skipped after 90 s (a protected-write review applies), `--yes` skips the review"
    );
    let _ = io::stderr().flush();
    let deadline = Instant::now() + Duration::from_secs(610);
    let mut consecutive_errors = 0u32;
    while Instant::now() < deadline {
        thread::sleep(Duration::from_millis(300));
        match bridge.call(
            "getEditorPushReviewDecision",
            json!({ "reviewId": &review_id }),
        ) {
            Ok(result) => {
                consecutive_errors = 0;
                if let Some(error) = result.get("error").and_then(Value::as_str) {
                    bail!("Editor review {review_id} failed: {error}");
                }
                if result.get("decided").and_then(Value::as_bool) == Some(true) {
                    let decision = result
                        .get("decision")
                        .and_then(Value::as_str)
                        .unwrap_or("skip");
                    return Ok(decision != "skip");
                }
            }
            Err(err) => {
                consecutive_errors += 1;
                if consecutive_errors >= 10 {
                    return Err(err.context("Editor push review polling failed"));
                }
            }
        }
    }
    Ok(false)
}

#[derive(Default)]
#[cfg_attr(not(windows), allow(dead_code))]
struct InlinePostImport<'a> {
    properties: Option<&'a [EditorPropertyChange]>,
    verify_properties: Option<&'a [EditorPropertyChange]>,
    verify_source_selectors: Option<&'a [Value]>,
}

fn send_editor_binary_import(
    bridge: &BridgeServer,
    binary_import: &EditorBinaryImport,
    transaction_id: &str,
    container_settings: &[EditorPropertyChange],
    inline: InlinePostImport<'_>,
) -> Result<Value> {
    #[cfg(windows)]
    if binary_import.native_replacement.is_some() {
        return send_editor_service_replacement(
            bridge,
            binary_import,
            transaction_id,
            container_settings,
            inline,
        );
    }
    let _ = (container_settings, inline);
    const RAW_CHUNK_BYTES: usize = 2 * 1024 * 1024;
    let import_id = format!("{}-{}", current_millis(), fnv1a_hex(&binary_import.bytes));
    let total_chunks = binary_import.bytes.len().div_ceil(RAW_CHUNK_BYTES);
    let started = Instant::now();
    bridge.call(
        "beginEditorBinaryImport",
        json!({
            "importId": &import_id,
            "totalBytes": binary_import.bytes.len(),
            "totalChunks": total_chunks,
            "instanceCount": binary_import.instance_count,
            "groups": &binary_import.groups,
            "externalReferencesPostApplied": binary_import.external_references_post_applied,
            "viewportReferencesPostApplied": binary_import.viewport_references_post_applied,
            "transactionId": transaction_id,
        }),
    )?;
    log_timing("native editor import begin", started);
    let import_result = (|| -> Result<Value> {
        let started = Instant::now();
        let request_lease = bridge.active_request_lease();
        let transfer_threads = bridge.channel_count().max(1).min(total_chunks.max(1));
        rayon::ThreadPoolBuilder::new()
            .num_threads(transfer_threads)
            .build()
            .context("Failed to initialize native import transfer workers")?
            .install(|| {
                binary_import
                    .bytes
                    .par_chunks(RAW_CHUNK_BYTES)
                    .enumerate()
                    .try_for_each(|(index, chunk)| -> Result<()> {
                        let _lease = request_lease
                            .as_ref()
                            .map(|lease| bridge.inherit_request_lease(Arc::clone(lease)))
                            .transpose()?;
                        let data = base64::encode(chunk);
                        bridge.call(
                            "appendEditorBinaryImport",
                            json!({
                                "importId": &import_id,
                                "index": index + 1,
                                "data": data,
                            }),
                        )?;
                        Ok(())
                    })
            })?;
        log_timing("native editor import transfer", started);
        let started = Instant::now();
        let result = bridge.call(
            "finishEditorBinaryImport",
            json!({ "importId": &import_id }),
        );
        log_timing("native editor import finish", started);
        result
    })();
    if import_result.is_err() {
        let _ = bridge.call(
            "cancelEditorBinaryImport",
            json!({ "importId": &import_id }),
        );
    }
    import_result
}

#[cfg(windows)]
fn send_editor_service_replacement(
    bridge: &BridgeServer,
    import: &EditorBinaryImport,
    transaction_id: &str,
    container_settings: &[EditorPropertyChange],
    inline: InlinePostImport<'_>,
) -> Result<Value> {
    let plan = import
        .native_replacement
        .as_ref()
        .context("Native replacement plan is missing")?;
    let import_id = format!("{}-{}", current_millis(), fnv1a_hex(&import.bytes));
    let pid = studio_pid_for_bridge(bridge)?;
    let title = studio_title_for_bridge(bridge, pid)?;
    let import_step_started = Instant::now();
    let begin = bridge.call("beginEditorBinaryImport", json!({
        "importId": &import_id, "transactionId": transaction_id,
        "totalBytes": import.bytes.len(), "totalChunks": import.bytes.len().div_ceil(2 * 1024 * 1024),
        "instanceCount": import.instance_count, "groups": &import.groups,
        "externalReferencesPostApplied": import.external_references_post_applied,
        "viewportReferencesPostApplied": import.viewport_references_post_applied,
        "nativeReplacement": plan, "containerSettings": container_settings,
        "nativeReceiptFormat": 2,
        "nativeHandoff": 1,
    }))?;
    log_timing("native import begin", import_step_started);
    let mut invoked = false;
    let result = (|| {
        anyhow::ensure!(
            begin.get("nativeReceiptFormat").and_then(Value::as_u64) == Some(2),
            "Studio's Renium plugin needs updating for compact native receipts"
        );
        anyhow::ensure!(
            begin.get("nativeHandoff").and_then(Value::as_u64) == Some(1),
            "Studio's Renium plugin needs updating for the native invocation handoff"
        );
        let held = begin
            .get("nativeTargets")
            .context("Studio did not return native transaction targets")?;
        let import_step_started = Instant::now();
        let ready = bridge.call(
            "finishEditorBinaryImport",
            json!({
                "importId": &import_id, "nativePhase": "prepare",
                "nativeHandoff": 1,
            }),
        )?;
        log_timing("native import prepare", import_step_started);
        let import_step_started = Instant::now();
        // Native code must not run merely because a target lookup succeeded.
        // The plugin first arms rollback, owns the mutation and its observation.
        anyhow::ensure!(
            ready.get("nativeReaderReady").and_then(Value::as_bool) == Some(true),
            "Studio has not armed the native replacement transaction"
        );
        let permission = bridge.call(
            "finishEditorBinaryImport",
            json!({ "importId": &import_id, "nativePhase": "invoke" }),
        )?;
        anyhow::ensure!(
            permission
                .get("nativeInvocationAuthorized")
                .and_then(Value::as_bool)
                == Some(true),
            "Studio did not authorize native invocation"
        );
        log_timing("native import invoke permission", import_step_started);
        let import_step_started = Instant::now();
        // Keep the binary batches, but share one native task and factory scope.
        // Its creation ordinals already match the transaction-wide identity plan.
        let (created, engine_removed, engine_created, outcome) =
            match serializer::read_service_payload(
                pid,
                &title,
                &import.bytes,
                plan,
                held,
                Duration::from_secs(20),
                &mut invoked,
            ) {
                Ok(receipt) => (
                    receipt.created,
                    receipt.engine_removed,
                    receipt.engine_created,
                    (receipt.status, receipt.state, receipt.error),
                ),
                Err(error) if !invoked => (
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    (1, 8, error.to_string()),
                ),
                Err(error) => {
                    return Err(error.context(format!(
                    "Native insertion outcome is unknown (transaction {transaction_id}, import {import_id}); rollback remains blocked because a native write may still be running. Restart Studio to clear this operation"
                )));
                }
            };
        log_timing("native import load", import_step_started);
        let import_step_started = Instant::now();
        let mut engine_removed_debug_ids = Vec::with_capacity(engine_removed.len());
        for &idx in &engine_removed {
            let start = (idx as usize) * serializer::CREATED_ROW;
            if let Some(row) = created.get(start..start + serializer::CREATED_ROW)
                && let Some(end) = row[8..].iter().position(|byte| *byte == 0)
                && end > 0
            {
                engine_removed_debug_ids
                    .push(String::from_utf8_lossy(&row[8..8 + end]).into_owned());
            }
        }
        // The helper's fixed-width ABI is not the bridge's wire format. Keep
        // exact identities/ordinals, without transporting 48-byte padded strings.
        let mut chunks = vec![Vec::new()];
        let track_additive = !plan.additive_roots.is_empty()
            && engine_removed.is_empty()
            && engine_created.is_empty()
            && import.groups.iter().all(|group| group.additive);
        let mut additive_debug_ids: HashMap<(u32, u32), String> = if track_additive {
            plan.additive_roots
                .iter()
                .map(|root| ((root.class_index, root.ordinal), String::new()))
                .collect()
        } else {
            HashMap::new()
        };
        for row in created.chunks_exact(serializer::CREATED_ROW) {
            let class_u32 = u32::from_le_bytes(row[..4].try_into()?);
            let ordinal_u32 = u32::from_le_bytes(row[4..8].try_into()?);
            let class =
                u16::try_from(class_u32).context("Native receipt class exceeds its wire limit")?;
            let length = row[8..]
                .iter()
                .position(|byte| *byte == 0)
                .context("Native receipt identity is unterminated")?;
            anyhow::ensure!(
                length > 0 && length < 48,
                "Native receipt identity is empty or oversized"
            );
            if track_additive
                && let Some(slot) = additive_debug_ids.get_mut(&(class_u32, ordinal_u32))
                && let Ok(text) = std::str::from_utf8(&row[8..8 + length])
            {
                *slot = text.to_string();
            }
            if chunks.last().unwrap().len() + 7 + length > 2 * 1024 * 1024 {
                chunks.push(Vec::new());
            }
            let chunk = chunks.last_mut().unwrap();
            chunk.extend_from_slice(&class.to_le_bytes());
            chunk.extend_from_slice(&row[4..8]);
            chunk.push(length as u8);
            chunk.extend_from_slice(&row[8..8 + length]);
        }
        let inline_receipt =
            begin.get("nativeInlineReceipt").and_then(Value::as_bool) == Some(true);
        let inline_receipt_chunks = begin
            .get("nativeInlineReceiptChunks")
            .and_then(Value::as_bool)
            == Some(true);
        let inline_post_import = begin
            .get("nativeInlinePostImportProperties")
            .and_then(Value::as_bool)
            == Some(true);
        let mut final_receipt = None;
        let mut final_receipt_chunks = None;
        let chunks = chunks
            .iter()
            .filter(|chunk| !chunk.is_empty())
            .collect::<Vec<_>>();
        let total_receipt_bytes: usize = chunks.iter().map(|chunk| chunk.len()).sum();
        if inline_receipt_chunks && chunks.len() > 1 && total_receipt_bytes <= 8 * 1024 * 1024 {
            final_receipt_chunks = Some(
                chunks
                    .iter()
                    .enumerate()
                    .map(|(index, chunk)| {
                        json!({ "index": index + 1, "data": base64::encode(chunk) })
                    })
                    .collect::<Vec<_>>(),
            );
        } else {
            for (index, chunk) in chunks.iter().enumerate() {
                let receipt = json!({ "index": index + 1, "data": base64::encode(chunk) });
                if inline_receipt && index + 1 == chunks.len() {
                    final_receipt = Some(receipt);
                    break;
                }
                bridge.call(
                    "appendEditorBinaryImport",
                    json!({
                        "importId": &import_id, "nativeReceipt": true, "index": index + 1,
                        "data": receipt["data"],
                    }),
                )?;
            }
        }
        log_timing("native import receipt upload", import_step_started);
        let import_step_started = Instant::now();
        let mut finish_params = json!({
            "importId": &import_id, "nativePhase": "complete",
            "nativeStatus": outcome.0, "nativeState": outcome.1, "nativeError": outcome.2,
            "nativeCreated": created.len() / serializer::CREATED_ROW,
            "nativeReceiptChunk": final_receipt,
        });
        if !engine_removed_debug_ids.is_empty() {
            finish_params["nativeEngineRemoved"] = json!(engine_removed_debug_ids);
        }
        if !engine_created.is_empty() {
            finish_params["nativeEngineCreated"] = json!(engine_created);
        }
        if let Some(chunks) = final_receipt_chunks {
            finish_params["nativeReceiptChunks"] = Value::Array(chunks);
        }
        if inline_post_import {
            if let Some(props) = inline.properties {
                finish_params["postImportPropertyChanges"] = serde_json::to_value(props)?;
                finish_params["nativeRootTargetIds"] = json!(cfg!(target_os = "macos"));
                if let Some(verify_rows) = inline.verify_properties {
                    finish_params["verifyPropertyChanges"] = serde_json::to_value(verify_rows)?;
                }
            }
            if let Some(selectors) = inline.verify_source_selectors
                && !selectors.is_empty()
            {
                finish_params["verifySourceSelectors"] = Value::Array(selectors.to_vec());
            }
        }
        let response = bridge.call("finishEditorBinaryImport", finish_params);
        log_timing("native import complete", import_step_started);
        let mut response = response?;
        if let Some(timings) = response.get("nativeCompleteTimings") {
            crate::app::output::log_global(
                5,
                format_args!("[renium] native import complete phases_ms={timings}"),
            );
        }
        anyhow::ensure!(
            response["ok"] == true
                && response["nativeInserted"] == true
                && response["instanceCreated"].as_u64()
                    == Some((created.len() / serializer::CREATED_ROW) as u64),
            "Studio did not confirm the native replacement: {response}"
        );
        if track_additive
            && plan.additive_roots.iter().all(|root| {
                additive_debug_ids
                    .get(&(root.class_index, root.ordinal))
                    .is_some_and(|id| !id.is_empty())
            })
            && let Some(object) = response.as_object_mut()
        {
            let roots = plan
                .additive_roots
                .iter()
                .map(|root| {
                    json!({
                        "service": root.service,
                        "pathSegments": root.path_segments,
                        "pathOrdinals": root.path_ordinals,
                        "settingsId": root.settings_id,
                        "debugId": additive_debug_ids[&(root.class_index, root.ordinal)],
                    })
                })
                .collect::<Vec<_>>();
            object.insert("_additiveNativeRoots".to_string(), Value::Array(roots));
        }
        Ok(response)
    })();
    if result.is_err() && !invoked {
        let _ = bridge.call(
            "cancelEditorBinaryImport",
            json!({ "importId": &import_id }),
        );
    }
    result
}

const INSTANCE_BATCH_SIZE: usize = 5000;
const SOURCE_BATCH_SIZE: usize = 16;
const PROPERTY_BATCH_MAX_ITEMS: usize = 512;

fn combined_editor_change_batch(
    changes: &EditorChangeSet,
    transaction_id: Option<&str>,
) -> Result<Option<Value>> {
    let categories = usize::from(!changes.instance_changes.is_empty())
        + usize::from(!changes.source_changes.is_empty())
        + usize::from(!changes.property_changes.is_empty());
    if categories < 2
        || changes.instance_changes.len() > INSTANCE_BATCH_SIZE
        || changes.source_changes.len() > SOURCE_BATCH_SIZE
        || changes.property_changes.len() > PROPERTY_BATCH_MAX_ITEMS
        || changes.instance_changes.iter().any(|change| {
            change.instances.len() > INSTANCE_BATCH_SIZE
                || change.preserve_instances.len() > INSTANCE_BATCH_SIZE
                || matches!(
                    change.mode.as_str(),
                    "beginReconcileService" | "reconcileServiceChunk" | "finishReconcileService"
                )
        })
    {
        return Ok(None);
    }
    let mut sources = changes.source_changes.iter().collect::<Vec<_>>();
    sources.sort_by(|left, right| source_change_apply_order(left, right));
    // applyEditorChanges already applies instances, then ordered sources, then
    // properties. Keep oversized and streaming operations on their chunked path.
    let request = json!({
        "instanceChanges": &changes.instance_changes,
        "sourceChanges": sources,
        "propertyChanges": &changes.property_changes,
        "transactionId": transaction_id,
    });
    Ok((serde_json::to_vec(&request)?.len() <= MAX_BRIDGE_CHUNK_BYTES).then_some(request))
}

fn pre_import_property(change: &EditorPropertyChange, name: &str, native_import: bool) -> bool {
    let service_root =
        change.service == change.class_name && change.path_segments == [change.class_name.as_str()];
    if service_root
        && matches!(
            (change.class_name.as_str(), name),
            ("MaterialService", "Use2022Materials")
        )
    {
        return true;
    }
    if !native_import {
        return false;
    }
    if service_root
        && (matches!(
            (change.class_name.as_str(), name),
            ("Lighting", "LightingStyle" | "PrioritizeLightingQuality")
                | (
                    "Workspace",
                    "StreamingEnabled"
                        | "StreamingIntegrityMode"
                        | "StreamOutBehavior"
                        | "ModelStreamingBehavior"
                        | "StreamingTargetRadius"
                        | "StreamingMinRadius"
                )
        ) || crate::editor::native_roots::is_property(&change.class_name, name))
    {
        return true;
    }
    change.path_segments.len() == 2
        && change.path_segments[0] == change.service
        && change.path_segments[1] == change.class_name
        && crate::roblox::services::is_engine_managed_container(&change.service, &change.class_name)
        && crate::editor::native_roots::is_property(&change.class_name, name)
}

fn collect_post_import_property_changes(
    changes: &EditorChangeSet,
    binary_import: Option<&EditorBinaryImport>,
    native_import: bool,
) -> Vec<EditorPropertyChange> {
    let mut property_changes = Vec::new();
    for change in &changes.property_changes {
        let imported = binary_import.is_some_and(|import| {
            import.imports_path(
                &change.service,
                &change.path_segments,
                &change.path_ordinals,
            )
        });
        if imported
            && binary_import.is_some_and(|import| {
                import.retains_path(
                    &change.service,
                    &change.path_segments,
                    &change.path_ordinals,
                )
            })
        {
            continue;
        }
        let payload_container = imported
            && binary_import.is_some_and(|import| {
                import.carries_container_settings(&change.service, &change.path_segments)
            });
        let send_all =
            !imported || property_change_needs_post_native_apply(change) && !payload_container;
        if send_all {
            let mut remaining = change.clone();
            remaining
                .properties
                .retain(|name, _| !pre_import_property(change, name, native_import));
            if !remaining.properties.is_empty()
                || !remaining.reset_properties.is_empty()
                || !remaining.attributes.is_empty()
                || !remaining.deleted_attributes.is_empty()
            {
                property_changes.push(remaining);
            }
            continue;
        }
        let class_names = binary_import.and_then(|import| {
            import
                .post_apply_properties_by_class
                .get(&change.class_name)
        });
        let path_names = binary_import.and_then(|import| {
            import
                .post_apply_properties_by_path
                .get(&instance_path_parts_key(
                    &change.path_segments,
                    &change.path_ordinals,
                ))
        });
        let retained_name = |name: &str| {
            class_names.is_some_and(|names| names.contains(name))
                || path_names.is_some_and(|names| names.contains(name))
        };
        if payload_container {
            let mut remaining = change.clone();
            remaining.properties.retain(|name, _| {
                crate::editor::native_roots::is_property(&change.class_name, name)
                    || retained_name(name)
            });
            remaining
                .properties
                .retain(|name, _| !pre_import_property(change, name, native_import));
            if !remaining.properties.is_empty()
                || !remaining.reset_properties.is_empty()
                || !remaining.attributes.is_empty()
                || !remaining.deleted_attributes.is_empty()
            {
                property_changes.push(remaining);
            }
            continue;
        }
        if class_names.is_none() && path_names.is_none() {
            continue;
        }
        let properties = change
            .properties
            .iter()
            .filter(|(name, _)| {
                !(change.class_name == "Model" && name.as_str() == "WorldPivot")
                    && retained_name(name)
            })
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect::<Map<_, _>>();
        if properties.is_empty() {
            continue;
        }
        let mut post_apply = change.clone();
        post_apply.properties = properties;
        post_apply.attributes.clear();
        post_apply.deleted_attributes.clear();
        property_changes.push(post_apply);
    }
    property_changes
}

fn has_post_import_instance_or_source_changes(
    changes: &EditorChangeSet,
    import: &EditorBinaryImport,
) -> bool {
    let has_instances = changes.instance_changes.iter().any(|change| {
        if import.imports_service(&change.service) {
            return false;
        }
        if change.mode != "upsertInstances" {
            return true;
        }
        change.instances.iter().any(|instance| {
            !import.imports_path(
                &change.service,
                &instance.path_segments,
                &instance.path_ordinals,
            )
        })
    });
    if has_instances {
        return true;
    }
    changes.source_changes.iter().any(|change| {
        !import.imports_path(
            &change.service,
            &change.path_segments,
            &change.path_ordinals,
        )
    })
}

fn build_inline_verify_rows(
    container_settings: &[EditorPropertyChange],
    property_changes: &[EditorPropertyChange],
    pre_import_verification: &crate::editor::native_roots::NativeRootVerification,
    strip_terrain_grids: bool,
) -> Option<Vec<EditorPropertyChange>> {
    let total = container_settings.len() + property_changes.len();
    if total == 0 || total > PROPERTY_BATCH_MAX_ITEMS {
        return None;
    }
    let mut rows = Vec::with_capacity(total);
    for row in container_settings.iter().chain(property_changes.iter()) {
        let mut row = row.clone();
        pre_import_verification.remove_verified_properties(&mut row);
        if strip_terrain_grids && row.class_name == "Terrain" {
            row.properties
                .retain(|name, _| !matches!(name.as_str(), "SmoothGrid" | "PhysicsGrid"));
        }
        rows.push(row);
    }
    Some(rows)
}

const INLINE_VERIFY_SOURCE_MAX_ITEMS: usize = 2_000;
const INLINE_VERIFY_SOURCE_MAX_BYTES: usize = 4 * 1024 * 1024;

fn build_inline_verify_source_selectors(changes: &EditorChangeSet) -> Option<Vec<Value>> {
    let mut selectors = Vec::new();
    let mut total_bytes = 0usize;
    for (index, change) in changes.source_changes.iter().enumerate() {
        if change.deleted {
            continue;
        }
        let Some(source) = change.source.as_ref() else {
            continue;
        };
        if selectors.len() >= INLINE_VERIFY_SOURCE_MAX_ITEMS
            || (!selectors.is_empty()
                && total_bytes.saturating_add(source.len()) > INLINE_VERIFY_SOURCE_MAX_BYTES)
        {
            break;
        }
        total_bytes = total_bytes.saturating_add(source.len());
        selectors.push(json!({
            "index": index,
            "pathSegments": &change.path_segments,
            "pathOrdinals": &change.path_ordinals,
        }));
    }
    (!selectors.is_empty()).then_some(selectors)
}

pub(crate) struct EditorBatchResult {
    pub(crate) summary: Map<String, Value>,
    pub(crate) individual_dispatches: usize,
    pub(crate) commit_result: Option<Value>,
    pub(crate) release_result: Option<Value>,
    pub(crate) post_import_sources: Option<Value>,
}

pub(crate) fn send_editor_change_batches(
    bridge: &BridgeServer,
    changes: &EditorChangeSet,
    binary_import: Option<&mut EditorBinaryImport>,
    transaction_id: Option<&str>,
) -> Result<EditorBatchResult> {
    send_editor_change_batches_with_options(
        bridge,
        changes,
        binary_import,
        transaction_id,
        false,
        None,
    )
}

fn apply_pre_import_root_changes(
    bridge: &BridgeServer,
    changes: &EditorChangeSet,
    native_import: bool,
    transaction_id: Option<&str>,
    summary: &mut Map<String, Value>,
) -> Result<(
    Vec<EditorPropertyChange>,
    crate::editor::native_roots::NativeRootVerification,
)> {
    let pre_import_changes = changes
        .property_changes
        .iter()
        .filter_map(|change| {
            let mut first = change.clone();
            first
                .properties
                .retain(|name, _| pre_import_property(change, name, native_import));
            if first.properties.is_empty() {
                return None;
            }
            first.reset_properties.clear();
            first.attributes.clear();
            first.deleted_attributes.clear();
            Some(first)
        })
        .collect::<Vec<_>>();
    let mut pre_import_verification =
        crate::editor::native_roots::NativeRootVerification::default();
    if !pre_import_changes.is_empty() {
        let started = Instant::now();
        let result = bridge.call(
            "applyEditorChanges",
            json!({
                "instanceChanges": [], "sourceChanges": [],
                "propertyChanges": pre_import_changes, "transactionId": transaction_id,
            }),
        )?;
        merge_editor_summary_checked(summary, &result)?;
        pre_import_verification =
            crate::editor::native_roots::apply(bridge, summary, transaction_id)?;
        if native_import {
            pre_import_verification =
                crate::editor::native_roots::NativeRootVerification::default();
        }
        log_timing("native editor pre-import root apply", started);
    }
    Ok((pre_import_changes, pre_import_verification))
}

#[derive(Default)]
struct BinaryImportOutcome {
    payload_verified_services: std::collections::BTreeSet<String>,
    inline_property_summary: Option<Value>,
    inline_verify_summary: Option<Value>,
    inline_native_root_targets: Option<Value>,
    inline_post_import_sources: Option<Value>,
    inline_verify_rows_kept: Option<Vec<EditorPropertyChange>>,
    inline_verify_rows_sent: bool,
}

fn run_editor_binary_import(
    bridge: &BridgeServer,
    binary_import: &mut EditorBinaryImport,
    changes: &EditorChangeSet,
    (property_changes, pre_import_verification, native_import): (
        &[EditorPropertyChange],
        &crate::editor::native_roots::NativeRootVerification,
        bool,
    ),
    transaction_id: Option<&str>,
    summary: &mut Map<String, Value>,
) -> Result<BinaryImportOutcome> {
    binary_import.finish_encode()?;
    let transaction_id =
        transaction_id.context("Native editor import requires an active transaction")?;
    let container_settings = container_setting_rows(changes, binary_import);
    let no_post_import_instances_or_sources =
        !has_post_import_instance_or_source_changes(changes, binary_import);
    let can_inline_properties = binary_import.native_replacement.is_some()
        && no_post_import_instances_or_sources
        && !property_changes.is_empty()
        && property_changes.len() <= PROPERTY_BATCH_MAX_ITEMS;
    let inline_verify_rows = if can_inline_properties {
        build_inline_verify_rows(
            &container_settings,
            property_changes,
            pre_import_verification,
            native_import,
        )
    } else {
        None
    };
    let inline_verify_source_selectors =
        if binary_import.native_replacement.is_some() && no_post_import_instances_or_sources {
            build_inline_verify_source_selectors(changes)
        } else {
            None
        };
    let mut out = BinaryImportOutcome {
        inline_verify_rows_sent: inline_verify_rows.is_some(),
        ..Default::default()
    };
    let mut response = send_editor_binary_import(
        bridge,
        binary_import,
        transaction_id,
        &container_settings,
        InlinePostImport {
            properties: can_inline_properties.then_some(property_changes),
            verify_properties: inline_verify_rows.as_deref(),
            verify_source_selectors: inline_verify_source_selectors.as_deref(),
        },
    )?;
    out.inline_verify_rows_kept = inline_verify_rows;
    let mut additive_native_roots = None;
    if let Some(object) = response.as_object_mut() {
        out.inline_property_summary = object
            .remove("postImportPropertySummary")
            .filter(|value| !value.is_null());
        out.inline_verify_summary = object
            .remove("postImportVerifySummary")
            .filter(|value| !value.is_null());
        out.inline_native_root_targets = object
            .remove("postImportNativeRootTargets")
            .filter(|value| !value.is_null());
        out.inline_post_import_sources = object
            .remove("postImportSources")
            .filter(|value| !value.is_null());
        additive_native_roots = object
            .remove("_additiveNativeRoots")
            .filter(|value| !value.is_null());
    }
    out.payload_verified_services = verified_payload_services(binary_import, &response);
    merge_editor_summary_checked(summary, &response)?;
    if let Some(roots) = additive_native_roots {
        summary.insert("_additiveNativeRoots".to_string(), roots);
    }
    summary.insert(
        "binaryBytes".to_string(),
        json!(binary_import.bytes.len() as u64),
    );
    summary.insert(
        "binaryInstances".to_string(),
        json!(binary_import.instance_count as u64),
    );
    Ok(out)
}

pub(crate) fn send_editor_change_batches_with_options(
    bridge: &BridgeServer,
    changes: &EditorChangeSet,
    mut binary_import: Option<&mut EditorBinaryImport>,
    transaction_id: Option<&str>,
    inline_commit: bool,
    inline_release: Option<&Value>,
) -> Result<EditorBatchResult> {
    let mut summary = Map::new();
    summary.insert("ok".to_string(), Value::Bool(true));
    let instance_queued = changes
        .instance_changes
        .iter()
        .map(|change| change.instances.len())
        .sum::<usize>();
    summary.insert("instanceQueued".to_string(), json!(instance_queued as u64));
    summary.insert(
        "sourceQueued".to_string(),
        json!(changes.source_changes.len() as u64),
    );
    let bulk_instances = changes
        .bulk_property_patches
        .iter()
        .map(|patch| patch.instance_count)
        .sum::<usize>();
    summary.insert(
        "propertyQueued".to_string(),
        json!((changes.property_changes.len() + bulk_instances) as u64),
    );

    if changes.instance_changes.is_empty()
        && changes.source_changes.is_empty()
        && changes.property_changes.is_empty()
        && changes.bulk_property_patches.is_empty()
    {
        summary.insert("noops".to_string(), json!(0));
        return Ok(EditorBatchResult {
            summary,
            individual_dispatches: 0,
            commit_result: None,
            release_result: None,
            post_import_sources: None,
        });
    }

    // Material mode changes Terrain's default colors. Lighting changes rebuild
    // the rendered scene: set them before populating it. These retained fields
    // are excluded from the binary payload and use the ordinary undo fences.
    let native_import = binary_import
        .as_deref()
        .is_some_and(EditorBinaryImport::is_native_replacement);
    let (pre_import_changes, mut pre_import_verification) = apply_pre_import_root_changes(
        bridge,
        changes,
        native_import,
        transaction_id,
        &mut summary,
    )?;

    let property_changes =
        collect_post_import_property_changes(changes, binary_import.as_deref(), native_import);
    let BinaryImportOutcome {
        payload_verified_services,
        inline_property_summary,
        inline_verify_summary,
        inline_native_root_targets,
        inline_post_import_sources,
        inline_verify_rows_kept,
        inline_verify_rows_sent,
    } = if let Some(binary_import) = binary_import.as_deref_mut() {
        run_editor_binary_import(
            bridge,
            binary_import,
            changes,
            (&property_changes, &pre_import_verification, native_import),
            transaction_id,
            &mut summary,
        )?
    } else {
        BinaryImportOutcome::default()
    };

    let has_other_changes = binary_import.is_some()
        || !changes.instance_changes.is_empty()
        || !changes.source_changes.is_empty()
        || !changes.property_changes.is_empty();
    let (before_delta_patches, after_delta_patches) = partition_bulk_patches_by_service(
        &changes.bulk_property_patches,
        &changes.instance_changes,
    );
    let mut bulk_verified_services = std::collections::BTreeSet::new();
    let mut commit_result = None;
    let mut release_result = None;
    if !before_delta_patches.is_empty() {
        let started = Instant::now();
        let (verified, _, _) = send_bulk_property_patches(
            bridge,
            &before_delta_patches,
            transaction_id,
            false,
            None,
            &mut summary,
        )?;
        log_timing("native editor bulk property patches", started);
        bulk_verified_services.extend(verified);
        if summary.get("fallbackFullCapture").and_then(Value::as_bool) == Some(true) {
            return Ok(EditorBatchResult {
                summary,
                individual_dispatches: 0,
                commit_result: None,
                release_result: None,
                post_import_sources: None,
            });
        }
    }

    if binary_import.is_none()
        && pre_import_changes.is_empty()
        && changes.bulk_property_patches.is_empty()
        && let Some(request) = combined_editor_change_batch(changes, transaction_id)?
    {
        let result = bridge.call("applyEditorChanges", request)?;
        merge_editor_summary_checked(&mut summary, &result).inspect_err(|error| {
            let entries = changes
                .instance_changes
                .iter()
                .flat_map(|change| &change.instances)
                .collect::<Vec<_>>();
            log_rejected_entries(error, &entries);
        })?;
        summary.insert(
            "sourceSent".to_string(),
            json!(changes.source_changes.len()),
        );
        summary.insert(
            "propertySent".to_string(),
            json!(changes.property_changes.len()),
        );
        let native_root_verification =
            crate::editor::native_roots::apply(bridge, &mut summary, transaction_id)?;
        if changes.capture_before_terrain
            && let Some(grids) = native_root_verification.before_terrain_grids.clone()
        {
            summary.insert("_beforeTerrainGrids".to_string(), grids);
        }
        crate::editor::native_geometry::apply(bridge, &mut summary, transaction_id)?;
        verify_in_place_editor_fields(
            bridge,
            changes,
            binary_import.as_deref(),
            transaction_id,
            &native_root_verification,
            &std::collections::BTreeSet::new(),
            &mut summary,
        )?;
        return Ok(EditorBatchResult {
            summary,
            individual_dispatches: native_root_verification.completed_dispatches,
            commit_result: None,
            release_result: None,
            post_import_sources: None,
        });
    }

    for instance_change in changes.instance_changes.iter().filter_map(|change| {
        let Some(import) = binary_import.as_deref() else {
            return Some(std::borrow::Cow::Borrowed(change));
        };
        if import.imports_service(&change.service) {
            return None;
        }
        if change.mode != "upsertInstances"
            || !change.instances.iter().any(|instance| {
                import.imports_path(
                    &change.service,
                    &instance.path_segments,
                    &instance.path_ordinals,
                )
            })
        {
            return Some(std::borrow::Cow::Borrowed(change));
        }
        let mut remaining = change.clone();
        remaining.instances.retain(|instance| {
            !import.imports_path(
                &change.service,
                &instance.path_segments,
                &instance.path_ordinals,
            )
        });
        (!remaining.instances.is_empty()).then_some(std::borrow::Cow::Owned(remaining))
    }) {
        if instance_change.mode == "reconcileService"
            && (instance_change.instances.len() > INSTANCE_BATCH_SIZE
                || instance_change.preserve_instances.len() > INSTANCE_BATCH_SIZE)
        {
            let session_id = format!(
                "{}-{}",
                instance_change.service,
                fnv1a_hex(
                    format!(
                        "{}:{}:{}",
                        instance_change.service,
                        instance_change.instances.len(),
                        instance_change.allow_deletes
                    )
                    .as_bytes()
                )
            );
            let total_chunks = instance_change
                .instances
                .len()
                .div_ceil(INSTANCE_BATCH_SIZE)
                .max(
                    instance_change
                        .preserve_instances
                        .len()
                        .div_ceil(INSTANCE_BATCH_SIZE),
                );
            for chunk_index in 0..total_chunks {
                let instance_start =
                    (chunk_index * INSTANCE_BATCH_SIZE).min(instance_change.instances.len());
                let instance_end =
                    (instance_start + INSTANCE_BATCH_SIZE).min(instance_change.instances.len());
                let preserve_start = (chunk_index * INSTANCE_BATCH_SIZE)
                    .min(instance_change.preserve_instances.len());
                let preserve_end = (preserve_start + INSTANCE_BATCH_SIZE)
                    .min(instance_change.preserve_instances.len());
                let instance_batch = &instance_change.instances[instance_start..instance_end];
                let preserve_batch =
                    &instance_change.preserve_instances[preserve_start..preserve_end];
                let mode = if chunk_index == 0 {
                    "beginReconcileService"
                } else if chunk_index + 1 == total_chunks {
                    "finishReconcileService"
                } else {
                    "reconcileServiceChunk"
                };
                let result = match bridge.call(
                    "applyEditorChanges",
                    json!({
                        "instanceChanges": [{
                            "mode": mode,
                            "service": &instance_change.service,
                            "allowDeletes": chunk_index + 1 == total_chunks && instance_change.allow_deletes,
                            "reconcileSession": &session_id,
                            "instances": instance_batch,
                            "preserveInstances": preserve_batch,
                        }],
                        "sourceChanges": [],
                        "propertyChanges": [],
                        "transactionId": transaction_id,
                    }),
                ) {
                    Ok(result) => result,
                    Err(error) => {
                        let _ = bridge.call(
                            "cancelEditorReconcile",
                            json!({
                                "service": &instance_change.service,
                                "reconcileSession": &session_id,
                            }),
                        );
                        return Err(error);
                    }
                };
                merge_editor_summary_checked(&mut summary, &result)
                    .inspect_err(|error| log_rejected_entries(error, instance_batch))?;
            }
        } else if instance_change.instances.len() > INSTANCE_BATCH_SIZE {
            for instance_batch in instance_change.instances.chunks(INSTANCE_BATCH_SIZE) {
                let result = bridge.call(
                    "applyEditorChanges",
                    json!({
                    "instanceChanges": [{
                        "mode": &instance_change.mode,
                        "service": &instance_change.service,
                        "allowDeletes": false,
                        "instances": instance_batch,
                    }],
                        "sourceChanges": [],
                        "propertyChanges": [],
                        "transactionId": transaction_id,
                    }),
                )?;
                merge_editor_summary_checked(&mut summary, &result)
                    .inspect_err(|error| log_rejected_entries(error, instance_batch))?;
            }
        } else {
            let result = bridge.call(
                "applyEditorChanges",
                json!({
                    "instanceChanges": [instance_change],
                    "sourceChanges": [],
                    "propertyChanges": [],
                    "transactionId": transaction_id,
                }),
            )?;
            merge_editor_summary_checked(&mut summary, &result)
                .inspect_err(|error| log_rejected_entries(error, &instance_change.instances))?;
        }
    }

    let mut source_changes = changes
        .source_changes
        .iter()
        .filter(|change| {
            !binary_import.as_deref().is_some_and(|import| {
                import.imports_path(
                    &change.service,
                    &change.path_segments,
                    &change.path_ordinals,
                )
            })
        })
        .collect::<Vec<_>>();
    source_changes.sort_by(|left, right| source_change_apply_order(left, right));
    summary.insert("sourceSent".to_string(), json!(source_changes.len() as u64));
    for source_batch in source_changes.chunks(SOURCE_BATCH_SIZE) {
        let result = bridge.call(
            "applyEditorChanges",
            json!({
                "instanceChanges": [],
                "sourceChanges": source_batch,
                "propertyChanges": [],
                "transactionId": transaction_id,
            }),
        )?;
        merge_editor_summary_checked(&mut summary, &result)?;
    }

    summary.insert(
        "propertySent".to_string(),
        json!((property_changes.len() + pre_import_changes.len()) as u64),
    );
    let started = Instant::now();
    if let Some(prop_summary) = inline_property_summary {
        merge_editor_summary_checked(&mut summary, &prop_summary)?;
        if let Some(targets) = inline_native_root_targets {
            summary.insert("nativeRootTargets".to_string(), targets);
        }
    } else {
        send_property_batches(bridge, &property_changes, transaction_id, &mut summary)?;
    }
    log_timing("native editor property batches", started);

    // Native mesh writes rebuild geometry, which moves welded neighbours and
    // resizes the part, so the rows written before them are applied again.
    let post_writes = NativePostWriteCounts::from_summary(&summary);
    let mesh_writes = post_writes.mesh;
    let root_writes = post_writes.root;
    let geometry_writes = post_writes.geometry;
    let reusable_inline_verify = post_writes.select_inline_verify_summary(
        inline_verify_summary.as_ref(),
        inline_verify_rows_sent,
        binary_import
            .as_deref()
            .is_some_and(|import| import.native_replacement.is_some()),
    );
    #[cfg(any(windows, target_os = "macos"))]
    let pre_verified_unreadable = if let (Some(verify_rows), Some(verify_summary)) =
        (inline_verify_rows_kept.as_deref(), reusable_inline_verify)
        && verify_summary["ok"] == true
        && verify_summary["verifyOnly"] == true
        && verify_summary["errors"].as_f64() == Some(0.0)
        && verify_summary["verifyMismatches"]
            .as_array()
            .is_some_and(Vec::is_empty)
    {
        Some(verify_unreadable_properties(
            bridge,
            verify_rows,
            verify_summary,
        )?)
    } else {
        None
    };
    #[cfg(not(any(windows, target_os = "macos")))]
    let pre_verified_unreadable: Option<u64> = {
        let _ = &inline_verify_rows_kept;
        None
    };
    if native_import && !pre_import_changes.is_empty() {
        let terrain_started = Instant::now();
        pre_import_verification = crate::editor::native_roots::verify_terrain_grids_after_import(
            bridge,
            &pre_import_changes,
        );
        log_timing(
            "native editor post-import terrain verification",
            terrain_started,
        );
    }
    let started = Instant::now();
    let mut native_root_verification =
        crate::editor::native_roots::apply(bridge, &mut summary, transaction_id)?;
    native_root_verification.extend(pre_import_verification);
    if changes.capture_before_terrain
        && let Some(grids) = native_root_verification.before_terrain_grids.clone()
    {
        summary.insert("_beforeTerrainGrids".to_string(), grids);
    }
    log_timing(
        &format!("native editor root apply ({root_writes} writes)"),
        started,
    );
    let started = Instant::now();
    crate::editor::native_geometry::apply(bridge, &mut summary, transaction_id)?;
    log_timing(
        &format!("native editor geometry apply ({geometry_writes} writes)"),
        started,
    );
    if mesh_writes && !property_changes.is_empty() {
        let started = Instant::now();
        // The root writes above are already finished; a second pass must not
        // register new ones, so only the ordinary setters are applied again.
        let ordinary_rows = property_changes
            .iter()
            .filter_map(|row| {
                let mut row = row.clone();
                row.properties.retain(|name, _| {
                    !crate::editor::native_roots::is_property(&row.class_name, name)
                });
                row.reset_properties.retain(|name| {
                    !crate::editor::native_roots::is_property(&row.class_name, name)
                });
                (!row.properties.is_empty()
                    || !row.reset_properties.is_empty()
                    || !row.attributes.is_empty()
                    || !row.deleted_attributes.is_empty())
                .then_some(row)
            })
            .collect::<Vec<_>>();
        send_property_batches(bridge, &ordinary_rows, transaction_id, &mut summary)?;
        log_timing("native editor property batches after mesh writes", started);
    }
    if let Some(import) = binary_import.as_deref().filter(|import| {
        import.native_replacement.is_some() || !payload_verified_services.is_empty()
    }) {
        let started = Instant::now();
        let mut rows = container_setting_rows(changes, import);
        rows.extend(property_changes);
        if import.native_replacement.is_none() {
            rows.extend(pre_import_changes);
            rows.retain(|row| payload_verified_services.contains(&row.service));
        }
        let verified_fields = if let Some(verify_summary) = reusable_inline_verify {
            verify_inline_native_property_rows(
                bridge,
                &rows,
                verify_summary,
                &native_root_verification,
                pre_verified_unreadable,
                &mut summary,
            )?
        } else {
            verify_native_property_rows(
                bridge,
                &rows,
                transaction_id.context("Native verification requires a transaction")?,
                &native_root_verification,
                &mut summary,
            )?
        };
        let expected_fields = rows
            .iter()
            .map(|row| row.properties.len() + row.attributes.len() + row.deleted_attributes.len())
            .sum::<usize>();
        crate::app::output::log_global(
            5,
            format_args!(
                "[renium] native import field proof: verified={verified_fields} expected={expected_fields}"
            ),
        );
        // The native factory or detached tree checked its complete receipt. Verify the
        // retained containers and every value applied outside that reader here,
        // rather than exporting all newly loaded instances a second time.
        // Additive groups and property resets retain ordinary readback.
        let services = import
            .groups
            .iter()
            .filter(|group| {
                verified_fields == expected_fields as u64
                    && (import.native_replacement.is_some()
                        || payload_verified_services.contains(&group.service))
                    && !import
                        .groups
                        .iter()
                        .any(|other| other.service == group.service && other.additive)
                    && !rows
                        .iter()
                        .any(|row| row.service == group.service && !row.reset_properties.is_empty())
            })
            .map(|group| group.service.clone())
            .collect::<std::collections::BTreeSet<_>>();
        summary.insert("nativeVerifiedServices".into(), json!(services));
        log_timing("native editor supplemental verification", started);
    }
    let has_scale_root_write = changes.property_changes.iter().any(|row| {
        matches!(row.class_name.as_str(), "Model" | "WorldModel")
            && (row.properties.contains_key("Scale")
                || row.reset_properties.iter().any(|name| name == "Scale"))
    });
    if !before_delta_patches.is_empty()
        && (mesh_writes || geometry_writes > 0 || has_scale_root_write)
    {
        for patch in &before_delta_patches {
            bulk_verified_services.remove(&patch.service);
        }
    }
    if !after_delta_patches.is_empty() {
        let started = Instant::now();
        let can_inline = inline_commit && !has_other_changes && before_delta_patches.is_empty();
        let (verified, committed, released) = send_bulk_property_patches(
            bridge,
            &after_delta_patches,
            transaction_id,
            can_inline,
            if can_inline { inline_release } else { None },
            &mut summary,
        )?;
        log_timing("native editor bulk property patches", started);
        bulk_verified_services.extend(verified);
        commit_result = committed;
        release_result = released;
    }
    verify_in_place_editor_fields(
        bridge,
        changes,
        binary_import.as_deref(),
        transaction_id,
        &native_root_verification,
        &bulk_verified_services,
        &mut summary,
    )?;
    Ok(EditorBatchResult {
        summary,
        individual_dispatches: native_root_verification.completed_dispatches,
        commit_result,
        release_result,
        post_import_sources: inline_post_import_sources,
    })
}

const BULK_PROPERTY_CHUNK_RAW_BYTES: usize = 8 * 1024 * 1024;
const BULK_TREE_NODE_BYTES: usize = 16;

fn encode_bulk_tree_nodes(nodes: &[crate::editor::types::BulkTreeNode]) -> String {
    let mut bytes = Vec::with_capacity(nodes.len() * BULK_TREE_NODE_BYTES);
    for node in nodes {
        bytes.extend_from_slice(&node.parent.to_le_bytes());
        bytes.extend_from_slice(&node.ordinal.to_le_bytes());
        bytes.extend_from_slice(&node.name_idx.to_le_bytes());
        bytes.extend_from_slice(&node.class_idx.to_le_bytes());
    }
    base64::encode(&bytes)
}

fn encode_u32_le(values: &[u32]) -> String {
    let mut bytes = Vec::with_capacity(values.len() * 4);
    for &value in values {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    base64::encode(&bytes)
}

fn encode_bulk_column_slice(
    column: &crate::editor::types::BulkPropertyColumn,
    range: std::ops::Range<usize>,
) -> Value {
    use crate::editor::types::{BulkColumnKind, BulkPropertyValues};
    let rows = encode_u32_le(&column.rows[range.clone()]);
    let count = range.len();
    let mut encoded = match &column.values {
        BulkPropertyValues::F32Const(value) => json!({
            "propertyName": column.property_name,
            "encoding": "f32_const",
            "count": count,
            "rows": rows,
            "value": f64::from(*value),
        }),
        BulkPropertyValues::F64Const(value) => json!({
            "propertyName": column.property_name,
            "encoding": "f64_const",
            "count": count,
            "rows": rows,
            "value": *value,
        }),
        BulkPropertyValues::BoolConst(value) => json!({
            "propertyName": column.property_name,
            "encoding": "bool_const",
            "count": count,
            "rows": rows,
            "value": *value,
        }),
        BulkPropertyValues::F32(values) => {
            let mut bytes = Vec::with_capacity(count * 4);
            for &value in &values[range] {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
            json!({
                "propertyName": column.property_name,
                "encoding": "f32",
                "count": count,
                "rows": rows,
                "values": base64::encode(&bytes),
            })
        }
        BulkPropertyValues::F64(values) => {
            let mut bytes = Vec::with_capacity(count * 8);
            for &value in &values[range] {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
            json!({
                "propertyName": column.property_name,
                "encoding": "f64",
                "count": count,
                "rows": rows,
                "values": base64::encode(&bytes),
            })
        }
        BulkPropertyValues::Bool(values) => json!({
            "propertyName": column.property_name,
            "encoding": "bool",
            "count": count,
            "rows": rows,
            "values": base64::encode(&values[range]),
        }),
        BulkPropertyValues::I32(values) => {
            let mut bytes = Vec::with_capacity(count * 4);
            for &value in &values[range] {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
            json!({
                "propertyName": column.property_name,
                "encoding": "i32",
                "count": count,
                "rows": rows,
                "values": base64::encode(&bytes),
            })
        }
        BulkPropertyValues::Vector3(values) => {
            let mut bytes = Vec::with_capacity(count * 12);
            for &[x, y, z] in &values[range] {
                bytes.extend_from_slice(&x.to_le_bytes());
                bytes.extend_from_slice(&y.to_le_bytes());
                bytes.extend_from_slice(&z.to_le_bytes());
            }
            json!({
                "propertyName": column.property_name,
                "encoding": "vector3",
                "count": count,
                "rows": rows,
                "values": base64::encode(&bytes),
            })
        }
        BulkPropertyValues::Color3(values) => {
            let mut bytes = Vec::with_capacity(count * 12);
            for &[r, g, b] in &values[range] {
                bytes.extend_from_slice(&r.to_le_bytes());
                bytes.extend_from_slice(&g.to_le_bytes());
                bytes.extend_from_slice(&b.to_le_bytes());
            }
            json!({
                "propertyName": column.property_name,
                "encoding": "color3",
                "count": count,
                "rows": rows,
                "values": base64::encode(&bytes),
            })
        }
        BulkPropertyValues::CFrame(values) => {
            let mut bytes = Vec::with_capacity(count * 48);
            for components in &values[range] {
                for &c in components {
                    bytes.extend_from_slice(&c.to_le_bytes());
                }
            }
            json!({
                "propertyName": column.property_name,
                "encoding": "cframe",
                "count": count,
                "rows": rows,
                "values": base64::encode(&bytes),
            })
        }
        BulkPropertyValues::Indexed { palette, indices } => json!({
            "propertyName": column.property_name,
            "encoding": "indexed",
            "count": count,
            "rows": rows,
            "palette": palette,
            "indices": encode_u32_le(&indices[range]),
        }),
    };
    match column.kind {
        BulkColumnKind::Property => {}
        BulkColumnKind::Attribute => {
            encoded["kind"] = Value::String("attribute".to_string());
        }
        BulkColumnKind::AttributesReplace => {
            encoded["kind"] = Value::String("attributes_replace".to_string());
        }
        BulkColumnKind::Tag => {
            encoded["kind"] = Value::String("tag".to_string());
        }
        BulkColumnKind::AssertModelScale => {
            encoded["kind"] = Value::String("assert_model_scale".to_string());
        }
        BulkColumnKind::AssertModelPivot => {
            encoded["kind"] = Value::String("assert_model_pivot".to_string());
        }
    }
    encoded
}

fn bulk_column_row_bytes(values: &crate::editor::types::BulkPropertyValues) -> usize {
    use crate::editor::types::BulkPropertyValues;
    match values {
        BulkPropertyValues::F32Const(_)
        | BulkPropertyValues::F64Const(_)
        | BulkPropertyValues::BoolConst(_) => 4,
        BulkPropertyValues::Bool(_) => 5,
        BulkPropertyValues::F32(_)
        | BulkPropertyValues::I32(_)
        | BulkPropertyValues::Indexed { .. } => 8,
        BulkPropertyValues::F64(_) => 12,
        BulkPropertyValues::Vector3(_) | BulkPropertyValues::Color3(_) => 16,
        BulkPropertyValues::CFrame(_) => 52,
    }
}

fn send_bulk_property_patches(
    bridge: &BridgeServer,
    patches: &[crate::editor::types::EditorBulkPropertyPatch],
    transaction_id: Option<&str>,
    inline_commit: bool,
    inline_release: Option<&Value>,
    summary: &mut Map<String, Value>,
) -> Result<(
    std::collections::BTreeSet<String>,
    Option<Value>,
    Option<Value>,
)> {
    let mut verified_services = std::collections::BTreeSet::new();
    let mut sent_instances = 0_u64;
    let mut commit_result = None;
    let mut release_result = None;
    let mut old_value_columns: Map<String, Value> = Map::new();
    let mut fallback_full_capture = false;
    let mut fallback_reason: Option<String> = None;
    let mut exact_retained = true;
    let mut patch_order: Vec<usize> = (0..patches.len()).collect();
    patch_order.sort_by_key(|&idx| {
        let p = &patches[idx];
        let has_precheck = p.expected_terrain_digest.is_some()
            || p.columns.iter().any(|c| {
                matches!(
                    c.kind,
                    crate::editor::types::BulkColumnKind::AssertModelScale
                        | crate::editor::types::BulkColumnKind::AssertModelPivot
                )
            });
        (!has_precheck, idx)
    });
    for (order_pos, &patch_index) in patch_order.iter().enumerate() {
        let patch = &patches[patch_index];
        let is_last_patch = order_pos + 1 == patch_order.len();
        let string_table_bytes = patch.strings.join("\0");
        let string_table_b64 = base64::encode(string_table_bytes.as_bytes());
        let total_nodes = patch.nodes.len();
        let tree_raw_bytes = total_nodes * BULK_TREE_NODE_BYTES + string_table_bytes.len();
        let tree_cache_key = {
            use sha2::{Digest, Sha256};
            let mut hasher = Sha256::new();
            hasher.update(patch.service.as_bytes());
            hasher.update((total_nodes as u64).to_le_bytes());
            hasher.update(string_table_bytes.as_bytes());
            for node in &patch.nodes {
                hasher.update(node.parent.to_le_bytes());
                hasher.update(node.ordinal.to_le_bytes());
                hasher.update(node.name_idx.to_le_bytes());
                hasher.update(node.class_idx.to_le_bytes());
            }
            format!("{:x}", hasher.finalize())
        };
        let mut total_verified = 0_u64;
        let mut protected_count = 0_usize;
        let mut service_side_effect_observed = false;
        let mut expected_terrain = patch.expected_terrain_digest.clone();
        let mut service_old_columns: Vec<Value> = Vec::new();

        let mut inline_tree = if tree_raw_bytes <= BULK_PROPERTY_CHUNK_RAW_BYTES {
            Some(json!({
                "strings": string_table_b64,
                "stringCount": patch.strings.len(),
                "nodeOffset": 0,
                "nodeCount": total_nodes,
                "totalNodes": total_nodes,
                "cacheKey": tree_cache_key,
                "nodes": encode_bulk_tree_nodes(&patch.nodes),
            }))
        } else {
            let max_nodes = (BULK_PROPERTY_CHUNK_RAW_BYTES / BULK_TREE_NODE_BYTES).max(1);
            let mut offset = 0;
            while offset < total_nodes {
                let end = (offset + max_nodes).min(total_nodes);
                let mut tree_obj = json!({
                    "nodeOffset": offset,
                    "nodeCount": end - offset,
                    "totalNodes": total_nodes,
                    "nodes": encode_bulk_tree_nodes(&patch.nodes[offset..end]),
                });
                if offset == 0 {
                    tree_obj["strings"] = json!(string_table_b64);
                    tree_obj["stringCount"] = json!(patch.strings.len());
                    tree_obj["cacheKey"] = json!(tree_cache_key);
                }
                let result = bridge.call(
                    "applyEditorBulkProperties",
                    json!({
                        "transactionId": transaction_id,
                        "service": patch.service,
                        "tree": tree_obj,
                        "columns": [],
                        "hasPackageTargets": !patch.package_targets.is_empty(),
                    }),
                )?;
                merge_editor_summary_checked(summary, &result)?;
                if result.get("treeCacheHit") == Some(&Value::Bool(true)) {
                    break;
                }
                offset = end;
            }
            None
        };

        let mut pending_columns: Vec<Value> = Vec::new();
        let mut pending_raw_bytes = if inline_tree.is_some() {
            tree_raw_bytes
        } else {
            0
        };

        let mut flush = |tree: &mut Option<Value>,
                         columns: &mut Vec<Value>,
                         raw_bytes: &mut usize,
                         commit: bool|
         -> Result<bool> {
            if tree.is_none() && columns.is_empty() {
                return Ok(false);
            }
            let has_columns = !columns.is_empty();
            let mut request = json!({
                "transactionId": transaction_id,
                "service": patch.service,
                "tree": tree.take(),
                "columns": std::mem::take(columns),
            });
            if !patch.package_targets.is_empty() {
                request["hasPackageTargets"] = Value::Bool(true);
            }
            if has_columns && let Some(digest) = expected_terrain.take() {
                request["expectedTerrainDigest"] = Value::String(digest);
            }
            if has_columns && patch.return_old_values {
                request["returnOldValues"] = Value::Bool(true);
            }
            if commit {
                request["commit"] = Value::Bool(true);
                if let Some(release) = inline_release {
                    request["releaseTracking"] = release.clone();
                }
            }
            *raw_bytes = 0;
            let result = bridge.call("applyEditorBulkProperties", request)?;
            if result.get("fallbackFullCapture") == Some(&Value::Bool(true)) {
                fallback_reason = result
                    .get("fallbackReason")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                return Ok(true);
            }
            if has_columns && result.get("exactRetained") != Some(&Value::Bool(true)) {
                exact_retained = false;
            }
            if result.get("sideEffectObserved") == Some(&Value::Bool(true)) {
                exact_retained = false;
                service_side_effect_observed = true;
            }
            if let Some(returned) = result.get("oldValueColumns").and_then(Value::as_array) {
                service_old_columns.extend(returned.iter().cloned());
            }
            if commit {
                if let Some(committed) = result.get("commitResult").cloned() {
                    commit_result = Some(committed);
                }
                if let Some(released) = result.get("releaseResult").cloned() {
                    release_result = Some(released);
                }
            }
            merge_editor_summary_checked(summary, &result)?;
            total_verified += result.get("verified").and_then(Value::as_u64).unwrap_or(0);
            protected_count += result
                .get("protectedWrites")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            Ok(false)
        };

        for column in &patch.columns {
            let per_row = bulk_column_row_bytes(&column.values).max(1);
            let total_rows = column.rows.len();
            let mut start = 0;
            while start < total_rows {
                if pending_raw_bytes >= BULK_PROPERTY_CHUNK_RAW_BYTES
                    && !pending_columns.is_empty()
                    && flush(
                        &mut inline_tree,
                        &mut pending_columns,
                        &mut pending_raw_bytes,
                        false,
                    )?
                {
                    fallback_full_capture = true;
                    break;
                }
                let remaining_budget =
                    BULK_PROPERTY_CHUNK_RAW_BYTES.saturating_sub(pending_raw_bytes);
                let max_rows = (remaining_budget / per_row).max(1);
                if pending_raw_bytes > 0
                    && !pending_columns.is_empty()
                    && remaining_budget < per_row * 64
                {
                    if flush(
                        &mut inline_tree,
                        &mut pending_columns,
                        &mut pending_raw_bytes,
                        false,
                    )? {
                        fallback_full_capture = true;
                        break;
                    }
                    continue;
                }
                let end = (start + max_rows).min(total_rows);
                pending_columns.push(encode_bulk_column_slice(column, start..end));
                pending_raw_bytes += (end - start) * per_row;
                start = end;
            }
            if fallback_full_capture {
                break;
            }
        }
        if !fallback_full_capture
            && flush(
                &mut inline_tree,
                &mut pending_columns,
                &mut pending_raw_bytes,
                inline_commit && is_last_patch,
            )?
        {
            fallback_full_capture = true;
        }
        if fallback_full_capture {
            summary.insert("fallbackFullCapture".to_string(), Value::Bool(true));
            if let Some(reason) = fallback_reason {
                summary.insert("fallbackReason".to_string(), Value::String(reason));
            }
            return Ok((std::collections::BTreeSet::new(), None, None));
        }
        if !service_old_columns.is_empty() {
            old_value_columns.insert(patch.service.clone(), Value::Array(service_old_columns));
        }

        sent_instances += patch.instance_count as u64;
        if total_verified == patch.field_count as u64
            && protected_count == 0
            && !service_side_effect_observed
        {
            verified_services.insert(patch.service.clone());
        }
    }
    if !patches.is_empty() {
        summary.insert("exactRetained".to_string(), Value::Bool(exact_retained));
    }
    if !old_value_columns.is_empty() {
        summary.insert(
            "_bulkOldValueColumns".to_string(),
            Value::Object(old_value_columns),
        );
    }
    let already_sent = summary
        .get("propertySent")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    summary.insert(
        "propertySent".to_string(),
        json!(already_sent + sent_instances),
    );
    Ok((verified_services, commit_result, release_result))
}

fn verify_in_place_editor_fields(
    bridge: &BridgeServer,
    changes: &EditorChangeSet,
    binary_import: Option<&EditorBinaryImport>,
    transaction_id: Option<&str>,
    native_roots: &crate::editor::native_roots::NativeRootVerification,
    bulk_verified_services: &std::collections::BTreeSet<String>,
    summary: &mut Map<String, Value>,
) -> Result<()> {
    // Filtered plans can intentionally omit requested fields. Their remaining
    // writes cannot prove the complete desired service snapshot.
    if changes.files_to_studio_filters_active {
        return Ok(());
    }
    let Some(transaction_id) = transaction_id else {
        return Ok(());
    };
    let database = rbx_reflection_database::get().ok();
    let resolve_reset = |class_name: &str, name: &str| -> Option<Value> {
        if name == "Tags" || (class_name == "MeshPart" && name == "CollisionFidelity") {
            return None;
        }
        crate::settings::equivalence::reflection_default_settings_value(database?, class_name, name)
    };
    let field_services = changes
        .property_changes
        .iter()
        .filter(|row| {
            !row.properties.is_empty()
                || !row.reset_properties.is_empty()
                || !row.attributes.is_empty()
                || !row.deleted_attributes.is_empty()
        })
        .map(|row| row.service.as_str())
        .chain(
            changes
                .instance_changes
                .iter()
                .map(|row| row.service.as_str()),
        )
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .filter(|service| {
            changes
                .property_changes
                .iter()
                .filter(|row| row.service == *service)
                .all(|row| {
                    row.reset_properties
                        .iter()
                        .all(|name| resolve_reset(&row.class_name, name).is_some())
                })
                && !changes.instance_changes.iter().any(|change| {
                    change.service == *service
                        && !matches!(change.mode.as_str(), "upsertInstances" | "deleteInstances")
                })
                && !changes
                    .source_changes
                    .iter()
                    .any(|change| change.service == *service && change.deleted)
                && (!changes
                    .bulk_property_patches
                    .iter()
                    .any(|patch| patch.service == *service)
                    || bulk_verified_services.contains(*service))
                && binary_import.is_none_or(|import| {
                    !import.groups.iter().any(|group| group.service == *service)
                        || (import.native_replacement.is_some()
                            && import
                                .groups
                                .iter()
                                .filter(|group| group.service == *service)
                                .all(|group| group.additive))
                })
        })
        .collect::<std::collections::BTreeSet<_>>();
    let mut verified_services = Vec::new();
    for service in field_services {
        let structural = changes
            .instance_changes
            .iter()
            .filter(|change| change.service == service)
            .any(|change| {
                change.mode == "deleteInstances"
                    || change
                        .instances
                        .iter()
                        .any(|instance| !instance.anchor_only)
            });
        if structural {
            let expected_instances = changes
                .instance_changes
                .iter()
                .filter(|change| change.service == service)
                .map(|change| {
                    change
                        .instances
                        .iter()
                        .filter(|instance| {
                            change.mode == "deleteInstances"
                                || binary_import.is_none_or(|import| {
                                    !import.imports_path(
                                        service,
                                        &instance.path_segments,
                                        &instance.path_ordinals,
                                    )
                                })
                        })
                        .count()
                })
                .sum::<usize>();
            if summary
                .get("instancesVerified")
                .and_then(|counts| counts.get(service))
                .and_then(Value::as_u64)
                .unwrap_or(0)
                != expected_instances as u64
            {
                continue;
            }
        }
        let rows = changes
            .property_changes
            .iter()
            .filter(|row| row.service == service)
            // Additive native roots already have the reader's identity/class
            // receipt and supplemental-field verification above. Verify the
            // existing objects changed alongside those roots here.
            .filter(|row| {
                binary_import.is_none_or(|import| {
                    !import.imports_path(service, &row.path_segments, &row.path_ordinals)
                })
            })
            .cloned()
            .map(|mut row| {
                for name in std::mem::take(&mut row.reset_properties) {
                    if let Some(value) = resolve_reset(&row.class_name, &name) {
                        row.properties.entry(name).or_insert(value);
                    }
                }
                row
            })
            .collect::<Vec<_>>();
        let expected = rows
            .iter()
            .map(|row| row.properties.len() + row.attributes.len() + row.deleted_attributes.len())
            .sum::<usize>();
        let verified =
            verify_native_property_rows(bridge, &rows, transaction_id, native_roots, summary)?;
        // Skipped native-only fields are not a proof. Keep that service's full
        // readback without discarding complete proofs for other services.
        if verified == expected as u64 {
            verified_services.push(service);
        }
    }
    for service in bulk_verified_services {
        let has_other_changes = changes
            .property_changes
            .iter()
            .any(|row| row.service == *service)
            || changes
                .instance_changes
                .iter()
                .any(|change| change.service == *service)
            || changes
                .source_changes
                .iter()
                .any(|change| change.service == *service && change.deleted)
            || binary_import
                .is_some_and(|import| import.groups.iter().any(|group| group.service == *service));
        if !has_other_changes && !verified_services.contains(&service.as_str()) {
            verified_services.push(service.as_str());
        }
    }
    if !verified_services.is_empty() {
        summary.insert("fieldVerifiedServices".into(), json!(verified_services));
    }

    Ok(())
}

fn verified_payload_services(
    import: &EditorBinaryImport,
    result: &Value,
) -> std::collections::BTreeSet<String> {
    let reported = result
        .get("payloadVerifiedServices")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<std::collections::BTreeSet<_>>();
    import
        .groups
        .iter()
        .filter(|group| {
            reported.contains(group.service.as_str())
                && import
                    .groups
                    .iter()
                    .filter(|other| other.service == group.service)
                    .all(|other| other.expected_structure.is_some() && !other.additive)
        })
        .map(|group| group.service.clone())
        .collect()
}

fn container_setting_rows(
    changes: &EditorChangeSet,
    binary_import: &EditorBinaryImport,
) -> Vec<EditorPropertyChange> {
    changes
        .property_changes
        .iter()
        .filter(|change| {
            binary_import.carries_container_settings(&change.service, &change.path_segments)
        })
        .map(|change| {
            let mut row = change.clone();
            row.reset_properties.clear();
            row.deleted_attributes.clear();
            // Studio derives the service pivot from its imported contents, and
            // captures omit it. Model pivots still require exact verification.
            if row.class_name == "Workspace" {
                row.properties.remove("WorldPivot");
                // The viewport camera stays in Studio and is deliberately
                // excluded by the property writer and verifier too.
                row.properties.remove("CurrentCamera");
            }
            row
        })
        .collect()
}

fn verify_inline_native_property_rows(
    bridge: &BridgeServer,
    rows: &[EditorPropertyChange],
    result: &Value,
    native_roots: &crate::editor::native_roots::NativeRootVerification,
    pre_verified_unreadable: Option<u64>,
    summary: &mut Map<String, Value>,
) -> Result<u64> {
    if rows.is_empty() {
        return Ok(0);
    }
    anyhow::ensure!(
        result["ok"] == true
            && result["verifyOnly"] == true
            && result["errors"].as_f64() == Some(0.0),
        "Studio did not complete read-only native property verification: {result}"
    );
    let mut verified = rows
        .iter()
        .map(|row| native_roots.verified_fields(row))
        .sum::<u64>();
    verified += result["verified"]
        .as_u64()
        .context("Studio omitted the verified property count")?;
    let mut mismatches = Vec::new();
    for mismatch in result["verifyMismatches"]
        .as_array()
        .context("Studio omitted container verification results")?
    {
        mismatches.push(
            mismatch
                .as_str()
                .context("Invalid container verification result")?
                .to_string(),
        );
    }
    #[cfg(any(windows, target_os = "macos"))]
    if mismatches.is_empty() {
        if let Some(count) = pre_verified_unreadable {
            verified += count;
        } else {
            let remaining = rows
                .iter()
                .cloned()
                .map(|mut row| {
                    native_roots.remove_verified_properties(&mut row);
                    row
                })
                .collect::<Vec<_>>();
            verified += verify_unreadable_properties(bridge, &remaining, result)?;
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = (bridge, pre_verified_unreadable);
    anyhow::ensure!(
        mismatches.is_empty(),
        "Studio did not retain native supplemental properties: {}",
        mismatches.join(", ")
    );
    summary.insert("nativePropertiesVerified".to_string(), json!(verified));
    Ok(verified)
}

fn verify_native_property_rows(
    bridge: &BridgeServer,
    rows: &[EditorPropertyChange],
    transaction_id: &str,
    native_roots: &crate::editor::native_roots::NativeRootVerification,
    summary: &mut Map<String, Value>,
) -> Result<u64> {
    if rows.is_empty() {
        return Ok(0);
    }
    let mut verified = rows
        .iter()
        .map(|row| native_roots.verified_fields(row))
        .sum::<u64>();
    let mut mismatches = Vec::new();
    // Credit the native setter's exact readback once. Ask the plugin to read
    // the remaining fields, including native setters that were already equal
    // and therefore needed no native invocation.
    let rows = rows
        .iter()
        .cloned()
        .map(|mut row| {
            native_roots.remove_verified_properties(&mut row);
            row
        })
        .filter(|row| {
            !row.properties.is_empty()
                || !row.attributes.is_empty()
                || !row.deleted_attributes.is_empty()
        })
        .collect::<Vec<_>>();
    for batch in rows.chunks(PROPERTY_BATCH_MAX_ITEMS) {
        let result = bridge.call(
            "applyEditorChanges",
            json!({
                "verifyOnly": true, "instanceChanges": [], "sourceChanges": [],
                "propertyChanges": batch, "transactionId": transaction_id,
            }),
        )?;
        anyhow::ensure!(
            result["ok"] == true
                && result["verifyOnly"] == true
                && result["errors"].as_f64() == Some(0.0),
            "Studio did not complete read-only native property verification: {result}"
        );
        verified += result["verified"]
            .as_u64()
            .context("Studio omitted the verified property count")?;
        #[cfg(any(windows, target_os = "macos"))]
        if result["verifyMismatches"]
            .as_array()
            .is_some_and(Vec::is_empty)
        {
            verified += verify_unreadable_properties(bridge, batch, &result)?;
        }
        for mismatch in result["verifyMismatches"]
            .as_array()
            .context("Studio omitted container verification results")?
        {
            mismatches.push(
                mismatch
                    .as_str()
                    .context("Invalid container verification result")?
                    .to_string(),
            );
        }
    }
    anyhow::ensure!(
        mismatches.is_empty(),
        "Studio did not retain native supplemental properties: {}",
        mismatches.join(", ")
    );
    summary.insert("nativePropertiesVerified".to_string(), json!(verified));
    Ok(verified)
}

#[cfg(any(windows, target_os = "macos", test))]
fn unreadable_property_rows(
    rows: &[EditorPropertyChange],
    result: &Value,
) -> Result<Vec<(usize, String)>> {
    let Some(fields) = result.get("unverifiedProperties") else {
        return Ok(Vec::new()); // Older plugins retain full snapshot verification.
    };
    let fields = fields
        .as_array()
        .context("Invalid unreadable property receipt")?;
    let mut seen = HashSet::new();
    let mut selected = Vec::with_capacity(fields.len());
    for field in fields {
        let index = field["row"]
            .as_u64()
            .and_then(|row| usize::try_from(row).ok())
            .and_then(|row| row.checked_sub(1))
            .context("Invalid unreadable property row")?;
        let name = field["name"]
            .as_str()
            .context("Invalid unreadable property name")?;
        anyhow::ensure!(
            rows.get(index)
                .is_some_and(|row| row.properties.contains_key(name))
                && seen.insert((index, name)),
            "Unreadable property receipt is outside the requested fields or duplicated"
        );
        selected.push((index, name.to_string()));
    }
    Ok(selected)
}

fn partition_bulk_patches_by_service(
    patches: &[crate::editor::types::EditorBulkPropertyPatch],
    instance_changes: &[crate::editor::types::EditorInstanceChange],
) -> (
    Vec<crate::editor::types::EditorBulkPropertyPatch>,
    Vec<crate::editor::types::EditorBulkPropertyPatch>,
) {
    let structural_services: std::collections::HashSet<&str> = instance_changes
        .iter()
        .filter(|change| crate::editor::sync::changes_instances(std::slice::from_ref(*change)))
        .map(|change| change.service.as_str())
        .collect();
    patches
        .iter()
        .cloned()
        .partition(|patch| structural_services.contains(patch.service.as_str()))
}

#[cfg(any(windows, target_os = "macos"))]
const UNREADABLE_PROPERTY_BATCH_LIMIT: usize = 32;

#[cfg(any(windows, target_os = "macos"))]
fn unreadable_property_batch(
    pid: u32,
    title: &str,
    rows: &[EditorPropertyChange],
    fields: &[(usize, String)],
) -> Result<Vec<bool>> {
    #[cfg(windows)]
    {
        anyhow::ensure!(
            fields.len() <= UNREADABLE_PROPERTY_BATCH_LIMIT,
            "Supplemental read exceeds batch bound"
        );
        let paths = fields
            .iter()
            .map(|(index, _)| serializer::NativePropertyPath {
                segments: &rows[*index].path_segments,
                ordinals: &rows[*index].path_ordinals,
            })
            .collect::<Vec<_>>();
        let names = fields
            .iter()
            .map(|(index, name)| (rows[*index].class_name.as_str(), name.as_str()))
            .collect::<Vec<_>>();
        let mut batch =
            serializer::NativePropertyBatch::new(pid, title, &paths, Duration::from_secs(2), None)?;
        batch
            .read_many(&names, Duration::from_secs(2), |index, value| {
                let (row, name) = &fields[index];
                let row = &rows[*row];
                value.and_then(|text| {
                    native_property_matches(&row.class_name, name, &row.properties[name], &text)
                })
            })?
            .into_iter()
            .collect()
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (pid, title, rows, fields);
        Ok(Vec::new()) // Keep the existing platform reader.
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn verify_unreadable_properties(
    bridge: &BridgeServer,
    rows: &[EditorPropertyChange],
    result: &Value,
) -> Result<u64> {
    use crate::studio::bridge::BridgeTarget;
    let fields = unreadable_property_rows(rows, result)?;
    if fields.is_empty() {
        return Ok(0);
    }
    let started = Instant::now();
    let info = bridge.cached_bridge_info_for_target(BridgeTarget::Edit)?;
    let pid = bridge.studio_pid_for_runtime(BridgeTarget::Edit, &info.runtime_id)?;
    let title = serializer::target_name(pid, &info.place_name)?;
    let mut batched_values = Vec::with_capacity(fields.len());
    let mut batch_ok = true;
    for chunk in fields.chunks(UNREADABLE_PROPERTY_BATCH_LIMIT) {
        match unreadable_property_batch(pid, &title, rows, chunk) {
            Ok(values) if values.len() == chunk.len() => batched_values.extend(values),
            Ok(_) => {
                batch_ok = false;
                break;
            }
            Err(error) => {
                crate::app::output::log_global(
                    5,
                    format_args!(
                        "[renium] native supplemental batch unavailable; using single reads: {error:#}"
                    ),
                );
                batch_ok = false;
                break;
            }
        }
    }
    let mut batched = if batch_ok {
        batched_values.into_iter()
    } else {
        Vec::new().into_iter()
    };
    let mut verified = 0;
    for (index, name) in fields {
        let row = &rows[index];
        let value = batched.next().map(Ok).unwrap_or_else(|| {
            serializer::read_property(
                pid,
                &title,
                &row.path_segments,
                &row.path_ordinals,
                &row.class_name,
                &name,
                Duration::from_secs(2),
            )
            .and_then(|text| {
                native_property_matches(&row.class_name, &name, &row.properties[&name], &text)
            })
        });
        let value = match value {
            Ok(value) => value,
            Err(error) => {
                // This is read-only. A locator/type/transport failure supplies no
                // proof; the existing full capture remains the correctness path.
                crate::app::output::log_global(
                    3,
                    format_args!(
                        "[renium] native supplemental read unavailable: service={} class={} property={name}; full readback required: {error:#}",
                        row.service, row.class_name
                    ),
                );
                continue;
            }
        };
        if value {
            verified += 1;
        } else {
            crate::app::output::log_global(
                5,
                format_args!(
                    "[renium] native supplemental read differs: service={} class={} property={name}; full readback required",
                    row.service, row.class_name
                ),
            );
        }
    }
    log_timing("native editor unreadable field verification", started);
    Ok(verified)
}

#[cfg(any(windows, target_os = "macos", test))]
fn native_property_matches(
    class: &str,
    name: &str,
    expected: &Value,
    actual: &str,
) -> Result<bool> {
    let expected =
        crate::studio::automation::property_access::saved_field_text(expected, class, name)?;
    Ok(crate::automation::property_access::property_text_matches(
        class, name, &expected, actual,
    ))
}

fn source_change_apply_order(
    left: &EditorSourceChange,
    right: &EditorSourceChange,
) -> std::cmp::Ordering {
    left.service
        .cmp(&right.service)
        .then_with(|| left.path_segments.len().cmp(&right.path_segments.len()))
        .then_with(|| left.path_segments.cmp(&right.path_segments))
        .then_with(|| left.path_ordinals.cmp(&right.path_ordinals))
}

fn merge_editor_summary(summary: &mut Map<String, Value>, result: &Value) {
    let Some(result) = result.as_object() else {
        return;
    };
    if result.get("ok").and_then(Value::as_bool) == Some(false) {
        summary.insert("ok".to_string(), Value::Bool(false));
    }
    for (key, value) in result {
        if key == "ok" {
            continue;
        }
        if key == "instancesVerified" {
            if let Some(counts) = value.as_object() {
                let target = summary.entry(key.clone()).or_insert_with(|| json!({}));
                if let Some(target) = target.as_object_mut() {
                    for (service, count) in counts {
                        if let Some(count) = count.as_u64() {
                            let previous = target.get(service).and_then(Value::as_u64).unwrap_or(0);
                            target.insert(service.clone(), json!(previous + count));
                        }
                    }
                }
            }
        } else if key == "protectedWrites"
            || key == "nativeGeometryWrites"
            || key == "nativeRootWrites"
        {
            let target = summary
                .entry(key.clone())
                .or_insert_with(|| Value::Array(Vec::new()));
            if let (Some(target), Some(values)) = (target.as_array_mut(), value.as_array()) {
                target.extend(values.iter().cloned());
            }
        } else if let Some(next) = value.as_f64() {
            let current = summary.get(key).and_then(Value::as_f64).unwrap_or(0.0);
            if let Some(number) = serde_json::Number::from_f64(current + next) {
                summary.insert(key.clone(), Value::Number(number));
            }
        } else if key == "errors" {
            summary.insert(key.clone(), value.clone());
        }
    }
}

/// When Studio cannot place an entry, the daemon log names the entries at
/// that path: class, ordinals, previous path and the match values the plugin
/// compared, so a refused twin push can be read without the plugin's state.
fn log_rejected_entries<T: serde::Serialize>(error: &anyhow::Error, entries: &[T]) {
    let text = format!("{error:#}");
    let Some(path) = text
        .split_once("Could not uniquely identify ")
        .map(|(_, rest)| rest.split(" (").next().unwrap_or(rest).to_string())
        .or_else(|| {
            // The plugin's entry key joins segments with its path separator
            // (NUL) and ends in "ord" plus the ordinals; keep the segments only.
            text.split_once("Ambiguous class replacement at ")
                .or_else(|| text.split_once("Could not identify the previous instance at "))
                .or_else(|| text.split_once("parent path was not found: "))
                .map(|(_, rest)| rest.split(';').next().unwrap_or(rest))
                .map(|key| key.split(" (").next().unwrap_or(key))
                .map(|key| {
                    let parts = key.split(['\0', '\u{1}']).collect::<Vec<_>>();
                    let end = parts
                        .iter()
                        .position(|part| *part == "ord")
                        .unwrap_or(parts.len());
                    parts[..end].join(".")
                })
        })
    else {
        return;
    };
    let mut shown = 0;
    for entry in entries {
        let Ok(entry) = serde_json::to_value(entry) else {
            continue;
        };
        let segments = entry
            .get("pathSegments")
            .and_then(Value::as_array)
            .map(|segments| {
                segments
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(".")
            })
            .unwrap_or_default();
        if !(segments == path
            || segments.ends_with(&format!(".{path}"))
            || path.ends_with(&format!(".{segments}")))
        {
            continue;
        }
        shown += 1;
        if shown > 400 {
            break;
        }
        let level = if shown > 3 { 5 } else { 3 };
        let keys = |name: &str| {
            entry
                .get(name)
                .and_then(Value::as_object)
                .map(|map| map.keys().cloned().collect::<Vec<_>>())
                .unwrap_or_default()
        };
        crate::app::output::log_global(
            level,
            format_args!(
                "[renium] rejected push entry {segments} class={} ordinals={} previous={}/{} identity={} id={} anchor={} recreate={} match={:?} properties={:?} attributes={:?}",
                entry
                    .get("className")
                    .and_then(Value::as_str)
                    .unwrap_or("?"),
                entry
                    .get("pathOrdinals")
                    .map(Value::to_string)
                    .unwrap_or_default(),
                entry
                    .get("previousPathSegments")
                    .map(Value::to_string)
                    .unwrap_or_default(),
                entry
                    .get("previousPathOrdinals")
                    .map(Value::to_string)
                    .unwrap_or_default(),
                entry
                    .get("previousSettingsId")
                    .and_then(Value::as_str)
                    .unwrap_or("-"),
                entry
                    .get("settingsId")
                    .and_then(Value::as_str)
                    .unwrap_or("?"),
                entry
                    .get("anchorOnly")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                entry
                    .get("recreate")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                entry
                    .get("matchProperties")
                    .map(Value::to_string)
                    .unwrap_or_default(),
                keys("properties"),
                keys("attributes"),
            ),
        );
    }
    if shown == 0 {
        let sample = entries
            .iter()
            .take(3)
            .filter_map(|entry| serde_json::to_value(entry).ok())
            .map(|entry| {
                entry
                    .get("pathSegments")
                    .map(Value::to_string)
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>();
        crate::app::output::log_global(
            3,
            format_args!(
                "[renium] rejected push batch of {} entries had none at {path}; first paths {sample:?}",
                entries.len()
            ),
        );
    }
}

fn merge_editor_summary_checked(summary: &mut Map<String, Value>, result: &Value) -> Result<()> {
    merge_editor_summary(summary, result);
    let errors = result.get("errors").and_then(Value::as_f64).unwrap_or(0.0);
    if result.get("ok").and_then(Value::as_bool) == Some(false) || errors > 0.0 {
        if let Some(error) = result.get("error").and_then(Value::as_str) {
            bail!("Studio rejected or failed an editor push batch: {error}");
        }
        bail!("Studio rejected or failed an editor push batch");
    }
    Ok(())
}

#[cfg(test)]
mod source_change_tests {
    use super::*;

    #[test]
    fn unreadable_receipts_only_credit_requested_fields_once() {
        let rows = vec![EditorPropertyChange {
            properties: Map::from_iter([("SignalBehavior".into(), json!("Deferred"))]),
            ..Default::default()
        }];
        assert!(
            unreadable_property_rows(&rows, &json!({}))
                .unwrap()
                .is_empty()
        );
        let receipt = json!({"row": 1, "name": "SignalBehavior"});
        assert_eq!(
            unreadable_property_rows(&rows, &json!({"unverifiedProperties": [receipt]})).unwrap(),
            vec![(0, "SignalBehavior".into())]
        );
        for fields in [
            json!([receipt, receipt]),
            json!([{"row":0,"name":"SignalBehavior"}]),
            json!([{"row":2,"name":"SignalBehavior"}]),
            json!([{"row":1,"name":"Other"}]),
        ] {
            assert!(
                unreadable_property_rows(&rows, &json!({"unverifiedProperties": fields})).is_err()
            );
        }
    }

    #[test]
    fn native_supplemental_comparison_uses_the_same_text_as_the_writer() {
        assert!(
            native_property_matches(
                "ServerScriptService",
                "LoadStringEnabled",
                &json!(false),
                "false"
            )
            .unwrap()
        );
        assert!(
            !native_property_matches(
                "ServerScriptService",
                "LoadStringEnabled",
                &json!(false),
                "true"
            )
            .unwrap()
        );
        // Bridge and saved JSON carry different enum metadata; both name the
        // same value. Only the getter's actual enum name supplies the proof.
        let expected = json!({"_type":"EnumItem", "name":"Future", "value":4});
        assert!(native_property_matches("Lighting", "Technology", &expected, "Future").unwrap());
        assert!(
            !native_property_matches("Lighting", "Technology", &expected, "ShadowMap").unwrap()
        );
        assert!(
            native_property_matches(
                "Terrain",
                "SmoothGrid",
                &json!({"_type":"BinaryString"}),
                ""
            )
            .is_err()
        );
    }

    #[test]
    fn pre_import_settings_only_move_retained_scene_configuration() {
        for (class, property, needs_import) in [
            ("MaterialService", "Use2022Materials", false),
            ("Lighting", "LightingStyle", true),
            ("Lighting", "PrioritizeLightingQuality", true),
        ] {
            let mut change = EditorPropertyChange {
                service: class.into(),
                class_name: class.into(),
                path_segments: vec![class.into()],
                ..Default::default()
            };
            assert!(pre_import_property(&change, property, true));
            assert_eq!(pre_import_property(&change, property, false), !needs_import);
            assert!(!pre_import_property(&change, "Name", true));
            change.path_segments.push("Child".into());
            assert!(!pre_import_property(&change, property, true));
            change.path_segments.pop();
            change.service = "Workspace".into();
            assert!(!pre_import_property(&change, property, true));
        }
        let terrain = EditorPropertyChange {
            service: "Workspace".into(),
            class_name: "Terrain".into(),
            path_segments: vec!["Workspace".into(), "Terrain".into()],
            ..Default::default()
        };
        assert!(pre_import_property(&terrain, "SmoothGrid", true));
        assert!(!pre_import_property(&terrain, "SmoothGrid", false));
        assert!(!pre_import_property(&terrain, "WaterColor", true));

        let ws = EditorPropertyChange {
            service: "Workspace".into(),
            class_name: "Workspace".into(),
            path_segments: vec!["Workspace".into()],
            properties: serde_json::from_value(json!({"UseNewLuauTypeSolver": "Enabled"})).unwrap(),
            ..Default::default()
        };
        let mut terrain_row = terrain.clone();
        terrain_row.properties = serde_json::from_value(json!({
            "SmoothGrid": {"_type": "BinaryString", "base64": "AQ=="},
            "Decoration": true,
        }))
        .unwrap();
        let rows = build_inline_verify_rows(
            &[ws, terrain_row],
            &[],
            &crate::editor::native_roots::NativeRootVerification::default(),
            true,
        )
        .unwrap();
        assert!(rows[0].properties.contains_key("UseNewLuauTypeSolver"));
        assert!(!rows[1].properties.contains_key("SmoothGrid"));
        assert!(rows[1].properties.contains_key("Decoration"));
    }

    #[test]
    fn bulk_patch_order_is_decided_per_patch_service() {
        use crate::editor::types::{
            EditorBulkPropertyPatch, EditorInstanceChange, EditorInstanceDescriptor,
        };
        let ws_patch = EditorBulkPropertyPatch {
            service: "Workspace".into(),
            strings: Vec::new(),
            nodes: Vec::new(),
            columns: Vec::new(),
            field_count: 1,
            instance_count: 1,
            expected_terrain_digest: None,
            return_old_values: false,
            package_targets: Vec::new(),
        };
        let rs_new_folder = EditorInstanceChange {
            service: "ReplicatedStorage".into(),
            mode: "upsertInstances".into(),
            allow_deletes: false,
            instances: vec![EditorInstanceDescriptor {
                settings_id: "f1".into(),
                class_name: "Folder".into(),
                path_segments: vec!["ReplicatedStorage".into(), "NewFolder".into()],
                path_ordinals: vec![1, 1],
                ..Default::default()
            }],
            preserve_instances: Vec::new(),
        };
        let ws_anchor_only = EditorInstanceChange {
            service: "Workspace".into(),
            mode: "upsertInstances".into(),
            allow_deletes: false,
            instances: vec![EditorInstanceDescriptor {
                settings_id: "m1".into(),
                class_name: "MeshPart".into(),
                path_segments: vec!["Workspace".into(), "MeshA".into()],
                path_ordinals: vec![1, 1],
                anchor_only: true,
                ..Default::default()
            }],
            preserve_instances: Vec::new(),
        };
        let (before, after) = partition_bulk_patches_by_service(
            std::slice::from_ref(&ws_patch),
            &[rs_new_folder.clone(), ws_anchor_only],
        );
        assert!(before.is_empty());
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].service, "Workspace");

        let ws_structural = EditorInstanceChange {
            service: "Workspace".into(),
            mode: "upsertInstances".into(),
            allow_deletes: false,
            instances: vec![EditorInstanceDescriptor {
                settings_id: "p1".into(),
                class_name: "Part".into(),
                path_segments: vec!["Workspace".into(), "MovedPart".into()],
                path_ordinals: vec![1, 1],
                ..Default::default()
            }],
            preserve_instances: Vec::new(),
        };
        let (before, after) = partition_bulk_patches_by_service(
            std::slice::from_ref(&ws_patch),
            &[rs_new_folder, ws_structural],
        );
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].service, "Workspace");
        assert!(after.is_empty());
    }

    #[test]
    fn imported_containers_keep_model_pivots_but_not_workspace_pivot() {
        use crate::editor::types::{
            EditorBinaryImportGroup, EditorNativePlan, EditorNativeReplacement,
        };

        let mut changes = EditorChangeSet::default();
        let mut groups = Vec::new();
        for class_name in ["Workspace", "Model"] {
            let path = vec![class_name.to_string()];
            changes.property_changes.push(EditorPropertyChange {
                service: class_name.into(),
                class_name: class_name.into(),
                path_segments: path.clone(),
                properties: serde_json::from_value(json!({"WorldPivot": "pivot", "Name": "root"}))
                    .unwrap(),
                ..Default::default()
            });
            groups.push(EditorBinaryImportGroup {
                service: class_name.into(),
                additive: false,
                target_path: path,
                count: 0,
                payload_root_name: String::new(),
                expected_structure: None,
                root_paths: vec![],
                root_settings_ids: vec![],
                instance_identities: None,
                viewport_camera: None,
                retained_roots: vec![],
                package_roots: vec![],
                mutation_package_roots: vec![],
                change_generation: None,
            });
        }
        let import = EditorBinaryImport {
            kept_rows: HashMap::new(),
            bytes: vec![],
            groups,
            fallback_reason: None,
            native_replacement: Some(EditorNativeReplacement {
                plan: EditorNativePlan {
                    bindings: vec![],
                    classes: vec![],
                    aliases: vec![],
                },
                batches: vec![],
                additive_roots: vec![],
            }),
            pending_encode: None,
            instance_count: 0,
            post_apply_properties_by_class: Default::default(),
            post_apply_properties_by_path: Default::default(),
            external_references_post_applied: false,
            viewport_references_post_applied: false,
        };
        let rows = container_setting_rows(&changes, &import);
        assert_eq!(rows.len(), 2);
        assert!(!rows[0].properties.contains_key("WorldPivot"));
        assert_eq!(rows[0].properties["Name"], "root");
        assert_eq!(rows[1].properties["WorldPivot"], "pivot");
        assert!(
            changes.property_changes[0]
                .properties
                .contains_key("WorldPivot")
        );
    }

    #[test]
    fn structural_receipts_accumulate_per_service_across_batches() {
        let mut summary = Map::new();
        for result in [
            json!({"instancesVerified": {"Workspace": 3, "ServerStorage": 1}}),
            json!({"instancesVerified": {"Workspace": 2}}),
            json!({"ok": true}),
            json!({"instancesVerified": {"Workspace": "unsupported"}}),
        ] {
            merge_editor_summary(&mut summary, &result);
        }
        assert_eq!(
            summary["instancesVerified"],
            json!({"Workspace": 5, "ServerStorage": 1})
        );
    }

    #[test]
    fn native_payload_cache_hit_survives_in_flight_eviction() {
        let slot = "native-in-flight-cache-test";
        let expected = b"native binary payload";
        let hash = "native-in-flight-cache-hash";
        native_payload_cache_insert(slot.into(), hash.into(), expected);
        let complete = AtomicBool::new(false);
        let result = receive_editor_binary_export_bytes_with_cache(
            "export",
            Some("Workspace"),
            Some(&complete),
            slot,
            |request| {
                assert_eq!(request["knownPayloadHash"], hash);
                assert_eq!(request["offset"], 0);
                // Concurrent services evict the entry after this export has
                // advertised it, before Studio replies with a cache hit.
                for index in 0..=NATIVE_PAYLOAD_CACHE_MAX_ENTRIES {
                    let key = format!("native-cache-pressure-{index}");
                    native_payload_cache_insert(key.clone(), key, &[index as u8]);
                }
                Ok(BridgeChunk {
                    start: 1,
                    next_start: 1,
                    total: expected.len(),
                    chunk: String::new(),
                    plugin_server_ms: None,
                    plugin_encode_ms: None,
                    serialization_complete: true,
                    payload_hash: Some(hash.into()),
                    payload_cache_hit: true,
                    compression: None,
                    uncompressed_bytes: None,
                })
            },
        )
        .unwrap();
        assert_eq!(result, expected);
        assert!(complete.load(Ordering::Acquire));
    }

    fn source_change(path: &[&str]) -> EditorSourceChange {
        EditorSourceChange {
            service: path[0].to_string(),
            settings_id: None,
            path_segments: path.iter().map(|segment| (*segment).to_string()).collect(),
            path_ordinals: vec![1; path.len()],
            class_name: "ModuleScript".to_string(),
            source: Some("return true".to_string()),
            deleted: false,
        }
    }

    #[test]
    fn source_containers_are_applied_before_their_children() {
        let parent = source_change(&["ReplicatedStorage", "Package", "Controller"]);
        let child = source_change(&["ReplicatedStorage", "Package", "Controller", "Maid"]);
        let mut changes = [&child, &parent];

        changes.sort_by(|left, right| source_change_apply_order(left, right));

        assert_eq!(changes[0].path_segments, parent.path_segments);
        assert_eq!(changes[1].path_segments, child.path_segments);
    }

    #[test]
    fn combined_batches_preserve_order_scope_and_chunk_limits() {
        use crate::editor::types::{EditorInstanceChange, EditorInstanceDescriptor};

        let parent = source_change(&["ReplicatedStorage", "Controller"]);
        let child = source_change(&["ReplicatedStorage", "Controller", "Maid"]);
        let mut changes = EditorChangeSet {
            source_changes: vec![child.clone(), parent.clone()],
            instance_changes: vec![EditorInstanceChange {
                mode: "upsert".into(),
                service: "ReplicatedStorage".into(),
                allow_deletes: false,
                instances: vec![EditorInstanceDescriptor::default()],
                preserve_instances: vec![],
            }],
            ..Default::default()
        };
        let request = combined_editor_change_batch(&changes, Some("tx"))
            .unwrap()
            .unwrap();
        assert_eq!(
            request["sourceChanges"][0]["pathSegments"],
            json!(parent.path_segments)
        );
        assert_eq!(
            request["sourceChanges"][1]["pathSegments"],
            json!(child.path_segments)
        );
        assert_eq!(request["transactionId"], "tx");
        changes.source_changes[0].source = Some("x".repeat(MAX_BRIDGE_CHUNK_BYTES));
        assert!(
            combined_editor_change_batch(&changes, None)
                .unwrap()
                .is_none()
        );
        changes.source_changes = vec![parent.clone(); SOURCE_BATCH_SIZE + 1];
        assert!(
            combined_editor_change_batch(&changes, None)
                .unwrap()
                .is_none()
        );
        changes.source_changes = vec![parent];
        changes.instance_changes[0].mode = "beginReconcileService".into();
        assert!(
            combined_editor_change_batch(&changes, None)
                .unwrap()
                .is_none()
        );
        changes.instance_changes[0].mode = "upsert".into();
        changes.instance_changes[0].instances = (0..=INSTANCE_BATCH_SIZE)
            .map(|_| EditorInstanceDescriptor::default())
            .collect();
        assert!(
            combined_editor_change_batch(&changes, None)
                .unwrap()
                .is_none()
        );
    }
}

fn send_property_batches(
    bridge: &BridgeServer,
    property_changes: &[EditorPropertyChange],
    transaction_id: Option<&str>,
    summary: &mut Map<String, Value>,
) -> Result<()> {
    let mut property_start = 0;
    while property_start < property_changes.len() {
        let mut property_end = property_start;
        let mut estimated_bytes = 256usize;
        while property_end < property_changes.len()
            && property_end - property_start < PROPERTY_BATCH_MAX_ITEMS
        {
            let change_bytes = serde_json::to_vec(&property_changes[property_end])?.len() + 1;
            if property_end > property_start
                && estimated_bytes.saturating_add(change_bytes) > MAX_BRIDGE_CHUNK_BYTES
            {
                break;
            }
            estimated_bytes = estimated_bytes.saturating_add(change_bytes);
            property_end += 1;
        }
        let property_batch = &property_changes[property_start..property_end];
        let result = bridge.call(
            "applyEditorChanges",
            json!({
                "instanceChanges": [],
                "sourceChanges": [],
                "propertyChanges": property_batch,
                "transactionId": transaction_id,
            }),
        )?;
        merge_editor_summary_checked(summary, &result)?;
        property_start = property_end;
    }

    Ok(())
}

struct NativePostWriteCounts {
    root: usize,
    geometry: usize,
    mesh: bool,
}

impl NativePostWriteCounts {
    fn from_summary(summary: &Map<String, Value>) -> Self {
        let root_rows = summary.get("nativeRootWrites").and_then(Value::as_array);
        let root = root_rows.map_or(0, Vec::len);
        let mesh =
            root_rows.is_some_and(|rows| rows.iter().any(|row| row["className"] == "MeshPart"));
        let geometry = summary
            .get("nativeGeometryWrites")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        Self {
            root,
            geometry,
            mesh,
        }
    }

    fn select_inline_verify_summary<'a>(
        &self,
        inline_verify_summary: Option<&'a Value>,
        inline_verify_rows_sent: bool,
        has_native_replacement: bool,
    ) -> Option<&'a Value> {
        (self.root == 0 && self.geometry == 0 && inline_verify_rows_sent && has_native_replacement)
            .then_some(inline_verify_summary)
            .flatten()
    }
}

#[cfg(test)]
mod export_worker_tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::{NativePostWriteCounts, run_workers_and_drain};

    #[test]
    fn inline_native_verify_is_rejected_when_root_or_geometry_writes_follow() {
        let ok_verify = serde_json::json!({
            "ok": true,
            "verifyOnly": true,
            "errors": 0,
            "verifyMismatches": [],
        });
        let empty = serde_json::Map::new();
        let with_root = serde_json::Map::from_iter([(
            "nativeRootWrites".into(),
            serde_json::json!([{ "className": "MeshPart" }]),
        )]);
        let with_geometry = serde_json::Map::from_iter([(
            "nativeGeometryWrites".into(),
            serde_json::json!([{ "className": "UnionOperation" }]),
        )]);
        let with_both = serde_json::Map::from_iter([
            (
                "nativeRootWrites".into(),
                serde_json::json!([{ "className": "MeshPart" }]),
            ),
            (
                "nativeGeometryWrites".into(),
                serde_json::json!([{ "className": "UnionOperation" }]),
            ),
        ]);
        assert!(
            NativePostWriteCounts::from_summary(&empty)
                .select_inline_verify_summary(Some(&ok_verify), true, true)
                .is_some()
        );
        assert!(
            NativePostWriteCounts::from_summary(&with_root)
                .select_inline_verify_summary(Some(&ok_verify), true, true)
                .is_none()
        );
        assert!(
            NativePostWriteCounts::from_summary(&with_geometry)
                .select_inline_verify_summary(Some(&ok_verify), true, true)
                .is_none()
        );
        assert!(
            NativePostWriteCounts::from_summary(&with_both)
                .select_inline_verify_summary(Some(&ok_verify), true, true)
                .is_none()
        );
        assert!(
            NativePostWriteCounts::from_summary(&empty)
                .select_inline_verify_summary(Some(&ok_verify), false, true)
                .is_none()
        );
        assert!(
            NativePostWriteCounts::from_summary(&empty)
                .select_inline_verify_summary(Some(&ok_verify), true, false)
                .is_none()
        );
    }

    #[cfg(windows)]
    #[test]
    fn empty_native_export_does_not_deadlock_overlay_workers() {
        let (done_tx, done_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let empty_signal = super::CaptureSignal::new(false);
            let empty_queue: std::sync::Mutex<std::collections::VecDeque<usize>> =
                std::sync::Mutex::new(std::collections::VecDeque::new());
            let fetched = std::sync::atomic::AtomicUsize::new(0);
            let count_fetch = |_: usize| {
                fetched.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            };
            std::thread::scope(|scope| {
                let guard = super::begin_capture_overlay_workers(
                    scope,
                    true,
                    true,
                    2,
                    &empty_signal,
                    &empty_queue,
                    &count_fetch,
                );
                std::mem::forget(guard);
            });
            assert_eq!(fetched.load(std::sync::atomic::Ordering::Relaxed), 0);

            let early_exit_signal = super::CaptureSignal::new(false);
            let queue: std::sync::Mutex<std::collections::VecDeque<usize>> =
                std::sync::Mutex::new(std::collections::VecDeque::from([1usize, 2usize]));
            std::thread::scope(|scope| {
                let _guard = super::begin_capture_overlay_workers(
                    scope,
                    true,
                    false,
                    2,
                    &early_exit_signal,
                    &queue,
                    &count_fetch,
                );
            });
            assert_eq!(fetched.load(std::sync::atomic::Ordering::Relaxed), 2);
            let _ = done_tx.send(());
        });
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("begin_capture_overlay_workers deadlocked on empty export or early exit");
    }

    #[test]
    fn export_workers_finish_when_the_caller_holds_the_only_pool_thread() {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .expect("single-thread pool");
        let (finished, wait) = mpsc::channel();
        std::thread::spawn(move || {
            let total = pool.install(|| {
                run_workers_and_drain(
                    4,
                    |worker_index, sender| {
                        let (doubled, tripled) =
                            rayon::join(|| worker_index * 2, || worker_index * 3);
                        sender.send(doubled + tripled).expect("drain is listening");
                    },
                    |receiver| {
                        (0..4)
                            .map(|_| receiver.recv().expect("worker result"))
                            .sum::<usize>()
                    },
                )
            });
            let _ = finished.send(total);
        });
        let total = wait
            .recv_timeout(Duration::from_secs(20))
            .expect("the export workers deadlocked inside a single-thread pool");
        assert_eq!(total, (0..4).map(|index| index * 5).sum::<usize>());
    }
}

#[cfg(all(test, any(windows, target_os = "macos")))]
#[path = "save_snapshot_tests.rs"]
mod save_snapshot_tests;
