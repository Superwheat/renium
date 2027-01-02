use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::app::output::{
    global_log_enabled, global_pretty_output, global_yes, log_global, print_json_result,
};
use crate::app::timing::{current_millis, elapsed_ms, log_timing};
use crate::automation::reconcile::{NamesakesNotPlaced, holds_digest, note_not_taken};
use crate::automation::requires::{astray_checks, astray_files, note_astray};
use crate::automation::{op, presence::OPENS_STUDIO};
use crate::bytecode::{
    SettingsFileLock, acquire_settings_file_locks, parse_path_and_ordinals, place_editor_target,
};
use crate::cli::{
    ApplyEditorDeleteArgs, ApplyEditorPropertyArgs, EditorMutationArgs, PushEditorChangesArgs,
};
use crate::daemon::daemon_control_request;
use crate::editor::diff::{
    CreatedRows, EditorPropertyScope, EditorTargetChangeOptions, append_editor_instance_reconcile,
    append_editor_target_changes, below_new_roots, brought_by_import,
    editor_instance_descriptor_for_known_path, editor_match_values, push_editor_instance_change,
};
use crate::editor::document::{
    EditorDocumentIndex, change_class, document_instance_index_by_settings_id,
    ensure_editor_source_target_with_index, read_editor_service_settings,
    read_editor_service_settings_cached, take_scripts,
};
use crate::editor::history::save_editor_history_entries;
use crate::editor::paths::{
    build_editor_instance_paths, build_editor_instance_paths_for_indices, editor_directory_target,
    editor_run_context_value, infer_editor_source_path_spec, infer_source_script, place_key,
    script_of_folder, script_place, service_from_changed_path,
};
use crate::editor::review::{
    EditorReviewOutcome, OutsideReferencePaths, ProtectedPlaceCache,
    apply_protected_writes_offline, editor_review_payload, is_externally_managed_editor_property,
    is_externally_managed_protected_write, is_user_facing_protected_write,
    local_place_path_for_bridge, marked_folders, normalize_editor_bridge_value,
    protected_root_write_rows_with_live_values, protected_write_matches_previous,
    request_editor_push_review, request_editor_push_review_payload, request_protected_write_review,
    studio_pid_for_bridge,
};
use crate::editor::types::{
    CreatedStore, EditedValues, EditorBinaryImport, EditorBulkPropertyPatch, EditorChangeSet,
    EditorHistoryEntry, EditorInstanceChange, EditorInstanceDescriptor, EditorInstancePath,
    EditorPreserveDescriptor, EditorPropertyChange, EditorPropertyFilter, EditorSettingsWrite,
    EditorSourceChange, EditorSourceTarget, PreparedEditorDocuments, SentParts,
    ServiceReaderFallback, StoreWrite, take_pre_routed_protected_writes,
};
use crate::project::config;
use crate::project::layout::{apply_configured_project_layout, configured_project_layout};
use crate::project::package_links::LinkEnforcement;
use crate::project::package_links::{
    apply_link_enforcement_to_changed_paths, build_link_enforcement,
    build_loaded_package_enforcement,
};
use crate::rbx::decode::rbx_reflection_class_is_a;
use crate::rbx::encode::rbx_model_property_descriptor;
use crate::roblox::services::DEFAULT_SYNC_SERVICES;
use crate::settings::bytecode::property_edit::decode_for_property_edit;
use crate::settings::bytecode::{SettingsBytecode, is_reference_object, settings_reference_index};
use crate::settings::equivalence::{SavedFieldDifference, drop_settings_document};
use crate::settings::instance::remove_instances_at_indices;
use crate::settings::tree::settings_children_by_parent;
use crate::studio::bridge::{
    BridgeApplicationError, BridgeServer, BridgeTarget, MAX_BRIDGE_CHUNK_BYTES,
    MAX_BRIDGE_REQUEST_BYTES, fit_in_one, in_one, this_program,
};
use crate::studio::native::editor::{
    Ending, FieldCheck, INSTANCE_BATCH_SIZE, property_change_needs_post_native_apply,
    send_editor_change_batches,
};
use crate::studio::native::import::{
    AskedBeside, BinaryImportSelection, build_editor_binary_import_with_documents,
    select_editor_binary_import,
};
use crate::studio::native::serializer::PackageAction;
use crate::system::LockRecover;
use crate::system::contents::read_own;
use crate::system::files::{
    absolutize_under, canonical_path, fnv1a_hex, is_service_settings_file_name, make_folder,
    path_key, publish_temp, reach, sanitize_name, service_settings_path, strip_extended_prefix,
    temp_path_for, validate_filesystem_instance_name,
};
use crate::system::listing::Listing;
use crate::system::text::normalized_source_bytes;

#[path = "sync_bulk.rs"]
mod bulk;

struct EditorTransaction<'a> {
    mutation_started: Option<&'a std::sync::atomic::AtomicBool>,
    bridge: &'a BridgeServer,
    id: String,
    /// What begins it in Studio, until that is sent.
    unsent: Option<Value>,
    /// Whether the plugin does several steps of a push in one request.
    joins: bool,
    plugin_session_id: Option<String>,
    active: bool,
    package_mutation: bool,
    package_dialog: Option<crate::studio::input::PackageChangesDialogWatcher>,
    auto_desynced_packages: Vec<String>,
    auto_desynced_package_targets: Vec<EditorPackageTarget>,
    package_runtime: Option<(u32, String)>,
    auto_desync_confirmed: bool,
}

#[derive(Clone)]
pub(crate) struct StudioChangeGuard {
    pub(crate) runtime_id: String,
    pub(crate) change_seq: u64,
    pub(crate) tracking_guard_id: Option<String>,
    pub(crate) service_generations: BTreeMap<String, u64>,
}

#[derive(Debug)]
pub(crate) struct StudioChangedBeforePush;

impl std::fmt::Display for StudioChangedBeforePush {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Studio changed while its filesystem update was being prepared")
    }
}

impl std::error::Error for StudioChangedBeforePush {}

#[derive(Default)]
struct EditorCommitStatus {
    verified_push_proof: Option<Value>,
    /// What the push had Studio put before others of its name.
    jumped: Option<Value>,
    package_mutation: bool,
    package_dialog_accepted: bool,
    auto_desynced_packages: Vec<String>,
    auto_desync_confirmed: bool,
    read_back: Option<Value>,
    /// How the tracking lease ended that the commit gave back.
    released: Option<Value>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EditorPackageTarget {
    pub(crate) path_segments: Vec<String>,
    pub(crate) path_ordinals: Vec<usize>,
    pub(crate) expected_version: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) creator: Option<PackageCreator>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) owned: Option<bool>,
}

/// Who published a package, as the Studio plugin read it from the catalog.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PackageCreator {
    #[serde(rename = "type")]
    pub(crate) kind: String,
    pub(crate) id: i64,
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) asset: String,
}

/// Packages of other owners that a push would change: the path of each, and
/// how it is told.
#[derive(Debug)]
pub(crate) struct ForeignPackages(pub(crate) Vec<(Vec<String>, String)>);

impl std::fmt::Display for ForeignPackages {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names = self.0.iter().map(|(_, name)| name.as_str());
        write!(
            formatter,
            "The change touches a Roblox package this account does not own: {}. Renium does not push into or desync packages owned by others; revert those files to the package's content, or unlink the package in Studio (right-click the root, Unlink from Package) and push again",
            names.collect::<Vec<_>>().join(", ")
        )
    }
}

impl std::error::Error for ForeignPackages {}

/// Refuses to touch packages this account does not own: Renium never desyncs
/// or rewrites someone else's package on the user's behalf.
pub(crate) fn ensure_packages_owned<'a>(
    packages: impl IntoIterator<Item = &'a EditorPackageTarget>,
) -> Result<()> {
    let foreign = packages
        .into_iter()
        .filter(|package| package.owned == Some(false))
        .map(|package| {
            let path = package.path_segments.join(".");
            let name = match &package.creator {
                Some(creator) if !creator.asset.is_empty() => format!(
                    "{path} (package '{}' by {} {})",
                    creator.asset,
                    creator.kind.to_ascii_lowercase(),
                    creator.name
                ),
                Some(creator) => format!(
                    "{path} (by {} {})",
                    creator.kind.to_ascii_lowercase(),
                    creator.name
                ),
                None => path,
            };
            (package.path_segments.clone(), name)
        })
        .collect::<Vec<_>>();
    if foreign.is_empty() {
        return Ok(());
    }
    Err(ForeignPackages(foreign).into())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EditorMutationPackages {
    pub(crate) packages: Vec<EditorPackageTarget>,
    /// The numbers, counted from 1, of the targets that Studio lacks.
    #[serde(default)]
    missing: Vec<usize>,
    /// Those that several instances could be.
    #[serde(default)]
    unsure: Vec<usize>,
    /// What the targets hold under the names each asks for.
    #[serde(default)]
    held: Vec<HeldValues>,
}

/// What an instance of Studio holds under the names it was asked for, and
/// those it holds nothing under. One that cannot be read is in neither.
#[derive(Deserialize)]
struct HeldValues {
    number: usize,
    #[serde(default)]
    values: Map<String, Value>,
    none: Vec<String>,
}

impl HeldValues {
    fn tell(self, id: &str, args: &PushEditorChangesArgs) {
        let Some(found) = &args.found else {
            return;
        };
        let values = self.values.into_iter().map(|(name, mut value)| {
            if let Some(reference) = value.as_object_mut() {
                reference.remove("debugId");
            }
            (name, Some(value))
        });
        let values = values.chain(self.none.into_iter().map(|name| (name, None)));
        let values = values.map(|(name, value)| ((id.to_string(), name), value));
        let mut found = found.lock_recover();
        found.values.extend(values);
        found.told.insert(id.to_string());
    }
}

pub(crate) fn package_root_property_is_override(class_name: &str, property_name: &str) -> bool {
    if property_name == "Name" {
        return true;
    }
    let Ok(database) = rbx_reflection_database::get() else {
        return false;
    };
    (rbx_reflection_class_is_a(database, class_name, "Model") && property_name == "WorldPivot")
        || (rbx_reflection_class_is_a(database, class_name, "BasePart")
            && matches!(property_name, "CFrame" | "Position" | "Orientation"))
        || (rbx_reflection_class_is_a(database, class_name, "GuiObject")
            && matches!(property_name, "Position" | "Rotation"))
        || (matches!(class_name, "ScreenGui" | "SurfaceGui" | "BillboardGui")
            && property_name == "Enabled")
}

fn property_change_can_modify_package_root(change: &EditorPropertyChange) -> bool {
    change
        .properties
        .keys()
        .chain(&change.reset_properties)
        .any(|name| !package_root_property_is_override(&change.class_name, name))
}

const ABANDONED_TRANSACTION: &str = "Studio released the failed transaction; unresolved Studio edits and rollback data are retained only in this plugin session and can be lost when the plugin reloads or Studio closes. Recovery has at most eight scheduled opportunities while the original Studio ownership remains valid. Local data release is scheduled 30 minutes after terminal transfer and waits for the exclusive gate. Package contents are not confirmed restored";
const NATIVE_OUTCOME_UNKNOWN: &str = "Native work has an unknown terminal outcome; rollback remains blocked because a native write may still be running. Restart Studio to clear this operation";

/// The rows that write the voxels of Terrain, which only Studio's own setter
/// does.
fn terrain_rows(changes: &EditorChangeSet) -> impl Iterator<Item = &EditorPropertyChange> {
    changes.property_changes.iter().filter(|change| {
        change.class_name == "Terrain"
            && (change.properties.keys().chain(&change.reset_properties))
                .any(|name| matches!(name.as_str(), "SmoothGrid" | "PhysicsGrid"))
    })
}

/// Whether Renium does nothing in Studio between the begin of the push and its
/// first change, as long as that goes into no package.
fn begins_with_a_change(changes: &EditorChangeSet, import: Option<&EditorBinaryImport>) -> bool {
    terrain_rows(changes).next().is_none()
        && import.is_none_or(|import| !import.is_native_replacement() && !import.has_packages())
}

fn begin_editor_transaction(
    bridge: &BridgeServer,
    id: &str,
    mut parameters: Value,
) -> Result<Value> {
    parameters["program"] = json!(this_program());
    let result =
        if crate::settings::held::payload_len(&parameters)? + 65536 > MAX_BRIDGE_REQUEST_BYTES {
            EditorTransaction::upload(bridge, id, parameters)
        } else {
            bridge.call("beginEditorTransaction", parameters)
        };
    result.map_err(|error| {
        if format!("{error:#}").contains("Another editor transaction is already active") {
            error.context("Studio still has an active editor transaction; wait for it to finish (`rbx lst` shows Live Sync's). One whose command is gone ends by itself")
        } else {
            error
        }
    })
}

/// Studio's answer to the `steps` that it ran with the begin of a push.
fn first_answer(mut first: Value, steps: &[(&str, Value)]) -> Result<Value> {
    if let Some(error) = first["error"].as_str() {
        let message = crate::app::output::without_plugin_line(error).to_owned();
        let method = steps[0].0.to_owned();
        return Err(BridgeApplicationError { method, message }.into());
    }
    Ok(first["answer"].take())
}

/// The result of the Luau that went along with the commit of a push.
fn what_was_read(answer: Option<Value>) -> Option<Value> {
    let read = answer.filter(|read| read["ok"] == true);
    read.map(|mut read| read["results"][0].take())
}

fn editor_transaction_state(result: &Value) -> Option<&str> {
    result.get("state").and_then(Value::as_str)
}

#[cfg(test)]
pub(super) mod transaction_recovery_tests {
    use super::*;
    use crate::studio::bridge::routing_tests::{connect, edit_info, fixture};
    use std::thread::{self, JoinHandle};
    use tungstenite::{Message, WebSocket, protocol::Role};

    /// A Studio that answers in turn; the thread returns what it was asked.
    fn scripted_bridge(
        responses: Vec<(&'static str, Value)>,
    ) -> (BridgeServer, JoinHandle<Vec<Value>>) {
        scripted_plugin(true, responses)
    }

    /// A plugin with these answers, or that of Renium 0.7.6 without `many_at_once`.
    pub(in crate::editor) fn scripted_plugin(
        many_at_once: bool,
        responses: Vec<(&'static str, Value)>,
    ) -> (BridgeServer, JoinHandle<Vec<Value>>) {
        let bridge = fixture();
        let mut info = edit_info("transaction-recovery", 19);
        info.many_at_once = many_at_once;
        let stream = connect(&bridge, 0, info);
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let peer = thread::spawn(move || {
            let mut socket = WebSocket::from_raw_socket(stream, Role::Client, None);
            let mut asked = Vec::new();
            for (method, mut response) in responses {
                let text = loop {
                    if let Message::Text(text) = socket.read().unwrap() {
                        break text;
                    }
                };
                let mut request: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(request["method"], method);
                response["id"] = request["id"].clone();
                socket
                    .send(Message::Text(response.to_string().into()))
                    .unwrap();
                asked.push(request["params"].take());
            }
            asked
        });
        (bridge, peer)
    }

    fn transaction(bridge: &BridgeServer) -> EditorTransaction<'_> {
        EditorTransaction {
            mutation_started: None,
            bridge,
            id: "retained".into(),
            unsent: None,
            joins: false,
            plugin_session_id: Some("original-plugin-session".into()),
            active: true,
            package_mutation: true,
            #[cfg(any(windows, target_os = "macos"))]
            package_dialog: None,
            #[cfg(not(any(windows, target_os = "macos")))]
            package_dialog: crate::studio::input::watch_package_changes_dialog(0).ok(),
            auto_desynced_packages: vec!["Workspace.Package".into()],
            auto_desynced_package_targets: vec![EditorPackageTarget {
                path_segments: vec!["Workspace".into(), "Package".into()],
                path_ordinals: vec![1, 1],
                expected_version: 1,
                creator: None,
                owned: Some(true),
            }],
            // Any attempt to Restore fails before native execution. Terminal
            // abandonment must never reach that attempt or clear Changed data.
            package_runtime: None,
            auto_desync_confirmed: true,
        }
    }

    fn state_response(state: &str) -> Value {
        json!({"ok": true, "result": {"state": state}})
    }

    /// Each request takes a frame of Studio, so one goes with the question
    /// that follows. Nothing that changes Studio goes before its answer.
    #[test]
    fn a_waiting_step_goes_with_the_next_question() {
        const FIRST: &str = "getStudioChangeState";
        const QUESTION: &str = "getLiveSourceBatch";
        const CHANGE: &str = "commitEditorTransaction";
        let answer = |result: Value| json!({"ok": true, "result": result});
        let rows = json!({"rows": []});
        let first = |held: bool, next: Option<&Value>| {
            let mut result = json!({ "held": held });
            if let Some(next) = next {
                result["next"] = next.clone();
            }
            (FIRST, answer(result))
        };
        let asked = (QUESTION, answer(rows.clone()));
        let changed = (CHANGE, answer(rows.clone()));
        for (method, answers, goes_on) in [
            (QUESTION, vec![first(true, Some(&rows))], true),
            // An older plugin does the first step alone.
            (QUESTION, vec![first(true, None), asked.clone()], true),
            (QUESTION, vec![first(false, Some(&rows))], false),
            (CHANGE, vec![first(true, None), changed], true),
            (CHANGE, vec![first(false, None)], false),
        ] {
            let count = answers.len();
            let (bridge, peer) = scripted_bridge(answers);
            let _step = BridgeServer::ask_beside(FIRST, json!({"start": true}), |answer| {
                anyhow::ensure!(answer?["held"] == true, "refused");
                Ok(())
            });
            let given = bridge.call(method, json!({"selectors": []}));
            assert_eq!(
                given.ok(),
                goes_on.then(|| rows.clone()),
                "{method}, {count}"
            );
            let sent = peer.join().unwrap();
            let next = &sent[0]["next"];
            assert_eq!(next["method"] == QUESTION, method == QUESTION, "{next}");
        }
        let (bridge, peer) = scripted_bridge(vec![asked]);
        drop(BridgeServer::ask_beside(FIRST, json!({}), |_| Ok(())));
        assert_eq!(bridge.call(QUESTION, json!({})).unwrap(), rows);
        peer.join().unwrap();
    }

    #[test]
    fn small_changes_beside_a_large_one_go_to_studio_in_one_request() {
        let modes = [
            "deleteInstances",
            "upsertInstances",
            "upsertInstances",
            "reconcileService",
            "upsertInstances",
        ];
        let mut changes = EditorChangeSet {
            instance_changes: Vec::from(modes.map(|mode| EditorInstanceChange {
                mode: mode.into(),
                service: "Workspace".into(),
                allow_deletes: false,
                instances: vec![EditorInstanceDescriptor::default()],
                preserve_instances: Vec::new(),
            })),
            ..Default::default()
        };
        let answer = (
            "applyEditorChanges",
            json!({"ok": true, "result": {"ok": true}}),
        );
        let large = vec![EditorInstanceDescriptor::default(); INSTANCE_BATCH_SIZE + 1];
        changes.instance_changes[4].instances = large;
        let (bridge, peer) = scripted_bridge(vec![answer; 4]);
        send_editor_change_batches(&bridge, &changes, None, None).unwrap();
        let sent = peer.join().unwrap();
        let sent = sent
            .iter()
            .map(|asked| asked["instanceChanges"].as_array().unwrap().len());
        assert_eq!(sent.collect::<Vec<_>>(), [3, 1, 1, 1]);
    }

    #[test]
    fn rollback_releases_terminal_ownership_before_package_restoration_failure() {
        for path in ["rollback", "commit", "commit-query", "prepare"] {
            let method = if path == "rollback" {
                "rollbackEditorTransaction"
            } else {
                "commitEditorTransaction"
            };
            let mut responses = Vec::new();
            if path == "commit-query" {
                responses.push((
                    method,
                    json!({"ok": false, "error": "injected RPC failure"}),
                ));
                responses.push(("getEditorTransactionState", state_response("rolledBack")));
            } else {
                responses.push((method, state_response("rolledBack")));
            }
            let (bridge, peer) = scripted_bridge(responses);
            let mut tx = transaction(&bridge);
            let result = match path {
                "rollback" => tx.rollback(),
                "prepare" => tx.prepare_snapshot(),
                _ => tx.commit().map(|_| ()),
            };
            assert!(
                format!("{:#}", result.unwrap_err()).contains("package runtime was not retained")
            );
            assert!(!tx.active && tx.package_dialog.is_none());
            drop(tx);
            peer.join().unwrap();
        }
    }

    #[test]
    fn failed_offline_snapshot_before_commit_rolls_back_the_open_transaction() {
        let (bridge, peer) = scripted_bridge(vec![(
            "rollbackEditorTransaction",
            state_response("rolledBack"),
        )]);
        let mut tx = transaction(&bridge);
        tx.auto_desynced_package_targets.clear();
        tx.auto_desynced_packages.clear();
        tx.package_mutation = false;
        let root = crate::tests::support::temp_dir("offline-prepare-rollback");
        let mut args = PushEditorChangesArgs::new(
            crate::cli::ProjectSourceArgs {
                project_root: root.clone(),
                src_root: "src".into(),
            },
            crate::cli::BridgeConnectionArgs::local(0.1),
        );
        let pending = PendingProtectedWrites {
            writes: vec![json!({"kind":"property","name":"SavedField","value":true})],
            supplemental: 1,
        };
        args.yes = true;
        let protected =
            prepare_protected_writes(&args, &bridge, pending, false, &HashSet::new(), false)
                .unwrap();
        assert!(protected.apply_offline);
        let snapshot = crate::editor::review::patch_place_protected_writes(
            &root.join("missing.rbxl"),
            &protected.writes,
        );
        let error = EditorTransaction::finish(Some(&mut tx), snapshot).unwrap_err();
        assert!(!tx.active, "{error:#}");
        peer.join().unwrap();
    }

    fn more_coins() -> EditorChangeSet {
        EditorChangeSet {
            property_changes: vec![EditorPropertyChange {
                service: "Workspace".into(),
                settings_id: None,
                path_segments: vec!["Workspace".into(), "Coins".into()],
                path_ordinals: vec![1, 1],
                class_name: "IntValue".into(),
                properties: Map::from_iter([("Value".into(), json!(3))]),
                reset_properties: Vec::new(),
                attributes: Map::new(),
                deleted_attributes: Vec::new(),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn a_push_is_checked_by_the_request_that_commits_it() {
        for held in [true, false] {
            let mut began = state_response("open");
            began["result"]["first"] = json!({"answer": {"ok": true}});
            let mut committed = state_response(if held { "committed" } else { "open" });
            let others = if held {
                json!([])
            } else {
                json!(["Coins.Value"])
            };
            committed["result"]["checked"] = json!({
                "ok": true, "verifyOnly": true, "errors": 0,
                "verified": usize::from(held), "verifyMismatches": others,
            });
            let (bridge, peer) = scripted_bridge(vec![
                ("beginEditorTransaction", began),
                ("commitEditorTransaction", committed),
            ]);
            let changes = more_coins();
            crate::editor::native_roots::RECORDED_WRITES.set(Some(Vec::new()));
            let mut transaction =
                EditorTransaction::begin(&bridge, &changes, None, None, None).unwrap();
            let sent = send_changes(&bridge, transaction.as_mut(), &changes, None, None);
            crate::editor::native_roots::RECORDED_WRITES.set(None);
            let mut sent = sent.unwrap();
            let check = sent.unchecked.map(|check| (check, &mut sent.summary));
            let mut transaction = transaction.unwrap();
            let done = transaction.commit_with_options(false, None, None, check);
            let verified = sent.summary.get("fieldVerifiedServices");
            assert_eq!(transaction.active, !held, "Studio left it open");
            assert_eq!(verified, held.then(|| json!(["Workspace"])).as_ref());
            match done {
                Ok(_) => assert!(held),
                Err(error) => assert!(format!("{error:#}").contains("Coins.Value")),
            }
            transaction.active = false;
            let asked = peer.join().unwrap().remove(1);
            assert_eq!(asked["check"]["verifyOnly"], true);
            assert_eq!(asked["check"]["transactionId"], asked["transactionId"]);
            let row = &asked["check"]["propertyChanges"][0];
            assert_eq!(row["properties"], json!({"Value": 3}));
        }
    }

    /// Studio commits an edited value with the request that writes it, after a
    /// look at what it holds, unless something of the push is left to Renium.
    #[test]
    fn an_edited_value_and_its_commit_are_one_request() {
        let committed = json!({
            "ok": true, "state": "committed", "verifiedPushProof": 7,
            "checked": {
                "ok": true, "verifyOnly": true, "errors": 0,
                "verified": 1, "verifyMismatches": [],
            },
        });
        let read = json!({"ok": true, "results": [[{"path": "Workspace.Crate"}]]});
        for ends in [true, false] {
            let mut applied = json!({
                "ok": true, "errors": 0, "attributeUpdated": 1, "sourcesHeld": 0,
                "next": if ends { read.clone() } else { json!({"ok": false}) },
            });
            if ends {
                applied["commitResult"] = committed.clone();
            }
            let mut began = state_response("open");
            began["result"]["first"] = json!({"answer": applied});
            let mut answers = vec![
                (
                    "getEditorMutationPackages",
                    json!({"ok": true, "result": {"packages": []}}),
                ),
                ("beginEditorTransaction", began),
            ];
            if !ends {
                let mut alone = committed.clone();
                alone["next"] = read.clone();
                let alone = json!({"ok": true, "result": alone});
                answers.push(("commitEditorTransaction", alone));
            }
            let (bridge, peer) = scripted_bridge(answers);
            let (root, mut args) = edited_crate();
            args.yes = true;
            args.read_back = Some("return {}".into());
            args.inline_release_tracking = Some(json!({"releaseTrackingGuardId": "push"}));
            crate::editor::native_roots::RECORDED_WRITES.set(Some(Vec::new()));
            let summary = push_editor_changes_with_warm_bridge(args, &bridge);
            crate::editor::native_roots::RECORDED_WRITES.set(None);
            let (summary, asked) = (summary.unwrap(), peer.join().unwrap());
            assert_eq!(summary["fieldVerifiedServices"], json!(["Workspace"]));
            assert_eq!(summary["verifiedPushProof"], 7);
            assert_eq!(summary["readBack"], json!([{"path": "Workspace.Crate"}]));
            let applied = &asked[1]["first"]["params"];
            assert_eq!(applied["next"]["method"], "executeLuau");
            let commits = [Some(&applied["commit"]), asked.get(2)];
            for commit in commits.into_iter().flatten() {
                assert_eq!(commit["releaseTracking"]["releaseTrackingGuardId"], "push");
                let row = &commit["check"]["propertyChanges"][0];
                assert_eq!(row["attributes"], json!({"Tier": 2}));
            }
            fs::remove_dir_all(root).unwrap();
        }
    }

    /// The new instances of a push, the values that Studio's reader leaves out
    /// of them and the commit are one request.
    #[test]
    fn new_instances_and_their_commit_are_one_request() {
        let path = vec!["ReplicatedStorage".to_string(), "New".to_string()];
        let mut import = super::sync_tests::replacement_fixture();
        import.post_apply_properties_by_class =
            [("Part".into(), ["CastShadow".into()].into())].into();
        let group = &mut import.groups[0];
        group.additive = true;
        group.root_paths = vec![crate::editor::types::EditorBinaryRootPath {
            path_segments: path.clone(),
            path_ordinals: vec![1, 1],
        }];
        group.instance_identities = Some(crate::editor::types::EditorBinaryStructure {
            strings: vec!["New".into(), "Part".into()],
            nodes: String::new(),
        });
        let changes = EditorChangeSet {
            property_changes: vec![EditorPropertyChange {
                service: path[0].clone(),
                class_name: "Part".into(),
                path_segments: path,
                path_ordinals: vec![1, 1],
                properties: Map::from_iter([
                    ("Anchored".into(), json!(true)),
                    ("CastShadow".into(), json!(false)),
                ]),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(ends_with_a_change(&changes, Some(&import)));
        import.pending_encode = Some(crate::editor::types::PendingNativeImportEncode::new(
            thread::spawn(|| bail!("nothing to load")),
            Default::default(),
        ));
        assert!(!ends_with_a_change(&changes, Some(&import)));
        import.pending_encode = None;
        let checked = json!({
            "ok": true, "verifyOnly": true, "errors": 0,
            "verified": 1, "verifyMismatches": [],
        });
        let mut began = state_response("open");
        began["result"]["first"] = json!({"answer": {"ok": true, "next": {
            "ok": true, "imported": 1, "next": {
                "ok": true, "errors": 0,
                "commitResult": {"ok": true, "state": "committed", "checked": checked},
            },
        }}});
        let (bridge, peer) = scripted_bridge(vec![("beginEditorTransaction", began)]);
        crate::editor::native_roots::RECORDED_WRITES.set(Some(Vec::new()));
        let transaction = EditorTransaction::begin(&bridge, &changes, Some(&import), None, None);
        let mut transaction = transaction.unwrap();
        let ending = Ending {
            release: None,
            read_back: None,
        };
        let sent = send_changes(
            &bridge,
            transaction.as_mut(),
            &changes,
            Some(&mut import),
            Some(ending),
        );
        crate::editor::native_roots::RECORDED_WRITES.set(None);
        let sent = sent.unwrap();
        assert_eq!(
            sent.summary["fieldVerifiedServices"],
            json!(["ReplicatedStorage"])
        );
        let mut transaction = transaction.unwrap();
        transaction
            .commit_response(sent.committed.unwrap())
            .unwrap();
        let asked = peer.join().unwrap();
        let mut step = &asked[0]["first"];
        for method in ["beginEditorBinaryImport", "finishEditorBinaryImport"] {
            assert_eq!(step["method"], method);
            step = &step["params"]["next"];
        }
        assert_eq!(step["method"], "applyEditorChanges");
        let beside = json!({"CastShadow": false});
        let (written, check) = (&step["params"], &step["params"]["commit"]["check"]);
        for rows in [written, check] {
            assert_eq!(rows["propertyChanges"][0]["properties"], beside);
        }
    }

    #[test]
    fn a_push_whose_first_change_fails_with_its_begin_is_taken_back() {
        let mut began = state_response("open");
        began["result"]["first"] = json!({"error": "no such parent"});
        let (bridge, peer) = scripted_bridge(vec![
            ("beginEditorTransaction", began),
            ("rollbackEditorTransaction", state_response("rolledBack")),
        ]);
        let changes = more_coins();
        crate::editor::native_roots::RECORDED_WRITES.set(Some(Vec::new()));
        let mut transaction =
            EditorTransaction::begin(&bridge, &changes, None, None, None).unwrap();
        let sent = send_changes(&bridge, transaction.as_mut(), &changes, None, None);
        crate::editor::native_roots::RECORDED_WRITES.set(None);
        let sent = EditorTransaction::finish(transaction.as_mut(), sent.map(|_| ()));
        assert!(format!("{:#}", sent.unwrap_err()).contains("no such parent"));
        assert!(!transaction.unwrap().active);
        let asked = peer.join().unwrap();
        assert_eq!(
            asked[0]["first"]["params"]["transactionId"],
            asked[1]["transactionId"]
        );
    }

    #[test]
    fn a_commit_reads_back_what_studio_holds() {
        for in_one_request in [true, false] {
            let read = json!({"ok": true, "results": [[{"path": "Workspace.Part"}]]});
            let mut committed = state_response("committed");
            committed["result"]["releaseResult"] = json!({"retainedPushProof": 7});
            let mut responses = Vec::new();
            if in_one_request {
                committed["result"]["next"] = read;
            } else {
                responses.push(("executeLuau", json!({"ok": true, "result": read})));
            }
            responses.insert(0, ("commitEditorTransaction", committed));
            let (bridge, peer) = scripted_bridge(responses);
            let (code, release) = ("return {}", json!({"releaseTrackingGuardId": "push"}));
            let status =
                transaction(&bridge).commit_with_options(false, Some(code), Some(&release), None);
            let status = status.unwrap();
            assert_eq!(status.read_back, Some(json!([{"path": "Workspace.Part"}])));
            assert_eq!(status.released, Some(json!({"retainedPushProof": 7})));
            let asked = peer.join().unwrap();
            assert_eq!(asked[0]["releaseTracking"], release);
            assert_eq!(asked[0]["next"]["method"], "executeLuau");
            assert_eq!(asked[0]["next"]["params"]["code"], "return {}");
        }
    }

    /// A project with an edited `Crate` that holds a `Lid`, and its push.
    fn edited_crate() -> (PathBuf, PushEditorChangesArgs) {
        use crate::settings::bytecode::SettingsBytecodeInstance;

        let root = crate::tests::support::temp_dir("edited-and-missing");
        let store = root.join("instances/Workspace.renium");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("renium.project.jsonc"), r#"{"schemaVersion":1}"#).unwrap();
        let row = |id: &str, class: &str, parent| {
            SettingsBytecodeInstance::new(id.into(), id.into(), class.into(), parent)
        };
        let mut crate_row = row("Crate", "Model", Some(0));
        crate_row.attributes.insert("Tier".into(), json!(2));
        SettingsBytecode {
            version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
            instances: vec![
                row("Workspace", "Workspace", None),
                crate_row,
                row("Lid", "Part", Some(1)),
            ],
        }
        .write_file(&store)
        .unwrap();
        let edited = EditedValues {
            names: ["@Tier".to_string()].into(),
            ids: vec!["Crate".to_string()],
        };
        let mut args =
            crate::bytecode::edit::stored_instances_push(store, None, Vec::new(), vec![edited]);
        args.project.project_root = root.clone();
        (root, args)
    }

    #[test]
    fn the_plugin_of_an_older_renium_copies_only_what_a_push_changes() {
        let patch = |service: &str| crate::editor::types::EditorBulkPropertyPatch {
            service: service.into(),
            strings: Vec::new(),
            nodes: Vec::new(),
            columns: Vec::new(),
            field_count: 1,
            instance_count: 1,
            expected_terrain_digest: None,
            return_old_values: false,
            package_targets: Vec::new(),
            other_ids: false,
        };
        let row = |names: [&str; 3], ordinals: [usize; 3], anchor_only| EditorInstanceDescriptor {
            path_segments: names.map(String::from).into(),
            path_ordinals: ordinals.into(),
            anchor_only,
            ..Default::default()
        };
        let changes = EditorChangeSet {
            bulk_property_patches: vec![patch("Lighting"), patch("ServerStorage")],
            instance_changes: vec![EditorInstanceChange {
                mode: "upsertInstances".into(),
                service: "Workspace".into(),
                allow_deletes: false,
                instances: vec![
                    row(["Workspace", "Rail", "New"], [1, 2, 1], false),
                    row(["Workspace", "Rail", "Newer"], [1, 2, 1], false),
                    row(["Workspace", "Beside", "Old"], [1, 1, 1], true),
                ],
                preserve_instances: Vec::new(),
            }],
            source_changes: vec![EditorSourceChange {
                service: "ServerStorage".into(),
                settings_id: None,
                path_segments: vec!["ServerStorage".into(), "Honk".into()],
                path_ordinals: Vec::new(),
                class_name: "Script".into(),
                source: Some(String::new()),
                deleted: false,
            }],
            ..Default::default()
        };
        let began = || {
            let answer = json!({"ok": true, "result": {"ok": true, "began": true}});
            vec![("beginEditorTransaction", answer)]
        };
        for many_at_once in [false, true] {
            let (bridge, peer) = scripted_plugin(many_at_once, began());
            crate::editor::native_roots::RECORDED_WRITES.set(Some(Vec::new()));
            let transaction = EditorTransaction::begin(&bridge, &changes, None, None, None);
            let mut transaction = transaction.unwrap().unwrap();
            transaction.start((&changes, None), &[]).unwrap();
            crate::editor::native_roots::RECORDED_WRITES.set(None);
            std::mem::forget(transaction);
            let asked = peer.join().unwrap().remove(0);
            let copied = json!([
                { "service": "Lighting", "names": [], "ordinals": [] },
                { "service": "ServerStorage", "names": ["Honk"], "ordinals": [1] },
                { "service": "Workspace", "names": ["Rail"], "ordinals": [2] },
            ]);
            let copied = if many_at_once { Value::Null } else { copied };
            assert_eq!(asked["mutationRoots"], copied);
            assert_eq!(asked["hasInstanceChanges"], true);
        }
    }

    #[test]
    fn the_plugin_of_an_older_renium_makes_what_studio_never_had() {
        use crate::tests::support::{settings_document, settings_instance};
        let held = vec![
            settings_instance("Workspace", "Workspace", "Workspace", None),
            settings_instance("0", "Same", "Folder", Some(0)),
        ];
        let held = settings_document(held);
        let held = crate::settings::bytecode::encode_settings_bytecode(&held).unwrap();
        for (count, made) in [(5000, 0), (5002, 5000)] {
            let row = |at: usize| EditorInstanceDescriptor {
                settings_id: at.to_string(),
                anchor_only: at == 1,
                ..Default::default()
            };
            let mut changes = EditorChangeSet {
                instance_changes: vec![EditorInstanceChange {
                    mode: "upsertInstances".into(),
                    service: "Workspace".into(),
                    allow_deletes: false,
                    instances: (0..count).map(row).collect(),
                    preserve_instances: Vec::new(),
                }],
                ..Default::default()
            };
            make_new_instances(&mut changes, |_| Some(held.clone())).unwrap();
            let rows = &changes.instance_changes[0].instances;
            assert!(!rows[0].recreate && !rows[1].recreate);
            assert_eq!(rows.iter().filter(|row| row.recreate).count(), made);
        }
    }

    #[test]
    fn the_plugin_of_an_older_renium_finds_edited_instances_itself() {
        let refusal = json!({"ok": false, "error": "enough"});
        let generations = json!({"ok": true, "result": {
            "generations": {"Workspace": 7},
            "hasPackageLinks": {"Workspace": false},
            "absentRoots": {"Workspace": []},
        }});
        let (bridge, peer) = scripted_plugin(
            false,
            vec![
                ("getEditorServiceChangeGenerations", generations),
                ("getEditorMutationPackages", refusal),
            ],
        );
        let (root, args) = edited_crate();
        let error = push_editor_changes_with_warm_bridge(args, &bridge).unwrap_err();
        assert!(format!("{error:#}").contains("enough"), "{error:#}");
        let asked = peer.join().unwrap();
        assert_eq!(asked[0]["rootNames"], json!({"Workspace": ["Crate"]}));
        assert_eq!(
            asked[0]["rootIds"],
            json!({"Workspace": {"Crate": ["Crate"]}})
        );
        let targets = asked[1]["targets"].as_array().unwrap();
        assert!(!targets.is_empty() && targets.iter().all(|target| target["lookUp"].is_null()));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_edited_instance_that_studio_lacks_goes_with_what_it_holds() {
        let (alone, below) = (r#"["Workspace","Crate"]"#, r#"["Workspace","Crate","Lid"]"#);
        // Studio takes a new instance natively: the push then looks for its
        // window, which this one lacks, and asks no more.
        for (absent, sent) in [(vec![], Some(vec![alone, below])), (vec!["Crate"], None)] {
            let native = sent.is_none();
            let mut answers = vec![
                (
                    "getEditorMutationPackages",
                    json!({"ok": true, "result": {"packages": [], "missing": [1]}}),
                ),
                (
                    "getEditorServiceChangeGenerations",
                    json!({"ok": true, "result": {
                        "generations": {"Workspace": 7},
                        "hasPackageLinks": {"Workspace": false},
                        "absentRoots": [absent],
                    }}),
                ),
            ];
            let mut wanted = vec![vec![alone], vec![]];
            if let Some(sent) = sent {
                let refusal = json!({"ok": false, "error": "enough"});
                answers.push(("getEditorMutationPackages", refusal));
                wanted.push(sent);
            }
            let (bridge, peer) = scripted_bridge(answers);
            let (root, args) = edited_crate();
            let error = push_editor_changes_with_warm_bridge(args, &bridge).unwrap_err();
            assert!(
                native || format!("{error:#}").contains("enough"),
                "{error:#}"
            );
            let asked = peer.join().unwrap();
            let paths = asked.iter().map(|asked| {
                let targets = asked["targets"].as_array().into_iter().flatten();
                targets
                    .map(|target| target["pathSegments"].to_string())
                    .collect()
            });
            assert_eq!(
                paths.collect::<Vec<BTreeSet<_>>>(),
                (wanted.into_iter())
                    .map(|paths| paths.into_iter().map(String::from).collect())
                    .collect::<Vec<_>>()
            );
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn a_new_script_does_not_go_to_the_instance_of_one_that_moved_from_its_file() {
        let (root, mut args) = edited_crate();
        let file = PathBuf::from("src/Workspace/Honk.luau");
        fs::create_dir_all(root.join("src/Workspace")).unwrap();
        fs::write(root.join(&file), "return 1\n").unwrap();
        args.edited_values.clear();
        args.target_settings_ids.clear();
        args.changed_paths = vec![root.join(&file)];
        args.told = Some(std::sync::mpsc::channel().0);
        args.last_sync = Some(Arc::new([(file, String::new())].into()));
        let (bridge, peer) = scripted_bridge(Vec::new());
        let error = push_editor_changes_with_warm_bridge(args, &bridge).unwrap_err();
        assert!(error.is::<ScriptLeft>(), "{error:#}");
        peer.join().unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    /// No store tells of the scripts of a project that was never pulled.
    #[test]
    fn a_new_script_goes_below_the_script_that_holds_it() {
        let root = crate::tests::support::temp_dir("below-a-script");
        let source = root.join("src/ReplicatedStorage");
        let new = source.join("Kit/Deep/Plain.luau");
        fs::create_dir_all(new.parent().unwrap()).unwrap();
        fs::write(&new, "return 1\n").unwrap();
        fs::write(root.join("renium.project.jsonc"), r#"{"schemaVersion":1}"#).unwrap();
        for (file, class) in [
            ("Kit/init.luau", "ModuleScript"),
            ("Kit.luau", "ModuleScript"),
            ("Kit/init.server.luau", "Script"),
        ] {
            let kit = source.join(file);
            let relative = kit.strip_prefix(&root).unwrap().to_path_buf();
            fs::write(&kit, "return 2\n").unwrap();
            let args = |paths: &[&PathBuf]| {
                let project = crate::cli::ProjectSourceArgs {
                    project_root: root.clone(),
                    src_root: "src".into(),
                };
                let mut args = PushEditorChangesArgs::new(
                    project,
                    crate::cli::BridgeConnectionArgs::local(0.1),
                );
                args.changed_paths = paths.iter().copied().cloned().collect();
                args
            };
            for both in [false, true] {
                let args = args(&[&new, &relative][..1 + usize::from(both)]);
                let (changes, _) = collect_project_editor_changes(&args).unwrap();
                let rows = (changes.instance_changes.iter())
                    .inspect(|change| assert_eq!(change.mode, "upsertInstances"))
                    .flat_map(|change| &change.instances)
                    .filter(|row| row.path_segments.len() < 4)
                    .map(|row| {
                        (
                            row.path_segments.last().unwrap().as_str(),
                            &*row.class_name,
                            row.anchor_only,
                        )
                    })
                    .collect::<BTreeSet<_>>();
                assert!(
                    rows.contains(&("Kit", class, !both)),
                    "{file}, {both}: {rows:?}"
                );
                assert!(
                    rows.iter().all(|row| row.1 == class || row.0 == "Deep"),
                    "{rows:?}"
                );
            }
            let generations = json!({"ok": true, "result": {
                "generations": {"ReplicatedStorage": 7},
                "hasPackageLinks": {"ReplicatedStorage": false},
                "absentRoots": [[]],
                "next": {"packages": []},
            }});
            let lacking = json!({"ok": true, "result": {"packages": [], "missing": [1, 2, 3, 4]}});
            for synced in [false, true] {
                let mut answers = vec![
                    (
                        "getLiveSourceBatch",
                        json!({"ok": true, "result": {"rows": []}}),
                    ),
                    ("getEditorServiceChangeGenerations", generations.clone()),
                    ("getEditorMutationPackages", lacking.clone()),
                ];
                if synced {
                    let refusal = json!({"ok": false, "error": "enough"});
                    answers.push(("requestEditorPushReview", refusal));
                }
                let (bridge, peer) = scripted_bridge(answers);
                let mut args = args(&[&new]);
                args.last_sync =
                    synced.then(|| Arc::new([(relative.clone(), String::new())].into()));
                args.told = Some(std::sync::mpsc::channel().0);
                let error = push_editor_changes_with_warm_bridge(args, &bridge).unwrap_err();
                let lacks = error.downcast_ref::<StudioLacks>();
                let lacks = lacks.map(|lacks| (lacks.files.first(), lacks.ids.len()));
                assert_eq!(lacks, (!synced).then_some((Some(&kit), 0)), "{error:#}");
                peer.join().unwrap();
            }
            fs::remove_file(kit).unwrap();
        }
    }

    /// A script whose file makes it another kind than it was is replaced in
    /// Studio, and in the store. One that is not sent stays there as it was.
    #[test]
    fn a_script_of_another_file_is_replaced_by_one_of_its_kind() {
        use crate::cli::{BridgeConnectionArgs, ProjectSourceArgs};
        use crate::tests::support::{settings_document, settings_instance};
        let inits = ["T/init.luau", "T/init.server.luau"];
        for (files, gone, was, is) in [
            (&inits[1..], Some(inits[0]), "ModuleScript", "Script"),
            (&inits[..], None, "Script", "ModuleScript"),
            (
                &["T.client.luau"],
                Some("T.luau"),
                "ModuleScript",
                "LocalScript",
            ),
        ] {
            let root = crate::tests::support::temp_dir("script-of-another-file");
            let shared = root.join("src/shared");
            fs::create_dir_all(&shared).unwrap();
            fs::write(
                root.join("default.project.json"),
                r#"{"name": "x", "tree": {"$className": "DataModel", "ReplicatedStorage": {"Shared": {"$path": "src/shared"}}}}"#,
            )
            .unwrap();
            for file in files.iter().chain(&["Left.server.luau"]) {
                let file = shared.join(file);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, "return 1").unwrap();
            }
            settings_document(vec![
                settings_instance("root", "Shared", "Folder", None),
                settings_instance("t", "T", was, Some(0)),
                settings_instance("left", "Left", "ModuleScript", Some(0)),
            ])
            .write_file(&root.join("instances/ReplicatedStorage/Shared.renium"))
            .unwrap();
            let mut args = PushEditorChangesArgs::new(
                ProjectSourceArgs {
                    project_root: root.clone(),
                    src_root: "src".into(),
                },
                BridgeConnectionArgs::local(0.1),
            );
            let paths = gone.iter().chain(files).map(|file| shared.join(file));
            args.changed_paths = paths.collect();
            let (mut changes, stage) = collect_project_editor_changes(&args).unwrap();
            let replaced = (changes.instance_changes.iter())
                .filter(|change| change.mode == "replaceInstances")
                .flat_map(|change| &change.instances)
                .map(|row| {
                    (
                        &*row.settings_id,
                        &*row.class_name,
                        row.previous_class_name.as_deref(),
                    )
                })
                .collect::<Vec<_>>();
            assert_eq!(replaced, [("t", is, Some(was))], "{files:?}");
            write_pushed_services(&mut changes, stage.as_ref(), &[]).unwrap();
            let kinds = (changes.settings_writes.iter())
                .flat_map(|write| &write.document.instances[1..])
                .map(|row| (&*row.settings_id, &*row.class_name))
                .collect::<Vec<_>>();
            assert_eq!(kinds, [("left", "ModuleScript"), ("t", is)], "{files:?}");
        }
    }

    #[test]
    fn a_window_sent_alone_is_told_from_one_sent_with_all_below_it() {
        use crate::cli::{BridgeConnectionArgs, ProjectSourceArgs};
        use crate::tests::support::{settings_document, settings_instance};
        let root = crate::tests::support::temp_dir("sent-in-part");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("renium.project.jsonc"), r#"{"schemaVersion":1}"#).unwrap();
        let store = root.join("instances/StarterGui.renium");
        settings_document(vec![
            settings_instance("root", "StarterGui", "StarterGui", None),
            settings_instance("shop", "Shop", "ScreenGui", Some(0)),
            settings_instance("frame", "Frame", "Frame", Some(1)),
            settings_instance("other", "Other", "ScreenGui", Some(0)),
        ])
        .write_file(&store)
        .unwrap();
        for (ids, in_part) in [
            (&["shop"][..], true),
            (&["shop", "frame"], false),
            (&["frame"], false),
        ] {
            let mut args = PushEditorChangesArgs::new(
                ProjectSourceArgs {
                    project_root: root.clone(),
                    src_root: root.join("src"),
                },
                BridgeConnectionArgs::local(0.1),
            );
            args.changed_paths = vec![store.clone()];
            args.target_settings_ids = ids.iter().map(ToString::to_string).collect();
            args.exact_target_ids = true;
            args.told = Some(std::sync::mpsc::channel().0);
            let (changes, _) = collect_project_editor_changes(&args).unwrap();
            assert_eq!(!changes.partly_sent.is_empty(), in_part, "{ids:?}");
        }
    }

    #[test]
    fn a_script_sent_by_its_id_brings_everything_below_it() {
        use crate::cli::{BridgeConnectionArgs, ProjectSourceArgs};
        use crate::tests::support::{settings_document, settings_instance};

        let root = crate::tests::support::temp_dir("script-with-folder");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("renium.project.jsonc"), r#"{"schemaVersion":1}"#).unwrap();
        let store = root.join("instances/ServerScriptService.renium");
        settings_document(vec![
            settings_instance("root", "ServerScriptService", "ServerScriptService", None),
            settings_instance("runner", "Runner", "Script", Some(0)),
            settings_instance("child", "Child", "Folder", Some(1)),
            settings_instance("deep", "Deep", "StringValue", Some(2)),
            settings_instance("other", "Other", "Folder", Some(0)),
        ])
        .write_file(&store)
        .unwrap();
        let mut args = PushEditorChangesArgs::new(
            ProjectSourceArgs {
                project_root: root.clone(),
                src_root: root.join("src"),
            },
            BridgeConnectionArgs::local(0.1),
        );
        args.changed_paths = vec![store];
        args.target_settings_ids = vec!["runner".to_string()];
        let (changes, _) = collect_project_editor_changes(&args).unwrap();
        let sent = (changes.instance_changes.iter())
            .flat_map(|change| &change.instances)
            .filter_map(|instance| instance.path_segments.last().map(String::as_str))
            .collect::<HashSet<_>>();
        assert!(
            sent.is_superset(&["Runner", "Child", "Deep"].into()),
            "{sent:?}"
        );
        assert!(!sent.contains("Other"), "{sent:?}");
    }

    #[test]
    fn a_reviewed_push_asks_for_nothing_in_a_root_that_studio_lacks() {
        let generations = json!({"ok": true, "result": {
            "generations": {"Workspace": 7},
            "hasPackageLinks": {"Workspace": false},
            "absentRoots": [["Crate"]],
        }});
        let refusal = json!({"ok": false, "error": "enough"});
        let (bridge, peer) = scripted_bridge(vec![
            ("getEditorServiceChangeGenerations", generations),
            ("requestEditorPushReview", refusal),
        ]);
        let (root, mut args) = edited_crate();
        args.edited_values.clear();
        args.exact_target_ids = false;
        args.yes = false;
        let error = push_editor_changes_with_warm_bridge(args, &bridge).unwrap_err();
        assert!(format!("{error:#}").contains("enough"), "{error:#}");
        assert_eq!(peer.join().unwrap()[1]["changeCount"], 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_new_instance_and_the_packages_around_it_are_one_question() {
        let answer = json!({"ok": true, "result": {
            "generations": {"Workspace": 7},
            "hasPackageLinks": {"Workspace": false},
            "absentRoots": [["Lid"]],
            "next": {"packages": []},
        }});
        let refusal = json!({"ok": false, "error": "enough"});
        let (bridge, peer) = scripted_bridge(vec![
            ("getEditorServiceChangeGenerations", answer),
            ("requestEditorPushReview", refusal),
        ]);
        let (root, mut args) = edited_crate();
        args.edited_values.clear();
        args.target_settings_ids = vec!["Lid".to_string()];
        args.exact_target_ids = false;
        args.yes = false;
        let error = push_editor_changes_with_warm_bridge(args, &bridge).unwrap_err();
        assert!(format!("{error:#}").contains("enough"), "{error:#}");
        let next = &peer.join().unwrap()[0]["next"];
        assert_eq!(next["method"], "getEditorMutationPackages");
        assert_eq!(
            next["params"]["targets"][0]["pathSegments"],
            json!(["Workspace", "Crate"])
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_edited_instance_of_unknown_identity_is_told_by_its_values_before_the_edit() {
        use crate::settings::bytecode::SettingsBytecodeInstance;

        let below = |name: &str| Some(vec![vec![name.to_string()]]);
        for (held, kept, reordered) in [
            (true, true, None),
            (true, false, below("Workspace")),
            (false, false, below("Other")),
        ] {
            let (bridge, peer) = scripted_bridge(vec![
                (
                    "getEditorMutationPackages",
                    json!({"ok": true, "result": {"packages": [], "unsure": [1, 2]}}),
                ),
                (
                    "getEditorMutationPackages",
                    json!({"ok": true, "result": {"packages": [], "unsure": [1]}}),
                ),
            ]);
            let root = crate::tests::support::temp_dir("edited-and-unknown");
            let store = root.join("instances/Workspace.renium");
            fs::create_dir_all(root.join("src")).unwrap();
            fs::write(root.join("renium.project.jsonc"), r#"{"schemaVersion":1}"#).unwrap();
            crate::project::config::load_project(None, Some(&root)).unwrap();
            let place = |x: f64| json!({"_type": "CFrame", "components": [x, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1]});
            let document = |xs: [f64; 2]| {
                let service = SettingsBytecodeInstance::new(
                    "Workspace".into(),
                    "Workspace".into(),
                    "Workspace".into(),
                    None,
                );
                let twins = (1..).zip(xs).map(|(number, x)| {
                    let mut twin = SettingsBytecodeInstance::new(
                        format!("twin{number}"),
                        "Twin".into(),
                        "Part".into(),
                        Some(0),
                    );
                    twin.properties.insert("CFrame".into(), place(x));
                    twin
                });
                SettingsBytecode {
                    version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
                    instances: std::iter::once(service).chain(twins).collect(),
                }
            };
            document([1.0, 2.0]).write_file(&store).unwrap();
            let before = fs::read(&store).unwrap();
            let after = crate::settings::bytecode::encode_settings_bytecode(&document([9.0, 2.0]));
            let after = after.unwrap();
            let _command = crate::app::context::run_as("bs");
            if held {
                let sides = [Some(before.as_slice()), Some(after.as_slice())];
                crate::automation::reconcile::history::keep_files([(store.as_path(), sides)])
                    .unwrap();
                fs::write(&store, &after).unwrap();
            }
            let edited = EditedValues {
                names: ["CFrame".to_string()].into(),
                ids: vec!["twin1".to_string()],
            };
            let mut args =
                crate::bytecode::edit::stored_instances_push(store, None, Vec::new(), vec![edited]);
            args.project.project_root = root.clone();
            let unplaced = (reordered != below("Other")).then_some(true);
            args.found = Some(found_reordered("Workspace", reordered));
            assert_eq!(args.sent_edit.is_some(), held);
            if held && !kept {
                let entries = fs::read_dir(root.join(".renium/editor-history/sync")).unwrap();
                for entry in entries {
                    fs::remove_file(entry.unwrap().path().join("pieces.bin")).unwrap();
                }
            }
            let error = push_editor_changes_with_warm_bridge(args, &bridge).unwrap_err();
            assert!(error.is::<NamesakesNotPlaced>(), "{error:#}");
            let asked = peer.join().unwrap();
            for target in asked[1]["targets"].as_array().unwrap() {
                assert_eq!(target["unplaced"].as_bool(), unplaced);
            }
            let told = asked.iter().map(|asked| {
                let targets = asked["targets"].as_array().unwrap().iter();
                targets
                    .map(|target| {
                        let place = &target["matchProperties"]["CFrame"]["components"][0];
                        (place.as_f64(), target["edited"].is_array())
                    })
                    .collect::<Vec<_>>()
            });
            let first = (kept || !held).then_some(1.0);
            assert_eq!(
                told.collect::<Vec<_>>(),
                [
                    vec![(None, false); 2],
                    vec![(first, true), (Some(2.0), false)]
                ]
            );
        }
    }

    /// What a push knows of Studio's order of same-named siblings.
    fn found_reordered(
        service: &str,
        parents: Option<Vec<Vec<String>>>,
    ) -> Arc<std::sync::Mutex<crate::editor::types::FoundValues>> {
        Arc::new(std::sync::Mutex::new(crate::editor::types::FoundValues {
            reordered: [(service.to_string(), parents)].into(),
            ..Default::default()
        }))
    }

    #[test]
    fn a_script_below_a_reordered_namesake_is_not_sent_by_its_place() {
        use crate::tests::support::{settings_document, settings_instance};
        let root = crate::tests::support::temp_dir("below-a-namesake");
        let source = root.join("src/ReplicatedStorage");
        for twin in ["Twin", "Twin_2"] {
            fs::create_dir_all(source.join(twin)).unwrap();
            fs::write(source.join(twin).join("Main.luau"), "return 1\n").unwrap();
        }
        fs::write(root.join("renium.project.jsonc"), r#"{"schemaVersion":1}"#).unwrap();
        settings_document(vec![
            settings_instance("root", "ReplicatedStorage", "ReplicatedStorage", None),
            settings_instance("twin1", "Twin", "Folder", Some(0)),
            settings_instance("main1", "Main", "ModuleScript", Some(1)),
            settings_instance("twin2", "Twin", "Folder", Some(0)),
            settings_instance("main2", "Main", "ModuleScript", Some(3)),
        ])
        .write_file(&root.join("instances/ReplicatedStorage.renium"))
        .unwrap();
        let below = |name: &str| Some(vec![vec![name.to_string()]]);
        for reordered in [None, below("ReplicatedStorage"), below("Other")] {
            let looks_up = reordered != below("Other");
            let unsure = json!({"ok": true, "result": {"packages": [], "unsure": [1, 2, 3]}});
            let refusal = json!({"ok": false, "error": "enough"});
            let answers = match looks_up {
                true => vec![("getEditorMutationPackages", unsure); 2],
                false => vec![
                    (
                        "getLiveSourceBatch",
                        json!({"ok": true, "result": {"rows": []}}),
                    ),
                    ("getEditorMutationPackages", refusal),
                ],
            };
            let (bridge, peer) = scripted_bridge(answers);
            let project = crate::cli::ProjectSourceArgs {
                project_root: root.clone(),
                src_root: "src".into(),
            };
            let mut args =
                PushEditorChangesArgs::new(project, crate::cli::BridgeConnectionArgs::local(0.1));
            args.changed_paths = vec![source.join("Twin_2/Main.luau")];
            args.yes = true;
            args.found = Some(found_reordered("ReplicatedStorage", reordered));
            let error = push_editor_changes_with_warm_bridge(args, &bridge).unwrap_err();
            assert_eq!(error.is::<NamesakesNotPlaced>(), looks_up, "{error:#}");
            let asked = peer.join().unwrap();
            let targets = asked.iter().flat_map(|asked| asked["targets"].as_array());
            for target in targets.flatten() {
                assert_eq!(target["lookUp"].as_bool(), looks_up.then_some(true));
            }
        }
    }

    /// Each request takes a frame of Studio. A plugin that does not end a push
    /// itself is asked for each step.
    #[test]
    fn a_push_of_scripts_ends_with_the_request_that_sends_them() {
        use crate::tests::support::{settings_document, settings_instance};
        let root = crate::tests::support::temp_dir("ends-with-its-scripts");
        let script = root.join("src/ReplicatedStorage/Main.luau");
        fs::create_dir_all(script.parent().unwrap()).unwrap();
        fs::write(&script, "return 2\n").unwrap();
        fs::write(root.join("renium.project.jsonc"), r#"{"schemaVersion":1}"#).unwrap();
        settings_document(vec![
            settings_instance("root", "ReplicatedStorage", "ReplicatedStorage", None),
            settings_instance("main", "Main", "ModuleScript", Some(0)),
        ])
        .write_file(&root.join("instances/ReplicatedStorage.renium"))
        .unwrap();
        let answer = |result: Value| json!({"ok": true, "result": result});
        let holds = |source: &str| {
            answer(json!({"rows": [
                {"index": 0, "source": source, "className": "ModuleScript"}
            ]}))
        };
        let committed = json!({"ok": true, "state": "committed", "verifiedPushProof": 7});
        for (with_begin, ends) in [(true, true), (true, false), (false, true), (false, false)] {
            let mut applied = json!({"ok": true, "sourceUpdated": 1});
            if ends {
                applied["sourcesHeld"] = json!(1);
                applied["commitResult"] = committed.clone();
                applied["commitResult"]["releaseResult"] =
                    json!({"ok": true, "retainedPushProof": 7});
            }
            let mut began = state_response("open");
            if with_begin {
                began["result"]["first"] = json!({"answer": applied});
            }
            let mut answers = vec![
                ("getLiveSourceBatch", holds("return 1\n")),
                ("beginEditorTransaction", began),
            ];
            if !with_begin {
                answers.push(("applyEditorChanges", answer(applied)));
            }
            if !ends {
                answers.push(("getLiveSourceBatch", holds("return 2\n")));
                answers.push(("commitEditorTransaction", answer(committed.clone())));
            }
            let (bridge, peer) = scripted_bridge(answers);
            let project = crate::cli::ProjectSourceArgs {
                project_root: root.clone(),
                src_root: "src".into(),
            };
            let mut args =
                PushEditorChangesArgs::new(project, crate::cli::BridgeConnectionArgs::local(0.1));
            args.changed_paths = vec![script.clone()];
            args.yes = true;
            args.inline_release_tracking = Some(json!({"releaseTrackingGuardId": "push"}));
            crate::editor::native_roots::RECORDED_WRITES.set(Some(Vec::new()));
            let summary = push_editor_changes_with_warm_bridge(args, &bridge);
            crate::editor::native_roots::RECORDED_WRITES.set(None);
            let (summary, asked) = (summary.unwrap(), peer.join().unwrap());
            let first = &asked[1]["first"];
            assert_eq!(first["method"], "applyEditorChanges");
            let sent = if with_begin {
                &first["params"]
            } else {
                &asked[2]
            };
            assert_eq!(
                sent["commit"]["releaseTracking"]["releaseTrackingGuardId"],
                "push"
            );
            assert_eq!(summary["sourceVerified"], 1);
            assert_eq!(summary["verifiedPushProof"], 7);
            assert_eq!(summary.contains_key("_inlineReleaseResult"), ends);
        }
    }

    #[test]
    fn every_script_of_a_push_is_read_back_however_many_there_are() {
        use crate::tests::support::{settings_document, settings_instance};
        const SCRIPTS: usize = 40;
        let root = crate::tests::support::temp_dir("many-scripts-read-back");
        fs::create_dir_all(root.join("src/ReplicatedStorage")).unwrap();
        fs::write(root.join("renium.project.jsonc"), r#"{"schemaVersion":1}"#).unwrap();
        let service = "ReplicatedStorage";
        let mut instances = vec![settings_instance("root", service, service, None)];
        let mut scripts = Vec::new();
        for at in 0..SCRIPTS {
            let name = format!("Script{at}");
            let file = root.join(format!("src/ReplicatedStorage/{name}.luau"));
            fs::write(&file, "return 2\n").unwrap();
            instances.push(settings_instance(&name, &name, "ModuleScript", Some(0)));
            scripts.push(file);
        }
        settings_document(instances)
            .write_file(&root.join("instances/ReplicatedStorage.renium"))
            .unwrap();
        let answer = |result: Value| json!({"ok": true, "result": result});
        let holds = |source: &str| {
            let row = |at| json!({"index": at, "source": source, "className": "ModuleScript"});
            answer(json!({"rows": (0..SCRIPTS).map(row).collect::<Vec<_>>()}))
        };
        let mut began = state_response("open");
        began["result"]["first"] = json!({"answer": {"ok": true, "sourceUpdated": SCRIPTS}});
        let committed = json!({"ok": true, "state": "committed", "verifiedPushProof": 7});
        let (bridge, peer) = scripted_bridge(vec![
            ("getLiveSourceBatch", holds("return 1\n")),
            ("beginEditorTransaction", began),
            ("getLiveSourceBatch", holds("return 2\n")),
            ("commitEditorTransaction", answer(committed)),
        ]);
        let project = crate::cli::ProjectSourceArgs {
            project_root: root.clone(),
            src_root: "src".into(),
        };
        let mut args =
            PushEditorChangesArgs::new(project, crate::cli::BridgeConnectionArgs::local(0.1));
        args.changed_paths = scripts;
        args.yes = true;
        args.inline_release_tracking = Some(json!({"releaseTrackingGuardId": "push"}));
        crate::editor::native_roots::RECORDED_WRITES.set(Some(Vec::new()));
        let summary = push_editor_changes_with_warm_bridge(args, &bridge);
        crate::editor::native_roots::RECORDED_WRITES.set(None);
        let (summary, _) = (summary.unwrap(), peer.join().unwrap());
        assert_eq!(summary["sourceVerified"], json!(SCRIPTS));
    }

    #[test]
    fn what_a_new_model_holds_is_looked_up_only_where_studio_has_the_model() {
        use crate::tests::support::{settings_document, settings_instance};
        let root = crate::tests::support::temp_dir("new-model-looked-up");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("renium.project.jsonc"), r#"{"schemaVersion":1}"#).unwrap();
        let store = root.join("instances/Workspace.renium");
        settings_document(vec![
            settings_instance("root", "Workspace", "Workspace", None),
            settings_instance("lamp", "Lamp", "Model", Some(0)),
            settings_instance("left", "Bulb", "Folder", Some(1)),
            settings_instance("right", "Bulb", "Folder", Some(1)),
        ])
        .write_file(&store)
        .unwrap();
        let found = |missing: &[usize], unsure: &[usize]| {
            let found = json!({ "packages": [], "missing": missing, "unsure": unsure });
            json!({ "ok": true, "result": found })
        };
        let refusal = json!({"ok": false, "error": "enough"});
        for has_model in [false, true] {
            let look_up = "getEditorMutationPackages";
            let answers = match has_model {
                true => vec![
                    (look_up, found(&[], &[])),
                    (look_up, found(&[], &[1, 2, 3])),
                    (look_up, found(&[], &[1, 2, 3])),
                ],
                false => vec![
                    (look_up, found(&[1], &[])),
                    ("getEditorServiceChangeGenerations", refusal.clone()),
                ],
            };
            let (bridge, peer) = scripted_bridge(answers);
            let project = crate::cli::ProjectSourceArgs {
                project_root: root.clone(),
                src_root: "src".into(),
            };
            let mut args =
                PushEditorChangesArgs::new(project, crate::cli::BridgeConnectionArgs::local(0.1));
            args.changed_paths = vec![store.clone()];
            args.target_settings_ids = ["lamp", "left", "right"].map(String::from).to_vec();
            args.exact_target_ids = true;
            args.yes = true;
            args.found = Some(found_reordered("Workspace", None));
            let error = push_editor_changes_with_warm_bridge(args, &bridge).unwrap_err();
            assert_eq!(error.is::<NamesakesNotPlaced>(), has_model, "{error:#}");
            let asked = peer.join().unwrap();
            let bulbs = asked.iter().map(|asked| {
                let targets = asked["targets"].as_array().into_iter().flatten();
                let bulbs = targets.filter(|target| target["parentSettingsId"] == "lamp");
                bulbs.count()
            });
            let expected = if has_model { vec![0, 2, 2] } else { vec![0, 0] };
            assert_eq!(bulbs.collect::<Vec<_>>(), expected);
        }
    }

    #[test]
    fn unconfirmed_rollback_never_restores_package_state() {
        for state in [
            "notFound",
            "committed",
            "rollbackFailed",
            "open",
            "prepared",
            "invalid",
        ] {
            let bridge = fixture();
            let mut tx = transaction(&bridge);
            assert!(tx.rollback_response(json!({"state":state}), None).is_err());
            assert_eq!(tx.auto_desynced_package_targets.len(), 1);
            assert_eq!(tx.active, !matches!(state, "committed" | "notFound"));
            assert!(tx.active || tx.package_dialog.is_none());
            tx.active = false;
        }
        let bridge = fixture();
        let mut tx = transaction(&bridge);
        assert!(tx.rollback_response(json!({"ok":true}), None).is_err());
        assert!(!tx.active && tx.auto_desynced_package_targets.len() == 1);
    }

    #[test]
    fn a_push_says_what_studio_did_not_take_back() {
        let recovery = json!({
            "unreplayedEdits": 2, "unresolvedNativeRoots": 1, "detachedRoots": 3,
            "pendingCleanup": 0, "state": "waiting", "retirementReason": "the plugin reloads",
        });
        for (state, said) in [
            (
                json!({ "state": "abandoned", "recovery": recovery }),
                "unresolved edits: 2, native roots: 1, detached roots: 3, pending cleanup: 0; recovery: \"waiting\"; the plugin reloads",
            ),
            (
                json!({ "state": "abandoned" }),
                "unresolved counts unavailable",
            ),
            (
                json!({ "state": "nativeOutcomeUnknown", "nativeOperation": { "importId": "i7" } }),
                "Restart Studio to clear this operation",
            ),
        ] {
            type Ends = fn(&mut EditorTransaction<'_>, Value) -> Option<anyhow::Error>;
            let ends: [Ends; 2] = [
                |tx, state| tx.commit_response(state).err(),
                |tx, state| tx.rollback_response(state, None).err(),
            ];
            for ended in ends {
                let bridge = fixture();
                let mut tx = transaction(&bridge);
                let error = ended(&mut tx, state.clone()).unwrap();
                assert!(format!("{error:#}").contains(said), "{error:#}");
                assert!(!tx.active && tx.auto_desynced_package_targets.len() == 1);
            }
        }
    }
}

fn editor_mutation_package_targets(
    changes: &EditorChangeSet,
    binary_import: Option<&EditorBinaryImport>,
    is_new: impl Fn(&[String], &[usize]) -> bool,
) -> Vec<Value> {
    let mut keys = BTreeSet::new();
    let mut targets = Vec::new();
    // The import brings what is below its roots, and none is below a package.
    let is_imported = |service: &str, path: &[String], ordinals: &[usize]| {
        is_new(path, ordinals)
            || binary_import.is_some_and(|import| import.imports_path(service, path, ordinals))
    };
    let mut add = |(service, class, id): (&str, &str, Option<&str>),
                   path: &[String],
                   ordinals: &[usize],
                   include_self: bool,
                   kind: &str| {
        let service_prefixed = path.first().is_some_and(|segment| segment == service);
        let path = if service_prefixed {
            path.to_vec()
        } else {
            std::iter::once(service.to_string())
                .chain(path.iter().cloned())
                .collect()
        };
        let ordinals = if ordinals.is_empty() || service_prefixed {
            ordinals.to_vec()
        } else {
            std::iter::once(1).chain(ordinals.iter().copied()).collect()
        };
        if path.len() < 2 {
            return;
        }
        let key = (
            service.to_string(),
            path.clone(),
            ordinals.clone(),
            include_self,
            kind.to_string(),
        );
        if keys.insert(key) {
            targets.push(json!({
                "service": service,
                "pathSegments": path,
                "pathOrdinals": ordinals,
                "className": (!class.is_empty()).then_some(class),
                "settingsId": id,
                "includeSelf": include_self,
                "kind": kind,
            }));
        }
    };
    for change in &changes.source_changes {
        if change.class_name != "PackageLink"
            && !is_imported(
                &change.service,
                &change.path_segments,
                &change.path_ordinals,
            )
        {
            add(
                (
                    &change.service,
                    &change.class_name,
                    change.settings_id.as_deref(),
                ),
                &change.path_segments,
                &change.path_ordinals,
                true,
                "source",
            );
        }
    }
    for change in &changes.property_changes {
        if change.class_name != "PackageLink"
            && !is_imported(
                &change.service,
                &change.path_segments,
                &change.path_ordinals,
            )
        {
            add(
                (
                    &change.service,
                    &change.class_name,
                    change.settings_id.as_deref(),
                ),
                &change.path_segments,
                &change.path_ordinals,
                property_change_can_modify_package_root(change),
                "property",
            );
        }
    }
    for change in &changes.instance_changes {
        for instance in &change.instances {
            if instance.anchor_only
                || instance.class_name == "PackageLink"
                || is_imported(
                    &change.service,
                    &instance.path_segments,
                    &instance.path_ordinals,
                )
            {
                continue;
            }
            add(
                (
                    &change.service,
                    &instance.class_name,
                    Some(&instance.settings_id),
                ),
                &instance.path_segments,
                &instance.path_ordinals,
                false,
                "instance",
            );
            if !instance.previous_path_segments.is_empty() {
                add(
                    (&change.service, "", None),
                    &instance.previous_path_segments,
                    &instance.previous_path_ordinals,
                    false,
                    "instance",
                );
            }
        }
    }
    if let Some(binary_import) = binary_import {
        // Native preflight already compares the imported contents and reports
        // the actual changed package roots. Rechecking every imported descendant
        // would duplicate that work (and inflate full-import metadata).
        for group in &binary_import.groups {
            for package_root in &group.mutation_package_roots {
                add(
                    (&group.service, "", None),
                    &package_root.path_segments,
                    &package_root.path_ordinals,
                    true,
                    "binary",
                );
            }
        }
    }
    for patch in &changes.bulk_property_patches {
        if binary_import.is_some_and(|import| import.imports_service(&patch.service)) {
            continue;
        }
        for package_root in &patch.package_targets {
            add(
                (&patch.service, "", None),
                &package_root.path_segments,
                &package_root.path_ordinals,
                true,
                "bulk",
            );
        }
    }
    targets
}

/// Whether a push of `args` gives instances that somebody chose all that the
/// files have of them, defaults too.
fn sends_whole_instances(args: &PushEditorChangesArgs, changes: &EditorChangeSet) -> bool {
    args.found.is_some()
        && args.chooses_by_id()
        && !args.exact_target_ids
        && args.edited_values.is_empty()
        && !changes.files_to_studio_filters_active
}

/// Has Studio tell with the `targets` what it holds where `changes` give values,
/// and what is no default where they are `whole`, at the `places` alone if there
/// are such.
fn ask_for_values(
    targets: &mut [Value],
    changes: &EditorChangeSet,
    places: Option<&HashSet<Vec<String>>>,
    whole: bool,
) {
    let is_asked = |target: &Value| {
        let path = Vec::deserialize(&target["pathSegments"]);
        places.is_none_or(|places| path.is_ok_and(|path| places.contains(&path)))
    };
    let rows = (changes.property_changes.iter())
        .filter_map(|change| Some((change.settings_id.as_deref()?, change)));
    let rows = rows.collect::<HashMap<_, _>>();
    for target in targets.iter_mut() {
        let row = target["settingsId"].as_str().and_then(|id| rows.get(id));
        let row = row.filter(|_| target["kind"] == "property" && is_asked(target));
        if let Some(row) = row {
            let attributes = row.attributes.keys().chain(&row.deleted_attributes);
            let all = (row.attributes_complete).then(|| ["@", "*"].map(str::to_string));
            let all = all.into_iter().flatten().take(1 + usize::from(whole));
            let names = (row.properties.keys().chain(&row.reset_properties).cloned())
                .chain(attributes.map(|name| format!("@{name}")))
                .chain(all);
            target["held"] = json!(names.collect::<Vec<_>>());
        }
    }
}

/// Whether the push names files whose instances, or what holds these, Studio
/// may lack.
fn names_files(args: &PushEditorChangesArgs) -> bool {
    !sends_an_edit(args)
        && args.told.is_some()
        && (args.target_settings_ids.is_empty() || args.targets_extend_paths)
}

/// Adds to the `targets` of the push `args` what it asks of them beside their
/// packages, and what has to hold them in Studio.
fn complete_targets(
    targets: &mut Vec<Value>,
    changes: &EditorChangeSet,
    args: &PushEditorChangesArgs,
) {
    if args.sent_edit.is_none()
        && args.sends_parts_of_stores()
        && let Some(found) = &args.found
    {
        ask_for_values(
            targets,
            changes,
            found.lock_recover().own_places.as_ref(),
            sends_whole_instances(args, changes),
        );
    }
    let tells = sends_an_edit(args) || names_files(args);
    for change in changes.instance_changes.iter().filter(|_| tells) {
        let above = change.instances.iter().filter(|row| row.anchor_only);
        targets.extend(above.map(|row| {
            json!({
                "service": change.service, "settingsId": row.settings_id,
                "pathSegments": row.path_segments, "pathOrdinals": row.path_ordinals,
                "className": row.class_name, "includeSelf": true,
            })
        }));
    }
}

/// The question for the packages of a push that `makes` new instances below
/// `holders`, to go beside the one for these instances.
pub(crate) fn asked_beside_roots(
    args: &PushEditorChangesArgs,
    changes: &EditorChangeSet,
    holders: Vec<Value>,
    makes: impl Fn(&[String], &[usize]) -> bool,
) -> Option<AskedBeside> {
    let mut targets = holders;
    targets.extend(editor_mutation_package_targets(changes, None, makes));
    complete_targets(&mut targets, changes, args);
    (1..=INSTANCE_BATCH_SIZE)
        .contains(&targets.len())
        .then_some(AskedBeside {
            targets,
            answer: Value::Null,
        })
}

/// The packages that the `targets` of the push `args` are in, which Studio
/// may have told `beside` another answer. The places that it lacks go to
/// `missing`; what holds what is sent has to be there.
fn owners_of_targets(
    mut targets: Vec<Value>,
    changes: &EditorChangeSet,
    args: &PushEditorChangesArgs,
    missing: &mut HashSet<(Vec<String>, Vec<usize>)>,
    (bridge, beside): (&BridgeServer, Option<AskedBeside>),
) -> Result<Vec<EditorPackageTarget>> {
    let own = targets.len();
    complete_targets(&mut targets, changes, args);
    let mut beside = beside.filter(|beside| !beside.answer.is_null() && beside.targets == targets);
    let found = mutation_packages(bridge, &targets, |params| match beside.take() {
        Some(beside) => Ok(beside.answer),
        None => {
            let timeout = Some(Duration::from_secs(20));
            let edit = BridgeTarget::Edit;
            bridge.call_for_selector_with_timeout(PACKAGES_QUESTION, params, edit, None, timeout)
        }
    })?;
    ensure_packages_owned(&found.packages)?;
    for held in found.held {
        if let Some(id) = targets[held.number - 1]["settingsId"].as_str() {
            held.tell(id, args);
        }
    }
    let mut lacking = Vec::new();
    let mut above = HashSet::new();
    for number in found.missing {
        let target = &targets[number - 1];
        let path = EditorInstancePath::deserialize(target)?;
        let place = (path.path_segments, path.path_ordinals);
        if number > own {
            lacking.extend(target["settingsId"].as_str().map(str::to_owned));
            above.insert(place);
        } else {
            missing.insert(place);
        }
    }
    if synced_before(args, &lacking)? {
        return Err(EditedAreMissing(lacking).into());
    }
    if names_files(args) {
        let lacks = |path: &[String], ordinals: &[usize]| {
            let place = (path.to_vec(), ordinals.to_vec());
            above.contains(&place) || missing.contains(&place)
        };
        if let Some(lacks) = StudioLacks::of(args, changes, lacks) {
            return Err(lacks.into());
        }
    }
    Ok(found.packages)
}

/// Has the plugin of an older Renium make the instances that Studio did not
/// have when it was last `synced`, where they need more than one request: it
/// takes them for the same-named ones it made in the request before.
fn make_new_instances(
    changes: &mut EditorChangeSet,
    synced: impl Fn(&str) -> Option<Vec<u8>>,
) -> Result<()> {
    for change in &mut changes.instance_changes {
        if change.mode != "upsertInstances" || change.instances.len() <= INSTANCE_BATCH_SIZE {
            continue;
        }
        let Some(store) = synced(&change.service) else {
            continue;
        };
        let held = SettingsBytecode::decode_structure(&store)?;
        let held = held.instances.iter().map(|row| row.settings_id.as_str());
        let held = held.collect::<HashSet<_>>();
        for row in &mut change.instances {
            row.recreate |= !row.anchor_only && !held.contains(row.settings_id.as_str());
        }
    }
    Ok(())
}

/// Lets Studio find the instances of a push of edits by their identities, and
/// those it does not know so by their values, since a sibling of the same name
/// can stand at another ordinal there. It knows them by their identities from
/// then on, so the push itself sends the values alone. Returns the paths of
/// new instances that Studio lacks.
fn look_up_edited_instances(
    changes: &mut EditorChangeSet,
    args: &PushEditorChangesArgs,
    bridge: &BridgeServer,
) -> Result<HashSet<(Vec<String>, Vec<usize>)>> {
    changes.look_up_edited(&args.edited_values);
    let edited = EditedValues::names_by_id(&args.edited_values);
    let database = rbx_reflection_database::get()?;
    let asked = |id: &str, class: &str| {
        let names = edited.get(id).filter(|_| args.found.is_some())?;
        let sent = |name| crate::rbx::encode::rbx_logical_property_name(database, class, name);
        let names = names.iter().map(|name| sent(name).unwrap_or(name));
        Some(json!(names.collect::<Vec<_>>()))
    };
    let placed = (changes.instance_changes.iter())
        .flat_map(|change| change.instances.iter().map(|row| row.settings_id.as_str()))
        .collect::<HashSet<_>>();
    let (alone, targets) = (changes.property_changes.iter())
        .filter_map(|change| {
            let id = (change.settings_id.as_deref()).filter(|id| !placed.contains(id))?;
            let target = json!({
                "service": change.service, "settingsId": id, "className": change.class_name,
                "pathSegments": change.path_segments, "pathOrdinals": change.path_ordinals,
                "includeSelf": true, "held": asked(id, &change.class_name)?,
            });
            Some((id, target))
        })
        .unzip::<_, _, Vec<_>, Vec<_>>();
    if !targets.is_empty() {
        let found = discover_editor_mutation_packages_with_timeout(bridge, &targets, None, None)?;
        for held in found.held {
            let id = alone[held.number - 1];
            held.tell(id, args);
        }
        let missing = found
            .missing
            .iter()
            .map(|number| alone[number - 1].to_owned());
        let missing = missing.collect::<Vec<_>>();
        if synced_before(args, &missing)? {
            return Err(EditedAreMissing(missing).into());
        }
    }
    let own_packages = (changes.property_changes.iter())
        .filter(|change| property_change_can_modify_package_root(change))
        .filter_map(|change| change.settings_id.as_deref())
        .collect::<HashSet<_>>();
    let mut lacking = Vec::new();
    let mut created = HashSet::new();
    let mut unplaced = None;
    for change in &mut changes.instance_changes {
        let rows = &mut change.instances;
        let targets = rows
            .iter()
            .map(|row| {
                let id = row.settings_id.as_str();
                let mut target = look_up_target(row, &change.service)?;
                if edited.contains_key(id) || !row.anchor_only {
                    target["includeSelf"] = json!(own_packages.contains(id));
                }
                if let Some(names) = asked(id, &row.class_name) {
                    target["held"] = names;
                }
                Ok(target)
            })
            .collect::<Result<Vec<_>>>()?;
        let (missing, unsure) = tell_apart(
            &rows.iter().collect::<Vec<_>>(),
            targets,
            &change.service,
            args,
            bridge,
        )?;
        let unsure_anchors = (unsure.iter())
            .map(|at| &rows[*at])
            .filter(|row| row.anchor_only)
            .map(|row| row.settings_id.clone())
            .collect::<HashSet<_>>();
        let holders = (rows.iter())
            .filter_map(|row| row.parent_settings_id.clone())
            .collect::<HashSet<_>>();
        for at in unsure {
            let row = &mut rows[at];
            let is_new = !row.anchor_only;
            let below_unsure =
                (row.parent_settings_id.as_ref()).is_some_and(|id| unsure_anchors.contains(id));
            if edited.contains_key(row.settings_id.as_str()) || is_new && below_unsure {
                return Err(NamesakesNotPlaced::default().into());
            }
            if is_new {
                row.recreate = true;
                created.insert((row.path_segments.clone(), row.path_ordinals.clone()));
            }
        }
        for row in missing.iter().map(|at| &rows[*at]) {
            if edited.contains_key(row.settings_id.as_str()) {
                lacking.push(row.settings_id.clone());
            } else if !row.anchor_only {
                created.insert((row.path_segments.clone(), row.path_ordinals.clone()));
            } else if holders.contains(&row.settings_id) {
                unplaced
                    .get_or_insert_with(|| (row.settings_id.clone(), row.path_segments.join(".")));
            }
        }
    }
    if !lacking.is_empty() {
        return Err(EditedAreMissing(lacking).into());
    }
    if let Some((id, path)) = unplaced {
        if synced_before(args, std::slice::from_ref(&id))? {
            return Err(EditedAreMissing(vec![id]).into());
        }
        bail!(
            "Studio does not have {path}, which holds what this push sends; \"rbx ps\" sends both"
        );
    }
    changes
        .instance_changes
        .retain(|change| change.instances.iter().any(|row| !row.anchor_only));
    Ok(created)
}

/// The Luau `read` for a Studio that knows by their ids the instances that got
/// the values of `changes`: the files may have them at other places.
fn read_by_ids(read: &str, changes: &[EditorPropertyChange]) -> String {
    use crate::bytecode::edit::{LUAU_AT, luau_target};
    let targets = (changes.iter())
        .filter(|row| row.settings_id.is_some() && row.path_segments.first() == Some(&row.service))
        .map(|row| {
            luau_target(&EditorInstancePath {
                path_segments: row.path_segments.clone(),
                path_ordinals: row.path_ordinals.clone(),
                settings_id: row.settings_id.clone(),
            })
        });
    let targets = targets.take(100).collect::<Vec<_>>().join(", ");
    if targets.is_empty() {
        return read.into();
    }
    format!(
        "if storedInstance then local placed {LUAU_AT}for _, target in {{{targets}}} do local service, id = target[1][1], target[3] local inst = not storedInstance(service, id) and at({{ target[1], target[2] }}) if inst then storedInstance(service, id, inst) end end end {read}"
    )
}

/// What has Studio look the instance of `row` up.
fn look_up_target(row: &EditorInstanceDescriptor, service: &str) -> Result<Value> {
    let mut target = serde_json::to_value(row)?;
    let fields = target.as_object_mut().expect("a row is an object");
    fields.retain(|name, _| !matches!(name.as_str(), "matchProperties" | "matchAttributes"));
    fields.insert("service".into(), json!(service));
    fields.insert("lookUp".into(), json!(true));
    Ok(target)
}

/// Whether Studio may have `row` at another place among its namesakes than the
/// files name, given what it `reordered`.
fn may_stand_elsewhere(
    row: &EditorInstanceDescriptor,
    reordered: Option<&Option<Vec<Vec<String>>>>,
) -> bool {
    let parent = row.path_segments.split_last().map(|(_, parent)| parent);
    reordered.is_some_and(|parents| {
        (parents.as_ref()).is_none_or(|parents| parents.iter().any(|at| parent == Some(at)))
    })
}

/// Lets Studio find what a push sends as files, or removes, among same-named
/// siblings that it may have in another order, as `look_up_edited_instances`
/// does for what an edit changes. An error where only their places tell them.
fn look_up_reordered(
    changes: &EditorChangeSet,
    args: &PushEditorChangesArgs,
    bridge: &BridgeServer,
) -> Result<()> {
    let Some(found) = &args.found else {
        return Ok(());
    };
    let reordered = found.lock_recover().reordered.clone();
    let (_, src_root) = editor_project_roots(args)?;
    for (service, parents) in &reordered {
        if parents.as_ref().is_some_and(Vec::is_empty) {
            continue;
        }
        let is_apart = |row: &EditorInstanceDescriptor| {
            row.ambiguous_siblings && may_stand_elsewhere(row, Some(parents))
        };
        // Whether Studio has one of `rows` that is no anchor.
        let find = |rows: &[&EditorInstanceDescriptor]| -> Result<bool> {
            let targets = rows.iter().map(|row| look_up_target(row, service));
            let targets = targets.collect::<Result<Vec<_>>>()?;
            let (missing, unsure) = tell_apart(rows, targets, service, args, bridge)?;
            anyhow::ensure!(
                unsure.iter().all(|at| rows[*at].anchor_only),
                NamesakesNotPlaced::default()
            );
            let mut rows = rows.iter().enumerate();
            Ok(rows.any(|(at, row)| !row.anchor_only && !missing.contains(&at)))
        };
        let (made, by_place) = (changes.instance_changes.iter())
            .filter(|change| change.service == *service)
            .partition::<Vec<_>, _>(|change| change.mode == "upsertInstances");
        let scripts = (changes.source_changes.iter())
            .filter(|change| change.service == *service)
            .filter_map(|change| change.settings_id.as_deref());
        let by_place = (by_place.iter().flat_map(|change| &change.instances))
            .map(|row| row.settings_id.as_str());
        let ids = scripts.chain(by_place).collect::<HashSet<_>>();
        let store = service_settings_path(&src_root.join(service));
        // A lost one has no row of a script in a mapped folder either.
        if !ids.is_empty() && store.is_file() {
            let store = store_with(&fs::read(store)?, &ids)?;
            let mut rows = crate::editor::diff::editor_rows_to_find(&store, service, &ids);
            for row in &mut rows {
                (changes.places).stand(&row.path_segments, &mut row.path_ordinals);
            }
            if rows.iter().any(is_apart) {
                find(&rows.iter().collect::<Vec<_>>())?;
            }
        }
        let made = made.iter().filter(|_| args.edited_values.is_empty());
        for change in made.filter(|change| change.instances.iter().any(is_apart)) {
            // Studio has nothing below a new instance that it lacks.
            let new = (change.instances.iter().filter(|row| !row.anchor_only))
                .map(|row| row.settings_id.as_str())
                .collect::<HashSet<_>>();
            let is_below = |row: &&EditorInstanceDescriptor| {
                (row.parent_settings_id.as_deref()).is_some_and(|parent| new.contains(parent))
            };
            let (below, top) = change.instances.iter().partition::<Vec<_>, _>(is_below);
            if find(&top)? && !below.is_empty() {
                find(&change.instances.iter().collect::<Vec<_>>())?;
            }
        }
    }
    Ok(())
}

/// A store with the values of the instances `ids` and of what tells them apart.
fn store_with(bytes: &[u8], ids: &HashSet<&str>) -> Result<SettingsBytecode> {
    let chosen = |row: &crate::settings::bytecode::SettingsBytecodeInstance| {
        ids.contains(row.settings_id.as_str())
    };
    match document_of_targets(bytes, chosen, true, || None)? {
        Some((document, _)) => Ok(document),
        None => crate::settings::bytecode::decode_settings_bytecode(bytes),
    }
}

/// Asks Studio for the instances of `rows` by their `targets`, then for those
/// whose identity it does not know once more, with all their namesakes and
/// what tells these apart: the values from before the edit, or else those the
/// edit did not change. The order tells those that are the same in these, where
/// Studio has not another. Returns the places of the rows that Studio lacks,
/// and of those that several instances could be or that are new.
fn tell_apart(
    rows: &[&EditorInstanceDescriptor],
    mut targets: Vec<Value>,
    service: &str,
    args: &PushEditorChangesArgs,
    bridge: &BridgeServer,
) -> Result<(BTreeSet<usize>, BTreeSet<usize>)> {
    let places = |numbers: Vec<usize>| numbers.into_iter().map(|number| number - 1);
    let timeout = Some(Duration::from_secs(20));
    let found = discover_editor_mutation_packages_with_timeout(bridge, &targets, None, timeout)?;
    for held in found.held {
        let row = &rows[held.number - 1];
        held.tell(&row.settings_id, args);
    }
    let mut missing = places(found.missing).collect::<BTreeSet<_>>();
    if found.unsure.is_empty() {
        return Ok((missing, BTreeSet::new()));
    }
    let namesakes = |at: usize| {
        let ordinals = &rows[at].path_ordinals;
        (
            &rows[at].path_segments,
            &ordinals[..ordinals.len().saturating_sub(1)],
        )
    };
    let unsure = places(found.unsure).map(namesakes).collect::<HashSet<_>>();
    let asked = (0..rows.len())
        .filter(|at| unsure.contains(&namesakes(*at)))
        .collect::<Vec<_>>();
    let ids = (asked.iter())
        .map(|at| rows[*at].settings_id.as_str())
        .collect::<HashSet<_>>();
    let (project_root, src_root) = editor_project_roots(args)?;
    let store = service_settings_path(&src_root.join(service));
    // A store that the command did not change holds the values from before it.
    let before = match &args.sent_edit {
        Some(edit) => edit.before(&project_root, &store).ok(),
        None => Some(None),
    };
    let is_before = before.is_some();
    let bytes = before.flatten().map_or_else(|| fs::read(&store), Ok)?;
    let document = store_with(&bytes, &ids)?;
    let mut values = editor_match_values(&document, &ids);
    let reordered = args.found.as_ref();
    let reordered =
        reordered.and_then(|found| found.lock_recover().reordered.get(service).cloned());
    let edited = EditedValues::names_by_id(&args.edited_values);
    let (asked, new) = (asked.into_iter()).partition::<Vec<_>, _>(|at| {
        rows[*at].anchor_only || values.contains_key(rows[*at].settings_id.as_str())
    });
    let targets = (asked.iter())
        .map(|at| {
            let id = rows[*at].settings_id.as_str();
            let (mut properties, mut attributes) = values.remove(id).unwrap_or_default();
            let mut target = targets[*at].take();
            if let Some(names) = edited.get(id) {
                target["edited"] = json!(names);
                for name in names.iter().filter(|_| !is_before) {
                    match name.strip_prefix('@') {
                        Some(name) => attributes.remove(name),
                        None => properties.remove(name),
                    };
                }
            }
            if may_stand_elsewhere(rows[*at], reordered.as_ref()) {
                target["unplaced"] = json!(true);
            }
            target["matchProperties"] = properties.into();
            target["matchAttributes"] = attributes.into();
            target
        })
        .collect::<Vec<_>>();
    let found = discover_editor_mutation_packages_with_timeout(bridge, &targets, None, timeout)?;
    for held in found.held {
        let row = &rows[asked[held.number - 1]];
        held.tell(&row.settings_id, args);
    }
    missing.extend(places(found.missing).map(|at| asked[at]));
    let unsure = places(found.unsure).map(|at| asked[at]).chain(new);
    Ok((missing, unsure.collect()))
}

pub(crate) fn discover_editor_mutation_packages_with_timeout(
    bridge: &BridgeServer,
    targets: &[Value],
    runtime_id: Option<&str>,
    timeout: Option<Duration>,
) -> Result<EditorMutationPackages> {
    let edit = BridgeTarget::Edit;
    let found = mutation_packages(bridge, targets, |params| match runtime_id {
        Some(id) => {
            bridge.call_for_runtime_with_timeout(PACKAGES_QUESTION, params, edit, id, timeout)
        }
        None => {
            bridge.call_for_selector_with_timeout(PACKAGES_QUESTION, params, edit, None, timeout)
        }
    })?;
    ensure_packages_owned(&found.packages)?;
    Ok(found)
}

pub(crate) const PACKAGES_QUESTION: &str = "getEditorMutationPackages";

fn mutation_packages(
    bridge: &BridgeServer,
    targets: &[Value],
    mut ask: impl FnMut(Value) -> Result<Value>,
) -> Result<EditorMutationPackages> {
    let mut packages = BTreeMap::new();
    let (mut missing, mut unsure, mut held) = (Vec::new(), Vec::new(), Vec::new());
    let mut before = 0;
    let most = match bridge.takes_many_at_once() {
        true => INSTANCE_BATCH_SIZE,
        false => 256,
    };
    while before < targets.len() {
        let chunk = batch_of_whole_groups(&targets[before..], most);
        let answer = ask(json!({ "targets": chunk }))?;
        let result: EditorMutationPackages = serde_json::from_value(answer)
            .context("Studio returned invalid mutation package targets")?;
        missing.extend(result.missing.iter().map(|number| before + number));
        unsure.extend(result.unsure.iter().map(|number| before + number));
        held.extend(result.held.into_iter().map(|held| HeldValues {
            number: before + held.number,
            ..held
        }));
        before += chunk.len();
        for package in result.packages {
            if package.expected_version <= 0 {
                bail!("Studio returned an invalid package version");
            }
            let key = (package.path_segments.clone(), package.path_ordinals.clone());
            if let Some(previous) = packages.insert(key, package.clone())
                && previous.expected_version != package.expected_version
            {
                bail!("Package changed while Renium was resolving the mutation; retry");
            }
        }
    }
    Ok(EditorMutationPackages {
        packages: packages.into_values().collect(),
        missing,
        unsure,
        held,
    })
}

/// The `most` of the `targets` that one request takes, without parting
/// namesakes that stand together, unless they fill a request by themselves.
fn batch_of_whole_groups(targets: &[Value], most: usize) -> &[Value] {
    let place = |at: usize| {
        let ordinals = targets[at]["pathOrdinals"].as_array();
        let parent = ordinals
            .and_then(|all| all.split_last())
            .map(|(_, parent)| parent);
        (&targets[at]["pathSegments"], parent)
    };
    let most = targets.len().min(most);
    let parts = |end: &usize| *end == targets.len() || place(end - 1) != place(*end);
    let end = (1..=most).rev().find(parts).unwrap_or(most);
    &targets[..end]
}

pub(crate) fn resolve_editor_package_target(
    bridge: &BridgeServer,
    path_segments: &[String],
    path_ordinals: &[usize],
    action: PackageAction,
    runtime_id: &str,
    timeout: Duration,
) -> Result<EditorPackageTarget> {
    let service = path_segments
        .first()
        .context("Package target must include a service")?;
    let targets = [json!({
        "service": service,
        "pathSegments": path_segments,
        "pathOrdinals": path_ordinals,
        "includeSelf": true,
    })];
    let found = mutation_packages(bridge, &targets, |params| {
        let (edit, timeout) = (BridgeTarget::Edit, Some(timeout));
        bridge.call_for_runtime_with_timeout(PACKAGES_QUESTION, params, edit, runtime_id, timeout)
    })?;
    package_target(found.packages, path_segments, path_ordinals, action)
}

/// The named one of the `packages` found at its path and above it.
fn package_target(
    packages: Vec<EditorPackageTarget>,
    path_segments: &[String],
    path_ordinals: &[usize],
    action: PackageAction,
) -> Result<EditorPackageTarget> {
    let (mut named, above) = (packages.into_iter()).partition::<Vec<_>, _>(|package| {
        package.path_segments == path_segments
            && (path_ordinals.is_empty() || package.path_ordinals == path_ordinals)
    });
    match named.len() {
        1 => {}
        0 => bail!("Target is not a Roblox package root"),
        count => bail!("Package target resolved to {count} roots; add --ords"),
    }
    // An update puts in what the owner of the package published.
    let updated = usize::from(action == PackageAction::Update);
    ensure_packages_owned(above.iter().chain(&named[updated..]))?;
    Ok(named.remove(0))
}

/// Whether the native helper keeps what Renium changes in the Edit window out
/// of Studio's undo history.
pub(crate) fn keeps_out_of_undo(bridge: &BridgeServer) -> bool {
    #[cfg(test)]
    if crate::editor::native_roots::RECORDED_WRITES.with_borrow(Option::is_some) {
        return false;
    }
    use crate::studio::native::serializer::{ensure_history_suppression, target_name};
    let Ok(info) = bridge.cached_bridge_info_for_target(BridgeTarget::Edit) else {
        return false;
    };
    let pid = bridge.studio_pid_for_runtime(BridgeTarget::Edit, &info.runtime_id);
    pid.is_ok_and(|pid| ensure_history_suppression(pid, || target_name(pid, &info.place_name)))
}

/// The instances right below each service that a push changes something in, for
/// the plugin of an older Renium: it copies those before the push, and all of a
/// service that has no row here.
fn mutation_roots(changes: &EditorChangeSet, import: Option<&EditorBinaryImport>) -> Vec<Value> {
    let mut roots = BTreeMap::<&str, BTreeSet<(&str, usize)>>::new();
    fn add<'c>(
        roots: &mut BTreeMap<&'c str, BTreeSet<(&'c str, usize)>>,
        service: &'c str,
        (path, ordinals): (&'c [String], &[usize]),
    ) {
        if let Some(name) = path.get(1) {
            let root = (name.as_str(), ordinals.get(1).copied().unwrap_or(1));
            roots.entry(service).or_default().insert(root);
        }
    }
    for change in &changes.source_changes {
        let at = (&change.path_segments[..], &change.path_ordinals[..]);
        add(&mut roots, &change.service, at);
    }
    for change in &changes.property_changes {
        let at = (&change.path_segments[..], &change.path_ordinals[..]);
        add(&mut roots, &change.service, at);
    }
    for change in &changes.instance_changes {
        for row in change.instances.iter().filter(|row| !row.anchor_only) {
            let at = (&row.path_segments[..], &row.path_ordinals[..]);
            add(&mut roots, &change.service, at);
        }
    }
    let groups = import.map_or(&[][..], |import| &import.groups);
    for group in groups {
        for root in &group.root_paths {
            let at = (&root.path_segments[..], &root.path_ordinals[..]);
            add(&mut roots, &group.service, at);
        }
        for root in &group.package_roots {
            let at = (&root.path_segments[..], &root.path_ordinals[..]);
            add(&mut roots, &group.service, at);
        }
    }
    let changed = (changes
        .instance_changes
        .iter()
        .map(|change| &change.service))
    .chain(
        changes
            .property_changes
            .iter()
            .map(|change| &change.service),
    )
    .chain(changes.deferred_native_rows.iter().map(|row| &row.service))
    .chain(groups.iter().map(|group| &group.service))
    .collect::<HashSet<_>>();
    // A bulk patch keeps the values it replaces itself.
    for patch in &changes.bulk_property_patches {
        if !changed.contains(&patch.service) {
            roots.entry(&patch.service).or_default();
        }
    }
    let rows = roots.into_iter().flat_map(|(service, roots)| {
        let roots = roots.into_iter().collect::<Vec<_>>();
        // An upload takes them in rows.
        let parts = roots.len().div_ceil(1024).max(1);
        let rows = (0..parts).map(|part| {
            let roots = roots.iter().skip(part * 1024).take(1024);
            let (names, ordinals): (Vec<_>, Vec<_>) = roots.copied().unzip();
            json!({ "service": service, "names": names, "ordinals": ordinals })
        });
        rows.collect::<Vec<_>>()
    });
    rows.collect()
}

impl<'a> EditorTransaction<'a> {
    fn parameters<'c>(
        changes: &'c EditorChangeSet,
        binary_import: Option<&'c EditorBinaryImport>,
        id: &str,
        services: Vec<String>,
        guard: Option<&StudioChangeGuard>,
    ) -> Value {
        let _profile = crate::app::profile::span("native transaction parameters");
        let native_import = binary_import.is_some();
        let native_import_services = binary_import
            .into_iter()
            .flat_map(|import| {
                import
                    .groups
                    .iter()
                    .filter(|group| !group.additive)
                    .map(|group| &group.service)
            })
            .collect::<BTreeSet<_>>();
        // The binary creates what these name, with its text.
        let added = |service: &str, path: &[String], ordinals: &[usize]| {
            binary_import.is_some_and(|import| {
                !import.imports_service(service) && import.imports_path(service, path, ordinals)
            })
        };
        let source_changes = changes
            .source_changes
            .iter()
            .filter(|change| {
                !added(
                    &change.service,
                    &change.path_segments,
                    &change.path_ordinals,
                )
            })
            .map(|change| {
                json!({
                    "service": &change.service,
                    "settingsId": &change.settings_id,
                    "pathSegments": &change.path_segments,
                    "pathOrdinals": &change.path_ordinals,
                    "className": &change.class_name,
                    "deleted": change.deleted,
                })
            })
            .collect::<Vec<_>>();
        let has_instance_changes = changes_instances(&changes.instance_changes, binary_import);
        let destructive_services = changes
            .instance_changes
            .iter()
            .filter(|change| change.mode == "reconcileService" && change.allow_deletes)
            .map(|change| &change.service)
            .collect::<BTreeSet<_>>();
        let mut post_commit_property_changes = changes
            .property_changes
            .iter()
            .filter_map(|change| {
                (binary_import.is_some_and(|import| {
                    import.imports_path(
                        &change.service,
                        &change.path_segments,
                        &change.path_ordinals,
                    )
                }) && change.class_name == "Model")
                    .then(|| change.properties.get("WorldPivot"))
                    .flatten()
                    .map(|pivot| {
                        change.only(Map::from_iter([("WorldPivot".into(), pivot.clone())]))
                    })
            })
            .collect::<Vec<_>>();
        sort_post_commit_model_pivots(&mut post_commit_property_changes);
        let mut property_changes = changes
            .property_changes
            .iter()
            .filter(|change| {
                !binary_import.is_some_and(|import| {
                    import.imports_path(
                        &change.service,
                        &change.path_segments,
                        &change.path_ordinals,
                    )
                }) || property_change_needs_post_native_apply(change)
            })
            .chain(changes.removed_joints.iter().filter(|joint| {
                let mut patches = changes.bulk_property_patches.iter();
                patches.any(|patch| patch.service == joint.service && patch.places_instances())
            }))
            .collect::<Vec<_>>();
        // Studio unfastens the joints a patch writes to before one of its
        // requests places parts. Rows and earlier requests do so before that.
        let are_placed_before = |patch: &&EditorBulkPropertyPatch| {
            let mut rows = property_changes.iter();
            rows.any(|row| row.service == patch.service && row.places_part())
                || patch.may_split() && patch.places_instances()
        };
        let joints = (changes
            .bulk_property_patches
            .iter()
            .filter(are_placed_before))
        .flat_map(EditorBulkPropertyPatch::joints)
        .collect::<Vec<_>>();
        property_changes.extend(&joints);
        json!({
            "transactionId": id,
            "services": services,
            "hasInstanceChanges": has_instance_changes,
            "destructiveServices": destructive_services,
            "sourceChanges": source_changes,
            "propertyChanges": property_changes,
            "mutationPackageTargets": editor_mutation_package_targets(changes, binary_import, |_, _| false),
            "postCommitPropertyChanges": post_commit_property_changes,
            "hasBulkPropertyPatches": !changes.bulk_property_patches.is_empty(),
            "nativeImport": native_import,
            "nativeImportServices": native_import_services,
            "expectedRuntimeId": guard.map(|guard| &guard.runtime_id),
            "expectedStudioGenerations": guard.map(|guard| &guard.service_generations),
        })
    }

    fn chunk_parameters(mut parameters: Value) -> Result<(Value, Vec<Vec<Value>>)> {
        let object = parameters
            .as_object_mut()
            .context("Editor transaction parameters must be an object")?;
        let mut rows = Vec::new();
        for (field, kind) in [
            ("sourceChanges", "source"),
            ("propertyChanges", "property"),
            ("postCommitPropertyChanges", "postCommitProperty"),
            ("mutationRoots", "mutationRoot"),
            ("mutationPackageTargets", "mutationPackageTarget"),
        ] {
            let Some(Value::Array(values)) = object.remove(field) else {
                continue;
            };
            rows.extend(
                values
                    .into_iter()
                    .map(|change| json!({ "kind": kind, "change": change })),
            );
        }
        let mut chunks = Vec::<Vec<Value>>::new();
        let mut chunk = Vec::new();
        let mut chunk_bytes = 2usize;
        for row in rows {
            let row_bytes =
                crate::settings::held::payload_len(&row)? + usize::from(!chunk.is_empty());
            if !chunk.is_empty() && chunk_bytes.saturating_add(row_bytes) > MAX_BRIDGE_CHUNK_BYTES {
                chunks.push(std::mem::take(&mut chunk));
                chunk_bytes = 2;
            }
            chunk_bytes = chunk_bytes.saturating_add(row_bytes);
            chunk.push(row);
        }
        if !chunk.is_empty() {
            chunks.push(chunk);
        }
        object.insert("totalChunks".to_string(), json!(chunks.len()));
        object.insert(
            "rowCount".to_string(),
            json!(chunks.iter().map(Vec::len).sum::<usize>()),
        );
        Ok((parameters, chunks))
    }

    fn upload(bridge: &BridgeServer, id: &str, parameters: Value) -> Result<Value> {
        let (header, chunks) = Self::chunk_parameters(parameters)?;
        bridge.call("beginEditorTransactionUpload", header)?;
        let result = (|| -> Result<Value> {
            for (index, rows) in chunks.iter().enumerate() {
                bridge.call(
                    "appendEditorTransactionUpload",
                    json!({
                        "transactionId": id,
                        "index": index + 1,
                        "rows": rows,
                    }),
                )?;
            }
            bridge.call(
                "finishEditorTransactionUpload",
                json!({ "transactionId": id }),
            )
        })();
        if result.is_err() {
            let _ = bridge.call(
                "cancelEditorTransactionUpload",
                json!({ "transactionId": id }),
            );
        }
        result
    }

    fn begin(
        bridge: &'a BridgeServer,
        changes: &EditorChangeSet,
        binary_import: Option<&EditorBinaryImport>,
        guard: Option<&StudioChangeGuard>,
        mutation_started: Option<&'a std::sync::atomic::AtomicBool>,
    ) -> Result<Option<Self>> {
        let mut services = changes.services().map(str::to_string).collect::<Vec<_>>();
        services.sort();
        services.dedup();
        if services.is_empty() {
            return Ok(None);
        }
        let id = format!(
            "{}-{}",
            current_millis(),
            fnv1a_hex(services.join("\0").as_bytes())
        );
        let native_properties_available = {
            let _profile = crate::app::profile::span("native transaction property capability");
            super::native_roots::available(bridge)?
        };
        let native_history_suppress = keeps_out_of_undo(bridge);
        let mut parameters = Self::parameters(changes, binary_import, &id, services, guard);
        parameters["nativePropertiesAvailable"] = json!(native_properties_available);
        parameters["nativeHistorySuppress"] = json!(native_history_suppress);
        if !bridge.takes_many_at_once() {
            // Such a plugin copies what it may have to put back.
            let copies = changes_instances(&changes.instance_changes, None);
            parameters["hasInstanceChanges"] = json!(copies);
            parameters["mutationRoots"] = json!(mutation_roots(changes, binary_import));
        }
        let waits = begins_with_a_change(changes, binary_import);
        let mut transaction = Self {
            mutation_started,
            bridge,
            id,
            unsent: Some(parameters),
            joins: false,
            plugin_session_id: None,
            active: false,
            package_mutation: false,
            package_dialog: None,
            auto_desynced_packages: Vec::new(),
            auto_desynced_package_targets: Vec::new(),
            package_runtime: None,
            auto_desync_confirmed: false,
        };
        if !waits {
            transaction.start((changes, binary_import), &[])?;
        }
        Ok(Some(transaction))
    }

    /// Sends the next `steps` of the push of `changes`, and begins it in Studio
    /// first where nothing did.
    fn send(
        &mut self,
        changes: &EditorChangeSet,
        mut steps: Vec<(&str, Value)>,
    ) -> Result<Vec<Value>> {
        let first = self.start((changes, None), &steps)?.transpose()?;
        if self.package_mutation {
            // Studio may ask about the package before it takes them.
            for (_, params) in &mut steps {
                params.as_object_mut().and_then(|p| p.remove("commit"));
            }
        }
        self.bridge.finish_in_turn(steps, first, None)
    }

    /// Begins it in Studio, if nothing did, with the first `steps` of the push
    /// in the same request: each takes a frame of Studio. Gives what Studio
    /// answers to these, or nothing where it left them: it does where they go
    /// into a package, which is taken out of its sync first.
    fn start(
        &mut self,
        (changes, binary_import): (&EditorChangeSet, Option<&EditorBinaryImport>),
        steps: &[(&str, Value)],
    ) -> Result<Option<Result<Value>>> {
        let Some(mut parameters) = self.unsent.take() else {
            return Ok(None);
        };
        // The begin goes from another thread.
        self.bridge.send_waiting()?;
        let (bridge, mutation_started) = (self.bridge, self.mutation_started);
        let native_properties_available = parameters["nativePropertiesAvailable"] == true;
        if !steps.is_empty() && fit_in_one(steps, crate::settings::held::payload_len(&parameters)?)?
        {
            parameters["first"] = in_one(steps);
        }
        if let Some(started) = mutation_started {
            started.store(true, std::sync::atomic::Ordering::Release);
        }
        #[cfg(not(target_os = "macos"))]
        let terrain_prewarm = {
            #[cfg(test)]
            let mocked = crate::editor::native_roots::RECORDED_WRITES.with_borrow(Option::is_some);
            #[cfg(not(test))]
            let mocked = false;
            let terrain_change = (!mocked && native_properties_available)
                .then(|| terrain_rows(changes).next())
                .flatten();
            terrain_change.and_then(|change| {
                let info = bridge
                    .cached_bridge_info_for_target(BridgeTarget::Edit)
                    .ok()?;
                let pid = bridge
                    .studio_pid_for_runtime(BridgeTarget::Edit, &info.runtime_id)
                    .ok()?;
                let title =
                    crate::studio::native::serializer::target_name(pid, &info.place_name).ok()?;
                Some((
                    pid,
                    title,
                    change.path_segments.clone(),
                    change.path_ordinals.clone(),
                ))
            })
        };
        #[cfg(not(target_os = "macos"))]
        let (result, mut prewarmed_terrain) = std::thread::scope(|scope| {
            let id = &self.id;
            let lease = bridge.active_request_lease();
            let begin_handle = scope.spawn(crate::studio::bridge::for_request(move || {
                let _lease = bridge.inherit_request_lease(lease)?;
                begin_editor_transaction(bridge, id, parameters)
            }));
            let prewarmed = terrain_prewarm.map(|(pid, title, segments, ordinals)| -> Result<_> {
                let paths = [crate::studio::native::field_batch::NativePropertyPath {
                    segments: &segments,
                    ordinals: &ordinals,
                }];
                let mut batch = crate::studio::native::serializer::NativePropertyBatch::new(
                    pid,
                    &title,
                    &paths,
                    crate::studio::native::field_batch::NATIVE_LIMIT,
                )?;
                let terrain = batch.prepare_terrain(
                    0,
                    &title,
                    crate::studio::native::field_batch::NATIVE_LIMIT,
                )?;
                Ok((batch, terrain))
            });
            let result = begin_handle
                .join()
                .expect("beginEditorTransaction thread panicked");
            (result, prewarmed)
        });
        #[cfg(target_os = "macos")]
        let result = begin_editor_transaction(bridge, &self.id, parameters);
        let mut result = result.inspect_err(|error| {
            // Studio may have begun it without an answer reaching Renium.
            self.active = !steps.is_empty() && !error.is::<BridgeApplicationError>();
        })?;
        if result.get("studioChanged").and_then(Value::as_bool) == Some(true) {
            if let Some(started) = mutation_started {
                started.store(false, std::sync::atomic::Ordering::Release);
            }
            return Err(StudioChangedBeforePush.into());
        }
        let package_mutation = result["packageMutation"] == true;
        self.plugin_session_id = result["pluginSessionId"].as_str().map(str::to_owned);
        self.active = true;
        self.package_mutation = package_mutation;
        if let Some(first) = result
            .as_object_mut()
            .and_then(|result| result.remove("first"))
        {
            self.joins = true;
            return Ok(Some(first_answer(first, steps)));
        }

        // A newly imported package has no live root for native desync preflight.
        // Its first edits can still open Studio's package notice on Windows/macOS.
        if package_mutation || binary_import.is_some_and(EditorBinaryImport::has_packages) {
            let watcher_started = Instant::now();
            // With the popup disabled inside Studio no dialog can appear, so the
            // accessibility watcher and its slow final pass are unnecessary.
            #[cfg(target_os = "macos")]
            let suppressed = match studio_pid_for_bridge(bridge)
                .and_then(crate::studio::native::serializer::suppress_package_notices)
            {
                Ok(()) => true,
                Err(error) => {
                    log_global(
                        4,
                        format_args!("[renium] package notice suppression unavailable: {error:#}"),
                    );
                    false
                }
            };
            #[cfg(not(target_os = "macos"))]
            let suppressed = false;
            if !suppressed {
                self.package_dialog = Some(
                    studio_pid_for_bridge(bridge)
                        .and_then(crate::studio::input::watch_package_changes_dialog)
                        .context("Package changes cannot be applied without a dialog watcher")?,
                );
            }
            log_timing(
                "native editor package dialog watcher start",
                watcher_started,
            );
        }

        // Other native writes note the recording themselves.
        if let Some(change) = terrain_rows(changes).next() {
            #[cfg(test)]
            let mocked = crate::editor::native_roots::RECORDED_WRITES.with_borrow(Option::is_some);
            #[cfg(not(test))]
            let mocked = false;
            if !mocked {
                let token = match result.get("historyRecording").and_then(Value::as_str) {
                    Some(token) => Some(token),
                    None if native_properties_available => {
                        anyhow::bail!(
                            "Terrain sync needs the Studio history hook; reload the plugin or check native compatibility"
                        );
                    }
                    None => None,
                };
                if let Some(token) = token {
                    let info = bridge.cached_bridge_info_for_target(BridgeTarget::Edit)?;
                    let pid =
                        bridge.studio_pid_for_runtime(BridgeTarget::Edit, &info.runtime_id)?;
                    let title =
                        crate::studio::native::serializer::target_name(pid, &info.place_name)?;
                    #[cfg(not(target_os = "macos"))]
                    let mut registered_terrain = false;
                    #[cfg(not(target_os = "macos"))]
                    if native_properties_available {
                        let (mut batch, mut terrain) = match prewarmed_terrain.take() {
                            Some(Ok(prepared)) => prepared,
                            Some(Err(error)) => return Err(error),
                            None => {
                                let paths =
                                    [crate::studio::native::field_batch::NativePropertyPath {
                                        segments: &change.path_segments,
                                        ordinals: &change.path_ordinals,
                                    }];
                                let mut batch =
                                    crate::studio::native::serializer::NativePropertyBatch::new(
                                        pid,
                                        &title,
                                        &paths,
                                        crate::studio::native::field_batch::NATIVE_LIMIT,
                                    )?;
                                let terrain = batch.prepare_terrain(
                                    0,
                                    &title,
                                    crate::studio::native::field_batch::NATIVE_LIMIT,
                                )?;
                                (batch, terrain)
                            }
                        };
                        batch.register_history_token(pid, &title, token, true)?;
                        terrain.write(token, None, None)?;
                        bridge.call_for_runtime_with_timeout("getEditorTransactionState", json!({"transactionId":self.id,"nativeTerrainBaseline":terrain.fingerprint()}), BridgeTarget::Edit, &info.runtime_id, Some(crate::studio::native::field_batch::NATIVE_LIMIT))?;
                        registered_terrain = true;
                    }
                    #[cfg(target_os = "macos")]
                    let registered_terrain = false;
                    if !registered_terrain {
                        crate::studio::native::serializer::register_history_if_available(
                            pid,
                            &title,
                            token,
                            native_properties_available,
                        )?;
                        if native_properties_available {
                            let mut terrain = crate::studio::native::serializer::prepare_terrain(
                                pid,
                                &title,
                                &change.path_segments,
                                &change.path_ordinals,
                                crate::studio::native::field_batch::NATIVE_LIMIT,
                            )?;
                            terrain.write(token, None, None)?;
                            bridge.call_for_runtime_with_timeout("getEditorTransactionState", json!({"transactionId":self.id,"nativeTerrainBaseline":terrain.fingerprint()}), BridgeTarget::Edit, &info.runtime_id, Some(crate::studio::native::field_batch::NATIVE_LIMIT))?;
                        }
                    }
                }
            }
        }

        let packages: EditorMutationPackages = serde_json::from_value(json!({
            "packages": result
                .get("mutationPackages")
                .cloned()
                .unwrap_or_else(|| Value::Array(Vec::new())),
        }))
        .context("Studio returned invalid transaction package targets")?;
        if let Err(error) = ensure_packages_owned(&packages.packages) {
            if let Err(rollback_error) = self.rollback() {
                return Err(error.context(format!(
                    "Rollback after refusing a foreign package also failed: {rollback_error:#}"
                )));
            }
            return Err(error);
        }
        if global_log_enabled(5) {
            log_global(
                5,
                format_args!(
                    "[renium] editor package preflight: source={}, property={}, instance={}, packages={:?}",
                    changes.source_changes.len(),
                    changes.property_changes.len(),
                    changes.instance_changes.len(),
                    packages
                        .packages
                        .iter()
                        .map(|package| package.path_segments.join("."))
                        .collect::<Vec<_>>()
                ),
            );
        }
        if !packages.packages.is_empty() {
            let started = Instant::now();
            let timeout = Duration::from_secs(20);
            let pid = studio_pid_for_bridge(bridge)?;
            let title = crate::studio::native::serializer::target_name(
                pid,
                &bridge
                    .cached_bridge_info_for_target(BridgeTarget::Edit)?
                    .place_name,
            )?;
            log_timing("native editor package title lookup", started);
            self.package_runtime = Some((pid, title.clone()));
            for root in &packages.packages {
                let action_started = Instant::now();
                let result = (|| {
                    let remaining = timeout
                        .checked_sub(started.elapsed())
                        .context("Automatic package desync exceeded 20 seconds")?;
                    crate::studio::native::serializer::run_package_action(
                        pid,
                        &title,
                        &crate::studio::native::serializer::PackageTarget {
                            path_segments: root.path_segments.clone(),
                            path_ordinals: root.path_ordinals.clone(),
                            expected_version: root.expected_version,
                        },
                        crate::studio::native::serializer::PackageAction::Desync,
                        remaining,
                    )
                })();
                log_timing("native editor package desync action", action_started);
                match result {
                    Ok(result) if result.changed => {
                        self.auto_desynced_packages.push(result.path);
                        self.auto_desynced_package_targets.push(root.clone());
                    }
                    Ok(_) => {}
                    Err(error) => {
                        if let Err(rollback_error) = self.rollback() {
                            return Err(error.context(format!(
                                "Automatic package desync rollback also failed: {rollback_error:#}"
                            )));
                        }
                        return Err(error);
                    }
                }
            }
            self.auto_desync_confirmed = true;
        }
        Ok(None)
    }

    fn restore_auto_desynced_packages(&mut self) -> Result<()> {
        if self.auto_desynced_package_targets.is_empty() {
            return Ok(());
        }
        let (pid, title) = self
            .package_runtime
            .as_ref()
            .context("Studio package runtime was not retained for rollback")?;
        let started = Instant::now();
        let timeout = Duration::from_secs(20);
        for root in self.auto_desynced_package_targets.iter().rev() {
            let remaining = timeout
                .checked_sub(started.elapsed())
                .context("Automatic package state rollback exceeded 20 seconds")?;
            crate::studio::native::serializer::run_package_action(
                *pid,
                title,
                &crate::studio::native::serializer::PackageTarget {
                    path_segments: root.path_segments.clone(),
                    path_ordinals: root.path_ordinals.clone(),
                    expected_version: root.expected_version,
                },
                crate::studio::native::serializer::PackageAction::Restore,
                remaining,
            )?;
        }
        self.auto_desynced_package_targets.clear();
        self.auto_desynced_packages.clear();
        Ok(())
    }

    fn release_terminal_resources(&mut self) {
        self.active = false;
        self.package_dialog.take();
    }

    fn finish_abandoned(&mut self, result: &Value) -> anyhow::Error {
        self.release_terminal_resources();
        // Restore marks a package Unmodified. Abandonment proves no such thing.
        let Some(recovery) = result.get("recovery") else {
            return anyhow::anyhow!("{ABANDONED_TRANSACTION}; unresolved counts unavailable");
        };
        let retirement = recovery["retirementReason"]
            .as_str()
            .map(|reason| format!("; {reason}"))
            .unwrap_or_default();
        anyhow::anyhow!(
            "{ABANDONED_TRANSACTION}; unresolved edits: {}, native roots: {}, detached roots: {}, pending cleanup: {}; recovery: {}{retirement}",
            recovery["unreplayedEdits"],
            recovery["unresolvedNativeRoots"],
            recovery["detachedRoots"],
            recovery["pendingCleanup"],
            recovery["state"],
        )
    }

    fn finish_native_unknown(&mut self, result: &Value) -> anyhow::Error {
        // End daemon retries, leaving Studio's operation fence and package
        // state intact until a verified receipt or a Studio restart.
        self.release_terminal_resources();
        anyhow::anyhow!(
            "{NATIVE_OUTCOME_UNKNOWN} (transaction {}, import {})",
            self.id,
            result["nativeOperation"]["importId"]
        )
    }

    fn finish_missing_outcome(&mut self, result: &Value) -> anyhow::Error {
        self.release_terminal_resources();
        if let (Some(previous), Some(current)) = (
            self.plugin_session_id.as_deref(),
            result.get("pluginSessionId").and_then(Value::as_str),
        ) && previous != current
        {
            return anyhow::anyhow!(
                "Studio's plugin session changed ({previous} -> {current}); transaction {} and its session-only recovery data are unavailable and may have been lost. Package contents are not confirmed restored",
                self.id
            );
        }
        anyhow::anyhow!(
            "Studio did not retain this transaction outcome; commit and rollback are unconfirmed. Session-only recovery data may have expired or been lost on plugin reload or Studio close"
        )
    }

    fn finish_rollback(&mut self) -> Result<()> {
        self.active = false;
        let watcher = self
            .package_dialog
            .take()
            .map(|watcher| watcher.finish())
            .transpose();
        // Both resources are terminal even if either cleanup step fails.
        let restored = self.restore_auto_desynced_packages();
        match (restored, watcher) {
            (Err(error), Err(watcher_error)) => Err(error.context(format!(
                "Package dialog cleanup also failed: {watcher_error:#}"
            ))),
            (Err(error), _) => Err(error),
            (Ok(()), watcher) => watcher
                .context("Studio did not finish accepting rollback package changes")
                .map(|_| {
                    if let Some(started) = self.mutation_started {
                        started.store(false, std::sync::atomic::Ordering::Release);
                    }
                }),
        }
    }

    fn commit(&mut self) -> Result<EditorCommitStatus> {
        self.commit_with_options(false, None, None, None)
    }

    /// `read_back` is Luau that reads what Studio holds then, and `release`
    /// gives back the tracking lease under which the push ran. Studio commits
    /// nothing that fails the `check`, whose result goes into the summary.
    fn commit_with_options(
        &mut self,
        defer_terrain_proof: bool,
        read_back: Option<&str>,
        release: Option<&Value>,
        check: Option<(FieldCheck, &mut Map<String, Value>)>,
    ) -> Result<EditorCommitStatus> {
        let mut params = json!({
            "transactionId": &self.id,
            "releaseTracking": release,
            "check": check.as_ref().map(|(check, _)| check.request()),
        });
        if defer_terrain_proof {
            params["deferTerrainProof"] = Value::Bool(true);
        }
        let read_back = read_back.map(|code| {
            let request = crate::studio::automation::edit_luau_request(code);
            ("executeLuau", request)
        });
        let steps = std::iter::once(("commitEditorTransaction", params)).chain(read_back);
        let mut answers = match self.bridge.call_in_turn(steps.collect()) {
            Ok(answers) => answers.into_iter(),
            Err(commit_error) => {
                let state_result = self.bridge.call(
                    "getEditorTransactionState",
                    json!({ "transactionId": &self.id }),
                );
                return self.commit_after_error(commit_error, state_result);
            }
        };
        let mut answer = answers.next().unwrap_or_default();
        if let Some((check, summary)) = check {
            let answers = vec![answer["checked"].take()];
            let checked = check.take_in(self.bridge, answers, summary);
            if editor_transaction_state(&answer) == Some("open") {
                checked?;
            }
        }
        let mut status = self.commit_response(answer)?;
        status.read_back = what_was_read(answers.next());
        Ok(status)
    }

    fn commit_after_error(
        &mut self,
        commit_error: anyhow::Error,
        state_result: Result<Value>,
    ) -> Result<EditorCommitStatus> {
        let result = match state_result {
            Ok(result) => match editor_transaction_state(&result) {
                Some("committed") => result,
                Some("rolledBack") => {
                    self.finish_rollback().context(
                                "Studio rolled the transaction back, but Renium could not restore its automatic package state changes",
                            )?;
                    return Err(commit_error.context(
                                "Studio rolled the transaction back before its commit response was received",
                            ));
                }
                Some("open" | "prepared") => {
                    return Err(commit_error.context(
                        "Studio did not commit the transaction; rollback is still available",
                    ));
                }
                Some("rollbackFailed") => {
                    return Err(commit_error.context(
                                "Studio could not roll the transaction back; its recovery state was retained",
                            ));
                }
                Some("abandoned") => {
                    return Err(commit_error.context(self.finish_abandoned(&result)));
                }
                Some("nativeOutcomeUnknown") => {
                    return Err(commit_error.context(self.finish_native_unknown(&result)));
                }
                Some("notFound") | None => {
                    return Err(commit_error.context(self.finish_missing_outcome(&result)));
                }
                Some(state) => {
                    return Err(commit_error.context(format!(
                        "Studio returned an invalid transaction state: {state}"
                    )));
                }
            },
            Err(state_error) => {
                return Err(commit_error.context(format!(
                    "Studio commit outcome could not be queried: {state_error:#}"
                )));
            }
        };
        self.commit_response(result)
    }

    fn commit_response(&mut self, result: Value) -> Result<EditorCommitStatus> {
        match editor_transaction_state(&result) {
            Some("abandoned") => return Err(self.finish_abandoned(&result)),
            Some("nativeOutcomeUnknown") => return Err(self.finish_native_unknown(&result)),
            Some("notFound") => {
                return Err(self.finish_missing_outcome(&result));
            }
            Some("rolledBack") => {
                self.finish_rollback().context(
                    "Studio rolled the transaction back, but Renium could not restore its automatic package state changes",
                )?;
                bail!("Studio rolled the transaction back instead of committing it");
            }
            Some("open" | "prepared") => {
                bail!("Studio did not confirm the editor transaction commit");
            }
            Some("rollbackFailed") => {
                bail!("Studio retained the transaction because its rollback failed")
            }
            Some("committed") | None => {}
            Some(state) => bail!("Studio returned an invalid transaction state: {state}"),
        }
        self.active = false;
        self.auto_desynced_package_targets.clear();
        self.package_runtime = None;
        let watcher_started = Instant::now();
        let package_dialog_accepted = self
            .package_dialog
            .take()
            .map(|watcher| watcher.finish())
            .transpose();
        log_timing(
            "native editor package dialog watcher finish",
            watcher_started,
        );
        let package_dialog_accepted = package_dialog_accepted
            .context("Studio did not finish accepting package changes")?
            .unwrap_or(false);
        if let Some(reason) = result.get("pushProofUnavailable").and_then(Value::as_str) {
            log_global(
                5,
                format_args!("[renium] commit push proof unavailable: {reason}"),
            );
        }
        let told = |name| result.get(name).filter(|value| !value.is_null()).cloned();
        Ok(EditorCommitStatus {
            verified_push_proof: told("verifiedPushProof"),
            jumped: told("jumped"),
            package_mutation: self.package_mutation,
            package_dialog_accepted,
            auto_desynced_packages: std::mem::take(&mut self.auto_desynced_packages),
            auto_desync_confirmed: self.auto_desync_confirmed,
            read_back: None,
            released: told("releaseResult"),
        })
    }

    fn rollback(&mut self) -> Result<()> {
        if !self.active {
            return Ok(());
        }
        // Ask Studio first: a terminal transaction must release local resources
        // even when a missing package target makes native restoration fail.
        let rollback_result = self.bridge.call(
            "rollbackEditorTransaction",
            json!({ "transactionId": &self.id }),
        );
        let (result, rollback_error) = match rollback_result {
            Ok(result) => (result, None),
            Err(rollback_error) => {
                let state_result = self.bridge.call(
                    "getEditorTransactionState",
                    json!({ "transactionId": &self.id }),
                );
                match state_result {
                    Ok(result) => (result, Some(rollback_error)),
                    Err(state_error) => {
                        return Err(rollback_error.context(format!(
                            "Studio rollback outcome could not be queried: {state_error:#}"
                        )));
                    }
                }
            }
        };
        self.rollback_response(result, rollback_error)
    }

    fn rollback_response(
        &mut self,
        result: Value,
        rollback_error: Option<anyhow::Error>,
    ) -> Result<()> {
        match editor_transaction_state(&result) {
            Some("rolledBack") => self.finish_rollback(),
            Some("abandoned") => Err(self.finish_abandoned(&result)),
            Some("nativeOutcomeUnknown") => Err(self.finish_native_unknown(&result)),
            Some("committed") => {
                self.release_terminal_resources();
                bail!("Studio had already committed the transaction; rollback was not performed")
            }
            Some("notFound") | None => Err(self.finish_missing_outcome(&result)),
            Some("open" | "prepared" | "rollbackFailed") => {
                if let Some(error) = rollback_error {
                    return Err(error
                        .context("Studio retained the transaction because its rollback failed"));
                }
                bail!("Studio did not roll the transaction back: {result}")
            }
            Some(state) => bail!("Studio returned an invalid transaction state: {state}"),
        }
    }

    fn finish<T>(transaction: Option<&mut Self>, result: Result<T>) -> Result<T> {
        result.map_err(|error| {
            if let Some(transaction) = transaction
                && transaction.active
                && let Err(rollback_error) = transaction.rollback()
            {
                return error.context(format!("Studio rollback also failed: {rollback_error:#}"));
            }
            error
        })
    }

    fn prepare_snapshot(&mut self) -> Result<()> {
        let result = self.bridge.call(
            "commitEditorTransaction",
            json!({
                "transactionId": &self.id,
                "prepareOnly": true,
            }),
        )?;
        self.prepare_snapshot_response(result)
    }

    fn prepare_snapshot_response(&mut self, result: Value) -> Result<()> {
        match editor_transaction_state(&result) {
            Some("abandoned") => return Err(self.finish_abandoned(&result)),
            Some("nativeOutcomeUnknown") => return Err(self.finish_native_unknown(&result)),
            Some("rolledBack") => {
                self.finish_rollback()?;
                bail!("Studio rolled back instead of preparing the transaction");
            }
            Some("notFound") => return Err(self.finish_missing_outcome(&result)),
            Some("committed") => self.release_terminal_resources(),
            _ => {}
        }
        anyhow::ensure!(
            result["state"] == "prepared" && result["committed"] == false,
            "Studio did not prepare the complete transaction for its place snapshot"
        );
        Ok(())
    }
}

fn sort_post_commit_model_pivots(changes: &mut [EditorPropertyChange]) {
    changes.sort_by_key(|change| change.path_segments.len());
}

/// The rows that bind parts to one another go after every other row, in
/// their order. A joint bound while one of its parts still stands where it
/// was created keeps that offset, and Studio then moves the parts to it; the
/// offsets of one it fits anew each time one of its parts is placed. So
/// does a HumanoidDescription: its accessory lists are those of the
/// descriptions below it, and Studio adds one for each asset they lack.
fn dependent_rows_last(changes: &mut [EditorPropertyChange]) {
    changes.sort_by_key(|change| {
        change.class_name == "HumanoidDescription"
            || ["Part0", "Part1", "C0", "C1", "Attachment0", "Attachment1"]
                .iter()
                .any(|bound| change.properties.contains_key(*bound))
    });
}

impl Drop for EditorTransaction<'_> {
    fn drop(&mut self) {
        if self.active
            && let Err(error) = self.rollback()
        {
            eprintln!("[renium] editor rollback failed: {error:#}");
        }
    }
}

fn skipped_editor_summary(changes: &EditorChangeSet) -> Map<String, Value> {
    let mut summary = Map::new();
    summary.insert("ok".to_string(), Value::Bool(false));
    summary.insert("skippedByReview".to_string(), Value::Bool(true));
    summary.insert(
        "instanceQueued".to_string(),
        json!(
            changes
                .instance_changes
                .iter()
                .map(|change| change.instances.len())
                .sum::<usize>() as u64
        ),
    );
    summary.insert(
        "sourceQueued".to_string(),
        json!(changes.source_changes.len() as u64),
    );
    summary.insert(
        "propertyQueued".to_string(),
        json!(changes.property_changes.len() as u64),
    );
    summary.insert("noops".to_string(), json!(0));
    summary
}

pub(crate) fn settings_file_hash(path: &Path) -> Result<Option<[u8; 32]>> {
    match read_own(path) {
        Ok(bytes) => Ok(Some(Sha256::digest(bytes).into())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("Failed to read {}", path.display())),
    }
}

pub(crate) fn store_writes(changes: &EditorChangeSet) -> Result<Vec<StoreWrite>> {
    let written = |write: &EditorSettingsWrite| -> Result<StoreWrite> {
        Ok(StoreWrite {
            path: write.path.clone(),
            before: write.expected_hash,
            after: settings_file_hash(&write.path)?,
        })
    };
    changes.settings_writes.iter().map(written).collect()
}

fn add_editor_commit_status(summary: &mut Map<String, Value>, status: EditorCommitStatus) {
    if let Some(proof) = status.verified_push_proof {
        summary.insert("verifiedPushProof".into(), proof);
    }
    if let Some(jumped) = status.jumped {
        summary.insert("jumped".into(), jumped);
    }
    if let Some(read) = status.read_back {
        summary.insert("readBack".into(), read);
    }
    if status.package_mutation {
        summary.insert("packageModified".to_string(), Value::Bool(true));
    }
    if status.package_dialog_accepted {
        summary.insert("packageDialogAccepted".to_string(), Value::Bool(true));
    }
    if !status.auto_desynced_packages.is_empty()
        && (status.auto_desync_confirmed || status.package_dialog_accepted)
    {
        summary.insert(
            "autoDesyncedPackages".to_string(),
            Value::Array(
                status
                    .auto_desynced_packages
                    .into_iter()
                    .map(Value::String)
                    .collect(),
            ),
        );
    }
}

pub(crate) fn push_editor_changes(args: PushEditorChangesArgs) -> Result<()> {
    print_json_result(&push_checked_result(args)?, global_pretty_output(false))
}

pub(crate) fn push_checked_result(mut args: PushEditorChangesArgs) -> Result<Value> {
    name_script_paths(&mut args, &std::env::current_dir()?)?;
    if !args.verify && !args.no_check {
        crate::cli::syntax::ensure_script_files_parse(&args.paths)?;
    }
    let scripts = args.paths.clone();
    let (project, ids) = (args.project.clone(), args.target_settings_ids.clone());
    std::thread::scope(|scope| {
        let root = project.project_root.clone();
        let astray = scope.spawn(move || match scripts.is_empty() {
            true => astray_checks(&root),
            false => astray_files(&scripts),
        });
        let send = |operation, project: Option<&Path>, mut parameters: Value, approved| {
            parameters[OPENS_STUDIO] = json!(true);
            daemon_control_request(operation, project, parameters, approved)
        };
        let mut result = push_editor_changes_via(args, send)?;
        if result["unchanged"] == true
            && let Some(id) = id_of_no_instance(project, ids)?
        {
            bail!(
                "No instance in the files has the ID `{id}`; `rbx in Workspace.Door --output-mode json` prints the one of Workspace.Door"
            );
        }
        note_astray(&mut result, astray.join().unwrap_or_default());
        Ok(result)
    })
}

/// The first of these settings IDs that no store of the project holds.
fn id_of_no_instance(
    mut project: crate::cli::ProjectSourceArgs,
    mut ids: Vec<String>,
) -> Result<Option<String>> {
    if ids.is_empty() {
        return Ok(None);
    }
    apply_configured_project_layout(&mut project.project_root, &mut project.src_root)?;
    for store in crate::project::structural::store_paths(&project.src_root)?.values() {
        let document = SettingsBytecode::decode_structure(&read_own(store)?)?;
        ids.retain(|id| {
            let id = id.rsplit('/').next();
            !(document.instances.iter()).any(|held| Some(held.settings_id.as_str()) == id)
        });
    }
    Ok(ids.into_iter().next())
}

/// Script files named on the command line are the whole intent of the push,
/// so their changes apply without the large-push hold; a store file can carry
/// any number of instance changes and keeps it.
fn named_script_files(paths: &[PathBuf]) -> bool {
    !paths.is_empty()
        && paths.iter().all(|path| {
            matches!(
                path.extension().and_then(|extension| extension.to_str()),
                Some("lua" | "luau")
            )
        })
}

/// The hold is skipped only when those script files are everything the push
/// selects: a service store, a path list or instance ids named beside them
/// can carry any number of changes.
fn only_named_scripts(args: &PushEditorChangesArgs) -> bool {
    named_script_files(&args.paths)
        && args.services.is_empty()
        && args.changed_paths.is_empty()
        && args.changed_paths_files.is_empty()
        && args.target_settings_ids.is_empty()
        && args.target_settings_id_files.is_empty()
}

/// A positional path that is no file or folder becomes the file of the one
/// script that goes by that name in the project (`HonkHandler` for
/// `src/ServerScriptService/HonkHandler.server.luau`), and a service's name its
/// scripts and its store. A path among the scripts can be of a deleted folder
/// and stays as it is.
pub(crate) fn name_script_paths(
    args: &mut PushEditorChangesArgs,
    invocation_root: &Path,
) -> Result<()> {
    let missing = |path: &Path| !absolutize_under(invocation_root, path).exists();
    if !args.paths.iter().any(|path| missing(path)) {
        return Ok(());
    }
    let (root, source) =
        configured_project_layout(&args.project.project_root, &args.project.src_root)?;
    let root = absolutize_under(invocation_root, &root);
    let source = absolutize_under(&root, &source);
    let described = config::DescribedFiles::of(&root)?;
    let mut parts = Vec::new();
    args.paths.retain(|path| {
        if !missing(path) || !(DEFAULT_SYNC_SERVICES.iter()).any(|name| path.as_os_str() == *name) {
            return true;
        }
        let scripts = source.join(path);
        let held = [crate::project::storage::service_store(&scripts), scripts];
        let before = parts.len();
        parts.extend(held.into_iter().filter(|part| part.exists()));
        parts.len() == before
    });
    args.paths.append(&mut parts);
    for path in args.paths.iter_mut().filter(|path| missing(path)) {
        let at = absolutize_under(invocation_root, path);
        if described.holds(at.strip_prefix(&root).unwrap_or(&at)) {
            continue;
        }
        let named = path
            .to_str()
            .map(|name| crate::automation::tools::script_by_name(&root, &source, name, "ps"))
            .transpose()
            .map_err(anyhow::Error::msg)?
            .flatten();
        if let Some(file) = named {
            *path = file;
        } else if !at.starts_with(&source)
            && !path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| {
                    ["lua", "luau", "renium"]
                        .iter()
                        .any(|kept| extension.eq_ignore_ascii_case(kept))
                })
        {
            bail!(
                "`{}` is not a file or a folder, and no script goes by that name; nothing was pushed. A deleted file or folder is pushed by its path (`rbx ps src/Folder/Old.luau`); `rbx ps` without paths pushes every edit",
                path.display()
            );
        }
    }
    Ok(())
}

/// The push of what a command changed in the files, which a closed Studio
/// leaves for later.
pub(crate) fn push_editor_changes_result(args: PushEditorChangesArgs) -> Result<Value> {
    push_editor_changes_via(args, daemon_control_request)
}

fn push_editor_changes_via(
    mut args: PushEditorChangesArgs,
    mut send: impl FnMut(u16, Option<&Path>, Value, bool) -> Result<Value>,
) -> Result<Value> {
    let invocation_root = std::env::current_dir()?;
    name_script_paths(&mut args, &invocation_root)?;
    let named_scripts = only_named_scripts(&args);
    args.changed_paths.append(&mut args.paths);
    resolve_cli_push_paths(&mut args, &invocation_root)?;
    apply_configured_project_layout(&mut args.project.project_root, &mut args.project.src_root)?;
    add_service_store_paths(&mut args)?;
    add_stores_of_targets(&mut args)?;
    add_scripts_of_targets(&mut args)?;
    let mut parameters = push_request_parameters(&args, named_scripts);
    let disable = parameters["disableServiceReader"] == true;
    let options = match (args.slow_import, disable) {
        (true, true) => "--slow-import and RENIUM_NATIVE_SERVICE_IMPORT=0",
        (true, false) => "--slow-import",
        (false, true) => "RENIUM_NATIVE_SERVICE_IMPORT=0",
        (false, false) => {
            return send(
                op::PUSH,
                Some(&args.project.project_root),
                parameters,
                !args.no_review,
            );
        }
    };
    let transport = json!({"bridgePorts": parameters["bridgePorts"], "bridgeWaitSeconds": parameters["bridgeWaitSeconds"]});
    let advertised = match send(op::CAP, None, transport, false) {
        Ok(reply) => Some(reply["slowImport"] == true),
        Err(error)
            if error.downcast_ref::<std::io::Error>().is_some_and(|io| {
                matches!(
                    io.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                )
            }) =>
        {
            None
        }
        Err(error) => return Err(error),
    };
    parameters["confirmImportOptions"] = json!(true);
    let reply = send(
        op::PUSH,
        Some(&args.project.project_root),
        parameters,
        !args.no_review,
    );
    let warning = match advertised {
        Some(true) => None,
        Some(false) => Some(format!(
            "The selected daemon did not advertise support for {options}. Restart that daemon with this CLI build to confirm support for the requested options."
        )),
        None => Some(format!(
            "The capability check timed out. An older daemon may ignore {options}. Restart that daemon with this CLI build to confirm support."
        )),
    };
    let mut result = reply.map_err(|error| match &warning {
        Some(message) => error.context(message.clone()),
        None => error,
    })?;
    if let Some(fields) = result.as_object_mut() {
        let confirmed = fields.remove("confirmedImportOptions") == Some(Value::Bool(true));
        if !confirmed && let Some(warning) = warning {
            fields.insert("importOptionWarning".into(), json!(warning));
        }
    }
    Ok(result)
}

pub(crate) fn push_request_parameters(args: &PushEditorChangesArgs, named_scripts: bool) -> Value {
    push_request_with_reader_setting(
        args,
        named_scripts,
        std::env::var_os("RENIUM_NATIVE_SERVICE_IMPORT").as_deref(),
    )
}

pub(crate) fn push_request_with_reader_setting(
    args: &PushEditorChangesArgs,
    named_scripts: bool,
    reader_setting: Option<&std::ffi::OsStr>,
) -> Value {
    let incremental = !args.changed_paths.is_empty()
        || !args.changed_paths_files.is_empty()
        || !args.target_settings_ids.is_empty()
        || !args.target_properties.is_empty();
    json!({
        "srcDir": args.project.src_root,
        "changedPaths": args.changed_paths,
        "changedPathsFiles": args.changed_paths_files,
        "services": args.services,
        "targetSettingsIds": args.target_settings_ids,
        "exactTargetIds": args.exact_target_ids,
        "previousClassNames": args.previous_class_names,
        "movedPaths": args.moved_paths,
        "targetProperties": args.target_properties,
        "editedValues": args.edited_values,
        "sentEdit": args.sent_edit,
        "readBackLuau": args.read_back,
        "upsertInstancesOnly": args.upsert_instances_only,
        "verifySources": args.verify_sources,
        "verify": args.verify,
        "slowImport": args.slow_import,
        "replaceStudio": args.replace_studio,
        "disableServiceReader": args.disable_service_reader || reader_setting.is_some_and(|value| value == "0"),
        "overridePackages": args.override_packages,
        "allowProtectedWrites": !args.no_review,
        "yes": args.yes || global_yes() || named_scripts,
        "reviewReport": true,
        "linkCacheDir": args.link_cache_dir,
        "bridgeWaitSeconds": args.bridge.wait_seconds,
        "bridgePorts": args.bridge.ports,
        "destructive": !incremental,
        "deferToLiveSync": args.defer_to_live_sync,
    })
}

/// `-s SERVICE` names a service's store file the way `rbx pl -s` does, or
/// what else the files have of a service that has none.
/// The project file named stands for the services its tree gives values.
fn add_service_store_paths(args: &mut PushEditorChangesArgs) -> Result<()> {
    let names_values = |path: &Path| config::project_part(path).is_some();
    let project_file = |path: &Path| config::project_part(&path.join("Service")).is_some();
    let named = |path: &PathBuf| names_values(path) || project_file(path);
    if args.services.is_empty() && !args.changed_paths.iter().any(named) {
        return Ok(());
    }
    let stores = crate::project::structural::store_paths(&args.project.src_root)?;
    let loaded = config::try_load_project(None, Some(&args.project.project_root))?;
    if let Some(loaded) = &loaded {
        let services = &mut args.services;
        let own = loaded.own_files();
        args.changed_paths
            .retain(|path| match config::project_part(path) {
                Some((file, service)) if own.contains(file) => {
                    services.push(service.to_string());
                    false
                }
                _ if own.contains(path) => {
                    services.extend(config::services_given_values(loaded));
                    false
                }
                _ => true,
            });
    }
    for asked in &mut args.services {
        let known = crate::snapshot::import::synced_service(asked.trim());
        let service = known.as_ref().map_or(asked.trim(), |known| known);
        let within = |key: &str| key.split('/').next() == Some(service);
        let paths = (stores.iter()).filter(|(key, _)| within(key));
        let mut paths = paths.map(|(_, store)| store.clone()).collect::<Vec<_>>();
        if paths.is_empty() {
            let folder = absolutize_under(&args.project.project_root, &args.project.src_root);
            let folder = folder.join(service);
            let mapped = loaded.as_ref();
            if mapped.is_some_and(|loaded| config::maps_into_service(loaded, service)) {
                paths.push(crate::project::storage::service_store(&folder));
            } else if folder.is_dir() {
                paths.push(folder);
            }
        }
        if paths.is_empty() {
            known?;
            bail!(
                "{} has nothing of {service}; `rbx pl -s {service}` pulls it first",
                args.project.src_root.display()
            );
        }
        *asked = service.to_owned();
        args.changed_paths.extend(paths);
    }
    Ok(())
}

/// `-i ID` alone names the stores that have the instance.
fn add_stores_of_targets(args: &mut PushEditorChangesArgs) -> Result<()> {
    if args.target_settings_ids.is_empty() || !args.changed_paths.is_empty() {
        return Ok(());
    }
    let targets = EditorPropertyFilter::from_args(args)?;
    let source = absolutize_under(&args.project.project_root, &args.project.src_root);
    for (key, store) in crate::project::structural::store_paths(&source)? {
        let service = key.split('/').next().unwrap_or(&key);
        let rows = SettingsBytecode::read_structure_file(&store)?.instances;
        if (rows.iter()).any(|row| targets.includes_instance_in(service, &row.settings_id)) {
            args.changed_paths.push(store);
        }
    }
    Ok(())
}

/// `-i ID` takes an instance with what it holds, and a script's text goes as
/// its file. A command that pushes its own edit named those files already.
fn add_scripts_of_targets(args: &mut PushEditorChangesArgs) -> Result<()> {
    if args.target_settings_ids.is_empty()
        || args.exact_target_ids
        || args.sent_edit.is_some()
        || !args.target_properties.is_empty()
    {
        return Ok(());
    }
    let targets = EditorPropertyFilter::from_args(args)?;
    let source = absolutize_under(&args.project.project_root, &args.project.src_root);
    let mut scripts = Vec::new();
    for store in (args.changed_paths.iter())
        .filter(|path| crate::snapshot::export::is_store_path(path) && path.is_file())
    {
        let service = service_from_changed_path(&source, store);
        let ids = Vec::from_iter(targets.ids_for_service(&service.unwrap_or_default()));
        scripts.extend(crate::bytecode::edit::pushed_script_files(
            store,
            &ids,
            &[],
        )?);
    }
    args.changed_paths.extend(scripts);
    Ok(())
}

fn resolve_cli_push_paths(args: &mut PushEditorChangesArgs, invocation_root: &Path) -> Result<()> {
    // --place can rebind the project to places/<alias>. User-supplied paths still
    // belong to the invoking directory, including paths read from a selection list.
    let listed = |files: Vec<PathBuf>| -> Result<Vec<String>> {
        let mut entries = Vec::new();
        for file in &files {
            let file = absolutize_under(invocation_root, file);
            let text = fs::read_to_string(&file)
                .with_context(|| format!("Failed to read {}", file.display()))?;
            let lines = text.lines().map(str::trim);
            let lines = lines.filter(|line| !line.is_empty() && !line.starts_with('#'));
            entries.extend(lines.map(str::to_owned));
        }
        if entries.is_empty() && !files.is_empty() {
            bail!("The lists of paths or IDs are empty; no push was performed");
        }
        Ok(entries)
    };
    let paths = listed(std::mem::take(&mut args.changed_paths_files))?;
    args.changed_paths
        .extend(paths.into_iter().map(PathBuf::from));
    let ids = listed(std::mem::take(&mut args.target_settings_id_files))?;
    args.target_settings_ids.extend(ids);
    for path in &mut args.changed_paths {
        *path = absolutize_under(invocation_root, path);
    }
    if let Some(path) = &mut args.link_cache_dir {
        *path = absolutize_under(invocation_root, path);
    }
    Ok(())
}

/// Instances an edit gives values or children that Studio lacks where the
/// files have them, found before anything changed.
#[derive(Debug)]
pub(crate) struct EditedAreMissing(Vec<String>);

impl std::fmt::Display for EditedAreMissing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Studio lacks {} edited instances", self.0.len())
    }
}
impl std::error::Error for EditedAreMissing {}

/// The store no longer has the script that a named file held at the last sync:
/// what Studio has there can be another one's in the files now.
#[derive(Debug)]
pub(crate) struct ScriptLeft;

impl std::fmt::Display for ScriptLeft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "A new script has the place of one that moved")
    }
}
impl std::error::Error for ScriptLeft {}

/// What Studio never had of what the push of a file needs, found before
/// anything changed.
#[derive(Debug, Default)]
pub(crate) struct StudioLacks {
    /// The files of scripts that hold what is sent, and the stores of `ids`.
    pub(crate) files: BTreeSet<PathBuf>,
    /// The instances that go with their values: those that hold what is sent,
    /// and scripts that a store has.
    pub(crate) ids: Vec<String>,
    /// The places of those that hold what is sent.
    pub(crate) holders: BTreeSet<String>,
}

impl std::fmt::Display for StudioLacks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Studio lacks {}",
            Vec::from_iter(self.holders.iter().map(String::as_str)).join(", ")
        )
    }
}
impl std::error::Error for StudioLacks {}

impl StudioLacks {
    /// What the push `args` of files has to send as well where Studio lacks
    /// the `missing` rows of `changes`, but for what it had at the last sync.
    fn of(
        args: &PushEditorChangesArgs,
        changes: &EditorChangeSet,
        missing: impl Fn(&[String], &[usize]) -> bool,
    ) -> Option<Self> {
        let root = &args.project.project_root;
        let mut lacks = Self::default();
        let mut scripts = HashSet::new();
        for service in editor_change_services(changes) {
            let store = service_settings_path(&root.join(&args.project.src_root).join(&service));
            let last = std::cell::LazyCell::new(|| {
                let state = &args.pair_state.as_ref()?.state;
                let store = crate::automation::reconcile::last_synced_store(state, &service)?;
                SettingsBytecode::decode_structure(&store).ok()
            });
            let had = |id: &str| {
                (last.iter().flat_map(|store| &store.instances)).any(|row| row.settings_id == id)
            };
            let rows = (changes.instance_changes.iter())
                .filter(|change| change.service == service)
                .flat_map(|change| &change.instances)
                .collect::<Vec<_>>();
            let is_new = |row: &&&EditorInstanceDescriptor| {
                row.anchor_only
                    && missing(&row.path_segments, &row.path_ordinals)
                    && !had(&row.settings_id)
            };
            let mut ids = Vec::new();
            for row in rows.iter().filter(is_new) {
                ids.push(row.settings_id.clone());
                lacks.holders.insert(row.path_segments.join("."));
                if is_lua_source_class(&row.class_name) {
                    scripts.extend(row.path_segments.last().map(|name| sanitize_name(name)));
                }
            }
            let has_row = |id: &String| rows.iter().any(|row| row.settings_id == *id);
            let lone = (changes.source_changes.iter())
                .filter(|change| change.service == service && !change.deleted)
                .filter(|change| missing(&change.path_segments, &change.path_ordinals))
                .filter_map(|change| change.settings_id.clone())
                .filter(|id| !has_row(id));
            ids.extend(lone);
            ids.retain(|id| !args.target_settings_ids.contains(id));
            if !ids.is_empty() && store.is_file() {
                lacks.files.insert(store);
                lacks.ids.extend(ids);
            }
        }
        lacks.files.extend(scripts_above(args, &scripts));
        let named = |file: &PathBuf| {
            (args.changed_paths.iter()).any(|path| absolutize_under(root, path) == *file)
        };
        let is_new = !lacks.ids.is_empty() || lacks.files.iter().any(|file| !named(file));
        is_new.then_some(lacks)
    }
}

/// The files of the scripts `lacking`, by name, above what `args` push, but
/// for those that Studio had at the last sync.
fn scripts_above(args: &PushEditorChangesArgs, lacking: &HashSet<String>) -> Vec<PathBuf> {
    let root = &args.project.project_root;
    let named = (args.changed_paths.iter()).map(|path| absolutize_under(root, path));
    let named = named.collect::<Vec<_>>();
    let folders = (named.iter())
        .flat_map(|path| path.ancestors().skip(1).take_while(|above| *above != root))
        .filter(|folder| {
            (folder.file_name()).is_some_and(|name| lacking.contains(&*name.to_string_lossy()))
        })
        .collect::<BTreeSet<_>>();
    let synced = |file: &Path| {
        let file = file.strip_prefix(root).unwrap_or(file);
        (args.last_sync.as_ref()).is_some_and(|files| files.contains_key(file))
    };
    (folders.into_iter().filter_map(script_of_folder))
        .filter(|file| !synced(file))
        .collect()
}

/// Whether `args` push what a command changed as it is, not by a merge.
fn sends_an_edit(args: &PushEditorChangesArgs) -> bool {
    args.sent_edit.is_some() && args.merged_from.is_none()
}

/// Whether the last sync had one of the instances `ids` in the stores that
/// the push of an edit names: one side then moved, renamed or removed it.
fn synced_before(args: &PushEditorChangesArgs, ids: &[String]) -> Result<bool> {
    let edits = sends_an_edit(args) || !args.edited_values.is_empty();
    let last = (args.pair_state.as_ref()).filter(|_| edits && !ids.is_empty());
    let files = last.and_then(|last| crate::automation::reconcile::last_synced_files(&last.state));
    let root = &args.project.project_root;
    let mut stores = (args.changed_paths.iter()).filter_map(|path| {
        let path = absolutize_under(root, path);
        files.as_ref()?.kept(path.strip_prefix(root).ok()?)
    });
    stores.try_fold(false, |known, store| {
        let rows = SettingsBytecode::decode_structure(&store)?.instances;
        Ok(known || rows.iter().any(|row| ids.contains(&row.settings_id)))
    })
}

/// Pushes what `args` selects. An edited instance that was never sent goes
/// with all its values and what stands below it.
pub(crate) fn push_editor_changes_with_warm_bridge(
    mut args: PushEditorChangesArgs,
    bridge: &BridgeServer,
) -> Result<serde_json::Map<String, Value>> {
    if !args.edited_values.is_empty() {
        let pushed = push_selected_editor_changes(args.clone(), bridge);
        let lacking = match pushed.as_ref().map_err(|error| error.downcast_ref()) {
            Err(Some(EditedAreMissing(lacking))) if !synced_before(&args, lacking)? => lacking,
            _ => return pushed,
        };
        send_whole(&mut args, lacking)?;
    }
    push_selected_editor_changes(args, bridge)
}

/// Has a push send whole the instances `ids` it was to give edited values,
/// where there are any, with what stands below each.
pub(crate) fn send_as_new(args: &mut PushEditorChangesArgs, ids: &[String]) {
    for edit in &mut args.edited_values {
        edit.ids.retain(|id| !ids.contains(id));
    }
    args.edited_values.retain(|edit| !edit.ids.is_empty());
    args.exact_target_ids &= ids.is_empty();
}

/// Makes a push of edited values send the instances `ids` as it sends new ones.
fn send_whole(args: &mut PushEditorChangesArgs, ids: &[String]) -> Result<()> {
    send_as_new(args, ids);
    let root = &args.project.project_root;
    let mut scripts = Vec::new();
    for path in args
        .changed_paths
        .iter()
        .filter(|path| crate::snapshot::export::is_store_path(path))
    {
        let store = absolutize_under(root, path);
        scripts.extend(crate::bytecode::edit::pushed_script_files(
            &store,
            ids,
            &[],
        )?);
    }
    args.changed_paths.extend(scripts);
    Ok(())
}

fn push_selected_editor_changes(
    args: PushEditorChangesArgs,
    bridge: &BridgeServer,
) -> Result<serde_json::Map<String, Value>> {
    let started = Instant::now();
    if args.verify {
        let (changes, _) = collect_verified_editor_changes(&args)?;
        validate_source_verification_selection(&args, &changes)?;
        return verify_editor_sources_only(bridge, &changes);
    }
    if native_editor_full_push_eligible(&args)? {
        bail!("A full push must use the managed replacement path; Studio was not changed");
    }
    let (mut changes, projection) = collect_pushed_editor_changes(&args)?;
    if let Some(dropped) = args.dropped.as_deref() {
        crate::automation::reconcile::amend_reconciled_changes(&mut changes, dropped.clone())?;
    }
    if let Some(last) = &args.pair_state {
        crate::automation::reconcile::name_in_kept_order(
            &mut changes,
            &args.project.project_root,
            &last.state,
            &args.edited_values,
        )?;
    }
    (changes.settings_writes).retain(|write| !args.lost_stores.contains(&write.path));
    validate_source_verification_selection(&args, &changes)?;
    let mut args = args;
    if !args.verify_sources && !changes.source_changes.is_empty() {
        args.verify_sources = true;
    }
    push_editor_changes_with_collected(
        args,
        bridge,
        changes,
        CollectedPushOptions {
            started,
            projection: projection.as_ref(),
            prepared_binary_import: None,
            guard: None,
            finalize_settings: None,
        },
    )
}

/// An unreviewed push deletes instances, with `--replace-studio` also newer
/// Team Create work; say so before it happens.
fn announce_unreviewed_deletions(args: &PushEditorChangesArgs, changes: &EditorChangeSet) {
    if !args.no_review || args.upsert_instances_only {
        return;
    }
    let deletions = changes
        .instance_changes
        .iter()
        .filter(|change| change.mode == "deleteInstances")
        .map(|change| change.instances.len())
        .sum::<usize>();
    let reconciled = changes
        .instance_changes
        .iter()
        .filter(|change| change.allow_deletes && change.mode != "deleteInstances")
        .map(|change| change.service.as_str())
        .collect::<BTreeSet<_>>();
    let (gone, keep) = if args.replace_studio {
        (
            "Studio has and the files do not",
            "leave out --replace-studio",
        )
    } else {
        ("removed from the files", "pass -u")
    };
    if deletions > 0 {
        log_global(
            3,
            format_args!(
                "[renium] push deletes {deletions} instance(s) {gone}, without review; {keep} to keep them"
            ),
        );
    }
    if !reconciled.is_empty() {
        log_global(
            3,
            format_args!(
                "[renium] push reconciles {} without review and deletes every instance {gone}; {keep} to keep them",
                reconciled.into_iter().collect::<Vec<_>>().join(", ")
            ),
        );
    }
}

/// `ps --verify`: compares the selected script sources with what Studio holds
/// and reports the differences; nothing is pushed.
fn verify_editor_sources_only(
    bridge: &BridgeServer,
    changes: &EditorChangeSet,
) -> Result<serde_json::Map<String, Value>> {
    let verification = verify_editor_source_changes(bridge, changes, None)?;
    let mut summary = serde_json::Map::new();
    summary.insert(
        "ok".to_string(),
        Value::Bool(verification.failed.is_empty()),
    );
    summary.insert("verifyOnly".to_string(), Value::Bool(true));
    summary.insert(
        "sourceVerification".to_string(),
        json!("plugin ScriptDocument/source batch"),
    );
    summary.insert("pushed".to_string(), Value::Bool(false));
    summary.insert(
        "sourceVerified".to_string(),
        json!(verification.verified as u64),
    );
    summary.insert(
        "sourceVerifyFailed".to_string(),
        json!(verification.failed.len() as u64),
    );
    if !verification.failed.is_empty() {
        summary.insert(
            "sourceVerifyErrors".to_string(),
            Value::Array(
                verification
                    .failed
                    .iter()
                    .map(|error| Value::String(error.clone()))
                    .collect(),
            ),
        );
    }
    Ok(summary)
}

fn validate_source_verification_selection(
    args: &PushEditorChangesArgs,
    changes: &EditorChangeSet,
) -> Result<()> {
    if !(args.verify_sources || args.verify) || !changes.source_changes.is_empty() {
        return Ok(());
    }
    let selected_paths = expand_editor_changed_paths(args)?;
    let selected_scripts = selected_paths.iter().any(|path| {
        matches!(
            path.extension().and_then(|value| value.to_str()),
            Some("lua" | "luau")
        )
    });
    let empty_selection = !selected_paths.is_empty()
        && changes.instance_changes.is_empty()
        && changes.property_changes.is_empty();
    if selected_scripts || empty_selection {
        bail!(
            "None of the requested scripts matched the selected project; no sources were pushed or verified. Check the paths and --place target"
        );
    }
    Ok(())
}

pub(crate) fn push_reconciled_editor_changes_with_warm_bridge<F, H>(
    args: PushEditorChangesArgs,
    bridge: &BridgeServer,
    guard: Option<&StudioChangeGuard>,
    mut prepared_documents: PreparedEditorDocuments,
    amend: F,
    mut finalize_settings: H,
) -> Result<serde_json::Map<String, Value>>
where
    F: FnOnce(&mut EditorChangeSet) -> Result<()>,
    H: FnMut(&mut EditorChangeSet) -> Result<()>,
{
    let started = Instant::now();
    // Filters and interactive review require the complete edit plan. Native
    // replacement selection is internal, never inferred from a partial edit.
    let filtered = files_to_studio_filter_rules(&args.project.project_root)?.is_some();
    let complete = filtered || !args.no_review && !args.yes && !global_yes();
    // A report counts what comes in a new instance.
    let counted = !filtered && args.review_report && bridge.counts_created();
    let replaced = match (complete, counted) {
        (true, false) => std::mem::take(&mut prepared_documents.native_services),
        (true, true) => std::mem::take(&mut prepared_documents.replaced_services),
        (false, _) => HashSet::new(),
    };
    (prepared_documents.native_services).retain(|service| !replaced.contains(service));
    let mut created = Arc::default();
    if complete && !counted || !args.edited_values.is_empty() {
        created = std::mem::take(&mut prepared_documents.created);
    }
    read_documents_whole(
        &args,
        &mut prepared_documents.documents,
        &replaced,
        &created,
    )?;
    let no_selection = args.changed_paths.is_empty()
        && args.changed_paths_files.is_empty()
        && args.target_settings_ids.is_empty()
        && args.target_properties.is_empty();
    let (mut changes, projection) = if no_selection {
        (EditorChangeSet::default(), None)
    } else {
        collect_project_editor_changes_with_documents(&args, prepared_documents)?
    };
    let amended = Instant::now();
    amend(&mut changes)?;
    crate::app::profile::record("editor change set amended", amended);
    push_editor_changes_with_collected(
        args,
        bridge,
        changes,
        CollectedPushOptions {
            started,
            projection: projection.as_ref(),
            prepared_binary_import: None,
            guard,
            finalize_settings: Some(&mut finalize_settings),
        },
    )
}

/// Whether a change set creates, moves or removes an instance beside those an
/// import brings, which a rollback takes out again by themselves. An upsert
/// entry that only anchors a lookup does none of that, so values pushed to
/// instances in place need no structural rollback snapshot of the branches
/// that hold them. The values they held are then read by path before the
/// anchors are resolved, which finds the same instances only where each
/// anchor stands in Studio at the place the files give it.
pub(crate) fn changes_instances(
    changes: &[super::types::EditorInstanceChange],
    import: Option<&EditorBinaryImport>,
) -> bool {
    let in_place = |instance: &super::types::EditorInstanceDescriptor| {
        let ordinal = |ordinals: &[usize], at: usize| ordinals.get(at).copied().unwrap_or(1);
        // An identity of Studio's capture names its instance whatever the
        // order of its namesakes is by now.
        instance.anchor_only
            && instance.previous_settings_id.is_none()
            && if instance.previous_path_segments.is_empty() {
                !instance.ambiguous_siblings
            } else {
                instance.previous_path_segments == instance.path_segments
                    && (0..instance.path_segments.len()).all(|at| {
                        ordinal(&instance.previous_path_ordinals, at)
                            == ordinal(&instance.path_ordinals, at)
                    })
            }
    };
    changes.iter().any(|change| {
        change.mode != "upsertInstances"
            || change.allow_deletes
            || !change.instances.iter().all(|instance| {
                in_place(instance)
                    || import.is_some_and(|import| {
                        import.imports_path(
                            &change.service,
                            &instance.path_segments,
                            &instance.path_ordinals,
                        )
                    })
            })
    })
}

pub(crate) fn native_editor_full_push_eligible(args: &PushEditorChangesArgs) -> Result<bool> {
    if !args.changed_paths.is_empty()
        || !args.changed_paths_files.is_empty()
        || !args.target_settings_ids.is_empty()
        || !args.target_properties.is_empty()
        || args.upsert_instances_only
        || (!args.no_review && !args.yes && !global_yes())
    {
        return Ok(false);
    }
    project_pushes_stores_as_held(args)
}

/// Whether the files of a push Studio took say what Studio holds: the project
/// keeps no instances Studio alone knows, has no adapter and filters nothing
/// on the way to Studio.
pub(crate) fn project_files_say_all(args: &PushEditorChangesArgs) -> Result<bool> {
    if let Some(loaded) = config::try_load_project(None, Some(&args.project.project_root))?
        && (loaded.project.root.ignore_unknown_instances == Some(true)
            || !loaded.project.adapters.is_empty())
    {
        return Ok(false);
    }
    Ok(files_to_studio_filter_rules(&args.project.project_root)?.is_none())
}

/// Whether a push takes every instance of a store as the files hold it: the
/// files say all (`project_files_say_all`) and need no temporary stage.
pub(crate) fn project_pushes_stores_as_held(args: &PushEditorChangesArgs) -> Result<bool> {
    if let Some(loaded) = config::try_load_project(None, Some(&args.project.project_root))?
        && config::project_requires_temporary_stage(&loaded)?
    {
        return Ok(false);
    }
    project_files_say_all(args)
}

fn collect_project_editor_changes_anew(
    args: &PushEditorChangesArgs,
) -> Result<(EditorChangeSet, Option<config::ProjectionStage>)> {
    collect_project_editor_changes_with_documents(args, PreparedEditorDocuments::default())
}

/// What a push of `args` sends, with every store it writes.
#[cfg(test)]
pub(crate) fn collect_project_editor_changes(
    args: &PushEditorChangesArgs,
) -> Result<(EditorChangeSet, Option<config::ProjectionStage>)> {
    let (mut changes, projection) = collect_project_editor_changes_anew(args)?;
    write_pushed_services(&mut changes, projection.as_ref(), &args.lost_stores)?;
    Ok((changes, projection))
}

/// A store with fewer bytes is read whole for a push of chosen instances:
/// its document is small and stays cached.
const TARGETED_STORE_MIN_BYTES: usize = if cfg!(test) { 1 } else { 256 * 1024 };

/// As many new instances below the pushed ones are left in the store file to
/// the import that brings them; fewer are read with the others.
const LEFT_NEW_ROWS_MIN: usize = if cfg!(test) { 1 } else { 1024 };

/// That import converts the whole store, so the new ones are at least one in
/// this many of its instances.
const LEFT_NEW_ROWS_SHARE: usize = if cfg!(test) { usize::MAX } else { 8 };

/// The stores a push of chosen instances names, each read for those
/// instances and for what the collection reads beside them: what stands
/// under them where the push takes it along, their ancestors, the namesakes
/// that tell each of these from its siblings, and the roots. Every other
/// instance of such a document stands unread (`held::stand_unchanged`), so
/// the cost of the push follows what it pushes and not the store it is in.
/// What stands below those the last sync did not have is left in the file, as
/// it is by a push of the whole project (`PreparedEditorDocuments::created`).
/// Empty where the collection may read past those instances; it then reads
/// each store whole.
fn documents_of_targets(args: &PushEditorChangesArgs) -> Result<PreparedEditorDocuments> {
    let whole = PreparedEditorDocuments::default;
    if args.target_settings_ids.is_empty()
        || args.targets_extend_paths
        || args.changed_paths.is_empty()
        || !args.changed_paths_files.is_empty()
        || files_to_studio_filter_rules(&args.project.project_root)?.is_some()
    {
        return Ok(whole());
    }
    let (project_root, src_root) = editor_project_roots(args)?;
    let mut prepared = whole();
    // The files of all scripts are named to find the one of a pushed script.
    let (scripts, stores) = (args.changed_paths.iter())
        .partition::<Vec<_>, _>(|path| crate::cli::syntax::is_luau_source(path));
    for path in stores {
        let path = canonical_editor_changed_path(&project_root, path);
        // A folder beside the store is read with its instance.
        let names_a_store = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(crate::system::files::is_service_settings_file_name);
        let Some(service) = service_from_changed_path(&src_root, &path).filter(|_| names_a_store)
        else {
            return Ok(whole());
        };
        let Ok(bytes) = read_own(&service_settings_path(&src_root.join(&service))) else {
            return Ok(whole());
        };
        if bytes.len() < TARGETED_STORE_MIN_BYTES {
            continue;
        }
        let ids = (args.target_settings_ids.iter())
            .map(String::as_str)
            .collect::<HashSet<_>>();
        let chosen = |instance: &crate::settings::bytecode::SettingsBytecodeInstance| {
            ids.contains(instance.settings_id.as_str())
                || !scripts.is_empty() && is_lua_source_class(&instance.class_name)
        };
        let last = (args.pair_state.as_ref())
            .filter(|_| !args.exact_target_ids && args.edited_values.is_empty());
        let synced = || {
            let last = &last?.state;
            let store = crate::automation::reconcile::last_synced_store(last, &service)?;
            SettingsBytecode::decode_structure(&store).ok()
        };
        let Ok(Some((document, new))) =
            document_of_targets(&bytes, chosen, args.exact_target_ids, synced)
        else {
            return Ok(whole());
        };
        if !new.is_empty() {
            Arc::make_mut(&mut prepared.created).insert(service.clone(), new);
        }
        prepared.documents.insert(service, Arc::new(document));
    }
    Ok(prepared)
}

/// The stores `ps --verify` reads, each for its scripts and what tells them
/// from their siblings: the sources alone are compared. A store that cannot
/// be read so is read whole, and so is every store where the collection may
/// read past its scripts.
fn documents_of_scripts(args: &PushEditorChangesArgs) -> Result<PreparedEditorDocuments> {
    let mut prepared = PreparedEditorDocuments::default();
    if files_to_studio_filter_rules(&args.project.project_root)?.is_some() {
        return Ok(prepared);
    }
    let (project_root, src_root) = editor_project_roots(args)?;
    let mut paths = expand_editor_changed_paths(args)?;
    if paths.is_empty() {
        paths = collect_editor_full_paths(&src_root)?;
    }
    for path in paths {
        let path = canonical_editor_changed_path(&project_root, &path);
        let names_a_store = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(crate::system::files::is_service_settings_file_name);
        let Some(service) = service_from_changed_path(&src_root, &path).filter(|_| names_a_store)
        else {
            continue;
        };
        let Ok(bytes) = read_own(&service_settings_path(&src_root.join(&service))) else {
            continue;
        };
        if bytes.len() < TARGETED_STORE_MIN_BYTES {
            continue;
        }
        let scripts = |instance: &crate::settings::bytecode::SettingsBytecodeInstance| {
            is_lua_source_class(&instance.class_name)
        };
        if let Ok(Some((document, _))) = document_of_targets(&bytes, scripts, true, || None) {
            prepared.documents.insert(service, Arc::new(document));
        }
    }
    Ok(prepared)
}

/// The changes whose sources `ps --verify` compares with Studio's.
fn collect_verified_editor_changes(
    args: &PushEditorChangesArgs,
) -> Result<(EditorChangeSet, Option<config::ProjectionStage>)> {
    let prepared = documents_of_scripts(args)?;
    if !prepared.documents.is_empty()
        && let Ok(collected) = collect_project_editor_changes_with_documents(args, prepared)
    {
        return Ok(collected);
    }
    collect_project_editor_changes_anew(args)
}

/// One store read for the instances `chosen` (see `documents_of_targets`), and
/// the ids of those the store `synced` last does not have, where what stands
/// below them is left in the file. `None` where the store holds none of them,
/// where they are all it holds, and for a store of an older version.
pub(crate) fn document_of_targets(
    bytes: &[u8],
    chosen: impl Fn(&crate::settings::bytecode::SettingsBytecodeInstance) -> bool + Sync,
    exact: bool,
    synced: impl FnOnce() -> Option<SettingsBytecode>,
) -> Result<Option<(SettingsBytecode, HashSet<String>)>> {
    use crate::settings::bytecode::blocks::RowReader;

    let (mut document, mut stored) = RowReader::decode(bytes)?;
    let count = document.instances.len();
    let mut read = (document.instances.par_iter().map(&chosen)).collect::<Vec<_>>();
    if !read.contains(&true) {
        return Ok(None);
    }
    let parents = (document.instances.par_iter())
        .map(|instance| instance.parent_index.filter(|at| *at < count))
        .collect::<Vec<_>>();
    if !exact {
        // What stands under a chosen instance goes with it. A store can hold
        // a parent after its child, so the pass repeats until nothing joins.
        loop {
            let mut joined = false;
            for index in 0..count {
                if !read[index] && parents[index].is_some_and(|at| read[at]) {
                    read[index] = true;
                    joined = true;
                }
            }
            if !joined {
                break;
            }
        }
    }
    let mut new = HashSet::new();
    let below = |index: &usize| read[*index] && !chosen(&document.instances[*index]);
    if (0..count).filter(below).count() >= LEFT_NEW_ROWS_MIN.max(count / LEFT_NEW_ROWS_SHARE)
        && let Some(synced) = synced()
    {
        let synced = (synced.instances.iter())
            .map(|instance| instance.settings_id.as_str())
            .collect::<HashSet<_>>();
        new = (document.instances.iter().zip(&read))
            .filter(|(instance, read)| **read && !synced.contains(instance.settings_id.as_str()))
            .map(|(instance, _)| instance.settings_id.clone())
            .collect();
        let below = below_new_roots(&document, |id| new.contains(id));
        for (instance, (read, below)) in document.instances.iter().zip(read.iter_mut().zip(below)) {
            let class = instance.class_name.as_str();
            *read &= !below || is_lua_source_class(class) || class == "PackageLink";
        }
    }
    // A request names an instance by its path, so each one on that path.
    for index in (0..count).filter(|&index| read[index]).collect::<Vec<_>>() {
        let mut at = parents[index];
        let mut steps = 0;
        while let Some(ancestor) = at.filter(|ancestor| !read[*ancestor]) {
            read[ancestor] = true;
            at = parents[ancestor];
            steps += 1;
            if steps > count {
                break;
            }
        }
    }
    (document.instances.par_iter().zip(&mut read))
        .for_each(|(instance, read)| *read |= instance.parent_index.is_none());
    // An instance on a path is told from its namesakes by what each holds.
    let namesakes = (0..count)
        .filter(|&index| read[index])
        .map(|index| {
            let instance = &document.instances[index];
            (instance.parent_index, instance.name.as_str())
        })
        .collect::<HashSet<_>>();
    let rows = (document.instances.par_iter().enumerate())
        .filter(|(_, instance)| {
            namesakes.contains(&(instance.parent_index, instance.name.as_str()))
        })
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    drop(namesakes);
    if rows.len() == count {
        return Ok(None);
    }
    (document.instances.par_iter_mut())
        .for_each(|instance| crate::settings::held::stand_unchanged(&mut instance.properties));
    stored.fill(&mut document, &rows)?;
    Ok(Some((document, new)))
}

/// Whether a collection read an unread instance of a document for its
/// values: what it sends would then carry that instance's mark.
fn changes_name_an_unread_instance(changes: &EditorChangeSet) -> bool {
    [
        serde_json::to_value(&changes.property_changes),
        serde_json::to_value(&changes.instance_changes),
        serde_json::to_value(&changes.deferred_native_rows),
    ]
    .iter()
    .any(|value| {
        value
            .as_ref()
            .map_or(true, crate::settings::held::names_unchanged)
    })
}

/// The changes of a push, with the stores a push of chosen instances names
/// read for those instances alone where that reads all the collection uses.
fn collect_pushed_editor_changes(
    args: &PushEditorChangesArgs,
) -> Result<(EditorChangeSet, Option<config::ProjectionStage>)> {
    let prepared = documents_of_targets(args)?;
    if prepared.documents.is_empty() {
        return collect_project_editor_changes_anew(args);
    }
    let collected = collect_project_editor_changes_with_documents(args, prepared);
    match collected {
        Ok((changes, projection)) if !changes_name_an_unread_instance(&changes) => {
            Ok((changes, projection))
        }
        // Whatever the stores read whole say, an error included.
        _ => collect_project_editor_changes_anew(args),
    }
}

fn collect_project_editor_changes_with_documents(
    args: &PushEditorChangesArgs,
    mut prepared_documents: PreparedEditorDocuments,
) -> Result<(EditorChangeSet, Option<config::ProjectionStage>)> {
    let phase_started = Instant::now();
    let Some(loaded) = config::try_load_project(None, Some(&args.project.project_root))? else {
        return Ok((collect_editor_changes(args)?, None));
    };
    log_editor_collection_timing("project load", phase_started);
    let phase_started = Instant::now();
    let authored = args
        .link_project_root
        .as_deref()
        .map(|root| config::try_load_project(None, Some(root)))
        .transpose()?
        .flatten();
    let linked = authored.as_ref().unwrap_or(&loaded);
    let link_enforcement = if args.override_packages {
        LinkEnforcement::default()
    } else {
        build_link_enforcement(&linked.root, &linked.project.source_root, None)?
    };
    log_editor_collection_timing("link enforcement", phase_started);
    let mut changed_paths = expand_editor_changed_paths(args)?;
    let full_selection = changed_paths.is_empty();
    if full_selection {
        changed_paths = collect_editor_full_paths(&loaded.root.join(&loaded.project.source_root))?;
    }
    let changed_paths =
        apply_link_enforcement_to_changed_paths(&loaded.root, &link_enforcement, changed_paths)?;
    let mut changed_sources = changed_paths
        .iter()
        .map(|path| absolutize_under(&loaded.root, path))
        .collect::<Vec<_>>();
    if full_selection {
        changed_sources.extend(loaded.own_files());
    }
    changed_sources.sort();
    changed_sources.dedup();
    let phase_started = Instant::now();
    // A planned push reads a copy of the project that no other push sees.
    let projection = match &args.link_project_root {
        Some(authored) => config::stage_pushed(&loaded, authored, || match full_selection {
            true => Ok(None),
            false => config::services_of_sources(&loaded, &changed_sources),
        })?,
        None => config::stage_project_cached(&loaded, &changed_sources)?,
    };
    log_editor_collection_timing("projection", phase_started);
    if !projection.is_temporary() {
        let (project_root, src_root) = editor_project_roots(args)?;
        let phase_started = Instant::now();
        let changes = collect_editor_changes_with_link_enforcement_and_documents(
            args,
            &project_root,
            &src_root,
            &link_enforcement,
            &mut prepared_documents,
        )?;
        log_editor_collection_timing("changes", phase_started);
        return Ok((changes, Some(projection)));
    }
    let mut staged_scripts = Vec::new();
    let mut projected_instance_paths = Vec::new();
    let mut projected_whole_instance_paths = Vec::new();
    let mut projected_paths = if full_selection {
        collect_editor_full_paths(projection.root())?
    } else {
        let mut paths = Vec::new();
        let naming = config::project_script_naming(&loaded.project);
        // A store named in the push carries its whole service, and with it
        // every folder and file of that service named beside it.
        let mut whole_services = HashSet::new();
        // A planned push names what differs, and a store with the instances
        // it sends of it.
        let planned = args.link_project_root.is_some();
        let mut places = config::StagedPlaces::of(&loaded)?;
        for changed_path in changed_paths.iter().filter(|_| !planned) {
            if changed_path.extension().is_some_and(|ext| ext == "renium") {
                let absolute = absolutize_under(&loaded.root, changed_path);
                whole_services.extend(
                    (places.of_source(&absolute)?.iter())
                        .filter_map(|relative| staged_service(relative)),
                );
            }
        }
        let folders =
            named_push_folders(&loaded, &changed_paths, projection.root(), &whole_services)?;
        paths.extend(folders.staged.iter().cloned());
        let mut instance_paths = Vec::new();
        let mut whole_instance_paths = Vec::new();
        for changed_path in changed_paths {
            let absolute = absolutize_under(&loaded.root, &changed_path);
            let source_file = !absolute.is_dir()
                && absolute
                    .file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| infer_source_script(name, &naming))
                    .is_some();
            let mut mapped = config::project_source_to_staged_paths(
                &loaded,
                &mut places,
                &absolute,
                projection.root(),
            )?;
            let produced = if source_file || folders.cover(&absolute) {
                Some(NamedFileInstances::default())
            } else {
                let store = absolute.extension().is_some_and(|ext| ext == "renium");
                named_file_instances(&loaded, &projection, &absolute, &whole_services)?
                    .or_else(|| (planned && !store).then(NamedFileInstances::default))
            };
            if let Some(produced) = produced {
                mapped.retain(|path| {
                    !path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(is_service_settings_file_name)
                });
                if produced.whole {
                    whole_instance_paths.extend(produced.staged.iter().cloned());
                }
                instance_paths.extend(produced.staged);
            }
            if source_file {
                let source = |path: &PathBuf| (path.clone(), absolute.clone());
                staged_scripts.extend(mapped.iter().map(source));
            }
            paths.extend(mapped);
        }
        paths.extend(instance_paths.iter().cloned());
        projected_instance_paths = instance_paths;
        projected_whole_instance_paths = whole_instance_paths;
        paths
    };
    projected_paths.sort();
    projected_paths.dedup();
    if projected_paths.is_empty() {
        return Ok((EditorChangeSet::default(), Some(projection)));
    }
    let mut projected_args = args.clone();
    projected_args.project.project_root = projection.root().to_path_buf();
    projected_args.project.src_root = PathBuf::from(".");
    projected_args.changed_paths = projected_paths;
    projected_args.changed_paths_files.clear();
    projected_args.link_cache_dir = None;
    let (documents, created) = documents_of_copies(&loaded, &projection, prepared_documents);
    let (project_root, src_root) = editor_project_roots(&projected_args)?;
    let mut changes = collect_editor_changes_with_link_enforcement_and_documents(
        &projected_args,
        &project_root,
        &src_root,
        &link_enforcement,
        &mut PreparedEditorDocuments {
            instance_paths: projected_instance_paths
                .iter()
                .map(|path| path_key(&canonical_editor_changed_path(&project_root, path)))
                .collect(),
            whole_instance_paths: projected_whole_instance_paths
                .iter()
                .map(|path| path_key(&canonical_editor_changed_path(&project_root, path)))
                .collect(),
            adopted: projection.adopted(),
            turned: projection.turned(),
            documents,
            created,
            ..PreparedEditorDocuments::default()
        },
    )?;
    changes.staged_scripts = (staged_scripts.into_iter())
        .map(|(staged, source)| {
            let staged = canonical_editor_changed_path(&project_root, &staged);
            (path_key(&staged), source)
        })
        .collect();
    let phase_started = Instant::now();
    // The staged stores are written as the push leaves them, for the import
    // that reads them; the project gets what each of its stores holds of that.
    let mut rewritten = BTreeMap::new();
    let mut composed = HashMap::new();
    for mut write in std::mem::take(&mut changes.settings_writes) {
        let service = write
            .path
            .strip_prefix(projection.root())
            .ok()
            .and_then(staged_service)
            .with_context(|| format!("{} is outside the staged copy", write.path.display()))?;
        rewritten.insert(service.clone(), write.store_bytes()?.to_vec());
        match config::mirrored_store(&loaded, &projection, &service) {
            Some(path) => {
                write.path = path;
                changes.settings_writes.push(write);
            }
            None => {
                composed.insert(service, write.document);
            }
        }
    }
    let pushed = (projected_args.changed_paths.iter())
        .filter_map(|path| staged_service(path.strip_prefix(projection.root()).unwrap_or(path)))
        .collect();
    changes.pushed_services = config::PushedServices::of(&loaded, &projection, composed, &pushed)?;
    config::rewrite_staged_stores(&projection, rewritten)?;
    log_editor_collection_timing("staged stores", phase_started);
    Ok((changes, Some(projection)))
}

/// The stores of the project that hold what a push changed in services that
/// the project composes.
fn stores_of_pushed(
    pushed: config::PushedServices,
    projection: Option<&config::ProjectionStage>,
    lost_stores: &[PathBuf],
) -> Result<Vec<EditorSettingsWrite>> {
    let phase_started = Instant::now();
    let projection = projection.context("The pushed services have no staged copy")?;
    let stores = config::projected_settings_writes(pushed, projection)?.into_iter();
    let stores = stores.filter(|store| !lost_stores.contains(&store.path));
    let stores = stores.map(|store| {
        EditorSettingsWrite::whole(store.path, store.staged_hash, Arc::new(store.document))
    });
    let stores = stores.collect();
    log_editor_collection_timing("stores of the project", phase_started);
    Ok(stores)
}

/// Adds the `stores_of_pushed` to what a push writes.
fn write_pushed_services(
    changes: &mut EditorChangeSet,
    projection: Option<&config::ProjectionStage>,
    lost_stores: &[PathBuf],
) -> Result<()> {
    if let Some(pushed) = changes.pushed_services.take() {
        let stores = stores_of_pushed(pushed, projection, lost_stores)?;
        changes.settings_writes.extend(stores);
    }
    Ok(())
}

/// `write_pushed_services` before the push where it makes nothing: the stores
/// may well stay as they are, and Studio can then change and commit at once.
fn write_services_that_gain_nothing(
    changes: &mut EditorChangeSet,
    projection: Option<&config::ProjectionStage>,
    lost_stores: &[PathBuf],
) -> Result<()> {
    let makes_some =
        !changes.instance_changes.is_empty() || changes.live_sources.values().any(Option::is_none);
    match makes_some {
        true => Ok(()),
        false => write_pushed_services(changes, projection, lost_stores),
    }
}

/// Of the stores read for a push, with their new instances, those that the
/// staged project has as they are. An import reads its services itself.
#[allow(clippy::type_complexity)]
fn documents_of_copies(
    loaded: &config::LoadedProject,
    projection: &config::ProjectionStage,
    prepared: PreparedEditorDocuments,
) -> (
    HashMap<String, Arc<SettingsBytecode>>,
    Arc<HashMap<String, HashSet<String>>>,
) {
    let is_copy = |service: &String| {
        let store = config::mirrored_store(loaded, projection, service)?;
        let staged = service_settings_path(&projection.root().join(service));
        Some(read_own(&store).ok()? == read_own(&staged).ok()?)
    };
    let mut documents = prepared.documents;
    documents.retain(|service, _| {
        !prepared.native_services.contains(service) && is_copy(service) == Some(true)
    });
    let mut created = prepared.created;
    if created
        .keys()
        .any(|service| !documents.contains_key(service))
    {
        Arc::make_mut(&mut created).retain(|service, _| documents.contains_key(service));
    }
    (documents, created)
}

/// The folders a push names, and the mapped sources inside them, sorted by
/// how each is pushed: as the subtree it maps to (`staged` holds those staged
/// folders), or as a whole service because it maps to one.
#[derive(Default)]
struct NamedPushFolders {
    subtrees: Vec<PathBuf>,
    services: Vec<PathBuf>,
    staged: Vec<PathBuf>,
}

impl NamedPushFolders {
    /// Whether the nearest such folder around a path is pushed as a subtree,
    /// which then carries the path's instance data.
    fn cover(&self, path: &Path) -> bool {
        let nearest = |folders: &[PathBuf]| {
            folders
                .iter()
                .filter(|folder| path.starts_with(folder))
                .map(|folder| folder.components().count())
                .max()
        };
        nearest(&self.subtrees) > nearest(&self.services)
    }
}

fn named_push_folders(
    loaded: &config::LoadedProject,
    changed_paths: &[PathBuf],
    stage_root: &Path,
    whole_services: &HashSet<String>,
) -> Result<NamedPushFolders> {
    let mut folders = NamedPushFolders::default();
    let mut mapped_sources = None;
    for changed_path in changed_paths {
        let named = absolutize_under(&loaded.root, changed_path);
        if !named.is_dir() {
            continue;
        }
        if mapped_sources.is_none() {
            mapped_sources = Some(config::project_source_roots(loaded)?);
        }
        // A mapped source inside the named folder may land in another service.
        let inner = mapped_sources
            .iter()
            .flatten()
            .filter(|source| source.is_dir() && **source != named && source.starts_with(&named))
            .cloned()
            .collect::<Vec<_>>();
        for folder in std::iter::once(named).chain(inner) {
            let staged =
                staged_folders_below_service(loaded, &folder, stage_root)?.filter(|staged| {
                    !staged.iter().any(|staged| {
                        staged
                            .strip_prefix(stage_root)
                            .ok()
                            .and_then(staged_service)
                            .is_some_and(|service| whole_services.contains(&service))
                    })
                });
            match staged {
                Some(staged) => {
                    folders.staged.extend(staged);
                    folders.subtrees.push(folder);
                }
                None => folders.services.push(folder),
            }
        }
    }
    Ok(folders)
}

/// The service a path of the staged copy lies in.
fn staged_service(relative: &Path) -> Option<String> {
    match relative.components().next()? {
        std::path::Component::Normal(service) => service.to_str().map(str::to_owned),
        _ => None,
    }
}

/// What a named file that is no script pushes: staged paths that name
/// instances, and whether the file defines those instances in full.
#[derive(Default)]
struct NamedFileInstances {
    staged: Vec<PathBuf>,
    whole: bool,
}

/// A metadata file pushes the instance it describes. The source of a sync
/// rule pushes the instance it makes, in full: what Studio holds below it and
/// the file no longer makes is removed. A file that makes no instance pushes
/// nothing. `None` leaves the file to its whole service: a store or a nested
/// project, a file of a service whose store is pushed with it, and a file
/// that describes a service itself.
fn named_file_instances(
    loaded: &config::LoadedProject,
    projection: &config::ProjectionStage,
    source: &Path,
    whole_services: &HashSet<String>,
) -> Result<Option<NamedFileInstances>> {
    let name = source
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if name.ends_with(".renium")
        || name.ends_with(".project.json")
        || name.ends_with(".project.jsonc")
    {
        return Ok(None);
    }
    if !source.is_file() {
        // What it made or gave is told by what the last sync left in it.
        let described = config::DescribedFiles::of(&loaded.root)?;
        let relative = source.strip_prefix(&loaded.root).unwrap_or(source);
        return Ok(described.holds(relative).then(NamedFileInstances::default));
    }
    let relatives = config::project_source_to_staged_relatives(loaded, source)?;
    if relatives.is_empty()
        || relatives.iter().any(|relative| {
            relative.components().count() < 2
                || staged_service(relative).is_none_or(|service| whole_services.contains(&service))
        })
    {
        return Ok(None);
    }
    let mut instances = projection.transformed_targets_for_source(source);
    let whole = !instances.is_empty();
    instances.extend(projection.described_among_others(source));
    if instances.is_empty() {
        for relative in &relatives {
            instances.extend(config::metadata_sidecar_instance(loaded, relative)?);
        }
    }
    let mut staged = Vec::new();
    for instance in instances {
        let Some((service, below)) = instance
            .split_first()
            .filter(|(_, below)| !below.is_empty())
        else {
            return Ok(None);
        };
        if whole_services.contains(service) {
            return Ok(None);
        }
        staged.push(
            below
                .iter()
                .fold(
                    projection.root().join(service),
                    |path, name| match config::name_and_row(name).1 {
                        Some(_) => path.join(name),
                        None => path.join(sanitize_name(name)),
                    },
                ),
        );
    }
    Ok(Some(NamedFileInstances { staged, whole }))
}

/// The staged folders a named source folder becomes, when each lies below a
/// service. Such a folder is pushed as the instance it maps to and what that
/// holds; a folder that maps to a service is the whole service.
fn staged_folders_below_service(
    loaded: &config::LoadedProject,
    source: &Path,
    stage_root: &Path,
) -> Result<Option<Vec<PathBuf>>> {
    if !source.is_dir() {
        return Ok(None);
    }
    let relatives = config::project_source_to_staged_relatives(loaded, source)?;
    let folders = relatives
        .iter()
        .filter(|relative| relative.components().count() > 1)
        .map(|relative| stage_root.join(relative))
        .filter(|staged| staged.is_dir())
        .collect::<Vec<_>>();
    Ok((!folders.is_empty() && folders.len() == relatives.len()).then_some(folders))
}

fn log_editor_collection_timing(label: &str, started: Instant) {
    crate::app::profile::record(&format!("editor collection {label}"), started);
    log_global(
        5,
        format_args!(
            "[renium] editor collection {label}: {:.1}ms",
            elapsed_ms(started)
        ),
    );
}

struct OwnedEditorFilterCandidate {
    id: String,
    path: String,
    name: String,
    class_name: String,
    tags: BTreeSet<String>,
    attributes: BTreeSet<String>,
    properties: BTreeSet<String>,
}

struct EditorFilterCandidateIndex {
    candidates: Vec<OwnedEditorFilterCandidate>,
    by_id: HashMap<(String, String), usize>,
    by_path: HashMap<String, usize>,
}

impl OwnedEditorFilterCandidate {
    fn filter_candidate(&self) -> config::FilterCandidate<'_> {
        config::FilterCandidate {
            id: &self.id,
            path: &self.path,
            name: &self.name,
            class: &self.class_name,
            tags: &self.tags,
            attributes: &self.attributes,
            properties: &self.properties,
        }
    }

    fn allows_instance(&self, rules: &[config::FilterRule]) -> Result<bool> {
        config::filter_allows_instance(
            rules,
            config::FilterDirection::FilesToStudio,
            &self.filter_candidate(),
        )
    }

    fn allows_property(&self, rules: &[config::FilterRule], property: &str) -> Result<bool> {
        config::filter_allows_property(
            rules,
            config::FilterDirection::FilesToStudio,
            &self.filter_candidate(),
            property,
        )
    }

    fn allows_attribute(&self, rules: &[config::FilterRule], attribute: &str) -> Result<bool> {
        config::filter_allows_attribute(
            rules,
            config::FilterDirection::FilesToStudio,
            &self.filter_candidate(),
            attribute,
        )
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EditorFilterCandidatePage {
    items: Vec<EditorFilterCandidateRow>,
    next_index: Option<usize>,
    snapshot_id: Option<String>,
    /// Studio's own setting that keeps instances the files do not know.
    #[serde(default)]
    keep_unknowns: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EditorFilterCandidateRow {
    pub(crate) path_segments: Vec<String>,
    path_ordinals: Vec<usize>,
    name: String,
    class_name: String,
    #[serde(default)]
    settings_id: String,
    tags: Vec<String>,
    attributes: Vec<String>,
}

fn editor_filter_path_key(path_segments: &[String], path_ordinals: &[usize]) -> String {
    serde_json::to_string(&(path_segments, path_ordinals))
        .expect("instance paths are JSON-serializable")
}

fn canonical_filter_settings_id(
    projection: Option<&config::ProjectionStage>,
    service: &str,
    settings_id: &str,
) -> String {
    projection
        .and_then(|stage| stage.canonical_identity(service, settings_id))
        .map_or_else(
            || settings_id.to_string(),
            |(_, canonical_id)| canonical_id.to_string(),
        )
}

pub(crate) fn files_to_studio_filter_rules(
    project_root: &Path,
) -> Result<Option<Vec<config::FilterRule>>> {
    let Some(loaded) = config::try_load_project(None, Some(project_root))? else {
        return Ok(None);
    };
    if loaded.root != project_root {
        return Ok(None);
    }
    let rules = config::compiled_files_to_studio_filters(&loaded)?;
    Ok((!rules.is_empty()).then_some(rules))
}

fn files_to_studio_ignore_unknown_targets(
    project_root: &Path,
    reconciled_services: &BTreeSet<String>,
) -> Result<HashMap<String, Vec<Vec<String>>>> {
    let Some(loaded) = config::try_load_project(None, Some(project_root))? else {
        return Ok(HashMap::new());
    };
    if loaded.root != project_root {
        return Ok(HashMap::new());
    }
    let mut output = HashMap::<String, Vec<Vec<String>>>::new();
    for target in
        config::compiled_files_to_studio_ignore_unknown_targets(&loaded, reconciled_services)?
    {
        if let Some(service) = target.first() {
            output.entry(service.clone()).or_default().push(target);
        }
    }
    for targets in output.values_mut() {
        targets.sort();
        targets.dedup();
    }
    Ok(output)
}

fn sort_editor_preserves(preserves: &mut Vec<EditorPreserveDescriptor>) {
    preserves.sort_by(|left, right| {
        (&left.path_segments, &left.path_ordinals)
            .cmp(&(&right.path_segments, &right.path_ordinals))
    });
    preserves.dedup_by(|left, right| {
        left.path_segments == right.path_segments && left.path_ordinals == right.path_ordinals
    });
}

fn attach_ignore_unknown_preserves(
    args: &PushEditorChangesArgs,
    bridge: &BridgeServer,
    changes: &mut EditorChangeSet,
    projection: Option<&config::ProjectionStage>,
) -> Result<()> {
    let reconciled_services = changes
        .instance_changes
        .iter()
        .filter(|change| change.mode == "reconcileService" && change.allow_deletes)
        .map(|change| change.service.clone())
        .collect::<BTreeSet<_>>();
    if reconciled_services.is_empty() {
        return Ok(());
    }
    let targets =
        files_to_studio_ignore_unknown_targets(&args.project.project_root, &reconciled_services)?;
    if targets.is_empty() {
        return Ok(());
    }
    let desired = build_editor_filter_candidates(args, changes, projection)?;
    for change in &mut changes.instance_changes {
        if change.mode != "reconcileService" || !change.allow_deletes {
            continue;
        }
        let Some(service_targets) = targets.get(&change.service) else {
            continue;
        };
        let mut start_index = 1usize;
        let mut snapshot_id = None;
        let mut preserves = change.preserve_instances.clone();
        loop {
            let page: EditorFilterCandidatePage = serde_json::from_value(bridge.call(
                "getEditorFilterCandidates",
                json!({
                    "service": &change.service,
                    "startIndex": start_index,
                    "maxCount": 500,
                    "snapshotId": snapshot_id,
                    "includeSettingsIds": true,
                }),
            )?)
            .context("Studio returned invalid ignore-unknown candidates")?;
            if snapshot_id.is_none() {
                snapshot_id.clone_from(&page.snapshot_id);
            }
            for row in page.items {
                if !service_targets
                    .iter()
                    .any(|target| row.path_segments.starts_with(target))
                {
                    continue;
                }
                let known = desired.by_id.contains_key(&(
                    change.service.clone(),
                    canonical_filter_settings_id(projection, &change.service, &row.settings_id),
                )) || desired.by_path.contains_key(&editor_filter_path_key(
                    &row.path_segments,
                    &row.path_ordinals,
                )) || desired
                    .by_path
                    .contains_key(&editor_filter_path_key(&row.path_segments, &[]));
                if !known {
                    preserves.push(EditorPreserveDescriptor {
                        path_segments: row.path_segments.clone(),
                        path_ordinals: row.path_ordinals.clone(),
                    });
                }
            }
            let Some(next_index) = page.next_index else {
                break;
            };
            if next_index <= start_index {
                bail!("Studio ignore-unknown cursor did not advance");
            }
            start_index = next_index;
        }
        sort_editor_preserves(&mut preserves);
        change.preserve_instances = preserves;
    }
    Ok(())
}

/// Whether one instance path lies below another, sibling ordinals included;
/// an ordinal that is not written is the first sibling.
fn instance_path_is_below(
    segments: &[String],
    ordinals: &[usize],
    root_segments: &[String],
    root_ordinals: &[usize],
) -> bool {
    segments.len() > root_segments.len()
        && segments.starts_with(root_segments)
        && (0..root_segments.len()).all(|index| {
            ordinals.get(index).copied().unwrap_or(1)
                == root_ordinals.get(index).copied().unwrap_or(1)
        })
}

/// Every instance Studio holds in a service, and whether Studio is set to
/// keep the ones the files do not know.
pub(crate) fn studio_service_instances(
    bridge: &BridgeServer,
    service: &str,
) -> Result<(Vec<EditorFilterCandidateRow>, bool)> {
    let mut rows = Vec::new();
    let mut keep_unknowns = false;
    let mut start_index = 1usize;
    let mut snapshot_id = None;
    loop {
        let page: EditorFilterCandidatePage = serde_json::from_value(bridge.call(
            "getEditorFilterCandidates",
            json!({
                "service": service,
                "startIndex": start_index,
                "maxCount": 500,
                "snapshotId": snapshot_id,
                "includeSettingsIds": true,
            }),
        )?)
        .context("Studio returned invalid instance candidates")?;
        if snapshot_id.is_none() {
            snapshot_id.clone_from(&page.snapshot_id);
        }
        keep_unknowns |= page.keep_unknowns;
        rows.extend(page.items);
        let Some(next_index) = page.next_index else {
            return Ok((rows, keep_unknowns));
        };
        if next_index <= start_index {
            bail!("Studio instance candidate cursor did not advance");
        }
        start_index = next_index;
    }
}

/// Finds what Studio holds below each instance a file defines in full and
/// the files do not make, and removes it ahead of the push. The push itself
/// only creates and updates, so the rest of the service is left alone.
///
/// A removal has to be certain. An instance stays when the files hold any
/// instance by its path of names, since same-named siblings are told apart
/// by position alone; when its whole instance cannot be told apart in Studio
/// by name and class; and wherever the project or Studio keeps unknown
/// instances.
fn attach_whole_instance_removals(
    args: &PushEditorChangesArgs,
    bridge: &BridgeServer,
    changes: &mut EditorChangeSet,
    projection: Option<&config::ProjectionStage>,
) -> Result<()> {
    let whole_instances = std::mem::take(&mut changes.whole_instances);
    if whole_instances.is_empty() || args.upsert_instances_only {
        return Ok(());
    }
    let desired = build_editor_filter_candidates(args, changes, projection)?;
    let mut desired_names = HashSet::new();
    for key in desired.by_path.keys() {
        if let Ok((segments, _)) = serde_json::from_str::<(Vec<String>, Vec<usize>)>(key) {
            desired_names.insert(segments);
        }
    }
    let mut roots_by_service: BTreeMap<String, Vec<EditorInstancePath>> = BTreeMap::new();
    for (service, root) in whole_instances {
        roots_by_service.entry(service).or_default().push(root);
    }
    let kept_targets = files_to_studio_ignore_unknown_targets(
        &args.project.project_root,
        &roots_by_service.keys().cloned().collect(),
    )?;
    let mut removals = Vec::new();
    for (service, roots) in roots_by_service {
        let (rows, keep_unknowns) = studio_service_instances(bridge, &service)?;
        if keep_unknowns {
            continue;
        }
        let kept = kept_targets.get(&service).map_or(&[][..], Vec::as_slice);
        // A whole instance is looked for where the files place it. It counts
        // only when Studio holds one instance by that path of names and that
        // one has the class the file gives it.
        let roots = roots
            .into_iter()
            .filter(|root| {
                let mut named = rows
                    .iter()
                    .filter(|row| row.path_segments == root.path_segments);
                let class = desired
                    .by_path
                    .get(&editor_filter_path_key(
                        &root.path_segments,
                        &root.path_ordinals,
                    ))
                    .map(|index| desired.candidates[*index].class_name.as_str());
                matches!(
                    (named.next(), named.next()),
                    (Some(only), None) if class == Some(only.class_name.as_str())
                )
            })
            .collect::<Vec<_>>();
        let unknown = rows
            .iter()
            .filter(|row| {
                row.class_name != "PackageLink"
                    && roots.iter().any(|root| {
                        instance_path_is_below(
                            &row.path_segments,
                            &row.path_ordinals,
                            &root.path_segments,
                            &root.path_ordinals,
                        )
                    })
                    && !kept
                        .iter()
                        .any(|target| row.path_segments.starts_with(target))
                    && !desired_names.contains(&row.path_segments)
                    && !desired.by_id.contains_key(&(
                        service.clone(),
                        canonical_filter_settings_id(projection, &service, &row.settings_id),
                    ))
            })
            .collect::<Vec<_>>();
        // An instance below one that is removed goes with it.
        let instances = unknown
            .iter()
            .filter(|row| {
                !unknown.iter().any(|above| {
                    instance_path_is_below(
                        &row.path_segments,
                        &row.path_ordinals,
                        &above.path_segments,
                        &above.path_ordinals,
                    )
                })
            })
            .map(|row| EditorInstanceDescriptor {
                // Studio's own identity for the instance outranks its path;
                // one Studio gave no identity is named by its path.
                settings_id: if row.settings_id.is_empty() {
                    format!(
                        "studio:{}",
                        editor_filter_path_key(&row.path_segments, &row.path_ordinals)
                    )
                } else {
                    row.settings_id.clone()
                },
                path_segments: row.path_segments.clone(),
                path_ordinals: row.path_ordinals.clone(),
                previous_settings_id: (!row.settings_id.is_empty())
                    .then(|| row.settings_id.clone()),
                ..EditorInstanceDescriptor::default()
            })
            .collect::<Vec<_>>();
        if !instances.is_empty() {
            removals.push(EditorInstanceChange {
                mode: "deleteInstances".to_string(),
                service,
                allow_deletes: false,
                instances,
                preserve_instances: Vec::new(),
            });
        }
    }
    changes.instance_changes.splice(0..0, removals);
    Ok(())
}

fn editor_change_services(changes: &EditorChangeSet) -> BTreeSet<String> {
    changes
        .services()
        .chain(
            changes
                .history_entries
                .iter()
                .map(|entry| entry.service.as_str()),
        )
        .map(str::to_string)
        .collect()
}

fn build_editor_filter_candidates(
    args: &PushEditorChangesArgs,
    changes: &EditorChangeSet,
    projection: Option<&config::ProjectionStage>,
) -> Result<EditorFilterCandidateIndex> {
    let src_root = projection.filter(|stage| stage.is_temporary()).map_or_else(
        || args.project.project_root.join(&args.project.src_root),
        |stage| stage.root().to_path_buf(),
    );
    let document_overrides = changes
        .settings_writes
        .iter()
        .filter_map(|write| {
            // Temporary projections already contain the updated full-service
            // document; published writes may be only a mapped subtree.
            if projection.is_some_and(config::ProjectionStage::is_temporary) {
                return None;
            }
            let service = service_from_changed_path(&src_root, &write.path)?;
            Some((service, &*write.document))
        })
        .collect::<HashMap<_, _>>();
    let mut candidates = Vec::new();
    let mut by_id = HashMap::new();
    let mut by_path = HashMap::new();
    let mut ambiguous_paths = HashSet::new();
    let services = editor_change_services(changes);
    for service in services {
        let stored;
        let document = if let Some(document) = document_overrides.get(&service) {
            *document
        } else {
            stored = read_editor_service_settings(&src_root, &service)?;
            let Some(document) = stored.as_ref() else {
                continue;
            };
            document
        };
        let paths = build_editor_instance_paths(document, &service);
        for (index, instance) in document.instances.iter().enumerate() {
            let Some(path) = paths.get(index).and_then(Option::as_ref) else {
                continue;
            };
            let candidate_index = candidates.len();
            let canonical_id =
                canonical_filter_settings_id(projection, &service, &instance.settings_id);
            let fields =
                config::filter_candidate_fields(&instance.properties, &instance.attributes);
            candidates.push(OwnedEditorFilterCandidate {
                id: canonical_id.clone(),
                path: config::filter_path_segments(&path.path_segments),
                name: instance.name.clone(),
                class_name: instance.class_name.clone(),
                tags: fields.tags,
                attributes: fields.attributes,
                properties: fields.properties,
            });
            by_id.insert((service.clone(), canonical_id), candidate_index);
            by_path.insert(
                editor_filter_path_key(&path.path_segments, &path.path_ordinals),
                candidate_index,
            );
            let path_only_key = editor_filter_path_key(&path.path_segments, &[]);
            if !ambiguous_paths.contains(&path_only_key)
                && by_path
                    .insert(path_only_key.clone(), candidate_index)
                    .is_some()
            {
                by_path.remove(&path_only_key);
                ambiguous_paths.insert(path_only_key);
            }
        }
    }
    Ok(EditorFilterCandidateIndex {
        candidates,
        by_id,
        by_path,
    })
}

fn editor_change_filter_candidate<'a>(
    index: &'a EditorFilterCandidateIndex,
    projection: Option<&config::ProjectionStage>,
    service: &str,
    settings_id: Option<&str>,
    path_segments: &[String],
    path_ordinals: &[usize],
) -> Option<&'a OwnedEditorFilterCandidate> {
    settings_id
        .map(|id| canonical_filter_settings_id(projection, service, id))
        .and_then(|id| index.by_id.get(&(service.to_string(), id)))
        .or_else(|| {
            index
                .by_path
                .get(&editor_filter_path_key(path_segments, path_ordinals))
        })
        .or_else(|| {
            index
                .by_path
                .get(&editor_filter_path_key(path_segments, &[]))
        })
        .and_then(|candidate| index.candidates.get(*candidate))
}

fn fallback_editor_filter_candidate(
    settings_id: Option<&str>,
    path_segments: &[String],
    class_name: &str,
    properties: &Map<String, Value>,
    attributes: &Map<String, Value>,
) -> OwnedEditorFilterCandidate {
    let fields = config::filter_candidate_fields(properties, attributes);
    OwnedEditorFilterCandidate {
        id: settings_id.unwrap_or("").to_string(),
        path: config::filter_path_segments(path_segments),
        name: path_segments.last().cloned().unwrap_or_default(),
        class_name: class_name.to_string(),
        tags: fields.tags,
        attributes: fields.attributes,
        properties: fields.properties,
    }
}

fn editor_change_filter_candidates<'a>(
    desired: &'a EditorFilterCandidateIndex,
    live: &'a EditorFilterCandidateIndex,
    projection: Option<&config::ProjectionStage>,
    service: &str,
    settings_id: Option<&str>,
    path_segments: &[String],
    path_ordinals: &[usize],
) -> (
    Option<&'a OwnedEditorFilterCandidate>,
    Option<&'a OwnedEditorFilterCandidate>,
) {
    (
        editor_change_filter_candidate(
            desired,
            projection,
            service,
            settings_id,
            path_segments,
            path_ordinals,
        ),
        editor_change_filter_candidate(
            live,
            projection,
            service,
            settings_id,
            path_segments,
            path_ordinals,
        ),
    )
}

fn attach_live_filter_preserves(
    bridge: &BridgeServer,
    rules: &[config::FilterRule],
    changes: &mut EditorChangeSet,
    projection: Option<&config::ProjectionStage>,
) -> Result<EditorFilterCandidateIndex> {
    let property_names = rules
        .iter()
        .filter_map(|rule| rule.property.as_deref())
        .map(str::to_string)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let services = editor_change_services(changes);
    let database = rbx_reflection_database::get().context("Failed to load Roblox reflection DB")?;
    let mut candidates = Vec::new();
    let mut by_id = HashMap::new();
    let mut by_path = HashMap::new();
    let mut ambiguous_paths = HashSet::new();
    for service in services {
        let mut start_index = 1usize;
        let mut snapshot_id = None;
        let mut preserves = changes
            .instance_changes
            .iter()
            .find(|change| {
                change.service == service
                    && change.mode == "reconcileService"
                    && change.allow_deletes
            })
            .map(|change| change.preserve_instances.clone())
            .unwrap_or_default();
        loop {
            let page: EditorFilterCandidatePage = serde_json::from_value(bridge.call(
                "getEditorFilterCandidates",
                json!({
                    "service": &service,
                    "startIndex": start_index,
                    "maxCount": 500,
                    "snapshotId": snapshot_id,
                    "includeSettingsIds": true,
                }),
            )?)
            .context("Studio returned invalid filter candidates")?;
            if snapshot_id.is_none() {
                snapshot_id.clone_from(&page.snapshot_id);
            }
            for row in page.items {
                let exact_key = editor_filter_path_key(&row.path_segments, &row.path_ordinals);
                let path_only_key = editor_filter_path_key(&row.path_segments, &[]);
                let properties = property_names
                    .iter()
                    .filter(|name| {
                        rbx_model_property_descriptor(database, &row.class_name, name).is_some()
                    })
                    .cloned()
                    .collect();
                let canonical_id =
                    canonical_filter_settings_id(projection, &service, &row.settings_id);
                let candidate = OwnedEditorFilterCandidate {
                    id: canonical_id.clone(),
                    path: config::filter_path_segments(&row.path_segments),
                    name: row.name.clone(),
                    class_name: row.class_name.clone(),
                    tags: row.tags.into_iter().collect(),
                    attributes: row.attributes.into_iter().collect(),
                    properties,
                };
                if !candidate.allows_instance(rules)? {
                    preserves.push(EditorPreserveDescriptor {
                        path_segments: row.path_segments,
                        path_ordinals: row.path_ordinals,
                    });
                }
                let candidate_index = candidates.len();
                if !candidate.id.is_empty() {
                    by_id.insert((service.clone(), canonical_id), candidate_index);
                }
                by_path.insert(exact_key, candidate_index);
                if !ambiguous_paths.contains(&path_only_key)
                    && by_path
                        .insert(path_only_key.clone(), candidate_index)
                        .is_some()
                {
                    by_path.remove(&path_only_key);
                    ambiguous_paths.insert(path_only_key);
                }
                candidates.push(candidate);
            }
            let Some(next_index) = page.next_index else {
                break;
            };
            if next_index <= start_index {
                bail!("Studio filter candidate cursor did not advance");
            }
            start_index = next_index;
        }
        sort_editor_preserves(&mut preserves);
        for change in &mut changes.instance_changes {
            if change.service == service
                && change.mode == "reconcileService"
                && change.allow_deletes
            {
                change.preserve_instances = preserves;
                break;
            }
        }
    }
    Ok(EditorFilterCandidateIndex {
        candidates,
        by_id,
        by_path,
    })
}

/// Leaves of `change` the values that the filters let through. Attributes that
/// only Studio has are named, as those left are no longer the whole map.
fn filter_values(
    change: &mut EditorPropertyChange,
    rules: &[config::FilterRule],
    candidate: &OwnedEditorFilterCandidate,
    current: Option<&OwnedEditorFilterCandidate>,
) -> Result<()> {
    if let Some(current) = current.filter(|_| change.attributes_complete) {
        for name in &current.attributes {
            let is_told =
                change.attributes.contains_key(name) || change.deleted_attributes.contains(name);
            if !is_told && !name.starts_with("RBX_") {
                change.deleted_attributes.push(name.clone());
            }
        }
        change.attributes_complete = false;
    }
    let sides = || std::iter::once(candidate).chain(current);
    let mut left_out = HashSet::new();
    for name in change.properties.keys().chain(&change.reset_properties) {
        for side in sides() {
            if !side.allows_property(rules, name)? {
                left_out.insert(name.clone());
            }
        }
    }
    change.properties.retain(|name, _| !left_out.contains(name));
    change
        .reset_properties
        .retain(|name| !left_out.contains(name));
    left_out.clear();
    for name in change.attributes.keys().chain(&change.deleted_attributes) {
        for side in sides() {
            if !side.allows_attribute(rules, name)? {
                left_out.insert(name.clone());
            }
        }
    }
    change.attributes_complete &= left_out.is_empty();
    change.attributes.retain(|name, _| !left_out.contains(name));
    change
        .deleted_attributes
        .retain(|name| !left_out.contains(name));
    Ok(())
}

fn apply_files_to_studio_filters(
    args: &PushEditorChangesArgs,
    bridge: &BridgeServer,
    changes: &mut EditorChangeSet,
    projection: Option<&config::ProjectionStage>,
) -> Result<()> {
    attach_ignore_unknown_preserves(args, bridge, changes, projection)?;
    attach_whole_instance_removals(args, bridge, changes, projection)?;
    let Some(rules) = files_to_studio_filter_rules(&args.project.project_root)? else {
        return Ok(());
    };
    changes.files_to_studio_filters_active = true;
    let live_index = attach_live_filter_preserves(bridge, &rules, changes, projection)?;
    let candidate_index = build_editor_filter_candidates(args, changes, projection)?;
    for change in &mut changes.instance_changes {
        let allowed = change
            .instances
            .iter()
            .map(|instance| {
                let fallback = fallback_editor_filter_candidate(
                    Some(&instance.settings_id),
                    &instance.path_segments,
                    &instance.class_name,
                    &instance.match_properties,
                    &instance.match_attributes,
                );
                let (candidate, current) = editor_change_filter_candidates(
                    &candidate_index,
                    &live_index,
                    projection,
                    &change.service,
                    Some(&instance.settings_id),
                    &instance.path_segments,
                    &instance.path_ordinals,
                );
                let candidate = candidate.unwrap_or(&fallback);
                Ok(candidate.allows_instance(&rules)?
                    && current
                        .map(|candidate| candidate.allows_instance(&rules))
                        .transpose()?
                        .unwrap_or(true))
            })
            .collect::<Result<Vec<_>>>()?;
        let allowed_paths = change
            .instances
            .iter()
            .zip(&allowed)
            .filter(|(_, allowed)| **allowed)
            .map(|(instance, _)| {
                (
                    instance.path_segments.clone(),
                    instance.path_ordinals.clone(),
                )
            })
            .collect::<Vec<_>>();
        let mut retained = Vec::with_capacity(change.instances.len());
        for (mut instance, allowed) in change.instances.drain(..).zip(allowed) {
            let needed = allowed_paths.iter().any(|(path_segments, path_ordinals)| {
                if !path_segments.starts_with(&instance.path_segments) {
                    return false;
                }
                instance.path_segments.iter().enumerate().all(|(index, _)| {
                    path_ordinals.get(index).copied().unwrap_or(1)
                        == instance.path_ordinals.get(index).copied().unwrap_or(1)
                })
            });
            if needed {
                instance.anchor_only = !allowed;
                retained.push(instance);
            }
        }
        change.instances = retained;
    }
    let mut source_changes = Vec::with_capacity(changes.source_changes.len());
    for change in changes.source_changes.drain(..) {
        let fallback = fallback_editor_filter_candidate(
            change.settings_id.as_deref(),
            &change.path_segments,
            &change.class_name,
            &Map::from_iter([("Source".to_string(), Value::Null)]),
            &Map::new(),
        );
        let (candidate, current) = editor_change_filter_candidates(
            &candidate_index,
            &live_index,
            projection,
            &change.service,
            change.settings_id.as_deref(),
            &change.path_segments,
            &change.path_ordinals,
        );
        let candidate = candidate.unwrap_or(&fallback);
        if candidate.allows_property(&rules, "Source")?
            && current
                .map(|candidate| candidate.allows_property(&rules, "Source"))
                .transpose()?
                .unwrap_or(true)
        {
            source_changes.push(change);
        }
    }
    changes.source_changes = source_changes;
    let mut property_changes = Vec::with_capacity(changes.property_changes.len());
    for mut change in changes.property_changes.drain(..) {
        let fallback = fallback_editor_filter_candidate(
            change.settings_id.as_deref(),
            &change.path_segments,
            &change.class_name,
            &change.properties,
            &change.attributes,
        );
        let (candidate, current) = editor_change_filter_candidates(
            &candidate_index,
            &live_index,
            projection,
            &change.service,
            change.settings_id.as_deref(),
            &change.path_segments,
            &change.path_ordinals,
        );
        let candidate = candidate.unwrap_or(&fallback);
        if !candidate.allows_instance(&rules)?
            || !current
                .map(|candidate| candidate.allows_instance(&rules))
                .transpose()?
                .unwrap_or(true)
        {
            continue;
        }
        filter_values(&mut change, &rules, candidate, current)?;
        if !change.properties.is_empty()
            || !change.reset_properties.is_empty()
            || !change.attributes.is_empty()
            || !change.deleted_attributes.is_empty()
        {
            property_changes.push(change);
        }
    }
    changes.property_changes = property_changes;
    let mut history_entries = Vec::with_capacity(changes.history_entries.len());
    for entry in changes.history_entries.drain(..) {
        let fallback = fallback_editor_filter_candidate(
            entry.settings_id.as_deref(),
            &entry.path_segments,
            &entry.class_name,
            &Map::new(),
            &Map::new(),
        );
        let (candidate, current) = editor_change_filter_candidates(
            &candidate_index,
            &live_index,
            projection,
            &entry.service,
            entry.settings_id.as_deref(),
            &entry.path_segments,
            &[],
        );
        let candidate = candidate.unwrap_or(&fallback);
        if candidate.allows_instance(&rules)?
            && current
                .map(|candidate| candidate.allows_instance(&rules))
                .transpose()?
                .unwrap_or(true)
        {
            history_entries.push(entry);
        }
    }
    changes.history_entries = history_entries;
    Ok(())
}

fn verify_pushed_sources(
    bridge: &BridgeServer,
    changes: &EditorChangeSet,
    transaction_id: Option<&str>,
    summary: &mut Map<String, Value>,
) -> Result<()> {
    let sent = changes.source_changes.len();
    let held = summary.remove("sourcesHeld").and_then(|held| held.as_f64());
    let mut verification = match held == Some(sent as f64) && sent > 0 {
        // Studio read each back as it wrote it.
        true => EditorSourceVerification {
            verified: sent,
            ..Default::default()
        },
        false => verify_editor_source_changes(bridge, changes, transaction_id)?,
    };
    if !verification.failed_indexes.is_empty() {
        let retry_changes = EditorChangeSet {
            source_changes: verification
                .failed_indexes
                .iter()
                .map(|index| changes.source_changes[*index].clone())
                .collect(),
            ..EditorChangeSet::default()
        };
        send_editor_change_batches(bridge, &retry_changes, None, transaction_id)?;
        verification = verify_editor_source_changes(bridge, changes, transaction_id)?;
    }
    summary.insert(
        "sourceVerified".to_string(),
        json!(verification.verified as u64),
    );
    summary.insert(
        "sourceVerifyFailed".to_string(),
        json!(verification.failed.len() as u64),
    );
    summary.insert(
        "sourceInexact".to_string(),
        json!(verification.inexact as u64),
    );
    if verification.failed.is_empty() {
        return Ok(());
    }
    summary.insert("ok".to_string(), Value::Bool(false));
    summary.insert(
        "sourceVerifyErrors".to_string(),
        Value::Array(
            verification
                .failed
                .iter()
                .map(|error| Value::String(error.clone()))
                .collect(),
        ),
    );
    Err(EditorSourceVerificationError {
        details: verification.failed,
    }
    .into())
}

struct ProtectedWritePlan {
    writes: Vec<Value>,
    apply_offline: bool,
    supplemental: usize,
}

// Saved fields with no plugin API (Lighting.Technology, ServerScriptService.LoadStringEnabled,
// Path2D.Transparency, ...) are ordinary settings a user can change in Studio,
// so the push writes them natively without an approval; whatever cannot be
// written is named in the result.
pub(crate) fn finish_committed_saved_fields(
    saved: Option<&crate::editor::types::PushSavedFields>,
    project: &Path,
    bridge: &BridgeServer,
    summary: &mut Map<String, Value>,
) {
    let Some(saved) = saved else { return };
    let receipt = summary.get("protectedOfflineApply").cloned();
    if let Err(error) =
        apply_saved_field_differences(saved, project, bridge, summary, receipt.as_ref())
    {
        let reason = format!("{error:#}");
        note_not_taken(
            summary,
            (saved.fields.iter())
                .map(|field| field.not_taken(&reason))
                .collect(),
        );
    }
    warn_unsupported_properties(summary);
}

fn apply_saved_field_differences(
    saved: &crate::editor::types::PushSavedFields,
    project: &Path,
    bridge: &BridgeServer,
    summary: &mut Map<String, Value>,
    offline_receipt: Option<&Value>,
) -> Result<()> {
    apply_saved_field_writes(
        saved,
        project,
        bridge,
        summary,
        offline_receipt,
        |runtime, fields| super::native_roots::write_saved_fields(bridge, runtime, fields),
    )
}

fn apply_saved_field_writes(
    saved: &crate::editor::types::PushSavedFields,
    project: &Path,
    bridge: &BridgeServer,
    summary: &mut Map<String, Value>,
    offline_receipt: Option<&Value>,
    write: impl FnOnce(&str, &[&SavedFieldDifference]) -> Result<Vec<Result<bool>>>,
) -> Result<()> {
    let (runtime, _replacement_gate) = match offline_receipt {
        Some(receipt) => {
            saved.validate(
                project,
                receipt["previousRuntimeId"].as_str().unwrap_or_default(),
            )?;
            let runtime =
                super::review::snapshot_replacement_runtime(Some(&saved.runtime), receipt)?;
            let gate = bridge.acquire_runtime_gate_within(runtime, "push", bridge.active_request_lease().as_deref(), Some(Duration::from_secs(1)))?.context(
                "The reopened place is busy. Its saved fields are still pending; retry the push.",
            )?;
            anyhow::ensure!(
                bridge.edit_runtime(Some(runtime)).is_some(),
                "The reopened place disconnected. Its saved fields are still pending; reopen the place and retry the push."
            );
            (runtime, Some(gate))
        }
        None => {
            let current = bridge.cached_bridge_info_for_target(BridgeTarget::Edit)?;
            saved.validate(project, &current.runtime_id)?;
            (saved.runtime.as_str(), None)
        }
    };
    let (ambiguous, fields): (Vec<_>, Vec<_>) =
        saved.fields.iter().partition(|field| field.ambiguous);
    let ambiguous = ambiguous.into_iter();
    let mut unsupported = ambiguous
        .map(|field| field.not_taken("duplicate sibling names along its path"))
        .collect::<Vec<_>>();
    let (mut waiting, mut why) = (Vec::new(), String::new());
    let mut refuse = |fields: &[&SavedFieldDifference], error: anyhow::Error| {
        let reason = format!("{error:#}");
        let writes = fields.iter().map(|field| field.not_taken(&reason));
        if crate::studio::native::serializer::optional_native::<()>(Err(error)).is_ok() {
            let fields = writes
                .flat_map(|write| crate::editor::types::PendingImportFields::of_write(&write));
            waiting.extend(fields);
            why = reason;
        } else {
            unsupported.extend(writes);
        }
    };
    let mut applied = 0;
    match write(runtime, &fields) {
        Ok(results) => {
            for (field, result) in fields.iter().zip(results) {
                match result {
                    Ok(changed) => applied += u64::from(changed),
                    Err(error) => refuse(&[*field], error),
                }
            }
        }
        Err(error) => refuse(&fields, error),
    }
    if applied > 0 {
        summary.insert("savedFieldsApplied".to_string(), json!(applied));
    }
    note_not_taken(summary, unsupported);
    defer_fields(
        summary,
        waiting,
        &format!("{why}; the next push sends it again"),
    );
    Ok(())
}

pub(crate) fn record_unsupported_properties(
    summary: &mut Map<String, Value>,
    names: impl IntoIterator<Item = String>,
) {
    let mut merged = summary
        .get("unsupportedProperties")
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect::<std::collections::BTreeSet<_>>()
        })
        .unwrap_or_default();
    merged.extend(names);
    if !merged.is_empty() {
        summary.insert(
            "unsupportedProperties".to_string(),
            json!(merged.into_iter().collect::<Vec<_>>()),
        );
    }
}

/// Says which collision groups the push gave parts that the place has not
/// registered, and which it has.
fn note_collision_groups(summary: &mut Map<String, Value>) {
    let registered = summary.remove("registeredCollisionGroups");
    let Some(Value::Object(given)) = summary.remove("unregisteredCollisionGroups") else {
        return;
    };
    let names = (given.iter())
        .map(|(name, parts)| match parts.as_u64() {
            Some(1) => format!("{name} (1 part)"),
            _ => format!("{name} ({parts} parts)"),
        })
        .collect::<Vec<_>>()
        .join(", ");
    let registered = (registered
        .as_ref()
        .and_then(Value::as_array)
        .into_iter()
        .flatten())
    .filter_map(Value::as_str)
    .collect::<Vec<_>>()
    .join(", ");
    let first = given.keys().next().map_or("", String::as_str);
    summary.insert(
        "collisionGroups".to_string(),
        json!(format!(
            "This place has not registered {names}; a part in such a group collides as Default until a script of the running game registers it. Registered: {registered}. To register one here: `rbx l --edit \"game:GetService('PhysicsService'):RegisterCollisionGroup('{first}')\"`"
        )),
    );
}

fn warn_unsupported_properties(summary: &Map<String, Value>) {
    let names = summary
        .get("unsupportedProperties")
        .and_then(Value::as_array)
        .map(|values| values.iter().filter_map(Value::as_str).collect::<Vec<_>>())
        .unwrap_or_default();
    if names.is_empty() {
        return;
    }
    log_global(
        2,
        format_args!(
            "[renium] warning: {} saved propert{} could not be written to the open place; the files keep the value: {}",
            names.len(),
            if names.len() == 1 { "y" } else { "ies" },
            names.join(", ")
        ),
    );
}

/// Takes the writes out of a push's summary that Roblox answered with another
/// value. The push of a value asked for by itself fails with them, but where
/// only the target of a reference is missing; another one goes on and names
/// them.
pub(crate) fn take_unretained_writes(
    summary: &mut Map<String, Value>,
    goes_on: bool,
) -> Result<()> {
    let Some(Value::Array(rows)) = summary.get_mut("protectedWrites") else {
        return Ok(());
    };
    let (unretained, protected) = std::mem::take(rows)
        .into_iter()
        .partition::<Vec<_>, _>(|row| row.get("notKept").is_some());
    *rows = protected;
    let mut refused = unretained.iter().filter(|row| row["missing"] != true);
    if !goes_on && let Some(row) = refused.next() {
        bail!("{}", row["notKept"].as_str().unwrap_or_default());
    }
    note_not_taken(summary, unretained);
    Ok(())
}

/// Whether a write that the plugin gave back is one that Renium's native part
/// makes, so that the plugin got it only where that part was out of reach.
fn waits_for_native(row: &Value) -> bool {
    let [class, name] = ["className", "name"].map(|key| row[key].as_str().unwrap_or_default());
    row["kind"] != "attribute" && is_native_property(class, name)
}

/// Whether Renium's native part writes the property `name` of a `class`.
pub(crate) fn is_native_property(class: &str, name: &str) -> bool {
    super::native_roots::is_property(class, name)
        || super::native_geometry::is_mesh_geometry_property(class, name)
}

/// Leaves fields to the next push, which finds them changed: neither the last
/// sync nor a held baseline takes them for what Studio holds.
fn defer_fields(
    summary: &mut Map<String, Value>,
    rows: Vec<crate::editor::types::PendingImportFields>,
    reason: &str,
) {
    if rows.is_empty() {
        return;
    }
    summary.remove("verifiedPushProof");
    for key in ["fieldVerifiedServices", "nativeVerifiedServices"] {
        if let Some(Value::Array(services)) = summary.get_mut(key) {
            services.retain(|service| {
                !rows
                    .iter()
                    .any(|row| service.as_str() == Some(&row.service))
            });
        }
    }
    let named = rows.iter().flat_map(|row| {
        let path = row.path_segments.join(".");
        let names = row.properties.keys();
        names.map(move |name| format!("{path}.{name} ({reason})"))
    });
    record_unsupported_properties(summary, named);
    let fields = rows.iter().map(|row| row.properties.len()).sum::<usize>();
    let before = (summary.get("supplementalImportPendingWrites")).and_then(Value::as_u64);
    summary.insert(
        "supplementalImportPendingWrites".into(),
        json!(before.unwrap_or_default() + fields as u64),
    );
    let pending = summary
        .entry("supplementalImportPendingFields")
        .or_insert_with(|| json!([]));
    if let Some(pending) = pending.as_array_mut() {
        pending.extend(rows.into_iter().map(|row| json!(row)));
    }
    summary.insert("verified".into(), json!(false));
}

fn settle_protected_summary(
    bridge: &BridgeServer,
    summary: &mut Map<String, Value>,
    applied_offline: bool,
    writes: Vec<Value>,
) {
    if applied_offline || !writes.is_empty() {
        // Protected values still require full readback. An in-process
        // commit proof fences that readback; it does not assert equality.
        summary.remove("nativeVerifiedServices");
        summary.remove("fieldVerifiedServices");
    }
    if applied_offline {
        summary.remove("verifiedPushProof");
    } else {
        summary.remove("protectedPending");
        let (waiting, refused) = writes.into_iter().partition::<Vec<_>, _>(waits_for_native);
        note_not_taken(summary, refused);
        if !waiting.is_empty() {
            let why = super::native_roots::why_unavailable(bridge);
            let waiting = waiting
                .iter()
                .filter_map(crate::editor::types::PendingImportFields::of_write);
            defer_fields(
                summary,
                waiting.collect(),
                &format!("{why}; the next push sends it again"),
            );
        }
    }
}

struct PendingProtectedWrites {
    writes: Vec<Value>,
    supplemental: usize,
}

fn pending_protected_writes_cached(
    bridge: &BridgeServer,
    summary: &mut Map<String, Value>,
    pre_routed: Vec<Value>,
    imported_suffix: usize,
    local_place: &dyn Fn(&BridgeServer) -> Option<PathBuf>,
    cache: &mut ProtectedPlaceCache,
) -> PendingProtectedWrites {
    let mut reported = summary
        .get("protectedWrites")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut studio_pending = vec![true; reported.len()];
    let mut live_checked = vec![false; reported.len()];
    let pre_routed_count = pre_routed.len();
    let pre_routed =
        protected_root_write_rows_with_live_values(bridge, pre_routed).unwrap_or_else(|rows| rows);
    studio_pending.extend(
        pre_routed
            .iter()
            .map(|row| !protected_write_matches_previous(row)),
    );
    live_checked.extend(vec![true; pre_routed.len()]);
    reported.extend(pre_routed);
    if pre_routed_count > 0 {
        summary.insert(
            "protectedPreRouted".to_string(),
            json!(pre_routed_count as u64),
        );
    }
    let reported_count = reported.len();
    let applicable = reported
        .into_iter()
        .enumerate()
        .filter(|(_, row)| {
            !is_externally_managed_protected_write(row) && is_user_facing_protected_write(row)
        })
        .map(|(index, row)| {
            (
                (
                    studio_pending[index],
                    live_checked[index],
                    index >= reported_count - imported_suffix,
                ),
                row,
            )
        })
        .collect::<Vec<_>>();
    let unavailable_count = reported_count - applicable.len();
    let applicable_rows = applicable
        .iter()
        .map(|(_, row)| row.clone())
        .collect::<Vec<_>>();
    let enriched_rows = if applicable_rows.is_empty() {
        applicable_rows
    } else {
        local_place(bridge)
            .and_then(|path| cache.enrich(&path, &applicable_rows).ok())
            .unwrap_or(applicable_rows)
    };
    let enriched = applicable
        .into_iter()
        .zip(enriched_rows)
        .map(|((flags, _), row)| (flags, row))
        .collect::<Vec<_>>();
    let pending = enriched
        .iter()
        .filter(|((studio_pending, live_checked, _), row)| {
            // The place file does not tell what the open place holds since.
            let differs = waits_for_native(row) || !protected_write_matches_previous(row);
            if *live_checked {
                *studio_pending || differs
            } else {
                differs
            }
        })
        .collect::<Vec<_>>();
    let supplemental = pending
        .iter()
        .filter(|((_, _, imported), _)| *imported)
        .count();
    let writes: Vec<_> = pending.into_iter().map(|(_, row)| row.clone()).collect();
    summary.remove("protectedWrites");
    if !writes.is_empty() {
        summary.insert("protectedPending".to_string(), json!(writes.len() as u64));
    }
    if unavailable_count > 0 {
        summary.insert(
            "unavailableProtectedSkipped".to_string(),
            json!(unavailable_count as u64),
        );
    }
    let already_current = enriched.len() - writes.len();
    if already_current > 0 {
        summary.insert(
            "protectedAlreadyCurrent".to_string(),
            json!(already_current as u64),
        );
    }
    PendingProtectedWrites {
        writes,
        supplemental,
    }
}

fn protected_write_intent(row: &Value) -> Value {
    let mut intent = row.clone();
    if let Some(fields) = intent.as_object_mut() {
        for key in ["oldValue", "oldValueKnown", "oldValueMissing"] {
            fields.remove(key);
        }
    }
    intent
}

fn prepare_protected_writes(
    args: &PushEditorChangesArgs,
    bridge: &BridgeServer,
    pending: PendingProtectedWrites,
    offline_route: bool,
    approved: &HashSet<Value>,
    offline_declined: bool,
) -> Result<ProtectedWritePlan> {
    let PendingProtectedWrites {
        writes,
        supplemental,
    } = pending;
    let needs_approval = !args.yes && !global_yes();
    let apply_offline = if offline_route {
        if needs_approval {
            let additional = writes
                .iter()
                .filter(|row| !approved.contains(&protected_write_intent(row)))
                .cloned()
                .collect::<Vec<_>>();
            if !request_protected_write_review(bridge, &additional)? {
                return Err(crate::automation::reconcile::SkippedPushReview.into());
            }
        }
        true
    } else {
        !writes.is_empty()
            && !args.no_review
            && !offline_declined
            && (!needs_approval || request_protected_write_review(bridge, &writes)?)
    };
    if crate::app::output::global_log_enabled(5) && !writes.is_empty() {
        eprintln!(
            "[renium] protected writes: {}",
            serde_json::to_string(&writes)?
        );
    }
    Ok(ProtectedWritePlan {
        writes,
        apply_offline,
        supplemental,
    })
}

type SettingsFinalizer<'a> = dyn FnMut(&mut EditorChangeSet) -> Result<()> + 'a;

struct CollectedPushOptions<'a> {
    started: Instant,
    projection: Option<&'a config::ProjectionStage>,
    prepared_binary_import: Option<EditorBinaryImport>,
    guard: Option<&'a StudioChangeGuard>,
    finalize_settings: Option<&'a mut SettingsFinalizer<'a>>,
}

/// The project whose configuration decides the review: a staged push collects
/// in a private copy that carries no place configuration.
fn review_project_root(args: &PushEditorChangesArgs) -> &Path {
    args.link_project_root
        .as_deref()
        .unwrap_or(&args.project.project_root)
}

fn push_editor_changes_with_collected(
    args: PushEditorChangesArgs,
    bridge: &BridgeServer,
    changes: EditorChangeSet,
    options: CollectedPushOptions<'_>,
) -> Result<Map<String, Value>> {
    crate::system::listing::stop_listing();
    push_with_root_availability(
        args,
        bridge,
        changes,
        options,
        super::native_roots::available,
        PLACE_FILE,
    )
}

type ApplyPlaceFile<'a> = dyn Fn(
        &BridgeServer,
        &PushEditorChangesArgs,
        &[Value],
        &mut dyn FnMut() -> Result<()>,
    ) -> Result<Value>
    + 'a;
type PlacePath<'a> = dyn Fn(&BridgeServer) -> Option<PathBuf> + 'a;
type ReadPending<'a> = dyn Fn(
        &BridgeServer,
        &mut Map<String, Value>,
        Vec<Value>,
        usize,
        &mut ProtectedPlaceCache,
    ) -> PendingProtectedWrites
    + 'a;

struct PlaceFileAccess<'a> {
    path: &'a PlacePath<'a>,
    pending: &'a ReadPending<'a>,
    apply: &'a ApplyPlaceFile<'a>,
}

const PLACE_FILE: PlaceFileAccess<'static> = PlaceFileAccess {
    path: &local_place_path_for_bridge,
    pending: &|bridge, summary, rows, suffix, cache| {
        pending_protected_writes_cached(
            bridge,
            summary,
            rows,
            suffix,
            &local_place_path_for_bridge,
            cache,
        )
    },
    apply: &|bridge, args, rows, commit| apply_protected_writes_offline(bridge, args, rows, commit),
};

fn push_with_root_availability(
    args: PushEditorChangesArgs,
    bridge: &BridgeServer,
    changes: EditorChangeSet,
    options: CollectedPushOptions<'_>,
    root_writes_available: impl FnOnce(&BridgeServer) -> Result<bool>,
    place: PlaceFileAccess<'_>,
) -> Result<serde_json::Map<String, Value>> {
    push_with_reader_platform(
        args,
        bridge,
        changes,
        options,
        root_writes_available,
        place,
        cfg!(not(target_os = "macos")),
    )
}

/// Leaves out of a push of files what Studio holds already, by the last sync
/// and by what the push found.
fn leave_held_values(changes: &mut EditorChangeSet, args: &PushEditorChangesArgs) -> Result<()> {
    if let (Some(last), Some(found)) = (&args.pair_state, &args.found)
        && args.edited_values.is_empty()
    {
        let whole = sends_whole_instances(args, changes);
        let leave = crate::automation::reconcile::leave_held_values;
        leave(changes, &last.state, &mut found.lock_recover(), whole)?;
        super::native_roots::normalize_resets(changes)?;
    }
    Ok(())
}

/// Sends the `changes` of a push, the first of them with what begins its
/// `transaction` in Studio. What is left unchecked goes with its commit.
fn send_changes(
    bridge: &BridgeServer,
    transaction: Option<&mut EditorTransaction<'_>>,
    changes: &EditorChangeSet,
    binary_import: Option<&mut EditorBinaryImport>,
    ending: Option<Ending<'_>>,
) -> Result<crate::studio::native::editor::EditorBatchResult> {
    let Some(transaction) = transaction else {
        return send_editor_change_batches(bridge, changes, binary_import, None);
    };
    let id = transaction.id.clone();
    let mut sent = crate::studio::native::editor::send_editor_change_batches_with_options(
        (bridge, &mut |steps| transaction.send(changes, steps)),
        changes,
        binary_import,
        Some(&id),
        ending,
    )?;
    // It may have had nothing to send.
    transaction.start((changes, None), &[])?;
    if !transaction.joins {
        check_now(bridge, sent.unchecked.take(), &mut sent.summary)?;
    }
    Ok(sent)
}

/// Asks Studio for what a push wrote before anything else goes on.
fn check_now(
    bridge: &BridgeServer,
    check: Option<FieldCheck>,
    summary: &mut Map<String, Value>,
) -> Result<()> {
    check.map_or(Ok(()), |check| check.run(bridge, summary))
}

/// What Studio has to tell the packages of before the push. Of a push of
/// scripts alone, all of which it `has`, it tells them as the push begins.
fn targets_to_look_up(changes: &EditorChangeSet, has_scripts: bool) -> Vec<Value> {
    let is_scripts_alone = changes.instance_changes.is_empty()
        && changes.property_changes.is_empty()
        && changes.bulk_property_patches.is_empty();
    if has_scripts && is_scripts_alone {
        return Vec::new();
    }
    editor_mutation_package_targets(changes, None, |_, _| false)
}

fn push_with_reader_platform(
    args: PushEditorChangesArgs,
    bridge: &BridgeServer,
    mut changes: EditorChangeSet,
    options: CollectedPushOptions<'_>,
    root_writes_available: impl FnOnce(&BridgeServer) -> Result<bool>,
    place: PlaceFileAccess<'_>,
    windows_reader: bool,
) -> Result<serde_json::Map<String, Value>> {
    let CollectedPushOptions {
        started,
        projection,
        prepared_binary_import,
        guard,
        finalize_settings,
    } = options;
    changes.keep_edited(&args.edited_values);
    super::native_roots::normalize_resets(&mut changes)?;
    let phase_started = Instant::now();
    apply_files_to_studio_filters(&args, bridge, &mut changes, projection)?;
    announce_unreviewed_deletions(&args, &changes);
    log_timing("native editor push filters", phase_started);
    let sent_scripts =
        (args.told.as_ref()).map(|_| SentParts::scripts_of(&changes, &args.project.project_root));
    // The plugin of an older Renium finds the instances itself as it applies
    // the push, and tells only of new ones right below a service.
    let looks_up = bridge.takes_many_at_once();
    if looks_up && prepared_binary_import.is_none() {
        look_up_reordered(&changes, &args, bridge)?;
    }
    let phase_started = Instant::now();
    let (unchanged_sources, has_scripts) = if prepared_binary_import.is_none() {
        drop_unchanged_source_changes(bridge, &mut changes, &args)?
    } else {
        (0, false)
    };
    log_timing("native editor unchanged source filter", phase_started);
    let select = |changes: &EditorChangeSet, missing: Option<&_>| match prepared_binary_import {
        Some(_) => Ok(None),
        None => select_editor_binary_import(&args, changes, missing, bridge),
    };
    let unreviewed = args.no_review || args.yes || global_yes();
    let stores_root = match projection.filter(|stage| stage.is_temporary()) {
        Some(projection) => projection.root().to_path_buf(),
        None => absolutize_under(&args.project.project_root, &args.project.src_root),
    };
    if !looks_up && let Some(last) = &args.pair_state {
        make_new_instances(&mut changes, |service| {
            crate::automation::reconcile::last_synced_store(&last.state, service)
        })?;
    }
    let mut selected = (args.edited_values.is_empty() || !looks_up)
        .then(|| select(&changes, None))
        .transpose()?;
    let beside = (selected.iter_mut().flatten())
        .next()
        .and_then(BinaryImportSelection::take_beside);
    if let Some(selection) = &selected {
        let makes = selection.as_ref().map(BinaryImportSelection::makes);
        tell_of_created(&mut changes, &stores_root, |_, segments, ordinals| {
            (makes.as_ref()).is_some_and(|makes| makes(segments, ordinals))
        })?;
    }
    let phase_started = Instant::now();
    let (mut missing, mut packages) = (HashSet::new(), Vec::new());
    let ownership_targets = if looks_up && !args.edited_values.is_empty() {
        missing = look_up_edited_instances(&mut changes, &args, bridge)?;
        Vec::new()
    } else if let Some(import) = selected.iter().flatten().next() {
        // What is in a root Studio lacks is missing too, and in the packages
        // around that root alone.
        let makes = import.makes();
        let rows = changes.instance_changes.iter();
        missing = (rows.flat_map(|change| &change.instances))
            .filter(|row| makes(&row.path_segments, &row.path_ordinals))
            .map(|row| (row.path_segments.clone(), row.path_ordinals.clone()))
            .collect();
        let mut targets = import.holders();
        targets.extend(editor_mutation_package_targets(&changes, None, makes));
        targets
    } else {
        targets_to_look_up(&changes, has_scripts)
    };
    let made = missing.len();
    if !ownership_targets.is_empty() {
        let asking = (bridge, beside);
        packages = owners_of_targets(ownership_targets, &changes, &args, &mut missing, asking)?;
    }
    if let (Some(told), Some(scripts)) = (&args.told, sent_scripts) {
        let instances = SentParts::instances_of(&changes, projection);
        let filtered = changes.files_to_studio_filters_active;
        _ = told.send(SentParts {
            scripts,
            instances,
            filtered,
        });
    }
    leave_held_values(&mut changes, &args)?;
    let edited_saved_fields = if args.edited_values.is_empty() {
        None
    } else {
        changes.take_saved_fields(review_project_root(&args), || {
            let info = bridge.cached_bridge_info_for_target(BridgeTarget::Edit)?;
            Ok(info.runtime_id.clone())
        })?
    };
    log_timing("native editor package ownership", phase_started);
    if !unreviewed {
        changes.marked_folders = marked_folders(&changes, &stores_root)?;
    }
    let mut review_due = !unreviewed
        && (!changes.instance_changes.is_empty()
            || !changes.source_changes.is_empty()
            || !changes.property_changes.is_empty()
            || !changes.bulk_property_patches.is_empty());
    let review_payload = |panel| {
        let phase_started = Instant::now();
        let payload = (
            editor_review_payload(&changes, panel),
            skipped_editor_summary(&changes),
        );
        log_timing("native editor review payload", phase_started);
        payload
    };
    let reviews_shown = std::cell::Cell::new(0);
    let review = |(payload, skipped), report| -> Result<Option<Map<String, Value>>> {
        let (outcome, shown) = request_editor_push_review_payload(
            bridge,
            payload,
            Some(review_project_root(&args)),
            report,
        )?;
        reviews_shown.set(reviews_shown.get() + usize::from(shown));
        Ok(match outcome {
            EditorReviewOutcome::Proceed => None,
            EditorReviewOutcome::Skipped => Some(skipped),
            EditorReviewOutcome::Held(held) => Some(held),
        })
    };
    // A review can return immediately when its outcome cannot depend on the reader.
    if review_due
        && (args.slow_import
            || (prepared_binary_import.is_none()
                && (!windows_reader
                    || crate::studio::native::import::service_reader_disabled(&args)))
            || individual_writes_fit_before_build(&changes))
    {
        review_due = false;
        if let Some(summary) = review(review_payload(!args.review_report), args.review_report)? {
            return Ok(summary);
        }
    }
    let selected = selected.filter(|_| missing.len() == made && packages.is_empty());
    let mut selected_after_review = 0;
    let mut selection = if let Some(selection) = selected {
        selection
    } else {
        // What goes into a package first takes it out of its sync.
        let mut importable = Cow::Borrowed(&missing);
        if !packages.is_empty() {
            importable.to_mut().retain(|(segments, ordinals)| {
                !packages.iter().any(|package| {
                    segments.starts_with(&package.path_segments)
                        && ordinals.starts_with(&package.path_ordinals)
                })
            });
        }
        selected_after_review = reviews_shown.get();
        select(&changes, Some(&importable))?
    };
    let fallback = prepared_binary_import
        .as_ref()
        .and_then(|import| import.fallback_reason.as_ref())
        .or_else(|| {
            selection
                .as_ref()
                .and_then(|plan| plan.fallback_reason.as_ref())
        });
    // Whether Studio has to restart for it, and so asks itself, is not known yet.
    let undecided = matches!(fallback, Some(ServiceReaderFallback::DiscoveryFailed(_)));
    let mut due = review_due.then(|| review_payload(undecided || !args.review_report));
    if !undecided
        && let Some(payload) = due.take()
        && let Some(summary) = review(payload, args.review_report)?
    {
        return Ok(summary);
    }
    if prepared_binary_import.is_none() && reviews_shown.get() != selected_after_review {
        crate::studio::native::import::refresh_import_after_review(&mut selection, bridge)?;
    }
    let mut binary_import = if prepared_binary_import.is_some() {
        prepared_binary_import
    } else if let Some(projection) = projection.filter(|stage| stage.is_temporary()) {
        let mut projected_args = args.clone();
        projected_args.project.project_root = projection.root().to_path_buf();
        projected_args.project.src_root = PathBuf::from(".");
        build_native_import(&projected_args, &changes, bridge, selection)?
    } else {
        build_native_import(&args, &changes, bridge, selection)?
    };
    keep_beside_import(&mut changes, binary_import.as_mut(), &stores_root, &missing)?;
    defer_imported_native_root_rows(&mut changes, binary_import.as_ref());
    dependent_rows_last(&mut changes.property_changes);
    if global_log_enabled(5) {
        log_change_set_composition(&changes, binary_import.as_ref());
    }
    let phase_started = Instant::now();
    let mut pre_routed_protected_writes =
        take_pre_routed_protected_writes(&mut changes, binary_import.as_ref(), &missing);
    let mut rerouted_fields = 0;
    let routed = !changes.deferred_native_rows.is_empty() && !root_writes_available(bridge)?;
    log_timing("native editor protected write routing", phase_started);
    if routed {
        // Plugin-only imports cannot run the native follow-up transaction. Keep
        // its saved fields in the original transaction's protected snapshot.
        let rerouted = protected_write_rows(&std::mem::take(&mut changes.deferred_native_rows));
        rerouted_fields = rerouted.len();
        pre_routed_protected_writes.extend(rerouted);
    }
    let fallback = binary_import
        .as_ref()
        .and_then(|import| import.fallback_reason.as_ref());
    let local_place = (place.path)(bridge).filter(|path| path.is_file());
    let place_values = std::cell::RefCell::new(ProtectedPlaceCache::default());
    let pending_before = std::cell::LazyCell::new(|| {
        if pre_routed_protected_writes.is_empty() || local_place.is_none() {
            return Vec::new();
        }
        (place.pending)(
            bridge,
            &mut Map::new(),
            pre_routed_protected_writes.clone(),
            rerouted_fields,
            &mut place_values.borrow_mut(),
        )
        .writes
    });
    let requires_offline = check_import_route(
        &changes.deferred_native_rows,
        fallback,
        args.slow_import,
        !args.no_review && local_place.is_some(),
        || !pending_before.is_empty(),
    )?;
    if let Some(payload) = due
        && let Some(summary) = review(payload, args.review_report && !requires_offline)?
    {
        return Ok(summary);
    }
    let needs_approval = !unreviewed;
    let mut offline_route = requires_offline || (needs_approval && !pending_before.is_empty());
    let mut offline_declined = false;
    let mut approved = HashSet::new();
    if offline_route && needs_approval {
        let mut rows = Vec::clone(&pending_before);
        rows.extend(protected_write_rows(&changes.deferred_native_rows));
        if !request_protected_write_review(bridge, &rows)? {
            if requires_offline {
                return Ok(skipped_editor_summary(&changes));
            }
            offline_route = false;
            offline_declined = true;
        } else {
            approved.extend(rows.iter().map(protected_write_intent));
        }
    }
    drop(pending_before);
    let unstaged_replacements = changes
        .instance_changes
        .iter()
        .filter(|change| change.mode == "reconcileService" && change.allow_deletes)
        .map(|change| change.service.as_str())
        .collect::<Vec<_>>();
    if binary_import.is_none()
        && !changes.files_to_studio_filters_active
        && !unstaged_replacements.is_empty()
    {
        bail!(
            "A full replacement of {} could not be staged; Studio was not changed",
            unstaged_replacements.join(", ")
        );
    }
    write_services_that_gain_nothing(&mut changes, projection, &args.lost_stores)?;
    // What a staged push replaces is in the entry of its sync.
    let is_staged = args.link_project_root.is_some();
    let mut history_transaction = if binary_import.is_some() || is_staged {
        None
    } else {
        save_editor_history_entries(bridge, &args.project.project_root, &changes)?
    };
    let phase_started = Instant::now();
    if let Some(saved) = &args.saved_fields {
        let current = bridge.cached_bridge_info_for_target(BridgeTarget::Edit)?;
        saved.validate(review_project_root(&args), &current.runtime_id)?;
    }
    let mut transaction = EditorTransaction::begin(
        bridge,
        &changes,
        binary_import.as_ref(),
        guard,
        args.mutation_started.as_deref(),
    )?;
    let result = (|| {
        log_timing("native editor transaction begin", phase_started);
        // What is still written after the commit is read after that.
        let done = changes.deferred_native_rows.is_empty() && edited_saved_fields.is_none();
        let read_back = (args.read_back.as_deref().filter(|_| done))
            .map(|read| read_by_ids(read, &changes.property_changes));
        let ending = Ending {
            release: args.inline_release_tracking.as_ref().filter(|_| done),
            read_back: read_back.as_deref(),
        };
        let ends_with_a_change = done
            && pre_routed_protected_writes.is_empty()
            && rerouted_fields == 0
            && !offline_route
            && ends_with_a_change(&changes, binary_import.as_ref());
        if let Some(history) = history_transaction.as_mut().filter(|_| ends_with_a_change) {
            history.publish()?;
        }
        // The stores take a while and ask nothing of Studio, which makes the
        // changes meanwhile.
        let pushed = changes.pushed_services.take();
        let (sent, pushed_stores) = std::thread::scope(|scope| {
            let stores = pushed.map(|pushed| {
                scope.spawn(crate::studio::bridge::for_request(|| {
                    stores_of_pushed(pushed, projection, &args.lost_stores)
                }))
            });
            let phase_started = Instant::now();
            let sent = send_changes(
                bridge,
                transaction.as_mut(),
                &changes,
                binary_import.as_mut(),
                ends_with_a_change.then_some(ending),
            );
            log_timing("native editor change batches", phase_started);
            let stores = stores.map(|stores| {
                (stores.join()).unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            });
            (sent, stores)
        });
        let sent = sent?;
        let (mut summary, mut unchecked) = (sent.summary, sent.unchecked);
        if handle_bulk_fallback_capture(&summary, transaction.as_mut())? {
            return Ok(summary);
        }
        ensure_editor_summary_succeeded(&summary)?;
        take_unretained_writes(&mut summary, args.edited_values.is_empty())?;
        if args.verify_sources || summary.contains_key("nativeVerifiedServices") {
            verify_pushed_sources(
                bridge,
                &changes,
                transaction.as_ref().map(|value| value.id.as_str()),
                &mut summary,
            )?;
        }
        record_unchanged_source_summary(args.verify_sources, unchanged_sources, &mut summary);
        let phase_started = Instant::now();
        let pending = (place.pending)(
            bridge,
            &mut summary,
            pre_routed_protected_writes,
            rerouted_fields,
            &mut place_values.borrow_mut(),
        );
        // Approval and transaction preparation are the only consumers. Release
        // the DOM before snapshot publication parses the place again.
        drop(place_values);
        let offline_route = offline_route
            && (!pending.writes.is_empty() || !changes.deferred_native_rows.is_empty());
        let mut protected = prepare_protected_writes(
            &args,
            bridge,
            pending,
            offline_route,
            &approved,
            offline_declined,
        )?;
        if protected.apply_offline && !changes.deferred_native_rows.is_empty() {
            // The offline apply reopens Studio after the commit, so the
            // follow-up transaction has no runtime to run in; the saved place
            // takes the imported instances' engine-set fields instead.
            let imported = protected_write_rows(&changes.deferred_native_rows);
            protected.supplemental += imported.len();
            protected.writes.extend(imported);
        }
        log_timing("native editor protected write preparation", phase_started);
        let phase_started = Instant::now();
        {
            let transaction_id = transaction.as_ref().map(|value| value.id.as_str());
            if let Some(stores) = pushed_stores {
                changes.settings_writes.extend(stores?);
            }
            super::native_geometry::capture_generated(
                bridge,
                &mut changes,
                &args.project.src_root,
                transaction_id,
            )?;
            super::followers::adopt(bridge, &mut changes, &args, transaction_id, &mut summary)?;
            if let Some(finalize_settings) = finalize_settings {
                finalize_settings(&mut changes)?;
            }
        }
        let read_at = args.project.project_root.as_path();
        let on_disk = args.link_project_root.as_deref().unwrap_or(read_at);
        let mut settings_transaction = Some(EditorSettingsTransaction::apply(
            &mut changes,
            (read_at, on_disk),
        )?);
        if let Some(written) = &args.written_stores {
            written.lock_recover().extend(store_writes(&changes)?);
        }
        if let (Some(replaced), Some(stores)) = (&args.replaced, &settings_transaction) {
            replaced.lock_recover().extend(stores.replaced()?);
        }
        if let Some(history_transaction) = history_transaction.as_mut() {
            history_transaction.publish()?;
        }
        log_timing("native editor settings apply", phase_started);
        let phase_started = Instant::now();
        let mut commit_status = None;
        let mut offline_receipt = None;
        if protected.apply_offline {
            let transaction = transaction
                .as_mut()
                .context("Protected snapshot requires an active transaction")?;
            check_now(bridge, unchecked.take(), &mut summary)?;
            transaction.prepare_snapshot()?;
            let result = (place.apply)(bridge, &args, &protected.writes, &mut || {
                commit_status = Some(transaction.commit()?);
                if let Some(settings) = settings_transaction.take() {
                    settings.commit();
                }
                if let Some(history) = history_transaction.take() {
                    history.commit();
                }
                Ok(())
            });
            let result = match result {
                Ok(receipt) => receipt,
                Err(error) if commit_status.is_some() => json!({
                    "committed": true, "recoveryPending": true,
                    "error": format!("{error:#}"),
                    "nextStep": "Studio committed the push. Recover the prepared local snapshot and reconnect Studio before retrying the pending fields.",
                }),
                Err(error) => return Err(error),
            };
            let recovered = result.get("recoveryPending").and_then(Value::as_bool) != Some(true);
            offline_receipt = Some(result);
            if recovered {
                summary.insert(
                    "protectedApplied".to_string(),
                    json!(protected.writes.len() as u64),
                );
                summary.remove("protectedPending");
            } else {
                summary.insert("protectedPending".into(), json!(protected.writes.len()));
                summary.insert("verified".into(), json!(false));
            }
        } else if let Some(transaction) = transaction.as_mut() {
            let commit_outcome = if let Some(committed) = sent.committed {
                let status = transaction.commit_response(committed);
                status.map(|status| EditorCommitStatus {
                    read_back: what_was_read(sent.read_back),
                    ..status
                })
            } else {
                let defer_terrain_proof = binary_import
                    .as_ref()
                    .is_some_and(EditorBinaryImport::is_native_replacement);
                transaction.commit_with_options(
                    defer_terrain_proof,
                    ending.read_back,
                    ending.release.filter(|_| !defer_terrain_proof),
                    unchecked.take().map(|check| (check, &mut summary)),
                )
            };
            match commit_outcome {
                Ok(status) => commit_status = Some(status),
                Err(commit_error) => {
                    if !transaction.active {
                        return Err(commit_error);
                    }
                    if let Err(rollback_error) = transaction.rollback() {
                        return Err(commit_error
                            .context(format!("Studio rollback also failed: {rollback_error:#}")));
                    }
                    return Err(commit_error
                        .context("Studio rejected the commit; its changes were rolled back"));
                }
            }
        }
        if let Some(mut status) = commit_status {
            let released = status.released.take();
            add_editor_commit_status(&mut summary, status);
            if let Some(release_result) = released {
                summary.insert("_inlineReleaseResult".to_string(), release_result);
            }
        }
        settle_protected_summary(
            bridge,
            &mut summary,
            protected.apply_offline,
            protected.writes,
        );
        log_timing("native editor transaction commit", phase_started);
        if let Some(settings) = settings_transaction.take() {
            settings.commit();
        }
        if let Some(history_transaction) = history_transaction {
            history_transaction.commit();
        }
        // The files above record what Studio committed; a failure here leaves
        // both in step and reports the fields that still need a push.
        let mut supplemental = 0;
        if protected.apply_offline {
            if protected.supplemental != 0 {
                summary.insert(
                    "supplementalImportOfflineWrites".into(),
                    json!(protected.supplemental),
                );
            }
        } else if !changes.deferred_native_rows.is_empty() {
            let phase_started = Instant::now();
            supplemental = apply_deferred_native_rows(
                bridge,
                guard,
                &changes.deferred_native_rows,
                &mut summary,
            );
            log_timing("native editor imported engine fields", phase_started);
        }
        if binary_import.is_some() {
            summary.insert("supplementalImportWrites".into(), json!(supplemental));
        }
        log_push_summary(&summary, started);
        ensure_editor_summary_succeeded(&summary)?;
        if let Some(receipt) = offline_receipt {
            summary.insert("protectedOfflineApply".into(), receipt);
        } else {
            summary.remove("protectedOfflineApply");
        }
        if edited_saved_fields.is_some() {
            let (saved, project) = (edited_saved_fields.as_ref(), review_project_root(&args));
            finish_committed_saved_fields(saved, project, bridge, &mut summary);
        } else if args.saved_fields.is_none() {
            warn_unsupported_properties(&summary);
        }
        note_collision_groups(&mut summary);
        Ok(summary)
    })();
    EditorTransaction::finish(transaction.as_mut(), result)
}

fn log_push_summary(summary: &Map<String, Value>, started: Instant) {
    if !crate::app::output::global_log_enabled(5) {
        return;
    }
    let mut logged_summary = summary.clone();
    logged_summary.remove("_bulkOldValueColumns");
    logged_summary.remove("_beforeTerrainGrids");
    log_global(
        5,
        format_args!(
            "[renium] editor push done: elapsed_ms={:.1}, summary={}",
            elapsed_ms(started),
            Value::Object(logged_summary)
        ),
    );
}

fn record_unchanged_source_summary(
    verify_sources: bool,
    unchanged_sources: usize,
    summary: &mut Map<String, Value>,
) {
    if unchanged_sources == 0 {
        return;
    }
    summary.insert("sourceUnchanged".to_string(), json!(unchanged_sources));
    if verify_sources {
        let verified = summary
            .get("sourceVerified")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        summary.insert(
            "sourceVerified".to_string(),
            json!(verified + unchanged_sources as u64),
        );
    }
}

fn handle_bulk_fallback_capture(
    summary: &Map<String, Value>,
    transaction: Option<&mut EditorTransaction<'_>>,
) -> Result<bool> {
    if summary.get("fallbackFullCapture") != Some(&Value::Bool(true)) {
        return Ok(false);
    }
    if let Some(tx) = transaction
        && tx.active
    {
        tx.rollback()?;
    }
    Ok(true)
}

fn ensure_editor_summary_succeeded(summary: &Map<String, Value>) -> Result<()> {
    let errors = summary.get("errors").and_then(Value::as_f64).unwrap_or(0.0);
    if summary.get("ok").and_then(Value::as_bool) == Some(false) || errors > 0.0 {
        bail!("Studio rejected or failed one or more editor push changes");
    }
    Ok(())
}

/// Whether Renium has nothing to do between the last change of a push and its
/// commit as far as `changes` tell, so that Studio can do both at once.
fn ends_with_a_change(changes: &EditorChangeSet, import: Option<&EditorBinaryImport>) -> bool {
    changes.settings_writes.is_empty()
        && changes.pushed_services.is_none()
        && changes.geometry_readbacks.is_empty()
        && (changes.bulk_property_patches.iter()).all(|patch| patch.package_targets.is_empty())
        // The scripts of an import are read before the commit.
        && import.is_none_or(|import| {
            import.only_adds() && !import.has_packages() && changes.source_changes.is_empty()
        })
}

/// The native setter finds its target by path from the service root, and an
/// import's incoming roots join the service only at commit. Engine-set fields
/// of imported instances that the binary does not bring are held back here and
/// written by `apply_deferred_native_rows` afterwards. So is a mesh id without
/// the size of its mesh, which Studio loads after that write.
fn defer_imported_native_root_rows(
    changes: &mut EditorChangeSet,
    import: Option<&EditorBinaryImport>,
) {
    let Some(import) = import else {
        return;
    };
    let _span = crate::app::profile::span("native editor imported root rows deferred");
    let mut deferred = Vec::new();
    changes.property_changes.retain_mut(|change| {
        if property_change_needs_post_native_apply(change)
            || !import.imports_path(
                &change.service,
                &change.path_segments,
                &change.path_ordinals,
            )
            || import.retains_path(
                &change.service,
                &change.path_segments,
                &change.path_ordinals,
            )
            || import.carries_container_settings(&change.service, &change.path_segments)
        {
            return true;
        }
        let is_left_out = import.left_out(change);
        let (service, class) = (&change.service, &change.class_name);
        let names = (change.properties.iter())
            .filter(|(name, value)| {
                super::native_roots::is_property(class, name)
                    || super::native_roots::is_weld_state(service, class, name, value)
            })
            .map(|(name, _)| name)
            .filter(|name| is_left_out(name))
            .cloned()
            .collect::<Vec<_>>();
        if names.is_empty() {
            return true;
        }
        // A follow-up write inside an imported package would trip the package
        // ownership check after the import has landed; the payload's values
        // stand for those instances, as they did before the follow-up existed.
        if import.imports_package_path(&change.service, &change.path_segments) {
            change.properties.retain(|name, _| !names.contains(name));
            return !change.properties.is_empty()
                || !change.reset_properties.is_empty()
                || !change.attributes.is_empty()
                || !change.deleted_attributes.is_empty();
        }
        let mesh = unsized_mesh(&change.properties);
        let (mut held, sent): (Map<_, _>, _) = std::mem::take(&mut change.properties)
            .into_iter()
            .partition(|(name, _)| names.contains(name));
        held.extend(mesh.unwrap_or_default());
        change.properties = sent;
        deferred.push(change.only(held));
        !change.properties.is_empty()
            || !change.reset_properties.is_empty()
            || !change.attributes.is_empty()
            || !change.deleted_attributes.is_empty()
    });
    changes.deferred_native_rows = deferred;
}

// Each of these fields needs a separate Studio target lookup, transaction
// fence and write. Check the plan before opening the import transaction.
const MAX_INDIVIDUAL_IMPORT_WRITES: usize = 32;

fn individual_writes_fit_before_build(changes: &EditorChangeSet) -> bool {
    let mut budget = MAX_INDIVIDUAL_IMPORT_WRITES;
    for row in &changes.property_changes {
        if property_change_needs_post_native_apply(row) || row.path_segments.len() < 2 {
            continue;
        }
        let count = row
            .properties
            .keys()
            .filter(|name| super::native_roots::is_property(&row.class_name, name))
            .count();
        let Some(left) = budget.checked_sub(count) else {
            return false;
        };
        budget = left;
    }
    // A stored spelling may be an alias. Count every stored property until
    // materialization has resolved it to its logical name.
    for store in changes.native_property_documents.values() {
        // A store that left instances in its file is far past any budget.
        if crate::settings::equivalence::holds_unread_instances(store) {
            return false;
        }
        for instance in &store.instances {
            if instance.parent_index.is_some() {
                let Some(left) = budget.checked_sub(instance.properties.len()) else {
                    return false;
                };
                budget = left;
            }
        }
    }
    true
}

fn individual_import_write_count(rows: &[EditorPropertyChange]) -> usize {
    rows.iter().map(|row| row.properties.len()).sum()
}

#[derive(Debug)]
pub(crate) struct SlowImportRequired {
    pub(crate) message: String,
    pub(crate) live_scope: Option<String>,
}
impl SlowImportRequired {
    pub(crate) fn live_message(&self) -> String {
        let next = self.live_scope.as_ref().map_or_else(
            || "Inspect the pending instances with rbx lst and select the intended settings IDs for a scoped push.".into(),
            |scope| format!("Inspect pending edits with rbx lst. To push the first affected subtree individually, use {scope}."),
        );
        format!("[slow_import_required] {} {next}", self.message)
    }
}

impl std::fmt::Display for SlowImportRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} Retry the pending project changes with rbx ps --slow-import; pass store paths to limit that push.",
            self.message
        )
    }
}
impl std::error::Error for SlowImportRequired {}

fn check_import_route(
    rows: &[EditorPropertyChange],
    fallback: Option<&ServiceReaderFallback>,
    allow_slow: bool,
    offline_allowed: bool,
    pending_offline: impl FnOnce() -> bool,
) -> Result<bool> {
    let Some(ServiceReaderFallback::DiscoveryFailed(reason)) = fallback else {
        return Ok(false);
    };
    let count = individual_import_write_count(rows);
    if allow_slow || count <= MAX_INDIVIDUAL_IMPORT_WRITES {
        return Ok(false);
    }
    let pending = offline_allowed && pending_offline();
    if pending {
        return Ok(true);
    }
    let mut counts = BTreeMap::new();
    for row in rows {
        for name in row.properties.keys() {
            *counts
                .entry((row.class_name.as_str(), name.as_str()))
                .or_insert(0_usize) += 1;
        }
    }
    let mut counts: Vec<_> = counts.into_iter().collect();
    counts.sort_by_key(|&(key, n)| (std::cmp::Reverse(n), key));
    let fields = counts
        .iter()
        .take(5)
        .map(|((class, name), n)| format!("{class}.{name} ({n})"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut route = format!(
        "Individual writes would take about {:.1} s at 31 ms per field.",
        count as f64 * 0.031
    );
    if offline_allowed {
        route.push_str(" If Studio reports additional protected writes, an approved local snapshot can replace the individual-write route.");
    }
    let target = rows
        .iter()
        .find_map(|row| {
            let service = (!row.service.is_empty()).then_some(&row.service)?;
            Some(match &row.settings_id {
                Some(id) => format!(
                    " First affected store {service}, settings ID {}.",
                    json!(id)
                ),
                None => format!(
                    " First affected store {service}, path {}.",
                    json!(row.path_segments)
                ),
            })
        })
        .unwrap_or_default();
    let message = format!(
        "Import stopped before changing Studio: {reason}. The fallback plans {count} individual supplemental field writes (limit {MAX_INDIVIDUAL_IMPORT_WRITES}), including {fields}.{target} {route}"
    );
    let safe_argument = |s: &str| {
        !s.is_empty()
            && !s.starts_with('-')
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
    };
    let live_scope = rows.iter().find_map(|row| {
        let id = row.settings_id.as_deref()?;
        if row.service.is_empty() || id.is_empty() {
            return None;
        }
        Some(if safe_argument(&row.service) && safe_argument(id) {
            format!("rbx ps -s {} -i {id} --slow-import", row.service)
        } else {
            format!(
                "rbx with arguments {}",
                json!([
                    "ps",
                    "-s",
                    row.service,
                    format!("--target-settings-id={id}"),
                    "--slow-import"
                ])
            )
        })
    });
    Err(SlowImportRequired {
        message,
        live_scope,
    }
    .into())
}

fn protected_write_rows(rows: &[EditorPropertyChange]) -> Vec<Value> {
    rows.iter()
        .flat_map(|change| {
            change.properties.iter().map(move |(name, value)| {
                json!({
                    "kind": "property",
                    "service": &change.service,
                    "settingsId": &change.settings_id,
                    "pathSegments": &change.path_segments,
                    "pathOrdinals": &change.path_ordinals,
                    "className": &change.class_name,
                    "name": name,
                    "value": value,
                })
            })
        })
        .collect()
}

fn apply_deferred_native_rows(
    bridge: &BridgeServer,
    guard: Option<&StudioChangeGuard>,
    rows: &[EditorPropertyChange],
    summary: &mut Map<String, Value>,
) -> usize {
    // The plugin's import brings nearly all of these, though not surely. A mesh
    // is loaded by its write.
    let (mut left, brought): (Vec<_>, Vec<_>) = rows.iter().cloned().partition(|row| {
        let mut names = row.properties.keys();
        names.any(|name| super::native_roots::native_name(&row.class_name, name) == "MeshId")
    });
    let fields = brought.iter().enumerate();
    let fields = fields.flat_map(|(at, row)| row.properties.keys().map(move |name| (at, name)));
    let fields = fields.collect::<Vec<_>>();
    let held = super::native_roots::held_fields(bridge, &brought, &fields);
    let open = fields.iter().zip(held).filter(|(_, held)| !held);
    let open = open.map(|((at, _), _)| *at).collect::<BTreeSet<_>>();
    left.extend(open.into_iter().map(|at| brought[at].clone()));
    if left.is_empty() {
        return 0;
    }
    let changes = EditorChangeSet {
        property_changes: left,
        ..EditorChangeSet::default()
    };
    let rows = &changes.property_changes;
    let mut transaction = None;
    let result = (|| {
        transaction = EditorTransaction::begin(bridge, &changes, None, guard, None)?;
        let applied = send_changes(bridge, transaction.as_mut(), &changes, None, None)?;
        let mut follow_up = applied.summary;
        let errors = follow_up
            .get("errors")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        if follow_up.get("ok").and_then(Value::as_bool) == Some(false) || errors > 0.0 {
            bail!("Studio rejected or failed an engine-set field of an imported instance");
        }
        if let Some(transaction) = transaction.as_mut() {
            // The second commit retires the first one's push proof.
            let check = (applied.unchecked).map(|check| (check, &mut follow_up));
            let status = transaction.commit_with_options(false, None, None, check)?;
            summary.remove("verifiedPushProof");
            add_editor_commit_status(summary, status);
        }
        // The import transaction listed these services as field-verified
        // without the rows held back from it; only the follow-up's own
        // readback can vouch for them now.
        let verified = follow_up
            .get("fieldVerifiedServices")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for key in ["fieldVerifiedServices", "nativeVerifiedServices"] {
            if let Some(Value::Array(services)) = summary.get_mut(key) {
                services.retain(|service| {
                    !rows
                        .iter()
                        .any(|row| Value::String(row.service.clone()) == *service)
                        || verified.contains(service)
                });
            }
        }
        let updated = follow_up
            .get("propertyUpdated")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let previous = summary
            .get("propertyUpdated")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        summary.insert("propertyUpdated".into(), json!(previous + updated));
        Ok(applied.individual_dispatches)
    })();
    match EditorTransaction::finish(transaction.as_mut(), result) {
        Ok(count) => count,
        Err(error) => {
            let reason =
                format!("{error:#}; the import committed, retry the push to write this field");
            defer_fields(summary, rows.iter().map(Into::into).collect(), &reason);
            0
        }
    }
}

/// Loads the meshes that Studio could not know the size or volume of: a place
/// built from those has each such part at the asset's native scale, as a Box,
/// or without any weight. Gives what Studio could not load.
pub(crate) fn load_unsized_meshes(
    bridge: &BridgeServer,
    stores: Vec<(String, crate::system::contents::FileBytes)>,
) -> Result<Vec<String>> {
    let mut rows = Vec::new();
    for (service, store) in stores {
        let (mut document, mut values) = decode_for_property_edit(&store)?;
        let meshes = (document.instances.iter().enumerate())
            .filter(|(_, instance)| instance.class_name == "MeshPart")
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        values.materialize(&mut document, &meshes)?;
        let mut paths = build_editor_instance_paths_for_indices(&document, &service, &meshes);
        rows.extend(meshes.into_iter().filter_map(|index| {
            let instance = &document.instances[index];
            let properties = unknown_mesh(&instance.properties)?;
            let path = paths.remove(&index)?;
            Some(EditorPropertyChange {
                service: service.clone(),
                settings_id: Some(instance.settings_id.clone()),
                path_segments: path.path_segments,
                path_ordinals: path.path_ordinals,
                class_name: instance.class_name.clone(),
                properties,
                ..EditorPropertyChange::default()
            })
        }));
    }
    let mut summary = Map::new();
    if !rows.is_empty() {
        apply_deferred_native_rows(bridge, None, &rows, &mut summary);
    }
    let left = summary.remove("unsupportedProperties").unwrap_or_default();
    Ok(serde_json::from_value(left).unwrap_or_default())
}

/// `unsized_mesh` of a part whose file leaves Studio without one of these.
fn unknown_mesh(properties: &Map<String, Value>) -> Option<Map<String, Value>> {
    let hull = properties.get(crate::rbx::encode::COLLISION_HULL_PROPERTY);
    let is_known = properties.contains_key("MeshSize")
        && hull.is_some_and(crate::rbx::encode::hull_tells_volume);
    unsized_mesh(properties).filter(|_| !is_known)
}

#[test]
fn a_mesh_whose_hull_tells_its_volume_is_not_loaded_again() {
    let hull = |bytes: &[u8]| json!({ "_type": "SharedString", "base64": base64::encode(bytes) });
    let part = |hull: Value| {
        let part =
            json!({ "MeshId": "rbxassetid://1", "MeshSize": {}, "PhysicalConfigData": hull });
        part.as_object().unwrap().clone()
    };
    for (bytes, loads) in [
        (&b""[..], false),
        (b"CSGPHS\0\0\0\0BLOCK", false),
        (b"CSGPHS\x06\0\0\0\x01\x02\x03\x04", false),
        (b"CSGPHS\x08\0\0\0\x02\0cook", true),
    ] {
        let mut part = part(hull(bytes));
        assert_eq!(unknown_mesh(&part).is_some(), loads, "{bytes:?}");
        part.remove("MeshSize");
        assert!(unknown_mesh(&part).is_some());
    }
    let mut part = part(Value::Null);
    part.remove("PhysicalConfigData");
    assert!(unknown_mesh(&part).is_some());
}

/// The mesh of a part that is named without its size or volume, and the
/// fidelity to load it at: the engine makes a part without a hull a Box.
fn unsized_mesh(properties: &Map<String, Value>) -> Option<Map<String, Value>> {
    let mut mesh = Map::new();
    for name in ["MeshId", "MeshContent"] {
        let value = properties.get(name).cloned();
        mesh.extend(value.map(|value| (name.to_string(), value)));
    }
    let has = |name| properties.contains_key(name);
    if mesh.is_empty() || has("MeshSize") && has("UnscaledVolume") {
        return None;
    }
    let fidelity = properties.get("CollisionFidelity").cloned();
    let fidelity = fidelity
        .or_else(|| super::native_roots::default_value("MeshPart", "CollisionFidelity").ok());
    mesh.extend(fidelity.map(|fidelity| ("CollisionFidelity".to_string(), fidelity)));
    Some(mesh)
}

fn apply_editor_change_with_warm_bridge(
    bridge: &BridgeServer,
    label: &str,
    review: Option<(&Path, bool)>,
    collect: impl FnOnce() -> Result<EditorChangeSet>,
) -> Result<Map<String, Value>> {
    let started = Instant::now();
    let mut changes = collect()?;
    super::native_roots::normalize_resets(&mut changes)?;
    if let Some((project_root, report)) = review
        && let outcome = request_editor_push_review(bridge, &changes, Some(project_root), report)?
        && !outcome.proceeds()
    {
        let summary = match outcome {
            EditorReviewOutcome::Held(summary) => summary,
            _ => skipped_editor_summary(&changes),
        };
        log_global(
            5,
            format_args!(
                "[renium] editor {label} apply done: elapsed_ms={:.1}, summary={}",
                elapsed_ms(started),
                Value::Object(summary.clone())
            ),
        );
        return Ok(summary);
    }
    let mut transaction = EditorTransaction::begin(bridge, &changes, None, None, None)?;
    let result = (|| {
        let sent = send_changes(bridge, transaction.as_mut(), &changes, None, None)?;
        let mut summary = sent.summary;
        let errors = summary.get("errors").and_then(Value::as_f64).unwrap_or(0.0);
        if summary.get("ok").and_then(Value::as_bool) == Some(false) || errors > 0.0 {
            bail!("Studio rejected or failed editor {label} apply");
        }
        if summary
            .get("protectedWrites")
            .and_then(Value::as_array)
            .is_some_and(|rows| !rows.is_empty())
        {
            bail!(
                "Studio cannot write these saved fields through its plugin; changes were rolled back. Edit the store and use rbx ps STORE -u --yes for the protected snapshot fallback"
            );
        }
        if let Some(transaction) = transaction.as_mut() {
            let check = sent.unchecked.map(|check| (check, &mut summary));
            let status = transaction.commit_with_options(false, None, None, check)?;
            add_editor_commit_status(&mut summary, status);
        }
        log_global(
            5,
            format_args!(
                "[renium] editor {label} apply done: elapsed_ms={:.1}, summary={}",
                elapsed_ms(started),
                Value::Object(summary.clone())
            ),
        );
        Ok(summary)
    })();
    EditorTransaction::finish(transaction.as_mut(), result)
}

/// Whether a `prop` or `del` summary records a change Studio applied.
pub(crate) fn direct_editor_summary_changed(summary: &Map<String, Value>) -> bool {
    if summary.get("skippedByReview").and_then(Value::as_bool) == Some(true) {
        return false;
    }
    [
        "attributeUpdated",
        "instanceCreated",
        "instanceDeleted",
        "instanceReplaced",
        "propertyUpdated",
        "sourceCreated",
        "sourceDeleted",
        "sourceUpdated",
        "protectedApplied",
        "savedFieldsApplied",
    ]
    .into_iter()
    .any(|key| summary.get(key).and_then(Value::as_f64).unwrap_or(0.0) > 0.0)
}

/// The fields a direct edit answers with beside `ok` and `changed`: the same
/// outcome fields a push prints, plus where the edit now lives.
const DIRECT_EDITOR_SUMMARY_FIELDS: &[&str] = &[
    "skippedByReview",
    "heldForReview",
    "effectiveChanges",
    "reviewThreshold",
    "review",
    "moreReviewRows",
    "next",
    "persistence",
    "filesPulled",
    "filesError",
    "savedFieldsApplied",
    "protectedApplied",
    "unsupportedProperties",
    "packageModified",
    "autoDesyncedPackages",
];

pub(crate) fn direct_editor_summary(summary: &Map<String, Value>) -> Map<String, Value> {
    let mut output = Map::from_iter([
        (
            "ok".to_string(),
            Value::Bool(summary.get("ok") != Some(&Value::Bool(false))),
        ),
        (
            "changed".to_string(),
            Value::Bool(direct_editor_summary_changed(summary)),
        ),
    ]);
    for key in DIRECT_EDITOR_SUMMARY_FIELDS {
        if let Some(value) = summary.get(*key).filter(|value| !value.is_null()) {
            output.insert((*key).to_string(), value.clone());
        }
    }
    output
}

fn print_direct_editor_summary(summary: &serde_json::Map<String, Value>) -> Result<()> {
    print_json_result(&Value::Object(direct_editor_summary(summary)), false)
}

pub(crate) fn apply_editor_property(mut args: ApplyEditorPropertyArgs) -> Result<()> {
    resolve_editor_property_source_file(&mut args)?;
    apply_configured_project_layout(
        &mut args.target.project.project_root,
        &mut args.target.project.src_root,
    )?;
    place_editor_target(&mut args.target)?;
    let mut parameters = editor_mutation_parameters(&args.target)?;
    parameters.insert("editor".to_string(), Value::Bool(true));
    parameters.insert("scope".to_string(), Value::String(args.scope.clone()));
    parameters.insert("property".to_string(), Value::String(args.property.clone()));
    parameters.insert(
        "value".to_string(),
        serde_json::from_str(
            args.value_json
                .as_deref()
                .context("Provide --value-json or --source-file")?,
        )
        .context("Failed to parse --value-json")?,
    );
    parameters.insert("yes".to_string(), Value::Bool(args.yes || global_yes()));
    parameters.insert("reviewReport".to_string(), Value::Bool(true));
    // Every edit the user has not opted out of with --no-review goes through
    // the daemon's review so protected writes stay allowed; `yes` alone
    // decides whether an edit over the threshold applies or comes back as a
    // change list.
    let result = daemon_control_request(
        op::SET_PROPERTY,
        Some(&args.target.project.project_root),
        Value::Object(parameters),
        !args.no_review,
    )?;
    print_direct_editor_summary(
        result
            .as_object()
            .context("The daemon returned an invalid property result")?,
    )
}

pub(crate) fn apply_editor_property_with_warm_bridge(
    mut args: ApplyEditorPropertyArgs,
    bridge: &BridgeServer,
) -> Result<Map<String, Value>> {
    resolve_editor_property_source_file(&mut args)?;
    let started = Instant::now();
    let changes = collect_direct_editor_property_change(&args)?;
    if let Some(summary) = apply_direct_saved_field(&args, bridge, &changes)? {
        return Ok(summary);
    }
    let verify_sources = !changes.source_changes.is_empty();
    let unreadable = (changes.property_changes.first())
        .filter(|change| {
            let fields = super::native_roots::capture_properties(&change.class_name);
            (change.properties.keys()).any(|name| fields.contains(&name.as_str()))
        })
        .cloned();
    let summary = push_editor_changes_with_collected(
        PushEditorChangesArgs {
            no_review: args.no_review,
            yes: args.yes || global_yes(),
            review_report: args.review_report,
            override_packages: args.target.override_packages,
            verify_sources,
            ..PushEditorChangesArgs::new(args.target.project, args.target.bridge)
        },
        bridge,
        changes,
        CollectedPushOptions {
            started,
            projection: None,
            prepared_binary_import: None,
            guard: None,
            finalize_settings: None,
        },
    )?;
    if let Some(change) = unreadable
        && direct_editor_summary_changed(&summary)
    {
        note_unreadable_property(bridge, &change)?;
    }
    Ok(summary)
}

/// Studio signals no change of a property that plugins cannot read, so the
/// plugin learns of it here and the next pull reads it.
fn note_unreadable_property(bridge: &BridgeServer, change: &EditorPropertyChange) -> Result<()> {
    let noted = bridge.call_for_target(
        "sampleStudioProperty",
        json!({ "pathSegments": change.path_segments, "pathOrdinals": change.path_ordinals,
            "className": change.class_name, "property": change.properties.keys().next(), "closed": true }),
        BridgeTarget::Edit,
    )?;
    crate::app::output::ensure_plugin_api_ok(&noted)
}

fn resolve_editor_property_source_file(args: &mut ApplyEditorPropertyArgs) -> Result<()> {
    let Some(path) = args.source_file.take() else {
        return Ok(());
    };
    if !args.scope.eq_ignore_ascii_case("property") || args.property != "Source" {
        bail!("--source-file requires --property Source");
    }
    let source = fs::read_to_string(&path)
        .with_context(|| format!("Failed to read source file {}", path.display()))?;
    args.value_json = Some(serde_json::to_string(&source)?);
    Ok(())
}

/// A saved field with no plugin API (`Lighting.Technology`,
/// `Workspace.PhysicsSteppingMethod`) is written through the native property
/// writer, as a push writes it; the plugin would only report it as a
/// protected write it cannot apply.
fn apply_direct_saved_field(
    args: &ApplyEditorPropertyArgs,
    bridge: &BridgeServer,
    changes: &EditorChangeSet,
) -> Result<Option<Map<String, Value>>> {
    let [change] = changes.property_changes.as_slice() else {
        return Ok(None);
    };
    let Some((name, value)) = change.properties.iter().next() else {
        return Ok(None);
    };
    let database = rbx_reflection_database::get().context("Failed to load Roblox reflection DB")?;
    if change.class_name.is_empty()
        || !super::review::plugin_cannot_write_property(database, &change.class_name, name)
    {
        return Ok(None);
    }
    let label = format!("{}.{name}", change.path_segments.join("."));
    if args.no_review {
        bail!(
            "{label} has no plugin API and is written natively; drop --no-review to write it, or set it in Studio's Properties window"
        );
    }
    let runtime = bridge
        .cached_bridge_info_for_target(BridgeTarget::Edit)?
        .runtime_id
        .clone();
    if !args.yes && !global_yes() {
        match request_editor_push_review(
            bridge,
            changes,
            Some(&args.target.project.project_root),
            args.review_report,
        )? {
            EditorReviewOutcome::Proceed => {}
            EditorReviewOutcome::Held(summary) => return Ok(Some(summary)),
            EditorReviewOutcome::Skipped => return Ok(Some(skipped_editor_summary(changes))),
        }
    }
    let field = SavedFieldDifference {
        path_segments: change.path_segments.clone(),
        path_ordinals: change.path_ordinals.clone(),
        class_name: change.class_name.clone(),
        property: name.clone(),
        value: value.clone(),
        ambiguous: false,
    };
    let written = super::native_roots::write_saved_fields(bridge, &runtime, &[&field])
        .and_then(|mut results| results.remove(0))
    .with_context(|| {
        format!(
            "{label} has no plugin API and the native property writer could not set it; set it in Studio's Properties window, or edit instances/{}.renium and push it with rbx ps instances/{}.renium -u --yes",
            change.service, change.service
        )
    })?;
    let mut summary = Map::new();
    summary.insert("ok".to_string(), Value::Bool(true));
    summary.insert("propertyUpdated".to_string(), json!(u64::from(written)));
    if written {
        note_unreadable_property(bridge, change)?;
        summary.insert("savedFieldsApplied".to_string(), json!(1));
    }
    Ok(Some(summary))
}

fn collect_direct_editor_property_change(
    args: &ApplyEditorPropertyArgs,
) -> Result<EditorChangeSet> {
    let target = parse_direct_editor_target(&args.target)?;
    let property = args.property.trim().to_string();
    if property.is_empty() {
        bail!("--property is required");
    }
    if target.path_segments.is_empty() {
        bail!("--path-segments-json must contain at least one segment");
    }
    if is_externally_managed_editor_property(
        &target.service,
        &target.class_name,
        &target.path_segments,
        &property,
    ) {
        bail!(
            "{}",
            crate::editor::review::externally_managed_property_error(&target.service, &property)
        )
    }
    let value: Value = serde_json::from_str(
        args.value_json
            .as_deref()
            .context("Provide --value-json or --source-file")?,
    )
    .context("Failed to parse --value-json")?;

    if args.scope.eq_ignore_ascii_case("property") && property == "Source" {
        let source = value
            .as_str()
            .context("Source must be a string")?
            .to_string();
        let mut changes = EditorChangeSet::default();
        changes.source_changes.push(EditorSourceChange {
            service: target.service,
            settings_id: target.settings_id,
            path_segments: target.path_segments,
            path_ordinals: target.path_ordinals,
            class_name: target.class_name,
            source: Some(source),
            deleted: false,
        });
        return Ok(changes);
    }

    let mut properties = Map::new();
    let mut attributes = Map::new();
    let mut deleted_attributes = Vec::new();
    if args.scope.eq_ignore_ascii_case("attribute") {
        if value.is_null() {
            deleted_attributes.push(property);
        } else {
            attributes.insert(property, value);
        }
    } else {
        properties.insert(property, value);
    }

    let mut changes = EditorChangeSet::default();
    changes.property_changes.push(EditorPropertyChange {
        service: target.service,
        settings_id: target.settings_id,
        path_segments: target.path_segments,
        path_ordinals: target.path_ordinals,
        class_name: target.class_name,
        properties,
        reset_properties: Vec::new(),
        attributes,
        deleted_attributes,
        ..Default::default()
    });
    Ok(changes)
}

pub(crate) fn apply_editor_delete(mut args: ApplyEditorDeleteArgs) -> Result<()> {
    place_editor_target(&mut args.target)?;
    let mut parameters = editor_mutation_parameters(&args.target)?;
    parameters.insert("editor".to_string(), Value::Bool(true));
    parameters.insert("yes".to_string(), Value::Bool(args.yes || global_yes()));
    parameters.insert("reviewReport".to_string(), Value::Bool(true));
    let result = daemon_control_request(
        op::REMOVE,
        Some(&args.target.project.project_root),
        Value::Object(parameters),
        !args.no_review,
    )?;
    print_direct_editor_summary(
        result
            .as_object()
            .context("The daemon returned an invalid delete result")?,
    )
}

fn editor_mutation_parameters(target: &EditorMutationArgs) -> Result<Map<String, Value>> {
    let mut parameters = Map::new();
    parameters.insert("service".to_string(), Value::String(target.service.clone()));
    parameters.insert(
        "settingsId".to_string(),
        target
            .settings_id
            .clone()
            .map_or(Value::Null, Value::String),
    );
    parameters.insert(
        "className".to_string(),
        Value::String(target.class_name.clone()),
    );
    let (segments, ordinals) =
        parse_path_and_ordinals(&target.path_segments_json, &target.path_ordinals_json)?;
    parameters.insert("pathSegments".to_string(), json!(segments));
    parameters.insert("pathOrdinals".to_string(), json!(ordinals));
    parameters.insert(
        "overridePackages".to_string(),
        Value::Bool(target.override_packages),
    );
    parameters.insert("srcDir".to_string(), json!(target.project.src_root));
    parameters.insert(
        "bridgeWaitSeconds".to_string(),
        json!(target.bridge.wait_seconds),
    );
    parameters.insert("bridgePorts".to_string(), json!(target.bridge.ports));
    Ok(parameters)
}

pub(crate) fn apply_editor_delete_with_warm_bridge(
    args: ApplyEditorDeleteArgs,
    bridge: &BridgeServer,
) -> Result<Map<String, Value>> {
    let project_root = args.target.project.project_root.clone();
    let review = (!args.no_review && !args.yes && !global_yes())
        .then_some((project_root.as_path(), args.review_report));
    apply_editor_change_with_warm_bridge(bridge, "delete", review, || {
        collect_direct_editor_delete_change(args)
    })
}

pub(crate) fn collect_direct_editor_delete_change(
    args: ApplyEditorDeleteArgs,
) -> Result<EditorChangeSet> {
    let target = parse_direct_editor_target(&args.target)?;
    if target.path_segments.len() <= 1 {
        bail!("Refusing to delete a service root");
    }

    let mut changes = EditorChangeSet::default();
    changes.instance_changes.push(EditorInstanceChange {
        mode: "deleteInstances".to_string(),
        service: target.service,
        allow_deletes: false,
        instances: vec![EditorInstanceDescriptor {
            settings_id: target.settings_id.unwrap_or_default(),
            path_segments: target.path_segments,
            path_ordinals: target.path_ordinals,
            class_name: target.class_name,
            ..EditorInstanceDescriptor::default()
        }],
        preserve_instances: Vec::new(),
    });
    Ok(changes)
}

struct DirectEditorTarget {
    service: String,
    settings_id: Option<String>,
    path_segments: Vec<String>,
    path_ordinals: Vec<usize>,
    class_name: String,
}

fn parse_direct_editor_target(target: &EditorMutationArgs) -> Result<DirectEditorTarget> {
    let service = target.service.trim().to_string();
    if service.is_empty() {
        bail!("--service is required");
    }
    let (mut path_segments, mut path_ordinals) =
        parse_path_and_ordinals(&target.path_segments_json, &target.path_ordinals_json)?;
    if path_segments.first().map(String::as_str) != Some(service.as_str()) {
        path_segments.insert(0, service.clone());
        if !path_ordinals.is_empty() {
            path_ordinals.insert(0, 1);
        }
    }
    reject_direct_read_only_package_change(
        &target.project.project_root,
        target.override_packages,
        &service,
        &path_segments,
        &path_ordinals,
    )?;
    Ok(DirectEditorTarget {
        service,
        settings_id: target
            .settings_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        path_segments,
        path_ordinals,
        class_name: target.class_name.clone(),
    })
}

fn reject_direct_read_only_package_change(
    project_root: &Path,
    override_packages: bool,
    service: &str,
    path_segments: &[String],
    path_ordinals: &[usize],
) -> Result<()> {
    if override_packages {
        return Ok(());
    }
    let Some(loaded) = config::try_load_project(None, Some(project_root))? else {
        return Ok(());
    };
    build_loaded_package_enforcement(&loaded, false)?.reject_read_only_package_path(
        service,
        path_segments,
        path_ordinals,
    )
}

#[derive(Default)]
struct EditorSourceVerification {
    verified: usize,
    /// Verified sources Studio holds without the file's final line break.
    inexact: usize,
    failed_indexes: Vec<usize>,
    failed: Vec<String>,
}

#[derive(Debug)]
pub(crate) struct EditorSourceVerificationError {
    pub(crate) details: Vec<String>,
}

impl std::fmt::Display for EditorSourceVerificationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "Studio source verification failed for {} script(s): {}",
            self.details.len(),
            self.details.join("; ")
        )
    }
}

impl std::error::Error for EditorSourceVerificationError {}

#[derive(Deserialize)]
struct LiveSourceBatch {
    rows: Vec<LiveSourceRow>,
}

#[derive(Deserialize)]
struct LiveSourceRow {
    index: usize,
    source: Option<String>,
    error: Option<String>,
    #[serde(default, rename = "className")]
    class_name: Option<String>,
}

struct LiveSource {
    source: String,
    class_name: Option<String>,
}

// Batches are bounded by the Source bytes the files expect. Studio's replies
// are limited to 16 MiB of JSON, so a batch that still outgrows that is split.
const LIVE_SOURCE_BATCH_ITEMS: usize = 2_000;
const LIVE_SOURCE_BATCH_BYTES: usize = 2 * 1024 * 1024;

fn fetch_live_editor_sources(
    bridge: &BridgeServer,
    changes: &EditorChangeSet,
    indexes: &[usize],
    transaction_id: Option<&str>,
) -> Result<HashMap<usize, std::result::Result<LiveSource, String>>> {
    let mut batches = Vec::<&[usize]>::new();
    let mut batch_start = 0;
    let mut batch_bytes = 0;
    for (position, index) in indexes.iter().enumerate() {
        let bytes = changes.source_changes[*index]
            .source
            .as_ref()
            .map_or(0, String::len);
        if position > batch_start
            && (position - batch_start == LIVE_SOURCE_BATCH_ITEMS
                || batch_bytes + bytes > LIVE_SOURCE_BATCH_BYTES)
        {
            batches.push(&indexes[batch_start..position]);
            batch_start = position;
            batch_bytes = 0;
        }
        batch_bytes += bytes;
    }
    if batch_start < indexes.len() {
        batches.push(&indexes[batch_start..]);
    }
    if let [batch] = batches[..] {
        // What waits for this thread's next question goes with it.
        return fetch_live_source_batch(bridge, changes, batch, transaction_id);
    }
    let request_lease = bridge.active_request_lease();
    let request = crate::studio::bridge::RequestBinding::of_this_thread();
    let workers = bridge.channel_count().clamp(1, batches.len().max(1));
    let fetched = rayon::ThreadPoolBuilder::new()
        .num_threads(workers)
        .build()
        .context("Failed to start live source readers")?
        .install(|| {
            batches
                .par_iter()
                .map(|batch| {
                    let _request = request.enter();
                    let _lease = bridge.inherit_request_lease(request_lease.clone())?;
                    fetch_live_source_batch(bridge, changes, batch, transaction_id)
                })
                .collect::<Result<Vec<_>>>()
        })?;
    let mut sources = HashMap::with_capacity(indexes.len());
    for batch in fetched {
        sources.extend(batch);
    }
    Ok(sources)
}

/// The text of each script as Studio holds it, by service and path.
pub(crate) fn live_source_texts(
    bridge: &BridgeServer,
    scripts: Vec<(String, EditorInstancePath)>,
) -> Result<Vec<Option<String>>> {
    if scripts.is_empty() {
        return Ok(Vec::new());
    }
    #[cfg(test)]
    if let Some(texts) = LIVE_TEXTS.with(|slot| slot.borrow().as_ref().map(|read| read(&scripts))) {
        return Ok(texts);
    }
    let changes = EditorChangeSet {
        source_changes: (scripts.into_iter())
            .map(|(service, path)| EditorSourceChange {
                service,
                settings_id: None,
                path_segments: path.path_segments,
                path_ordinals: path.path_ordinals,
                class_name: String::new(),
                source: Some(String::new()),
                deleted: false,
            })
            .collect(),
        ..EditorChangeSet::default()
    };
    let indexes = (0..changes.source_changes.len()).collect::<Vec<_>>();
    let mut sources = fetch_live_editor_sources(bridge, &changes, &indexes, None)?;
    Ok((indexes.iter())
        .map(|index| Some(sources.remove(index)?.ok()?.source))
        .collect())
}

#[cfg(test)]
type LiveTexts = dyn Fn(&[(String, EditorInstancePath)]) -> Vec<Option<String>>;

#[cfg(test)]
thread_local! {
    pub(crate) static LIVE_TEXTS: std::cell::RefCell<Option<Box<LiveTexts>>> =
        const { std::cell::RefCell::new(None) };
}

fn fetch_live_source_batch(
    bridge: &BridgeServer,
    changes: &EditorChangeSet,
    batch: &[usize],
    transaction_id: Option<&str>,
) -> Result<HashMap<usize, std::result::Result<LiveSource, String>>> {
    let selectors = batch
        .iter()
        .map(|index| {
            let change = &changes.source_changes[*index];
            json!({
                "index": index,
                "settingsId": &change.settings_id,
                "pathSegments": &change.path_segments,
                "pathOrdinals": &change.path_ordinals,
            })
        })
        .collect::<Vec<_>>();
    let response = match bridge.call(
        "getLiveSourceBatch",
        json!({ "selectors": selectors, "transactionId": transaction_id }),
    ) {
        Err(error)
            if batch.len() > 1 && format!("{error:#}").contains("exceeds safe size limit") =>
        {
            let (left, right) = batch.split_at(batch.len() / 2);
            let mut sources = fetch_live_source_batch(bridge, changes, left, transaction_id)?;
            sources.extend(fetch_live_source_batch(
                bridge,
                changes,
                right,
                transaction_id,
            )?);
            return Ok(sources);
        }
        response => response.and_then(|value| {
            serde_json::from_value::<LiveSourceBatch>(value)
                .context("Studio returned an invalid live source batch")
        })?,
    };
    let batch_indexes = batch.iter().copied().collect::<HashSet<_>>();
    let mut sources = HashMap::with_capacity(batch.len());
    for row in response.rows {
        if !batch_indexes.contains(&row.index) || sources.contains_key(&row.index) {
            continue;
        }
        let value = match (row.source, row.error) {
            (Some(source), _) => Ok(LiveSource {
                source,
                class_name: row.class_name,
            }),
            (None, Some(error)) => Err(error),
            (None, None) => Err("Studio did not return the script Source".to_string()),
        };
        sources.insert(row.index, value);
    }
    for index in batch {
        sources
            .entry(*index)
            .or_insert_with(|| Err("Studio did not return the script Source".to_string()));
    }
    Ok(sources)
}

// A script whose Studio Source and class already equal the file is not a
// change. Dropping it before the transaction keeps rollback capture, package
// preflight and history recording scoped to real edits. A final line break
// the file has and Studio lacks is an edit: a sync compares the two texts as
// they are, so leaving it out would make the next one see Studio differ.
// Where the push takes an instance away or puts one, what Studio holds now is
// another script's text. Returns how many it dropped, and whether Studio has
// every script of the push.
fn drop_unchanged_source_changes(
    bridge: &BridgeServer,
    changes: &mut EditorChangeSet,
    args: &PushEditorChangesArgs,
) -> Result<(usize, bool)> {
    let own = changes.source_changes.len();
    if args.replaced.is_some() {
        let removed = removed_scripts(changes);
        changes.source_changes.extend(removed);
    }
    let indexes = changes
        .source_changes
        .iter()
        .enumerate()
        .filter_map(|(index, change)| (!change.deleted && change.source.is_some()).then_some(index))
        .collect::<Vec<_>>();
    if indexes.is_empty() {
        return Ok((0, false));
    }
    let mut sources = fetch_live_editor_sources(bridge, changes, &indexes, None)?;
    let live = |index: &usize| {
        let live = sources.get(index)?.as_ref().ok()?;
        let class = &changes.source_changes[*index].class_name;
        (live.class_name.as_ref() == Some(class)).then_some(live)
    };
    let has_all = (0..own).all(|index| live(&index).is_some());
    let placed = placed_by(changes);
    let unchanged = indexes
        .iter()
        .copied()
        .filter(|index| {
            let change = &changes.source_changes[*index];
            let (names, ordinals) = (&change.path_segments, &change.path_ordinals);
            let mut ends = (1..=names.len().min(ordinals.len())).rev();
            *index < own
                && !ends.any(|end| placed.contains(&(&names[..end], &ordinals[..end])))
                && live(index).is_some_and(|live| {
                    let source = change.source.as_deref().unwrap_or_default();
                    studio_holds_source(source, &live.source)
                })
        })
        .collect::<HashSet<_>>();
    if let Some(replaced) = &args.replaced {
        let edited = indexes.iter().filter(|index| !unchanged.contains(index));
        let held = held_by_studio(changes, edited, &sources, args)?;
        replaced.lock_recover().extend(held);
    }
    for index in indexes.iter().filter(|index| !unchanged.contains(index)) {
        let change = &changes.source_changes[*index];
        let key = (change.service.clone(), editor_source_key(change));
        let live = sources.remove(index).and_then(|live| live.ok());
        changes
            .live_sources
            .insert(key, live.map(|live| live.source));
    }
    changes.source_changes.truncate(own);
    if unchanged.is_empty() {
        return Ok((0, has_all));
    }
    if global_log_enabled(5) {
        for index in &unchanged {
            let change = &changes.source_changes[*index];
            log_global(
                5,
                format_args!(
                    "[renium] source unchanged in Studio, not sent: {}.{}",
                    change.service,
                    change.path_segments.join(".")
                ),
            );
        }
    }
    // History keeps a script's previous Source only when the push changes it,
    // so these entries would fetch the same live sources again for nothing.
    let unchanged_keys = unchanged
        .iter()
        .map(|index| {
            let change = &changes.source_changes[*index];
            (change.service.clone(), editor_source_key(change))
        })
        .collect::<HashSet<_>>();
    changes.history_entries.retain(|entry| {
        entry.settings_before.is_some()
            || !entry
                .source_key
                .as_ref()
                .is_some_and(|key| unchanged_keys.contains(&(entry.service.clone(), key.clone())))
    });
    let mut index = 0;
    changes.source_changes.retain(|_| {
        let keep = !unchanged.contains(&index);
        index += 1;
        keep
    });
    Ok((unchanged.len(), has_all))
}

/// Where the push makes an instance, and from where to where it moves one.
fn placed_by(changes: &EditorChangeSet) -> HashSet<(&[String], &[usize])> {
    let sent = changes.instance_changes.iter().flat_map(|c| &c.instances);
    let places = sent.flat_map(|instance| {
        let now = (&*instance.path_segments, &*instance.path_ordinals);
        let was = (
            &*instance.previous_path_segments,
            &*instance.previous_path_ordinals,
        );
        let moves = !was.0.is_empty() && was != now;
        [
            (moves || instance.recreate).then_some(now),
            moves.then_some(was),
        ]
    });
    places.flatten().collect()
}

/// The scripts a push removes because their files are gone.
fn removed_scripts(changes: &EditorChangeSet) -> Vec<EditorSourceChange> {
    (changes.history_entries.iter())
        .filter(|entry| (entry.source_path.as_deref()).is_some_and(|path| !path.exists()))
        .map(|entry| EditorSourceChange {
            service: entry.service.clone(),
            settings_id: entry.settings_id.clone(),
            path_segments: entry.path_segments.clone(),
            path_ordinals: entry.path_ordinals.clone(),
            class_name: String::new(),
            source: Some(String::new()),
            deleted: false,
        })
        .collect()
}

/// The scripts of `changes`, each with its file in the project at `root`.
fn script_files_of<'a>(
    changes: &'a EditorChangeSet,
    root: &Path,
) -> Vec<(&'a EditorHistoryEntry, &'a Path)> {
    let mut scripts = project_scripts(changes, root);
    scripts.retain(|(_, file)| file.is_relative());
    scripts
}

/// The scripts of `changes`, each with its file: from `root`, or whole where
/// the project maps it from elsewhere.
fn project_scripts<'a>(
    changes: &'a EditorChangeSet,
    root: &Path,
) -> Vec<(&'a EditorHistoryEntry, &'a Path)> {
    let canonical = canonical_path(root).map(strip_extended_prefix);
    let entries = changes.history_entries.iter().filter_map(|entry| {
        let path = entry.source_path.as_deref()?;
        let staged = changes.staged_scripts.get(&path_key(path));
        let path = staged.map_or(path, PathBuf::as_path);
        let file = (path.strip_prefix(root).ok())
            .or_else(|| path.strip_prefix(canonical.as_deref().ok()?).ok());
        Some((entry, file.unwrap_or(path)))
    });
    entries.collect()
}

impl SentParts {
    /// The values `edited` of the instances of `service`, and nothing else.
    pub(crate) fn edited(service: &str, edited: &[EditedValues]) -> Self {
        let sent = edited.iter().flat_map(|edit| {
            let names = edit.names.iter().cloned().collect::<HashSet<_>>();
            let key = |id: &String| (service.to_owned(), id.clone());
            (edit.ids.iter()).map(move |id| (key(id), Some(names.clone())))
        });
        Self {
            instances: sent.collect(),
            ..Self::default()
        }
    }

    /// The script files that `changes` send of the project at `root`.
    pub(crate) fn scripts_of(changes: &EditorChangeSet, root: &Path) -> HashSet<String> {
        let texts = (changes.source_changes.iter())
            .map(|change| (&change.service, &change.settings_id))
            .collect::<HashSet<_>>();
        let sent = |entry: &EditorHistoryEntry| {
            texts.contains(&(&entry.service, &entry.settings_id))
                || (entry.source_path.as_deref()).is_some_and(|path| !path.exists())
        };
        (script_files_of(changes, root).into_iter())
            .filter(|(entry, _)| sent(entry))
            .map(|(_, file)| path_key(file))
            .collect()
    }

    /// What `changes` send of the instances, which have other ids in the
    /// `stage` they were read from.
    pub(crate) fn instances_of(
        changes: &EditorChangeSet,
        stage: Option<&config::ProjectionStage>,
    ) -> HashMap<(String, String), Option<HashSet<String>>> {
        let key = |service: &String, id: &str| {
            let own = stage.and_then(|stage| stage.canonical_identity(service, id));
            (service.clone(), own.map_or(id, |(_, id)| id).to_owned())
        };
        let made = (changes.instance_changes.iter()).flat_map(|change| {
            let imported = (changes.native_property_documents).contains_key(&change.service);
            let created = changes.created.ids.get(&change.service);
            let is_whole = move |id| imported || created.is_some_and(|ids| ids.contains(id));
            let rows = change.instances.iter().filter(|row| !row.anchor_only);
            rows.map(move |row| {
                (
                    &change.service,
                    &row.settings_id,
                    is_whole(&row.settings_id),
                )
            })
        });
        // Studio makes a script it lacks for its text.
        let texts = changes.source_changes.iter().filter(|text| !text.deleted);
        let texts = texts.filter_map(|text| Some((&text.service, text.settings_id.as_ref()?)));
        let mut instances = texts
            .map(|(service, id)| (key(service, id), Some(HashSet::new())))
            .collect::<HashMap<_, _>>();
        instances
            .extend(made.map(|(service, id, all)| (key(service, id), (!all).then(HashSet::new))));
        for store in &changes.created.stores {
            let ids = store.untold_ids();
            instances.extend(ids.map(|id| (key(&store.service, id), None)));
        }
        for change in &changes.property_changes {
            let Some(id) = &change.settings_id else {
                continue;
            };
            let names =
                (instances.entry(key(&change.service, id))).or_insert_with(|| Some(HashSet::new()));
            if change.attributes_complete && !changes.files_to_studio_filters_active {
                *names = None;
            } else if let Some(names) = names {
                let attributes = change.attributes.keys().chain(&change.deleted_attributes);
                names.extend(change.properties.keys().cloned());
                names.extend(change.reset_properties.iter().cloned());
                names.extend(attributes.map(|name| format!("@{name}")));
            }
        }
        instances
    }
}

/// The texts Studio holds of the scripts the push sends or removes, by file.
/// `StudioChangedScripts` where the push knows what the last sync left, and
/// Studio changed one since.
fn held_by_studio<'a>(
    changes: &EditorChangeSet,
    edited: impl Iterator<Item = &'a usize>,
    sources: &HashMap<usize, std::result::Result<LiveSource, String>>,
    args: &PushEditorChangesArgs,
) -> Result<crate::editor::types::ReplacedFiles> {
    let root = &args.project.project_root;
    let files = (script_files_of(changes, root).into_iter())
        .map(|(entry, file)| ((&entry.service, &entry.settings_id), file))
        .collect::<HashMap<_, _>>();
    let (mut held, mut changed) = (BTreeMap::new(), BTreeSet::new());
    for index in edited {
        let change = &changes.source_changes[*index];
        let Some(file) = files.get(&(&change.service, &change.settings_id)) else {
            continue;
        };
        let synced = args.last_sync.as_ref().and_then(|files| files.get(*file));
        let live = sources.get(index).and_then(|live| live.as_ref().ok());
        let texts = live.map(|live| [live.source.clone(), format!("{}\n", live.source)]);
        let had = |text: &[u8]| {
            synced.is_some_and(|synced| holds_digest(file, text, synced))
                || (args.pair_state.as_ref()).is_some_and(|last| last.had_text(file, text))
        };
        let as_synced = (texts.iter().flatten()).find(|text| had(text.as_bytes()));
        if synced.is_some() && as_synced.is_none() {
            changed.insert(file.to_string_lossy().replace('\\', "/"));
        }
        let text = as_synced.or(texts.as_ref().map(|[text, _]| text));
        let there =
            !matches!(sources.get(index), Some(Err(error)) if error != "Script was not found");
        if there {
            held.insert(root.join(file), text.map(|text| text.clone().into_bytes()));
        }
    }
    if changed.is_empty() {
        return Ok(held);
    }
    let changed = changed.into_iter().collect::<Vec<_>>().join(", ");
    Err(StudioChangedScripts(changed).into())
}

/// The scripts of a push that Studio changed or removed since the last sync:
/// only a merge can send them.
#[derive(Debug)]
pub(crate) struct StudioChangedScripts(String);

impl std::error::Error for StudioChangedScripts {}

impl std::fmt::Display for StudioChangedScripts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Studio changed {} since the last sync", self.0)
    }
}

fn verify_editor_source_changes(
    bridge: &BridgeServer,
    changes: &EditorChangeSet,
    transaction_id: Option<&str>,
) -> Result<EditorSourceVerification> {
    let mut pending = changes
        .source_changes
        .iter()
        .enumerate()
        .filter_map(|(index, change)| (!change.deleted && change.source.is_some()).then_some(index))
        .collect::<Vec<_>>();
    let verified = pending.len();
    let mut inexact = 0;
    let mut failures = HashMap::<usize, String>::with_capacity(verified);
    let retry_delays = [
        Duration::ZERO,
        Duration::from_millis(20),
        Duration::from_millis(80),
    ];

    for (attempt, delay) in retry_delays.into_iter().enumerate() {
        if !delay.is_zero() {
            std::thread::sleep(delay);
        }
        let sources = match fetch_live_editor_sources(bridge, changes, &pending, transaction_id) {
            Ok(sources) => sources,
            Err(error) if attempt + 1 < retry_delays.len() => {
                crate::log_global(
                    3,
                    format_args!("Studio source verification read will retry: {error:#}"),
                );
                continue;
            }
            Err(error) => return Err(error),
        };
        pending.retain(|index| {
            let change = &changes.source_changes[*index];
            let expected = change.source.as_deref().unwrap_or_default();
            let failure = match sources.get(index) {
                Some(Ok(live)) if editor_sources_match(expected, &live.source) => {
                    inexact += usize::from(!studio_holds_source(expected, &live.source));
                    None
                }
                Some(Ok(live)) => Some(format!(
                    "{} source mismatch ({} vs {} bytes in Studio)",
                    change.path_segments.join("."),
                    expected.len(),
                    live.source.len(),
                )),
                Some(Err(error)) => Some(format!(
                    "{} source could not be read: {error}",
                    change.path_segments.join("."),
                )),
                None => Some(format!(
                    "{} source was omitted by Studio",
                    change.path_segments.join("."),
                )),
            };
            if let Some(failure) = failure {
                failures.insert(*index, failure);
                true
            } else {
                failures.remove(index);
                false
            }
        });
        if pending.is_empty() {
            break;
        }
    }

    let failed_indexes = pending;
    let failed = failed_indexes
        .iter()
        .filter_map(|index| failures.remove(index))
        .collect();
    Ok(EditorSourceVerification {
        verified: verified - failed_indexes.len(),
        inexact,
        failed_indexes,
        failed,
    })
}

/// The text is the same but for how its line breaks are written, which is
/// also what a sync takes for the same script.
fn studio_holds_source(expected: &str, actual: &str) -> bool {
    expected == actual
        || normalized_source_bytes(expected.as_bytes())
            .eq(normalized_source_bytes(actual.as_bytes()))
}

fn editor_sources_match(expected: &str, actual: &str) -> bool {
    studio_holds_source(expected, actual)
        || strip_one_source_line_ending(expected).is_some_and(|expected| {
            normalized_source_bytes(expected.as_bytes())
                .eq(normalized_source_bytes(actual.as_bytes()))
        })
}

fn strip_one_source_line_ending(source: &str) -> Option<&str> {
    source
        .strip_suffix("\r\n")
        .or_else(|| source.strip_suffix('\r'))
        .or_else(|| source.strip_suffix('\n'))
}

fn editor_source_key(change: &EditorSourceChange) -> String {
    editor_source_key_for_path(&change.path_segments, &change.path_ordinals)
}

fn editor_source_key_from_target(target: &EditorSourceTarget) -> String {
    editor_source_key_for_path(&target.path_segments, &target.path_ordinals)
}

fn editor_source_key_for_path(path_segments: &[String], path_ordinals: &[usize]) -> String {
    if path_ordinals.len() == path_segments.len() {
        return format!(
            "pathord:{}:{}",
            path_ordinals
                .iter()
                .map(usize::to_string)
                .collect::<Vec<_>>()
                .join(","),
            path_segments.join(".")
        );
    }
    format!("path:{}", path_segments.join("."))
}

pub(crate) fn is_lua_source_class(class_name: &str) -> bool {
    matches!(class_name, "Script" | "LocalScript" | "ModuleScript")
}

pub(crate) fn expand_editor_changed_paths(args: &PushEditorChangesArgs) -> Result<Vec<PathBuf>> {
    let mut paths = args.changed_paths.clone();
    for list_path in &args.changed_paths_files {
        let raw = fs::read_to_string(list_path).with_context(|| {
            format!("Failed to read changed paths file {}", list_path.display())
        })?;
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            paths.push(PathBuf::from(trimmed));
        }
    }
    let mut expanded = Vec::new();
    for path in paths {
        let absolute = absolutize_under(&args.project.project_root, &path);
        if !absolute.is_dir() {
            expanded.push(path);
            continue;
        }
        expanded.push(path);
        let listing = Listing::anew(&absolute);
        expanded.extend_from_slice(listing.all_under(&absolute)?);
    }
    expanded.sort();
    expanded.dedup();
    Ok(expanded)
}

/// A script is collected before those that stand below it, wherever its file
/// is: as `init` in the directory or beside it.
fn order_scripts_before_those_below(paths: &mut [InspectedChangedPath], src_root: &Path) {
    let naming = config::cached_script_naming(src_root);
    paths.sort_by_cached_key(|(path, ..)| {
        let mut key = path
            .components()
            .map(|component| (1u8, component.as_os_str().to_string_lossy().into_owned()))
            .collect::<Vec<_>>();
        if let Some((_, name, _)) =
            (key.last()).and_then(|(_, file)| infer_source_script(file, &naming))
        {
            key.pop();
            key.extend(name.map(|name| (1, name)));
            key.push((0, String::new()));
        }
        key
    });
}

fn collect_editor_full_paths(src_root: &Path) -> Result<Vec<PathBuf>> {
    if !src_root.is_dir()
        && !crate::project::storage::instances_root(src_root).is_some_and(|path| path.is_dir())
    {
        bail!(
            "Cannot collect editor changes from missing source directory {}",
            src_root.display()
        );
    }
    let roots = std::iter::once(src_root.to_path_buf())
        .chain(crate::project::storage::instances_root(src_root));
    let mut paths = Vec::new();
    for root in roots.filter(|root| root.is_dir()) {
        paths.extend_from_slice(Listing::anew(&root).all_under(&root)?);
    }
    paths.sort();
    Ok(paths)
}

/// Those of the `writes` whose stores, as they are now, lack scripts that the
/// push sent and whose files are still there: with these and nothing else. A
/// store that is gone or cannot be read stays so.
fn with_sent_scripts(
    changes: &EditorChangeSet,
    writes: Vec<EditorSettingsWrite>,
    (root, files): (&Path, &Path),
) -> Result<Vec<EditorSettingsWrite>> {
    if writes.is_empty() {
        return Ok(writes);
    }
    let scripts = project_scripts(changes, root)
        .into_iter()
        .filter(|(_, file)| files.join(file).is_file())
        .filter_map(|(entry, _)| Some((entry.settings_id.as_deref()?, &*entry.path_segments)))
        .collect::<Vec<_>>();
    let mut filled = Vec::new();
    for mut write in writes {
        let Ok(mut held) = SettingsBytecode::read_file(&write.path) else {
            continue;
        };
        let sent = crate::settings::bytecode::decode_settings_bytecode(write.store_bytes()?)?;
        if take_scripts(&mut held, &sent, scripts.iter().copied())? {
            write.take_store(crate::settings::bytecode::encode_settings_bytecode(&held)?);
            filled.push(write);
        }
    }
    Ok(filled)
}

pub(crate) struct EditorSettingsTransaction {
    _locks: Vec<SettingsFileLock>,
    published: Vec<(PathBuf, Option<PathBuf>)>,
    temporary: Vec<PathBuf>,
    active: bool,
}

impl EditorSettingsTransaction {
    /// Writes the stores of a push. One that somebody else wrote since it was
    /// read is taken out of `changes` and only gets the scripts it lacks, with
    /// the ids they were sent with: the next push may not make the same ones
    /// again. `folders` are the project as it was read and as it is on disk.
    pub(crate) fn apply(changes: &mut EditorChangeSet, folders: (&Path, &Path)) -> Result<Self> {
        let mut transaction = Self {
            _locks: Vec::with_capacity(changes.settings_writes.len()),
            published: Vec::new(),
            temporary: Vec::new(),
            active: true,
        };
        let result = (|| -> Result<()> {
            transaction._locks = acquire_settings_file_locks(
                changes
                    .settings_writes
                    .iter()
                    .map(|write| write.path.as_path()),
            )?;
            let mut others = Vec::new();
            for write in std::mem::take(&mut changes.settings_writes) {
                if settings_file_hash(&write.path)? == write.expected_hash {
                    changes.settings_writes.push(write);
                } else {
                    log_global(
                        5,
                        format_args!(
                            "[renium] {} was written during the push and keeps what it holds",
                            write.path.display()
                        ),
                    );
                    others.push(write);
                }
            }
            let others = with_sent_scripts(changes, others, folders)?;
            let writes = (changes.settings_writes.iter())
                .chain(&others)
                .collect::<Vec<_>>();
            for write in &writes {
                let temporary = temp_path_for(&write.path);
                if let Some(parent) = temporary.parent() {
                    make_folder(parent)?;
                }
                fs::write(&temporary, write.store_bytes()?)
                    .with_context(|| format!("Failed to write {}", temporary.display()))?;
                transaction.temporary.push(temporary);
            }
            for (index, write) in writes.into_iter().enumerate() {
                let temporary = transaction.temporary[index].clone();
                let backup = if write.path.exists() {
                    let backup = temp_path_for(&write.path);
                    fs::copy(&write.path, &backup)
                        .with_context(|| format!("Failed to preserve {}", write.path.display()))?;
                    Some(backup)
                } else {
                    None
                };
                if let Err(error) = publish_temp(&temporary, &write.path) {
                    if let Some(backup) = backup.as_ref() {
                        let _ = fs::remove_file(backup);
                    }
                    return Err(error);
                }
                transaction.published.push((write.path.clone(), backup));
            }
            Ok(())
        })();
        if let Err(error) = result {
            drop(transaction);
            return Err(error);
        }
        Ok(transaction)
    }

    /// What the written stores held before.
    fn replaced(&self) -> Result<crate::editor::types::ReplacedFiles> {
        let stores = self.published.iter().map(|(path, backup)| {
            let held = backup.as_ref().map(|backup| {
                fs::read(backup).with_context(|| format!("Failed to read {}", backup.display()))
            });
            Ok((path.clone(), held.transpose()?))
        });
        stores.collect()
    }

    pub(crate) fn commit(mut self) {
        self.active = false;
        for (_, backup) in &self.published {
            if let Some(backup) = backup {
                let _ = fs::remove_file(backup);
            }
        }
        for temporary in &self.temporary {
            let _ = fs::remove_file(temporary);
        }
    }
}

impl Drop for EditorSettingsTransaction {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        for (destination, backup) in self.published.iter().rev() {
            let _ = match backup {
                Some(backup) => publish_temp(backup, destination),
                None => reach(destination, crate::system::files::remove_file),
            };
        }
        for temporary in &self.temporary {
            let _ = fs::remove_file(temporary);
        }
    }
}

fn editor_project_roots(args: &PushEditorChangesArgs) -> Result<(PathBuf, PathBuf)> {
    let project_root = if args.project.project_root.exists() {
        strip_extended_prefix(canonical_path(&args.project.project_root).with_context(|| {
            format!(
                "Failed to resolve project root: {}",
                args.project.project_root.display()
            )
        })?)
    } else {
        args.project.project_root.clone()
    };
    let src_root = absolutize_under(&project_root, &args.project.src_root);
    Ok((project_root, src_root))
}

pub(crate) fn collect_editor_changes(args: &PushEditorChangesArgs) -> Result<EditorChangeSet> {
    let (project_root, src_root) = editor_project_roots(args)?;
    let link_enforcement = if args.override_packages {
        LinkEnforcement::default()
    } else {
        build_link_enforcement(&project_root, &src_root, args.link_cache_dir.as_deref())?
    };
    collect_editor_changes_with_link_enforcement(args, &project_root, &src_root, &link_enforcement)
}

/// The place of `changed_path` as the disk spells it. What a link in the
/// project leads to is part of it where the link stands.
fn canonical_editor_changed_path(project_root: &Path, changed_path: &Path) -> PathBuf {
    let absolute_path = absolutize_under(project_root, changed_path);
    match canonical_path(&absolute_path) {
        Ok(canonical) if canonical != absolute_path => {
            let link = (absolute_path.ancestors())
                .take_while(|at| at.starts_with(project_root) && *at != project_root)
                .filter(|at| at.is_symlink())
                .last();
            let place = link.and_then(|link| {
                let above = canonical_path(link.parent()?).ok()?;
                Some(above.join(absolute_path.strip_prefix(link.parent()?).ok()?))
            });
            place.unwrap_or(canonical)
        }
        Ok(canonical) => canonical,
        Err(_) => absolute_path
            .parent()
            .and_then(|parent| canonical_path(parent).ok())
            .map(strip_extended_prefix)
            .and_then(|parent| absolute_path.file_name().map(|name| parent.join(name)))
            .unwrap_or_else(|| strip_extended_prefix(absolute_path)),
    }
}

/// A path under a read-only package is checked by comparing the whole target
/// with its package, so files a link apply wrote pass and other edits fail.
fn read_only_changed_path(
    link_enforcement: &LinkEnforcement,
    service: &str,
    protected_path: Option<(&[String], &[usize])>,
    skip: bool,
    changed_services: &mut EditorChangedServices,
) -> bool {
    if protected_path
        .and_then(|(path, ordinals)| {
            link_enforcement.read_only_package_for_path(service, path, ordinals)
        })
        .is_none()
    {
        return false;
    }
    changed_services.read_only.insert(service.to_string());
    skip
}

#[derive(Default)]
struct EditorChangedServices {
    settings: HashSet<String>,
    reconcile: HashSet<String>,
    target_upsert: HashSet<String>,
    dirty: HashSet<String>,
    read_only: HashSet<String>,
    /// The instances above what is pushed that the push makes where Studio
    /// lacks them, with their services.
    made: Vec<(String, String)>,
    /// The subtrees a targeted push touches, per service; a full push
    /// records none and every read-only package of its services is checked.
    scopes: PushScopes,
}

/// A pushed subtree as a path relative to its service, with sibling ordinals.
type PushScope = (Vec<String>, Vec<usize>);
type PushScopes = HashMap<String, Vec<PushScope>>;

impl EditorChangedServices {
    /// The services of which more goes than the text of scripts, or whose
    /// packages are checked.
    fn beyond_scripts(&self) -> impl Iterator<Item = &String> {
        let services = [
            &self.settings,
            &self.reconcile,
            &self.target_upsert,
            &self.dirty,
            &self.read_only,
        ];
        services.into_iter().flatten()
    }

    /// Records a pushed subtree; a full push records nothing.
    fn record_scope(
        &mut self,
        full_reconcile: bool,
        service: &str,
        path: Option<(&[String], &[usize])>,
    ) {
        let Some((segments, ordinals)) = path.filter(|_| !full_reconcile) else {
            return;
        };
        self.scopes
            .entry(service.to_string())
            .or_default()
            .push(push_scope(service, segments, ordinals));
    }
}

/// A pushed subtree relative to its service; paths arrive with or without
/// the service as their first segment.
fn push_scope(service: &str, segments: &[String], ordinals: &[usize]) -> PushScope {
    let prefixed = segments.first().map(String::as_str) == Some(service);
    let relative = if prefixed { &segments[1..] } else { segments };
    let offset = usize::from(prefixed && ordinals.len() == segments.len());
    let relative_ordinals = &ordinals[offset.min(ordinals.len())..];
    (relative.to_vec(), relative_ordinals.to_vec())
}

fn source_path_within_filter(scopes: &[PushScope], path: &PushScope) -> bool {
    scopes.iter().any(|(segments, ordinals)| {
        crate::project::package_links::selector_starts_with(&path.0, &path.1, segments, ordinals)
    })
}

fn append_target_scopes(
    scopes: &mut Vec<PushScope>,
    service: &str,
    document: &SettingsBytecode,
    filter: &EditorPropertyFilter,
) {
    let settings_ids = filter.ids_for_service(service);
    let (segments, ordinals) =
        crate::editor::paths::build_editor_instance_path_parts(document, service);
    for (index, instance) in document.instances.iter().enumerate() {
        if settings_ids.contains(&instance.settings_id)
            && let (Some(Some(segments)), Some(Some(ordinals))) =
                (segments.get(index), ordinals.get(index))
        {
            scopes.push(push_scope(service, segments, ordinals));
        }
    }
}

/// The subtrees a push filtered by settings ids touches. Every loaded
/// service gets an entry, so a service holding none of the targets carries
/// an empty scope and its read-only packages are left alone.
fn target_filter_scopes(
    documents: &HashMap<String, Option<Arc<SettingsBytecode>>>,
    filter: &EditorPropertyFilter,
    recorded: &PushScopes,
) -> PushScopes {
    let mut scopes: PushScopes = HashMap::new();
    for (service, document) in documents {
        let entry = scopes.entry(service.clone()).or_default();
        if let Some(paths) = recorded.get(service) {
            entry.extend(paths.iter().cloned());
        }
        let Some(document) = document else {
            continue;
        };
        append_target_scopes(entry, service, document, filter);
    }
    scopes
}

/// A read-only package needs its fingerprint check only when the push can
/// reach it: an unscoped push, or a scope inside the package or containing it.
fn push_scope_touches(
    scopes: Option<&Vec<PushScope>>,
    target_segments: &[String],
    target_ordinals: &[usize],
) -> bool {
    let Some(scopes) = scopes else {
        return true;
    };
    scopes.iter().any(|(segments, ordinals)| {
        crate::project::package_links::selector_starts_with(
            segments,
            ordinals,
            target_segments,
            target_ordinals,
        ) || crate::project::package_links::selector_starts_with(
            target_segments,
            target_ordinals,
            segments,
            ordinals,
        )
    })
}

fn settings_value_references_target(
    value: &Value,
    target_index: usize,
    target_settings_id: &str,
    target_path_segments: &[String],
    target_path_ordinals: &[usize],
) -> bool {
    match value {
        Value::Array(values) => values.iter().any(|value| {
            settings_value_references_target(
                value,
                target_index,
                target_settings_id,
                target_path_segments,
                target_path_ordinals,
            )
        }),
        Value::Object(object) => {
            let directly_references_target = is_reference_object(object)
                && (object
                    .get("instanceIndex")
                    .and_then(settings_reference_index)
                    == Some(target_index)
                    || ["settingsId", "instanceId", "referent", "ref"]
                        .iter()
                        .any(|key| {
                            object.get(*key).and_then(Value::as_str) == Some(target_settings_id)
                        })
                    || (object
                        .get("pathSegments")
                        .and_then(Value::as_array)
                        .is_some_and(|segments| {
                            segments.len() == target_path_segments.len()
                                && segments
                                    .iter()
                                    .zip(target_path_segments)
                                    .all(|(segment, expected)| segment.as_str() == Some(expected))
                        })
                        && object
                            .get("pathOrdinals")
                            .and_then(Value::as_array)
                            .is_none_or(|ordinals| {
                                ordinals.len() == target_path_ordinals.len()
                                    && ordinals.iter().zip(target_path_ordinals).all(
                                        |(ordinal, expected)| {
                                            ordinal.as_u64() == Some(*expected as u64)
                                        },
                                    )
                            })));
            directly_references_target
                || object.values().any(|value| {
                    settings_value_references_target(
                        value,
                        target_index,
                        target_settings_id,
                        target_path_segments,
                        target_path_ordinals,
                    )
                })
        }
        _ => false,
    }
}

/// An instance whose values refer to a target: its settings id and the
/// names of the properties and attributes that do.
struct EditorReferenceHit {
    settings_id: String,
    properties: Vec<String>,
    attributes: Vec<String>,
}

/// The instances of `before` whose values refer to the instance
/// `target_settings_id` names there, in store order.
fn editor_reference_hits(
    before: &SettingsBytecode,
    service: &str,
    target_settings_id: &str,
) -> Vec<EditorReferenceHit> {
    let Some(target_index) = document_instance_index_by_settings_id(before, target_settings_id)
    else {
        return Vec::new();
    };
    let Some(target_path) =
        build_editor_instance_paths_for_indices(before, service, &[target_index])
            .remove(&target_index)
    else {
        return Vec::new();
    };
    crate::settings::tree::count_whole_store_pass();
    (before.instances.iter())
        .filter_map(|instance| {
            editor_reference_hit(instance, target_index, target_settings_id, &target_path)
        })
        .collect()
}

/// `instance` where its values refer to the target at `target_index`.
fn editor_reference_hit(
    instance: &crate::settings::bytecode::SettingsBytecodeInstance,
    target_index: usize,
    target_settings_id: &str,
    target_path: &EditorInstancePath,
) -> Option<EditorReferenceHit> {
    let referring = |values: &Map<String, Value>| {
        (values.iter())
            .filter(|(_, value)| {
                settings_value_references_target(
                    value,
                    target_index,
                    target_settings_id,
                    &target_path.path_segments,
                    &target_path.path_ordinals,
                )
            })
            .map(|(name, _)| name.clone())
            .collect::<Vec<_>>()
    };
    let properties = referring(&instance.properties);
    let attributes = referring(&instance.attributes);
    (!properties.is_empty() || !attributes.is_empty()).then(|| EditorReferenceHit {
        settings_id: instance.settings_id.clone(),
        properties,
        attributes,
    })
}

/// The property changes that bring Studio's values of `hits` to those of
/// `after`, the store once the target changed.
fn append_editor_reference_hit_repairs(
    changes: &mut EditorChangeSet,
    hits: &[EditorReferenceHit],
    after: &SettingsBytecode,
    service: &str,
) {
    if hits.is_empty() {
        return;
    }
    let after_paths = build_editor_instance_paths(after, service);
    let after_indices = after
        .instances
        .iter()
        .enumerate()
        .map(|(index, instance)| (instance.settings_id.as_str(), index))
        .collect::<HashMap<_, _>>();
    append_editor_reference_repairs_from(changes, hits, after, service, &after_paths, |id| {
        after_indices.get(id).copied()
    });
}

/// `append_editor_reference_hit_repairs` with the paths of the instances of
/// `after` and the last position of each of its settings ids.
fn append_editor_reference_repairs_from(
    changes: &mut EditorChangeSet,
    hits: &[EditorReferenceHit],
    after: &SettingsBytecode,
    service: &str,
    after_paths: &[Option<EditorInstancePath>],
    after_index: impl Fn(&str) -> Option<usize>,
) {
    let after_settings_ids = crate::editor::review::EditorReferenceIds::new(
        after
            .instances
            .iter()
            .map(|instance| instance.settings_id.as_str()),
    )
    .in_service(service);

    for hit in hits {
        let Some(after_index) = after_index(&hit.settings_id) else {
            continue;
        };
        let after_instance = &after.instances[after_index];
        let mut properties = Map::new();
        let mut reset_properties = Vec::new();
        for name in &hit.properties {
            if let Some(value) = after_instance.properties.get(name) {
                properties.insert(
                    name.clone(),
                    normalize_editor_bridge_value(value, after_paths, &after_settings_ids),
                );
            } else {
                reset_properties.push(name.clone());
            }
        }

        let mut attributes = Map::new();
        let mut deleted_attributes = Vec::new();
        for name in &hit.attributes {
            if let Some(value) = after_instance.attributes.get(name) {
                attributes.insert(
                    name.clone(),
                    normalize_editor_bridge_value(value, after_paths, &after_settings_ids),
                );
            } else {
                deleted_attributes.push(name.clone());
            }
        }

        if properties.is_empty()
            && reset_properties.is_empty()
            && attributes.is_empty()
            && deleted_attributes.is_empty()
        {
            continue;
        }
        let Some(path) = after_paths.get(after_index).and_then(Clone::clone) else {
            continue;
        };
        if !path.is_descendant_of(service) {
            continue;
        }
        changes.property_changes.push(EditorPropertyChange {
            service: service.to_string(),
            settings_id: Some(after_instance.settings_id.clone()),
            path_segments: path.path_segments,
            path_ordinals: path.path_ordinals,
            class_name: after_instance.class_name.clone(),
            properties,
            reset_properties,
            attributes,
            deleted_attributes,
            ..Default::default()
        });
    }
}

fn sorted_services(services: HashSet<String>) -> Vec<String> {
    let mut services = services.into_iter().collect::<Vec<_>>();
    services.sort();
    services
}

fn validate_read_only_service_changes(
    link_enforcement: &LinkEnforcement,
    changed_services: &HashSet<String>,
    scopes: &PushScopes,
    documents: &HashMap<String, Option<Arc<SettingsBytecode>>>,
    src_root: &Path,
    held_files: Option<&crate::editor::types::VirtualStageFiles>,
) -> Result<()> {
    // A push holds the scripts it sends in memory.
    let read = |path: &Path| {
        let held = held_files.and_then(|files| files.read_to_string(path));
        let found = held.or_else(|| {
            let text = path.is_file().then(|| fs::read_to_string(path))?;
            Some(text.with_context(|| format!("Failed to read {}", path.display())))
        });
        found.transpose()
    };
    let targets = link_enforcement
        .read_only_packages
        .iter()
        .filter(|target| {
            changed_services.contains(&target.service)
                && push_scope_touches(
                    scopes.get(&target.service),
                    &target.target_segments,
                    &target.target_ordinals,
                )
        })
        .collect::<Vec<_>>();
    if targets.is_empty() {
        return Ok(());
    }
    let mut canonical = HashMap::new();
    for target in &targets {
        if let Some(document) = documents.get(&target.service).and_then(Option::as_ref) {
            let key = PathBuf::from(&target.service);
            if let std::collections::hash_map::Entry::Vacant(entry) = canonical.entry(key) {
                let full = if crate::settings::equivalence::holds_unread_instances(document) {
                    let store_path = service_settings_path(&src_root.join(&target.service));
                    if store_path.is_file() {
                        SettingsBytecode::read_file(&store_path)?
                    } else {
                        (**document).clone()
                    }
                } else {
                    (**document).clone()
                };
                entry.insert(full);
            }
        }
    }
    crate::project::package_links::canonicalize_loaded_settings_documents(&mut canonical)?;
    for target in targets {
        let current = match canonical.get(Path::new(&target.service)) {
            Some(document) => crate::project::package_links::read_only_target_current(
                document,
                target,
                &src_root.join(&target.service),
                &read,
            )?,
            None => false,
        };
        crate::app::output::log_global(
            4,
            format_args!(
                "[renium] read-only link {} at {}.{}: files {} the package",
                target.link_id,
                target.service,
                target.target_segments.join("."),
                if current { "match" } else { "differ from" }
            ),
        );
        if !current {
            bail!(
                "Cannot edit read-only link \"{}\" at {}.{}. Apply the link again or use --override-packages to replace it intentionally.",
                target.link_id,
                target.service,
                target.target_segments.join(".")
            );
        }
    }
    Ok(())
}

fn finish_editor_change_collection(
    mut changes: EditorChangeSet,
    documents: &HashMap<String, Option<Arc<SettingsBytecode>>>,
    services: EditorChangedServices,
    property_filter: &EditorPropertyFilter,
    src_root: &Path,
    (link_enforcement, args): (&LinkEnforcement, &PushEditorChangesArgs),
) -> Result<EditorChangeSet> {
    let phase_started = Instant::now();
    if !link_enforcement.read_only_packages.is_empty() {
        let validated = services
            .settings
            .union(&services.read_only)
            .cloned()
            .collect::<HashSet<_>>();
        let mut scopes = if !property_filter.has_target_ids() {
            services.scopes.clone()
        } else {
            target_filter_scopes(documents, property_filter, &services.scopes)
        };
        for service in &services.reconcile {
            scopes.insert(service.clone(), vec![(Vec::new(), Vec::new())]);
        }
        validate_read_only_service_changes(
            link_enforcement,
            &validated,
            &scopes,
            documents,
            src_root,
            changes.virtual_files.as_deref(),
        )?;
    }
    log_editor_collection_timing("package validation", phase_started);
    for service in sorted_services(services.dirty) {
        if let Some(document) = documents.get(&service).and_then(Option::as_ref) {
            let path = service_settings_path(&src_root.join(&service));
            let expected_hash = settings_file_hash(&path)?;
            changes.settings_writes.push(EditorSettingsWrite::whole(
                path,
                expected_hash,
                Arc::clone(document),
            ));
        }
    }
    for service in sorted_services(services.reconcile) {
        if changes.native_property_documents.contains_key(&service) {
            changes.instance_changes.push(EditorInstanceChange {
                service,
                mode: "reconcileService".into(),
                allow_deletes: true,
                instances: Vec::new(),
                preserve_instances: Vec::new(),
            });
            continue;
        }
        let document = documents
            .get(&service)
            .and_then(Option::as_ref)
            .with_context(|| {
                format!("Cannot reconcile {service}: its settings document is missing")
            })?;
        append_editor_instance_reconcile(&mut changes, document, &service);
    }
    let target_services = services.target_upsert;
    let settings_services = sorted_services(services.settings);
    let phase_started = Instant::now();
    let mut changed_services = target_services.iter().cloned().collect::<BTreeSet<_>>();
    changed_services.extend(settings_services.iter().cloned());
    if changed_services.is_empty() {
        log_editor_collection_timing("property schema", phase_started);
        return Ok(changes);
    }
    let database = rbx_reflection_database::get().context("Failed to load Roblox reflection DB")?;
    log_editor_collection_timing("property schema", phase_started);
    let phase_started = Instant::now();
    let outside_references = outside_reference_paths(src_root, Some((documents, args)));
    for service in changed_services {
        if let Some(document) = documents.get(&service).and_then(Option::as_ref) {
            let deferred = changes.native_property_documents.contains_key(&service);
            if deferred {
                changes
                    .native_property_documents
                    .insert(service.clone(), Arc::clone(document));
            }
            let created = Arc::clone(&changes.created.ids);
            let created = created.get(&service).filter(|_| !deferred);
            let untold =
                created.map(|created| below_new_roots(document, |id| created.contains(id)));
            let untold = untold.unwrap_or_default();
            append_editor_target_changes(
                &mut changes,
                document,
                &service,
                property_filter,
                EditorTargetChangeOptions {
                    upsert_instances: target_services.contains(&service),
                    properties: settings_services.binary_search(&service).is_ok(),
                    property_scope: if deferred {
                        EditorPropertyScope::RetainedContainers
                    } else {
                        EditorPropertyScope::All
                    },
                    database,
                    outside_references: Some(&outside_references),
                    created: created.map(|ids| CreatedRows { ids, alone: false }),
                    untold: &untold,
                },
            );
            if created.is_some() {
                changes.created.stores.push(CreatedStore {
                    service,
                    document: Arc::clone(document),
                    below: untold.clone(),
                    untold,
                });
            }
        }
    }
    log_editor_collection_timing("target changes", phase_started);
    Ok(changes)
}

/// The stores that a push reads, and what it was asked to do.
type SentStores<'a> = (
    &'a HashMap<String, Option<Arc<SettingsBytecode>>>,
    &'a PushEditorChangesArgs,
);

/// The stores of the project as a push reads them for the references it
/// sends into another service: the document the push already holds, or else
/// the instances of the store on disk, and those of the `last` sync where
/// that had others.
fn outside_reference_paths<'a>(
    src_root: &'a Path,
    sent: Option<SentStores<'a>>,
) -> OutsideReferencePaths<'a> {
    // A stage holds the stores alone that a push sends.
    let elsewhere = sent.and_then(|(_, args)| {
        let folder = src_root.strip_prefix(&args.project.project_root).ok()?;
        Some(args.link_project_root.as_ref()?.join(folder))
    });
    OutsideReferencePaths::new(move |service| {
        if let Some(document) = sent
            .and_then(|(documents, _)| documents.get(service))
            .and_then(Option::as_ref)
        {
            return Some((Arc::clone(document), None));
        }
        if validate_filesystem_instance_name(service, "service").is_err() {
            return None;
        }
        let store = [Some(src_root), elsewhere.as_deref()]
            .into_iter()
            .flatten()
            .find_map(|root| fs::read(service_settings_path(&root.join(service))).ok())?;
        let document = SettingsBytecode::held_structure(&store).ok()?;
        let last = sent.and_then(|(_, args)| args.pair_state.as_ref());
        Some((
            document,
            last.and_then(|last| last.store_beside(service, &store)),
        ))
    })
}

/// The binary import of a change set. A document that left instances in its
/// store file is not handed to the builder, which then reads that service
/// from the file, a few instances at a time.
pub(crate) fn build_native_import(
    args: &PushEditorChangesArgs,
    changes: &EditorChangeSet,
    bridge: &BridgeServer,
    selection: Option<BinaryImportSelection>,
) -> Result<Option<EditorBinaryImport>> {
    let Some(selection) = selection else {
        return Ok(None);
    };
    let added_to = (changes.partly_read.iter()).filter(|(service, _)| selection.adds_to(service));
    let documents = changes
        .native_property_documents
        .iter()
        .filter(|(_, document)| !crate::settings::equivalence::holds_unread_instances(document))
        .chain(added_to)
        .map(|(service, document)| {
            (
                service.clone(),
                crate::rbx::model::RbxPlaceDocument::Shared(Arc::clone(document)),
            )
        })
        .chain(changes.settings_writes.iter().filter_map(|write| {
            let service = crate::editor::paths::service_from_changed_path(
                &args.project.project_root.join(&args.project.src_root),
                &write.path,
            )?;
            Some((
                service,
                crate::rbx::model::RbxPlaceDocument::Borrowed(&write.document),
            ))
        }))
        .collect::<HashMap<_, _>>();
    build_editor_binary_import_with_documents(args, changes, bridge, selection, documents)
}

/// Reads the instances a document left in its store file before the
/// document is edited: an edited store is written whole.
pub(crate) fn read_whole_for_edit(
    document: Option<&mut Arc<SettingsBytecode>>,
    src_root: &Path,
    service: &str,
) -> Result<()> {
    if let Some(document) = document
        && crate::settings::equivalence::holds_unread_instances(document)
    {
        crate::settings::equivalence::read_unread_instances(
            Arc::make_mut(document),
            &store_bytes(src_root, service)?,
        )?;
    }
    Ok(())
}

pub(super) fn store_bytes(stores_root: &Path, service: &str) -> Result<Vec<u8>> {
    let path = service_settings_path(&stores_root.join(service));
    read_own(&path).with_context(|| format!("Failed to read {}", path.display()))
}

/// Reads the documents of the services that are `replaced` without an import,
/// and those that left the `created` instances, each to be told of, in the
/// store file. A document of any other service that holds unread instances was
/// compared by the instances that differ, and the others are the ones Studio
/// holds.
fn read_documents_whole(
    args: &PushEditorChangesArgs,
    documents: &mut HashMap<String, Arc<SettingsBytecode>>,
    replaced: &HashSet<String>,
    created: &HashMap<String, HashSet<String>>,
) -> Result<()> {
    if replaced.is_empty() && created.is_empty() {
        return Ok(());
    }
    let _span = crate::app::profile::span("imported documents read whole");
    let (_, src_root) = editor_project_roots(args)?;
    for (service, document) in documents {
        let created = created.get(service);
        if crate::settings::equivalence::unread_ids(document).any(|id| {
            replaced.contains(service) || created.is_some_and(|created| created.contains(id))
        }) {
            crate::settings::equivalence::read_unread_instances(
                Arc::make_mut(document),
                &store_bytes(&src_root, service)?,
            )?;
        }
    }
    Ok(())
}

/// For each document that left instances in its store file, the document
/// the fields a push writes beside the import are made of: with the
/// instances of a class or at a path the import names. A service the import
/// does not take whole is read whole.
fn supplemental_documents(
    changes: &EditorChangeSet,
    import: Option<&mut EditorBinaryImport>,
    stores_root: &Path,
) -> Result<HashMap<String, Arc<SettingsBytecode>>> {
    use crate::settings::equivalence::{holds_unread_instances, read_unread_instances};
    let mut rows = import
        .map(|import| {
            let mut rows = std::mem::take(&mut import.kept_rows);
            rows.retain(|service, _| import.imports_service(service));
            rows
        })
        .unwrap_or_default();
    changes
        .native_property_documents
        .iter()
        .filter(|(_, document)| holds_unread_instances(document))
        .map(|(service, document)| (service, document, rows.remove(service)))
        .collect::<Vec<_>>()
        .into_par_iter()
        .map(|(service, document, rows)| {
            let started = Instant::now();
            let read = if let Some(rows) = rows {
                rows.materialize(document)?
            } else {
                let mut whole = document.as_ref().clone();
                read_unread_instances(&mut whole, &store_bytes(stores_root, service)?)?;
                whole
            };
            log_editor_collection_timing("native supplemental rows", started);
            Ok((service.clone(), Arc::new(read)))
        })
        .collect()
}

/// Makes of `changes` what a push sends beside its `import`, where Studio
/// lacks what is `missing`.
pub(crate) fn keep_beside_import(
    changes: &mut EditorChangeSet,
    mut import: Option<&mut EditorBinaryImport>,
    stores_root: &Path,
    missing: &HashSet<(Vec<String>, Vec<usize>)>,
) -> Result<()> {
    read_created(changes, import.as_deref_mut(), stores_root)?;
    let supplemental = supplemental_documents(changes, import.as_deref_mut(), stores_root)?;
    changes.native_property_documents.extend(supplemental);
    materialize_native_property_changes(changes, import.as_deref(), stores_root)?;
    if let Some(import) = import.as_deref_mut() {
        changes.places.name_import(import);
    }
    tell_of_created(changes, stores_root, |service, segments, ordinals| {
        (import.as_deref()).is_some_and(|import| import.imports_path(service, segments, ordinals))
    })?;
    for store in std::mem::take(&mut changes.created.stores) {
        rayon::spawn(move || drop(store));
    }
    changes.load_created(missing, import.as_deref());
    Ok(())
}

/// Reads what a push sends of the new instances whose values were left in
/// their store files: all of those the `import` does not bring, and of the
/// others what it leaves to set afterwards.
fn read_created(
    changes: &mut EditorChangeSet,
    mut import: Option<&mut EditorBinaryImport>,
    stores_root: &Path,
) -> Result<()> {
    let ids = Arc::clone(&changes.created.ids);
    for CreatedStore {
        service, document, ..
    } in &mut changes.created.stores
    {
        let created = &ids[service];
        if !crate::settings::equivalence::unread_ids(document).any(|id| created.contains(id)) {
            continue;
        }
        let import = import.as_deref_mut();
        let kept = import.and_then(|import| {
            let brought = brought_by_import(document, service, import);
            Some((brought, import.kept_rows.remove(service)?))
        });
        let made = |row: &usize| {
            created.contains(&document.instances[*row].settings_id)
                && !(kept.as_ref()).is_some_and(|(brought, _)| brought[*row])
        };
        let made = (0..document.instances.len()).filter(made).collect();
        read_left_rows(document, made, (stores_root, service))?;
        if let Some((_, kept)) = kept {
            *document = Arc::new(kept.materialize(document)?);
        }
    }
    Ok(())
}

/// Reads those of the instances at `rows` that `document` left in the store
/// file of its service.
fn read_left_rows(
    document: &mut Arc<SettingsBytecode>,
    mut rows: Vec<usize>,
    (stores_root, service): (&Path, &str),
) -> Result<()> {
    rows.retain(|row| {
        crate::settings::held::stands_unchanged(&document.instances[*row].properties)
    });
    if rows.is_empty() {
        return Ok(());
    }
    rows.sort_unstable();
    let store = store_bytes(stores_root, service)?;
    crate::settings::equivalence::read_rows(Arc::make_mut(document), &store, &rows)
}

/// Tells of the new instances below those that `is_brought` by no import, which
/// Studio makes one by one.
pub(crate) fn tell_of_created(
    changes: &mut EditorChangeSet,
    stores_root: &Path,
    is_brought: impl Fn(&str, &[String], &[usize]) -> bool,
) -> Result<()> {
    let database = rbx_reflection_database::get().context("Failed to load Roblox reflection DB")?;
    let mut stores = std::mem::take(&mut changes.created.stores);
    for CreatedStore {
        service,
        document,
        untold,
        ..
    } in &mut stores
    {
        let brought = (changes.instance_changes.iter())
            .filter(|change| change.service == *service)
            .flat_map(|change| &change.instances)
            .filter(|row| is_brought(service, &row.path_segments, &row.path_ordinals))
            .map(|row| row.settings_id.as_str())
            .collect::<HashSet<_>>();
        let rows = &document.instances;
        let roots = (rows.iter().zip(&*untold))
            .filter_map(|(row, untold)| row.parent_index.filter(|_| *untold))
            .filter(|above| !untold[*above] && !brought.contains(&*rows[*above].settings_id))
            .collect::<HashSet<_>>();
        if roots.is_empty() {
            continue;
        }
        let children = settings_children_by_parent(document);
        let mut below = Vec::new();
        for root in roots {
            for &child in &children[root] {
                crate::bytecode::edit::collect_settings_subtree_preorder(
                    &children, child, &mut below,
                );
            }
        }
        read_left_rows(document, below.clone(), (stores_root, service))?;
        let rows = &document.instances;
        let ids = below.iter().map(|&row| rows[row].settings_id.clone());
        let filter = EditorPropertyFilter {
            service_settings_ids: [(service.clone(), ids.collect())].into(),
            ..Default::default()
        };
        let mut told = EditorChangeSet::default();
        append_editor_target_changes(
            &mut told,
            document,
            service,
            &filter,
            EditorTargetChangeOptions {
                upsert_instances: true,
                properties: false,
                property_scope: EditorPropertyScope::All,
                database,
                outside_references: None,
                created: None,
                untold: &[],
            },
        );
        for change in told.instance_changes {
            let mut rows = change.instances;
            rows.retain(|row| !row.anchor_only);
            for row in &mut rows {
                row.recreate = true;
                (changes.places).stand(&row.path_segments, &mut row.path_ordinals);
            }
            push_editor_instance_change(changes, &change.mode, service, false, rows);
        }
        let known = (changes.source_changes.iter())
            .filter(|change| change.service == *service)
            .filter_map(|change| change.settings_id.clone())
            .collect::<HashSet<_>>();
        for mut change in told.source_changes {
            if !(change.settings_id.as_ref()).is_some_and(|id| known.contains(id)) {
                (changes.places).stand(&change.path_segments, &mut change.path_ordinals);
                changes.source_changes.push(change);
            }
        }
        for row in below {
            untold[row] = false;
        }
    }
    changes.created.stores = stores;
    Ok(())
}

fn materialize_native_property_changes(
    changes: &mut EditorChangeSet,
    import: Option<&EditorBinaryImport>,
    src_root: &Path,
) -> Result<()> {
    let filter = std::mem::take(&mut changes.created.filter);
    if changes.native_property_documents.is_empty() && changes.created.stores.is_empty() {
        return Ok(());
    }
    let started = Instant::now();
    let database = rbx_reflection_database::get().context("Failed to load Roblox reflection DB")?;
    let whole = EditorPropertyFilter::default();
    let outside_references = outside_reference_paths(src_root, None);
    let named = changes.property_changes.len();
    let ids = Arc::clone(&changes.created.ids);
    let created = (changes.created.stores.iter()).map(|store| {
        let ids = &ids[&store.service];
        let place = (store.service.clone(), Arc::clone(&store.document));
        (place, &filter, Some(CreatedRows { ids, alone: true }))
    });
    let replaced = std::mem::take(&mut changes.native_property_documents);
    let replaced = replaced.into_iter().map(|store| (store, &whole, None));
    for ((service, document), filter, created) in replaced.chain(created.collect::<Vec<_>>()) {
        append_editor_target_changes(
            changes,
            &document,
            &service,
            filter,
            EditorTargetChangeOptions {
                upsert_instances: false,
                properties: true,
                property_scope: EditorPropertyScope::Imported(import),
                database,
                outside_references: Some(&outside_references),
                created,
                untold: &[],
            },
        );
    }
    for change in &mut changes.property_changes[named..] {
        changes.places.name(change);
    }
    changes.strip_unchanged_native_root_properties();
    log_editor_collection_timing("native supplemental properties", started);
    Ok(())
}

fn collect_settings_file_change(
    args: &PushEditorChangesArgs,
    path: &Path,
    service: &str,
    property_filter: &EditorPropertyFilter,
    changed_services: &mut EditorChangedServices,
) -> bool {
    if !path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(is_service_settings_file_name)
    {
        return false;
    }
    if args.upsert_instances_only {
        changed_services.target_upsert.insert(service.to_string());
        changed_services.settings.insert(service.to_string());
    } else {
        changed_services.settings.insert(service.to_string());
        if !property_filter.is_active() {
            changed_services.reconcile.insert(service.to_string());
        } else if property_filter.has_target_ids() {
            changed_services.target_upsert.insert(service.to_string());
        }
    }
    true
}

/// What a push of a plain folder sends, made from documents a reconcile
/// prepared instead of the stores on disk.
#[cfg(test)]
pub(crate) fn collect_prepared_editor_changes(
    args: &PushEditorChangesArgs,
    mut prepared: PreparedEditorDocuments,
) -> Result<EditorChangeSet> {
    let (project_root, src_root) = editor_project_roots(args)?;
    collect_editor_changes_with_link_enforcement_and_documents(
        args,
        &project_root,
        &src_root,
        &LinkEnforcement::default(),
        &mut prepared,
    )
}

fn collect_editor_changes_with_link_enforcement(
    args: &PushEditorChangesArgs,
    project_root: &Path,
    src_root: &Path,
    link_enforcement: &LinkEnforcement,
) -> Result<EditorChangeSet> {
    collect_editor_changes_with_link_enforcement_and_documents(
        args,
        project_root,
        src_root,
        link_enforcement,
        &mut PreparedEditorDocuments::default(),
    )
}

fn load_editor_service_document(
    (service, src_root): (&str, &Path),
    documents: &mut HashMap<String, Option<Arc<SettingsBytecode>>>,
    prepared_documents: &mut HashMap<String, Arc<SettingsBytecode>>,
    read: &mut bulk::DocumentsRead,
    (first, left): ((&Path, Option<ChangedPathKind>), &[bulk::InspectedPath]),
) -> Result<()> {
    if documents.contains_key(service) {
        return Ok(());
    }
    let phase_started = Instant::now();
    let document = match prepared_documents.remove(service) {
        Some(document) => Some(document),
        None => read.load((service, src_root), first, left)?,
    };
    documents.insert(service.to_string(), document);
    log_editor_collection_timing("settings decode", phase_started);
    Ok(())
}

fn unique_editor_canonical_path(
    src_root: &Path,
    absolute_path: PathBuf,
    seen_paths: &mut HashSet<String>,
) -> Option<(PathBuf, String)> {
    if !seen_paths.insert(path_key(&absolute_path)) {
        return None;
    }
    let service = service_from_changed_path(src_root, &absolute_path)?;
    Some((absolute_path, service))
}

fn filter_virtual_native_script_paths(
    project_root: &Path,
    src_root: &Path,
    link_enforcement: &LinkEnforcement,
    explicit_targets: &EditorPropertyFilter,
    prepared_documents: &PreparedEditorDocuments,
    enforced_changed_paths: Vec<PathBuf>,
) -> Result<Vec<PathBuf>> {
    let Some(virtual_files) = prepared_documents.virtual_files.as_deref() else {
        return Ok(enforced_changed_paths);
    };
    let can_skip_mapped = link_enforcement.read_only_packages.is_empty()
        && !explicit_targets.has_target_ids()
        && !prepared_documents.native_services.is_empty();
    let mapped_native_scripts: HashSet<String> = if can_skip_mapped {
        let native_docs: Vec<(&String, &Arc<SettingsBytecode>)> = prepared_documents
            .native_services
            .iter()
            .filter_map(|service| {
                prepared_documents
                    .documents
                    .get(service)
                    .map(|doc| (service, doc))
            })
            .collect();
        let collect_mapped_service = |(service, doc): &(&String, &Arc<SettingsBytecode>)| {
            let children = settings_children_by_parent(doc);
            crate::editor::paths::build_editor_source_paths_by_index_with_children(
                doc,
                service,
                &src_root.join(service),
                &children,
            )
            .into_iter()
            .flatten()
            .map(|path| {
                virtual_files
                    .relative_key(&path)
                    .unwrap_or_else(|| path_key(&crate::system::files::strip_extended_prefix(path)))
            })
            .collect::<Vec<_>>()
        };
        if native_docs.len() > 1 {
            native_docs
                .par_iter()
                .flat_map(collect_mapped_service)
                .collect()
        } else {
            native_docs
                .iter()
                .flat_map(collect_mapped_service)
                .collect()
        }
    } else {
        HashSet::new()
    };
    let mut kept = Vec::with_capacity(enforced_changed_paths.len());
    for changed_path in enforced_changed_paths {
        let abs = absolutize_under(project_root, &changed_path);
        if can_skip_mapped
            && let Some(rel_key) = virtual_files.relative_key(&abs)
            && (virtual_files.is_dir_key(&rel_key) || mapped_native_scripts.contains(&rel_key))
        {
            continue;
        }
        kept.push(changed_path);
    }
    Ok(kept)
}

#[derive(Clone, Copy, PartialEq)]
enum ChangedPathKind {
    File,
    Directory,
    Other,
}

/// Pre-resolves canonical paths for unique parent directories of virtual paths
/// top-down from `project_root`, so missing virtual directory subtrees are
/// resolved without per-file filesystem syscalls.
fn build_virtual_canonical_dirs(
    project_root: &Path,
    changed_paths: &[PathBuf],
    virtual_files: &crate::editor::types::VirtualStageFiles,
) -> HashMap<PathBuf, (PathBuf, bool)> {
    let mut dirs: HashMap<PathBuf, (PathBuf, bool)> = HashMap::new();
    let root_canonical = canonical_path(project_root)
        .map(strip_extended_prefix)
        .unwrap_or_else(|_| strip_extended_prefix(project_root.to_path_buf()));
    dirs.insert(project_root.to_path_buf(), (root_canonical, true));
    let mut stack = Vec::new();
    for changed_path in changed_paths {
        let absolute = absolutize_under(project_root, changed_path);
        if virtual_files.relative_key(&absolute).is_none() {
            continue;
        }
        let Some(parent) = absolute.parent() else {
            continue;
        };
        if dirs.contains_key(parent) {
            continue;
        }
        stack.clear();
        let mut cursor = parent;
        while !dirs.contains_key(cursor) {
            stack.push(cursor.to_path_buf());
            match cursor.parent() {
                Some(next) if next != cursor => cursor = next,
                _ => break,
            }
        }
        let (mut base_canon, mut base_exists) =
            dirs.get(cursor)
                .cloned()
                .unwrap_or_else(|| match canonical_path(cursor) {
                    Ok(c) => (strip_extended_prefix(c), true),
                    Err(_) => (strip_extended_prefix(cursor.to_path_buf()), false),
                });
        for dir in stack.iter().rev() {
            let entry = if base_exists {
                match canonical_path(dir) {
                    Ok(c) => (strip_extended_prefix(c), true),
                    Err(_) => {
                        let joined = match dir.file_name() {
                            Some(name) => base_canon.join(name),
                            None => strip_extended_prefix(dir.clone()),
                        };
                        (joined, false)
                    }
                }
            } else {
                let joined = match dir.file_name() {
                    Some(name) => base_canon.join(name),
                    None => strip_extended_prefix(dir.clone()),
                };
                (joined, false)
            };
            base_canon = entry.0.clone();
            base_exists = entry.1;
            dirs.insert(dir.clone(), entry);
        }
    }
    dirs
}

/// A changed path as the collection reads it: its canonical form, what
/// stands there, and a script's text. A file or folder the stage holds only
/// in memory is read from there, at the place it would have on disk.
fn inspect_editor_changed_path(
    project_root: &Path,
    changed_path: &Path,
    virtual_files: Option<&crate::editor::types::VirtualStageFiles>,
    virtual_dirs: Option<&HashMap<PathBuf, (PathBuf, bool)>>,
) -> (
    PathBuf,
    Option<ChangedPathKind>,
    Option<std::io::Result<String>>,
) {
    let is_script = |path: &Path| {
        path.extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| matches!(extension, "lua" | "luau"))
    };
    let held = virtual_files.and_then(|files| {
        let absolute = absolutize_under(project_root, changed_path);
        let key = files.relative_key(&absolute)?;
        if files.is_dir_key(&key) {
            return Some((absolute, ChangedPathKind::Directory, None));
        }
        let bytes = files.file_bytes_by_key(&key)?;
        let source = String::from_utf8(bytes.to_vec())
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error));
        Some((absolute, ChangedPathKind::File, Some(source)))
    });
    if let Some((absolute, kind, source)) = held {
        if let Some(dirs) = virtual_dirs
            && let Some(parent) = absolute.parent()
            && let Some((parent_canon, parent_exists)) = dirs.get(parent)
        {
            if !*parent_exists {
                let path = match absolute.file_name() {
                    Some(name) => parent_canon.join(name),
                    None => parent_canon.clone(),
                };
                return (path, Some(kind), source);
            }
            if let Ok(canonical) = canonical_path(&absolute) {
                return (strip_extended_prefix(canonical), Some(kind), source);
            }
            let path = match absolute.file_name() {
                Some(name) => parent_canon.join(name),
                None => parent_canon.clone(),
            };
            return (path, Some(kind), source);
        }
        let mut existing = absolute.as_path();
        let mut below = Vec::new();
        let canonical = loop {
            if let Ok(canonical) = canonical_path(existing) {
                break strip_extended_prefix(canonical);
            }
            match (existing.parent(), existing.file_name()) {
                (Some(parent), Some(name)) => {
                    below.push(name);
                    existing = parent;
                }
                _ => break strip_extended_prefix(existing.to_path_buf()),
            }
        };
        let path = below
            .iter()
            .rev()
            .fold(canonical, |path, name| path.join(name));
        return (path, Some(kind), source);
    }
    let absolute_path = canonical_editor_changed_path(project_root, changed_path);
    let metadata = fs::metadata(&absolute_path).ok();
    let kind = metadata.map(|metadata| {
        if metadata.is_dir() {
            ChangedPathKind::Directory
        } else if metadata.is_file() {
            ChangedPathKind::File
        } else {
            ChangedPathKind::Other
        }
    });
    let source = (kind == Some(ChangedPathKind::File) && is_script(&absolute_path))
        .then(|| fs::read_to_string(&absolute_path));
    (absolute_path, kind, source)
}

type InspectedChangedPath = (
    PathBuf,
    Option<ChangedPathKind>,
    Option<std::io::Result<String>>,
);

fn inspect_enforced_changed_paths(
    args: &PushEditorChangesArgs,
    project_root: &Path,
    src_root: &Path,
    link_enforcement: &LinkEnforcement,
    explicit_targets: &EditorPropertyFilter,
    prepared_documents: &PreparedEditorDocuments,
) -> Result<(bool, Vec<InspectedChangedPath>)> {
    let phase_started = Instant::now();
    let mut changed_paths = expand_editor_changed_paths(args)?;
    let full_reconcile = changed_paths.is_empty();
    if full_reconcile {
        changed_paths = collect_editor_full_paths(src_root)?;
    }
    let enforced_changed_paths =
        apply_link_enforcement_to_changed_paths(project_root, link_enforcement, changed_paths)?;
    log_editor_collection_timing("changed paths", phase_started);
    let phase_started = Instant::now();
    let enforced_changed_paths = filter_virtual_native_script_paths(
        project_root,
        src_root,
        link_enforcement,
        explicit_targets,
        prepared_documents,
        enforced_changed_paths,
    )?;
    log_editor_collection_timing("script paths held in stores", phase_started);
    let phase_started = Instant::now();
    let held_files = prepared_documents.virtual_files.as_deref();
    let virtual_dirs = held_files
        .map(|files| build_virtual_canonical_dirs(project_root, &enforced_changed_paths, files));
    let mut inspected_paths = enforced_changed_paths
        .par_iter()
        .map(|changed_path| {
            inspect_editor_changed_path(
                project_root,
                changed_path,
                held_files,
                virtual_dirs.as_ref(),
            )
        })
        .collect::<Vec<_>>();
    order_scripts_before_those_below(&mut inspected_paths, src_root);
    if inspected_paths.iter().any(|(_, kind, _)| kind.is_none()) {
        // A script whose file took another name of the same script stays.
        let place = |path: &Path| script_place(src_root, path).map(|place| place_key(&place));
        let held = (inspected_paths.iter())
            .filter(|(_, kind, _)| *kind == Some(ChangedPathKind::File))
            .filter_map(|(path, ..)| place(path))
            .collect::<HashSet<_>>();
        inspected_paths.retain(|(path, kind, _)| {
            let is_apart = || {
                let folder = path.parent().unwrap_or(src_root);
                crate::project::config::cached_script_naming(folder).apart
            };
            kind.is_some() || !place(path).is_some_and(|place| held.contains(&place)) || is_apart()
        });
    }
    log_editor_collection_timing("path inspection", phase_started);
    Ok((full_reconcile, inspected_paths))
}

type ServiceDocumentMap = HashMap<String, Option<Arc<SettingsBytecode>>>;

/// Gives `document` the scripts it lacks above the one at `path`, for which
/// the project has files: a project that never pulled a service has no store
/// that knows them.
fn ensure_scripts_above(
    document: &mut SettingsBytecode,
    (src_root, path): (&Path, &Path),
    spec: &crate::editor::types::EditorSourcePathSpec,
    reserved: &dyn Fn(&str) -> bool,
    index: &mut EditorDocumentIndex,
) -> Result<()> {
    if index.holds_parents(document, spec) {
        return Ok(());
    }
    let service_dir = src_root.join(&spec.service);
    let folders = (path.ancestors().skip(1)).take_while(|folder| **folder != *service_dir);
    let scripts = folders.filter_map(script_of_folder).collect::<Vec<_>>();
    for script in scripts.iter().rev().filter(|script| *script != path) {
        if let Some(spec) = infer_editor_source_path_spec(src_root, &spec.service, script)
            && index.source_target(document, &spec).is_none()
        {
            ensure_editor_source_target_with_index(document, &spec, reserved, index)?;
        }
    }
    Ok(())
}

fn record_ensured_source_changes(
    service: &str,
    spec: &crate::editor::types::EditorSourcePathSpec,
    target: &EditorSourceTarget,
    ensured_instances: (Vec<EditorInstanceDescriptor>, Vec<EditorInstanceDescriptor>),
    (document, index_children, has_settings_before): (&SettingsBytecode, &[Vec<usize>], bool),
    (store_referrers, changes, changed_services): (
        &mut HashMap<String, bulk::StoreReferrers>,
        &mut EditorChangeSet,
        &mut EditorChangedServices,
    ),
) {
    let (upsert_instances, replace_instances) = ensured_instances;
    if let Some(run_context) = spec.run_context.as_ref() {
        let row = (document.instances.iter())
            .find(|instance| target.settings_id.as_ref() == Some(&instance.settings_id));
        let context = row
            .and_then(|row| row.properties.get("RunContext"))
            .cloned();
        let context = context.unwrap_or_else(|| editor_run_context_value(run_context));
        let mut properties = Map::new();
        properties.insert("RunContext".to_string(), context);
        changes.property_changes.push(EditorPropertyChange {
            service: service.to_string(),
            settings_id: target.settings_id.clone(),
            path_segments: target.path_segments.clone(),
            path_ordinals: target.path_ordinals.clone(),
            class_name: target.class_name.clone(),
            properties,
            reset_properties: Vec::new(),
            attributes: Map::new(),
            deleted_attributes: Vec::new(),
            ..Default::default()
        });
    }
    changed_services.dirty.insert(service.to_string());
    if !upsert_instances.is_empty() {
        changes.instance_changes.push(EditorInstanceChange {
            mode: "upsertInstances".to_string(),
            service: service.to_string(),
            allow_deletes: false,
            instances: upsert_instances,
            preserve_instances: Vec::new(),
        });
    }
    if !replace_instances.is_empty() {
        if has_settings_before && let Some(target_settings_id) = target.settings_id.as_deref() {
            bulk::repair_references(
                store_referrers,
                changes,
                document,
                service,
                index_children,
                target_settings_id,
            );
        }
        changes.instance_changes.push(EditorInstanceChange {
            mode: "replaceInstances".to_string(),
            service: service.to_string(),
            allow_deletes: false,
            instances: replace_instances,
            preserve_instances: Vec::new(),
        });
    }
}

/// Whether something below the script at `index` is neither a script nor a
/// Folder that a folder of scripts makes.
fn holds_more_than_scripts(
    document: &SettingsBytecode,
    children: &[Vec<usize>],
    index: usize,
) -> bool {
    let mut below = Vec::new();
    crate::bytecode::edit::collect_settings_subtree_preorder(children, index, &mut below);
    !below.iter().all(|row| {
        let row = &document.instances[*row];
        is_lua_source_class(&row.class_name)
            || row.class_name == "Folder" && crate::settings::equivalence::is_as_new(row)
    })
}

/// Whether a script below the one at `index` has a file that is not among the
/// `deleted` ones.
fn holds_kept_script(
    document: &SettingsBytecode,
    children: &[Vec<usize>],
    index: usize,
    service_dir: &Path,
    deleted: &HashSet<String>,
) -> bool {
    if children[index].is_empty() {
        return false;
    }
    let mut below = Vec::new();
    crate::bytecode::edit::collect_settings_subtree_preorder(children, index, &mut below);
    let service = &document.instances[0].class_name;
    let files = crate::editor::paths::selected_editor_source_paths(
        document,
        service,
        service_dir,
        &below[1..],
    );
    // The folder of the services can be named with a `.` in it.
    let is_deleted = |file: &Path| {
        let file = file.components().collect::<PathBuf>();
        deleted.contains(&path_key(&file))
    };
    (files.into_iter().flatten()).any(|file| {
        !is_deleted(&file)
            && !crate::automation::reconcile::other_file_form(&file)
                .is_some_and(|other| is_deleted(&other))
    })
}

fn excluded_by_target_filter(
    args: &PushEditorChangesArgs,
    explicit_targets: &EditorPropertyFilter,
    source_scopes: &PushScopes,
    service: &str,
    protected_path: Option<(&[String], &[usize])>,
) -> bool {
    explicit_targets.has_target_ids()
        && !args.targets_extend_paths
        && !protected_path.is_some_and(|(segments, ordinals)| {
            source_path_within_filter(
                source_scopes.get(service).map_or(&[], Vec::as_slice),
                &push_scope(service, segments, ordinals),
            )
        })
}

fn ensure_service_scope_and_index(
    service: &str,
    explicit_targets: &EditorPropertyFilter,
    documents: &ServiceDocumentMap,
    source_scopes: &mut PushScopes,
    source_children: &mut HashMap<String, EditorDocumentIndex>,
    files: Option<&Arc<crate::editor::types::VirtualStageFiles>>,
    gone: &Arc<HashSet<PathBuf>>,
) {
    if explicit_targets.has_target_ids() {
        source_scopes.entry(service.to_string()).or_insert_with(|| {
            let mut scopes = Vec::new();
            if let Some(Some(document)) = documents.get(service) {
                append_target_scopes(&mut scopes, service, document, explicit_targets);
            }
            scopes
        });
    }
    source_children
        .entry(service.to_string())
        .or_insert_with(|| {
            let document = documents.get(service).and_then(Option::as_ref);
            let index = document.map(|document| EditorDocumentIndex::new(document));
            let mut index = index.unwrap_or_default();
            index.files = files.cloned();
            index.gone = Arc::clone(gone);
            index
        });
}

fn collect_directory_target_change(
    (kind, absolute_path, src_root, service): (Option<ChangedPathKind>, &Path, &Path, &str),
    (prepared_documents, documents, source_children): (
        &PreparedEditorDocuments,
        &ServiceDocumentMap,
        &HashMap<String, EditorDocumentIndex>,
    ),
    (link_enforcement, full_reconcile): (&LinkEnforcement, bool),
    (changes, property_filter, changed_services): (
        &mut EditorChangeSet,
        &mut EditorPropertyFilter,
        &mut EditorChangedServices,
    ),
) -> bool {
    if !(kind == Some(ChangedPathKind::Directory)
        || prepared_documents
            .instance_paths
            .contains(&path_key(absolute_path)))
    {
        return false;
    }
    let Some(document) = documents.get(service).and_then(Option::as_ref) else {
        return false;
    };
    let Some(target) = editor_directory_target(
        document,
        &source_children[service].children,
        service,
        &src_root.join(service),
        absolute_path,
    ) else {
        return false;
    };
    if read_only_changed_path(
        link_enforcement,
        service,
        Some((&target.path_segments, &target.path_ordinals)),
        full_reconcile,
        changed_services,
    ) {
        return true;
    }
    changed_services.record_scope(
        full_reconcile,
        service,
        Some((&target.path_segments, &target.path_ordinals)),
    );
    if prepared_documents
        .whole_instance_paths
        .contains(&path_key(absolute_path))
    {
        changes.whole_instances.push((
            service.to_string(),
            EditorInstancePath {
                path_segments: target.path_segments.clone(),
                path_ordinals: target.path_ordinals.clone(),
                ..Default::default()
            },
        ));
    }
    let above = (target.above.iter())
        .map(|index| &document.instances[*index])
        .filter(|instance| !is_lua_source_class(&instance.class_name))
        .map(|instance| &instance.settings_id)
        .filter(|id| prepared_documents.adopted.contains(*id));
    (changed_services.made).extend(above.map(|id| (service.to_string(), id.clone())));
    property_filter.add_service_ids(service, target.settings_ids);
    changed_services.settings.insert(service.to_string());
    changed_services.target_upsert.insert(service.to_string());
    true
}

/// The `target`, unless it is one of the `turned` scripts of its service. That one
/// is what Studio has then, so that one of its file's kind replaces it.
fn not_turned(
    (target, turned): (
        Option<EditorSourceTarget>,
        Option<&mut crate::project::config::ScriptKinds>,
    ),
    (documents, indexes): (
        &mut ServiceDocumentMap,
        &HashMap<String, EditorDocumentIndex>,
    ),
    (read, src_root): (&mut bulk::DocumentsRead, &Path),
) -> Result<Option<EditorSourceTarget>> {
    let id = target
        .as_ref()
        .and_then(|target| target.settings_id.as_deref());
    let was = turned
        .zip(id)
        .and_then(|(turned, id)| turned.remove_entry(id));
    let Some((target, was)) = target.as_ref().zip(was) else {
        return Ok(target);
    };
    let service = target.service.as_str();
    read.for_edit(documents, src_root, service)?;
    let document = documents.get_mut(service).and_then(Option::as_mut);
    let document = Arc::make_mut(document.context("The script's store is not loaded")?);
    let row = document_instance_index_by_settings_id(document, &was.0);
    crate::project::config::turn_back(document, &HashMap::from([was]));
    if let Some((index, row)) = indexes.get(service).zip(row) {
        index.class_changed(document, row);
    }
    Ok(None)
}

/// Has the edited stores keep the kind of the `turned` scripts that do not go to
/// Studio.
fn keep_kinds(
    turned: &HashMap<String, crate::project::config::ScriptKinds>,
    documents: &mut ServiceDocumentMap,
    read: &bulk::DocumentsRead,
) {
    for (service, kinds) in turned.iter().filter(|(_, kinds)| !kinds.is_empty()) {
        let document = documents.get_mut(service).and_then(Option::as_mut);
        if let Some(document) = document.filter(|_| read.is_for_edit(service)) {
            crate::project::config::turn_back(Arc::make_mut(document), kinds);
        }
    }
}

/// The files that go to Studio together with the one `spec` names. None for one
/// that is gone, with the changed files `standing` then, where its instance goes
/// on with one of these.
fn files_beside(
    spec: Option<&crate::editor::types::EditorSourcePathSpec>,
    (documents, indexes): (&ServiceDocumentMap, &HashMap<String, EditorDocumentIndex>),
    (service, src_root): (&str, &Path),
    standing: Option<&HashSet<String>>,
    adopted: &HashSet<String>,
) -> Option<Vec<PathBuf>> {
    let document = documents.get(service).and_then(Option::as_ref);
    let Some(((spec, index), document)) = spec.zip(indexes.get(service)).zip(document) else {
        return Some(Vec::new());
    };
    match standing {
        Some(standing) => (!bulk::goes_on(document, index, spec, standing)).then(Vec::new),
        None => Some(index.files_alike(document, spec, (service, src_root), adopted)),
    }
}

/// Has Studio tell the new scripts from others of their name as it makes them,
/// not by the places that their texts go to.
fn name_new_scripts(
    changes: &EditorChangeSet,
    adopted: &HashSet<String>,
    (documents, indexes): (&ServiceDocumentMap, &HashMap<String, EditorDocumentIndex>),
    (property_filter, changed_services): (&mut EditorPropertyFilter, &mut EditorChangedServices),
) {
    let mut new_scripts = HashMap::<_, HashSet<_>>::new();
    for change in (changes.source_changes.iter()).filter(|change| !change.deleted) {
        if let Some(id) = change
            .settings_id
            .as_ref()
            .filter(|id| adopted.contains(*id))
        {
            let of_service = new_scripts.entry(&change.service).or_default();
            of_service.insert(id.as_str());
        }
    }
    for (service, ids) in new_scripts {
        let document = documents.get(service).and_then(Option::as_ref);
        let Some((document, index)) = document.zip(indexes.get(service)) else {
            continue;
        };
        let rows = (document.instances.iter().enumerate())
            .filter(|(_, instance)| ids.contains(instance.settings_id.as_str()));
        let is_whole = changed_services.target_upsert.contains(service);
        let beside = rows.filter(|(row, _)| is_whole || index.shares_name(document, *row));
        let beside = beside.map(|(_, instance)| instance.settings_id.clone());
        let beside = beside.collect::<Vec<_>>();
        if !beside.is_empty() {
            property_filter.add_service_ids(service, beside);
            changed_services.settings.insert(service.clone());
            changed_services.target_upsert.insert(service.clone());
        }
    }
}

pub(crate) fn collect_editor_changes_with_link_enforcement_and_documents(
    args: &PushEditorChangesArgs,
    project_root: &Path,
    src_root: &Path,
    link_enforcement: &LinkEnforcement,
    prepared_documents: &mut PreparedEditorDocuments,
) -> Result<EditorChangeSet> {
    // A source root of `.` leaves that in the paths made of it.
    let src_root = &*src_root.components().collect::<PathBuf>();
    let mut property_filter = EditorPropertyFilter::from_args(args)?;
    let explicit_targets = property_filter.clone();
    let mut source_scopes = PushScopes::new();
    let mut changes = EditorChangeSet {
        native_property_documents: prepared_documents
            .native_services
            .iter()
            .filter_map(|service| {
                prepared_documents
                    .documents
                    .get(service)
                    .map(|document| (service.clone(), Arc::clone(document)))
            })
            .collect(),
        virtual_files: prepared_documents.virtual_files.clone(),
        created: super::types::CreatedStores {
            ids: Arc::clone(&prepared_documents.created),
            ..Default::default()
        },
        ..EditorChangeSet::default()
    };
    let mut documents: HashMap<String, Option<Arc<SettingsBytecode>>> = HashMap::new();
    let mut source_children: HashMap<String, EditorDocumentIndex> = HashMap::new();
    let mut stood_for = bulk::StoodFor::new();
    let mut changed_services = EditorChangedServices::default();
    let mut seen_paths = HashSet::new();
    let mut retired_ids: HashMap<String, HashSet<String>> = HashMap::new();
    // A staged push is undone by the entry of its sync.
    let mut snapshots = bulk::HistorySnapshots::kept(args.link_project_root.is_none());
    let mut read = bulk::DocumentsRead::default();
    let mut store_references = HashMap::new();
    let mut store_referrers = HashMap::new();
    let mut gone_folders = HashMap::<String, Vec<String>>::new();

    let (full_reconcile, mut inspected_paths) = inspect_enforced_changed_paths(
        args,
        project_root,
        src_root,
        link_enforcement,
        &explicit_targets,
        prepared_documents,
    )?;
    let deleted = (inspected_paths.iter())
        .filter(|(_, kind, _)| kind.is_none())
        .map(|(path, ..)| path_key(path))
        .collect::<HashSet<_>>();
    let is_apart = crate::project::config::cached_script_naming(src_root).apart;
    let gone = (inspected_paths.iter()).filter(|(_, kind, _)| is_apart && kind.is_none());
    let gone = Arc::new(gone.map(|(path, ..)| path.clone()).collect::<HashSet<_>>());
    let standing = (inspected_paths.iter())
        .filter(|(_, kind, _)| !deleted.is_empty() && *kind == Some(ChangedPathKind::File))
        .map(|(path, ..)| path_key(path))
        .collect::<HashSet<_>>();
    let phase_started = Instant::now();
    let mut next = 0;
    while next < inspected_paths.len() {
        let at = next;
        next += 1;
        let (absolute_path, kind, mut prefetched_source) = std::mem::take(&mut inspected_paths[at]);
        let Some((absolute_path, service)) =
            unique_editor_canonical_path(src_root, absolute_path, &mut seen_paths)
        else {
            continue;
        };

        load_editor_service_document(
            (&service, src_root),
            &mut documents,
            &mut prepared_documents.documents,
            &mut read,
            ((&absolute_path, kind), &inspected_paths[next..]),
        )?;
        if collect_settings_file_change(
            args,
            &absolute_path,
            &service,
            &property_filter,
            &mut changed_services,
        ) {
            continue;
        }
        ensure_service_scope_and_index(
            &service,
            &explicit_targets,
            &documents,
            &mut source_scopes,
            &mut source_children,
            prepared_documents.virtual_files.as_ref(),
            &gone,
        );

        if collect_directory_target_change(
            (kind, &absolute_path, src_root, &service),
            (prepared_documents, &documents, &source_children),
            (link_enforcement, full_reconcile),
            (&mut changes, &mut property_filter, &mut changed_services),
        ) {
            continue;
        }

        let left = inspected_paths[next..].iter().map(|(path, ..)| &**path);
        read.give_contexts(
            &documents,
            &mut source_children,
            (&service, src_root),
            std::iter::once(&*absolute_path).chain(left),
        )?;
        let mut mapped_target = documents
            .get(&service)
            .and_then(Option::as_ref)
            .zip(source_children.get(&service))
            .and_then(|(document, index)| {
                bulk::script_of(
                    document,
                    (&service, src_root),
                    &absolute_path,
                    index,
                    &stood_for,
                )
            })
            .map(|(_, target)| target);

        let exists_as_file = kind == Some(ChangedPathKind::File);
        let inferred_spec = infer_editor_source_path_spec(src_root, &service, &absolute_path);
        let Some(alike) = files_beside(
            inferred_spec.as_ref(),
            (&documents, &source_children),
            (&service, src_root),
            (!exists_as_file).then_some(&standing),
            &prepared_documents.adopted,
        ) else {
            continue;
        };
        let alike = alike.into_iter();
        inspected_paths.extend(alike.map(|file| (file, Some(ChangedPathKind::File), None)));
        let protected_path = mapped_target
            .as_ref()
            .map(|target| {
                (
                    target.path_segments.as_slice(),
                    target.path_ordinals.as_slice(),
                )
            })
            .or_else(|| {
                inferred_spec
                    .as_ref()
                    .map(|spec| (spec.path_segments.as_slice(), &[][..]))
            });
        if excluded_by_target_filter(
            args,
            &explicit_targets,
            &source_scopes,
            &service,
            protected_path,
        ) {
            continue;
        }
        if read_only_changed_path(
            link_enforcement,
            &service,
            protected_path,
            full_reconcile && !(exists_as_file && mapped_target.is_some()),
            &mut changed_services,
        ) {
            continue;
        }
        changed_services.record_scope(full_reconcile, &service, protected_path);
        let is_sent = exists_as_file && inferred_spec.is_some();
        let turned = (prepared_documents.turned.get_mut(&service)).filter(|_| is_sent);
        mapped_target = not_turned(
            (mapped_target, turned),
            (&mut documents, &source_children),
            (&mut read, src_root),
        )?;
        if mapped_target.is_none()
            && exists_as_file
            && let Some(spec) = inferred_spec.as_ref()
        {
            if args.told.is_some()
                && args.sent_edit.is_none()
                && let Some(last_sync) = &args.last_sync
                && (absolute_path.strip_prefix(&args.project.project_root))
                    .is_ok_and(|path| last_sync.contains_key(path))
            {
                return Err(ScriptLeft.into());
            }
            read.for_edit(&mut documents, src_root, &service)?;
            let index = source_children
                .get_mut(&service)
                .expect("the service's index is built above");
            let snapshot = snapshots.of(&service);
            let settings_before = documents
                .get(&service)
                .and_then(Option::as_ref)
                .map(|document| snapshot.before_creating(document, index, spec))
                .transpose()?;
            let slot = documents
                .get_mut(&service)
                .expect("service document should be loaded");
            let document = Arc::make_mut(slot.get_or_insert_with(|| {
                Arc::new(SettingsBytecode {
                    version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
                    instances: Vec::new(),
                })
            }));
            let retired = &*retired_ids.entry(service.clone()).or_default();
            let reserved = &|id: &str| retired.contains(id);
            let added_from = document.instances.len();
            ensure_scripts_above(document, (src_root, &absolute_path), spec, reserved, index)?;
            let ensured = ensure_editor_source_target_with_index(document, spec, reserved, index)?;
            let target = ensured.target;
            if ensured.changed {
                record_ensured_source_changes(
                    &service,
                    spec,
                    &target,
                    (ensured.upsert_instances, ensured.replace_instances),
                    (document, &index.children, settings_before.is_some()),
                    (&mut store_referrers, &mut changes, &mut changed_services),
                );
                changes.history_entries.push(EditorHistoryEntry {
                    service: service.clone(),
                    source_path: Some(absolute_path.clone()),
                    settings_id: target.settings_id.clone(),
                    path_segments: target.path_segments.clone(),
                    path_ordinals: target.path_ordinals.clone(),
                    class_name: target.class_name.clone(),
                    source_key: Some(editor_source_key_from_target(&target)),
                    settings_before,
                });
                snapshot.created(document, added_from, target.settings_id.as_deref());
                bulk::forget_index(&mut source_children, &service, true);
            }
            mapped_target = Some(target);
        }

        if !exists_as_file
            && let Some(target) = mapped_target.as_ref()
            && is_lua_source_class(&target.class_name)
        {
            if !explicit_targets.has_target_ids()
                && inferred_spec.as_ref().is_some_and(|spec| !spec.is_init)
                && let Some(collected) = (bulk::DeletedScriptRun {
                    src_root,
                    service: &service,
                    full_reconcile,
                    link_enforcement,
                    instance_paths: &prepared_documents.instance_paths,
                    documents: &mut documents,
                    read: &mut read,
                    references: &mut store_references,
                    referrers: &mut store_referrers,
                    indexes: &mut source_children,
                    stood_for: &stood_for,
                    standing: &standing,
                    seen_paths: &mut seen_paths,
                    changed_services: &mut changed_services,
                    retired_ids: &mut retired_ids,
                    snapshots: &mut snapshots,
                    changes: &mut changes,
                })
                .collect(&absolute_path, &inspected_paths[at + 1..])?
            {
                next = at + 1 + collected;
                continue;
            }
            if let Some(settings_id) = target.settings_id.as_deref()
                && let Some(document) = documents.get_mut(&service).and_then(Option::as_mut)
                && let Some(index) =
                    bulk::instance_index(&store_referrers, document, &service, settings_id)
                && link_enforcement
                    .read_only_package_for_path(
                        &service,
                        &target.path_segments,
                        &target.path_ordinals,
                    )
                    .is_none()
            {
                read.for_edit(&mut documents, src_root, &service)?;
                let document = Arc::make_mut(
                    (documents.get_mut(&service).and_then(Option::as_mut))
                        .expect("the service's document is loaded above"),
                );
                let original_class = document.instances[index].class_name.clone();
                let children = &(source_children.get(&service))
                    .expect("the service's index is built above")
                    .children;
                let is_init = inferred_spec.as_ref().is_some_and(|spec| spec.is_init);
                let holds_kept = || {
                    let folder = src_root.join(&service);
                    holds_kept_script(document, children, index, &folder, &deleted)
                };
                // The folder of an `init` is an instance for as long as it is
                // there or holds what no deleted file does.
                let goes_with_folder = is_init
                    && !absolute_path.parent().is_some_and(Path::exists)
                    && !holds_more_than_scripts(document, children, index)
                    && !holds_kept();
                let stays_as_folder = is_init || holds_kept();
                if is_lua_source_class(&original_class) {
                    let snapshot = snapshots.of(&service);
                    changed_services.dirty.insert(service.clone());
                    let settings_before = if goes_with_folder {
                        (gone_folders.entry(service.clone()).or_default())
                            .push(settings_id.to_string());
                        bulk::know_referrers(&mut store_referrers, document, &service);
                        snapshot.before_changing_subtree(document, children, Some(index))?
                    } else if stays_as_folder {
                        let held = (source_children.get(&service))
                            .expect("the service's index is built above");
                        let children = &held.children;
                        let settings_before =
                            snapshot.before_changing_subtree(document, children, Some(index))?;
                        change_class(&mut document.instances[index], "Folder");
                        held.class_changed(document, index);
                        let mut descriptor = bulk::descriptor_for_known_path(
                            document,
                            children,
                            index,
                            target.path_segments.clone(),
                            target.path_ordinals.clone(),
                        )
                        .context("Failed to describe the replaced source instance")?;
                        descriptor.previous_class_name = Some(original_class.clone());
                        changes.instance_changes.push(EditorInstanceChange {
                            mode: "replaceInstances".to_string(),
                            service: service.clone(),
                            allow_deletes: false,
                            instances: vec![descriptor],
                            preserve_instances: Vec::new(),
                        });
                        bulk::repair_references(
                            &mut store_referrers,
                            &mut changes,
                            document,
                            &service,
                            children,
                            settings_id,
                        );
                        snapshot.touch([settings_id.to_string()]);
                        settings_before
                    } else {
                        let descriptor = editor_instance_descriptor_for_known_path(
                            document,
                            index,
                            target.path_segments.clone(),
                            target.path_ordinals.clone(),
                        )
                        .context("Failed to describe the deleted source instance")?;
                        let mut removed = Vec::new();
                        crate::bytecode::edit::collect_settings_subtree_preorder(
                            &settings_children_by_parent(document),
                            index,
                            &mut removed,
                        );
                        let removed_ids = (removed.iter())
                            .map(|removed| document.instances[*removed].settings_id.clone())
                            .collect::<Vec<_>>();
                        let settings_before = snapshot
                            .before_changing(document, removed_ids.iter().map(String::as_str))?;
                        let hits = editor_reference_hits(document, &service, settings_id);
                        let parent = (document.instances[index].parent_index)
                            .map(|parent| document.instances[parent].settings_id.clone());
                        let referring = bulk::referring_by_index(document, &removed);
                        (retired_ids.entry(service.clone()).or_default())
                            .extend(removed_ids.iter().cloned());
                        bulk::note_stood_for(
                            &mut stood_for,
                            document,
                            (&service, src_root),
                            index,
                            (source_children.get(&service))
                                .expect("the service's index is built above"),
                            &inspected_paths[next..],
                        );
                        remove_instances_at_indices(document, &[index], true)?;
                        store_referrers.remove(&service);
                        append_editor_reference_hit_repairs(
                            &mut changes,
                            &hits,
                            document,
                            &service,
                        );
                        changes.instance_changes.push(EditorInstanceChange {
                            mode: "deleteInstances".to_string(),
                            service: service.clone(),
                            allow_deletes: false,
                            instances: vec![descriptor],
                            preserve_instances: Vec::new(),
                        });
                        snapshot.touch(removed_ids.into_iter().chain(parent).chain(referring));
                        settings_before
                    };
                    changes.history_entries.push(EditorHistoryEntry {
                        service: service.clone(),
                        source_path: Some(absolute_path.clone()),
                        settings_id: Some(settings_id.to_string()),
                        path_segments: target.path_segments.clone(),
                        path_ordinals: target.path_ordinals.clone(),
                        class_name: original_class,
                        source_key: Some(editor_source_key_from_target(target)),
                        settings_before: Some(settings_before),
                    });
                    bulk::forget_index(&mut source_children, &service, stays_as_folder);
                }
            }
            continue;
        }

        let Some(target) = mapped_target else {
            continue;
        };

        let source = if exists_as_file {
            Some(
                prefetched_source
                    .take()
                    .unwrap_or_else(|| fs::read_to_string(&absolute_path))
                    .with_context(|| format!("Failed to read {}", absolute_path.display()))?,
            )
        } else {
            Some(String::new())
        };
        if exists_as_file && target.settings_id.is_some() && is_lua_source_class(&target.class_name)
        {
            changes.history_entries.push(EditorHistoryEntry {
                service: target.service.clone(),
                source_path: Some(absolute_path.clone()),
                settings_id: target.settings_id.clone(),
                path_segments: target.path_segments.clone(),
                path_ordinals: target.path_ordinals.clone(),
                class_name: target.class_name.clone(),
                source_key: Some(editor_source_key_from_target(&target)),
                settings_before: None,
            });
        }
        changes.source_changes.push(EditorSourceChange {
            service: target.service,
            settings_id: target.settings_id,
            path_segments: target.path_segments,
            path_ordinals: target.path_ordinals,
            class_name: target.class_name,
            source,
            deleted: false,
        });
    }

    keep_kinds(&prepared_documents.turned, &mut documents, &read);
    for (service, ids) in gone_folders {
        let document = documents.get_mut(&service).and_then(Option::as_mut);
        let document = Arc::make_mut(document.context("The deleted folders' store is not loaded")?);
        bulk::remove_gone_folders(document, &service, &ids, &mut changes)?;
        source_children.insert(service, EditorDocumentIndex::new(document));
    }
    log_editor_collection_timing("path pass", phase_started);
    let phase_started = Instant::now();
    widen_target_ids_to_subtrees(&mut property_filter, &documents, args);
    // The stores a planned push writes get the project's new folders, so
    // Studio gets them as well.
    let planned = args.link_project_root.is_some() && !prepared_documents.adopted.is_empty();
    for (service, document) in documents.iter().filter(|_| planned) {
        let (Some(document), Some(index)) = (document, source_children.get(service)) else {
            continue;
        };
        let folders = (document.instances.iter().enumerate())
            .filter(|(at, instance)| {
                instance.class_name == "Folder"
                    || is_lua_source_class(&instance.class_name) && !index.children[*at].is_empty()
            })
            .map(|(_, instance)| &instance.settings_id)
            .filter(|id| prepared_documents.adopted.contains(*id))
            .map(|id| (service.clone(), id.clone()))
            .collect::<Vec<_>>();
        if !folders.is_empty() {
            changed_services.settings.insert(service.clone());
            changed_services.target_upsert.insert(service.clone());
            changed_services.made.extend(folders);
        }
    }
    for (service, id) in changed_services.made.drain(..) {
        property_filter.add_service_ids(&service, [id]);
    }
    name_new_scripts(
        &changes,
        &prepared_documents.adopted,
        (&documents, &source_children),
        (&mut property_filter, &mut changed_services),
    );
    for service in changed_services.beyond_scripts() {
        read.whole(&mut documents, service)?;
    }
    log_editor_collection_timing("target subtrees", phase_started);
    let mut changes = finish_editor_change_collection(
        changes,
        &documents,
        changed_services,
        &property_filter,
        src_root,
        (link_enforcement, args),
    )?;
    if !args.previous_class_names.is_empty() {
        let upserts = (changes.instance_changes.iter_mut())
            .filter(|change| change.mode == "upsertInstances")
            .flat_map(|change| &mut change.instances);
        for descriptor in upserts {
            if let Some(class) = args.previous_class_names.get(&descriptor.settings_id) {
                descriptor.previous_class_name = Some(class.clone());
            }
        }
    }
    if args.told.is_some() {
        changes.partly_sent = services_sent_in_part(&changes, &documents);
    }
    let read = documents
        .into_iter()
        .filter_map(|(service, document)| Some((service, document?)));
    let (partly_read, documents) = read.partition::<HashMap<_, _>, _>(|(service, document)| {
        let upserts = |change: &EditorInstanceChange| {
            change.service == *service && change.mode == "upsertInstances"
        };
        changes.instance_changes.iter().any(upserts)
            && crate::settings::equivalence::holds_unread_instances(document)
    });
    changes.partly_read = partly_read;
    changes.created.filter = property_filter;
    rayon::spawn(move || {
        for document in documents.into_values() {
            if let Ok(document) = Arc::try_unwrap(document) {
                drop_settings_document(document);
            }
        }
    });
    Ok(changes)
}

/// `partly_sent` of `changes` that come from these `documents`.
fn services_sent_in_part(
    changes: &EditorChangeSet,
    documents: &HashMap<String, Option<Arc<SettingsBytecode>>>,
) -> HashSet<String> {
    let mut sent = HashMap::<_, HashSet<&str>>::new();
    let upserts = changes.instance_changes.iter();
    for change in upserts.filter(|change| change.mode == "upsertInstances") {
        let rows = change.instances.iter().filter(|row| !row.anchor_only);
        let ids = rows.map(|row| row.settings_id.as_str());
        sent.entry(&change.service).or_default().extend(ids);
    }
    // What stands below a new instance is told of with it.
    for store in &changes.created.stores {
        (sent.entry(&store.service).or_default()).extend(store.untold_ids());
    }
    let in_part = sent.into_iter().filter(|(service, sent)| {
        let rows = documents.get(*service).and_then(Option::as_ref);
        let rows = rows.map_or(&[][..], |document| &document.instances);
        !sent.is_empty()
            && rows.par_iter().any(|row| {
                let above = row.parent_index.map(|above| &*rows[above].settings_id);
                above.is_some_and(|above| sent.contains(above)) && !sent.contains(&*row.settings_id)
            })
    });
    in_part.map(|(service, _)| service.clone()).collect()
}

/// A targeted id takes its whole subtree along, so a new model or script is
/// pushed complete rather than as an empty root. One an edit gave values goes
/// alone.
fn widen_target_ids_to_subtrees(
    filter: &mut EditorPropertyFilter,
    documents: &HashMap<String, Option<Arc<SettingsBytecode>>>,
    args: &PushEditorChangesArgs,
) {
    // A push that names properties edits the targeted instances alone.
    if args.exact_target_ids || !filter.has_target_ids() || !filter.property_names.is_empty() {
        return;
    }
    let edited = EditedValues::names_by_id(&args.edited_values);
    for (service, document) in documents {
        let Some(document) = document else {
            continue;
        };
        let mut ids = filter.ids_for_service(service);
        ids.retain(|id| !edited.contains_key(id.as_str()));
        let targets = (document.instances.par_iter().enumerate())
            .filter(|(_, instance)| {
                instance.parent_index.is_some() && ids.contains(&instance.settings_id)
            })
            .map(|(index, _)| index)
            .collect::<HashSet<_>>();
        let stands_below = |instance: &crate::settings::bytecode::SettingsBytecodeInstance| {
            (instance.parent_index).is_some_and(|parent| targets.contains(&parent))
        };
        if !document.instances.par_iter().any(stands_below) {
            continue;
        }
        let children = settings_children_by_parent(document);
        let mut widened = Vec::new();
        for index in targets {
            let mut subtree = Vec::new();
            crate::bytecode::edit::collect_settings_subtree_preorder(
                &children,
                index,
                &mut subtree,
            );
            widened.extend(
                subtree
                    .into_iter()
                    .skip(1)
                    .map(|child| document.instances[child].settings_id.clone()),
            );
        }
        if !widened.is_empty() {
            filter.add_service_ids(service, widened);
        }
    }
}

fn log_change_set_composition(
    changes: &EditorChangeSet,
    binary_import: Option<&EditorBinaryImport>,
) {
    let _span = crate::app::profile::span("native editor change set composition");
    let instances = changes
        .instance_changes
        .iter()
        .map(|change| {
            format!(
                "{}:{}(deletes={}, instances={}, preserve={})",
                change.service,
                change.mode,
                change.allow_deletes,
                change.instances.len(),
                change.preserve_instances.len()
            )
        })
        .collect::<Vec<_>>();
    let mut by_class = HashMap::<&str, (usize, usize)>::new();
    for change in &changes.property_changes {
        let entry = by_class.entry(change.class_name.as_str()).or_default();
        entry.0 += 1;
        entry.1 += change.properties.len() + change.reset_properties.len();
    }
    let mut by_class = by_class.into_iter().collect::<Vec<_>>();
    by_class.sort_by_key(|(_, (rows, _))| std::cmp::Reverse(*rows));
    let properties = by_class
        .iter()
        .take(12)
        .map(|(class, (rows, fields))| format!("{class}:{rows}/{fields}"))
        .collect::<Vec<_>>();
    let import = binary_import.map(|import| {
        let pending = import.pending_encode.is_some() && import.native_replacement.is_none();
        let bytes = if pending {
            "pending".to_string()
        } else {
            import.bytes.len().to_string()
        };
        let instances = if pending {
            "pending".to_string()
        } else {
            import.instance_count.to_string()
        };
        format!(
            "bytes={bytes}, instances={instances}, replacement={}, post_apply_paths={}, groups=[{}]",
            import.is_native_replacement(),
            import.post_apply_properties_by_path.len(),
            import
                .groups
                .iter()
                .map(|group| format!(
                    "{}:{}{}",
                    group.service,
                    group.count,
                    if group.additive { " additive" } else { "" }
                ))
                .collect::<Vec<_>>()
                .join(", ")
        )
    });
    log_global(
        5,
        format_args!(
            "[renium] editor change set: instances=[{}] sources={} properties=[{}] import={}",
            instances.join(", "),
            changes.source_changes.len(),
            properties.join(", "),
            import.unwrap_or_else(|| "none".into())
        ),
    );
}

#[cfg(test)]
pub(crate) mod sync_tests {

    /// A store that changed during a push keeps what it has and gets those
    /// scripts of the push that it lacks and whose files are still there.
    #[test]
    fn a_store_written_during_a_push_gets_the_scripts_that_are_still_there() {
        use crate::tests::support::{settings_document, settings_instance};
        let root = crate::tests::support::project_dir("stores-written-meanwhile");
        let source = root.join("src/ServerStorage");
        fs::create_dir_all(&source).unwrap();
        let mut changes = EditorChangeSet::default();
        for name in ["Kept", "Gone"] {
            let file = source.join(format!("{name}.luau"));
            if name == "Kept" {
                fs::write(&file, "return 1").unwrap();
            }
            changes.history_entries.push(EditorHistoryEntry {
                service: "ServerStorage".into(),
                source_path: Some(file),
                settings_id: Some(name.into()),
                path_segments: ["ServerStorage", name].map(String::from).into(),
                path_ordinals: vec![1, 1],
                class_name: "ModuleScript".into(),
                source_key: None,
                settings_before: None,
            });
        }
        let store = |names: &[&str]| {
            let above = settings_instance("root", "ServerStorage", "ServerStorage", None);
            let scripts =
                (names.iter()).map(|name| settings_instance(*name, *name, "ModuleScript", Some(0)));
            settings_document(std::iter::once(above).chain(scripts).collect())
        };
        let sent = Arc::new(store(&["Kept", "Gone"]));
        let writes = ["lacks", "has"].map(|at| {
            let path = root.join(format!("instances/{at}.renium"));
            let held: &[&str] = if at == "has" {
                &["Kept", "Own"]
            } else {
                &["Own"]
            };
            store(held).write_file(&path).unwrap();
            EditorSettingsWrite::whole(path, None, Arc::clone(&sent))
        });
        let filled = with_sent_scripts(&changes, writes.into(), (&root, &root)).unwrap();
        let [filled] = &filled[..] else {
            panic!("{} stores", filled.len());
        };
        assert!(filled.path.ends_with("lacks.renium"));
        let held =
            crate::settings::bytecode::decode_settings_bytecode(filled.store_bytes().unwrap())
                .unwrap();
        let names = held.instances.iter().map(|row| row.name.as_str());
        let names = names.collect::<Vec<_>>();
        assert_eq!(names, ["ServerStorage", "Own", "Kept"]);
    }

    #[test]
    fn a_large_transaction_goes_to_studio_in_parts_below_the_limit_of_a_message() {
        let source = "x".repeat(MAX_BRIDGE_CHUNK_BYTES / 3);
        let changes = (0..7)
            .map(|index| json!({ "index": index, "source": source }))
            .collect::<Vec<_>>();
        let (header, parts) = EditorTransaction::chunk_parameters(json!({
            "transactionId": "large",
            "services": ["Workspace"],
            "sourceChanges": changes,
            "propertyChanges": [{ "index": 7 }],
        }))
        .unwrap();
        assert_eq!(
            header,
            json!({
                "transactionId": "large", "services": ["Workspace"],
                "totalChunks": parts.len(), "rowCount": 8,
            })
        );
        // No more parts than it takes.
        assert!(parts.iter().map(Vec::len).eq([2, 2, 2, 2]));
        for part in &parts {
            let length = serde_json::to_vec(part).unwrap().len();
            assert!(length <= MAX_BRIDGE_CHUNK_BYTES, "{length}");
        }
        let rows = parts.concat();
        let order = rows.iter().map(|row| row["change"]["index"].as_u64());
        assert!(order.eq((0..8).map(Some)));
        assert_eq!(rows[6]["kind"], "source");
        assert_eq!(rows[7]["kind"], "property");

        let alone = "x".repeat(MAX_BRIDGE_CHUNK_BYTES);
        let (_, parts) = EditorTransaction::chunk_parameters(json!({
            "sourceChanges": [{ "source": alone }, { "source": "x" }],
        }))
        .unwrap();
        assert!(parts.iter().map(Vec::len).eq([1, 1]));
    }

    /// A model that is placed takes the models in it along.
    #[test]
    fn the_places_of_imported_models_are_set_from_the_outside_in() {
        let mut import = replacement_fixture();
        import.groups[0].service = "Workspace".into();
        import.groups[0].additive = false;
        let placed = |path: &[&str]| {
            let mut change = model_pivot(path);
            (change.properties).insert("WorldPivot".into(), json!({ "at": path.len() }));
            change
        };
        let changes = EditorChangeSet {
            property_changes: vec![
                placed(&["Workspace", "House", "Room", "Lamp"]),
                placed(&["Workspace", "House"]),
                placed(&["Workspace", "House", "Room"]),
            ],
            ..Default::default()
        };
        let services = vec!["Workspace".to_string()];
        let sent = EditorTransaction::parameters(&changes, Some(&import), "id", services, None);
        let places = sent["postCommitPropertyChanges"].as_array().unwrap();
        let depths = places
            .iter()
            .map(|change| &change["properties"]["WorldPivot"]["at"]);
        assert!(
            depths.eq([2, 3, 4].map(|depth| json!(depth)).iter()),
            "{sent}"
        );
    }

    #[test]
    fn supplemental_documents_use_retained_originals_without_the_store() -> Result<()> {
        use crate::rbx::import_rows::{ImportRowCandidates, identity};
        use crate::settings::bytecode::SettingsBytecodeInstance;
        let mut document = SettingsBytecode {
            version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
            instances: vec![
                SettingsBytecodeInstance::new(
                    "root".into(),
                    "ReplicatedStorage".into(),
                    "ReplicatedStorage".into(),
                    None,
                ),
                SettingsBytecodeInstance::new(
                    "model".into(),
                    "Model".into(),
                    "Model".into(),
                    Some(0),
                ),
                SettingsBytecodeInstance::new("part".into(), "Part".into(), "Part".into(), Some(1)),
            ],
        };
        document.instances[1].properties.insert(
            "PrimaryPart".into(),
            json!({"_type":"Ref", "instanceIndex":2}),
        );
        document.instances[1].properties.insert(
            "WorldPivotData".into(),
            json!({
                "_type":"CFrame", "components":[1,2,3,1,0,0,0,1,0,0,0,1]
            }),
        );
        document.instances[1].properties.insert("FuturePayload".into(), json!({
            "_type":"SharedString", "base64":base64::encode(b"whole original retained payload".repeat(64))
        }));
        document.instances[1]
            .attributes
            .insert("WholeRow".into(), json!(true));
        let bytes = crate::settings::bytecode::encode_settings_bytecode(&document)?;
        let document = crate::settings::bytecode::decode_settings_bytecode_holding(&bytes)?;
        let omitted_classes =
            HashMap::from([("Model".into(), HashSet::from(["WorldPivot".into()]))]);
        let candidates = || {
            ImportRowCandidates {
                services: HashMap::from([(
                    "ReplicatedStorage".into(),
                    (
                        identity(&document),
                        vec![(
                            rbx_dom_weak::types::Ref::new(),
                            1,
                            document.instances[1].clone(),
                        )],
                    ),
                )]),
            }
            .finish(&HashMap::new(), &omitted_classes, &HashMap::new())
        };
        let mut sparse = document.clone();
        for row in sparse.instances.iter_mut().skip(1) {
            row.properties.clear();
            row.attributes.clear();
            crate::settings::held::stand_unchanged(&mut row.properties);
        }
        let expected = crate::settings::equivalence::read_instances(&sparse, &bytes, &[1])?;
        let mut changes = EditorChangeSet::default();
        changes
            .native_property_documents
            .insert("ReplicatedStorage".into(), Arc::new(sparse.clone()));
        let mut import = replacement_fixture();
        import.kept_rows = candidates()?;
        // An empty private directory has no store to reread. A regression to
        // file materialization must fail here, before comparing any values.
        let root = crate::tests::support::temp_dir("import-retained-supplemental");
        let actual = supplemental_documents(&changes, Some(&mut import), &root)?;
        assert_eq!(actual["ReplicatedStorage"].as_ref(), &expected);
        assert!(import.kept_rows.is_empty());
        for changed in [0, 1] {
            let mut invalid = sparse.clone();
            if changed == 0 {
                invalid.instances[2].settings_id.push_str(":changed");
            } else {
                invalid.instances[1].parent_index = Some(2);
            }
            let kept = candidates()?.remove("ReplicatedStorage").unwrap();
            assert!(kept.materialize(&invalid).is_err());
        }
        Ok(())
    }

    /// What Studio's plugin deserializer is given.
    pub(super) fn import_without_the_reader(why: &str) -> EditorBinaryImport {
        let left_out = crate::editor::types::import_property_omissions(HashMap::new(), false);
        EditorBinaryImport {
            fallback_reason: Some(ServiceReaderFallback::DiscoveryFailed(why.into())),
            post_apply_properties_by_class: left_out,
            ..replacement_fixture()
        }
    }

    pub(crate) fn replacement_fixture() -> EditorBinaryImport {
        use crate::editor::types::EditorBinaryImportGroup;
        EditorBinaryImport {
            kept_rows: HashMap::new(),
            bytes: Vec::new(),
            native_replacement: None,
            pending_encode: None,
            fallback_reason: None,
            groups: vec![EditorBinaryImportGroup {
                additive: false,
                service: "ReplicatedStorage".to_string(),
                target_path: vec!["ReplicatedStorage".to_string()],
                target_ordinals: Vec::new(),
                target_settings_id: None,
                count: 1,
                payload_root_name: "payload".to_string(),
                expected_structure: None,
                root_paths: Vec::new(),
                root_settings_ids: Vec::new(),
                instance_identities: None,
                viewport_camera: None,
                retained_roots: Vec::new(),
                package_roots: Vec::new(),
                mutation_package_roots: Vec::new(),
                change_generation: None,
            }],
            instance_count: 0,
            post_apply_properties_by_class: crate::editor::types::import_property_omissions(
                HashMap::new(),
                false,
            ),
            post_apply_properties_by_path: HashMap::new(),
            external_references_post_applied: false,
            viewport_references_post_applied: false,
            extremes: Vec::new(),
            imported: std::sync::OnceLock::new(),
        }
    }

    use super::*;

    #[test]
    fn service_upserts_create_parents_before_source_batch_anchors() {
        let descriptor =
            |name: &str, anchor_only: bool| crate::editor::types::EditorInstanceDescriptor {
                settings_id: name.to_string(),
                path_segments: if name == "Public" {
                    vec!["ReplicatedStorage".into(), name.into()]
                } else {
                    vec!["ReplicatedStorage".into(), "Public".into(), name.into()]
                },
                class_name: "Folder".into(),
                anchor_only,
                ..Default::default()
            };
        let mut changes = EditorChangeSet::default();
        changes
            .instance_changes
            .push(crate::editor::types::EditorInstanceChange {
                mode: "upsertInstances".into(),
                service: "ReplicatedStorage".into(),
                allow_deletes: false,
                instances: vec![descriptor("Public", true), descriptor("Child", false)],
                preserve_instances: Vec::new(),
            });
        crate::editor::diff::push_editor_instance_change(
            &mut changes,
            "upsertInstances",
            "ReplicatedStorage",
            false,
            vec![descriptor("Public", false), descriptor("Untouched", true)],
        );
        assert_eq!(changes.instance_changes.len(), 1);
        let instances = &changes.instance_changes[0].instances;
        assert_eq!(instances.len(), 3);
        assert_eq!(instances[0].settings_id, "Public");
        assert!(!instances[0].anchor_only);
        assert_eq!(instances[1].settings_id, "Child");
        assert!(!instances[1].anchor_only);
        assert_eq!(instances[2].settings_id, "Untouched");
        assert!(instances[2].anchor_only);
    }

    use crate::cli::BridgeConnectionArgs;

    fn model_pivot(path: &[&str]) -> EditorPropertyChange {
        EditorPropertyChange {
            service: "Workspace".to_string(),
            settings_id: None,
            path_segments: path.iter().map(|segment| (*segment).to_string()).collect(),
            path_ordinals: vec![1; path.len()],
            class_name: "Model".to_string(),
            properties: Map::new(),
            reset_properties: Vec::new(),
            attributes: Map::new(),
            deleted_attributes: Vec::new(),
            ..Default::default()
        }
    }

    #[test]
    fn a_push_leaves_what_a_filter_keeps_from_studio_as_studio_has_it() {
        let rules = serde_json::from_value::<Vec<config::FilterRule>>(json!([
            { "direction": "files-to-studio", "attribute": "Held" },
            { "direction": "files-to-studio", "property": "Transparency" },
        ]))
        .unwrap();
        let side = |attributes: &[&str]| OwnedEditorFilterCandidate {
            id: "part".into(),
            path: "Workspace/Part".into(),
            name: "Part".into(),
            class_name: "Part".into(),
            tags: BTreeSet::new(),
            attributes: attributes.iter().map(|name| (*name).into()).collect(),
            properties: BTreeSet::new(),
        };
        let (files, studio) = (side(&["Given", "Held"]), side(&["Gone", "Held", "RBX_Own"]));
        let both = side(&["Given", "Gone", "Held"]);
        let values = |names: &[&str]| -> Map<String, Value> {
            names
                .iter()
                .map(|name| ((*name).into(), json!(1)))
                .collect()
        };
        for (edited, named, held, given, deleted) in [
            (None, vec![], Some(&studio), vec!["Given"], vec!["Gone"]),
            (None, vec![], Some(&both), vec!["Given"], vec!["Gone"]),
            (
                None,
                vec!["Gone", "Held"],
                Some(&studio),
                vec!["Given"],
                vec!["Gone"],
            ),
            (None, vec![], None, vec!["Given"], vec![]),
            (Some(vec!["@Held"]), vec![], Some(&studio), vec![], vec![]),
            (
                Some(vec!["@Gone", "@Held"]),
                vec![],
                Some(&studio),
                vec![],
                vec!["Gone"],
            ),
        ] {
            let mut change = model_pivot(&["Workspace", "Part"]);
            change.class_name = "Part".into();
            change.settings_id = Some("part".into());
            change.properties = values(&["Transparency", "Reflectance"]);
            change.attributes = values(&["Given", "Held"]);
            change.attributes_complete = true;
            // A change may name what goes beside all that stays.
            change.deleted_attributes = named.iter().map(|name| (*name).into()).collect();
            let mut changes = EditorChangeSet::default();
            changes.property_changes.push(change);
            let edits = edited.iter().map(|names| EditedValues {
                names: names.iter().map(|name| (*name).into()).collect(),
                ids: vec!["part".into()],
            });
            changes.keep_edited(&edits.collect::<Vec<_>>());
            let change = &mut changes.property_changes[0];
            filter_values(change, &rules, &files, held).unwrap();
            assert_eq!(change.attributes, values(&given), "{edited:?}");
            assert_eq!(change.deleted_attributes, deleted, "{edited:?}");
            assert!(!change.attributes_complete, "{edited:?}");
            let sent = edited.map_or(vec!["Reflectance"], |_| vec![]);
            assert_eq!(change.properties, values(&sent));
            assert!(change.reset_properties.is_empty());
        }
    }

    /// `changes` as the push of an edit of two values of the instances `ids`,
    /// the first of which Studio lacks, and its models as a push that sends
    /// that one whole.
    fn check_value_edit(changes: &EditorChangeSet, ids: &[String]) -> Result<(), String> {
        let edited = [EditedValues {
            names: ["Transparency", "@Tier"].map(String::from).into(),
            ids: ids.to_vec(),
        }];
        let copied = || EditorChangeSet {
            instance_changes: changes.instance_changes.clone(),
            property_changes: changes.property_changes.clone(),
            ..Default::default()
        };
        let (mut edit, mut whole) = (copied(), copied());
        edit.keep_edited(&edited);
        let sent = (edit.instance_changes.iter()).flat_map(|change| &change.instances);
        let missing = (sent.filter(|instance| instance.settings_id == ids[0]))
            .map(|instance| {
                (
                    instance.path_segments.clone(),
                    instance.path_ordinals.clone(),
                )
            })
            .collect::<HashSet<_>>();
        edit.look_up_edited(&edited);
        whole.load_created(&missing, None);
        for instance in (whole.instance_changes.iter()).flat_map(|change| &change.instances) {
            let path = (
                instance.path_segments.clone(),
                instance.path_ordinals.clone(),
            );
            let loaded = match instance.class_name.as_str() {
                "UnionOperation" => vec!["Content"],
                "Part" => vec!["SourceAssetId"],
                "MeshPart" => vec!["RBXRefinementScale"],
                _ => vec![],
            };
            let want = (missing.contains(&path) && !loaded.is_empty()).then_some(loaded);
            let row = instance.loaded.as_deref().map(|row| {
                let properties = row.properties.keys().map(String::as_str);
                properties.chain(row.attributes.keys().map(String::as_str))
            });
            let row = row.map(Iterator::collect::<Vec<_>>);
            if row != want {
                return Err(format!("{} is loaded with {row:?}", path.0.join(".")));
            }
        }
        for instance in (edit.instance_changes.iter()).flat_map(|change| &change.instances) {
            if ids.contains(&instance.settings_id) && !instance.anchor_only {
                return Err(format!("{} is not just looked up", instance.settings_id));
            }
        }
        for row in &changes.property_changes {
            let id = row.settings_id.as_ref();
            let mut want = row.clone();
            if id.is_some_and(|id| ids.contains(id)) {
                want.properties.retain(|name, _| name == "Transparency");
                want.attributes.retain(|name, _| name == "Tier");
            }
            let now = (edit.property_changes.iter()).find(|now| now.settings_id == row.settings_id);
            let values = |row: Option<&EditorPropertyChange>| {
                json!([
                    row.map(|row| &row.properties)
                        .filter(|held| !held.is_empty()),
                    row.map(|row| &row.attributes)
                        .filter(|held| !held.is_empty()),
                ])
            };
            if values(now) != values(Some(&want)) {
                return Err(format!(
                    "{id:?} sends {} for {}",
                    values(now),
                    values(Some(&want))
                ));
            }
        }
        Ok(())
    }

    /// Whether the staged project is given what was read of the one store.
    fn documents_passed_on(
        args: &PushEditorChangesArgs,
        prepared: &PreparedEditorDocuments,
    ) -> Result<bool> {
        let loaded = config::try_load_project(None, Some(&args.project.project_root))?.unwrap();
        let stage = config::stage_project_cached(&loaded, &args.changed_paths)?;
        assert!(stage.is_temporary());
        let prepared = PreparedEditorDocuments {
            documents: prepared.documents.clone(),
            created: Arc::clone(&prepared.created),
            ..PreparedEditorDocuments::default()
        };
        Ok(!documents_of_copies(&loaded, &stage, prepared).0.is_empty())
    }

    /// A push of chosen instances reads its store for those instances and
    /// what tells them from their siblings. Whatever the store holds and
    /// whichever instances are chosen, it sends what the push that reads the
    /// whole store sends. For an edit of their values it sends those alone.
    #[test]
    fn a_push_of_chosen_instances_reads_them_alone_and_sends_what_the_whole_store_sends() {
        use crate::cli::ProjectSourceArgs;
        use crate::settings::bytecode::SettingsBytecodeInstance;
        use crate::tests::support::{SimRng, run_seeds};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (read_in_part, sent_something) = (AtomicUsize::new(0), AtomicUsize::new(0));
        run_seeds(200, |seed, _| {
            let mut rng = SimRng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
            let service = ["Workspace", "ReplicatedStorage"][rng.below(2)];
            let mut instances = vec![SettingsBytecodeInstance::new(
                "root".into(),
                service.into(),
                service.into(),
                None,
            )];
            let count = 12 + rng.below(40);
            for index in 1..count {
                let class = [
                    "Folder",
                    "Part",
                    "ObjectValue",
                    "Camera",
                    "UnionOperation",
                    "Script",
                    "MeshPart",
                ][rng.below(7)];
                let mut instance = SettingsBytecodeInstance::new(
                    format!("id{index}"),
                    ["Crate", "Door", "Lamp", "Spawn"][rng.below(4)].into(),
                    class.into(),
                    Some(rng.below(index)),
                );
                match class {
                    "Part" => {
                        instance
                            .properties
                            .insert("Transparency".into(), json!(rng.below(5) as f64 / 4.0));
                        instance
                            .properties
                            .insert("Anchored".into(), json!(rng.below(2) == 0));
                        instance.properties.insert("SourceAssetId".into(), json!(7));
                    }
                    "Script" => {
                        instance.properties.insert(
                            "RunContext".into(),
                            json!(["Legacy", "Client"][rng.below(2)]),
                        );
                    }
                    "UnionOperation" => {
                        instance
                            .properties
                            .insert("Content".into(), json!("rbxassetid://1"));
                    }
                    "MeshPart" => {
                        instance
                            .attributes
                            .insert("RBXRefinementScale".into(), json!(0.5));
                    }
                    "ObjectValue" => {
                        instance.properties.insert(
                            "Value".into(),
                            json!({"_type": "Ref", "settingsId": format!("id{}", 1 + rng.below(count - 1))}),
                        );
                    }
                    _ => {}
                }
                if rng.below(3) == 0 {
                    instance
                        .attributes
                        .insert("Tier".into(), json!(rng.below(4)));
                }
                instances.push(instance);
            }
            if service == "Workspace"
                && let Some(camera) = instances.iter().position(|row| row.class_name == "Camera")
            {
                let id = instances[camera].settings_id.clone();
                instances[0].properties.insert(
                    "CurrentCamera".into(),
                    json!({"_type": "Ref", "settingsId": id}),
                );
            }
            let document = SettingsBytecode {
                version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
                instances,
            };
            let root = crate::tests::support::temp_dir(&format!("chosen-instances-{seed}"));
            let store = root.join(format!("instances/{service}.renium"));
            fs::create_dir_all(root.join("src")).map_err(|error| error.to_string())?;
            // A project may map a folder, into another service or this one.
            let mapped = match seed % 3 {
                0 => None,
                1 => Some("StarterPack"),
                _ => Some(service),
            };
            let mounts = mapped.map_or_else(String::new, |into| {
                format!(r#","mounts":[{{"source":"lib","target":"{into}.Lib"}}]"#)
            });
            fs::create_dir_all(root.join("lib")).map_err(|error| error.to_string())?;
            fs::write(root.join("lib/Mapped.luau"), "return 1")
                .map_err(|error| error.to_string())?;
            fs::write(
                root.join("renium.project.jsonc"),
                format!(r#"{{"schemaVersion":1{mounts}}}"#),
            )
            .map_err(|error| error.to_string())?;
            document
                .write_file(&store)
                .map_err(|error| format!("{error:#}"))?;
            let mut args = PushEditorChangesArgs::new(
                ProjectSourceArgs {
                    project_root: root.clone(),
                    src_root: PathBuf::from("src"),
                },
                BridgeConnectionArgs::local(0.1),
            );
            for _ in 0..1 + rng.below(3) {
                args.target_settings_ids
                    .push(format!("id{}", 1 + rng.below(count - 1)));
            }
            args.exact_target_ids = rng.below(2) == 0;
            let files = crate::editor::paths::named_source_paths_by_index(
                &document,
                service,
                &root.join("src").join(service),
            );
            for (index, path) in files.iter().enumerate() {
                let Some(path) = path else { continue };
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, format!("return {index}")).unwrap();
            }
            let (whole, alone) = match args.exact_target_ids {
                true => (&[][..], args.target_settings_ids.as_slice()),
                false => (args.target_settings_ids.as_slice(), &[][..]),
            };
            args.changed_paths =
                crate::bytecode::edit::pushed_script_files(&store, whole, alone).unwrap();
            args.changed_paths.push(store);
            let sent = |changes: &EditorChangeSet| {
                json!({
                    "properties": &changes.property_changes,
                    "instances": &changes.instance_changes,
                    "sources": &changes.source_changes,
                    "deferred": &changes.deferred_native_rows,
                    "whole": changes.whole_instances.len(),
                })
            };
            let prepared = documents_of_targets(&args).map_err(|error| format!("{error:#}"))?;
            let partly = !prepared.documents.is_empty();
            if partly && let Some(into) = mapped {
                let passed =
                    documents_passed_on(&args, &prepared).map_err(|error| format!("{error:#}"))?;
                if passed != (into != service) {
                    return Err(format!(
                        "read for {service} beside a folder in {into}: {passed}"
                    ));
                }
            }
            let in_part = collect_project_editor_changes_with_documents(&args, prepared)
                .map(|(changes, _)| sent(&changes))
                .map_err(|error| format!("{error:#}"));
            let whole = collect_project_editor_changes(&args)
                .map(|(changes, _)| changes)
                .map_err(|error| format!("{error:#}"));
            let _ = fs::remove_dir_all(&root);
            if let Ok(changes) = &whole {
                check_value_edit(changes, &args.target_settings_ids)?;
            }
            let whole = whole.map(|changes| sent(&changes));
            if in_part != whole {
                return Err(format!(
                    "read for its chosen instances the push sends\n{in_part:?}\nand read whole\n{whole:?}"
                ));
            }
            if partly {
                read_in_part.fetch_add(1, Ordering::Relaxed);
                if whole.is_ok_and(|sent| {
                    sent["properties"]
                        .as_array()
                        .is_some_and(|rows| !rows.is_empty())
                        || sent["instances"]
                            .as_array()
                            .is_some_and(|rows| !rows.is_empty())
                }) {
                    sent_something.fetch_add(1, Ordering::Relaxed);
                }
            }
            Ok(())
        });
        if std::env::var_os("RENIUM_SIM_SEED").is_none() {
            let (partly, sending) = (
                read_in_part.load(Ordering::Relaxed),
                sent_something.load(Ordering::Relaxed),
            );
            assert!(
                partly >= 100 && sending >= 80,
                "{partly} pushes read a store in part, {sending} of them sent something"
            );
        }
    }

    #[test]
    fn a_case_only_renamed_script_file_maps_to_its_instance() {
        use crate::cli::ProjectSourceArgs;

        let root = crate::tests::support::temp_dir("case-only-rename");
        fs::create_dir_all(root.join("src/server")).unwrap();
        fs::write(
            root.join("renium.project.jsonc"),
            r#"{"schemaVersion":1,"tree":{"ServerScriptService":{"$path":"src/server"}}}"#,
        )
        .unwrap();
        let original = root.join("src/server/Main.server.luau");
        fs::write(&original, "print(\"main\")\n").unwrap();
        crate::rbx::model::source_only_settings_document(
            &root.join("src/server"),
            "ServerScriptService",
        )
        .unwrap()
        .write_file(&root.join("instances/ServerScriptService.renium"))
        .unwrap();
        let renamed = root.join("src/server/main.server.luau");
        fs::rename(&original, &renamed).unwrap();
        let mut args = PushEditorChangesArgs::new(
            ProjectSourceArgs {
                project_root: root.clone(),
                src_root: PathBuf::from("src"),
            },
            BridgeConnectionArgs::local(0.1),
        );
        args.changed_paths.push(renamed);
        let (changes, _) = collect_project_editor_changes(&args).unwrap();
        assert!(
            changes.instance_changes.is_empty(),
            "the renamed file created an instance: {:?}",
            changes
                .instance_changes
                .iter()
                .flat_map(|change| change.instances.iter().map(|i| i.path_segments.join(".")))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            changes
                .source_changes
                .iter()
                .map(|change| change.path_segments.join("."))
                .collect::<Vec<_>>(),
            ["ServerScriptService.Main"]
        );
    }

    /// The services are those whose values the file gives, with their stores
    /// though none has one yet.
    #[test]
    fn a_pushed_project_file_stands_for_the_services_it_gives_values() -> Result<()> {
        use clap::Parser as _;
        let root = crate::tests::support::temp_dir("push-project-file");
        let project = root.join("renium.project.jsonc");
        fs::create_dir_all(root.join("lib"))?;
        fs::write(
            &project,
            r#"{"schemaVersion": 1, "tree": {
                "Lighting": {"$properties": {"Brightness": 5}},
                "ReplicatedStorage": {"Lib": {"$path": "lib"}}}}"#,
        )?;
        let mut args = PushEditorChangesArgs::try_parse_from(["ps"])?;
        args.project.project_root = root.clone();
        args.project.src_root = root.join("src");
        args.changed_paths.push(project);
        add_service_store_paths(&mut args)?;
        assert_eq!(args.services, ["Lighting"]);
        let store = crate::project::storage::service_store(&root.join("src/Lighting"));
        assert_eq!(args.changed_paths, [store]);
        Ok(())
    }

    /// An edit of a store takes in each script file below its folder, those of
    /// a project in there too, which makes other instances of them.
    #[test]
    fn a_push_sends_what_a_project_makes_and_not_its_files() -> Result<()> {
        use crate::bytecode::{add_batch::new_store_document, take_in_script_files, write_store};
        use crate::cli::ProjectSourceArgs;
        use crate::settings::bytecode::SettingsBytecodeInstance;
        use crate::snapshot::export::ExportProjectStage;

        for beside in ["A", "N2", "N3", "N4"] {
            let root = crate::tests::support::temp_dir("files-of-a-project");
            let put = |path: &str, text: &str| -> Result<()> {
                let path = root.join("src/shared").join(path);
                fs::create_dir_all(path.parent().unwrap())?;
                Ok(fs::write(path, text)?)
            };
            put(
                "../../default.project.json",
                r#"{"name":"P","tree":{"$className":"DataModel","ReplicatedStorage":{"Shared":{"$path":"src/shared"}}}}"#,
            )?;
            for (name, path, files) in [
                ("N2", "lib", &["lib/init.luau", "lib/X.luau"][..]),
                ("N3", "main.luau", &["main.luau"]),
                ("N4", "src", &["src/M.luau", "src/In/M.luau"]),
            ] {
                let project = format!(r#"{{"name":"{name}","tree":{{"$path":"{path}"}}}}"#);
                put(&format!("{name}/default.project.json"), &project)?;
                for file in files {
                    put(&format!("{name}/{file}"), file)?;
                }
            }
            put(&format!("{beside}.luau"), "")?;
            let loaded = crate::project::config::load_project(None, Some(&root))?;
            crate::project::storage::prepare(&loaded, false)?;
            let store = root.join("instances/ReplicatedStorage/Shared.renium");
            write_store(&store, &new_store_document(&store, "")?)?;
            take_in_script_files(&store)?;
            let mut document = SettingsBytecode::read_file(&store)?;
            let project = (document.instances.iter())
                .position(|row| row.name == "N2" && row.class_name == "Folder");
            let class = "ModuleScript".to_string();
            (document.instances).push(SettingsBytecodeInstance::new(
                "x".into(),
                "X".into(),
                class.clone(),
                project,
            ));
            for row in &mut document.instances {
                row.attributes.insert("K".into(), json!(1));
            }
            let services = ["ReplicatedStorage".to_owned()];
            let source = PathBuf::from("src");
            for is_script in [false, true] {
                if is_script {
                    // As Studio has it.
                    document.instances[project.context("No N2")?]
                        .class_name
                        .clone_from(&class);
                }
                write_store(&store, &document)?;
                // The copy that Studio is compared with.
                let compared = crate::project::config::stage_project(&loaded)?;
                let held = compared.root().join("ReplicatedStorage");
                let held = crate::system::files::service_settings_path(&held);
                let held = SettingsBytecode::read_file(&held)?.instances;
                let is_held = |name: &str| held.iter().any(|row| row.name == name);
                assert!(!["lib", "main", "src"].into_iter().any(is_held));
                let made = held.iter().rfind(|row| row.name == "N2");
                assert_eq!(made.context("No N2")?.class_name, class);
                let stage = ExportProjectStage::create_to_send(&root, &source, &services)?;
                let mut args = PushEditorChangesArgs::new(
                    ProjectSourceArgs {
                        project_root: stage.project_root.clone(),
                        src_root: stage.project_root.join(&source),
                    },
                    BridgeConnectionArgs::local(0.1),
                );
                args.changed_paths = vec![store.strip_prefix(&root)?.to_path_buf()];
                args.target_settings_ids = (document.instances.iter())
                    .map(|row| format!("ReplicatedStorage/{}", row.settings_id))
                    .collect();
                args.link_project_root = Some(root.clone());
                args.exact_target_ids = true;
                args.targets_extend_paths = true;
                let (changes, _) = collect_project_editor_changes(&args)?;
                let sent = (changes.instance_changes.iter()).flat_map(|change| &change.instances);
                let sent = sent.map(|row| {
                    let place = row.path_segments[1..].join(".");
                    format!("{place} {}", row.class_name)
                });
                let mut sent = sent.collect::<Vec<_>>();
                sent.sort();
                let beside = format!("Shared.{beside} ModuleScript");
                let mut made = [
                    "Shared Folder",
                    &beside,
                    "Shared.N2 ModuleScript",
                    "Shared.N2.X ModuleScript",
                    "Shared.N3 ModuleScript",
                    "Shared.N4 Folder",
                ];
                made.sort_unstable();
                assert_eq!(sent, made, "{is_script}");
            }
            let _ = fs::remove_dir_all(&root);
        }
        Ok(())
    }

    /// Which services a script is of depends on the projects in the mapped
    /// folders, which the look at the files for the copy finds.
    #[test]
    fn a_push_of_a_script_lists_no_folder_of_its_stage() -> Result<()> {
        use crate::cli::ProjectSourceArgs;
        use crate::snapshot::export::ExportProjectStage;
        let root = crate::tests::support::temp_dir("stage-not-listed");
        fs::create_dir_all(root.join("src/shared/In"))?;
        let script = Path::new("src/shared/A.luau");
        fs::write(root.join(script), "return 1")?;
        let tree = r#"{"name":"x","tree":{"$className":"DataModel","ReplicatedStorage":{"Shared":{"$path":"src/shared"}}}}"#;
        fs::write(root.join("default.project.json"), tree)?;
        let source = PathBuf::from("src");
        let services = ["ReplicatedStorage".to_owned()];
        let _request = crate::system::listing::ListedOnce::of_request();
        let stage = ExportProjectStage::create_to_send(&root, &source, &services)?;
        let mut args = PushEditorChangesArgs::new(
            ProjectSourceArgs {
                project_root: stage.project_root.clone(),
                src_root: stage.project_root.join(&source),
            },
            BridgeConnectionArgs::local(0.1),
        );
        args.changed_paths = vec![script.to_path_buf()];
        args.link_project_root = Some(root.clone());
        crate::system::listing::LISTED.take();
        let (changes, _) = collect_project_editor_changes_anew(&args)?;
        assert_eq!(changes.source_changes.len(), 1);
        let listed = crate::system::listing::LISTED.take();
        let of_stage = (listed.iter()).filter(|at| at.starts_with(&stage.project_root));
        assert_eq!(of_stage.count(), 0, "{listed:?}");
        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn a_script_beside_a_library_in_the_projects_own_folder_is_pushed() -> Result<()> {
        use crate::cli::ProjectSourceArgs;
        use crate::snapshot::export::ExportProjectStage;
        use crate::system::files::OnDrop;

        for (beside, script) in [
            ("", "Trove.lua"),
            ("", "Trove.luau"),
            (r#","Window":{"$path":"default.project.json"}"#, "Trove.lua"),
            (
                r#","Window":{"$path":"default.project.json"}"#,
                "Trove.luau",
            ),
        ] {
            let root = crate::tests::support::temp_dir("library-beside-a-script");
            let _clean = OnDrop::new(|| {
                let _ = fs::remove_dir_all(&root);
            });
            let put = |path: &str, text: &str| -> Result<()> {
                let path = root.join(path);
                fs::create_dir_all(path.parent().unwrap())?;
                Ok(fs::write(path, text)?)
            };
            put(
                "renium.project.jsonc",
                r#"{"schemaVersion":1,"rojoProject":"demo.project.json"}"#,
            )?;
            put(
                "default.project.json",
                r#"{"name":"window","tree":{"$path":"src"}}"#,
            )?;
            put(
                "demo.project.json",
                &format!(
                    r#"{{"name":"window","tree":{{"$className":"DataModel","ReplicatedStorage":{{"$className":"ReplicatedStorage","Packages":{{"$path":"Packages"{beside}}}}}}}}}"#
                ),
            )?;
            put("src/init.luau", "return 1\n")?;
            put(&format!("Packages/{script}"), "return 1\n")?;
            put(
                "Packages/_Index/a_trove@1.0.0/trove/init.luau",
                "return 1\n",
            )?;
            let loaded = config::load_project(None, Some(&root))?;
            let source = PathBuf::from(&loaded.project.source_root);
            let services = ["ReplicatedStorage".to_owned()];
            let stage = ExportProjectStage::create(&root, &source, &services)?;
            let edited = Path::new("Packages").join(script);
            fs::write(stage.project_root.join(&edited), "return 2\n")?;
            let mut args = PushEditorChangesArgs::new(
                ProjectSourceArgs {
                    project_root: stage.project_root.clone(),
                    src_root: stage.project_root.join(&source),
                },
                BridgeConnectionArgs::local(0.1),
            );
            args.changed_paths.push(edited);
            args.link_project_root = Some(root.clone());
            args.exact_target_ids = true;
            args.targets_extend_paths = true;
            let (changes, _) = collect_project_editor_changes(&args)?;
            let sent = (changes.source_changes.iter())
                .map(|change| change.path_segments.join("."))
                .collect::<Vec<_>>();
            assert_eq!(
                sent,
                ["ReplicatedStorage.Packages.Trove"],
                "{script} {beside}"
            );
        }
        Ok(())
    }

    #[test]
    fn a_new_init_module_and_its_child_are_created_in_one_push() {
        for [init, child, class, name] in [
            ["init.luau", "Child.luau", "ModuleScript", "Child"],
            ["init.server.luau", "init.a.luau", "Script", "init.a"],
        ] {
            create_with_a_child(init, child, class, name);
        }
    }

    fn create_with_a_child(init: &str, child: &str, class: &str, name: &str) {
        use crate::cli::ProjectSourceArgs;

        let root = crate::tests::support::temp_dir("init-module-with-child");
        let service_dir = root.join("src/ReplicatedStorage");
        fs::create_dir_all(service_dir.join("Shared")).unwrap();
        fs::write(root.join("renium.project.jsonc"), br#"{"schemaVersion":1}"#).unwrap();
        fs::write(service_dir.join("Shared/Util.luau"), "return 1\n").unwrap();
        crate::rbx::model::source_only_settings_document(&service_dir, "ReplicatedStorage")
            .unwrap()
            .write_file(&root.join("instances/ReplicatedStorage.renium"))
            .unwrap();
        fs::create_dir_all(service_dir.join("Shared/Lib")).unwrap();
        fs::write(
            service_dir.join("Shared/Lib").join(init),
            "return { lib = true }\n",
        )
        .unwrap();
        fs::write(
            service_dir.join("Shared/Lib").join(child),
            "return { child = true }\n",
        )
        .unwrap();
        let mut args = PushEditorChangesArgs::new(
            ProjectSourceArgs {
                project_root: root.clone(),
                src_root: PathBuf::from("src"),
            },
            BridgeConnectionArgs::local(0.1),
        );
        args.changed_paths.push(service_dir.clone());
        let (changes, _) = collect_project_editor_changes(&args).unwrap();
        let replaced = changes
            .instance_changes
            .iter()
            .flat_map(|change| change.instances.iter())
            .filter(|instance| {
                instance.previous_class_name.is_some()
                    || !instance.previous_path_segments.is_empty()
            })
            .map(|instance| instance.path_segments.join("."))
            .collect::<Vec<_>>();
        assert!(
            changes
                .instance_changes
                .iter()
                .all(|change| change.mode != "replaceInstances")
                && replaced.is_empty(),
            "the init file replaced an instance this push creates: {replaced:?}"
        );
        let created = changes
            .instance_changes
            .iter()
            .flat_map(|change| change.instances.iter())
            .map(|instance| {
                format!(
                    "{} {}",
                    instance.path_segments.join("."),
                    instance.class_name
                )
            })
            .collect::<Vec<_>>();
        assert!(
            created.contains(&format!("ReplicatedStorage.Shared.Lib {class}"))
                && created.contains(&format!("ReplicatedStorage.Shared.Lib.{name} ModuleScript"))
                && !created.contains(&"ReplicatedStorage.Shared.Lib Folder".to_string()),
            "{created:?}"
        );
        let sources = changes
            .source_changes
            .iter()
            .map(|change| change.path_segments.join("."))
            .collect::<Vec<_>>();
        assert!(
            sources.contains(&"ReplicatedStorage.Shared.Lib".to_string())
                && sources.contains(&format!("ReplicatedStorage.Shared.Lib.{name}")),
            "{sources:?}"
        );
    }

    #[test]
    fn a_script_whose_file_goes_stays_as_a_folder_for_the_scripts_below_it() {
        use crate::cli::ProjectSourceArgs;
        use crate::tests::support::{settings_document, settings_instance};

        let (stays, goes) = (
            "replaceInstances Main Folder",
            "deleteInstances Main ModuleScript",
        );
        for (file, all, holds, sent) in [
            ("Main/init.luau", false, "Folder", stays),
            ("Main/init.luau", true, "Folder", goes),
            ("Main/init.luau", true, "Part", stays),
            ("Main.luau", false, "Folder", stays),
            ("Main.luau", true, "Folder", goes),
        ] {
            let root = crate::tests::support::temp_dir("script-file-gone");
            let service_dir = root.join("src/ReplicatedStorage");
            fs::create_dir_all(service_dir.join("Main/Sub")).unwrap();
            fs::write(root.join("renium.project.jsonc"), br#"{"schemaVersion":1}"#).unwrap();
            let files = [file, "Main/Sub.luau", "Main/Sub/Below.luau"].map(|f| service_dir.join(f));
            for file in &files {
                fs::write(file, "return 1\n").unwrap();
            }
            settings_document(vec![
                settings_instance("editor:0", "ReplicatedStorage", "ReplicatedStorage", None),
                settings_instance("editor:1", "Main", "ModuleScript", Some(0)),
                settings_instance("editor:2", "Sub", "ModuleScript", Some(1)),
                settings_instance("editor:3", "Below", "ModuleScript", Some(2)),
                settings_instance("editor:4", "Beside", holds, Some(1)),
            ])
            .write_file(&root.join("instances/ReplicatedStorage.renium"))
            .unwrap();
            let mut args = PushEditorChangesArgs::new(
                ProjectSourceArgs {
                    project_root: root.clone(),
                    src_root: PathBuf::from("src"),
                },
                BridgeConnectionArgs::local(0.1),
            );
            for file in files.iter().take(if all { 3 } else { 1 }) {
                fs::remove_file(file).unwrap();
                args.changed_paths.push(file.clone());
            }
            if all {
                fs::remove_dir_all(service_dir.join("Main")).unwrap();
            }
            let (changes, _) = collect_project_editor_changes(&args).unwrap();
            let told = (changes.instance_changes.iter())
                .flat_map(|change| {
                    change
                        .instances
                        .iter()
                        .map(move |instance| (change, instance))
                })
                .map(|(change, it)| {
                    format!(
                        "{} {} {}",
                        change.mode,
                        it.path_segments[1..].join("."),
                        it.class_name
                    )
                })
                .collect::<Vec<_>>();
            assert!(told.iter().any(|told| told == sent), "{file}: {told:?}");
        }
    }

    #[test]
    fn a_renamed_directory_deletes_the_old_scripts_and_creates_the_new_ones() {
        use crate::cli::ProjectSourceArgs;
        use crate::tests::support::{settings_document, settings_instance};

        let root = crate::tests::support::temp_dir("directory-rename-collection");
        let service_dir = root.join("src/ReplicatedStorage");
        fs::create_dir_all(service_dir.join("Shared")).unwrap();
        fs::write(root.join("renium.project.jsonc"), br#"{"schemaVersion":1}"#).unwrap();
        fs::write(
            service_dir.join("Shared/Util.luau"),
            "return { version = 1 }\n",
        )
        .unwrap();
        let mut util = settings_instance("editor:2", "Util", "ModuleScript", Some(1));
        util.properties.insert(
            "Source".into(),
            json!(crate::settings::EXTERNAL_SOURCE_MARKER),
        );
        settings_document(vec![
            settings_instance("editor:0", "ReplicatedStorage", "ReplicatedStorage", None),
            settings_instance("editor:1", "Shared", "Folder", Some(0)),
            util,
        ])
        .write_file(&root.join("instances/ReplicatedStorage.renium"))
        .unwrap();
        fs::rename(service_dir.join("Shared"), service_dir.join("Shared2")).unwrap();
        let mut args = PushEditorChangesArgs::new(
            ProjectSourceArgs {
                project_root: root.clone(),
                src_root: root.join("src"),
            },
            BridgeConnectionArgs::local(0.1),
        );
        args.changed_paths.extend([
            PathBuf::from("src/ReplicatedStorage/Shared"),
            PathBuf::from("src/ReplicatedStorage/Shared/Util.luau"),
            PathBuf::from("src/ReplicatedStorage/Shared2/Util.luau"),
        ]);
        args.exact_target_ids = true;
        args.targets_extend_paths = true;
        args.verify_sources = true;
        args.yes = true;
        let (changes, _) = collect_project_editor_changes(&args).unwrap();
        let described = changes
            .instance_changes
            .iter()
            .flat_map(|change| {
                change.instances.iter().map(move |instance| {
                    format!(
                        "{} {} {} {}",
                        change.mode,
                        instance.path_segments.join("."),
                        instance.class_name,
                        instance.settings_id
                    )
                })
            })
            .collect::<Vec<_>>();
        let deleted = described
            .iter()
            .filter(|entry| entry.starts_with("deleteInstances "))
            .collect::<Vec<_>>();
        let created = described
            .iter()
            .filter(|entry| entry.starts_with("upsertInstances "))
            .collect::<Vec<_>>();
        assert!(
            deleted.len() == 1
                && deleted[0].contains(" ReplicatedStorage.Shared.Util ModuleScript "),
            "{described:?}"
        );
        assert!(
            created
                .iter()
                .any(|entry| entry.contains(" ReplicatedStorage.Shared2 Folder "))
                && created
                    .iter()
                    .any(|entry| entry.contains(" ReplicatedStorage.Shared2.Util ModuleScript ")),
            "{described:?}"
        );
        let ids = |entries: &[&String]| {
            entries
                .iter()
                .map(|entry| entry.rsplit(' ').next().unwrap().to_string())
                .collect::<Vec<_>>()
        };
        let deleted_ids = ids(&deleted);
        let created_ids = ids(&created);
        assert!(
            !created_ids.iter().any(|id| deleted_ids.contains(id)),
            "a created instance reuses a deleted identity: deleted {deleted_ids:?} created {created_ids:?}"
        );
        assert_eq!(
            changes
                .source_changes
                .iter()
                .map(|change| change.path_segments.join("."))
                .collect::<Vec<_>>(),
            ["ReplicatedStorage.Shared2.Util"]
        );
    }

    #[test]
    fn package_root_overrides_do_not_trigger_desync_but_content_properties_do() {
        let mut root_override = model_pivot(&["Workspace", "Package"]);
        root_override
            .properties
            .insert("WorldPivot".to_string(), json!({}));
        root_override
            .attributes
            .insert("Configuration".to_string(), json!(true));
        let override_targets = editor_mutation_package_targets(
            &EditorChangeSet {
                property_changes: vec![root_override],
                ..Default::default()
            },
            None,
            |_, _| false,
        );
        assert_eq!(override_targets[0]["includeSelf"], false);

        let mut content_change = model_pivot(&["Workspace", "Package"]);
        content_change
            .properties
            .insert("Archivable".to_string(), json!(false));
        let content_targets = editor_mutation_package_targets(
            &EditorChangeSet {
                property_changes: vec![content_change],
                ..Default::default()
            },
            None,
            |_, _| false,
        );
        assert_eq!(content_targets[0]["includeSelf"], true);
    }

    #[test]
    fn a_named_script_push_keeps_what_a_pull_wrote_to_the_store() {
        use crate::cli::ProjectSourceArgs;

        let root = crate::tests::support::temp_dir("named-push-after-pull");
        fs::create_dir_all(root.join("src/shared")).unwrap();
        fs::create_dir_all(root.join("empty")).unwrap();
        let script = root.join("src/shared/Balance.luau");
        fs::write(&script, "return 1\n").unwrap();
        fs::write(
            root.join("renium.project.jsonc"),
            r#"{"schemaVersion":1,"tree":{"ReplicatedStorage":{"Shared":{"$path":"src/shared"}}}}"#,
        )
        .unwrap();
        let store = root.join("instances/ReplicatedStorage.renium");
        crate::rbx::model::source_only_settings_document(&root.join("empty"), "ReplicatedStorage")
            .unwrap()
            .write_file(&store)
            .unwrap();
        let mut args = PushEditorChangesArgs::new(
            ProjectSourceArgs {
                project_root: root.clone(),
                src_root: PathBuf::from("src"),
            },
            BridgeConnectionArgs::local(0.1),
        );
        args.changed_paths.push(script);
        let write_back = |args: &PushEditorChangesArgs| {
            let (changes, _) = collect_project_editor_changes(args).unwrap();
            for write in changes.settings_writes {
                write.document.write_file(&write.path).unwrap();
            }
        };
        write_back(&args);

        // A file beside the service folders changes too; it belongs to no service.
        fs::write(
            root.join("src/README.md"),
            "notes
",
        )
        .unwrap();
        let mut pulled = SettingsBytecode::read_file(&store).unwrap();
        pulled
            .instances
            .push(crate::settings::bytecode::SettingsBytecodeInstance::new(
                "pulled-folder".to_string(),
                "Finds".to_string(),
                "Folder".to_string(),
                Some(0),
            ));
        pulled.write_file(&store).unwrap();
        write_back(&args);
        assert!(
            SettingsBytecode::read_file(&store)
                .unwrap()
                .instances
                .iter()
                .any(|instance| instance.name == "Finds"),
            "the folder a pull added to the store survives a push of one script"
        );
    }

    #[test]
    fn the_text_of_a_mapped_script_alone_writes_no_store() {
        use crate::cli::ProjectSourceArgs;

        let root = crate::tests::support::temp_dir("mapped-script-text");
        let write = |path: &str, text: &str| {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        let project = json!({
            "schemaVersion": 1,
            "tree": {"ReplicatedStorage": {"Shared": {"$path": "code/shared"}}},
        });
        write("renium.project.jsonc", &project.to_string());
        write("src/ReplicatedStorage/Kit/Own.luau", "return 1\n");
        write("code/shared/Part/Mapped.luau", "return 1\n");
        let mut args = PushEditorChangesArgs::new(
            ProjectSourceArgs {
                project_root: root.clone(),
                src_root: PathBuf::from("src"),
            },
            BridgeConnectionArgs::local(0.1),
        );
        let both = [
            "src/ReplicatedStorage/Kit/Own.luau",
            "code/shared/Part/Mapped.luau",
        ];
        args.changed_paths = both.map(|path| root.join(path)).to_vec();
        let (made, _) = collect_project_editor_changes(&args).unwrap();
        assert_eq!(made.settings_writes.len(), 2, "each store gets its script");
        for write in made.settings_writes {
            write.document.write_file(&write.path).unwrap();
        }
        write("code/shared/Part/Mapped.luau", "return 2\n");
        for link_project_root in [None, Some(root.clone())] {
            args.changed_paths = vec![root.join("code/shared/Part/Mapped.luau")];
            args.link_project_root = link_project_root;
            let (changes, _) = collect_project_editor_changes(&args).unwrap();
            assert_eq!(changes.source_changes.len(), 1);
            let stores = (changes.settings_writes.iter()).map(|write| &write.path);
            assert_eq!(stores.collect::<Vec<_>>(), Vec::<&PathBuf>::new());
        }
    }

    #[test]
    fn a_named_mapped_folder_is_pushed_as_its_own_subtree() {
        use crate::cli::ProjectSourceArgs;

        let root = crate::tests::support::temp_dir("named-mapped-folder");
        fs::create_dir_all(root.join("src/shared")).unwrap();
        fs::create_dir_all(root.join("empty")).unwrap();
        fs::write(root.join("src/shared/Balance.luau"), "return 1\n").unwrap();
        fs::write(
            root.join("renium.project.jsonc"),
            r#"{"schemaVersion":1,"tree":{"ReplicatedStorage":{"Shared":{"$path":"src/shared"}}}}"#,
        )
        .unwrap();
        let mut store = crate::rbx::model::source_only_settings_document(
            &root.join("empty"),
            "ReplicatedStorage",
        )
        .unwrap();
        store
            .instances
            .push(crate::settings::bytecode::SettingsBytecodeInstance::new(
                "outside-folder".to_string(),
                "Finds".to_string(),
                "Folder".to_string(),
                Some(0),
            ));
        store
            .write_file(&root.join("instances/ReplicatedStorage.renium"))
            .unwrap();
        let mut args = PushEditorChangesArgs::new(
            ProjectSourceArgs {
                project_root: root.clone(),
                src_root: PathBuf::from("src"),
            },
            BridgeConnectionArgs::local(0.1),
        );
        args.changed_paths.push(root.join("src/shared"));
        let (changes, _) = collect_project_editor_changes(&args).unwrap();
        assert_eq!(
            changes
                .source_changes
                .iter()
                .map(|change| change.path_segments.join("."))
                .collect::<Vec<_>>(),
            ["ReplicatedStorage.Shared.Balance"]
        );
        assert!(
            changes.instance_changes.iter().all(|change| {
                !change.allow_deletes
                    && change
                        .instances
                        .iter()
                        .all(|instance| instance.settings_id != "outside-folder")
            }),
            "a named folder leaves the rest of its service alone"
        );
    }

    #[test]
    fn a_package_may_be_moved_turned_and_hidden_where_it_stands() {
        let classes = ["Model", "Part", "Frame", "ScreenGui"];
        let own = [
            "WorldPivot",
            "CFrame",
            "Position",
            "Orientation",
            "Rotation",
            "Enabled",
        ];
        let allowed = |class: &str| {
            let names = own.into_iter();
            names
                .filter(|name| package_root_property_is_override(class, name))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            classes.map(allowed),
            [
                &["WorldPivot"][..],
                &["CFrame", "Position", "Orientation"],
                &["Position", "Rotation"],
                &["Enabled"],
            ]
        );
        for class in ["ParticleEmitter", "Folder"] {
            assert!(allowed(class).is_empty(), "{class}");
        }
    }

    #[test]
    fn a_named_folder_takes_the_mapped_ones_inside_it_along() {
        use crate::cli::ProjectSourceArgs;

        let root = crate::tests::support::temp_dir("named-folder-with-another");
        let folders = ["src/shared", "src/inner"].map(|folder| root.join(folder));
        for folder in &folders {
            fs::create_dir_all(folder).unwrap();
        }
        fs::write(root.join("src/shared/Balance.luau"), "return 1\n").unwrap();
        fs::write(root.join("src/inner/Hidden.luau"), "return 2\n").unwrap();
        fs::write(
            root.join("renium.project.jsonc"),
            r#"{"schemaVersion":1,"tree":{"ReplicatedStorage":{"Shared":{"$path":"src/shared"}},"ServerStorage":{"Inner":{"$path":"src/inner"}}}}"#,
        )
        .unwrap();
        let loaded = config::load_project(Some(&root.join("renium.project.jsonc")), None).unwrap();
        let stage = config::stage_project(&loaded).unwrap();
        let found = |named: &str| {
            let named = [root.join(named)];
            let found = named_push_folders(&loaded, &named, stage.root(), &HashSet::new()).unwrap();
            (found.subtrees, found.services.len(), found.staged.len())
        };
        let (mut below, services, staged) = found("src");
        below.sort_by_key(|folder| folders.iter().position(|one| one == folder));
        assert_eq!((below, services, staged), (folders.to_vec(), 1, 2));
        assert_eq!(found("src/shared/Balance.luau"), (Vec::new(), 0, 0));
        assert_eq!(found("src/shared"), (folders[..1].to_vec(), 0, 1));
        let inside = NamedPushFolders {
            subtrees: vec![root.join("src/shared")],
            services: vec![root.join("src"), root.join("src/shared/deep")],
            ..Default::default()
        };
        for (file, covered) in [
            ("shared/A", true),
            ("other/A", false),
            ("shared/deep/A", false),
        ] {
            assert_eq!(
                inside.cover(&root.join("src").join(file)),
                covered,
                "{file}"
            );
        }
        let mut args = PushEditorChangesArgs::new(
            ProjectSourceArgs {
                project_root: root.clone(),
                src_root: PathBuf::from("src"),
            },
            BridgeConnectionArgs::local(0.1),
        );
        args.changed_paths.push(root.join("src"));
        let (changes, _) = collect_project_editor_changes(&args).unwrap();
        let sent = (changes.source_changes.iter())
            .map(|change| change.path_segments.join("."))
            .collect::<BTreeSet<_>>();
        let scripts = [
            "ReplicatedStorage.Shared.Balance",
            "ServerStorage.Inner.Hidden",
        ];
        assert_eq!(sent, scripts.map(String::from).into());
    }

    #[test]
    fn a_check_of_scripts_that_the_project_does_not_have_says_so() {
        use crate::cli::ProjectSourceArgs;

        let root = crate::tests::support::project_dir("check-without-scripts");
        fs::create_dir_all(root.join("src/ReplicatedStorage")).unwrap();
        fs::create_dir_all(root.join("other")).unwrap();
        fs::write(root.join("other/Mine.luau"), "return 1\n").unwrap();
        let args = |verify: bool, verify_sources: bool| {
            let mut args = PushEditorChangesArgs::new(
                ProjectSourceArgs {
                    project_root: root.clone(),
                    src_root: PathBuf::from("src"),
                },
                BridgeConnectionArgs::local(0.1),
            );
            args.changed_paths.push(root.join("other/Mine.luau"));
            (args.verify, args.verify_sources) = (verify, verify_sources);
            args
        };
        let changes = EditorChangeSet::default();
        for (verify, sources, refused) in [
            (true, false, true),
            (false, true, true),
            (false, false, false),
        ] {
            let checked = validate_source_verification_selection(&args(verify, sources), &changes);
            assert_eq!(checked.is_err(), refused, "{verify} {sources}");
        }
        let bridge = crate::studio::bridge::routing_tests::fixture();
        let refused = push_selected_editor_changes(args(true, false), &bridge).unwrap_err();
        assert!(
            format!("{refused:#}").contains("None of the requested scripts matched"),
            "{refused:#}"
        );
        let checked = verify_editor_sources_only(&bridge, &changes).unwrap();
        assert_eq!(
            (&checked["pushed"], &checked["sourceVerified"]),
            (&json!(false), &json!(0))
        );
    }

    #[test]
    fn a_named_file_that_is_no_script_pushes_only_the_instance_it_makes() {
        use crate::cli::ProjectSourceArgs;

        let root = crate::tests::support::temp_dir("named-mapped-file");
        fs::create_dir_all(root.join("src/shared")).unwrap();
        fs::create_dir_all(root.join("empty")).unwrap();
        fs::write(root.join("src/shared/Balance.luau"), "return 1\n").unwrap();
        fs::write(root.join("src/shared/notes.txt"), "to do\n").unwrap();
        let sidecar = root.join("src/shared/Pad.meta.json");
        fs::write(
            &sidecar,
            r#"{"className": "Script", "properties": {"Disabled": false}}"#,
        )
        .unwrap();
        fs::write(
            root.join("renium.project.jsonc"),
            r#"{"schemaVersion":1,"tree":{"ReplicatedStorage":{"Shared":{"$path":"src/shared"}}}}"#,
        )
        .unwrap();
        let mut store = crate::rbx::model::source_only_settings_document(
            &root.join("empty"),
            "ReplicatedStorage",
        )
        .unwrap();
        store
            .instances
            .push(crate::settings::bytecode::SettingsBytecodeInstance::new(
                "outside-folder".to_string(),
                "Finds".to_string(),
                "Folder".to_string(),
                Some(0),
            ));
        store
            .write_file(&root.join("instances/ReplicatedStorage.renium"))
            .unwrap();
        let mut pad = crate::settings::bytecode::SettingsBytecodeInstance::new(
            "pad".to_string(),
            "Pad".to_string(),
            "Script".to_string(),
            Some(0),
        );
        pad.properties.insert("Enabled".to_string(), json!(false));
        store.instances = vec![
            crate::settings::bytecode::SettingsBytecodeInstance::new(
                "shared".to_string(),
                "Shared".to_string(),
                "Folder".to_string(),
                None,
            ),
            pad,
        ];
        store
            .write_file(&root.join("instances/ReplicatedStorage/Shared.renium"))
            .unwrap();
        let pushed = |path: PathBuf| {
            let mut args = PushEditorChangesArgs::new(
                ProjectSourceArgs {
                    project_root: root.clone(),
                    src_root: PathBuf::from("src"),
                },
                BridgeConnectionArgs::local(0.1),
            );
            args.changed_paths.push(path);
            collect_project_editor_changes(&args).unwrap().0
        };

        let described = pushed(sidecar);
        assert!(
            described
                .instance_changes
                .iter()
                .all(|change| change.mode == "upsertInstances" && !change.allow_deletes),
            "a metadata file does not reconcile its service"
        );
        assert!(
            described.whole_instances.is_empty(),
            "nor what stands below the instance it describes"
        );
        let paths = described
            .instance_changes
            .iter()
            .flat_map(|change| &change.instances)
            .map(|instance| instance.path_segments.join("."))
            .collect::<Vec<_>>();
        assert_eq!(
            paths,
            ["ReplicatedStorage.Shared", "ReplicatedStorage.Shared.Pad"],
            "the instance the file describes, below its parent"
        );
        assert!(
            (described.property_changes.iter())
                .any(|change| change.properties.get("Enabled") == Some(&json!(true))),
            "what the file gives counts over the store"
        );

        let carried = pushed(root.join("src/shared/notes.txt"));
        assert!(
            carried.instance_changes.is_empty() && carried.source_changes.is_empty(),
            "a file that makes no instance pushes nothing"
        );
    }

    #[test]
    fn a_named_sync_rule_source_is_pushed_as_the_whole_instance_it_makes() {
        use crate::cli::ProjectSourceArgs;

        let root = crate::tests::support::temp_dir("named-model-file");
        fs::create_dir_all(root.join("src/shared/New")).unwrap();
        fs::create_dir_all(root.join("empty")).unwrap();
        fs::write(root.join("src/shared/Balance.luau"), "return 1\n").unwrap();
        let model = root.join("src/shared/New/Map.model.json");
        fs::write(
            &model,
            r#"{"className": "Folder", "children": [{"name": "Pad", "className": "Part"}]}"#,
        )
        .unwrap();
        fs::write(
            root.join("renium.project.jsonc"),
            r#"{"schemaVersion":1,
                "syncRules":[{"pattern":"**/*.model.json","use":"model-json","suffix":".model.json"}],
                "tree":{"ReplicatedStorage":{"Shared":{"$path":"src/shared"}}}}"#,
        )
        .unwrap();
        let mut store = crate::rbx::model::source_only_settings_document(
            &root.join("empty"),
            "ReplicatedStorage",
        )
        .unwrap();
        store
            .instances
            .push(crate::settings::bytecode::SettingsBytecodeInstance::new(
                "outside-folder".to_string(),
                "Finds".to_string(),
                "Folder".to_string(),
                Some(0),
            ));
        store
            .write_file(&root.join("instances/ReplicatedStorage.renium"))
            .unwrap();
        store.instances = vec![crate::settings::bytecode::SettingsBytecodeInstance::new(
            "shared".to_string(),
            "Shared".to_string(),
            "Folder".to_string(),
            None,
        )];
        store
            .write_file(&root.join("instances/ReplicatedStorage/Shared.renium"))
            .unwrap();
        let mut args = PushEditorChangesArgs::new(
            ProjectSourceArgs {
                project_root: root.clone(),
                src_root: PathBuf::from("src"),
            },
            BridgeConnectionArgs::local(0.1),
        );
        args.changed_paths.push(model);
        // Studio may lack a folder no store holds; a script on the way is made
        // by a push that sends its file as well.
        for (script, planned, makes_new) in [
            (false, false, true),
            (false, true, true),
            (true, false, false),
            (true, true, true),
        ] {
            if script {
                fs::write(root.join("src/shared/New/init.luau"), "return 1\n").unwrap();
            }
            args.link_project_root = planned.then(|| root.clone());
            let (changes, _) = collect_project_editor_changes(&args).unwrap();
            assert!(
                changes
                    .instance_changes
                    .iter()
                    .all(|change| change.mode == "upsertInstances" && !change.allow_deletes),
                "the file does not reconcile its service"
            );
            let paths = changes
                .instance_changes
                .iter()
                .flat_map(|change| &change.instances)
                .map(|instance| (instance.path_segments.join("."), !instance.anchor_only))
                .collect::<Vec<_>>();
            assert_eq!(
                paths,
                [
                    ("ReplicatedStorage.Shared", false),
                    ("ReplicatedStorage.Shared.New", makes_new),
                    ("ReplicatedStorage.Shared.New.Map", true),
                    ("ReplicatedStorage.Shared.New.Map.Pad", true)
                ]
                .map(|(path, made)| (path.to_string(), made)),
                "script {script}, planned {planned}"
            );
            let whole = changes
                .whole_instances
                .iter()
                .map(|(service, path)| format!("{service}: {}", path.path_segments.join(".")))
                .collect::<Vec<_>>();
            assert_eq!(
                whole,
                ["ReplicatedStorage: ReplicatedStorage.Shared.New.Map"],
                "what Studio holds below Map beyond the file is looked up and removed"
            );
        }
    }

    #[test]
    fn new_mapped_script_metadata_is_published_before_later_deletion() {
        use crate::cli::ProjectSourceArgs;

        let root = crate::tests::support::temp_dir("mapped-source-identity-lifecycle");
        fs::create_dir_all(root.join("src/shared")).unwrap();
        fs::write(
            root.join("renium.project.jsonc"),
            r#"{"schemaVersion":1,"tree":{"ReplicatedStorage":{"$path":"src/shared"}}}"#,
        )
        .unwrap();
        let source = root.join("src/shared/Temporary.luau");
        fs::write(&source, "return 99\n").unwrap();
        let mut args = PushEditorChangesArgs::new(
            ProjectSourceArgs {
                project_root: root.clone(),
                src_root: PathBuf::from("src"),
            },
            BridgeConnectionArgs::local(0.1),
        );
        args.changed_paths.push(source.clone());
        let store = root.join("instances/ReplicatedStorage.renium");
        let (mut created, _stage) = collect_project_editor_changes(&args).unwrap();
        assert!(
            !store.exists(),
            "collection must not publish before Studio succeeds"
        );
        let write = created
            .settings_writes
            .iter()
            .find(|write| write.path == store)
            .unwrap();
        let id = write
            .document
            .instances
            .iter()
            .find(|v| v.name == "Temporary")
            .unwrap()
            .settings_id
            .clone();
        let transaction = EditorSettingsTransaction::apply(&mut created, (&root, &root)).unwrap();
        transaction.commit();
        fs::remove_file(&source).unwrap();
        let (deleted, _) = collect_project_editor_changes(&args).unwrap();
        let removal = deleted
            .instance_changes
            .iter()
            .find(|v| v.mode == "deleteInstances")
            .unwrap();
        assert_eq!(removal.instances.len(), 1);
        assert_eq!(removal.instances[0].settings_id, id);
        assert_eq!(
            removal.instances[0].path_segments,
            ["ReplicatedStorage", "Temporary"]
        );
        let write = deleted
            .settings_writes
            .iter()
            .find(|write| write.path == store)
            .unwrap();
        assert!(
            !write
                .document
                .instances
                .iter()
                .any(|v| v.name == "Temporary")
        );
        assert!(
            SettingsBytecode::read_file(&store)
                .unwrap()
                .instances
                .iter()
                .any(|v| v.name == "Temporary")
        );
    }

    #[test]
    fn rows_that_depend_on_others_follow_them() {
        let row = |name: &str, properties: &[&str]| {
            let mut row = model_pivot(&["Workspace", "Rig", name]);
            for property in properties {
                row.properties.insert((*property).to_string(), json!(1));
            }
            row
        };
        let mut description = row("Description", &["HatAccessory"]);
        description.class_name = "HumanoidDescription".into();
        let mut rows = vec![
            row("Torso", &["CFrame"]),
            description,
            row("Neck", &["C0", "Part0", "Part1"]),
            row("Weld", &["Part1"]),
            row("Fitted", &["C1"]),
            row("Head", &["CFrame", "Anchored"]),
            row("Rigid", &["Attachment0"]),
            row("Arm", &[]),
        ];
        dependent_rows_last(&mut rows);
        let order = rows
            .iter()
            .map(|row| row.path_segments[2].as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            order,
            [
                "Torso",
                "Head",
                "Arm",
                "Description",
                "Neck",
                "Weld",
                "Fitted",
                "Rigid"
            ]
        );
    }

    #[test]
    fn imported_engine_fields_wait_for_the_import_to_land() {
        let mut import = replacement_fixture();
        import.post_apply_properties_by_class = [
            ("SurfaceAppearance", "TexturePack"),
            ("MeshPart", "MeshId"),
            ("WeldConstraint", "State"),
        ]
        .map(|(class, omitted)| (class.into(), HashSet::from([omitted.into()])))
        .into();
        let row = |segments: &[&str], class_name: &str, properties: &[(&str, Value)]| {
            EditorPropertyChange {
                service: "ReplicatedStorage".into(),
                settings_id: None,
                path_segments: segments.iter().map(|s| s.to_string()).collect(),
                path_ordinals: vec![1; segments.len()],
                class_name: class_name.into(),
                properties: properties
                    .iter()
                    .map(|(name, value)| (name.to_string(), value.clone()))
                    .collect(),
                reset_properties: Vec::new(),
                attributes: Map::new(),
                deleted_attributes: Vec::new(),
                ..Default::default()
            }
        };
        let mut changes = EditorChangeSet {
            property_changes: vec![
                row(
                    &["ReplicatedStorage"],
                    "ReplicatedStorage",
                    &[("SourceAssetId", json!(7))],
                ),
                row(
                    &["ReplicatedStorage", "Car", "Body", "SurfaceAppearance"],
                    "SurfaceAppearance",
                    &[
                        ("TexturePack", json!("rbxassetid://1")),
                        ("Color", json!({"_type": "Color3", "r": 1, "g": 1, "b": 1})),
                    ],
                ),
                row(
                    &["ReplicatedStorage", "Car", "Body", "Mesh"],
                    "MeshPart",
                    &[
                        ("MeshId", json!("rbxassetid://2")),
                        ("SourceAssetId", json!(7)),
                    ],
                ),
                row(
                    &["ReplicatedStorage", "Car", "Body", "Weld"],
                    "WeldConstraint",
                    &[("State", json!(3))],
                ),
            ],
            ..EditorChangeSet::default()
        };
        defer_imported_native_root_rows(&mut changes, Some(&import));
        assert_eq!(changes.deferred_native_rows.len(), 3);
        assert_eq!(
            individual_import_write_count(&changes.deferred_native_rows),
            4
        );
        assert_eq!(changes.property_changes.len(), 3);
        for row in [&changes.property_changes[0], &changes.property_changes[2]] {
            assert_eq!(
                row.properties.keys().collect::<Vec<_>>(),
                ["SourceAssetId"],
                "the import brings it"
            );
        }
        assert_eq!(
            changes.property_changes[1]
                .properties
                .keys()
                .collect::<Vec<_>>(),
            vec!["Color"]
        );
        assert!(
            changes.deferred_native_rows[0]
                .properties
                .contains_key("TexturePack")
        );
        let mesh = &changes.deferred_native_rows[1].properties;
        assert!(mesh.contains_key("MeshId"));
        assert_eq!(mesh["CollisionFidelity"]["name"], "Default");
        let mut untouched = EditorChangeSet {
            property_changes: vec![row(
                &["ReplicatedStorage", "Car"],
                "Model",
                &[("Scale", json!(2.0))],
            )],
            ..EditorChangeSet::default()
        };
        defer_imported_native_root_rows(&mut untouched, None);
        assert!(untouched.deferred_native_rows.is_empty());
        assert_eq!(untouched.property_changes.len(), 1);
        let mut elsewhere = row(
            &["Workspace", "Mesh"],
            "MeshPart",
            &[("MeshId", json!("rbxassetid://2"))],
        );
        elsewhere.service = "Workspace".into();
        untouched.property_changes = vec![elsewhere];
        defer_imported_native_root_rows(&mut untouched, Some(&import));
        assert!(untouched.deferred_native_rows.is_empty());
        assert_eq!(untouched.property_changes[0].properties.len(), 1);

        let target = json!({"_type": "Ref", "settingsId": "target"});
        let mut reference = row(
            &["ReplicatedStorage", "Car", "Driver"],
            "ObjectValue",
            &[("Value", target.clone()), ("Archivable", json!(true))],
        );
        reference.attributes.insert("Seat".into(), json!(1));
        reference.attributes_complete = true;
        untouched.property_changes = vec![reference];
        import.post_apply_properties_by_class =
            HashMap::from([("ObjectValue".into(), HashSet::from(["Value".into()]))]);
        let sent = crate::studio::native::editor::collect_post_import_property_changes(
            &untouched,
            Some(&import),
            false,
        );
        assert_eq!(sent.len(), 1);
        assert_eq!(
            sent[0].properties,
            Map::from_iter([("Value".into(), target)])
        );
        assert!(sent[0].attributes.is_empty());
        assert!(
            !sent[0].attributes_complete,
            "the import brought the attributes, which stay"
        );

        for (pack, is_new, writes) in [("", true, 0), ("", false, 1), ("rbxassetid://1", true, 1)] {
            let decal = row(
                &["ReplicatedStorage", "Face"],
                "Decal",
                &[("TexturePack", json!(pack))],
            );
            let place = (decal.path_segments.clone(), decal.path_ordinals.clone());
            untouched.property_changes = vec![decal];
            let missing = is_new.then_some(place).into_iter().collect();
            let rows = take_pre_routed_protected_writes(&mut untouched, None, &missing);
            assert_eq!(rows.len(), writes, "{pack:?} on a new decal: {is_new}");
            assert!(untouched.property_changes.is_empty());
        }
    }

    #[test]
    fn only_anchors_at_their_studio_place_spare_the_structural_snapshot() {
        let anchor = || crate::editor::types::EditorInstanceDescriptor {
            path_segments: vec!["Workspace".into(), "Rail".into()],
            path_ordinals: vec![1, 2],
            previous_path_segments: vec!["Workspace".into(), "Rail".into()],
            previous_path_ordinals: vec![1, 2],
            anchor_only: true,
            ..Default::default()
        };
        let upsert = |instance: crate::editor::types::EditorInstanceDescriptor| {
            vec![crate::editor::types::EditorInstanceChange {
                mode: "upsertInstances".into(),
                service: "Workspace".into(),
                allow_deletes: false,
                instances: vec![anchor(), instance],
                preserve_instances: Vec::new(),
            }]
        };
        assert!(!changes_instances(&upsert(anchor()), None));
        // Studio lists the namesakes in another order: the value read by
        // path before the push would be another instance's.
        let mut reordered = anchor();
        reordered.previous_path_ordinals = vec![1, 1];
        assert!(changes_instances(&upsert(reordered), None));
        let mut created = anchor();
        created.anchor_only = false;
        assert!(changes_instances(&upsert(created), None));
        let mut unplaced = anchor();
        unplaced.previous_path_segments.clear();
        unplaced.previous_path_ordinals.clear();
        assert!(!changes_instances(&upsert(unplaced.clone()), None));
        unplaced.ambiguous_siblings = true;
        assert!(changes_instances(&upsert(unplaced), None));
        let mut identified = anchor();
        identified.previous_settings_id = Some("debug:0_1".into());
        assert!(changes_instances(&upsert(identified), None));
        let mut removal = upsert(anchor());
        removal[0].mode = "deleteInstances".into();
        assert!(changes_instances(&removal, None));

        // What an import adds, a rollback takes out again by itself.
        let place = |names: &[&str]| {
            names
                .iter()
                .map(|name| name.to_string())
                .collect::<Vec<_>>()
        };
        let mut import = super::sync_tests::replacement_fixture();
        import.groups[0].additive = true;
        import.groups[0].service = "Workspace".into();
        import.groups[0].root_paths = vec![crate::editor::types::EditorBinaryRootPath {
            path_segments: place(&["Workspace", "Rail", "New"]),
            path_ordinals: vec![1, 2, 1],
        }];
        for (path, ordinals, snapshot) in [
            (
                &["Workspace", "Rail", "New", "Script"][..],
                &[1, 2, 1, 1][..],
                false,
            ),
            (&["Workspace", "Rail", "Other"], &[1, 2, 1], true),
        ] {
            let changes = EditorChangeSet {
                instance_changes: upsert(crate::editor::types::EditorInstanceDescriptor {
                    path_segments: place(path),
                    path_ordinals: ordinals.to_vec(),
                    ..Default::default()
                }),
                source_changes: vec![EditorSourceChange {
                    service: "Workspace".into(),
                    settings_id: None,
                    path_segments: place(path),
                    path_ordinals: ordinals.to_vec(),
                    class_name: "Script".into(),
                    source: Some(String::new()),
                    deleted: false,
                }],
                ..Default::default()
            };
            let services = vec!["Workspace".to_string()];
            let sent = EditorTransaction::parameters(&changes, Some(&import), "id", services, None);
            assert_eq!(sent["hasInstanceChanges"], snapshot, "{path:?}");
            assert_eq!(
                sent["sourceChanges"].as_array().unwrap().is_empty(),
                !snapshot
            );
        }
    }

    /// Studio unfastens a removed joint ahead of a patch that places parts of
    /// its service, and hears of it with no other push.
    #[test]
    fn a_removed_joint_goes_ahead_of_a_patch_that_places_parts() {
        use crate::editor::types::{
            BulkColumnKind, BulkPropertyColumn, BulkPropertyValues, EditorBulkPropertyPatch,
        };
        let patch = |service: &str, name: &str| EditorBulkPropertyPatch {
            service: service.into(),
            strings: Vec::new(),
            nodes: Vec::new(),
            columns: vec![BulkPropertyColumn {
                kind: BulkColumnKind::Property,
                property_name: name.into(),
                rows: Vec::new(),
                values: BulkPropertyValues::F64(Vec::new()),
            }],
            field_count: 0,
            instance_count: 0,
            expected_terrain_digest: None,
            return_old_values: false,
            package_targets: Vec::new(),
            other_ids: false,
        };
        let joint = EditorPropertyChange {
            service: "Workspace".into(),
            class_name: "Weld".into(),
            reset_properties: vec!["Part1".into()],
            ..Default::default()
        };
        for (patches, sent) in [
            (vec![], 0),
            (vec![patch("Workspace", "Transparency")], 0),
            (vec![patch("ReplicatedStorage", "CFrame")], 0),
            (vec![patch("Workspace", "CFrame")], 1),
        ] {
            let changes = EditorChangeSet {
                bulk_property_patches: patches,
                removed_joints: vec![joint.clone()],
                ..Default::default()
            };
            let services = vec!["Workspace".to_string()];
            let told = EditorTransaction::parameters(&changes, None, "id", services, None);
            let told = told["propertyChanges"].as_array().unwrap();
            assert_eq!(told.len(), sent);
            assert!(told.iter().all(|row| row["className"] == "Weld"));
        }
    }

    /// Studio has to know of the joints that a patch writes to before rows, or
    /// an earlier request of a large patch, place the parts they hold.
    #[test]
    fn a_push_tells_of_the_joints_of_a_patch_before_it_places_their_parts() {
        use crate::editor::types::{
            BulkColumnKind, BulkPropertyColumn, BulkPropertyValues, BulkTreeNode,
            EditorBulkPropertyPatch,
        };
        let node = |parent, ordinal, name_idx, class_idx| BulkTreeNode {
            parent,
            ordinal,
            name_idx,
            class_idx,
        };
        let column = |name: &str, rows: &[u32]| BulkPropertyColumn {
            kind: BulkColumnKind::Property,
            property_name: name.into(),
            rows: rows.to_vec(),
            values: BulkPropertyValues::BoolConst(true),
        };
        let words = [
            "Rig",
            "Model",
            "Waist",
            "Motor6D",
            "Lamp",
            "PointLight",
            "WeldConstraint",
        ];
        let patch = EditorBulkPropertyPatch {
            service: "Workspace".into(),
            strings: words.map(String::from).to_vec(),
            nodes: vec![
                node(0, 2, 0, 1),
                node(1, 1, 2, 3),
                node(1, 1, 4, 5),
                node(1, 3, 2, 6),
            ],
            columns: vec![
                column("StreamingEnabled", &[0]),
                column("C0", &[2]),
                column("C1", &[2]),
                column("Enabled", &[0, 3, 4]),
                column("CFrame", &[1]),
            ],
            field_count: 7,
            instance_count: 4,
            expected_terrain_digest: None,
            return_old_values: false,
            package_targets: Vec::new(),
            other_ids: false,
        };
        let large = EditorBulkPropertyPatch {
            field_count: 200_000,
            ..patch.clone()
        };
        let row = |service: &str, class: &str, name: &str| EditorPropertyChange {
            service: service.into(),
            class_name: class.into(),
            properties: [(name.to_string(), json!(1))].into_iter().collect(),
            ..Default::default()
        };
        let held = [
            ("Motor6D", json!([1, 2, 1])),
            ("WeldConstraint", json!([1, 2, 3])),
        ];
        for (patch, row, tells) in [
            (&patch, row("Workspace", "Part", "CFrame"), true),
            (&patch, row("Workspace", "Part", "Transparency"), false),
            (&patch, row("Workspace", "Attachment", "CFrame"), false),
            (&patch, row("ReplicatedStorage", "Part", "CFrame"), false),
            (&large, row("Workspace", "Part", "Transparency"), true),
        ] {
            let changes = EditorChangeSet {
                bulk_property_patches: vec![patch.clone()],
                property_changes: vec![row],
                ..Default::default()
            };
            let services = vec!["Workspace".to_string()];
            let told = EditorTransaction::parameters(&changes, None, "id", services, None);
            let told = told["propertyChanges"].as_array().unwrap()[1..].iter();
            let told = told.map(|joint| {
                assert_eq!(joint["pathSegments"], json!(["Workspace", "Rig", "Waist"]));
                assert_eq!(joint["resetProperties"], json!(["Part1"]));
                (
                    joint["className"].as_str().unwrap(),
                    joint["pathOrdinals"].clone(),
                )
            });
            assert_eq!(
                told.collect::<Vec<_>>(),
                if tells { &held[..] } else { &[] }
            );
        }
    }

    /// The rows of joints go after the patch that places the parts they hold,
    /// and every other row ahead of it.
    #[test]
    fn the_rows_of_joints_go_after_the_patch_that_places_their_parts() {
        use crate::editor::types::{
            BulkColumnKind, BulkPropertyColumn, BulkPropertyValues, BulkTreeNode,
            EditorBulkPropertyPatch,
        };
        use crate::studio::native::editor::send_editor_change_batches_with_options;
        let row = |name: &str, class: &str, property: &str| EditorPropertyChange {
            service: "Workspace".into(),
            path_segments: vec!["Workspace".into(), name.into()],
            path_ordinals: vec![1, 1],
            class_name: class.into(),
            properties: [(property.to_string(), json!(0.5))].into_iter().collect(),
            ..Default::default()
        };
        let rows = [
            row("Waist", "Motor6D", "Part1"),
            row("Torso", "Part", "CustomPhysicalProperties"),
            row("Grip", "Weld", "C0"),
            row("Lamp", "PointLight", "Enabled"),
        ];
        for (placed, order) in [
            ("CFrame", "Torso Lamp | Waist Grip"),
            ("Transparency", "Waist Torso Grip Lamp |"),
        ] {
            let changes = EditorChangeSet {
                property_changes: rows.to_vec(),
                bulk_property_patches: vec![EditorBulkPropertyPatch {
                    service: "Workspace".into(),
                    strings: vec!["Arm".into(), "Part".into()],
                    nodes: vec![BulkTreeNode {
                        parent: 0,
                        ordinal: 1,
                        name_idx: 0,
                        class_idx: 1,
                    }],
                    columns: vec![BulkPropertyColumn {
                        kind: BulkColumnKind::Property,
                        property_name: placed.into(),
                        rows: vec![1],
                        values: BulkPropertyValues::F32(vec![0.5]),
                    }],
                    field_count: 1,
                    instance_count: 1,
                    expected_terrain_digest: None,
                    return_old_values: false,
                    package_targets: Vec::new(),
                    other_ids: false,
                }],
                ..Default::default()
            };
            let mut sent = Vec::new();
            let mut send = |steps: Vec<(&'static str, Value)>| {
                let answers = steps.into_iter().map(|(method, request)| {
                    if method == "applyEditorBulkProperties" {
                        sent.push("|".to_string());
                    }
                    for row in request["propertyChanges"].as_array().into_iter().flatten() {
                        sent.push(row["pathSegments"][1].as_str().unwrap().into());
                    }
                    json!({"ok": true, "verified": 1, "exactRetained": true})
                });
                Ok(answers.collect())
            };
            let bridge = crate::studio::bridge::routing_tests::fixture();
            let to = (&bridge, &mut send as &mut _);
            send_editor_change_batches_with_options(to, &changes, None, Some("id"), None).unwrap();
            assert_eq!(sent.join(" "), order);
        }
    }

    #[test]
    fn a_final_line_break_only_the_file_has_is_an_edit_to_send() {
        use super::{editor_sources_match, studio_holds_source};
        // (file, Studio, already held, accepted after a write)
        let cases = [
            ("return 1", "return 1", true, true),
            ("a\r\nb", "a\nb", true, true),
            ("return 1\n", "return 1", false, true),
            ("return 1\r\n", "return 1", false, true),
            ("return 1", "return 1\n", false, false),
            ("return 1\n\n", "return 1", false, false),
            ("return 1", "return 2", false, false),
        ];
        for (file, studio, held, accepted) in cases {
            assert_eq!(
                studio_holds_source(file, studio),
                held,
                "{file:?} {studio:?}"
            );
            assert_eq!(
                editor_sources_match(file, studio),
                accepted,
                "{file:?} {studio:?}"
            );
        }
    }

    /// Studio ends all lines in one way, so a script whose file mixes two is
    /// known by the copy of the last sync, not by the digest of what it holds.
    #[test]
    fn a_script_of_mixed_line_ends_is_as_the_last_sync_left_it() -> anyhow::Result<()> {
        use super::{EditorChangeSet, LiveSource, StudioChangedScripts, held_by_studio};
        use crate::automation::reconcile::LastSync;
        use crate::editor::types::{EditorHistoryEntry, EditorSourceChange};
        use crate::snapshot::export::{SyncedFiles, collect_publish_hashes};
        use std::collections::HashMap;
        use std::path::PathBuf;
        use std::sync::Arc;
        let root = crate::tests::support::temp_dir("mixed-line-ends");
        let file = PathBuf::from("src/ServerStorage/Code.luau");
        std::fs::create_dir_all(root.join("src/ServerStorage"))?;
        std::fs::write(root.join(&file), "one\r\ntwo\nthree\n")?;
        let paths = [file.clone()];
        let state = root.join(".renium/reconcile/pair.pull.rmp");
        std::fs::create_dir_all(state.parent().unwrap())?;
        let synced = SyncedFiles {
            path: state.clone(),
            ..Default::default()
        };
        let hashes = collect_publish_hashes(&root, &paths)?;
        let synced = synced.remember(&paths, &[], &hashes, Default::default())?;
        let mut args = crate::cli::PushEditorChangesArgs::new(
            crate::cli::ProjectSourceArgs {
                project_root: root.clone(),
                src_root: "src".into(),
            },
            crate::cli::BridgeConnectionArgs::local(0.1),
        );
        args.last_sync = Some(Arc::clone(&synced.hashes));
        args.pair_state = Some(LastSync {
            state,
            place: Arc::new(|| None),
            files: Arc::new(Some(synced).into()),
            sent: false,
        });
        let (service, id) = ("ServerStorage".to_string(), Some("code".to_string()));
        let segments = vec![service.clone(), "Code".to_string()];
        let changes = EditorChangeSet {
            source_changes: vec![EditorSourceChange {
                service: service.clone(),
                settings_id: id.clone(),
                path_segments: segments.clone(),
                path_ordinals: vec![1, 1],
                class_name: "ModuleScript".into(),
                source: Some("one\r\ntwo\nedited\n".into()),
                deleted: false,
            }],
            history_entries: vec![EditorHistoryEntry {
                service,
                source_path: Some(root.join(&file)),
                settings_id: id,
                path_segments: segments,
                path_ordinals: vec![1, 1],
                class_name: "ModuleScript".into(),
                source_key: None,
                settings_before: None,
            }],
            ..EditorChangeSet::default()
        };
        let held = |studio: &str| {
            let live = LiveSource {
                source: studio.into(),
                class_name: Some("ModuleScript".into()),
            };
            held_by_studio(&changes, [0].iter(), &HashMap::from([(0, Ok(live))]), &args)
        };
        let text = held("one\ntwo\nthree")?.remove(&root.join(&file));
        assert_eq!(text, Some(Some(b"one\ntwo\nthree\n".to_vec())));
        let changed = held("one\ntwo\nfour").unwrap_err();
        assert!(changed.is::<StudioChangedScripts>(), "{changed:#}");
        Ok(())
    }

    /// A push counts the scripts Studio holds without the file's final line
    /// break; other line breaks are the same script, sent or not. What stands
    /// where the push makes a script or moves one from is another script.
    #[test]
    fn a_push_counts_the_scripts_studio_holds_without_the_final_line_break() -> anyhow::Result<()> {
        use super::{EditorChangeSet, drop_unchanged_source_changes, verify_editor_source_changes};
        use crate::editor::types::{
            EditorInstanceChange, EditorInstanceDescriptor, EditorSourceChange,
        };
        use crate::studio::bridge::routing_tests;
        use serde_json::{Value, json};
        use tungstenite::{Message, WebSocket, protocol::Role};
        // (file, Studio)
        let scripts = [
            ("return 1", "return 1"),
            ("return 2\n", "return 2"),
            ("a\r\nb", "a\nb"),
            ("return 3", "return 4"),
            ("return 5", "return 5"),
            ("return 6", "return 6"),
        ];
        let bridge = routing_tests::fixture();
        let stream = routing_tests::connect(&bridge, 0, routing_tests::edit_info("sources", 20));
        let studio = scripts.map(|(_, studio)| studio);
        let plugin = std::thread::spawn(move || {
            let mut socket = WebSocket::from_raw_socket(stream, Role::Client, None);
            while let Ok(Message::Text(text)) = socket.read() {
                let request: Value = serde_json::from_str(&text).unwrap();
                let rows = request["params"]["selectors"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|selector| {
                        let index = selector["index"].as_u64().unwrap();
                        json!({"index": index, "source": studio[index as usize], "className": "ModuleScript"})
                    })
                    .collect::<Vec<_>>();
                let reply = json!({"id": request["id"], "ok": true, "result": {"rows": rows}});
                if socket
                    .send(Message::Text(reply.to_string().into()))
                    .is_err()
                {
                    break;
                }
            }
        });
        let mut changes = EditorChangeSet {
            source_changes: scripts
                .iter()
                .enumerate()
                .map(|(index, (file, _))| EditorSourceChange {
                    service: "ServerStorage".into(),
                    settings_id: None,
                    path_segments: vec!["ServerStorage".into(), format!("Script{index}")],
                    path_ordinals: vec![1, 1],
                    class_name: "ModuleScript".into(),
                    source: Some((*file).into()),
                    deleted: false,
                })
                .collect(),
            instance_changes: vec![EditorInstanceChange {
                mode: "upsertInstances".into(),
                service: "ServerStorage".into(),
                allow_deletes: false,
                preserve_instances: Vec::new(),
                instances: vec![
                    EditorInstanceDescriptor {
                        path_segments: vec!["ServerStorage".into(), "Script4".into()],
                        path_ordinals: vec![1, 1],
                        recreate: true,
                        ..Default::default()
                    },
                    EditorInstanceDescriptor {
                        path_segments: vec!["ServerStorage".into(), "Moved".into()],
                        path_ordinals: vec![1, 1],
                        previous_path_segments: vec!["ServerStorage".into(), "Script5".into()],
                        previous_path_ordinals: vec![1, 1],
                        ..Default::default()
                    },
                ],
            }],
            ..EditorChangeSet::default()
        };
        let verification = verify_editor_source_changes(&bridge, &changes, None)?;
        assert_eq!((verification.verified, verification.inexact), (5, 1));
        let args = crate::cli::PushEditorChangesArgs::new(
            crate::cli::ProjectSourceArgs {
                project_root: ".".into(),
                src_root: "src".into(),
            },
            crate::cli::BridgeConnectionArgs::local(0.1),
        );
        assert_eq!(
            drop_unchanged_source_changes(&bridge, &mut changes, &args)?,
            (2, true)
        );
        let sent = changes.source_changes.iter();
        let sent = sent.map(|sent| sent.path_segments[1].as_str());
        assert_eq!(
            sent.collect::<Vec<_>>(),
            ["Script1", "Script3", "Script4", "Script5"]
        );
        drop(bridge);
        let _ = plugin.join();
        Ok(())
    }
}

#[cfg(test)]
mod package_ownership_tests {
    use super::{
        EditorPackageTarget, PackageAction, PackageCreator, ensure_packages_owned, package_target,
    };

    fn target(owned: Option<bool>, creator: Option<PackageCreator>) -> EditorPackageTarget {
        EditorPackageTarget {
            path_segments: vec![
                "ReplicatedStorage".into(),
                "TopbarPlus".into(),
                "Icon".into(),
            ],
            path_ordinals: vec![1, 1, 1],
            expected_version: 15,
            creator,
            owned,
        }
    }

    #[test]
    fn foreign_packages_are_refused_with_their_creator() {
        let group = PackageCreator {
            kind: "Group".into(),
            id: 4676369,
            name: "HD Admin".into(),
            asset: "Icon".into(),
        };
        let error = ensure_packages_owned(&[target(Some(false), Some(group.clone()))])
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("ReplicatedStorage.TopbarPlus.Icon (package 'Icon' by group HD Admin)"),
            "{error}"
        );
        assert!(error.contains("Unlink from Package"), "{error}");
        assert!(ensure_packages_owned(&[target(Some(true), Some(group))]).is_ok());
        assert!(ensure_packages_owned(&[target(None, None)]).is_ok());
    }

    #[test]
    fn an_update_takes_a_foreign_package_that_is_in_no_other_one() {
        use PackageAction::{Desync, Publish, Update};
        let named = target(Some(false), None);
        let mut above = target(Some(false), None);
        above.path_segments.pop();
        for (packages, action, refused) in [
            (vec![&named], Update, None),
            (vec![&named], Publish, Some("does not own")),
            (vec![&named], Desync, Some("does not own")),
            (vec![&above, &named], Update, Some("TopbarPlus. Renium")),
            (vec![&above], Update, Some("not a Roblox package root")),
        ] {
            let packages = packages.into_iter().cloned().collect();
            let found = package_target(packages, &named.path_segments, &[], action);
            match (found, refused) {
                (Ok(found), None) => assert_eq!(found.path_segments, named.path_segments),
                (Err(error), Some(part)) => assert!(error.to_string().contains(part), "{error}"),
                (found, _) => panic!("{refused:?} instead of {}", found.is_ok()),
            }
        }
    }
}

#[cfg(test)]
mod saved_field_review_tests {
    use super::*;
    use crate::cli::{BridgeConnectionArgs, ProjectSourceArgs};
    use crate::editor::types::{
        BulkColumnKind, BulkPropertyColumn, BulkPropertyValues, BulkTreeNode,
        EditorBulkPropertyPatch,
    };
    use crate::studio::bridge::routing_tests::{connect, edit_info, fixture};
    use crate::tests::support::{settings_document, settings_instance};
    use std::sync::Mutex;
    use std::thread::{self, JoinHandle};
    use tungstenite::{Message, WebSocket, protocol::Role};

    fn reviewing_bridge(
        decision: &'static str,
    ) -> (BridgeServer, Arc<Mutex<Vec<Value>>>, JoinHandle<()>) {
        reviewing_bridge_with_offline(decision, decision)
    }

    fn reviewing_bridge_with_offline(
        decision: &'static str,
        offline: &'static str,
    ) -> (BridgeServer, Arc<Mutex<Vec<Value>>>, JoinHandle<()>) {
        let bridge = fixture();
        let stream = connect(&bridge, 0, edit_info("saved-field-review", 21));
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&calls);
        let plugin = thread::spawn(move || {
            let mut socket = WebSocket::from_raw_socket(stream, Role::Client, None);
            while let Ok(message) = socket.read() {
                let Message::Text(text) = message else {
                    continue;
                };
                let request: Value = serde_json::from_str(&text).unwrap();
                let result = match request["method"].as_str().unwrap() {
                    "getEditorMutationPackages" => json!({ "packages": [] }),
                    "requestEditorPushReview" => {
                        json!({ "required": true, "reviewId": "studio-1" })
                    }
                    "applyEditorChanges"
                        if decision == "write-fails"
                            && request["params"]["propertyChanges"]
                                .as_array()
                                .is_some_and(|rows| !rows.is_empty()) =>
                    {
                        json!({"ok":false,"errors":1,"error":"simulated imported field setter failure"})
                    }
                    "applyEditorChanges" if decision == "count" => {
                        let params = &request["params"];
                        let mut writes = Vec::new();
                        for row in params["propertyChanges"].as_array().into_iter().flatten() {
                            for (name, value) in row["properties"].as_object().into_iter().flatten()
                            {
                                writes.push(json!({"index": writes.len()+1,"className":row["className"],
                                    "pathSegments":row["pathSegments"],"pathOrdinals":row["pathOrdinals"],
                                    "name":name,"value":value}));
                            }
                        }
                        if params["verifyOnly"] == true {
                            // The fixture can only confirm fields already checked by the writer.
                            json!({"ok":true, "verifyOnly":true, "errors":0, "verified":0,
                                "verifyMismatches":writes.iter().map(|w| w["name"].clone()).collect::<Vec<_>>()})
                        } else {
                            json!({"ok":true,"propertyUpdated":writes.len(),"nativeRootWrites":writes})
                        }
                    }
                    "requestProtectedWriteReview" => json!({"required":true,"reviewId":"offline"}),
                    // As the plugin answers where it cannot write a service's own field,
                    // or lacks what a reference names.
                    "applyEditorChanges" if request["params"]["verifyOnly"] != true => {
                        let rows = request["params"]["propertyChanges"].as_array();
                        let refused = rows.into_iter().flatten().filter_map(|row| {
                            let mut row = row.clone();
                            let mut names = ["ModelStreamingBehavior", "Value"].into_iter();
                            let name = names.find(|name| row["properties"][*name].is_object())?;
                            row["name"] = json!(name);
                            row["value"] = row["properties"][name].take();
                            if name == "Value" {
                                row["missing"] = json!(true);
                                row["notKept"] = json!("Studio does not have it");
                            }
                            Some(row)
                        });
                        let refused = refused.collect::<Vec<_>>();
                        let mut counts = Map::new();
                        for change in (request["params"]["instanceChanges"].as_array())
                            .into_iter()
                            .flatten()
                        {
                            let count = change["instances"].as_array().map_or(0, Vec::len);
                            counts.insert(change["service"].as_str().unwrap().into(), json!(count));
                        }
                        json!({"ok":true,"protectedWrites":refused,"instancesVerified":counts})
                    }
                    "applyEditorChanges" if request["params"]["verifyOnly"] == true => {
                        let count: usize = request["params"]["propertyChanges"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|row| {
                                let reset = row["resetProperties"].as_array().map_or(0, Vec::len);
                                row["properties"].as_object().map_or(0, Map::len) + reset
                            })
                            .sum();
                        json!({"ok":true,"verifyOnly":true,"errors":0,"verified":count,"verifyMismatches":[]})
                    }
                    "getEditorPushReviewDecision" => {
                        json!({ "decided": true, "decision": if request["params"]["reviewId"] == "offline" {offline} else {decision} })
                    }
                    "rollbackEditorTransaction" => json!({"state":"rolledBack"}),
                    "commitEditorTransaction" if request["params"]["prepareOnly"] == true => {
                        json!({"state":"prepared","committed":false})
                    }
                    "commitEditorTransaction" => json!({"state":"committed","committed":true}),
                    _ => json!({}),
                };
                seen.lock().unwrap().push(request.clone());
                let answer = json!({ "id": request["id"], "ok": true, "result": result });
                if socket
                    .send(Message::Text(answer.to_string().into()))
                    .is_err()
                {
                    break;
                }
            }
        });
        (bridge, calls, plugin)
    }

    fn project_with_threshold_zero(tag: &str) -> PathBuf {
        let root = crate::tests::support::temp_dir(tag);
        fs::write(
            root.join("renium.project.jsonc"),
            r#"{"schemaVersion":1,"sourceRoot":"src","tree":{}}"#,
        )
        .unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join(".renium")).unwrap();
        fs::write(
            root.join(".renium").join("config.json"),
            r#"{"schemaVersion":1,"liveSync":{"changesThreshold":0}}"#,
        )
        .unwrap();
        root
    }

    #[test]
    fn unexpected_slow_import_is_refused_before_review_and_transaction() {
        let root = project_with_threshold_zero("slow-import-review");
        let (bridge, calls, plugin) = reviewing_bridge("skip");
        let import = super::sync_tests::import_without_the_reader("reader mismatch");
        let row = EditorPropertyChange {
            service: "ReplicatedStorage".into(),
            class_name: "SurfaceAppearance".into(),
            path_segments: vec!["ReplicatedStorage".into(), "Surface".into()],
            path_ordinals: vec![1, 1],
            properties: Map::from_iter([("TexturePack".into(), json!("rbxassetid://123"))]),
            ..Default::default()
        };
        let args = PushEditorChangesArgs::new(
            ProjectSourceArgs {
                project_root: root.clone(),
                src_root: "src".into(),
            },
            BridgeConnectionArgs::local(0.1),
        );
        let mut properties = vec![row; MAX_INDIVIDUAL_IMPORT_WRITES + 1];
        properties.push(EditorPropertyChange {
            service: "Workspace".into(),
            class_name: "MaterialVariant".into(),
            path_segments: vec!["Workspace".into(), "Variant".into()],
            path_ordinals: vec![1, 1],
            properties: Map::from_iter([("TexturePack".into(), json!("rbxassetid://456"))]),
            ..Default::default()
        });
        let error = push_with_root_availability(
            args,
            &bridge,
            EditorChangeSet {
                property_changes: properties,
                ..Default::default()
            },
            CollectedPushOptions {
                started: Instant::now(),
                projection: None,
                prepared_binary_import: Some(import),
                guard: None,
                finalize_settings: None,
            },
            |_| Ok(true),
            PLACE_FILE,
        )
        .unwrap_err();
        assert!(error.to_string().contains("reader mismatch"), "{error:#}");
        assert!(
            !error.to_string().contains("--yes"),
            "cloud place: {error:#}"
        );
        assert_eq!(
            calls
                .lock()
                .unwrap()
                .iter()
                .map(|call| call["method"].clone())
                .collect::<Vec<_>>(),
            [json!("getEditorMutationPackages")]
        );
        drop(bridge);
        plugin.join().unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    fn push_reviewed_offline_import(
        decision: &'static str,
        snapshot_fails: bool,
        count: usize,
        after_commit_fails: bool,
    ) {
        let root = project_with_threshold_zero("review-offline-before-import");
        let path = root.join("local.rbxlx");
        fs::write(&path, r#"<roblox version="4"></roblox>"#).unwrap();
        crate::editor::native_roots::RECORDED_WRITES.replace(Some(Vec::new()));
        let _native = crate::system::files::OnDrop::new(|| {
            crate::editor::native_roots::RECORDED_WRITES.replace(None);
        });
        let (bridge, calls, plugin) = reviewing_bridge_with_offline("apply", decision);
        let lease = bridge
            .activate_request_lease(Arc::new(crate::studio::bridge::BridgeRequestLease::new(
                "this push".into(),
            )))
            .unwrap();
        let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut args = PushEditorChangesArgs::new(
            ProjectSourceArgs {
                project_root: root.clone(),
                src_root: "src".into(),
            },
            BridgeConnectionArgs::local(0.1),
        );
        args.review_report = count > MAX_INDIVIDUAL_IMPORT_WRITES;
        args.mutation_started = Some(Arc::clone(&started));
        let written = Arc::default();
        args.written_stores = Some(Arc::clone(&written));
        let import = super::sync_tests::import_without_the_reader("reader unavailable");
        let service = "ReplicatedStorage";
        let mut properties = (0..count)
            .map(|i| EditorPropertyChange {
                service: service.into(),
                settings_id: Some(format!("part{i}")),
                path_segments: vec![service.into(), format!("Surface{i}")],
                class_name: "SurfaceAppearance".into(),
                properties: Map::from_iter([("TexturePack".into(), json!(format!("value{i}")))]),
                ..Default::default()
            })
            .collect::<Vec<_>>();
        properties.push(EditorPropertyChange {
            service: "Workspace".into(),
            path_segments: vec!["Workspace".into(), "OutsideImport".into()],
            class_name: "MaterialVariant".into(),
            properties: Map::from_iter([("TexturePack".into(), json!("requested"))]),
            ..Default::default()
        });
        let settings_path = root.join("publication.renium");
        fs::write(&settings_path, b"previous settings").unwrap();
        let document = SettingsBytecode {
            version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
            instances: Vec::new(),
        };
        let expected_settings =
            crate::settings::bytecode::encode_settings_bytecode(&document).unwrap();
        let new = (0..40).map(|i| settings_instance(format!("new{i}"), "New", "Part", Some(0)));
        let new_parts = settings_document(
            std::iter::once(settings_instance("root", service, service, None))
                .chain(new)
                .collect(),
        );
        let changes = EditorChangeSet {
            settings_writes: vec![EditorSettingsWrite::whole(
                settings_path.clone(),
                settings_file_hash(&settings_path).unwrap(),
                Arc::new(document),
            )],
            property_changes: properties,
            instance_changes: vec![EditorInstanceChange {
                service: service.into(),
                mode: "reconcileService".into(),
                allow_deletes: true,
                instances: Vec::new(),
                preserve_instances: Vec::new(),
            }],
            native_property_documents: [(service.into(), Arc::new(new_parts))].into(),
            ..Default::default()
        };
        let result = push_with_root_availability(
            args,
            &bridge,
            changes,
            CollectedPushOptions {
                started: Instant::now(),
                projection: None,
                prepared_binary_import: Some(import),
                guard: None,
                finalize_settings: None,
            },
            |_| Ok(true),
            PlaceFileAccess {
                path: &|_| Some(path.clone()),
                pending: &|bridge, summary, rows, suffix, cache| {
                    if started.load(std::sync::atomic::Ordering::Acquire) && !snapshot_fails {
                        // The first protected value now agrees, but the supplemental rows still need the approved snapshot.
                        assert_eq!(rows.len(), 1);
                        PendingProtectedWrites {
                            writes: Vec::new(),
                            supplemental: 0,
                        }
                    } else {
                        pending_protected_writes_cached(
                            bridge,
                            summary,
                            rows,
                            suffix,
                            &|_| Some(path.clone()),
                            cache,
                        )
                    }
                },
                apply: &|_, _, rows, commit| {
                    assert!(count > 0, "zero writes must not restart Studio");
                    assert_eq!(rows.len(), count + usize::from(snapshot_fails));
                    if snapshot_fails {
                        bail!("snapshot writer unavailable")
                    }
                    commit()?;
                    if after_commit_fails {
                        bail!("Studio did not reconnect in 90 s");
                    }
                    Ok(json!({"successor":"reopened"}))
                },
            },
        );
        drop(lease);
        let calls = calls.lock().unwrap().clone();
        assert!(
            calls.iter().all(|call| call["lease_id"] == "this push"),
            "the plugin lets only the push that opened a transaction read the place meanwhile"
        );
        let methods: Vec<_> = calls
            .iter()
            .map(|r| r["method"].as_str().unwrap())
            .collect();
        let review = methods
            .iter()
            .position(|m| *m == "requestEditorPushReview")
            .unwrap();
        let panel = methods
            .iter()
            .position(|m| *m == "requestProtectedWriteReview")
            .unwrap();
        assert!(review < panel);
        assert_eq!(calls[review]["params"]["report"], false);
        let shown = calls[review]["params"]["rows"].as_array().unwrap();
        let new = (shown.iter()).filter(|row| row["entries"][0]["kind"] == "instanceAdd");
        assert_eq!(new.count(), 40, "Studio shows every new instance");
        assert_eq!(
            calls[panel]["params"]["rows"].as_array().unwrap().len(),
            count + 1
        );
        assert_eq!(
            methods
                .iter()
                .filter(|m| **m == "requestProtectedWriteReview")
                .count(),
            1
        );
        if decision == "skip" {
            assert_eq!(result.unwrap()["skippedByReview"], true);
            assert!(!methods.contains(&"beginEditorTransaction"));
            assert!(!started.load(std::sync::atomic::Ordering::Acquire));
        } else {
            assert!(
                methods
                    .iter()
                    .position(|m| *m == "beginEditorTransaction")
                    .unwrap()
                    > panel
            );
            if snapshot_fails {
                let error = result.unwrap_err();
                assert!(
                    format!("{error:#}").contains("snapshot writer unavailable"),
                    "{error:#}"
                );
                assert!(methods.contains(&"rollbackEditorTransaction"));
                assert!(!started.load(std::sync::atomic::Ordering::Acquire));
            } else {
                let summary = result.unwrap();
                assert_eq!(fs::read(&settings_path).unwrap(), expected_settings);
                let written = written.lock_recover();
                assert_eq!(written.len(), 1);
                assert_eq!(written[0].path, settings_path);
                assert_eq!(
                    written[0].before,
                    Some(Sha256::digest(b"previous settings").into())
                );
                assert_eq!(
                    written[0].after,
                    settings_file_hash(&settings_path).unwrap()
                );
                drop(written);
                assert_offline_result(&summary, &calls, count, after_commit_fails);
            }
        }
        drop(bridge);
        plugin.join().unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    fn assert_offline_result(
        summary: &Map<String, Value>,
        calls: &[Value],
        count: usize,
        after_commit_fails: bool,
    ) {
        if count == 0 {
            assert!(!summary.contains_key("protectedOfflineApply"));
            assert!(!calls.iter().any(|r| r["params"]["prepareOnly"] == true));
        } else if after_commit_fails {
            assert_eq!(summary["protectedOfflineApply"]["recoveryPending"], true);
            assert!(
                summary["protectedOfflineApply"]["error"]
                    .as_str()
                    .unwrap()
                    .contains("90 s")
            );
            assert!(summary["protectedOfflineApply"]["nextStep"].is_string());
            assert_eq!(summary["verified"], false);
            assert!(
                !calls
                    .iter()
                    .any(|r| r["method"] == "rollbackEditorTransaction")
            );
        } else {
            assert_eq!(summary["supplementalImportWrites"], 0);
            assert_eq!(summary["supplementalImportOfflineWrites"], count);
            assert_eq!(summary["protectedOfflineApply"]["successor"], "reopened");
        }
    }

    // On macOS a push resolves its native targets in a running Studio.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn declining_optional_offline_writes_commits_the_rest_and_keeps_pending() {
        let root = project_with_threshold_zero("decline-optional-offline");
        let path = root.join("local.rbxlx");
        // The open place holds another value since it was saved.
        fs::write(
            &path,
            r#"<roblox version="4"><Item class="Workspace" referent="RBX0"><Properties><string name="Name">Workspace</string><token name="ModelStreamingBehavior">1</token></Properties></Item></roblox>"#,
        )
        .unwrap();
        crate::editor::native_roots::RECORDED_WRITES.replace(Some(Vec::new()));
        let _native = crate::system::files::OnDrop::new(|| {
            crate::editor::native_roots::RECORDED_WRITES.replace(None);
        });
        let (bridge, calls, plugin) = reviewing_bridge_with_offline("apply", "skip");
        let args = PushEditorChangesArgs::new(
            ProjectSourceArgs {
                project_root: root.clone(),
                src_root: "src".into(),
            },
            BridgeConnectionArgs::local(0.1),
        );
        let legacy = json!({"_type": "EnumItem", "name": "Legacy"});
        let properties = [
            ("Part", "Transparency", json!(0.5)),
            ("MaterialVariant", "TexturePack", json!("requested")),
        ]
        .into_iter()
        .map(|(class, name, value)| EditorPropertyChange {
            service: "Workspace".into(),
            path_segments: vec!["Workspace".into(), class.into()],
            class_name: class.into(),
            properties: Map::from_iter([(name.into(), value)]),
            ..Default::default()
        })
        .chain([EditorPropertyChange {
            service: "Workspace".into(),
            path_segments: vec!["Workspace".into()],
            path_ordinals: vec![1],
            class_name: "Workspace".into(),
            properties: Map::from_iter([("ModelStreamingBehavior".into(), legacy.clone())]),
            ..Default::default()
        }])
        .collect();
        let parses = std::cell::Cell::new(0);
        let result = push_with_root_availability(
            args,
            &bridge,
            EditorChangeSet {
                property_changes: properties,
                ..Default::default()
            },
            CollectedPushOptions {
                started: Instant::now(),
                projection: None,
                prepared_binary_import: None,
                guard: None,
                finalize_settings: None,
            },
            |_| Ok(false),
            PlaceFileAccess {
                path: &|_| Some(path.clone()),
                pending: &|bridge, summary, rows, suffix, cache| {
                    let pending = pending_protected_writes_cached(
                        bridge,
                        summary,
                        rows,
                        suffix,
                        &|_| Some(path.clone()),
                        cache,
                    );
                    parses.set(cache.reads);
                    pending
                },
                apply: &|_, _, _, _| panic!("declined offline write was applied"),
            },
        )
        .unwrap();
        let named = result["unsupportedProperties"].as_array().unwrap();
        assert_eq!(
            named[0],
            "Workspace.MaterialVariant.TexturePack (scripts cannot set it)"
        );
        assert!(
            named[1].as_str().is_some_and(|field| {
                field.starts_with("Workspace.ModelStreamingBehavior (")
                    && field.ends_with("; the next push sends it again)")
            }),
            "{named:?}"
        );
        assert_eq!(result["supplementalImportPendingWrites"], 1);
        assert_eq!(
            result["supplementalImportPendingFields"][0]["properties"],
            json!({ "ModelStreamingBehavior": legacy })
        );
        assert_eq!(result["verified"], false);
        assert_eq!(
            parses.get(),
            1,
            "preflight and transaction must share the parsed place"
        );
        assert!(!result.contains_key("skippedByReview"));
        let calls = calls.lock().unwrap();
        assert_eq!(
            calls
                .iter()
                .filter(|r| r["method"] == "requestProtectedWriteReview")
                .count(),
            1
        );
        assert!(calls.iter().any(|r| {
            r["method"] == "applyEditorChanges"
                && r["params"]["propertyChanges"]
                    .as_array()
                    .is_some_and(|rows| rows.iter().any(|r| r["properties"]["Transparency"] == 0.5))
        }));
        assert!(
            calls
                .iter()
                .any(|r| r["method"] == "commitEditorTransaction")
        );
        assert!(
            !calls
                .iter()
                .any(|r| r["method"] == "rollbackEditorTransaction")
        );
        drop(calls);
        drop(bridge);
        plugin.join().unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    // On macOS a push resolves its native targets in a running Studio.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn offline_approval_carries_import_rows_and_snapshot_failure_rolls_back_the_push() {
        push_reviewed_offline_import("apply", false, 33, false);
        push_reviewed_offline_import("apply", true, 33, false);
    }

    #[test]
    fn a_push_checks_saved_field_ownership_before_it_starts_a_transaction() {
        let root = project_with_threshold_zero("saved-field-origin");
        let (bridge, calls, plugin) = reviewing_bridge("apply");
        let mut args = PushEditorChangesArgs::new(
            ProjectSourceArgs {
                project_root: root.clone(),
                src_root: "src".into(),
            },
            BridgeConnectionArgs::local(0.1),
        );
        args.yes = true;
        args.saved_fields = Some(Arc::new(crate::editor::types::PushSavedFields {
            project: root.clone(),
            runtime: "different-runtime".into(),
            fields: vec![],
        }));
        let error = push_editor_changes_with_collected(
            args,
            &bridge,
            EditorChangeSet::default(),
            CollectedPushOptions {
                started: Instant::now(),
                projection: None,
                prepared_binary_import: Some(super::sync_tests::replacement_fixture()),
                guard: None,
                finalize_settings: None,
            },
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("different project or Studio runtime"),
            "{error:#}"
        );
        assert!(calls.lock().unwrap().is_empty());
        drop(bridge);
        plugin.join().unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn saved_fields_from_a_skipped_review_cannot_reach_another_place() {
        let a = project_with_threshold_zero("saved-fields-place-a");
        let b = project_with_threshold_zero("saved-fields-place-b");
        let args_for = |root: &Path| {
            PushEditorChangesArgs::new(
                ProjectSourceArgs {
                    project_root: root.into(),
                    src_root: "src".into(),
                },
                BridgeConnectionArgs::local(0.1),
            )
        };
        let field = crate::settings::equivalence::SavedFieldDifference {
            class_name: "Lighting".into(),
            property: "Technology".into(),
            path_segments: vec!["Lighting".into()],
            path_ordinals: Vec::new(),
            ambiguous: false,
            value: json!("Compatibility"),
        };
        let batch = crate::editor::types::PushSavedFields {
            project: a.clone(),
            runtime: "saved-field-review".into(),
            fields: vec![field],
        };
        let properties = json!({"Technology": "Compatibility", "Brightness": 2});
        let mut edit = EditorChangeSet {
            property_changes: vec![EditorPropertyChange {
                class_name: "Lighting".into(),
                path_segments: vec!["Lighting".into()],
                properties: properties.as_object().unwrap().clone(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let taken = edit.take_saved_fields(&a, || Ok(batch.runtime.clone()));
        assert_eq!(taken.unwrap().unwrap().fields, batch.fields);
        assert_eq!(
            edit.property_changes[0]
                .properties
                .keys()
                .collect::<Vec<_>>(),
            ["Brightness"]
        );
        let mut args_a = args_for(&a);
        args_a.saved_fields = Some(Arc::new(batch.clone()));
        let (bridge, calls, plugin) = reviewing_bridge("skip");
        let in_a_row = EditorChangeSet {
            property_changes: vec![EditorPropertyChange {
                class_name: "Folder".into(),
                path_segments: vec!["Workspace".into(), "Folder".into()],
                properties: Map::from_iter([("Archivable".into(), json!(true))]),
                ..Default::default()
            }],
            ..Default::default()
        };
        let in_a_patch = EditorChangeSet {
            bulk_property_patches: vec![EditorBulkPropertyPatch {
                service: "Workspace".into(),
                strings: vec!["Folder".into()],
                nodes: vec![BulkTreeNode {
                    parent: 0,
                    name_idx: 0,
                    ordinal: 1,
                    class_idx: 0,
                }],
                columns: vec![BulkPropertyColumn {
                    kind: BulkColumnKind::Property,
                    property_name: "Archivable".into(),
                    rows: vec![1],
                    values: BulkPropertyValues::BoolConst(true),
                }],
                field_count: 1,
                instance_count: 1,
                expected_terrain_digest: None,
                return_old_values: false,
                package_targets: Vec::new(),
                other_ids: false,
            }],
            ..Default::default()
        };
        for changes in [in_a_row, in_a_patch] {
            let options = CollectedPushOptions {
                started: Instant::now(),
                projection: None,
                prepared_binary_import: None,
                guard: None,
                finalize_settings: None,
            };
            let summary =
                push_editor_changes_with_collected(args_a.clone(), &bridge, changes, options)
                    .unwrap();
            assert_eq!(summary["skippedByReview"], true);
        }
        let calls_before = calls.lock().unwrap().len();
        assert!(calls_before > 0);
        let args_b = args_for(&b);
        let mut summary = Map::new();
        assert!(args_b.saved_fields.is_none());
        assert!(batch.validate(&a, "later-runtime").is_err());
        assert!(
            apply_saved_field_differences(&batch, &b, &bridge, &mut summary, None)
                .unwrap_err()
                .to_string()
                .contains("different project or Studio runtime")
        );
        assert_eq!(calls.lock().unwrap().len(), calls_before);
        drop(bridge);
        plugin.join().unwrap();
        for project in [a, b] {
            fs::remove_dir_all(project).unwrap();
        }
    }

    #[test]
    fn push_negotiates_import_options_and_sends_once_even_on_capability_timeout() {
        let root = project_with_threshold_zero("push-capabilities");
        for (slow, disable, support, ack, error_text) in [
            (
                true,
                false,
                Some(false),
                false,
                Some("did not advertise support"),
            ),
            (
                false,
                true,
                Some(false),
                false,
                Some("did not advertise support for RENIUM_NATIVE_SERVICE_IMPORT=0"),
            ),
            (true, true, None, false, Some("capability check timed out")),
            (true, false, None, true, None),
            (false, true, Some(true), false, None),
        ] {
            let mut args = PushEditorChangesArgs::new(
                ProjectSourceArgs {
                    project_root: root.clone(),
                    src_root: "src".into(),
                },
                BridgeConnectionArgs::local(0.1),
            );
            args.slow_import = slow;
            args.disable_service_reader = disable;
            let mut calls = Vec::new();
            let result = push_editor_changes_via(args, |op, project, params, _| {
                calls.push(op);
                if op == op::CAP {
                    assert!(project.is_none());
                    return support
                        .map(|s| json!({"slowImport":s}))
                        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::TimedOut).into());
                }
                assert_eq!(project, Some(root.as_path()));
                assert_eq!(params["slowImport"] == true, slow);
                assert_eq!(params["disableServiceReader"] == true, disable);
                assert_eq!(params["confirmImportOptions"], true);
                Ok(json!({"unchanged":true, "confirmedImportOptions":ack}))
            })
            .unwrap();
            assert_eq!(calls, [op::CAP, op::PUSH]);
            assert_eq!(result["unchanged"], true);
            assert!(result.get("confirmedImportOptions").is_none());
            match error_text {
                Some(text) => assert!(
                    result["importOptionWarning"]
                        .as_str()
                        .unwrap()
                        .contains(text)
                ),
                None => assert!(result.get("importOptionWarning").is_none()),
            }
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_push_of_ids_alone_names_their_stores_and_scripts() {
        use crate::tests::support::{settings_document, settings_instance};
        let root = project_with_threshold_zero("push-ids-alone");
        let src = root.join("src");
        for service in ["ReplicatedStorage", "ServerStorage", "Workspace"] {
            let store = service_settings_path(&src.join(service));
            fs::create_dir_all(store.parent().unwrap()).unwrap();
            let mut rows = vec![settings_instance("0", service, service, None)];
            if service != "Workspace" {
                rows.push(settings_instance("7", "Kit", "Folder", Some(0)));
                rows.push(settings_instance("8", "Main", "ModuleScript", Some(1)));
                fs::create_dir_all(src.join(service).join("Kit")).unwrap();
                fs::write(src.join(service).join("Kit/Main.luau"), "return 1").unwrap();
            }
            settings_document(rows).write_file(&store).unwrap();
        }
        for (id, services) in [
            ("7", &["ReplicatedStorage", "ServerStorage"][..]),
            ("ServerStorage/7", &["ServerStorage"]),
            ("9", &[]),
        ] {
            let mut args = PushEditorChangesArgs::new(
                ProjectSourceArgs {
                    project_root: root.clone(),
                    src_root: "src".into(),
                },
                BridgeConnectionArgs::local(0.1),
            );
            args.target_settings_ids = vec![id.into()];
            let mut named = BTreeSet::new();
            push_editor_changes_via(args, |_, _, params, _| {
                let paths = params["changedPaths"].as_array().unwrap().iter();
                named.extend(paths.map(|path| PathBuf::from(path.as_str().unwrap())));
                Ok(json!({"unchanged": true}))
            })
            .unwrap();
            let files = services.iter().flat_map(|service| {
                let folder = src.join(service);
                [service_settings_path(&folder), folder.join("Kit/Main.luau")]
            });
            assert_eq!(named, files.collect(), "{id}");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn offline_saved_fields_require_the_originating_place_and_its_connected_successor() {
        let root = project_with_threshold_zero("saved-fields-reopen");
        let (bridge, calls, plugin) = reviewing_bridge("skip");
        let saved = crate::editor::types::PushSavedFields {
            project: root.clone(),
            runtime: "previous".into(),
            fields: vec![SavedFieldDifference {
                path_segments: vec!["A".into()],
                path_ordinals: Vec::new(),
                property: "P".into(),
                class_name: "Folder".into(),
                ambiguous: true,
                value: json!(0),
            }],
        };
        let receipt = json!({"ok":true,"previousRuntimeId":"previous","reopenedRuntimeId":"saved-field-review"});
        let mut summary = Map::new();
        let busy = bridge
            .try_acquire_runtime_gate("saved-field-review", "test")
            .unwrap();
        assert!(
            apply_saved_field_differences(&saved, &root, &bridge, &mut summary, Some(&receipt))
                .unwrap_err()
                .to_string()
                .contains("busy")
        );
        drop(busy);
        apply_saved_field_differences(&saved, &root, &bridge, &mut summary, Some(&receipt))
            .unwrap();
        assert!(summary.contains_key("unsupportedProperties"));
        let mut writable = saved.clone();
        writable.fields[0].ambiguous = false;
        let mut seen = Vec::new();
        apply_saved_field_writes(
            &writable,
            &root,
            &bridge,
            &mut summary,
            Some(&receipt),
            |runtime, fields| {
                seen.push((runtime.to_owned(), fields[0].property.clone()));
                Ok(vec![Ok(true)])
            },
        )
        .unwrap();
        assert_eq!(
            seen,
            [(
                "saved-field-review".to_owned(),
                writable.fields[0].property.clone()
            )]
        );
        assert_eq!(summary["savedFieldsApplied"], 1);
        for (key, wrong) in [
            ("previousRuntimeId", "another-project-runtime"),
            ("reopenedRuntimeId", "disconnected"),
        ] {
            let mut bad = receipt.clone();
            bad[key] = json!(wrong);
            assert!(
                apply_saved_field_differences(&saved, &root, &bridge, &mut Map::new(), Some(&bad))
                    .is_err()
            );
        }
        assert!(calls.lock().unwrap().is_empty());
        drop(bridge);
        plugin.join().unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    // On macOS a push resolves its native targets in a running Studio.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn offline_reconnect_failure_keeps_committed_settings_and_receipt() {
        push_reviewed_offline_import("apply", false, 33, true);
    }

    #[test]
    fn declining_reviewed_offline_import_leaves_studio_untouched() {
        push_reviewed_offline_import("skip", false, 33, false);
    }

    // On macOS a push resolves its native targets in a running Studio.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn deferred_field_failure_preserves_the_committed_push_and_lists_pending_fields() {
        push_individual_fields(true);
    }

    // On macOS a push resolves its native targets in a running Studio.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn opted_in_push_counts_successful_individual_writes_and_keeps_both_batch_proofs() {
        push_individual_fields(false);
    }

    #[test]
    fn instances_sent_one_by_one_are_proved_by_their_count() {
        let service = "ReplicatedStorage".to_string();
        for (mode, is_proved) in [
            ("upsertInstances", true),
            ("replaceInstances", true),
            ("deleteInstances", true),
            ("reconcileService", false),
        ] {
            let instance = EditorInstanceDescriptor {
                class_name: "Folder".into(),
                path_segments: vec![service.clone(), "Kit".into()],
                path_ordinals: vec![1, 1],
                ..Default::default()
            };
            let changes = EditorChangeSet {
                instance_changes: vec![EditorInstanceChange {
                    mode: mode.into(),
                    service: service.clone(),
                    allow_deletes: false,
                    instances: vec![instance],
                    preserve_instances: Vec::new(),
                }],
                ..Default::default()
            };
            let (bridge, _, plugin) = reviewing_bridge("apply");
            let batch = send_editor_change_batches(&bridge, &changes, None, Some("proof"));
            let summary = batch.unwrap().summary;
            let verified = summary.get("fieldVerifiedServices");
            assert_eq!(
                verified,
                is_proved.then(|| json!([service])).as_ref(),
                "{mode}"
            );
            drop(bridge);
            plugin.join().unwrap();
        }
    }

    #[test]
    fn an_additive_import_is_proved_with_what_was_written_beside_it() {
        let path = vec!["ReplicatedStorage".to_string(), "New".to_string()];
        let changes = EditorChangeSet {
            property_changes: vec![EditorPropertyChange {
                service: path[0].clone(),
                class_name: "Part".into(),
                path_segments: path.clone(),
                path_ordinals: vec![1, 1],
                properties: Map::from_iter([
                    ("Anchored".into(), json!(true)),
                    ("CastShadow".into(), json!(false)),
                ]),
                ..Default::default()
            }],
            ..Default::default()
        };
        for checked in [true, false] {
            let (bridge, calls, plugin) = reviewing_bridge("apply");
            let mut import = super::sync_tests::replacement_fixture();
            import.post_apply_properties_by_class =
                [("Part".into(), ["CastShadow".into()].into())].into();
            let group = &mut import.groups[0];
            group.additive = true;
            group.root_paths = vec![crate::editor::types::EditorBinaryRootPath {
                path_segments: path.clone(),
                path_ordinals: vec![1, 1],
            }];
            group.instance_identities =
                checked.then(|| crate::editor::types::EditorBinaryStructure {
                    strings: vec!["New".into(), "Part".into()],
                    nodes: String::new(),
                });
            let batch =
                send_editor_change_batches(&bridge, &changes, Some(&mut import), Some("proof"))
                    .unwrap();
            let verified = batch.summary.get("fieldVerifiedServices");
            assert_eq!(verified, checked.then(|| json!([path[0]])).as_ref());
            drop(bridge);
            plugin.join().unwrap();
            let calls = calls.lock().unwrap();
            let mut read = (calls.iter())
                .filter(|call| call["params"]["verifyOnly"] == true)
                .map(|call| &call["params"]["propertyChanges"][0]["properties"]);
            let beside = json!({ "CastShadow": false });
            assert_eq!(read.next(), checked.then_some(&beside));
        }
    }

    #[test]
    fn a_reference_whose_target_studio_lacks_proves_its_service() {
        let (bridge, _, plugin) = reviewing_bridge("apply");
        let named = json!({"_type": "Ref", "pathSegments": ["Workspace", "Unsent"]});
        let changes = EditorChangeSet {
            property_changes: vec![EditorPropertyChange {
                service: "ReplicatedStorage".into(),
                class_name: "ObjectValue".into(),
                path_segments: vec!["ReplicatedStorage".into(), "Points".into()],
                path_ordinals: vec![1, 1],
                properties: Map::from_iter([("Value".into(), named)]),
                // No reflection knows the default of these.
                reset_properties: vec!["Tags".into(), "TextureContent".into()],
                ..Default::default()
            }],
            ..Default::default()
        };
        let batch = send_editor_change_batches(&bridge, &changes, None, Some("proof")).unwrap();
        let verified = &batch.summary["fieldVerifiedServices"];
        assert_eq!(verified, &json!(["ReplicatedStorage"]));
        drop(bridge);
        plugin.join().unwrap();
    }

    #[cfg(not(target_os = "macos"))]
    fn push_individual_fields(fail: bool) {
        use crate::editor::native_roots::{RECORDED_WRITES, TEST_ACCESS, TestAccess};
        let root = project_with_threshold_zero("count-individual-writes");
        let _cleanup = crate::system::files::OnDrop::new(|| {
            RECORDED_WRITES.replace(None);
            TEST_ACCESS.replace(None);
            let _ = fs::remove_dir_all(&root);
        });
        RECORDED_WRITES.replace(Some(Vec::new()));
        // Studio holds the first three as saved, and the mesh.
        let held = (1..=33).map(|i| {
            let name = format!("ReplicatedStorage[1].Surface{}[1]:TexturePack", i - 1);
            (name, format!("rbxassetid://{}", if i > 3 { 0 } else { i }))
        });
        let mesh = "ReplicatedStorage[1].Mesh[1]:MeshId".to_string();
        let mut fields = held.collect::<BTreeMap<_, _>>();
        fields.insert(mesh, "rbxassetid://9".into());
        if !fail {
            let access = TestAccess {
                fields,
                ..Default::default()
            };
            TEST_ACCESS.replace(Some(std::rc::Rc::new(std::cell::RefCell::new(access))));
        }
        let (bridge, calls, plugin) = reviewing_bridge(if fail { "write-fails" } else { "count" });
        let mut args = PushEditorChangesArgs::new(
            ProjectSourceArgs {
                project_root: root.clone(),
                src_root: "src".into(),
            },
            BridgeConnectionArgs::local(0.1),
        );
        args.slow_import = true;
        args.yes = true;
        let import = super::sync_tests::import_without_the_reader("no reader");
        let service = "ReplicatedStorage";
        let properties = (0..33)
            .map(|i| EditorPropertyChange {
                service: service.into(),
                settings_id: Some(format!("part{i}")),
                class_name: "SurfaceAppearance".into(),
                path_ordinals: vec![1, 1],
                path_segments: vec![service.into(), format!("Surface{i}")],
                properties: Map::from_iter([(
                    "TexturePack".into(),
                    json!(format!("rbxassetid://{}", i + 1)),
                )]),
                ..Default::default()
            })
            .collect();
        let changes = EditorChangeSet {
            property_changes: properties,
            instance_changes: vec![EditorInstanceChange {
                service: service.into(),
                mode: "reconcileService".into(),
                allow_deletes: true,
                instances: vec![],
                preserve_instances: vec![],
            }],
            ..Default::default()
        };
        let summary = push_with_root_availability(
            args,
            &bridge,
            changes,
            CollectedPushOptions {
                started: Instant::now(),
                projection: None,
                prepared_binary_import: Some(import),
                guard: None,
                finalize_settings: None,
            },
            |_| Ok(true),
            PLACE_FILE,
        )
        .unwrap();
        if fail {
            assert_eq!(summary["supplementalImportPendingWrites"], 33);
            assert_eq!(
                summary["supplementalImportPendingFields"]
                    .as_array()
                    .unwrap()
                    .len(),
                33
            );
            assert_eq!(
                summary["supplementalImportPendingFields"][0]["properties"]["TexturePack"],
                "rbxassetid://1"
            );
            assert_eq!(
                summary["unsupportedProperties"].as_array().unwrap().len(),
                33
            );
            assert!(!summary.contains_key("verifiedPushProof"));
            let methods = calls
                .lock()
                .unwrap()
                .iter()
                .map(|r| r["method"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>();
            let commit = methods
                .iter()
                .position(|m| m == "commitEditorTransaction")
                .unwrap();
            let rollback = methods
                .iter()
                .position(|m| m == "rollbackEditorTransaction")
                .unwrap();
            assert!(commit < rollback);
            assert_eq!(
                methods
                    .iter()
                    .filter(|m| *m == "commitEditorTransaction")
                    .count(),
                1
            );
            drop(bridge);
            plugin.join().unwrap();
            return;
        }
        assert_eq!(summary["supplementalImportWrites"], 30);
        assert!(summary.get("supplementalImportOfflineWrites").is_none());
        let writes = RECORDED_WRITES.replace(Some(vec![])).unwrap();
        assert_eq!(writes.len(), 30);
        for (i, w) in (3..).zip(&writes) {
            assert_eq!(
                *w,
                json!([
                    [service, format!("Surface{i}")],
                    "TexturePack",
                    format!("rbxassetid://{}", i + 1)
                ])
            );
        }
        let mesh = EditorPropertyChange {
            service: service.into(),
            class_name: "MeshPart".into(),
            path_segments: vec![service.into(), "Mesh".into()],
            path_ordinals: vec![1, 1],
            properties: Map::from_iter([("MeshId".into(), json!("rbxassetid://9"))]),
            ..Default::default()
        };
        apply_deferred_native_rows(&bridge, None, &[mesh], &mut Map::new());
        assert_eq!(RECORDED_WRITES.replace(Some(vec![])).unwrap().len(), 1);
        let row = |class: &str, name: &str| EditorPropertyChange {
            service: class.into(),
            class_name: class.into(),
            path_segments: vec![class.into()],
            path_ordinals: vec![1],
            properties: Map::from_iter([(name.into(), json!(true))]),
            ..Default::default()
        };
        let changes = EditorChangeSet {
            property_changes: vec![
                row("MaterialService", "Use2022Materials"),
                row("Lighting", "PrioritizeLightingQuality"),
            ],
            ..Default::default()
        };
        let batch = send_editor_change_batches(&bridge, &changes, None, Some("proof")).unwrap();
        assert_eq!(batch.individual_dispatches, 2);
        assert_eq!(
            batch.summary["fieldVerifiedServices"],
            json!(["Lighting", "MaterialService"])
        );
        assert_eq!(
            RECORDED_WRITES.take().unwrap(),
            [
                json!([["MaterialService"], "Use2022Materials", true]),
                json!([["Lighting"], "PrioritizeLightingQuality", true])
            ]
        );
        assert!(
            !calls
                .lock()
                .unwrap()
                .iter()
                .any(|r| r["params"]["verifyOnly"] == true),
            "rows the native roots verified in full need no verify call"
        );
        drop(bridge);
        plugin.join().unwrap();
    }
}

#[cfg(test)]
mod named_script_tests {
    use super::*;
    use crate::cli::{BridgeConnectionArgs, ProjectSourceArgs};

    #[test]
    fn a_script_pushed_by_name_is_syntax_checked_before_studio_is_asked() {
        let root = crate::tests::support::project_dir("push-name-syntax");
        let script = root.join("src").join("Server").join("Honk.server.luau");
        fs::create_dir_all(script.parent().unwrap()).unwrap();
        fs::write(
            &script,
            "print('honk'
",
        )
        .unwrap();
        let project = ProjectSourceArgs {
            project_root: root.clone(),
            src_root: PathBuf::from("src"),
        };
        let mut args =
            PushEditorChangesArgs::new(project, BridgeConnectionArgs::default_connection());
        args.paths = vec![PathBuf::from("Honk")];
        let error = push_editor_changes(args).unwrap_err().to_string();
        assert!(
            error.starts_with(&script.display().to_string())
                && error.contains("nothing was pushed"),
            "{error}"
        );
        let store = root.join("instances").join("Lighting.renium");
        fs::create_dir_all(store.parent().unwrap()).unwrap();
        fs::write(&store, "").unwrap();
        let project = ProjectSourceArgs {
            project_root: root.clone(),
            src_root: PathBuf::from("src"),
        };
        let mut args =
            PushEditorChangesArgs::new(project, BridgeConnectionArgs::default_connection());
        args.paths = vec![PathBuf::from("Lighting")];
        name_script_paths(&mut args, &root).unwrap();
        assert_eq!(args.paths, [store]);
        args.paths = vec![PathBuf::from("Workspace")];
        assert!(name_script_paths(&mut args, &root).is_err());
        let deleted = Path::new("src").join("Server").join("Deleted");
        args.paths = vec![deleted.clone()];
        name_script_paths(&mut args, &root).unwrap();
        assert_eq!(args.paths, [deleted]);
        let marked = root.join("src").join("Server").join("Marked.server.luau");
        fs::write(&marked, "\u{feff}return 1\n").unwrap();
        assert!(crate::cli::syntax::ensure_script_files_parse(&[marked]).is_ok());
    }

    /// Lists of paths and of settings IDs count like those of the command, and
    /// all of them from the folder that the command runs in.
    #[test]
    fn a_push_takes_its_paths_and_ids_from_lists() {
        let root = crate::tests::support::project_dir("push-lists");
        let (here, cache) = (root.join("here"), PathBuf::from("cache"));
        fs::create_dir_all(&here).unwrap();
        let pushed = |paths: &str, ids: &str| {
            fs::write(here.join("paths.txt"), paths).unwrap();
            fs::write(here.join("ids.txt"), ids).unwrap();
            let project = ProjectSourceArgs {
                project_root: root.clone(),
                src_root: PathBuf::from("src"),
            };
            let mut args =
                PushEditorChangesArgs::new(project, BridgeConnectionArgs::default_connection());
            args.changed_paths = vec![PathBuf::from("own.luau")];
            args.target_settings_ids = vec!["editor:1".to_string()];
            args.changed_paths_files = vec![PathBuf::from("paths.txt")];
            args.target_settings_id_files = vec![here.join("ids.txt")];
            args.link_cache_dir = Some(cache.clone());
            resolve_cli_push_paths(&mut args, &here).map(|()| args)
        };
        let args = pushed(
            "# scripts\nsub/A.luau\r\n\n  B.luau  \n",
            "editor:7\n# no\neditor:9",
        )
        .unwrap();
        assert_eq!(
            args.changed_paths,
            ["own.luau", "sub/A.luau", "B.luau"].map(|path| here.join(path))
        );
        assert_eq!(
            args.target_settings_ids,
            ["editor:1", "editor:7", "editor:9"]
        );
        assert_eq!(args.link_cache_dir, Some(here.join("cache")));
        assert!(args.changed_paths_files.is_empty() && args.target_settings_id_files.is_empty());
        for (paths, ids) in [("# none\n", "editor:7"), ("B.luau", "\n")] {
            let refused = pushed(paths, ids).map(|_| ()).unwrap_err().to_string();
            assert!(
                refused.ends_with("are empty; no push was performed"),
                "{refused}"
            );
        }
    }

    #[test]
    fn handle_bulk_fallback_capture_propagates_rollback_error() {
        let mut summary = Map::new();
        summary.insert("fallbackFullCapture".into(), Value::Bool(true));
        let bridge = crate::studio::bridge::routing_tests::fixture();
        let mut tx = EditorTransaction {
            mutation_started: None,
            bridge: &bridge,
            id: "tx-fail-rb".into(),
            unsent: None,
            joins: false,
            plugin_session_id: None,
            active: true,
            package_mutation: false,
            package_dialog: None,
            auto_desynced_packages: Vec::new(),
            auto_desynced_package_targets: Vec::new(),
            package_runtime: None,
            auto_desync_confirmed: false,
        };
        let err = handle_bulk_fallback_capture(&summary, Some(&mut tx))
            .expect_err("rollback failure must propagate instead of being discarded");
        assert!(!err.to_string().is_empty());
    }

    /// The hold of a review is for everything but script files by name.
    #[test]
    fn a_push_is_of_named_scripts_where_it_names_nothing_else() {
        let root = crate::tests::support::project_dir("push-named-alone");
        for (named, beside, alone) in [
            (&["A.luau", "b/C.lua"][..], false, true),
            (&["A.luau"], true, false),
            (&["A.luau", "instances/Workspace.renium"], false, false),
            (&["src"], false, false),
            (&[], false, false),
        ] {
            let project = ProjectSourceArgs {
                project_root: root.clone(),
                src_root: PathBuf::from("src"),
            };
            let mut args =
                PushEditorChangesArgs::new(project, BridgeConnectionArgs::default_connection());
            args.paths = named.iter().map(PathBuf::from).collect();
            (args.target_settings_ids).extend(beside.then(|| "editor:1".to_string()));
            assert_eq!(only_named_scripts(&args), alone, "{named:?}");
        }
    }
}
