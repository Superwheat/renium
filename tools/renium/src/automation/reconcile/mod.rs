use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

use ahash::{AHashMap, AHashSet};
use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use walkdir::WalkDir;

use super::BoundContext;
use super::context as bound_context;
use super::runtime::{acknowledge_pulled_changes, automation_pull_args, automation_push_args};
use crate::app::output::{ensure_plugin_api_ok, global_log_enabled, log_global};
use crate::app::timing::elapsed_ms;
use crate::cli::PushEditorChangesArgs;
use crate::editor::diff::{editor_instance_descriptor_from_path, editor_sibling_group_counts};
use crate::editor::document::is_protected_engine_container;
use crate::editor::paths::{build_editor_instance_paths_for_indices, named_source_paths_by_index};
use crate::editor::review::{is_externally_managed_editor_property, local_place_path_for_runtime};
use crate::editor::sync::{
    StudioChangeGuard, expand_editor_changed_paths, is_lua_source_class,
    push_reconciled_editor_changes_with_warm_bridge,
};
use crate::editor::types::{
    EditorChangeSet, EditorInstanceChange, EditorInstancePath, EditorPropertyChange,
    PreparedEditorDocuments,
};
use crate::project::version_control::{
    VcConflictKind, VcMergeConflict, VcResolve, merge_aligned_settings_documents,
};
use crate::project::{config, config::project_watch_inputs};
use crate::roblox::services::DEFAULT_SYNC_SERVICES;
use crate::settings::bytecode::{
    SETTINGS_BINARY_VERSION, SettingsBytecode, SettingsBytecodeInstance, decode_settings_bytecode,
    encode_settings_bytecode,
};
use crate::settings::equivalence::{
    NamedOtherwise, align_equivalent_values, align_reconciliation_protected_workspace_cameras,
    align_settings_ids_to_reference, canonicalize_settings_property_names, drop_settings_document,
    drop_settings_documents, follow_moved_targets, is_reconciliation_protected_workspace_camera,
    named_otherwise, persistent_identity, persistent_identity_index, reconciliation_maps_equal,
    reconciliation_property_is_derived, reconciliation_property_value,
    reconciliation_property_values_equal, reconciliation_store_maps_equal,
    reconciliation_store_values_map_equal, reconciliation_values_equal,
    reconciliation_values_map_equal, remove_reconciliation_derived_properties,
    settings_documents_equivalent, settings_documents_positionally_equivalent,
    stabilize_settings_reference_ids,
};
use crate::snapshot::export::{
    ExportProjectStage, PublishEntryState, PullGuard, SyncedFiles, capture_exported_services,
    export_snapshots_with_warm_bridge, publish_digest,
};
use crate::snapshot::refs::{InstanceNames, remap_record_reference_ids, store_service};
use crate::studio::bridge::{BridgeServer, BridgeTarget};
use crate::system::contents::{self, FileBytes};
use crate::system::files::{
    FILES_GO_FOR_A_MOMENT, OnDrop, absolutize_under, as_in_project, atomic_write_file,
    atomic_write_note, canonical_path, check_utf8_name, copy_root, create_unique_directory,
    is_service_settings_file_name, is_spelled_otherwise, is_within_reach, make_folder, reach,
    retry_denied, service_settings_path, still_gone, unless_gone,
};
use crate::system::listing::{Kind, link_refusal, list_again, standing_at, stop_listing};

mod aside;
pub(crate) mod history;
mod store;

mod common_state;
mod conflict;
mod coordinator;
#[cfg(test)]
mod escape_tests;
mod file_edits;
mod gone_folders;
mod guards;
mod held_back;
mod identity;
pub(crate) mod import_settle;
mod kept_out;
mod kept_scripts;
mod left_stores;
mod lost_files;
mod lost_stores;
mod mapped;
mod merge;
mod moved_files;
mod moves_across;
mod older_texts;
mod open_place;
mod own_changes;
mod pairing;
mod push_flow;
#[cfg(test)]
mod push_flow_tests;
mod push_plan;
mod reference_settlement;
mod referrers;
mod renamed;
mod replacement;
mod silence;
#[cfg(test)]
mod sim;
mod staging;
mod studio_order;
#[cfg(test)]
mod tests;
mod text_merge;
mod types;
mod unkept;
mod unlike_rows;
pub(crate) use types::{LiveRelay, NativeRelay};
pub(crate) mod verify;

pub(crate) use aside::{Aside, edited_aside, keep_aside, sent_aside, settle_aside, told_aside};
pub(crate) use common_state::*;
pub(crate) use conflict::*;
pub(crate) use coordinator::*;
pub(crate) use file_edits::holds_digest;
pub(crate) use guards::*;
pub(crate) use held_back::{HeldBack, PulledStore, Stood, more_than_texts, stay_together};
pub(crate) use identity::*;
pub(crate) use left_stores::{LeftStores, led_to_their_targets};
pub(crate) use lost_stores::*;
pub(crate) use mapped::{
    Mapped, mapped_anew, refuse_unmapped, remember_mapped, unmapped_in_studio, unmapped_message,
};
pub(crate) use merge::*;
pub(crate) use moved_files::{
    Chosen, Followed, InLine, Reach, files_beside_unreadable, files_that_cannot_go,
    follow_before_pull, follow_before_push, follow_moved_files, list_where_moved, locked_in_line,
    lost_stores_moved_in, other_file_form, place_script_files, script_file_form,
    waiting_for_a_store, with_moved,
};
pub(crate) use moves_across::name_moved_as_last;
pub(crate) use open_place::{
    add_note, built_stores, learn_pulled, lost_digests, lost_work, note_sent_again, remember_place,
    saved_digests, sent_again, stores_before, waits_alone,
};
pub(crate) use own_changes::*;
pub(crate) use pairing::*;
pub(crate) use push_flow::*;
pub(crate) use push_plan::*;
use referrers::append_recreated_reference_pushes;
pub(crate) use renamed::{follow_names, note_open_place};
pub(crate) use replacement::*;
pub(crate) use staging::*;
pub(crate) use studio_order::{
    Apart, KeptOrder, Places, Took, keep_order, kept_order, name_in_kept_order, place_targets,
    places_in_files, stage_as_synced, stage_by_contents, stage_in_kept_order,
};
use studio_order::{StudiosOrder, studios_order};
pub(crate) use types::*;
pub(crate) use unkept::{
    Known as KnownUnkept, Unkept, UnkeptValues, follow_unkept, note_not_taken,
    settle as settle_unkept, unkept_note, unkept_path,
};
pub(crate) use unlike_rows::instances_at;
pub(crate) use unlike_rows::under_ids_of;
#[cfg(test)]
pub(crate) use unlike_rows::with_ids;
pub(crate) use verify::*;

use crate::system::LockRecover;
use crate::system::path_map::{PathMap, in_order, together};
use store::StoredSnapshot;

const RECORD_VERSION: u8 = 3;
/// The record version that kept conflicts as sentences; it still loads.
const SENTENCE_CONFLICTS_RECORD_VERSION: u8 = 2;
const RECORD_DIR: &str = "reconcile";

fn log_reconcile_timing(label: &str, started: Instant) {
    crate::app::profile::record(label, started);
    log_global(
        4,
        format_args!("[renium] reconcile {label}: {:.1}ms", elapsed_ms(started)),
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum PairMode {
    Reconcile,
    Verify,
}

impl PairMode {
    pub(crate) fn parse(value: Option<&str>) -> Self {
        if matches!(value, Some("none" | "verify")) {
            Self::Verify
        } else {
            Self::Reconcile
        }
    }

    pub(crate) fn writes(self) -> bool {
        self == Self::Reconcile
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Reconcile => "reconcile",
            Self::Verify => "verify",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ConflictPreference {
    None,
    Studio,
    Editor,
}

impl ConflictPreference {
    pub(crate) fn parse(value: Option<&str>) -> Self {
        match value {
            Some("studio") => Self::Studio,
            Some("editor") => Self::Editor,
            _ => Self::None,
        }
    }
}

pub(crate) struct PairConfiguration {
    pub(crate) mode: PairMode,
    pub(crate) conflict_preference: ConflictPreference,
    pub(crate) resolution_preference: Option<ConflictPreference>,
    /// The side each conflict decided by id takes in this comparison.
    pub(crate) decisions: BTreeMap<String, ConflictSide>,
    pub(crate) runtime_settings: Map<String, Value>,
}

#[derive(Clone, Copy)]
pub(crate) enum BaselineSide {
    Editor,
    Studio,
    /// The files, as far as the push that just ran says it sent them.
    Pushed,
}
