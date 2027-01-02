use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use rayon::prelude::*;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::app::output::{done_as_written, print_json_result};
use crate::automation::reconcile::{SentEdit, other_file_form, script_file_form};
use crate::automation::requires::{Placed, astray_files, note_astray, note_requires};
use crate::bytecode::answer::{LISTED, Refusals, listed, listed_paths, unshared};
use crate::bytecode::assign::{
    Assigned, Edits, assign, carriers, is_class, place_in_world, places, split_sign, world_place,
};
use crate::bytecode::described::{DescribedMoves, Named};
use crate::bytecode::edit::{
    LUAU_AT, NewInstanceValues, Standing, StudioChunk, bytecode_service_name, change_in_studio,
    clone_store_subtree, given_target, is_unseated_joint, new_script_source,
    prepare_new_instance_values, reject_package_link_subtree_mutation, standing_script,
    studio_paths,
};
use crate::bytecode::explorer::compact_path_string;
use crate::bytecode::missing::{
    add_missing_parents, reject_second_container, stands_in_every_place,
};
use crate::bytecode::references::{
    Holder, LeftStore, MovedRows, PlacedStores, Positions, ReferenceStores, Start, StoreView,
    Unresolved, WrittenReferences, follow_edits_of_steps, materialize_referrers, name_positions,
    names_of_moved, qualify, read_referring_stores, values_naming,
};
use crate::bytecode::search::ClassProperty;
use crate::bytecode::store_index::{Located, StoreIndex};
use crate::bytecode::target::{
    MappedStores, Route, SEPARATORS, Target, check_service, known_here, leading_service,
    reject_mapped_root, split_number,
};
use crate::bytecode::{
    FileIsBack, FolderSpellings, HeldStores, ScriptFiles, SourcePathsBefore,
    acquire_settings_file_locks, check_link_path, check_new_source_file,
    collect_source_path_updates, locked_store_key, missing_service_store_error,
    preserve_source_path_extension, read_decoded_store, read_store_for_structure,
    reject_owned_instance, resolve_bytecode_settings_file, settings_lock_order_key,
    source_folders_by_index, store_link_enforcement,
};
use crate::cloud::assets::named::{Assets, note_settled};
use crate::editor::document::is_protected_engine_container;
use crate::editor::paths::{
    StorePaths, build_editor_instance_paths_for_indices, build_editor_source_paths_by_index,
    has_own_text, name_without_file_ending, script_file_names,
};
use crate::editor::sync::is_lua_source_class;
use crate::editor::types::{EditedValues, EditorInstancePath};
use crate::project::package_links::LinkEnforcement;
use crate::rbx::decode::rbx_reflection_class_is_a;
use crate::rbx::model::canonicalize_settings_references_for_moves;
use crate::roblox::services::{container_class, explorer_service_order, without_game};
use crate::settings::EXTERNAL_SOURCE_MARKER;
use crate::settings::bytecode::property_edit::RetainedPropertyColumns;
use crate::settings::bytecode::{
    SETTINGS_BINARY_VERSION, SettingsBytecode, SettingsBytecodeInstance,
};
use crate::settings::instance::{self as instance_api, AddInstanceSpec, PropertyScope};
use crate::settings::tree::editor_service_root_index;
use crate::snapshot::export::is_store_path;
use crate::system::contents::FEW_BYTES;
use crate::system::files::{exact_path_key, is_gone, path_key, read_file_if_present};

mod keyframes;
mod limbs;
mod tree;

const CLASS_NAME: &str = "ClassName";

/// The longest first name of a dotted string that is looked up as a service.
const MAX_SERVICE_NAME_LEN: usize = 100;

/// An add op of a `ba --batch` request; an op without `op` adds.
#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BatchAddItem {
    parent: String,
    #[serde(default)]
    service: Option<String>,
    name: String,
    #[serde(alias = "className", alias = "class_name", alias = "c")]
    class: String,
    #[serde(default, alias = "settingsId", alias = "settings_id")]
    id: Option<String>,
    #[serde(default, rename = "ref")]
    reference: Option<String>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default, rename = "sourceFile", alias = "source_file")]
    source_file: Option<PathBuf>,
    #[serde(default, alias = "properties")]
    props: Map<String, Value>,
    #[serde(default, alias = "attributes")]
    attrs: Map<String, Value>,
    #[serde(default)]
    tags: Option<Value>,
    #[serde(default)]
    upsert: bool,
    /// Which of those with its name in its parent an upsert means.
    #[serde(skip)]
    number: Option<usize>,
    /// The poses of a KeyframeSequence: by time, then by joint.
    #[serde(default)]
    keyframes: BTreeMap<String, Map<String, Value>>,
    #[serde(default)]
    mirror: Option<f64>,
    #[serde(default)]
    rig: Option<String>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BatchSetOp {
    path: String,
    #[serde(skip)]
    reference: Option<String>,
    #[serde(default)]
    service: Option<String>,
    #[serde(default, alias = "className", alias = "class_name")]
    class: Option<String>,
    #[serde(default, alias = "properties")]
    props: Map<String, Value>,
    #[serde(default, alias = "attributes")]
    attrs: Map<String, Value>,
    #[serde(default)]
    tags: Option<Value>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default, rename = "sourceFile", alias = "source_file")]
    source_file: Option<PathBuf>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BatchCloneOp {
    path: String,
    #[serde(default)]
    service: Option<String>,
    name: String,
    #[serde(default)]
    parent: Option<String>,
    #[serde(default, rename = "ref")]
    reference: Option<String>,
    #[serde(default, alias = "properties")]
    props: Map<String, Value>,
    #[serde(default, alias = "attributes")]
    attrs: Map<String, Value>,
    #[serde(default)]
    tags: Option<Value>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BatchRenameOp {
    path: String,
    #[serde(default)]
    service: Option<String>,
    name: String,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BatchMoveOp {
    path: String,
    #[serde(default)]
    service: Option<String>,
    parent: String,
    /// The service, or the store, of a parent given by its id.
    #[serde(default)]
    into: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BatchRemoveOp {
    path: String,
    #[serde(default)]
    service: Option<String>,
}

/// One op of a `ba --batch` request, chosen by its `op` field.
#[derive(Clone)]
pub(crate) enum BatchOp {
    Add(BatchAddItem),
    Set(BatchSetOp),
    Clone(BatchCloneOp),
    Rename(BatchRenameOp),
    Move(BatchMoveOp),
    Remove(BatchRemoveOp),
    /// An item that is no op: why, and the `ref` it would have given.
    Refused(String, Option<String>),
}

impl BatchOp {
    /// The op `item` describes, or why it is none.
    pub(crate) fn read(item: Value) -> Self {
        let reference = item["ref"].as_str().map(str::to_string);
        Self::parse(item).unwrap_or_else(|error| Self::Refused(format!("{error:#}"), reference))
    }

    fn parse(item: Value) -> Result<Self> {
        let Value::Object(mut fields) = item else {
            bail!("an op must be a JSON object");
        };
        let kind = match fields.remove("op") {
            None => "add".to_string(),
            Some(Value::String(kind)) => kind,
            Some(other) => bail!("op must be a string, got {other}"),
        };
        if let Some(Value::String(service)) = fields.get_mut("service") {
            *service = without_game(service).to_string();
        }
        let fields = Value::Object(fields);
        let op = match kind.as_str() {
            "add" => serde_json::from_value(fields).map(Self::Add),
            "upsert" => serde_json::from_value(fields).map(|item: BatchAddItem| {
                Self::Add(BatchAddItem {
                    upsert: true,
                    ..item
                })
            }),
            "set" => serde_json::from_value(fields).map(Self::Set),
            "clone" => serde_json::from_value(fields).map(Self::Clone),
            "rename" => serde_json::from_value(fields).map(Self::Rename),
            "move" => serde_json::from_value(fields).map(Self::Move),
            "remove" => serde_json::from_value(fields).map(Self::Remove),
            other => {
                bail!("unknown op {other:?}; use add, upsert, set, clone, rename, move or remove")
            }
        };
        op.map_err(|error| {
            let error = error.to_string();
            let wrong = error.split(", expected").next().unwrap_or_default();
            anyhow!("{wrong}; for example {}", Self::form(&kind))
        })
    }

    /// An op of this kind with the fields it takes.
    fn form(kind: &str) -> &'static str {
        match kind {
            "add" | "upsert" => {
                r#"`{"op":"add","parent":"Workspace.Lobby","name":"Door","class":"Part","props":{"Anchored":true}}`, also with attrs, tags, ref, source or sourceFile, and for a KeyframeSequence with keyframes, mirror and rig"#
            }
            "set" => {
                r#"`{"op":"set","path":"Workspace.Lobby.Door","props":{"Anchored":true}}`, also with class (keeps values and children), attrs, tags, source or sourceFile"#
            }
            "clone" => {
                r#"`{"op":"clone","path":"Workspace.Lobby.Door","name":"Door2"}`, also with parent, props, attrs, tags or ref"#
            }
            "rename" => r#"`{"op":"rename","path":"Workspace.Lobby.Door","name":"Gate"}`"#,
            "move" => r#"`{"op":"move","path":"Workspace.Lobby.Door","parent":"Workspace.Props"}`"#,
            _ => r#"`{"op":"remove","path":"Workspace.Lobby.Door"}`"#,
        }
    }

    /// Gives an op that names no service the default one.
    fn place(&mut self, default_service: Option<&str>) {
        let (path, service) = match self {
            Self::Add(item) => (&item.parent, &mut item.service),
            Self::Set(op) => (&op.path, &mut op.service),
            Self::Clone(op) => (&op.path, &mut op.service),
            Self::Rename(op) => (&op.path, &mut op.service),
            Self::Move(op) => (&op.path, &mut op.service),
            Self::Remove(op) => (&op.path, &mut op.service),
            Self::Refused(..) => return,
        };
        let path = path.trim();
        let is_open = !path.starts_with('#') && leading_service(path, is_service).is_none();
        if service.is_none() && is_open {
            *service = default_service.map(str::to_string);
        }
    }

    /// The paths and parents the op names, each with the op's `service`.
    fn store_targets(&self) -> Vec<(&str, Option<&str>)> {
        match self {
            Self::Add(item) => std::iter::once((item.parent.as_str(), item.service.as_deref()))
                .chain(item.rig_path().map(|rig| (rig, None)))
                .collect(),
            Self::Set(op) => vec![(op.path.as_str(), op.service.as_deref())],
            Self::Clone(op) => {
                std::iter::once((op.path.as_str(), op.service.as_deref()))
                    .chain(op.parent.iter().flat_map(|parent| {
                        [(parent.as_str(), op.service.as_deref()), (parent, None)]
                    }))
                    .collect()
            }
            Self::Rename(op) => vec![(op.path.as_str(), op.service.as_deref())],
            Self::Move(op) => vec![
                (op.path.as_str(), op.service.as_deref()),
                (
                    op.parent.as_str(),
                    op.into.as_deref().or(op.service.as_deref()),
                ),
                (op.parent.as_str(), None),
            ],
            Self::Remove(op) => vec![(op.path.as_str(), op.service.as_deref())],
            Self::Refused(..) => Vec::new(),
        }
    }

    /// The values the op writes, each with its property or `@` attribute.
    fn given_mut(&mut self) -> impl Iterator<Item = (String, &mut Value)> {
        let given = match self {
            Self::Add(item) => Some((&mut item.props, &mut item.attrs)),
            Self::Set(op) => Some((&mut op.props, &mut op.attrs)),
            Self::Clone(op) => Some((&mut op.props, &mut op.attrs)),
            _ => None,
        };
        given.into_iter().flat_map(|(props, attrs)| {
            (props.iter_mut().map(|(name, value)| (name.clone(), value))).chain(
                attrs
                    .iter_mut()
                    .map(|(name, value)| (format!("@{name}"), value)),
            )
        })
    }

    /// The property and attribute values the op writes.
    fn written_values(&self) -> Box<dyn Iterator<Item = &Value> + '_> {
        match self {
            Self::Add(item) => Box::new(item.props.values().chain(item.attrs.values())),
            Self::Set(op) => Box::new(op.props.values().chain(op.attrs.values())),
            Self::Clone(op) => Box::new(op.props.values().chain(op.attrs.values())),
            _ => Box::new(std::iter::empty()),
        }
    }

    /// Whether the op changes paths, so that references in any store of the
    /// project may have to follow.
    fn restructures(&self) -> bool {
        matches!(self, Self::Rename(_) | Self::Move(_) | Self::Remove(_))
    }

    /// The `ref` that names the op's instance in the ops after it.
    fn reference(&self) -> Option<&str> {
        match self {
            Self::Add(item) => item.reference.as_deref(),
            Self::Set(op) => op.reference.as_deref(),
            Self::Clone(op) => op.reference.as_deref(),
            Self::Refused(_, reference) => reference.as_deref(),
            _ => None,
        }
    }

    /// The op at `position` as a refusal names it.
    fn label(&self, position: usize) -> String {
        let line = self.reference().and_then(|at| at.strip_prefix(tree::LINE));
        if let Some(line) = line {
            return format!("Line {line}");
        }
        let kind = match self {
            // `rbx mv` names what it moves in its own words.
            Self::Move(op) if op.into.is_some() => return String::new(),
            Self::Add(item) if item.upsert => "upsert",
            Self::Add(_) => "add",
            Self::Set(_) => "set",
            Self::Clone(_) => "clone",
            Self::Rename(_) => "rename",
            Self::Move(_) => "move",
            Self::Remove(_) => "remove",
            Self::Refused(..) => return format!("Batch op {position}"),
        };
        match self.reference() {
            Some(reference) => format!("Batch op {position} ({kind} #{reference})"),
            None => format!("Batch op {position} ({kind})"),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BatchRequest {
    ops: Vec<Value>,
}

/// Resolves a service name to its store file and service hint.
pub(crate) type StoreResolver<'a> = dyn Fn(&str) -> Result<(PathBuf, String)> + 'a;

pub(super) type FileMutations = (BTreeMap<PathBuf, Vec<u8>>, Vec<PathBuf>);

pub(crate) struct BatchOutcome {
    pub(crate) result: Value,
    pub(crate) pushes: Vec<StorePush>,
    pub(crate) studio: StudioPrep,
    /// The paths of the renamed and moved instances, and of the new ones that
    /// share their name with a sibling.
    pub(crate) placed: Vec<Placed>,
    /// The script files an op wrote or took.
    pub(crate) scripts: Vec<PathBuf>,
    /// The stores it wrote, those of `FEW_BYTES`.
    pub(crate) stores: Vec<(PathBuf, Vec<u8>)>,
}

pub(crate) struct StorePush {
    pub(crate) service: String,
    pub(crate) settings_file: PathBuf,
    /// The instances that go with what stands below them.
    pub(crate) settings_ids: Vec<String>,
    pub(crate) edited: Vec<EditedValues>,
    /// The values to send again once every store is sent: they refer to an
    /// instance Studio gets only then.
    pub(crate) late: Vec<EditedValues>,
    /// The store as the edit wrote it.
    pub(crate) document: SettingsBytecode,
}

impl StorePush {
    /// Whether Studio has it all once it renamed and moved the instances.
    fn is_placed(&self) -> bool {
        self.settings_ids.is_empty() && EditedValues::are_places(&self.edited)
    }
}

/// A scoped push pairs instances with Studio by path, so the instances that
/// existed before the batch are first found at their old paths and given
/// their new names and parents, and the removed ones are destroyed. A new
/// instance that takes one of them in is created here with its class and
/// name, and the push fills it. Slots index `paths`; `store` is one the edit
/// wrote, and `files` holds what puts the edit's files back and what the edit
/// wrote.
#[derive(Default)]
pub(crate) struct StudioPrep {
    pub(crate) paths: Vec<EditorInstancePath>,
    pub(crate) creates: Vec<(usize, String)>,
    pub(crate) renames: Vec<(usize, String)>,
    pub(crate) moves: Vec<(usize, usize)>,
    pub(crate) destroys: Vec<usize>,
    /// Those of `destroys` whose place the same edit fills again.
    pub(crate) replaced: Vec<usize>,
    pub(crate) store: Option<PathBuf>,
    pub(crate) files: Option<(FileMutations, BTreeMap<PathBuf, Vec<u8>>)>,
}

pub(crate) fn bytecode_add_batch(
    input: &Path,
    default_service: Option<&str>,
    pretty: bool,
    push: bool,
    override_packages: bool,
) -> Result<()> {
    let ops = parse_batch_ops(&read_batch_input(input)?)?;
    let result = run_batch(
        ops,
        default_service,
        Path::new("."),
        push,
        override_packages,
    )?;
    print_json_result(&result, pretty)
}

/// The ops that move the instances `ids` of the store `from` to the instance
/// `parent` of the store `to`.
pub(crate) fn moves_between(
    (from, ids): (&str, &[String]),
    (to, parent): (&str, &str),
) -> Vec<BatchOp> {
    let ops = ids.iter().map(|id| {
        BatchOp::Move(BatchMoveOp {
            path: id.clone(),
            service: Some(from.to_string()),
            parent: parent.to_string(),
            into: Some(to.to_string()),
        })
    });
    ops.collect()
}

/// Runs what `op` makes of each of the `targets` of a command as one batch
/// where they are paths in several services, the first in `service`.
pub(crate) fn run_across_services(
    service: Option<&str>,
    targets: &[String],
    op: impl Fn(&str) -> Value,
    (push, override_packages): (bool, bool),
) -> Result<Option<Value>> {
    let services = targets.iter().map(|path| leading_service(path, known_here));
    let services = services.collect::<Option<Vec<_>>>().unwrap_or_default();
    if services.first().copied() != service || services.iter().all(|other| Some(*other) == service)
    {
        return Ok(None);
    }
    let ops = targets.iter().map(|path| BatchOp::read(op(path)));
    let ops = ops.collect();
    run_batch(ops, None, Path::new("."), push, override_packages).map(Some)
}

/// Runs a batch in the project at `root` and answers what it did.
pub(crate) fn run_batch(
    mut ops: Vec<BatchOp>,
    default_service: Option<&str>,
    root: &Path,
    push: bool,
    override_packages: bool,
) -> Result<Value> {
    let service = default_service.map(str::trim).filter(|s| !s.is_empty());
    let mapped = MappedStores::of(root);
    for op in &mut ops {
        op.place(service);
    }
    let BatchOutcome {
        mut result,
        mut pushes,
        studio,
        placed,
        scripts,
        ..
    } = apply_store_batch(
        ops,
        &|service| {
            resolve_bytecode_settings_file(None, Some(service), None, root, Path::new("src"))
        },
        ScriptFiles::TakenIn,
        &mapped,
        push,
        override_packages,
    )?;
    if push {
        let mut verified = true;
        let mut removed = Vec::new();
        if !studio.is_empty() {
            removed = studio.removed();
            let pushed = pushes.iter().filter(|store| !store.is_placed());
            let pushed = pushed.map(|store| store.settings_file.as_path());
            let applied = studio.apply_in_studio(&pushed.collect::<Vec<_>>(), None)?;
            if applied["missing"] == json!([]) {
                pushes.retain(|store| !store.is_placed());
            } else {
                verified = false;
            }
            if let Some(taken) = applied["ok"].as_bool() {
                verified = taken;
                result["ok"] = json!(taken);
                pushes.clear();
            }
            removed.retain(|(service, _)| pushes.iter().any(|store| store.service == *service));
            result["studio"] = applied;
        }
        verified &= push_stores(&pushes, &mut removed, &mut result)?;
        result["verified"] = json!(verified);
    }
    note_requires(&mut result, &placed, push)?;
    note_astray(&mut result, astray_files(&scripts));
    Ok(result)
}

/// How long Studio keeps what a batch removed, for a push that fails. The slow
/// ones, of thousands of meshes, take minutes.
pub(super) const LONGEST_PUSH_SECONDS: u32 = 600;

/// The `error` of a push, once Studio has again what was `removed` for it: the
/// next push then sends the whole edit, and a pull does not take the removal
/// for Studio's own.
fn put_back(error: anyhow::Error, removed: &[(String, usize)]) -> anyhow::Error {
    let slots = removed.iter().map(|(_, slot)| *slot).collect::<Vec<_>>();
    if slots.is_empty() {
        return error;
    }
    match change_in_studio(StudioPrep::luau_putting_back(&slots), None, None) {
        Ok(_) => error,
        Err(second) => error.context(format!(
            "Studio lacks what the edit removed ({second:#}); a pull would take it out of the files"
        )),
    }
}

/// Sends what an edit changed in each store, after `result["studio"]` did what
/// it had to do there first, and gives back what it `removed` for a store
/// that Studio does not take. Returns whether Studio has all of it.
pub(crate) fn push_stores(
    pushes: &[StorePush],
    removed: &mut Vec<(String, usize)>,
    result: &mut Value,
) -> Result<bool> {
    let mut verified = true;
    let mut summaries = Map::new();
    let first = pushes.iter().map(|store| (store, &store.edited, true));
    let late = pushes.iter().map(|store| (store, &store.late, false));
    let late = late.filter(|(_, late, _)| !late.is_empty());
    for (store, edited, is_first) in first.chain(late) {
        let mut args = crate::bytecode::edit::stored_instances_push(
            store.settings_file.clone(),
            Some(&store.document),
            (store.settings_ids.iter().filter(|_| is_first).cloned()).collect(),
            edited.clone(),
        );
        if let Some(edit) = &mut args.sent_edit {
            edit.follows(&result["studio"]);
        }
        let summary = crate::bytecode::edit::push_stored_instances(args, false)
            .map_err(|error| put_back(error, removed))?;
        removed.retain(|(service, _)| *service != store.service);
        if summary["pushed"] == false {
            verified = false;
            summaries = summary.as_object().cloned().unwrap_or_default();
            break;
        }
        let is_there = ["verified", "unchanged"]
            .iter()
            .any(|key| summary.get(*key) == Some(&Value::Bool(true)));
        verified &= is_there;
        if is_first || !is_there {
            summaries.insert(store.service.clone(), summary);
        }
    }
    if !summaries.is_empty() {
        result["push"] = Value::Object(summaries);
    }
    Ok(verified)
}

pub(crate) fn read_batch_input(input: &Path) -> Result<String> {
    if input == Path::new("-") {
        return Ok(crate::app::context::read_stdin_to_string()?);
    }
    if let Some(inline) = input
        .to_str()
        .map(str::trim_start)
        .filter(|text| text.starts_with(['{', '[']))
    {
        return Ok(inline.to_string());
    }
    fs::read_to_string(input).with_context(|| format!("Failed to read {}", input.display()))
}

pub(crate) fn parse_batch_ops(raw: &str) -> Result<Vec<BatchOp>> {
    let raw = raw.trim_start_matches('\u{feff}');
    let items = match raw.trim_start().chars().next() {
        Some('{') => serde_json::from_str::<BatchRequest>(raw).map(|request| request.ops),
        Some('[') => serde_json::from_str::<Vec<Value>>(raw),
        _ => {
            let ops = tree::ops(raw);
            anyhow::ensure!(!ops.is_empty(), "Batch input changes nothing");
            return Ok(ops);
        }
    }
    .context("Invalid batch input, which is [OP, ...] or {\"ops\":[OP, ...]}")?;
    if items.is_empty() {
        bail!("Batch input has no ops");
    }
    Ok(items.into_iter().map(BatchOp::read).collect())
}

/// Gives the ops the assets their values name in the form a property loads,
/// refuses an op with an asset it cannot load, and says what it changed.
fn settle_assets(ops: &mut [BatchOp]) -> Vec<String> {
    let assets = Assets::given(ops.iter_mut().flat_map(BatchOp::given_mut));
    let mut told = Vec::new();
    for op in ops {
        let settled = (op.given_mut())
            .map(|(name, value)| assets.settle(&name, value))
            .collect::<Result<Vec<_>>>();
        match settled {
            Ok(settled) => told.extend(settled.into_iter().flatten()),
            Err(error) => {
                *op = BatchOp::Refused(error.to_string(), op.reference().map(str::to_string));
            }
        }
    }
    told.extend(assets.not_public());
    told
}

/// Applies every op in memory first, in order, then writes each touched
/// store and its script files in one step. Every path of an op means the
/// place as it was before the batch, or what the ops put there. An op that
/// is refused leaves every store untouched, and the refusal names all of
/// them; `push` also refuses what a push could not take in one pass,
/// and `override_packages` allows edits inside read-only links. For a parent
/// the ops do not find, the store first gains what Studio has on the way to
/// it, with no store locked, and the ops run again.
pub(crate) fn apply_store_batch(
    mut ops: Vec<BatchOp>,
    resolve_store: &StoreResolver<'_>,
    script_files: ScriptFiles,
    mapped: &MappedStores,
    push: bool,
    override_packages: bool,
) -> Result<BatchOutcome> {
    let told = settle_assets(&mut ops);
    let mut asked = BTreeSet::new();
    loop {
        let mut batch = BatchState {
            resolve_store,
            script_files,
            mapped,
            push,
            override_packages,
            locks: BatchLocks::acquire(&ops, resolve_store, (script_files, mapped))?,
            stores: Vec::new(),
            positions: HashMap::new(),
            services: HashMap::new(),
            whole_project: false,
            refs: HashMap::new(),
            lines: HashSet::new(),
            receipts: Vec::new(),
            labels: Vec::new(),
            refusals: Refusals::default(),
            pending: Vec::new(),
            new_joints: Vec::new(),
            missing_parents: BTreeSet::new(),
        };
        batch.apply_all(ops.clone())?;
        let missing = batch.missing_parents.difference(&asked).cloned();
        let missing = missing.collect::<Vec<_>>();
        if missing.is_empty() {
            let mut outcome = batch.finish()?;
            note_settled(&mut outcome.result, told);
            return Ok(outcome);
        }
        drop(batch);
        for store in missing.chunk_by(|left, right| left.0 == right.0) {
            let parents = store.iter().map(|(_, parent)| parent.as_str());
            add_missing_parents(&store[0].0, &parents.collect::<Vec<_>>(), push)?;
        }
        asked.extend(missing);
    }
}

fn is_service(name: &str) -> bool {
    explorer_service_order(name).is_some()
}

/// The service whose store an op's path or parent is in: the op's
/// `service`, or the first name of a dotted path. A `#ref` names the store
/// of an earlier op, and a settings id alone names none.
fn named_service(raw: &str, service: Option<&str>) -> Option<String> {
    let raw = raw.trim();
    if raw.starts_with('#') {
        return None;
    }
    match service.map(str::trim).filter(|value| !value.is_empty()) {
        Some(service) => Some(service.to_string()),
        None => {
            leading_service(raw, |name| !name.is_empty() && !name.contains(':')).map(str::to_string)
        }
    }
}

/// A path of an op as the store of a folder the project maps has it, with that
/// store as its service, where it leads into one.
fn in_mapped_store<'a>(
    mapped: &MappedStores,
    raw: &'a str,
    service: Option<&'a str>,
) -> (Cow<'a, str>, Option<Cow<'a, str>>) {
    let raw = raw.trim();
    let service = service.map(str::trim).filter(|value| !value.is_empty());
    let placed = (!raw.starts_with('#')).then(|| mapped.place(service, raw));
    match placed.flatten() {
        Some((store, path)) => {
            let store = store.to_string_lossy().into_owned();
            (Cow::Owned(path), Some(Cow::Owned(store)))
        }
        None => (Cow::Borrowed(raw), service.map(Cow::Borrowed)),
    }
}

/// Adds the services the strings in a written value may lead into: a
/// reference property takes a dotted path, with or without a leading `game`.
fn collect_dotted_path_services(value: &Value, services: &mut BTreeSet<String>) {
    match value {
        Value::String(text) => {
            let mut names = text
                .split('.')
                .filter(|name| !name.is_empty())
                .skip_while(|name| *name == "game");
            if let (Some(service), Some(_)) = (names.next(), names.next())
                && service.len() <= MAX_SERVICE_NAME_LEN
            {
                services.insert(service.to_string());
            }
        }
        Value::Array(values) => values
            .iter()
            .for_each(|value| collect_dotted_path_services(value, services)),
        Value::Object(object) => object
            .values()
            .for_each(|value| collect_dotted_path_services(value, services)),
        _ => {}
    }
}

/// The store locks a batch holds from before its first op until its files
/// are written, with the store each locked path stands for
/// (`locked_store_key`), by its order key: a store the ops and the project's
/// folders spell in two ways is loaded and written once.
struct BatchLocks {
    keys: HashMap<String, String>,
    held: Option<HeldStores>,
}

impl BatchLocks {
    /// Locks every store the batch can read or write, in the order all
    /// commands take store locks in. Taking them one by one as the ops reach
    /// them would hold one store while waiting for another that a rename or
    /// a removal locked first. An op names its stores, a written value may
    /// lead into any service that has a store, and an op that changes paths
    /// or a reference by settings id alone reaches every store of the
    /// project.
    fn acquire(
        ops: &[BatchOp],
        resolve_store: &StoreResolver<'_>,
        (script_files, mapped): (ScriptFiles, &MappedStores),
    ) -> Result<Self> {
        let mut files = Vec::new();
        let mut seen = HashSet::new();
        let named = (ops.iter().flat_map(BatchOp::store_targets))
            .filter_map(|(raw, service)| {
                let (raw, service) = in_mapped_store(mapped, raw, service);
                named_service(&raw, service.as_deref())
            })
            .collect::<BTreeSet<_>>();
        for service in named {
            if let Ok((file, _)) = resolve_store(&service)
                && seen.insert(settings_lock_order_key(&file))
            {
                files.push(file);
            }
        }
        let mut source_roots = BTreeSet::new();
        for file in &files {
            // A pull writes the store under its own lock, so it comes first.
            // The op on a service that stays without a store tells so.
            let _ = crate::bytecode::find_service_store(file);
            source_roots.extend(crate::project::storage::source_root_of(file));
        }
        let mut services = BTreeSet::new();
        let mut every_store = ops.iter().any(BatchOp::restructures);
        for value in ops.iter().flat_map(BatchOp::written_values) {
            let written = WrittenReferences::of(value);
            every_store |= written.needs_every_store();
            services.extend(written.path_services().map(str::to_string));
            collect_dotted_path_services(value, &mut services);
        }
        let lock = || {
            let mut files = files.clone();
            for source_root in &source_roots {
                let mut stores = crate::project::storage::stores_beside(source_root)?;
                stores.retain(|store| {
                    every_store
                        || crate::project::storage::service_of_store(store)
                            .is_some_and(|service| services.contains(&service))
                });
                files.extend(stores);
            }
            let held = HeldStores::lock(files.iter().map(PathBuf::as_path))?;
            anyhow::Ok((files, held))
        };
        let (files, held) = match script_files {
            ScriptFiles::TakenIn => {
                let files = files.iter().map(PathBuf::as_path).collect::<Vec<_>>();
                crate::automation::reconcile::locked_in_line(&files, lock)?
            }
            ScriptFiles::Moved(..) => lock()?,
        };
        let mut keys = HashMap::new();
        let ordered = files.iter().map(|file| settings_lock_order_key(file));
        let mut spellings = HashMap::<_, BTreeSet<_>>::new();
        for (file, key) in files.iter().zip(ordered) {
            let alike = spellings.entry(key.to_lowercase()).or_default();
            alike.insert((key, file));
        }
        for alike in spellings.into_values() {
            let is_one = alike.len() == 1;
            keys.extend(alike.into_iter().map(|(key, file)| {
                // Only the disk tells whether two spellings are one store.
                let store = if is_one {
                    key.clone()
                } else {
                    locked_store_key(file)
                };
                (key, store)
            }));
        }
        Ok(Self {
            keys,
            held: Some(held),
        })
    }

    /// The store the locked path `settings_file` stands for.
    fn store_key(&self, settings_file: &Path) -> Option<&String> {
        self.keys.get(&settings_lock_order_key(settings_file))
    }
}

struct StoreState {
    settings_file: PathBuf,
    service: String,
    /// Its `store_key`.
    key: String,
    service_dir: PathBuf,
    override_packages: bool,
    links: Option<LinkEnforcement>,
    before: SettingsBytecode,
    /// The store as the ops leave it. Each instance keeps its row until the
    /// last op has run (`settle`): new ones come behind the others, and a
    /// removed one is only noted in `index`.
    document: SettingsBytecode,
    index: StoreIndex,
    /// The store's file, read by its instances: the document holds the values
    /// of the instances in `read` and of the new ones, and the file keeps the
    /// others.
    stored: RetainedPropertyColumns,
    read: HashSet<usize>,
    source_paths_before: Vec<Option<PathBuf>>,
    sources: HashMap<String, Vec<u8>>,
    copied_from: HashMap<String, Option<PathBuf>>,
    /// Where what each copy is of stood before the batch.
    copies: HashMap<String, Place>,
    created_by: HashMap<String, usize>,
    pushed: Vec<usize>,
    /// The instances that came from another store, with where they stood
    /// before the batch.
    came: HashMap<usize, Place>,
    /// Where the instances went that a move took into another store.
    crossed: HashMap<usize, Place>,
    /// The references by position, once a move takes instances out.
    positions: Option<Positions>,
    /// The values the ops gave instances the store held before.
    edits: Edits,
    /// The renamed and moved instances, for `read_references` and from then on
    /// with their descendants.
    moved: HashSet<usize>,
    /// An op renamed, moved or removed an instance of the store.
    restructured: bool,
    touched: bool,
}

/// The store and the row of an instance.
type Place = (usize, usize);

struct Receipt {
    op: &'static str,
    at: Place,
    /// Where the instance stood, for one the batch removed.
    path: Option<EditorInstancePath>,
    from: Option<EditorInstancePath>,
    /// The store and the row the instance, or the one it is a copy of, had
    /// before the batch.
    held: Option<Place>,
    fields: Map<String, Value>,
    script_file: bool,
}

impl Receipt {
    fn new(op: &'static str, at: Place) -> Self {
        Self {
            op,
            at,
            path: None,
            from: None,
            held: None,
            fields: Map::new(),
            script_file: false,
        }
    }
}

/// A reference property an op wrote by a path that named nothing when the
/// op ran. It is looked up again when the last op has run.
struct PendingReference {
    at: Place,
    property: String,
    op: usize,
}

struct BatchState<'a> {
    resolve_store: &'a StoreResolver<'a>,
    script_files: ScriptFiles<'a>,
    mapped: &'a MappedStores,
    push: bool,
    override_packages: bool,
    locks: BatchLocks,
    stores: Vec<StoreState>,
    positions: HashMap<String, usize>,
    /// The stores by the service names the ops give.
    services: HashMap<String, usize>,
    /// Every store of the project is loaded.
    whole_project: bool,
    /// The instances of the ops by their `ref`; None for an op that is
    /// refused, so the ops that build on it are left out.
    refs: HashMap<String, Option<Place>>,
    /// Those that the lines of a tree made or found: each line means its own.
    lines: HashSet<Place>,
    receipts: Vec<Receipt>,
    /// The ops so far as a refusal names them, the running one last.
    labels: Vec<String>,
    refusals: Refusals,
    pending: Vec<PendingReference>,
    /// The joints the ops added without a C0 or a C1.
    new_joints: Vec<Place>,
    missing_parents: BTreeSet<(PathBuf, String)>,
}

impl BatchState<'_> {
    fn apply_all(&mut self, ops: Vec<BatchOp>) -> Result<()> {
        self.read_ahead(&ops)?;
        for (position, op) in ops.into_iter().enumerate() {
            self.labels.push(op.label(position));
            let reference = op.reference().map(str::to_string);
            if let Err(error) = self.apply(op) {
                self.refuse(&error);
            }
            if let Some(reference) = reference {
                self.refs.entry(reference).or_insert(None);
            }
        }
        Ok(())
    }

    fn apply(&mut self, op: BatchOp) -> Result<()> {
        match op {
            BatchOp::Add(mut item) => {
                let motion = item.take_motion()?;
                let told = self.receipts.len();
                self.add(item)?;
                match (motion, self.receipts[told..].last()) {
                    (Some(motion), Some(receipt)) => self.animate(receipt.at, motion),
                    _ => Ok(()),
                }
            }
            BatchOp::Set(op) => self.set(op),
            BatchOp::Clone(op) => self.clone_instance(op),
            BatchOp::Rename(op) => self.rename(op),
            BatchOp::Move(op) => self.move_instance(op),
            BatchOp::Remove(op) => self.remove(op),
            BatchOp::Refused(why, _) => bail!(why),
        }
    }

    fn running(&self) -> usize {
        self.labels.len() - 1
    }

    /// Notes why the running op is refused. The other ops still run, for
    /// what is wrong with them.
    fn refuse(&mut self, error: &anyhow::Error) {
        let op = self.running();
        self.refusals.add(op, &self.labels[op], error);
    }

    /// Gives the instances the ops change or copy their stored values, in one
    /// read of each store. What an op cannot find is refused when it runs.
    fn read_ahead(&mut self, ops: &[BatchOp]) -> Result<()> {
        let mut read = BTreeMap::<usize, Vec<usize>>::new();
        for op in ops {
            let (raw, service) = match op {
                BatchOp::Set(op) => (&op.path, &op.service),
                BatchOp::Clone(op) => (&op.path, &op.service),
                BatchOp::Add(item) if item.upsert => (&item.parent, &item.service),
                _ => continue,
            };
            let found = self.find(raw, service.as_deref(), "path", false);
            let Ok(Some((store, Located::At(row)))) = found else {
                continue;
            };
            let state = &mut self.stores[store];
            let rows = match op {
                BatchOp::Add(item) => {
                    let child = (Some(row), item.name.as_str());
                    state.index.named(&state.document, child, None, true)
                }
                BatchOp::Set(op)
                    if !(op.props.keys()).any(|name| {
                        places(&state.document.instances[row], name, PropertyScope::Auto)
                    }) =>
                {
                    vec![row]
                }
                _ => state.index.subtree(row),
            };
            read.entry(store).or_default().extend(rows);
        }
        for (store, rows) in read {
            self.stores[store].read_values(&rows)?;
        }
        Ok(())
    }

    fn add(&mut self, mut item: BatchAddItem) -> Result<()> {
        self.check_new_ref(item.reference.as_deref())?;
        let service = item.service.as_deref();
        let parent = match item.upsert {
            true => self.resolve_or_create_parent(&item.parent, service, &item.class)?,
            false => self.resolve(&item.parent, service, "parent", true)?,
        };
        let Some((store, parent)) = parent else {
            return Ok(());
        };
        let service_dir = &self.stores[store].service_dir;
        item.name = name_without_file_ending(&item.class, item.name, service_dir)?;
        let mut props = item.props;
        with_tags(&mut props, item.tags)?;
        let source = given_source(item.source, item.source_file.as_deref(), &mut props)?;
        let script = is_lua_source_class(&item.class);
        if source.is_some() && !script {
            bail!("source is only accepted for Script, LocalScript and ModuleScript");
        }
        if item.upsert
            && let Some(row) = (self.stores[store]).free_child(
                parent,
                (&item.name, item.number),
                &item.class,
                |row| self.lines.contains(&(store, row)),
            )
        {
            let op = "upsert";
            if self.stores[store].document.instances[row].class_name != item.class {
                props.insert(CLASS_NAME.to_string(), json!(item.class));
            }
            return self.add_to_existing(
                op,
                (store, row),
                props,
                item.attrs,
                source,
                item.reference,
            );
        }
        let document = &self.stores[store].document;
        reject_second_container(document, parent, &item.name, &item.class)?;
        if script
            && item.id.is_none()
            && let Some(row) = (self.stores[store]).standing(
                parent,
                (&item.name, &item.class),
                source.as_deref(),
            )?
        {
            if let (Some(path), Some(given)) = (self.stores[store].before_file(row), &source) {
                new_script_source(path, Some(given.as_bytes()))?;
            }
            return self.add_to_existing(
                "add",
                (store, row),
                props,
                item.attrs,
                None,
                item.reference,
            );
        }
        if let Some(source) = source {
            props.insert("Source".to_string(), Value::String(source));
        }
        self.stores[store].check_links(parent, false)?;
        let mut holder = None;
        if (props.keys()).any(|name| place_in_world(&item.class, name).is_some()) {
            let state = &mut self.stores[store];
            state.read_values(&carriers(&state.document, Some(parent)))?;
            holder = world_place(&state.document, Some(parent));
        }
        let mut refused = Vec::new();
        let NewInstanceValues {
            properties,
            attributes,
            attribute_types,
            given_source,
        } = prepare_new_instance_values(&item.class, holder, props, item.attrs, &mut refused)?;
        refused.iter().for_each(|error| self.refuse(error));
        let references = (properties.iter())
            .filter(|(_, value)| !WrittenReferences::of(value).is_empty())
            .map(|(name, _)| name.clone())
            .collect::<Vec<_>>();
        let state = &mut self.stores[store];
        let row = state.add(AddInstanceSpec {
            settings_id: item.id,
            name: item.name,
            class_name: item.class,
            parent_index: Some(parent),
            properties,
            attributes,
        })?;
        let id = state.id(row);
        if let Some(source) = given_source {
            state.sources.insert(id.clone(), source.into_bytes());
        }
        let op = self.running();
        if script {
            self.stores[store].created_by.insert(id.clone(), op);
        }
        let at = (store, row);
        if is_unseated_joint(&self.stores[store].document.instances[row]) {
            self.new_joints.push(at);
        }
        for property in references {
            self.complete_reference(PendingReference { at, property, op }, false);
        }
        let mut receipt = Receipt::new(if item.upsert { "upsert" } else { "add" }, at);
        receipt.fields.insert("id".to_string(), json!(id));
        if item.upsert {
            let created = json!("created");
            receipt.fields.insert("action".to_string(), created);
        }
        if !attribute_types.is_empty() {
            let types = Value::Object(attribute_types);
            receipt.fields.insert("attributeTypes".to_string(), types);
        }
        receipt.script_file = script;
        self.record(item.reference, receipt);
        Ok(())
    }

    /// An op that adds an instance the store has: an upsert, or an add whose
    /// script another tool made already.
    fn add_to_existing(
        &mut self,
        op: &'static str,
        at: Place,
        props: Map<String, Value>,
        attrs: Map<String, Value>,
        source: Option<String>,
        reference: Option<String>,
    ) -> Result<()> {
        let mut receipt = Receipt::new(op, at);
        if !props.is_empty() || !attrs.is_empty() {
            receipt.fields = self.set_values(at, props, attrs)?;
        }
        let state = &mut self.stores[at.0];
        receipt.script_file = source.is_some();
        if let Some(source) = source {
            state.set_source(at.1, source)?;
        }
        let adopted = (op == "add").then(|| state.before_file(at.1)).flatten();
        let fields = [
            ("sourcePath", adopted.map(|path| json!(path))),
            ("adoptedSource", adopted.map(|_| json!(true))),
            ("action", (op == "upsert").then(|| json!("updated"))),
        ];
        if op == "add" {
            state.touch(at.1);
        }
        state.touched |= !receipt.fields.is_empty() || receipt.script_file;
        receipt
            .fields
            .insert("id".to_string(), json!(state.id(at.1)));
        for (name, value) in fields {
            (receipt.fields).extend(value.map(|value| (name.to_string(), value)));
        }
        self.record(reference, receipt);
        Ok(())
    }

    /// The parent of an upsert of `class_name`. What its path lacks is added and
    /// told: a ScreenGui in StarterGui, which shows nothing in a Folder, and
    /// folders elsewhere.
    fn resolve_or_create_parent(
        &mut self,
        raw: &str,
        service: Option<&str>,
        class_name: &str,
    ) -> Result<Option<Place>> {
        let (raw, service) = in_mapped_store(self.mapped, raw, service);
        let (raw, service) = (&*raw, service.as_deref());
        let Some((store, found)) = self.find(raw, service, "parent", true)? else {
            return Ok(None);
        };
        if let Located::At(row) = found {
            return Ok(Some((store, row)));
        }
        self.note_missing_parent(store, raw);
        let raw = raw.trim();
        let (from, path) = match self.op_target(raw) {
            Some((Some((_, row)), path)) => (row, Route::Text(path.unwrap_or_default())),
            _ => {
                let state = &self.stores[store];
                let path = Route::of(raw);
                let below = path.below(&state.service).flatten();
                (state.root()?, below.unwrap_or(path))
            }
        };
        let state = &mut self.stores[store];
        let (mut row, mut lacking) = (from, None);
        for (kept, rest) in path.shortened() {
            if let Located::At(found) = state.index.below(&state.document, from, &kept, raw)? {
                (row, lacking) = (found, Some(rest));
                break;
            }
        }
        let holds_gui = rbx_reflection_database::get().is_ok_and(|database| {
            rbx_reflection_class_is_a(database, class_name, "LayerCollector")
        });
        for name in lacking.unwrap_or(path).names() {
            let name = match split_number(&name) {
                Some((_, 2..)) => bail!(
                    "No matching instance path: {raw}; an upsert adds the parents its path lacks, but none with a number"
                ),
                Some((name, _)) => name.to_string(),
                None => name,
            };
            state.check_links(row, false)?;
            let class = match state.document.instances[row].class_name.as_str() {
                "StarterGui" if !holds_gui => "ScreenGui",
                parent => container_class(parent, &name),
            };
            row = state.add(AddInstanceSpec::new(
                None,
                name,
                class.to_string(),
                Some(row),
            ))?;
            let mut receipt = Receipt::new("parent", (store, row));
            let created = [("action", "created"), ("class", class)];
            let created = created.map(|(key, value)| (key.to_string(), json!(value)));
            receipt.fields.extend(created);
            self.receipts.push(receipt);
        }
        Ok(Some((store, row)))
    }

    /// What a set changes. A line of a tree without a class makes the screen
    /// it names where the place has none, as a line below it would.
    fn resolve_set(&mut self, op: &BatchSetOp) -> Result<Option<Place>> {
        let (path, service) = (op.path.as_str(), op.service.as_deref());
        let is_line = (op.reference.as_deref()).is_some_and(|of| of.starts_with(tree::LINE));
        let missing = match self.resolve(path, service, "path", false) {
            Err(missing) if is_line => missing,
            found => return found,
        };
        let Ok(Some((store, Located::Missing))) = self.find(path, service, "path", false) else {
            return Err(missing);
        };
        let state = &self.stores[store];
        let of_a_screen = |name: &String| ClassProperty::of("ScreenGui", name).name.is_some();
        if state.service == "StarterGui"
            && !op.props.is_empty()
            && op.props.keys().all(of_a_screen)
            && Target::path(path).is_unlike_any(&state.document)
        {
            return self.resolve_or_create_parent(path, service, "");
        }
        let name = path.rsplit(SEPARATORS).next().unwrap_or(path);
        Err(anyhow!(
            "{missing:#}; a new one needs its class: `{name} CLASS`"
        ))
    }

    fn set(&mut self, op: BatchSetOp) -> Result<()> {
        let Some(at) = self.resolve_set(&op)? else {
            return Ok(());
        };
        let mut props = op.props;
        let source = given_source(op.source, op.source_file.as_deref(), &mut props)?;
        with_tags(&mut props, op.tags)?;
        props.extend(op.class.map(|class| (CLASS_NAME.to_string(), json!(class))));
        if props.is_empty() && op.attrs.is_empty() && source.is_none() {
            bail!("set needs props, class, attrs, tags, source or sourceFile");
        }
        let mut receipt = Receipt::new("set", at);
        receipt.fields = self.set_values(at, props, op.attrs)?;
        receipt.script_file = source.is_some();
        let state = &mut self.stores[at.0];
        if let Some(source) = source {
            state.set_source(at.1, source)?;
        }
        state.touched = true;
        self.record(None, receipt);
        Ok(())
    }

    fn clone_instance(&mut self, op: BatchCloneOp) -> Result<()> {
        self.check_new_ref(op.reference.as_deref())?;
        let service = op.service.as_deref();
        let Some((store, original)) = self.resolve(&op.path, service, "path", false)? else {
            return Ok(());
        };
        let Some(beside) = self.stores[store].document.instances[original].parent_index else {
            let state = &self.stores[store];
            reject_mapped_root(&state.document, &state.settings_file, original)?;
            bail!("Service roots cannot be copied");
        };
        let parent = match op.parent.as_deref() {
            Some(raw) => self.resolve_parent(raw, service)?,
            None => Some((store, beside)),
        };
        let Some((copied_to, parent)) = parent else {
            return Ok(());
        };
        let mut props = op.props;
        let source = given_source(None, None, &mut props)?;
        with_tags(&mut props, op.tags)?;
        self.stores[copied_to].check_links(parent, false)?;
        let state = &mut self.stores[store];
        let class_name = &state.document.instances[original].class_name;
        let name = name_without_file_ending(class_name, op.name, &state.service_dir)?;
        let subtree = state.index.subtree(original);
        state.read_values(&subtree)?;
        // A copy takes the references inside its original along to the
        // copies, so they are completed as far as they can be first.
        self.complete_references(Some((store, &subtree.into_iter().collect())));
        let op_position = self.running();
        let state = &mut self.stores[store];
        let (from, held_at) = (state.place(original), state.held(store, original));
        let (state, across) = match self.stores.get_disjoint_mut([store, copied_to]) {
            Ok([original, copied_to]) => (copied_to, Some(original)),
            Err(_) => (&mut self.stores[store], None),
        };
        let (service, held) = match across {
            Some(original) => (
                original.service.clone(),
                Some((&original.document, &mut original.index)),
            ),
            None => (state.service.clone(), None),
        };
        let cloned = clone_store_subtree(
            (&mut state.document, &mut state.index),
            (&service, held),
            (original, parent),
            Some(&name),
        )?;
        for &(old, new) in &cloned.copies {
            self.stores[copied_to].touch(new);
            let state = &self.stores[store];
            let held = state.held(store, old);
            if let Some(held) = held.or_else(|| state.copies.get(&state.id(old)).copied()) {
                let copied_to = &mut self.stores[copied_to];
                copied_to.copies.insert(copied_to.id(new), held);
            }
            let state = &self.stores[store];
            if script_file_names(&state.document.instances[old].class_name).is_none() {
                continue;
            }
            let source = state.current_source(old)?;
            let origin = match state.copied_from.get(&state.id(old)) {
                Some(origin) => origin.clone(),
                None => state.before_file(old).map(Path::to_path_buf),
            };
            let state = &mut self.stores[copied_to];
            let new_id = state.id(new);
            (state.sources).extend(source.map(|source| (new_id.clone(), source)));
            state.copied_from.insert(new_id.clone(), origin);
            state.created_by.insert(new_id, op_position);
        }
        let copies = cloned.copies.into_iter().collect::<HashMap<_, _>>();
        let copied = (self.pending.iter())
            .filter(|pending| pending.at.0 == store)
            .filter_map(|pending| {
                Some(PendingReference {
                    at: (copied_to, *copies.get(&pending.at.1)?),
                    property: pending.property.clone(),
                    op: op_position,
                })
            })
            .collect::<Vec<_>>();
        self.pending.extend(copied);
        let at = (copied_to, cloned.root_index);
        let mut receipt = Receipt::new("clone", at);
        if !props.is_empty() || !op.attrs.is_empty() {
            receipt.fields = self.set_values(at, props, op.attrs)?;
        }
        let state = &mut self.stores[copied_to];
        if let Some(source) = source {
            state.set_source(at.1, source)?;
        }
        receipt.from = Some(from);
        receipt.held = held_at;
        receipt.script_file = is_lua_source_class(&state.document.instances[at.1].class_name);
        let id = json!(state.id(at.1));
        receipt.fields.insert("id".to_string(), id);
        self.record(op.reference, receipt);
        Ok(())
    }

    fn rename(&mut self, op: BatchRenameOp) -> Result<()> {
        let Some(at) = self.resolve(&op.path, op.service.as_deref(), "path", false)? else {
            return Ok(());
        };
        let mut receipt = Receipt::new("rename", at);
        let state = &mut self.stores[at.0];
        let class_name = &state.document.instances[at.1].class_name;
        let name = name_without_file_ending(class_name, op.name, &state.service_dir)?;
        receipt.from = Some(state.change_metadata(at.1, "Name", Value::String(name), None)?);
        receipt.held = state.held(at.0, at.1);
        self.record(None, receipt);
        Ok(())
    }

    fn move_instance(&mut self, op: BatchMoveOp) -> Result<()> {
        let service = op.service.as_deref();
        let at = self.resolve(&op.path, service, "path", false)?;
        let to = match &op.into {
            Some(store) => self.resolve(&op.parent, Some(store), "parent", false),
            None => self.resolve_parent(&op.parent, service),
        }?;
        let (Some(at), Some(parent)) = (at, to) else {
            return Ok(());
        };
        self.stores[parent.0].check_links(parent.1, false)?;
        let state = &mut self.stores[at.0];
        let held = state.held(at.0, at.1);
        let (at, from) = if parent.0 == at.0 {
            let parent = parent.1;
            let from = state.change_metadata(at.1, "Parent", json!(parent), Some(parent))?;
            (at, from)
        } else {
            self.cross(at, parent)?
        };
        let mut receipt = Receipt::new("move", at);
        receipt.from = Some(from);
        receipt.held = held;
        self.record(None, receipt);
        Ok(())
    }

    /// Moves the instance at `at`, with what is below it, to `parent` in
    /// another store. Returns where it is now and where it stood.
    fn cross(&mut self, at: Place, parent: Place) -> Result<(Place, EditorInstancePath)> {
        let _span = crate::app::profile::span("batch instances crossed");
        let op = self.running();
        let Ok([state, target]) = self.stores.get_disjoint_mut([at.0, parent.0]) else {
            bail!("The parent is in the same store");
        };
        let instance = &state.document.instances[at.1];
        if instance.parent_index.is_none() {
            bail!("Service roots cannot be moved");
        }
        if is_protected_engine_container(&state.document, at.1) {
            bail!("{} cannot be moved", instance.name);
        }
        state.check_movable(at.1)?;
        let subtree = state.index.subtree(at.1);
        reject_package_link_subtree_mutation(&state.document, &subtree, "moved between services")?;
        let from = state.place(at.1);
        state.name_leaving(&subtree)?;
        let ids = subtree.iter().map(|row| state.id(*row));
        let ids = ids.collect::<HashSet<_>>();
        let mut rows = HashMap::with_capacity(subtree.len());
        for &row in &subtree {
            if self.script_files != ScriptFiles::TakenIn {
                state.source_paths_before[row] = None;
            }
            let source = match script_file_names(&state.document.instances[row].class_name) {
                Some(_) => state.current_source(row)?,
                None => None,
            };
            let file = state.before_file(row).map(Path::to_path_buf);
            let instance = &mut state.document.instances[row];
            let old = instance.settings_id.as_str();
            let id = match target.index.id(&target.document, old) {
                Some(_) => loop {
                    let id = target.index.fresh_id(&target.document);
                    if !ids.contains(&id) {
                        break id;
                    }
                },
                None => old.to_string(),
            };
            let mut moved = SettingsBytecodeInstance::new(
                id.clone(),
                instance.name.clone(),
                instance.class_name.clone(),
                match row == at.1 {
                    true => Some(parent.1),
                    false => instance
                        .parent_index
                        .and_then(|parent| rows.get(&parent).copied()),
                },
            );
            moved.properties = std::mem::take(&mut instance.properties);
            moved.attributes = std::mem::take(&mut instance.attributes);
            let now = target.document.instances.len();
            target.document.instances.push(moved);
            target.index.added(&target.document);
            state.edits.give(old, &mut target.edits, &id);
            if let Some(held) = state.copies.remove(old) {
                target.copies.insert(id.clone(), held);
            }
            if let Some(source) = source {
                let origin = state.copied_from.get(old).cloned();
                (target.copied_from).insert(id.clone(), origin.unwrap_or(file));
                (target.created_by).insert(id.clone(), op);
                target.sources.insert(id, source);
            }
            match state.held(at.0, row) {
                Some(held) => _ = target.came.insert(now, held),
                None => target.touch(now),
            }
            state.came.remove(&row);
            state.crossed.insert(row, (parent.0, now));
            rows.insert(row, now);
        }
        state.index.remove(&subtree);
        let now = rows[&at.1];
        target.moved.insert(now);
        target.note_edit(now, "Parent");
        for store in [state, target] {
            store.restructured = true;
            store.touched = true;
        }
        let follow = |place: &mut Place| {
            if place.0 == at.0
                && let Some(row) = rows.get(&place.1)
            {
                *place = (parent.0, *row);
            }
        };
        self.refs.values_mut().flatten().for_each(follow);
        self.receipts
            .iter_mut()
            .for_each(|receipt| follow(&mut receipt.at));
        self.pending
            .iter_mut()
            .for_each(|pending| follow(&mut pending.at));
        Ok(((parent.0, now), from))
    }

    fn remove(&mut self, op: BatchRemoveOp) -> Result<()> {
        let Some(at) = self.resolve(&op.path, op.service.as_deref(), "path", false)? else {
            return Ok(());
        };
        let state = &mut self.stores[at.0];
        let instance = &state.document.instances[at.1];
        reject_mapped_root(&state.document, &state.settings_file, at.1)?;
        if instance.parent_index.is_none() {
            bail!("Refusing to remove root instance");
        }
        if is_protected_engine_container(&state.document, at.1) {
            bail!("{} cannot be removed", instance.name);
        }
        state.check_links(at.1, true)?;
        let subtree = state.index.subtree(at.1);
        reject_package_link_subtree_mutation(&state.document, &subtree, "removed")?;
        let mut receipt = Receipt::new("remove", at);
        receipt.path = Some(state.place(at.1));
        let removed = json!(subtree.len());
        receipt.fields.insert("removed".to_string(), removed);
        let standing = match self.script_files {
            ScriptFiles::Moved(_, standing) if !standing.is_empty() => {
                let ids = subtree.iter().map(|row| (*row, state.id(*row)));
                let stands = |(row, id)| Some((row, standing.get(&id)?.clone(), id));
                ids.filter_map(stands).collect::<Vec<_>>()
            }
            _ => Vec::new(),
        };
        if !standing.is_empty() {
            state.name_leaving(&subtree)?;
        }
        state.index.remove(&subtree);
        state.restructured = true;
        state.touched = true;
        self.record(None, receipt);
        for (row, store, id) in standing {
            let store = self.load(store, "", false)?;
            let there = &mut self.stores[store];
            if let Some(now) = there.index.id(&there.document, &id) {
                self.stores[at.0].crossed.insert(row, (store, now));
            }
        }
        Ok(())
    }

    fn check_new_ref(&self, reference: Option<&str>) -> Result<()> {
        let Some(reference) = reference else {
            return Ok(());
        };
        if reference.is_empty() || reference.starts_with('#') {
            bail!("ref must be a non-empty name without a leading #");
        }
        if self.refs.contains_key(reference) {
            bail!("ref #{reference} is already used by an earlier op");
        }
        Ok(())
    }

    fn record(&mut self, reference: Option<String>, mut receipt: Receipt) {
        if let Some(reference) = reference {
            if reference.starts_with(tree::LINE) {
                self.lines.insert(receipt.at);
            } else {
                let named = json!(reference);
                receipt.fields.insert("ref".to_string(), named);
            }
            self.refs.insert(reference, Some(receipt.at));
        }
        self.receipts.push(receipt);
    }

    /// The instance of the op whose `ref` a path starts with, and the path
    /// below it: `#lamp.Bulb` is the Bulb in the instance of `"ref":"lamp"`.
    fn op_target<'p>(&self, path: &'p str) -> Option<(Option<Place>, Option<&'p str>)> {
        let path = path.strip_prefix('#')?;
        let ends = path.rmatch_indices(SEPARATORS);
        let ends = ends.map(|(at, _)| (&path[..at], Some(&path[at + 1..])));
        std::iter::once((path, None))
            .chain(ends)
            .find_map(|(reference, below)| Some((*self.refs.get(reference)?, below)))
    }

    /// The instance `raw` names: `#ref` for that of an earlier op or
    /// `#ref.Child` below it, a bare service name for the store root, or a
    /// dotted path from the service (a settings id or unique name with
    /// `service`). None where an op that is refused would have made it.
    fn resolve(
        &mut self,
        raw: &str,
        service: Option<&str>,
        role: &str,
        create: bool,
    ) -> Result<Option<Place>> {
        let (raw, service) = in_mapped_store(self.mapped, raw, service);
        let (raw, service) = (&*raw, service.as_deref());
        let Some((store, found)) = self.find(raw, service, role, create)? else {
            return Ok(None);
        };
        match found {
            Located::At(row) => return Ok(Some((store, row))),
            Located::Removed => bail!(
                "{role} {raw} was removed by an earlier op; the paths of a batch mean the place before it"
            ),
            Located::Missing => {}
        }
        if role == "parent" || stands_in_every_place(&self.stores[store].service, raw) {
            self.note_missing_parent(store, raw);
        }
        if self.refusals.is_full() {
            bail!("No matching instance path: {raw}");
        }
        let of_op = self.op_target(raw);
        let state = &mut self.stores[store];
        let place = of_op.and_then(|(place, below)| {
            let of_op = state.index.path(&state.document, place?.1);
            let of_op = compact_path_string(&of_op.path_segments, Some(&of_op.path_ordinals))?;
            Some(format!("{of_op}.{}", below?))
        });
        let place = Target::path(place.as_deref().unwrap_or(raw));
        if role == "parent" && (place.new_place(&state.document, &state.settings_file)).is_some() {
            return self.resolve_or_create_parent(raw, service, "");
        }
        let missing = place.missing(&state.document, &state.settings_file);
        Err(match role {
            "parent" => place.with_creation(&state.document, &state.settings_file, missing),
            _ => missing,
        })
    }

    /// `resolve` for the parent of a copy or a move, which may start with
    /// another service than the op's.
    fn resolve_parent(&mut self, raw: &str, service: Option<&str>) -> Result<Option<Place>> {
        let other = leading_service(raw.trim(), is_service)
            .filter(|other| service.is_some_and(|own| own != *other));
        let Some(other) = other else {
            return self.resolve(raw, service, "parent", false);
        };
        if !raw.trim().starts_with("game.")
            && let Ok(Some((_, Located::At(_)))) = self.find(raw, service, "parent", false)
        {
            let own = service.unwrap_or_default();
            bail!(
                "parent {raw} is in {own} and {other} is a service too; give {own}.{raw} or game.{raw}"
            );
        }
        self.resolve(raw, None, "parent", false)
    }

    fn note_missing_parent(&mut self, store: usize, raw: &str) {
        let raw = raw.trim();
        if !raw.starts_with('#') {
            let settings_file = self.stores[store].settings_file.clone();
            (self.missing_parents).insert((settings_file, raw.to_string()));
        }
    }

    fn find(
        &mut self,
        raw: &str,
        service: Option<&str>,
        role: &str,
        create: bool,
    ) -> Result<Option<(usize, Located)>> {
        let (raw, service) = in_mapped_store(self.mapped, raw, service);
        let (raw, service) = (&*raw, service.as_deref());
        if raw.starts_with('#') {
            let (place, below) = (self.op_target(raw))
                .with_context(|| format!("{role} {raw} does not name an earlier op"))?;
            let Some((store, row)) = place else {
                return Ok(None);
            };
            let state = &mut self.stores[store];
            if let Some(service) = service
                && service != state.service
                && self.services.get(service) != Some(&store)
                && crate::project::storage::service_of_store(&state.settings_file).as_deref()
                    != Some(service)
            {
                bail!("{role} {raw} lives in {}, not {service}", state.service);
            }
            let removed = state.index.is_removed(row);
            let found = match below {
                Some(path) => (state.index).below(&state.document, row, &Route::Text(path), raw)?,
                None if removed => Located::Removed,
                None => Located::At(row),
            };
            if removed && !matches!(found, Located::At(_)) {
                bail!("{role} {raw} was removed by an earlier op");
            }
            return Ok(Some((store, found)));
        }
        let service = match named_service(raw, service) {
            Some(service) => service,
            None if raw.contains(':') => {
                bail!("{role} {raw} is a settings id; add \"service\" to say which store it is in")
            }
            None => bail!("{role} {raw:?} names no service"),
        };
        let store = match self.services.get(&service) {
            Some(store) => *store,
            None => {
                let (settings_file, service_hint) = (self.resolve_store)(&service)?;
                let create = create || stands_in_every_place(&service, raw);
                if !create && !settings_file.exists() && check_service(&service).is_ok() {
                    let document = new_store_document(&settings_file, &service)?;
                    return Err(Target::path(raw).missing(&document, &settings_file));
                }
                let store = self.load(settings_file, &service_hint, create)?;
                self.services.insert(service.clone(), store);
                store
            }
        };
        let state = &mut self.stores[store];
        let found = state.index.target(&state.document, raw)?;
        Ok(Some((store, found)))
    }

    fn load(&mut self, settings_file: PathBuf, service_hint: &str, create: bool) -> Result<usize> {
        self.load_read(settings_file, service_hint, create, None)
    }

    /// `load` for a store whose file the caller may have read already.
    fn load_read(
        &mut self,
        settings_file: PathBuf,
        service_hint: &str,
        create: bool,
        read: Option<(SettingsBytecode, RetainedPropertyColumns)>,
    ) -> Result<usize> {
        let locked = self.locks.store_key(&settings_file);
        if let Some(position) = locked.and_then(|key| self.positions.get(key)) {
            return Ok(*position);
        }
        if !create && !settings_file.exists() {
            return Err(missing_service_store_error(&settings_file));
        }
        let Some(key) = locked.cloned() else {
            bail!(
                "{} was not locked before the batch ran",
                settings_file.display()
            );
        };
        let _span = crate::app::profile::span("batch store load");
        let whole = |document| (document, RetainedPropertyColumns::default());
        let (document, stored) = match read {
            Some(read) => read,
            None if is_gone(&settings_file) => {
                whole(new_store_document(&settings_file, service_hint)?)
            }
            None if crate::settings::bytecode::blocks::damaged(&settings_file) => {
                whole(read_decoded_store(&settings_file)?)
            }
            None => read_store_for_structure(&settings_file, self.script_files)?,
        };
        let service = bytecode_service_name(&document, &settings_file, service_hint);
        let service_dir = crate::project::storage::source_directory(&settings_file);
        let source_paths_before =
            build_editor_source_paths_by_index(&document, &service, &service_dir);
        let store_key = crate::project::storage::store_key(&settings_file);
        self.stores.push(StoreState {
            settings_file,
            key: store_key.unwrap_or_else(|| service.clone()),
            service,
            service_dir,
            override_packages: self.override_packages,
            links: None,
            before: document.copied(),
            index: StoreIndex::new(&document),
            document,
            stored,
            read: HashSet::new(),
            source_paths_before,
            sources: HashMap::new(),
            copied_from: HashMap::new(),
            copies: HashMap::new(),
            created_by: HashMap::new(),
            pushed: Vec::new(),
            came: HashMap::new(),
            crossed: HashMap::new(),
            positions: None,
            edits: Edits::new(self.push),
            moved: HashSet::new(),
            restructured: false,
            touched: false,
        });
        self.positions.insert(key, self.stores.len() - 1);
        Ok(self.stores.len() - 1)
    }

    /// The files of the stores the batch has not read yet, of the project that
    /// keeps its script files under `source_root`.
    fn unread_stores(&self, source_root: &Path) -> Result<Vec<PathBuf>> {
        let unread = |path: &PathBuf| {
            let locked = self.locks.store_key(path);
            path.is_file() && !locked.is_some_and(|key| self.positions.contains_key(key))
        };
        let stores = crate::project::storage::stores_beside(source_root)?;
        Ok(stores.into_iter().filter(unread).collect())
    }

    /// The paths the removed instances had before the batch, one for each
    /// removed subtree.
    fn removed_paths(&self) -> Vec<Vec<String>> {
        let mut paths = Vec::new();
        for store in self.stores.iter().filter(|store| store.restructured) {
            let before = &store.before.instances;
            let gone = |row: usize| store.index.is_removed(row);
            let roots = (0..before.len())
                .filter(|&row| {
                    gone(row) && before[row].parent_index.is_none_or(|parent| !gone(parent))
                })
                .collect::<Vec<_>>();
            paths.extend(
                build_editor_instance_paths_for_indices(&store.before, &store.service, &roots)
                    .into_values()
                    .map(|path| path.path_segments),
            );
        }
        paths
    }

    /// Completes a reference an op wrote, against the stores as the ops so far
    /// leave them. One that names nothing yet waits for the `last` op, and is
    /// then refused under the op that wrote it.
    fn complete_reference(&mut self, pending: PendingReference, last: bool) {
        let (store, row) = pending.at;
        let state = &self.stores[store];
        let properties = &state.document.instances[row].properties;
        let Some(mut value) = properties.get(&pending.property).cloned() else {
            return;
        };
        if state.index.is_removed(row) {
            return;
        }
        let holder = Holder {
            row,
            property: &pending.property,
            early: !last,
        };
        let refused = match qualify(
            &mut value,
            &mut BatchReferences {
                placed: PlacedStores::beside(&self.stores[store].settings_file),
                batch: self,
                store,
            },
            holder,
        ) {
            Ok(Some(_)) if !last => {
                self.pending.push(pending);
                return;
            }
            qualified => qualified.and_then(Unresolved::check),
        };
        if let Err(error) = refused {
            (self.refusals).add(pending.op, &self.labels[pending.op], &error);
        }
        self.stores[store].document.instances[row]
            .properties
            .insert(pending.property, value);
    }

    /// Completes the references that named nothing when their op ran: those
    /// of the instances `copied` of a store as far as they name something by
    /// now, or without it all of them.
    fn complete_references(&mut self, copied: Option<(usize, &HashSet<usize>)>) {
        for pending in std::mem::take(&mut self.pending) {
            let (store, row) = pending.at;
            if copied.is_some_and(|(of, rows)| of != store || !rows.contains(&row)) {
                self.pending.push(pending);
                continue;
            }
            self.complete_reference(pending, copied.is_none());
        }
    }

    /// Sets `props` as `rbx bs` does and `attrs` as attributes; Name and Parent
    /// change only through rename and move ops. Each value that is refused is
    /// noted.
    fn set_values(
        &mut self,
        at: Place,
        props: Map<String, Value>,
        attrs: Map<String, Value>,
    ) -> Result<Map<String, Value>> {
        let state = &mut self.stores[at.0];
        reject_owned_instance(&state.document, at.1)?;
        state.check_links(at.1, false)?;
        state.read_values(&[at.1])?;
        let mut fields = Map::new();
        let mut types = Map::new();
        let mut names = [Vec::new(), Vec::new()];
        let (class, props): (Vec<_>, Vec<_>) =
            (props.into_iter()).partition(|(name, _)| is_class(name));
        let given = (class.into_iter().chain(props))
            .map(|given| (given, PropertyScope::Auto))
            .chain((attrs.into_iter()).map(|given| (given, PropertyScope::Attribute)));
        for ((name, value), scope) in given {
            let scope = match self.set_value(at, &name, value, scope) {
                Ok(Assigned::Moved { parts, .. }) => {
                    fields.insert("moved".to_string(), json!(parts));
                    scope
                }
                Ok(Assigned::Value {
                    stored,
                    scope,
                    guessed,
                    ..
                }) => {
                    types.extend(guessed.map(|kind| (stored, json!(kind))));
                    scope
                }
                Err(error) => {
                    self.refuse(&error);
                    continue;
                }
            };
            let (name, _) = split_sign(name.strip_prefix('@').unwrap_or(&name));
            names[usize::from(scope == PropertyScope::Attribute)].push(name.to_string());
        }
        for (key, names) in ["props", "attrs"].into_iter().zip(names) {
            if !names.is_empty() {
                fields.insert(key.to_string(), json!(names));
            }
        }
        if !types.is_empty() {
            fields.insert("attributeTypes".to_string(), Value::Object(types));
        }
        Ok(fields)
    }

    /// Sets one property or attribute, or the place of a Model or a Folder.
    fn set_value(
        &mut self,
        at: Place,
        name: &str,
        value: Value,
        scope: PropertyScope,
    ) -> Result<Assigned> {
        for (fixed, how) in [
            ("Name", "Name changes through a rename op"),
            ("Parent", "Parent changes through a move op"),
        ] {
            if scope == PropertyScope::Auto && name.eq_ignore_ascii_case(fixed) {
                bail!(how);
            }
        }
        let state = &mut self.stores[at.0];
        let rows = match places(&state.document.instances[at.1], name, scope) {
            true => {
                state.check_links(at.1, true)?;
                let rows = state.index.subtree(at.1);
                state.read_values(&rows)?;
                rows
            }
            false => vec![at.1],
        };
        if place_in_world(&state.document.instances[at.1].class_name, name).is_some() {
            state.read_values(&carriers(&state.document, Some(at.1)))?;
        }
        let mut assigned = assign(&mut state.document, &rows, name, value, scope)?;
        match &mut assigned {
            Assigned::Moved {
                place, pivot, rows, ..
            } => {
                rows.retain(|row| state.is_held(*row));
                (state.edits).note_place(&state.document, at.1, (place, pivot), rows);
            }
            Assigned::Value {
                named,
                stored,
                live,
                value,
                scope,
                others,
                ..
            } => {
                if let Some(links) = &state.links {
                    (links.file_values).reject(&state.document, at.1, [named, stored], *scope)?;
                }
                let value = value.take();
                let is_reference = !WrittenReferences::of(&value).is_empty();
                let document = &mut state.document;
                instance_api::set_instance_property(document, at.1, stored, value, *scope)?;
                if state.is_held(at.1) {
                    let id = &state.document.instances[at.1].settings_id;
                    let others = std::mem::take(others);
                    (state.edits).note_value(id, (stored, live), others, *scope);
                }
                if is_reference {
                    let property = stored.clone();
                    let op = self.running();
                    self.complete_reference(PendingReference { at, property, op }, false);
                }
            }
        }
        Ok(assigned)
    }

    /// References to a renamed, moved or removed instance carry its path,
    /// wherever they are, so the instances of the project that hold one take
    /// their values, for `update_references`. A rename or a move can change
    /// any path below it, so every store is read; removals alone concern only
    /// the stores that hold a removed path.
    fn read_references(&mut self) -> Result<()> {
        let _span = crate::app::profile::span("batch references read");
        let mut names = HashSet::new();
        let mut source_roots = BTreeSet::new();
        for store in &mut self.stores {
            if !store.restructured {
                continue;
            }
            store.moved = (store.moved.iter())
                .flat_map(|row| store.index.subtree(*row))
                .chain(store.crossed.keys().copied())
                .collect();
            let moved = store.moved.iter().copied().collect::<Vec<_>>();
            let file = (store.settings_file.as_path(), store.service.as_str());
            names.extend(names_of_moved(file, &store.document, &moved));
            source_roots.extend(crate::project::storage::source_root_of(
                &store.settings_file,
            ));
        }
        let only_removed = self.stores.iter().all(|store| store.moved.is_empty());
        let removed = match only_removed {
            true => self.removed_paths(),
            false => Vec::new(),
        };
        if only_removed && removed.is_empty() {
            source_roots.clear();
        }
        let unread = (source_roots.iter())
            .map(|source_root| self.unread_stores(source_root))
            .collect::<Result<Vec<_>>>()?;
        let stores = &mut self.stores;
        let (own, referring) = std::thread::scope(|scope| {
            let own = scope.spawn(crate::studio::bridge::for_request(|| {
                stores.par_iter_mut().try_for_each(|store| {
                    if store.restructured {
                        store.read_values(&[store.root()?])?;
                    }
                    materialize_referrers(&mut store.document, &mut store.stored, &names)
                })
            }));
            let referring = (unread.iter())
                .map(|files| read_referring_stores(files.iter(), &names, &removed))
                .collect::<Result<Vec<_>>>();
            (own.join(), referring)
        });
        own.unwrap_or_else(|panic| std::panic::resume_unwind(panic))?;
        for (service, store) in referring?.into_iter().flatten() {
            let read = Some((store.document, store.stored));
            self.load_read(store.file, &service, false, read)?;
        }
        Ok(())
    }

    /// Brings the references up to date with what the batch did.
    fn update_references(&mut self, left: &BTreeMap<String, LeftStore>) {
        let _span = crate::app::profile::span("batch references updated");
        let placed = (self.stores.first()).map(|store| PlacedStores::beside(&store.settings_file));
        let placed = placed.unwrap_or_default();
        let mut documents = BTreeMap::new();
        let mut rows = MovedRows::default();
        let stood = |id: &String| match self.script_files {
            ScriptFiles::Moved(_, standing) => standing.contains_key(id),
            ScriptFiles::TakenIn => false,
        };
        let crossed = left.values().flat_map(|left| &left.crossed);
        for (_, (service, row)) in crossed.filter(|(id, _)| !stood(id)) {
            rows.arrived
                .entry(service.clone())
                .or_default()
                .insert(*row);
        }
        for store in &mut self.stores {
            if !store.moved.is_empty() {
                rows.moved
                    .insert(store.key.clone(), std::mem::take(&mut store.moved));
            }
            let empty = SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances: Vec::new(),
            };
            let document = std::mem::replace(&mut store.document, empty);
            documents.insert(store.key.clone(), document);
        }
        let edited = self
            .stores
            .iter()
            .filter(|store| store.restructured)
            .map(|store| (store.key.clone(), &store.before))
            .collect::<BTreeMap<_, _>>();
        let followed = follow_edits_of_steps(&edited, left, &mut documents, &placed);
        let mut changed = followed.changed;
        changed.extend(canonicalize_settings_references_for_moves(
            &mut documents,
            &rows,
            &placed,
        ));
        for store in &mut self.stores {
            if let Some(document) = documents.remove(&store.key) {
                store.document = document;
            }
            store.touched |= changed.contains(&store.key);
            let Some(cleared) = followed.cleared.get(&store.key) else {
                continue;
            };
            // A push sends a new instance whole.
            let before = store.before.instances.iter();
            let before = before.map(|instance| instance.settings_id.as_str());
            let before = before.collect::<HashSet<_>>();
            for (row, name) in cleared {
                let id = store.document.instances[*row].settings_id.as_str();
                if before.contains(id) || store.came.contains_key(row) {
                    store.edits.note(id, [name.clone()]);
                }
            }
        }
    }

    fn finish(mut self) -> Result<BatchOutcome> {
        self.complete_references(None);
        self.seat_joints()?;
        for receipt in &mut self.receipts {
            let state = &mut self.stores[receipt.at.0];
            if receipt.path.is_none() && state.index.is_removed(receipt.at.1) {
                receipt.path = Some(state.place(receipt.at.1));
            }
        }
        let restructured = self.stores.iter().any(|store| store.restructured);
        if restructured {
            self.read_references()?;
        }
        let mut left = self.left_stores();
        for store in self.stores.iter_mut().filter(|_| self.push) {
            store.note_cleared();
        }
        for (position, store) in self.stores.iter_mut().enumerate() {
            if !store.restructured {
                continue;
            }
            let rows = store.settle()?;
            for (now, row) in left.values_mut().flat_map(|left| left.crossed.values_mut()) {
                if *now == store.key
                    && let Some(settled) = rows[*row]
                {
                    *row = settled;
                }
            }
            for receipt in &mut self.receipts {
                if receipt.at.0 == position
                    && let Some(row) = rows[receipt.at.1]
                {
                    receipt.at.1 = row;
                }
            }
        }
        let mut script_files = vec![HashMap::new(); self.stores.len()];
        let mut planned = BTreeMap::new();
        for (position, store) in self.stores.iter().enumerate() {
            if store.touched {
                let _span = crate::app::profile::span("batch store plan");
                let refuse = |op: usize, error: &anyhow::Error| {
                    self.refusals.add(op, &self.labels[op], error);
                };
                let described = (self.script_files, &self.receipts[..]);
                let files = &mut script_files[position];
                let plan = store.plan(&self.stores, described, refuse, files)?;
                planned.insert(position, plan);
            }
        }
        std::mem::take(&mut self.refusals).check()?;
        if restructured {
            self.update_references(&left);
        }
        let mut studio = if self.push {
            self.studio_prep()
        } else {
            StudioPrep::default()
        };
        let mut writes = BTreeMap::new();
        let mut removals = Vec::new();
        let mut changed_paths = Vec::new();
        let mut folders = FolderSpellings::default();
        let written = (self.stores.iter().enumerate()).filter(|(_, store)| store.touched);
        let encoded = (written.clone())
            .map(|(_, store)| (&store.stored, &store.document))
            .collect::<Vec<_>>()
            .into_par_iter()
            .map(|(stored, document)| stored.encode_cutting(document))
            .collect::<Vec<_>>();
        let (mut cut, mut stores) = (Vec::new(), Vec::new());
        for ((position, store), encoded) in written.zip(encoded) {
            let (mut store_writes, store_removals) = planned.remove(&position).unwrap_or_default();
            let (encoded, lost) = encoded?;
            cut.push((position, lost));
            if encoded.len() <= FEW_BYTES {
                stores.push((store.settings_file.clone(), encoded.clone()));
            }
            store_writes.insert(store.settings_file.clone(), encoded);
            let adopted = (script_files[position].values())
                .filter(|(_, adopted)| *adopted)
                .map(|(path, _)| path.as_path())
                .collect::<Vec<_>>();
            let store_folders = FolderSpellings::respell(&store_writes, &store_removals, &adopted);
            changed_paths.extend(store_folders.changed_paths(&store_writes, &store_removals));
            folders.0.extend(store_folders.0);
            writes.extend(store_writes);
            removals.extend(store_removals);
        }
        for (position, lost) in cut {
            let store = &mut self.stores[position];
            store.edits.note_cut(&mut store.document, lost);
        }
        studio.write_files(&folders, writes, &removals)?;
        if let Some(held) = self.locks.held.take() {
            held.release();
        }
        let _span = crate::app::profile::span("batch receipts");
        let mut placed = Vec::new();
        let mut receipts = self.receipt_values(&script_files, &folders, &mut placed);
        let touched = self.stores.iter().filter(|store| store.touched).count();
        let mut result = json!({
            "ok": true,
            "ops": [],
            "stores": touched,
            "changedPaths": changed_paths,
        });
        if receipts.len() < self.receipts.len() || receipts.len() > LISTED {
            result["applied"] = json!(self.receipts.len());
        }
        if receipts.len() > LISTED {
            receipts.sort_by_key(|receipt| done_as_written(receipt).is_some());
            receipts.truncate(LISTED);
            result["truncated"] = json!(true);
        }
        result["ops"] = Value::Array(receipts);
        let pushes = self.pushes();
        let scripts = script_files.into_iter().flat_map(HashMap::into_values);
        let scripts = scripts.map(|(path, _)| path).collect();
        let states = std::mem::take(&mut self.stores);
        rayon::spawn(move || drop(states));
        Ok(BatchOutcome {
            result,
            pushes,
            studio,
            placed,
            scripts,
            stores,
        })
    }

    /// What the ops took out of each store, before it is settled.
    fn left_stores(&self) -> BTreeMap<String, LeftStore> {
        let stores = self.stores.iter().filter(|store| store.restructured);
        let left = stores.map(|store| {
            let new = store.index.removed().into_iter();
            let new = new.filter(|row| *row >= store.before.instances.len());
            let crossed = store.crossed.iter().filter_map(|(row, now)| {
                let mut now = *now;
                while let Some(further) = self.stores[now.0].crossed.get(&now.1) {
                    now = *further;
                }
                let (to, row_now) = (&self.stores[now.0], now.1);
                (!to.index.is_removed(row_now)).then(|| (store.id(*row), (to.key.clone(), row_now)))
            });
            let left = LeftStore {
                short_lived: new.map(|row| store.id(row)).collect(),
                crossed: crossed.collect(),
            };
            (store.key.clone(), left)
        });
        left.collect()
    }

    /// What each op did; the ops that did the same to alike siblings are one
    /// receipt, whose `path` has the numbers of all and whose `count` says how
    /// many they are.
    fn receipt_values(
        &self,
        script_files: &[HashMap<String, (PathBuf, bool)>],
        folders: &FolderSpellings,
        placed: &mut Vec<Placed>,
    ) -> Vec<Value> {
        let mut standing = vec![Vec::new(); self.stores.len()];
        for receipt in self
            .receipts
            .iter()
            .filter(|receipt| receipt.path.is_none())
        {
            standing[receipt.at.0].push(receipt.at.1);
        }
        let standing = (self.stores.iter().zip(&standing))
            .map(|(store, rows)| studio_paths(&store.document, &store.settings_file, rows))
            .collect::<Vec<_>>();
        let held = (self.stores.iter().enumerate()).map(|(position, store)| {
            let held = self.receipts.iter().filter_map(|receipt| receipt.held);
            let held = held.filter(|(store, _)| *store == position);
            let rows = held.map(|(_, row)| row).collect::<Vec<_>>();
            studio_paths(&store.before, &store.settings_file, &rows)
        });
        let held = held.collect::<Vec<_>>();
        let mut fields = Vec::with_capacity(self.receipts.len());
        let mut items = Vec::with_capacity(self.receipts.len());
        for receipt in &self.receipts {
            let (store, row) = receipt.at;
            let (Some(path), mut object) = (
                receipt.path.as_ref().or_else(|| standing[store].get(&row)),
                receipt.fields.clone(),
            ) else {
                continue;
            };
            if receipt.script_file
                && receipt.path.is_none()
                && let Some((source_path, adopted)) =
                    script_files[store].get(&self.stores[store].id(row))
            {
                let source_path = folders.spelled(source_path, true);
                object.insert("sourcePath".to_string(), json!(source_path));
                if *adopted {
                    object.insert("adoptedSource".to_string(), json!(true));
                }
            }
            if receipt.path.is_none()
                && match receipt.op {
                    "rename" | "move" => true,
                    op => op != "set" && path.path_ordinals.last() > Some(&1),
                }
            {
                let held = receipt.held.and_then(|(store, row)| held[store].get(&row));
                placed.push(Placed {
                    from: held.map(|path| path.path_segments.clone()),
                    to: path.path_segments.clone(),
                    copy: receipt.op == "clone",
                });
            }
            object.insert("op".to_string(), json!(receipt.op));
            let mut alike = object.clone();
            for own in ["id", "ref", "moved", "removed"] {
                alike.remove(own);
            }
            let from = receipt.from.as_ref().map(|from| &from.path_segments);
            items.push(((store, Value::Object(alike).to_string(), from), path));
            let stands = receipt.path.is_none().then_some(receipt.at);
            fields.push((object, receipt.from.as_ref(), stands));
        }
        let store_paths = (self.stores.iter())
            .map(|store| StorePaths::of_store(&store.settings_file))
            .collect::<Vec<_>>();
        let shared = |item: usize, level| {
            fields[item].2.is_some_and(|(store, row)| {
                store_paths[store].shares_name(&self.stores[store].document, row, level)
            })
        };
        (listed(&items).into_iter())
            .map(|line| {
                let mut object = fields[line.items[0]].0.clone();
                if line.items.len() > 1 {
                    object.remove("id");
                    object.remove("ref");
                    object.insert("count".to_string(), json!(line.items.len()));
                    for summed in ["moved", "removed"] {
                        let counts = (line.items.iter())
                            .filter_map(|item| fields[*item].0.get(summed)?.as_u64());
                        if let Some(sum) = counts.reduce(|sum, count| sum + count) {
                            object.insert(summed.to_string(), json!(sum));
                        }
                    }
                }
                let from = line.items.iter().filter_map(|item| fields[*item].1);
                let (mut from, _) = listed_paths(from, LISTED, unshared);
                match from.len() {
                    0 => {}
                    1 => _ = object.insert("from".to_string(), from.remove(0)),
                    _ => _ = object.insert("from".to_string(), json!(from)),
                }
                object.insert("path".to_string(), line.path(shared));
                Value::Object(object)
            })
            .collect()
    }

    fn pushes(&mut self) -> Vec<StorePush> {
        let mut pushes = (self.stores.iter_mut())
            .map(|store| {
                let mut seen = HashSet::new();
                let pushed = store.pushed.iter().filter(|row| seen.insert(**row));
                let settings_ids = pushed.map(|row| store.id(*row)).collect();
                let mut edits = std::mem::take(&mut store.edits);
                if store.restructured {
                    let left = store.document.instances.iter();
                    edits.keep(&left.map(|instance| instance.settings_id.as_str()).collect());
                }
                StorePush {
                    service: store.key.replace('/', "."),
                    settings_file: store.settings_file.clone(),
                    settings_ids,
                    edited: edits.split().0,
                    late: Vec::new(),
                    document: std::mem::take(&mut store.document),
                }
            })
            .filter(|push| !push.settings_ids.is_empty() || !push.edited.is_empty())
            .collect::<Vec<_>>();
        pushes.sort_by(|left, right| left.service.cmp(&right.service));
        self.in_order(pushes)
    }

    /// Puts each store after those whose new instances its values refer to:
    /// Studio finds one only once it has it. Of stores that refer to each
    /// other the first gets those values again at the end (`StorePush::late`).
    fn in_order(&self, pushes: Vec<StorePush>) -> Vec<StorePush> {
        let new = pushes.iter().map(|push| {
            let mut stores = self.stores.iter();
            let store = stores.find(|store| store.settings_file == push.settings_file);
            let store = store.filter(|_| pushes.len() > 1 && !push.settings_ids.is_empty())?;
            let instances = &push.document.instances;
            let stood = instance_api::rows_by_id(instances, &store.before.instances);
            let rows = instances.iter().zip(stood).enumerate();
            let rows =
                rows.filter(|(row, (_, was))| was.is_none() && !store.came.contains_key(row));
            let ids = rows.map(|(_, (instance, _))| instance.settings_id.clone());
            Some((store.key.as_str(), ids.collect::<HashSet<_>>()))
        });
        let new = new.collect::<Vec<_>>();
        if new.iter().flatten().all(|(_, ids)| ids.is_empty()) {
            return pushes;
        }
        let placed = PlacedStores::beside(&pushes[0].settings_file);
        let target = |value: &Value| -> Option<usize> {
            let key = placed.store_of(value["pathSegments"].as_array()?)?;
            let id = value["settingsId"].as_str()?;
            new.iter().position(|new| {
                (new.as_ref()).is_some_and(|new| new.0 == key && new.1.contains(id))
            })
        };
        let refers = pushes.iter().enumerate().map(|(at, push)| {
            let values = push.document.instances.iter().flat_map(|instance| {
                let values = instance.properties.iter();
                values.map(move |(name, value)| (&instance.settings_id, name, value))
            });
            let values = values.filter_map(|(id, name, value)| Some((target(value)?, id, name)));
            let values = values.filter(|(target, ..)| *target != at);
            let values = values.map(|(target, id, name)| (target, id.clone(), name.clone()));
            values.collect::<Vec<_>>()
        });
        let refers = refers.collect::<Vec<_>>();
        let mut left = pushes.into_iter().enumerate().collect::<Vec<_>>();
        let mut ordered = Vec::new();
        while !left.is_empty() {
            let is_left = |target: usize| left.iter().any(|(at, _)| *at == target);
            let waits = |at: usize| refers[at].iter().any(|(target, ..)| is_left(*target));
            let next = left.iter().position(|(at, _)| !waits(*at));
            let (at, mut push) = left.remove(next.unwrap_or(0));
            let is_left = |target: usize| left.iter().any(|(at, _)| *at == target);
            let mut late = Edits::new(true);
            for (_, id, name) in refers[at].iter().filter(|(target, ..)| is_left(*target)) {
                late.note(id, [name.clone()]);
            }
            push.late = late.split().0;
            ordered.push(push);
        }
        ordered
    }

    fn studio_prep(&self) -> StudioPrep {
        let stores = self.stores.iter().map(|store| ChangedStore {
            settings_file: &store.settings_file,
            before: &store.before,
            after: &store.document,
            came: Cow::Borrowed(&store.came),
            touched: store.touched,
        });
        StudioPrep::between(&stores.collect::<Vec<_>>())
    }
}

/// The stores of a batch as the references of a value written to one of them
/// are looked up in them.
struct BatchReferences<'b, 'a> {
    batch: &'b mut BatchState<'a>,
    store: usize,
    placed: PlacedStores,
}

impl BatchReferences<'_, '_> {
    fn source_root(&self) -> Option<PathBuf> {
        crate::project::storage::source_root_of(&self.batch.stores[self.store].settings_file)
    }
}

impl ReferenceStores for BatchReferences<'_, '_> {
    fn store(&mut self, service: &str) -> Result<Option<StoreView<'_>>> {
        let held =
            |batch: &BatchState| (batch.stores.iter()).position(|store| store.key == service);
        if held(self.batch).is_none()
            && let Some(path) = (self.placed).store_file(self.source_root().as_deref(), service)
            && path.is_file()
        {
            self.batch.load(path, service, false)?;
        }
        Ok(held(self.batch).map(|store| self.batch.stores[store].view()))
    }

    fn own_store(&mut self) -> StoreView<'_> {
        self.batch.stores[self.store].view()
    }

    fn every_store(&mut self) -> Result<Vec<StoreView<'_>>> {
        if !self.batch.whole_project
            && let Some(source_root) = self.source_root()
        {
            for path in self.batch.unread_stores(&source_root)? {
                let service = crate::project::storage::store_service_name(&path);
                self.batch.load(path, &service.unwrap_or_default(), false)?;
            }
            self.batch.whole_project = true;
        }
        Ok(self.batch.stores.iter_mut().map(StoreState::view).collect())
    }

    fn placed(&self) -> &PlacedStores {
        &self.placed
    }

    fn op_instance(&mut self, names: &[String]) -> Option<Start<'_>> {
        let refs = &self.batch.refs;
        let (used, place) = (1..=names.len()).rev().find_map(|used| {
            let reference = names[..used].join(".");
            Some((used, *refs.get(reference.strip_prefix('#')?)?))
        })?;
        Some(match place {
            Some((store, row)) => Start::At(self.batch.stores[store].view(), row, used),
            None => Start::Refused,
        })
    }
}

impl StoreState {
    fn id(&self, row: usize) -> String {
        self.document.instances[row].settings_id.clone()
    }

    fn view(&mut self) -> StoreView<'_> {
        StoreView {
            service: &self.key,
            document: &self.document,
            index: &mut self.index,
        }
    }

    fn root(&self) -> Result<usize> {
        editor_service_root_index(&self.document, &self.service)
            .with_context(|| format!("The {} store has no root", self.service))
    }

    fn child(&mut self, parent: usize, name: &str, class_name: &str) -> Option<usize> {
        self.free_child(parent, (name, None), class_name, |_| false)
    }

    /// The child `name` that stands below `parent` and is not `taken`: that of
    /// the number, of this class, or the only one, where it is of the same kind
    /// and so takes the class.
    fn free_child(
        &mut self,
        parent: usize,
        (name, number): (&str, Option<usize>),
        class_name: &str,
        taken: impl Fn(usize) -> bool,
    ) -> Option<usize> {
        let mut named = (self.index).named(&self.document, (Some(parent), name), None, false);
        let at = |row: usize| &self.document.instances[row];
        named.retain(|row| {
            at(*row).name == name
                && at(*row).parent_index == Some(parent)
                && !self.index.is_removed(*row)
        });
        if let Some(number) = number {
            named = named.into_iter().skip(number - 1).take(1).collect();
        }
        named.retain(|row| !taken(*row));
        let same = (named.iter()).find(|row| at(**row).class_name == class_name);
        same.copied().or_else(|| match named[..] {
            [row] if becomes(&at(row).class_name, class_name) => Some(row),
            _ => None,
        })
    }

    fn add(&mut self, mut spec: AddInstanceSpec) -> Result<usize> {
        let id = match spec.settings_id.take().filter(|id| !id.is_empty()) {
            None => self.index.fresh_id(&self.document),
            Some(id) => match self.index.id(&self.document, &id) {
                None => id,
                Some(row) if self.index.is_removed(row) => {
                    bail!("settingsId {id} belonged to an instance this batch removed")
                }
                Some(_) => bail!("settingsId already exists: {id}"),
            },
        };
        spec.settings_id = Some(id);
        let added = instance_api::add_instance_where(&mut self.document, spec, |_, _| false)?;
        self.index.added(&self.document);
        self.touch(added.index);
        Ok(added.index)
    }

    /// Refuses an edit of the instance at `row` inside a read-only link, or
    /// with `subtree` also one of an instance that holds one.
    fn check_links(&mut self, row: usize, subtree: bool) -> Result<()> {
        if self.links.is_none() {
            let links = store_link_enforcement(&self.settings_file, self.override_packages)?;
            self.links = Some(links);
        }
        let Some(links) = self.links.as_ref().filter(|links| links.is_active()) else {
            return Ok(());
        };
        let mut path = self.index.path(&self.document, row);
        path.put_below(&crate::project::storage::names_above(&self.settings_file));
        check_link_path(links, &path, subtree)
    }

    /// Where the instance at `row` stands, from the service down.
    fn place(&mut self, row: usize) -> EditorInstancePath {
        let mut path = self.index.path(&self.document, row);
        path.put_below(&crate::project::storage::names_above(&self.settings_file));
        path
    }

    /// The `standing_script` that no op took yet.
    fn standing(
        &self,
        parent: usize,
        named: (&str, &str),
        source: Option<&str>,
    ) -> Result<Option<usize>> {
        let document = (&self.document, &self.source_paths_before[..]);
        let standing = standing_script(&self.settings_file, document, parent, named, source)?;
        Ok(standing.filter(|row| !self.pushed.contains(row) && !self.index.is_removed(*row)))
    }

    fn touch(&mut self, row: usize) {
        self.pushed.push(row);
        self.touched = true;
    }

    /// Whether the store held the instance at `row` before the batch; a push
    /// sends a new one whole.
    fn is_held(&self, row: usize) -> bool {
        self.held(0, row).is_some()
    }

    /// Where the instance at `row` stood before the batch, in this store,
    /// which is at `store`, or in another.
    fn held(&self, store: usize, row: usize) -> Option<Place> {
        let own = (row < self.before.instances.len()).then_some((store, row));
        own.or_else(|| self.came.get(&row).copied())
    }

    /// Notes that an op changed the value `name` of the instance at `row`.
    fn note_edit(&mut self, row: usize, name: &str) {
        if self.is_held(row) {
            let id = &self.document.instances[row].settings_id;
            self.edits.note(id, [name.to_string()]);
        }
    }

    /// Gives the instances at `rows` that the store held before the batch
    /// their stored values, before an op changes or copies them; an instance
    /// an op read already keeps what the ops gave it since.
    fn read_values(&mut self, rows: &[usize]) -> Result<()> {
        let held = self.before.instances.len();
        let mut rows = (rows.iter().copied())
            .filter(|row| *row < held && !self.read.contains(row))
            .collect::<Vec<_>>();
        if rows.is_empty() {
            return Ok(());
        }
        rows.sort_unstable();
        rows.dedup();
        self.stored.materialize(&mut self.document, &rows)?;
        self.read.extend(rows);
        Ok(())
    }

    /// Notes the values the batch read that name an instance it removes from
    /// this store, for Studio to clear them too. Writing the store gives the
    /// others (`encode_cutting`).
    fn note_cleared(&mut self) {
        let held = self.before.instances.len();
        let gone = (self.index.removed().into_iter())
            .filter(|row| *row < held && !self.crossed.contains_key(row))
            .collect::<HashSet<_>>();
        if gone.is_empty() {
            return;
        }
        let holders =
            (0..held).filter(|row| self.stored.holds(*row) && !self.index.is_removed(*row));
        for (id, name) in values_naming(&self.document, holders, &gone) {
            self.edits.note(&id, [name]);
        }
    }

    /// Reads the instances at `subtree`, which a move takes into another
    /// store, and those that refer to them by position. The references by
    /// position between the two and out of the subtree take the paths of
    /// their targets.
    fn name_leaving(&mut self, subtree: &[usize]) -> Result<()> {
        if self.positions.is_none() {
            self.positions = Some(Positions::of(&self.document, &self.stored)?);
        }
        let positions = self.positions.iter_mut();
        let mut rows = positions
            .flat_map(|positions| positions.holders_of(&self.document, subtree))
            .chain(subtree.iter().copied())
            .collect::<Vec<_>>();
        rows.sort_unstable();
        rows.dedup();
        self.read_values(&rows)?;
        let leaving = subtree.iter().copied().collect();
        let above = crate::project::storage::names_above(&self.settings_file);
        let store = (&mut self.document, &mut self.index);
        name_positions(store, rows, &leaving, &above);
        Ok(())
    }

    fn set_source(&mut self, row: usize, source: String) -> Result<()> {
        let class_name = &self.document.instances[row].class_name;
        if script_file_names(class_name).is_none() {
            bail!("{class_name} is not a Lua source container");
        }
        if !self.before_file(row).is_some_and(Path::is_file) {
            self.read_values(&[row])?;
            let script = &mut self.document.instances[row];
            if has_own_text(script) {
                let marker = Value::String(EXTERNAL_SOURCE_MARKER.to_string());
                script.properties.insert("Source".to_string(), marker);
            }
        }
        self.sources.insert(self.id(row), source.into_bytes());
        self.note_edit(row, "Source");
        Ok(())
    }

    /// Refuses to rename or move an instance that has to stay as it is.
    fn check_movable(&mut self, row: usize) -> Result<()> {
        reject_owned_instance(&self.document, row)?;
        reject_mapped_root(&self.document, &self.settings_file, row)?;
        self.check_links(row, true)?;
        let instance = &self.document.instances[row];
        if is_protected_engine_container(&self.document, row) {
            bail!("{} metadata is read-only", instance.name);
        }
        Ok(())
    }

    /// Renames the instance or gives it the parent `parent`, as `rbx bs -S
    /// metadata` does, and returns where it stood.
    fn change_metadata(
        &mut self,
        row: usize,
        property: &str,
        value: Value,
        parent: Option<usize>,
    ) -> Result<EditorInstancePath> {
        self.check_movable(row)?;
        let parent = parent.or(self.document.instances[row].parent_index);
        let from = self.place(row);
        let scope = PropertyScope::Metadata;
        (self.index).relocate(&mut self.document, (row, parent), |document| {
            instance_api::set_instance_property(document, row, property, value, scope)
        })?;
        self.moved.insert(row);
        self.restructured = true;
        self.touched = true;
        self.note_edit(row, property);
        Ok(from)
    }

    fn sources_before(&self) -> SourcePathsBefore {
        SourcePathsBefore::capture(&self.before, &self.source_paths_before)
    }

    /// The files that describe what the batch renamed, moved and removed, and
    /// in `writes` those of its copies.
    fn described(
        &self,
        stores: &[Self],
        receipts: &[Receipt],
        writes: &mut BTreeMap<PathBuf, Vec<u8>>,
    ) -> Result<DescribedMoves> {
        let position = stores.iter().position(|store| std::ptr::eq(store, self));
        let was = |store: usize| Named::new(&stores[store].before, &stores[store].service_dir);
        let now = Named::new(&self.document, &self.service_dir);
        let mut described = DescribedMoves::default();
        let came = stores.iter().flat_map(|store| store.came.values());
        let crossed = came.filter(|(store, _)| Some(*store) == position);
        let crossed = crossed.map(|(_, row)| *row).collect();
        described.between(&Named::new(&self.before, &self.service_dir), &now, &crossed)?;
        let mut others = HashMap::new();
        for (row, (store, held)) in &self.came {
            let from = &stores[*store].before.instances[*held];
            let to = &self.document.instances[*row];
            let above = to.parent_index.and_then(|above| self.came.get(&above));
            let goes_along = above
                .is_some_and(|(other, above)| other == store && Some(*above) == from.parent_index);
            if !goes_along || from.name != to.name {
                let was = others.entry(*store).or_insert_with(|| was(*store));
                described.moved((was, *held), (&now, *row));
            }
        }
        let copies = (receipts.iter())
            .filter(|receipt| receipt.op == "clone" && receipt.path.is_none())
            .filter(|receipt| Some(receipt.at.0) == position);
        for (store, _) in self.copies.values() {
            others.entry(*store).or_insert_with(|| was(*store));
        }
        let of = |copy: &str| {
            let (store, held) = self.copies.get(copy)?;
            Some((others.get(store)?, *held))
        };
        for receipt in copies {
            described.copied(&of, (&now, receipt.at.1), writes)?;
        }
        Ok(described)
    }

    fn before_file(&self, row: usize) -> Option<&Path> {
        self.source_paths_before.get(row)?.as_deref()
    }

    /// The script text an instance has at this point of the batch: what an
    /// earlier op gave it, or else its file from before the batch.
    fn current_source(&self, row: usize) -> Result<Option<Vec<u8>>> {
        if let Some(source) = self.sources.get(&self.id(row)) {
            return Ok(Some(source.clone()));
        }
        match self.before_file(row) {
            Some(path) if path.is_file() => fs::read(path)
                .map(Some)
                .with_context(|| format!("Failed to read {}", path.display())),
            _ => Ok(None),
        }
    }

    /// Takes the removed instances out and puts the moved ones where Studio
    /// has them, once the last op has run. Returns the row each instance has
    /// from then on.
    fn settle(&mut self) -> Result<Vec<Option<usize>>> {
        let _span = crate::app::profile::span("batch store settled");
        let removed = self.index.removed();
        let mut kept = 0..;
        let mut rows = (0..self.document.instances.len())
            .map(|row| match self.index.is_removed(row) {
                true => None,
                false => kept.next(),
            })
            .collect::<Vec<_>>();
        if !removed.is_empty() {
            instance_api::remove_instances_at_indices(&mut self.document, &removed, true)?;
        }
        if let Some(moved) =
            instance_api::order_reparented_instances_last(&mut self.document, &self.before)
        {
            (rows.iter_mut().flatten()).for_each(|row| *row = moved[*row]);
        }
        self.moved = (self.moved.iter()).filter_map(|row| rows[*row]).collect();
        self.pushed = (self.pushed.iter()).filter_map(|row| rows[*row]).collect();
        let came = std::mem::take(&mut self.came).into_iter();
        self.came = came
            .filter_map(|(row, held)| Some((rows[row]?, held)))
            .collect();
        Ok(rows)
    }

    /// The files of instances the batch moved that stand where they were before.
    /// Those below a moved script may.
    fn left(&self, before: &SourcePathsBefore, after: &[Option<PathBuf>]) -> Vec<PathBuf> {
        if self.moved.is_empty() {
            return Vec::new();
        }
        let instances = &self.document.instances;
        let goes = |row: usize| {
            let above = std::iter::successors(Some(row), |row| instances[*row].parent_index);
            (above.filter(|above| self.moved.contains(above)))
                .any(|above| above == row || !is_lua_source_class(&instances[above].class_name))
        };
        let spelled = |path: &Path| path_key(path).to_lowercase();
        (instances.iter().zip(after).enumerate())
            .filter_map(|(row, (instance, now))| {
                let was = before.files.get(&instance.settings_id)?;
                let left = spelled(was) != spelled(now.as_deref()?) && goes(row) && was.is_file();
                left.then(|| was.clone())
            })
            .collect()
    }

    /// Those of the `folders` after the batch that only a number (`Name_2`)
    /// gives another place: the batch neither moved nor renamed them or what
    /// they are in.
    fn numbered_anew<'a>(
        &'a self,
        before: &SourcePathsBefore,
        folders: HashMap<usize, &'a Path>,
    ) -> Vec<(&'a str, &'a Path)> {
        let instances = &self.document.instances;
        let mut went = (folders.into_iter())
            .map(|(row, to)| (row, instances[row].settings_id.as_str(), to))
            .filter(|(_, id, to)| before.folders.get(*id).is_some_and(|from| from != to))
            .collect::<Vec<_>>();
        if went.is_empty() {
            return Vec::new();
        }
        let was = &self.before.instances;
        let rows = was.iter().map(|instance| instance.settings_id.as_str());
        let rows = rows.zip(was).collect::<HashMap<_, _>>();
        let above = |of: &[SettingsBytecodeInstance], instance: &SettingsBytecodeInstance| {
            Some(of[instance.parent_index?].settings_id.clone())
        };
        let stayed = |row: &usize| {
            let instance = &instances[*row];
            (rows.get(instance.settings_id.as_str())).is_some_and(|old| {
                old.name == instance.name && above(was, old) == above(instances, instance)
            })
        };
        went.retain(|(row, ..)| {
            std::iter::successors(Some(*row), |row| instances[*row].parent_index)
                .all(|row| stayed(&row))
        });
        went.into_iter().map(|(_, id, to)| (id, to)).collect()
    }

    /// Takes out of a batch's mutations each move to a place where a file stands
    /// that does not go itself, in either form of a script's file: that is the
    /// instance's already, and the one it left another script's, which keeps
    /// the files in its folder.
    fn leave_files_in_place(
        &self,
        before: &SourcePathsBefore,
        after: &[Option<PathBuf>],
        writes: &mut BTreeMap<PathBuf, Vec<u8>>,
        removals: &mut Vec<PathBuf>,
    ) {
        let spelled = |path: &Path| path_key(path).to_lowercase();
        let moves = (self.document.instances.iter().zip(after)).filter_map(|(instance, now)| {
            let (was, now) = (before.files.get(&instance.settings_id)?, now.as_ref()?);
            let goes = writes.contains_key(now) && spelled(was) != spelled(now);
            goes.then(|| (spelled(now), (was, now)))
        });
        let mut moves = moves.collect::<HashMap<_, _>>();
        let left = moves.values().map(|(was, _)| spelled(was));
        let left = left.chain(removals.iter().map(|path| spelled(path)));
        let left = left.collect::<HashSet<_>>();
        let stands = |path: &Path| !left.contains(&spelled(path)) && path.is_file();
        let mut stay = (moves.iter())
            .filter(|(_, (_, now))| {
                stands(now) || other_file_form(now).is_some_and(|other| stands(&other))
            })
            .map(|(at, _)| at.clone())
            .collect::<Vec<_>>();
        while !stay.is_empty() {
            let mut folders = HashSet::new();
            while let Some(at) = stay.pop() {
                if let Some((was, now)) = moves.remove(&at) {
                    writes.remove(now);
                    removals.retain(|path| path != was);
                    stay.push(spelled(was));
                    let holds = script_file_form(was, false).is_some_and(|form| form != *was);
                    folders.extend(was.parent().filter(|_| holds));
                }
            }
            let below = |was: &Path| was.ancestors().skip(1).any(|above| folders.contains(above));
            let along = moves.iter().filter(|(_, (was, _))| below(was));
            stay.extend(along.map(|(at, _)| at.clone()));
        }
    }

    /// The writes and removals that bring the store's script files to the
    /// batch's result. Script files of removed instances go, created scripts
    /// adopt a file already at their path unless the batch moves or removes
    /// it, and `script_files` gains every script file written or adopted for
    /// an op that created or sourced it. `refuse` takes each op whose script
    /// meets another file. The files that describe instances go along by the
    /// receipts of the batch where it takes the files in.
    fn plan(
        &self,
        stores: &[Self],
        (files, receipts): (ScriptFiles, &[Receipt]),
        mut refuse: impl FnMut(usize, &anyhow::Error),
        script_files: &mut HashMap<String, (PathBuf, bool)>,
    ) -> Result<FileMutations> {
        let mut writes = BTreeMap::new();
        let mut removals = Vec::new();
        let mut sources = self.sources_before();
        if files == ScriptFiles::TakenIn {
            sources.described = self.described(stores, receipts, &mut writes)?;
        }
        let after = collect_source_path_updates(
            &sources,
            &self.document,
            &self.service,
            &self.service_dir,
            &mut writes,
            &mut removals,
        )?;
        let removed = (self.source_paths_before.iter().enumerate())
            .filter(|(row, _)| self.index.is_removed(*row))
            .filter_map(|(_, path)| path.as_ref().filter(|path| path.is_file()));
        let removed = removed.cloned().collect::<Vec<_>>();
        if let ScriptFiles::Moved(listed, _) = files {
            let mut there = self.left(&sources, &after);
            there.extend_from_slice(&removed);
            if !there.is_empty() {
                let spelled = |path: &PathBuf| path_key(path).to_lowercase();
                let listed = listed.iter().map(spelled).collect::<HashSet<_>>();
                there.retain(|path| !listed.contains(&spelled(path)));
            }
            if let Some(back) = there.pop() {
                return Err(FileIsBack(back).into());
            }
            let folders = source_folders_by_index(&self.document, &after);
            let numbered = self.numbered_anew(&sources, folders);
            if !numbered.is_empty() {
                sources.collect_new_script_moves(numbered, &mut writes, &mut removals)?;
            }
            self.leave_files_in_place(&sources, &after, &mut writes, &mut removals);
        }
        removals.extend(removed);
        let mut came = BTreeMap::<usize, Vec<(&str, &Path)>>::new();
        if !self.came.is_empty() {
            let folders = source_folders_by_index(&self.document, &after);
            for (row, (store, held)) in &self.came {
                let id = stores[*store].before.instances[*held].settings_id.as_str();
                came.entry(*store)
                    .or_default()
                    .extend(folders.get(row).map(|folder| (id, *folder)));
            }
        }
        for (store, moved) in came {
            let sources = stores[store].sources_before();
            sources.collect_other_file_moves(moved, &mut writes, &mut removals)?;
        }
        let vacated = removals
            .iter()
            .map(|path| path_key(path))
            .collect::<HashSet<_>>();
        for (instance, path) in self.document.instances.iter().zip(&after) {
            let Some(path) = path else {
                continue;
            };
            if !is_lua_source_class(&instance.class_name) {
                continue;
            }
            let settings_id = instance.settings_id.as_str();
            let given = self.sources.get(settings_id).map(Vec::as_slice);
            let Some(&op) = self.created_by.get(settings_id) else {
                if let Some(given) = given {
                    writes.insert(path.clone(), given.to_vec());
                    script_files.insert(settings_id.to_string(), (path.clone(), false));
                }
                continue;
            };
            let mut path = path.clone();
            let copied_from = self.copied_from.get(settings_id);
            if let Some(Some(origin)) = copied_from {
                preserve_source_path_extension(origin, &mut path);
            }
            let bytes = if vacated.contains(&path_key(&path)) {
                Ok(Some(given.unwrap_or_default().to_vec()))
            } else if let (Some(_), Some(given)) = (copied_from, given) {
                check_new_source_file(&path, given).map(|()| Some(given.to_vec()))
            } else {
                new_script_source(&path, given)
            };
            let bytes = match bytes {
                Ok(bytes) => bytes,
                Err(error) => {
                    refuse(op, &error);
                    continue;
                }
            };
            let adopted = bytes.is_none();
            if let Some(bytes) = bytes {
                writes.insert(path.clone(), bytes);
            }
            script_files.insert(settings_id.to_string(), (path, adopted));
        }
        let written = writes.keys().map(|write| exact_path_key(write));
        let written = written.collect::<HashSet<_>>();
        removals.retain(|path| !written.contains(&exact_path_key(path)));
        removals.sort_by_key(|path| exact_path_key(path));
        removals.dedup_by(|left, right| exact_path_key(left) == exact_path_key(right));
        Ok((writes, removals))
    }
}

/// A store as an edit of several found and left it.
pub(crate) struct ChangedStore<'a> {
    pub(crate) settings_file: &'a Path,
    pub(crate) before: &'a SettingsBytecode,
    pub(crate) after: &'a SettingsBytecode,
    /// The instances that came from another of the stores, by their row here,
    /// with that store and their row in it.
    pub(crate) came: Cow<'a, HashMap<usize, (usize, usize)>>,
    pub(crate) touched: bool,
}

impl<'a> ChangedStore<'a> {
    pub(crate) fn alone(
        settings_file: &'a Path,
        before: &'a SettingsBytecode,
        after: &'a SettingsBytecode,
    ) -> Self {
        Self {
            settings_file,
            before,
            after,
            came: Cow::default(),
            touched: true,
        }
    }
}

/// An instance of a store that stood in another one before the edit.
struct Came {
    row: usize,
    /// Where Studio has it.
    path: EditorInstancePath,
    /// It did not come along with its parent.
    moved: bool,
}

impl StudioPrep {
    pub(crate) fn is_empty(&self) -> bool {
        self.renames.is_empty() && self.moves.is_empty() && self.destroys.is_empty()
    }

    /// The renames, moves and removals that an edit of `stores` made.
    pub(crate) fn between(stores: &[ChangedStore<'_>]) -> Self {
        let mut prep = Self::default();
        // Where the instances that came from another store are now.
        let now = stores.iter().enumerate().flat_map(|(at, store)| {
            let came = store.came.iter();
            came.map(move |(row, held)| (*held, (at, *row)))
        });
        let now = now.collect::<HashMap<_, _>>();
        let mut left = vec![HashSet::new(); stores.len()];
        for (store, row) in now.keys() {
            left[*store].insert(*row);
        }
        let paths = (stores.iter().zip(&left)).map(|(store, left)| {
            let rows = left.iter().copied().collect::<Vec<_>>();
            studio_paths(store.before, store.settings_file, &rows)
        });
        let paths = paths.collect::<Vec<_>>();
        for (at, store) in stores.iter().enumerate().filter(|(_, store)| store.touched) {
            let came = store.came.iter().filter_map(|(row, held)| {
                let above = stores[held.0].before.instances[held.1].parent_index?;
                let parent = store.after.instances[*row].parent_index?;
                Some(Came {
                    row: *row,
                    path: paths[held.0].get(&held.1)?.clone(),
                    moved: now.get(&(held.0, above)) != Some(&(at, parent)),
                })
            });
            let other = (came.collect(), &left[at]);
            prep.add_store((store.before, store.after), store.settings_file, other);
        }
        prep
    }

    /// Adds the renames, moves and removals that turn one store from `before`
    /// into `after`, as paths of `before`. The moved instances take their
    /// places in the order `after` holds them, and so do the new parents they
    /// need and the new siblings that share a name with one of those and stand
    /// before it.
    fn add_store(
        &mut self,
        (before, after): (&SettingsBytecode, &SettingsBytecode),
        settings_file: &Path,
        (came, left): (Vec<Came>, &HashSet<usize>),
    ) {
        let stood = instance_api::rows_by_id(&after.instances, &before.instances);
        let mut stands = vec![None; before.instances.len()];
        for (now, was) in stood.iter().enumerate() {
            if let Some(was) = was {
                stands[*was] = Some(now);
            }
        }
        let mut renames = (before.instances.par_iter().zip(&stands).enumerate())
            .filter_map(|(index, (instance, now))| {
                let name = &after.instances[(*now)?].name;
                (*name != instance.name).then(|| (index, name.clone()))
            })
            .collect::<Vec<_>>();
        let mut placed = BTreeSet::new();
        let mut destroys = Vec::new();
        for (index, instance) in before.instances.iter().enumerate() {
            let parent = instance.parent_index;
            let Some(now) = stands[index] else {
                if !left.contains(&index)
                    && parent
                        .is_some_and(|parent| stands[parent].is_some() || left.contains(&parent))
                {
                    destroys.push(index);
                }
                continue;
            };
            let (Some(old_parent), Some(new_parent)) = (parent, after.instances[now].parent_index)
            else {
                continue;
            };
            if stands[old_parent] != Some(new_parent) {
                placed.insert(now);
            }
        }
        // An instance that came from another store is told by its place
        // behind those of `before`.
        let mut came_at = HashMap::new();
        for (at, came) in came.iter().enumerate() {
            let index = before.instances.len() + at;
            came_at.insert(came.row, index);
            let name = &after.instances[came.row].name;
            if came.path.path_segments.last() != Some(name) {
                renames.push((index, name.clone()));
            }
            if came.moved {
                placed.insert(came.row);
            }
        }
        let stored = |row: usize| stood[row].or_else(|| came_at.get(&row).copied());
        for moved in placed.clone() {
            let mut above = after.instances[moved].parent_index;
            while let Some(row) = above.filter(|&row| stored(row).is_none() && placed.insert(row)) {
                above = after.instances[row].parent_index;
            }
        }
        if !placed.is_empty() {
            let named = |row: usize| {
                let instance = &after.instances[row];
                (instance.parent_index, instance.name.as_str())
            };
            let last = placed.iter().map(|&row| (named(row), row));
            let last = last.collect::<HashMap<_, _>>();
            placed.extend((0..after.instances.len()).filter(|&row| {
                last.get(&named(row)).is_some_and(|&last| row < last) && stored(row).is_none()
            }));
        }
        let moves = (placed.iter())
            .filter_map(|&row| Some((row, after.instances[row].parent_index?)))
            .collect::<Vec<_>>();
        let indices = renames
            .iter()
            .map(|(index, _)| *index)
            .chain(
                moves
                    .iter()
                    .flat_map(|&(row, parent)| [row, parent])
                    .filter_map(stored),
            )
            .chain(destroys.iter().copied())
            .collect::<Vec<_>>();
        let own = |index: &usize| *index < before.instances.len();
        let of_store = indices.iter().copied().filter(own).collect::<Vec<_>>();
        let mut paths = studio_paths(before, settings_file, &of_store);
        let came = came.into_iter().enumerate();
        paths.extend(came.map(|(at, came)| (before.instances.len() + at, came.path)));
        let mut slots = HashMap::new();
        for index in indices {
            if let Some(path) = paths.get(&index)
                && !slots.contains_key(&index)
            {
                slots.insert(index, self.paths.len());
                self.paths.push(path.clone());
            }
        }
        let new_rows = (placed.into_iter())
            .filter(|&row| stored(row).is_none())
            .collect::<Vec<_>>();
        let mut new_slots = HashMap::new();
        if !new_rows.is_empty() {
            let mut paths = studio_paths(after, settings_file, &new_rows);
            for row in new_rows {
                if let Some(path) = paths.remove(&row) {
                    let slot = self.paths.len();
                    new_slots.insert(row, slot);
                    self.creates
                        .push((slot, after.instances[row].class_name.clone()));
                    self.paths.push(path);
                }
            }
        }
        let slot = |row: usize| match stored(row) {
            Some(index) => slots.get(&index).copied(),
            None => new_slots.get(&row).copied(),
        };
        self.renames.extend(
            renames
                .into_iter()
                .filter_map(|(index, name)| Some((*slots.get(&index)?, name))),
        );
        self.moves.extend(
            moves
                .into_iter()
                .filter_map(|(row, parent)| Some((slot(row)?, slot(parent)?))),
        );
        let made = (after.instances.iter().enumerate())
            .filter(|(row, _)| stored(*row).is_none())
            .map(|(_, made)| (made.parent_index, made.name.as_str()))
            .collect::<HashSet<_>>();
        for index in destroys {
            let Some(&slot) = slots.get(&index) else {
                continue;
            };
            let gone = &before.instances[index];
            let parent = gone.parent_index.and_then(|parent| stands[parent]);
            if made.contains(&(parent, gone.name.as_str())) {
                self.replaced.push(slot);
            }
            self.destroys.push(slot);
        }
    }

    /// The services and slots of the instances it removes. None where others
    /// change their service: both sides then hold the whole step already.
    fn removed(&self) -> Vec<(String, usize)> {
        let service = |slot: usize| &self.paths[slot].path_segments[0];
        if (self.moves.iter()).any(|&(slot, parent)| service(slot) != service(parent)) {
            return Vec::new();
        }
        let slots = self.destroys.iter();
        slots.map(|&slot| (service(slot).clone(), slot)).collect()
    }

    /// The chunk that gives the instances that `luau` removed their parents back.
    pub(crate) fn luau_putting_back(slots: &[usize]) -> StudioChunk {
        let slots = slots.iter().map(|slot| slot + 1).collect::<Vec<_>>();
        StudioChunk {
            code: "for _, slot in (...) do local was = _G.reniumRemoved[slot] if was then ownEdit.move(was[1], was[2]) end end".into(),
            given: json!([slots]),
            placed: Standing::AsFound,
            read_back: None,
        }
    }

    /// One Luau chunk for the Edit window: every instance is found or created
    /// before anything changes, a new parent Studio lacks or cannot create
    /// refuses the whole chunk, and new parents stay out where Studio has
    /// nothing to move. An instance goes straight to its new parent, which
    /// costs Studio nothing for what stands below it; only where that would
    /// form a cycle, as in a swap of parent and child, does the rest of the
    /// moved ones leave the place first.
    pub(crate) fn luau(&self) -> StudioChunk {
        let named = |rows: &[(usize, String)]| {
            let rows = rows.iter().map(|(slot, name)| json!([slot + 1, name]));
            rows.collect::<Vec<_>>()
        };
        let moves = self.moves.iter();
        let moves = moves.map(|(slot, parent)| [slot + 1, parent + 1]);
        let destroys = self.destroys.iter().map(|slot| slot + 1);
        let replaced = self.replaced.iter().map(|slot| slot + 1);
        let given = json!([
            self.paths.iter().map(given_target).collect::<Vec<_>>(),
            named(&self.creates),
            named(&self.renames),
            moves.collect::<Vec<_>>(),
            destroys.collect::<Vec<_>>(),
            replaced.collect::<Vec<_>>(),
        ]);
        let code = format!(
            "{LUAU_AT}local paths, new, renames, moves, destroys, replaced = ... \
             local found, absent, missing, creates, may = {{}}, {{}}, {{}}, {{}}, {{}} \
             for _, one in new do creates[one[1]] = one[2] end \
             for _, slot in replaced do may[slot] = true end \
             local leaves = {{}} for _, edit in moves do leaves[edit[1]] = true end \
             for _, slot in destroys do leaves[slot] = true end \
             for i, target in paths do \
             if creates[i] then local ok, inst = pcall(Instance.new, creates[i]) \
             if not ok then return {{ refused = 'Studio cannot create a ' .. creates[i] }} end \
             inst.Name = target[1][#target[1]] found[i] = inst made[inst] = target[3] \
             else found[i] = at(target, may[i], not leaves[i]) if not found[i] then absent[i] = label(target) if not may[i] then table.insert(missing, absent[i]) end end end end \
             if #lost > 0 then return {{ lost = lost }} end \
             local moving = false \
             for _, edit in moves do if found[edit[1]] then \
             if absent[edit[2]] then return {{ refused = 'Studio does not have ' .. absent[edit[2]] .. ', so push it first' }} end \
             moving = moving or not creates[edit[1]] end end \
             if not moving then moves = {{}} end \
             local created, renamed, moved, destroyed = 0, 0, 0, 0 \
             for _, edit in renames do local inst = found[edit[1]] if inst then ownEdit.rename(inst, edit[2]) renamed += 1 end end \
             for at, edit in moves do local inst, parent = found[edit[1]], found[edit[2]] if inst then \
             if parent == inst or parent:IsDescendantOf(inst) then \
             for rest = at, #moves do local other = found[moves[rest][1]] if other then ownEdit.move(other, nil) end end end \
             ownEdit.move(inst, parent) \
             if creates[edit[1]] then created += 1 else moved += 1 end end end \
             local removed = {{}} _G.reniumRemoved = removed \
             for _, slot in destroys do local inst = found[slot] if inst then removed[slot] = {{ inst, inst.Parent }} ownEdit.move(inst, nil) destroyed += 1 end end \
             task.delay({LONGEST_PUSH_SECONDS}, function() if _G.reniumRemoved == removed then _G.reniumRemoved = nil end end) \
             return {{ created = if created > 0 then created else nil, renamed = renamed, moved = moved, destroyed = destroyed, missing = missing }}"
        );
        StudioChunk {
            code,
            given,
            placed: Standing::AsFound,
            read_back: None,
        }
    }

    /// Writes the files of the edit and keeps what they held where Studio may
    /// refuse one of its moves.
    pub(crate) fn write_files(
        &mut self,
        folders: &FolderSpellings,
        writes: BTreeMap<PathBuf, Vec<u8>>,
        removals: &[PathBuf],
    ) -> Result<()> {
        self.store = writes.keys().find(|path| is_store_path(path)).cloned();
        if self.moves.is_empty() {
            return folders.apply(&writes, removals);
        }
        let mut undo = FileMutations::default();
        for path in writes.keys().chain(removals) {
            if let Some(bytes) = read_file_if_present(path)? {
                undo.0.insert(path.clone(), bytes);
            } else {
                undo.1.push(path.clone());
            }
        }
        folders.apply(&writes, removals)?;
        self.files = Some((undo, writes));
        Ok(())
    }

    /// Runs the chunk in the open place, before the stores `pushed` go
    /// there, and returns its counts with the paths it did not find, and what
    /// `read_back` reads then.
    pub(crate) fn apply_in_studio(
        self,
        pushed: &[&Path],
        read_back: Option<String>,
    ) -> Result<Value> {
        let store = self.store.as_deref();
        let edit = store.and_then(|store| SentEdit::of(store, pushed));
        crate::project::workflows::map_meanwhile();
        let chunk = StudioChunk {
            read_back,
            ..self.luau()
        };
        let applied = change_in_studio(chunk, store, edit)
            .context("The files are written, but Studio did not say whether it renamed, moved and removed the instances; `rbx ps` sends it what it still lacks")?;
        self.accept(applied)
    }

    /// What the chunk returned. A refusal fails once the files are put back.
    pub(crate) fn accept(self, applied: Value) -> Result<Value> {
        let Some(refused) = applied["refused"].as_str() else {
            return Ok(applied);
        };
        let restored = self
            .restore_files()
            .with_context(|| format!("{refused}; the files could not be put back"))?;
        if restored {
            bail!("{refused}; nothing changed, in Studio or in the files");
        }
        bail!("{refused}; the files changed again since, so they keep the edit")
    }

    fn restore_files(self) -> Result<bool> {
        let Some(((writes, removals), written)) = self.files else {
            return Ok(false);
        };
        let stores = (written.keys())
            .map(PathBuf::as_path)
            .filter(|path| is_store_path(path))
            .collect::<Vec<_>>();
        let _locks = acquire_settings_file_locks(stores.iter().copied())?;
        for path in writes.keys().chain(&removals) {
            if read_file_if_present(path)?.as_ref() != written.get(path) {
                return Ok(false);
            }
        }
        FolderSpellings::respell(&writes, &removals, &[]).apply(&writes, &removals)?;
        Ok(true)
    }
}

/// The script text an op gives through one of `source`, `sourceFile` and
/// `props.Source`; a file is read and syntax-checked as `rbx ck` does.
fn given_source(
    source: Option<String>,
    source_file: Option<&Path>,
    props: &mut Map<String, Value>,
) -> Result<Option<String>> {
    let from_props = props
        .keys()
        .find(|name| name.eq_ignore_ascii_case("source"))
        .cloned()
        .and_then(|name| props.remove(&name));
    if usize::from(source.is_some())
        + usize::from(source_file.is_some())
        + usize::from(from_props.is_some())
        > 1
    {
        bail!("give one of source, sourceFile or props.Source");
    }
    if let Some(path) = source_file {
        let text = fs::read_to_string(path)
            .with_context(|| format!("Cannot read {} as UTF-8 text", path.display()))?;
        crate::studio::automation::validate_luau_syntax(&text)
            .with_context(|| format!("sourceFile {}", path.display()))?;
        return Ok(Some(text));
    }
    match from_props {
        Some(Value::String(text)) => Ok(Some(text)),
        Some(_) => bail!("Source must be a string"),
        None => Ok(source),
    }
}

/// Whether an upsert of `class` means the one of that name that is a `held`:
/// where both are interface elements or both are parts, of which a parent has one
/// of a name, or a script's path or an op below it made a folder for it.
fn becomes(held: &str, class: &str) -> bool {
    rbx_reflection_database::get().is_ok_and(|database| {
        let is = |class: &str, kind| rbx_reflection_class_is_a(database, class, kind);
        (["GuiObject", "BasePart"].iter()).any(|kind| is(held, kind) && is(class, kind))
            || held == "Folder"
                && (["GuiObject", "LayerCollector", "Model"].iter()).any(|kind| is(class, kind))
    })
}

/// Adds the `tags` of an op to the properties it writes.
fn with_tags(props: &mut Map<String, Value>, tags: Option<Value>) -> Result<()> {
    if let Some(tags) = tags {
        if props.keys().any(|name| name.eq_ignore_ascii_case("tags")) {
            bail!("give tags or props.Tags, not both");
        }
        props.insert("Tags".to_string(), tags);
    }
    Ok(())
}

/// The store at `settings_file` before it holds anything but its root: the
/// service, or the folder the project maps there, which an init script in it
/// makes a script.
pub(crate) fn new_store_document(settings_file: &Path, service: &str) -> Result<SettingsBytecode> {
    let mut document = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: Vec::new(),
    };
    let above = crate::project::storage::names_above(settings_file);
    let mapped = !above.is_empty();
    // Roblox makes some folders of a service by name: the folder's class
    // depends on the service where it lies right below one.
    let above = match &above[..] {
        [service] => service.as_str(),
        _ => "",
    };
    let service = service.trim();
    if !service.is_empty() && !mapped {
        check_service(service)?;
    }
    let name = match service {
        "" => crate::project::storage::store_service_name(settings_file).unwrap_or_default(),
        name => name.to_string(),
    };
    if !name.is_empty() {
        let folder = crate::project::storage::source_directory(settings_file);
        let (class, properties) = match (mapped, folder.is_dir()) {
            (false, _) => (name.clone(), Map::new()),
            (true, false) => (container_class(above, &name).to_string(), Map::new()),
            (true, true) => {
                let naming = crate::project::config::cached_script_naming(&folder);
                crate::rbx::model::source_directory_instance(&folder, above, &naming)?
            }
        };
        let mut root = SettingsBytecodeInstance::new("editor:0".to_string(), name, class, None);
        root.properties = properties;
        document.instances.push(root);
    }
    Ok(document)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolver(root: &Path) -> impl Fn(&str) -> Result<(PathBuf, String)> + '_ {
        move |service| {
            Ok((
                root.join("instances").join(format!("{service}.renium")),
                service.to_string(),
            ))
        }
    }

    fn scratch(tag: &str) -> PathBuf {
        crate::system::files::create_unique_directory(&std::env::temp_dir(), tag).unwrap()
    }

    fn run(root: &Path, raw: &str) -> Result<Value> {
        apply_store_batch(
            parse_batch_ops(raw)?,
            &resolver(root),
            ScriptFiles::TakenIn,
            &MappedStores::default(),
            false,
            false,
        )
        .map(|outcome| outcome.result)
    }

    fn names(document: &SettingsBytecode) -> Vec<String> {
        document
            .instances
            .iter()
            .map(|instance| instance.name.clone())
            .collect()
    }

    #[test]
    fn externally_managed_game_settings_properties_are_refused_in_bs_and_batch() {
        let root = scratch("renium-game-settings-");
        let store = root.join("instances/Players.renium");
        let players = SettingsBytecodeInstance {
            settings_id: "players".into(),
            name: "Players".into(),
            class_name: "Players".into(),
            parent_index: None,
            properties: Map::from_iter([("CharacterAutoLoads".into(), json!(true))]),
            attributes: Map::new(),
        };
        SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![players],
        }
        .write_file(&store)
        .unwrap();

        for property in ["MaxPlayers", "PreferredPlayers", "MaxPlayersInternal"] {
            let err = crate::bytecode::set_property_outcome(crate::cli::BytecodeSetPropertyArgs {
                more_targets: Vec::new(),
                ground: false,
                slow_import: false,
                where_query: None,
                input: crate::cli::BytecodeFileArgs::settings_file(store.clone()),
                selector: crate::cli::BytecodeInstanceSelectorArgs::default(),
                property: vec![property.to_string()],
                value_json: None,
                value_str: None,
                value_num: Some(60.0),
                value_bool: None,
                value_null: false,
                scope: "auto".to_string(),
                override_packages: false,
                push: false,
                pretty: false,
            })
            .map(|outcome| outcome.0)
            .unwrap_err()
            .to_string();
            assert!(
                err.contains("managed through Roblox Game Settings")
                    && err.contains("Creator Dashboard"),
                "{property}: {err}"
            );
        }

        let batch_err = format!(
            "{:#}",
            run(
                &root,
                r#"{"ops":[{"op":"set","path":"Players","props":{"MaxPlayers":60}}]}"#,
            )
            .unwrap_err()
        );
        assert!(
            batch_err.contains("managed through Roblox Game Settings")
                && batch_err.contains("Creator Dashboard"),
            "{batch_err}"
        );

        let allowed = crate::bytecode::set_property_outcome(crate::cli::BytecodeSetPropertyArgs {
            more_targets: Vec::new(),
            ground: false,
            slow_import: false,
            where_query: None,
            input: crate::cli::BytecodeFileArgs::settings_file(store.clone()),
            selector: crate::cli::BytecodeInstanceSelectorArgs::default(),
            property: vec!["CharacterAutoLoads".to_string()],
            value_json: None,
            value_str: None,
            value_num: None,
            value_bool: Some(false),
            value_null: false,
            scope: "auto".to_string(),
            override_packages: false,
            push: false,
            pretty: false,
        })
        .unwrap();
        assert_eq!(allowed.0["property"], "CharacterAutoLoads");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_batch_reads_the_tree_that_a_read_prints() {
        let root = scratch("renium-ba-tree-");
        let build = "\
Workspace.Map
 Ladder Model PrimaryPart=Base #Climb
  Base Part Size=4, 1, 4 Position=0,5,0 Material=Neon Anchored=true @Price=250
   Weld Weld Part0=Base Part1=\"Top Step\"
  Rung Part Position.Y=1
  Rung Part Position.Y=2
  \"Top Step\" Part Color=rgb(255, 136, 0)

-- the sign
StarterGui.Shop ScreenGui ResetOnSpawn=false
\tWindow Frame Size=UDim2.fromScale(0.5, 0.4) AnchorPoint=.5,.5
\t\tTitle TextLabel Text=\"5 = \\\"five\\\"\\nnow\" TextSize=20
\t\tBuy TextButton Text=Buy now @Info='a b=c'
";
        run(&root, build).unwrap();
        let edit = "\
Workspace.Map.Ladder
 Rung[2] Position.Y+=3
 Rung Part Transparency=0.5
 Base Transparency=1
Workspace.Map.Ladder.Top Step Transparency=.25
StarterGui.Shop.Window.Title Text='Not now'
";
        for _ in 0..2 {
            run(
                &root,
                build.replace("Position.Y=2", "Position.Y=7").as_str(),
            )
            .unwrap();
        }
        run(&root, edit).unwrap();
        let store = |service: &str| {
            let file = root.join(format!("instances/{service}.renium"));
            SettingsBytecode::read_file(&file).unwrap()
        };
        let shown = |document: &SettingsBytecode| {
            let instances = document.instances.iter().skip(1);
            let shown = instances.map(|instance| {
                let mut properties = instance.properties.clone();
                for value in properties.values_mut() {
                    if let Some(row) = value["instanceIndex"].as_u64() {
                        *value = json!(document.instances[row as usize - 1].name);
                    }
                }
                let fields = crate::bytecode::value_text::field_texts(
                    Some(&Value::Object(properties)),
                    Some(&Value::Object(instance.attributes.clone())),
                    crate::bytecode::value_text::Place::Row,
                );
                let parent = &document.instances[instance.parent_index.unwrap()].name;
                let (name, class) = (&instance.name, &instance.class_name);
                format!("{parent}.{name} {class} {}", fields.join(" "))
            });
            shown.collect::<Vec<_>>().join("\n")
        };
        assert_eq!(
            shown(&store("Workspace")),
            "\
Workspace.Map Folder 
Map.Ladder Model PrimaryPart=Base #Climb
Ladder.Base Part Anchored=true CFrame=0,5,0;0,0,0 Material=Neon Size=4,1,4 Transparency=1 @Price=250
Base.Weld Weld C0=0,-5,0;0,0,0 Part0=Base Part1=\"Top Step\"
Ladder.Rung Part CFrame=0,1,0;0,0,0 Transparency=.5
Ladder.Rung Part CFrame=0,10,0;0,0,0
Ladder.Top Step Part Color=#ff8800 Transparency=.25"
        );
        assert_eq!(
            shown(&store("StarterGui")),
            "\
StarterGui.Shop ScreenGui ResetOnSpawn=false
Shop.Window Frame AnchorPoint=.5,.5 Size={.5,0},{.4,0}
Window.Title TextLabel Text=\"Not now\" TextSize=20
Window.Buy TextButton Text=\"Buy now\" @Info=\"a b=c\""
        );
        run(
            &root,
            "StarterGui.Score ResetOnSpawn=false\n Coins TextLabel Text=0",
        )
        .unwrap();
        let screens = shown(&store("StarterGui"));
        assert!(
            screens.ends_with(
                "StarterGui.Score ScreenGui ResetOnSpawn=false\nScore.Coins TextLabel Text=\"0\""
            ),
            "{screens}"
        );
        for (line, expected) in [
            (
                "StarterGui.Shp ResetOnSpawn=false",
                "the closest is StarterGui.Shop",
            ),
            (
                "StarterGui.Bag Visible=false",
                "a new one needs its class: `Bag CLASS`",
            ),
            (
                "Workspace.Map\n Fence Anchored=true",
                "a new one needs its class: `Fence CLASS`",
            ),
        ] {
            let refused = format!("{:#}", run(&root, line).unwrap_err());
            assert!(refused.contains(expected), "{refused}");
        }
        let refused = run(
            &root,
            "Workspace.Map\n Pad Prt\n  Lamp PointLight\n Pole Part Hight=3\n Color=#ff0000",
        );
        assert_eq!(
            format!("{:#}", refused.unwrap_err()),
            "\
Line 2: Prt is no class; put a name with spaces in quotes
Line 4: Property \"Hight\" does not exist on Part; an attribute is written @Hight
Line 5: a line starts with the name of an instance"
        );
        let _ = fs::remove_dir_all(&root);
    }

    /// Edits of one store follow each other, from the first, which makes it.
    #[test]
    fn edits_of_one_store_at_the_same_time_are_all_kept() {
        const EDITORS: usize = 12;
        const EDITS: usize = 20;
        let root = scratch("renium-ba-parallel-");
        std::thread::scope(|scope| {
            for editor in 0..EDITORS {
                let root = &root;
                scope.spawn(move || {
                    for edit in 0..EDITS {
                        let op = json!({
                            "parent": "ReplicatedStorage",
                            "name": format!("{editor}-{edit}"),
                            "class": "Folder",
                        });
                        run(root, &json!([op]).to_string()).unwrap();
                    }
                });
            }
        });
        let store = root.join("instances/ReplicatedStorage.renium");
        crate::system::files::away_for_a_moment(&store);
        run(
            &root,
            r#"[{"parent":"ReplicatedStorage","name":"Last","class":"Folder"}]"#,
        )
        .unwrap();
        let kept = names(&SettingsBytecode::read_file(&store).unwrap());
        assert_eq!(kept.len(), 2 + EDITORS * EDITS);
        assert!(
            !root
                .join("instances/ReplicatedStorage.renium.lock")
                .exists()
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn batch_creates_across_two_services_with_ref_parents() {
        let root = scratch("renium-ba-batch-");
        let result = run(
            &root,
            r##"{"ops":[
                {"parent":"ServerScriptService","name":"Battle","class":"Folder","ref":"battle"},
                {"parent":"#battle","name":"Abilities","class":"Folder","ref":"abilities"},
                {"parent":"#abilities","name":"CarMods","class":"ModuleScript","source":"return {}"},
                {"parent":"ReplicatedStorage","name":"Shared","class":"Folder","ref":"shared"},
                {"parent":"#shared","name":"Config","class":"ModuleScript","attrs":{"Version":3}},
                {"parent":"ServerScriptService.Battle","name":"Main","class":"Script"},
                {"parent":"#battle","name":"Mode","class":"StringValue","props":{"Value":"ranked"}}
            ]}"##,
        )
        .unwrap();
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(result["stores"], 2, "{result}");
        let ops = result["ops"].as_array().unwrap();
        assert_eq!(ops.len(), 7, "{result}");
        assert_eq!(ops[1]["ref"], "abilities");
        assert_eq!(
            ops[2]["path"],
            "ServerScriptService.Battle.Abilities.CarMods"
        );
        assert_eq!(ops[4]["path"], "ReplicatedStorage.Shared.Config");
        assert_eq!(ops[5]["path"], "ServerScriptService.Battle.Main");
        assert!(ops[0].get("sourcePath").is_none(), "{result}");
        let car_mods = PathBuf::from(ops[2]["sourcePath"].as_str().unwrap());
        assert_eq!(fs::read_to_string(&car_mods).unwrap(), "return {}");
        let config = PathBuf::from(ops[4]["sourcePath"].as_str().unwrap());
        assert_eq!(fs::read_to_string(&config).unwrap(), "");
        let server =
            SettingsBytecode::read_file(&root.join("instances").join("ServerScriptService.renium"))
                .unwrap();
        assert_eq!(
            names(&server),
            [
                "ServerScriptService",
                "Battle",
                "Abilities",
                "CarMods",
                "Main",
                "Mode"
            ]
        );
        assert_eq!(server.instances[3].parent_index, Some(2));
        assert_eq!(server.instances[4].parent_index, Some(1));
        assert_eq!(server.instances[5].parent_index, Some(1));
        assert_eq!(server.instances[5].properties["Value"], "ranked");
        let shared =
            SettingsBytecode::read_file(&root.join("instances").join("ReplicatedStorage.renium"))
                .unwrap();
        assert_eq!(names(&shared), ["ReplicatedStorage", "Shared", "Config"]);
        assert_eq!(shared.instances[2].attributes["Version"], 3);
        let _ = fs::remove_dir_all(&root);
    }

    /// A store may hold the text of a script that has no file.
    #[test]
    fn a_script_gets_its_text_into_a_file_and_out_of_its_store() {
        let set = r#"[{"op":"set","path":"ServerStorage.A","source":"return 2"}]"#;
        let renamed = r#"[{"op":"rename","path":"ServerStorage.A","name":"C"},{"op":"upsert","parent":"ServerStorage","name":"C","class":"ModuleScript","source":"return 2"}]"#;
        for (files, ops, name) in [
            (ScriptFiles::TakenIn, set, "A.luau"),
            (ScriptFiles::Moved(&[], &HashMap::new()), set, "A.luau"),
            (ScriptFiles::TakenIn, renamed, "C.luau"),
        ] {
            let root = scratch("renium-ba-own-text-");
            let add = r#"[{"parent":"ServerStorage","name":"B","class":"ModuleScript"}]"#;
            let made = run(&root, add).unwrap();
            let beside = PathBuf::from(made["ops"][0]["sourcePath"].as_str().unwrap());
            let store = root.join("instances/ServerStorage.renium");
            let instance = crate::tests::support::settings_instance;
            let mut script = instance("a", "A", "ModuleScript", Some(0));
            (script.properties).insert("Source".into(), json!("return 1"));
            let service = instance("root", "ServerStorage", "ServerStorage", None);
            crate::tests::support::settings_document(vec![service, script])
                .write_file(&store)
                .unwrap();
            let ops = parse_batch_ops(ops).unwrap();
            let stores = MappedStores::default();
            apply_store_batch(ops, &resolver(&root), files, &stores, false, false)
                .map(|_| ())
                .unwrap();
            let file = beside.with_file_name(name);
            assert_eq!(fs::read_to_string(&file).unwrap(), "return 2");
            let held = SettingsBytecode::read_file(&store).unwrap();
            let source = &held.instances[1].properties["Source"];
            assert_eq!(source, EXTERNAL_SOURCE_MARKER);
            let _ = fs::remove_dir_all(&root);
        }
    }

    /// Another tool that renamed the script did with its metadata what it
    /// wanted to.
    #[test]
    fn metadata_goes_along_with_a_script_that_renium_renames_itself() {
        for (by_renium, name) in [(true, "B.meta.json"), (false, "A.meta.json")] {
            let root = scratch("renium-ba-metadata-");
            let add = r#"[{"parent":"ServerStorage","name":"A","class":"ModuleScript"}]"#;
            let made = run(&root, add).unwrap();
            let file = PathBuf::from(made["ops"][0]["sourcePath"].as_str().unwrap());
            fs::write(file.with_file_name("A.meta.json"), "{}").unwrap();
            let listed = [file.clone()];
            let (nowhere, now) = (HashMap::new(), file.with_file_name("B.luau"));
            let files = match by_renium {
                true => ScriptFiles::TakenIn,
                false => {
                    fs::rename(&file, &now).unwrap();
                    ScriptFiles::Moved(&listed, &nowhere)
                }
            };
            let rename = r#"[{"op":"rename","path":"ServerStorage.A","name":"B"}]"#;
            let ops = parse_batch_ops(rename).unwrap();
            let stores = MappedStores::default();
            apply_store_batch(ops, &resolver(&root), files, &stores, false, false)
                .map(|_| ())
                .unwrap();
            let left = fs::read_dir(file.parent().unwrap()).unwrap();
            let left = left.map(|entry| entry.unwrap().file_name().into_string().unwrap());
            assert_eq!(
                left.filter(|name| !name.ends_with(".renium"))
                    .collect::<BTreeSet<_>>(),
                BTreeSet::from(["B.luau".to_string(), name.to_string()])
            );
            let _ = fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn a_script_that_is_renamed_and_back_keeps_its_file() {
        let root = scratch("renium-ba-and-back-");
        let add =
            r#"[{"parent":"ServerStorage","name":"A","class":"ModuleScript","source":"return 1"}]"#;
        let made = run(&root, add).unwrap();
        let file = PathBuf::from(made["ops"][0]["sourcePath"].as_str().unwrap());
        let ops = r#"[
            {"op":"rename","path":"ServerStorage.A","name":"B"},
            {"op":"rename","path":"ServerStorage.B","name":"A"}
        ]"#;
        apply_store_batch(
            parse_batch_ops(ops).unwrap(),
            &resolver(&root),
            ScriptFiles::Moved(&[], &HashMap::new()),
            &MappedStores::default(),
            false,
            false,
        )
        .map(|_| ())
        .unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "return 1");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn failing_op_leaves_the_store_untouched() {
        let root = scratch("renium-ba-batch-fail-");
        let settings_file = root.join("instances").join("ServerScriptService.renium");
        run(
            &root,
            r##"[{"parent":"ServerScriptService","name":"Existing","class":"Folder"}]"##,
        )
        .unwrap();
        let before = fs::read(&settings_file).unwrap();
        let error = run(
            &root,
            r##"[
                {"parent":"ServerScriptService","name":"Fresh","class":"Folder","ref":"fresh"},
                {"parent":"#missing","name":"Orphan","class":"ModuleScript","source":"return 1"}
            ]"##,
        )
        .unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("op 1") && message.contains("#missing"),
            "{message}"
        );
        assert_eq!(fs::read(&settings_file).unwrap(), before);
        let service_dir = crate::project::storage::source_directory(&settings_file);
        assert!(!service_dir.join("Orphan.luau").exists());
        let bad_class = run(
            &root,
            r##"[
                {"parent":"ServerScriptService","name":"Fresh","class":"Folder"},
                {"parent":"ServerScriptService","name":"Loose","class":"Folder","source":"return 1"}
            ]"##,
        )
        .unwrap_err();
        assert!(format!("{bad_class:#}").contains("op 1"), "{bad_class:#}");
        assert_eq!(fs::read(&settings_file).unwrap(), before);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn studio_may_lack_what_an_edit_replaces() -> Result<()> {
        let root = scratch("renium-ba-replace-prep-");
        run(
            &root,
            r#"[
                {"parent":"Workspace","name":"Trees","class":"Folder"},
                {"parent":"Workspace","name":"Gone","class":"Folder"}
            ]"#,
        )?;
        let outcome = apply_store_batch(
            parse_batch_ops(
                r#"[
                    {"op":"remove","path":"Workspace.Trees"},
                    {"op":"add","parent":"Workspace","name":"Trees","class":"Folder"},
                    {"op":"remove","path":"Workspace.Gone"}
                ]"#,
            )?,
            &resolver(&root),
            ScriptFiles::TakenIn,
            &MappedStores::default(),
            true,
            false,
        )?;
        let StudioPrep {
            paths,
            destroys,
            replaced,
            ..
        } = &outcome.studio;
        assert_eq!(destroys.len(), 2);
        let replaced = replaced
            .iter()
            .map(|slot| paths[*slot].path_segments.join("."));
        assert_eq!(replaced.collect::<Vec<_>>(), ["Workspace.Trees"]);
        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn a_batch_locks_the_stores_its_values_lead_into_and_no_others() {
        let root = crate::tests::support::project_dir("batch-locks");
        let services = [
            "Lighting",
            "ReplicatedStorage",
            "ServerStorage",
            "Workspace",
        ];
        for service in services {
            fs::create_dir_all(root.join("src").join(service)).unwrap();
            let store = root.join("instances").join(format!("{service}.renium"));
            SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances: vec![SettingsBytecodeInstance::new(
                    service.into(),
                    service.into(),
                    service.into(),
                    None,
                )],
            }
            .write_file(&store)
            .unwrap();
        }
        let locked = |value: Value| {
            let ops = json!([{
                "op": "set", "path": "ReplicatedStorage.Link", "props": {"Value": value},
            }]);
            let ops = parse_batch_ops(&ops.to_string()).unwrap();
            let mapped = MappedStores::default();
            let how = (ScriptFiles::TakenIn, &mapped);
            let locks = BatchLocks::acquire(&ops, &resolver(&root), how).unwrap();
            let names = locks.keys.values().map(|store| {
                let name = Path::new(store).file_stem().unwrap();
                // Windows holds both cases for one file.
                name.to_string_lossy().to_lowercase()
            });
            Vec::from_iter(names.collect::<BTreeSet<_>>())
        };
        let path = json!({"_type": "Ref", "pathSegments": ["Workspace", "Box"]});
        for leads in [
            json!("Workspace.Box"),
            json!("game.Workspace.Box"),
            json!(".Workspace.Box"),
            json!(["Workspace.Box"]),
            json!({"Target": "Workspace.Box"}),
            json!({"Target": path}),
        ] {
            let locked = locked(leads.clone());
            assert_eq!(locked, ["replicatedstorage", "workspace"], "{leads}");
        }
        let by_id = json!({"_type": "Ref", "settingsId": "box"});
        assert_eq!(locked(by_id), services.map(str::to_lowercase));
        for none in [json!("Workspace"), json!("a text. And more."), json!(1)] {
            assert_eq!(locked(none.clone()), ["replicatedstorage"], "{none}");
        }
    }
}
