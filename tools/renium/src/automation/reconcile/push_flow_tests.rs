//! Drive the real push coordinator, replacing only the engine capture/mutation
//! boundary. Planning, history, proof eligibility, verification and journals run.
use super::*;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::thread;
use tungstenite::{Message, WebSocket, protocol::Role};

use crate::snapshot::export::{PublicationStep, hook_publication_steps};
use crate::tests::support::Cases;

mod day_sim;
mod seldom;

type Capture = Box<dyn FnOnce(&BoundContext) -> Result<ProjectSnapshot>>;
struct MutationInput<'a> {
    plan: &'a ReconcilePushPlan,
    args: &'a PushEditorChangesArgs,
    prepared: &'a HashMap<String, Arc<SettingsBytecode>>,
    expected_project: Option<&'a ProjectSnapshot>,
    kept_stores: &'a HashSet<PathBuf>,
    merged: Option<&'a mut ProjectSnapshot>,
    virtual_files: &'a Option<Arc<crate::editor::types::VirtualStageFiles>>,
}
impl MutationInput<'_> {
    /// What the push sends at the paths it changed, from its stage and from memory.
    fn sent(&self) -> Result<ProjectSnapshot> {
        let stage = &self.args.project.project_root;
        let mut sent = capture_snapshot(stage, &self.plan.changed_paths)?;
        for path in &self.plan.changed_paths {
            let held = self.virtual_files.as_ref();
            let held = held.and_then(|files| files.file_bytes(&stage.join(path)));
            let held = held.map(|bytes| SnapshotEntry::file(bytes.to_vec()));
            sent.entries.extend(held.map(|entry| (path.clone(), entry)));
        }
        Ok(sent)
    }

    /// The changes the push finds in it.
    fn collected(&self) -> Result<EditorChangeSet> {
        let project = &self.args.project;
        let mut changes =
            crate::editor::sync::collect_editor_changes_with_link_enforcement_and_documents(
                self.args,
                &project.project_root,
                &project.src_root,
                &Default::default(),
                &mut PreparedEditorDocuments {
                    documents: self.prepared.clone(),
                    native_services: self.plan.initial_native_services.clone(),
                    virtual_files: self.virtual_files.clone(),
                    ..Default::default()
                },
            )?;
        if let Some((root, files)) =
            (self.args.link_project_root.as_deref()).zip(self.expected_project)
        {
            reference_settlement::mark_lost_references(&mut changes, (root, files))?;
        }
        Ok(changes)
    }

    /// Writes the stores of `changes` to the project as a push does, and
    /// returns them and those with values read from Studio.
    fn written(
        &mut self,
        changes: &mut EditorChangeSet,
    ) -> Result<(ProjectSnapshot, HashSet<PathBuf>)> {
        let root = self.args.link_project_root.as_deref();
        let generated = crate::automation::reconcile::redirect_staged_settings_writes(
            changes,
            &self.args.project.project_root,
            root.context("no project")?,
            (self.expected_project, &self.plan.changed_paths),
            (self.kept_stores, self.merged.as_deref_mut()),
        )?;
        for write in &changes.settings_writes {
            if crate::editor::sync::settings_file_hash(&write.path)? == write.expected_hash {
                crate::system::files::atomic_write_file(&write.path, write.store_bytes()?)?;
            }
        }
        Ok(generated)
    }
}
#[test]
fn a_push_holds_its_scripts_in_memory_unless_they_are_read_from_its_stage() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = Path::new(&fixture.context.root);
    let [new, lua, store] = [
        "New.server.luau",
        "Old.lua",
        "__roblox_sync_settings.renium",
    ]
    .map(|name| Path::new("src/ReplicatedStorage").join(name));
    let file = |path: &PathBuf| (path.clone(), SnapshotEntry::file(b"return 1".to_vec()));
    let project = ProjectSnapshot {
        entries: [&new, &lua, &store].map(file).into(),
    };
    for composed in [false, true] {
        let stage = ExportProjectStage::create_for_comparison(root, Path::new("src"), &[])?;
        let paths = project.entries.keys().cloned().collect();
        let held = push_flow::stage_sent_paths(&stage, (paths, &[]), &project, composed)?;
        let written = |path: &PathBuf| stage.project_root.join(path).is_file();
        assert_eq!([&new, &lua, &store].map(written), [composed, true, true]);
        let held = held.map(|files| files.file_bytes(&stage.project_root.join(&new)).is_some());
        assert_eq!(held, (!composed).then_some(true));
    }
    let bare = PathBuf::from("src/ServerStorage/Bare.luau");
    let project = ProjectSnapshot {
        entries: [&new, &store, &bare].map(file).into(),
    };
    let stage = ExportProjectStage::create_for_comparison(root, Path::new("src"), &[])?;
    let plan = ReconcilePushPlan {
        changed_paths: project.entries.keys().cloned().collect(),
        ..Default::default()
    };
    push_flow::stage_replace_push_paths(
        (root, &stage, false),
        &root.join("src"),
        &plan,
        &HashMap::new(),
        &project,
        &ProjectSnapshot::default(),
    )?;
    let written = |path: &PathBuf| stage.project_root.join(path).is_file();
    assert_eq!([&new, &store, &bare].map(written), [false, true, true]);
    Ok(())
}

type Mutation = Box<dyn FnOnce(&BoundContext, MutationInput<'_>) -> Result<StagedPushResult>>;
type Published = crate::snapshot::export::PublishedProjectChanges;
type Export = Box<dyn FnOnce(&mut dyn FnMut() -> Result<()>) -> Result<Published>>;
type Touched =
    Box<dyn Fn(&ProjectSnapshot, &StudioMoved, &BTreeSet<&PathBuf>) -> Result<TouchedStores>>;
thread_local! {
    static CAPTURES: RefCell<VecDeque<Capture>> = RefCell::new(VecDeque::new());
    static MUTATION: RefCell<Option<Mutation>> = RefCell::new(None);
    static REQUESTED: RefCell<Vec<(Vec<String>, PathBuf)>> = const { RefCell::new(Vec::new()) };
    static EXPORT: RefCell<Option<Export>> = const { RefCell::new(None) };
    static TOUCHED: RefCell<Option<Touched>> = const { RefCell::new(None) };
    /// How often a start compared both sides.
    pub(super) static COMPARED: Cell<usize> = const { Cell::new(0) };
    /// How often instances that Studio touched were captured.
    pub(super) static CAPTURED_TOUCHED: Cell<usize> = const { Cell::new(0) };
    /// The instances of Studio that pulls took pushes to have changed.
    static SENT_TO: RefCell<BTreeSet<String>> = const { RefCell::new(BTreeSet::new()) };
}

/// Answers what Studio `moved` for a pull into `files`, where it was `held` as
/// pushes `sent` since.
pub(super) fn touched(
    files: &ProjectSnapshot,
    (held, sent): (
        &ProjectSnapshot,
        &crate::automation::reconcile::types::instance_pull::Sent,
    ),
    moved: &StudioMoved,
) -> Option<Result<TouchedStores>> {
    for (path, rows) in &sent.values {
        if let Some(SnapshotEntry::File(store)) = held.entries.get(path) {
            let store = SettingsBytecode::held_structure(store).unwrap();
            // Of a service that is captured whole the rows are not told anew.
            let service = crate::project::storage::service_of_store(path);
            let is_whole = service.is_some_and(|at| matches!(moved.touched.get(&at), Some(None)));
            let rows = rows
                .keys()
                .filter(|row| !is_whole || **row < store.instances.len());
            let names = rows.map(|row| store.instances[*row].name.clone());
            SENT_TO.with(|slot| slot.borrow_mut().extend(names));
        }
    }
    CAPTURED_TOUCHED.set(CAPTURED_TOUCHED.get() + 1);
    let sent = sent.stores.keys().chain(sent.values.keys()).collect();
    TOUCHED.with(|slot| {
        let slot = slot.borrow();
        slot.as_ref().map(|answer| answer(files, moved, &sent))
    })
}

/// Answers the capture and publish of a scoped pull's services, which runs
/// `check` before it publishes.
pub(super) fn export(check: &mut dyn FnMut() -> Result<()>) -> Option<Result<Published>> {
    EXPORT
        .with(|slot| slot.borrow_mut().take())
        .map(|answer| answer(check))
}

/// Answers a capture of `services` into the stage at `stage`.
pub(super) fn capture(
    context: &BoundContext,
    services: &[String],
    stage: &Path,
) -> Option<Result<ProjectSnapshot>> {
    REQUESTED.with(|slot| {
        slot.borrow_mut()
            .push((services.to_vec(), stage.to_path_buf()))
    });
    CAPTURES
        .with(|slot| slot.borrow_mut().pop_front())
        .map(|capture| capture(context))
}

fn last_requested() -> (Vec<String>, PathBuf) {
    REQUESTED.with(|slot| slot.borrow().last().cloned().unwrap_or_default())
}

/// How many captures of Studio this thread asked for.
fn capture_requests() -> usize {
    REQUESTED.with(|slot| slot.borrow().len())
}

pub(super) fn mutation(
    context: &BoundContext,
    args: &PushEditorChangesArgs,
    plan: &ReconcilePushPlan,
    prepared: &HashMap<String, Arc<SettingsBytecode>>,
    expected_project: Option<&ProjectSnapshot>,
    (kept_stores, merged): (&HashSet<PathBuf>, Option<&mut ProjectSnapshot>),
    virtual_files: &Option<Arc<crate::editor::types::VirtualStageFiles>>,
) -> Option<Result<StagedPushResult>> {
    MUTATION
        .with(|slot| slot.borrow_mut().take())
        .map(|mutation| {
            mutation(
                context,
                MutationInput {
                    plan,
                    args,
                    prepared,
                    expected_project,
                    kept_stores,
                    merged,
                    virtual_files,
                },
            )
        })
}

pub(super) struct Fixture {
    _selection: crate::app::context::Selection,
    pub(super) context: BoundContext,
    pub(super) bridge: Option<BridgeServer>,
    service: String,
    plugin: Option<thread::JoinHandle<()>>,
    tracker: Arc<Mutex<Tracker>>,
    pub(super) desired: ProjectSnapshot,
}

/// What the fixture plugin says of Studio: the generations its edits move,
/// and how it stands against the proofs it holds. A push commits under the
/// proof `{"test": true}`; a held proof is `{"held": true}`.
struct Tracker {
    /// The generations Studio's edits move (`serviceGenerations`).
    edits: Map<String, Value>,
    /// The push committed, so Studio no longer holds the held proof.
    committed: bool,
    /// Studio changed after the commit.
    changed_since_commit: bool,
    /// The services Studio differs from the held proof in once the push
    /// committed, or None where it cannot say.
    scope: Option<Vec<&'static str>>,
    /// How often Studio was asked whether it still holds the commit's proof.
    proofs: usize,
    /// How often Studio was asked where it differs from the held proof.
    scopes: usize,
    /// What changes Studio or the files when Studio is asked of the commit's
    /// proof for the given time.
    late: Late,
    /// A file edit not yet made, which lands as the push releases its proof
    /// where `edit_on_release`.
    edit: Option<(PathBuf, Vec<u8>)>,
    edit_on_release: bool,
    /// A file edit made as Studio first answers whether it holds a proof.
    edit_on_verify: Option<(PathBuf, Vec<u8>)>,
    /// Studio tracks every service with nothing pending, so its state is a
    /// checkpoint a clean restart continues from.
    checkpoint: bool,
    /// Whether a comparison's capture gives the instances ids of its own.
    renumbers: bool,
    /// The services Studio changed that no pull took yet.
    dirty: Vec<&'static str>,
    /// Where Studio says it differs from a proof it no longer holds, in
    /// place of `scope`.
    answer: Option<Value>,
    /// When set, the fixture plugin replies with an immediate bridge error.
    fail_requests: Option<&'static str>,
    /// When Studio changed last since it opened its place, 0 for never.
    changed_at: Option<u64>,
    /// Whether somebody edited the place since Studio opened it.
    edited: Option<bool>,
    /// Whether the panel's "Syncback properties" is off and "Only code mode"
    /// is on.
    switches: [bool; 2],
    /// Whether Studio gives proofs while one of them holds something back.
    proves: bool,
    /// The last version whose proof a push retired, and the ones kept for a
    /// pull and for what follows a push.
    retired: usize,
    kept: Option<usize>,
    settled: Option<usize>,
    /// What Studio held each time it changed, for one whose proofs tell the
    /// last of these; empty for the proofs above.
    studio: Vec<sim::Tree>,
    /// The text of the one script a push asks for and changes.
    script: Option<&'static str>,
    /// The requests of such a push, each with those that went in it.
    asked: Vec<String>,
}

impl Default for Tracker {
    fn default() -> Self {
        Self {
            edits: Map::from_iter([
                ("ReplicatedStorage".into(), json!(0)),
                ("Workspace".into(), json!(0)),
            ]),
            committed: false,
            changed_since_commit: false,
            scope: Some(Vec::new()),
            proofs: 0,
            scopes: 0,
            late: None,
            edit: None,
            edit_on_release: false,
            edit_on_verify: None,
            checkpoint: false,
            renumbers: false,
            dirty: Vec::new(),
            answer: None,
            fail_requests: None,
            changed_at: None,
            edited: None,
            switches: [false; 2],
            proves: false,
            retired: 0,
            settled: None,
            kept: None,
            studio: Vec::new(),
            script: None,
            asked: Vec::new(),
        }
    }
}

/// What Studio answers to one step of a push, and to the one that goes with it.
fn step_reply(tracker: &mut Tracker, (method, params): (&str, &Value), runtime: &str) -> Value {
    let mut reply = match method {
        "recordSyncCompletion" => json!({}),
        "getLiveSourceBatch" => json!({"rows": [
            {"index": 0, "source": tracker.script, "className": "ModuleScript"}
        ]}),
        "beginEditorTransaction" => {
            let mut release = params["first"]["params"]["commit"]["releaseTracking"].clone();
            let released = release.is_object().then(|| {
                release["retainPushProof"] = json!({"test": true});
                tracker_reply(tracker, &release, runtime)
            });
            let committed = json!({
                "ok": true, "state": "committed", "verifiedPushProof": {"test": true},
                "releaseResult": released,
            });
            json!({"state": "open", "first": {"answer": {
                "ok": true, "sourceUpdated": 1, "sourcesHeld": 1,
                "commitResult": committed,
            }}})
        }
        _ => tracker_reply(tracker, params, runtime),
    };
    if let Some(next) = params.get("next") {
        let step = (next["method"].as_str().unwrap(), &next["params"]);
        reply["next"] = step_reply(tracker, step, runtime);
    }
    reply
}

impl Tracker {
    /// Whether Studio still has the proof of this `version`.
    fn knows(&self, version: usize) -> bool {
        version > self.retired || [self.kept, self.settled].contains(&Some(version))
    }

    /// A lease or a pull names the proof that Studio has to keep.
    fn keep(&mut self, params: &Value) {
        let named = params["pulledPushProof"]["version"].as_u64();
        if let Some(named) = named.map(|named| named as usize) {
            self.kept = Some(named).filter(|named| self.knows(*named));
        }
        if params["keepForPull"] == true {
            self.kept = Some(self.studio.len());
        }
        if params["keepForSettlement"] == true {
            self.settled = Some(self.studio.len());
        }
    }
}

/// Studio's reply to `params`: a proof holds unless it expired or Studio
/// changed since, and one it keeps holds the same way.
fn tracker_reply(tracker: &Tracker, params: &Value, runtime: &str) -> Value {
    let version = |proof: &Value| {
        let version = proof["version"].as_u64().map(|version| version as usize);
        version.filter(|it| tracker.knows(*it))
    };
    let holds_back = tracker.switches != [false; 2] && !tracker.proves;
    let differs = |proof: &Value| {
        if holds_back {
            return true;
        }
        if !tracker.studio.is_empty() {
            return version(proof) != Some(tracker.studio.len());
        }
        proof["expired"] == true
            || (tracker.committed && proof["held"] == true)
            || (tracker.changed_since_commit && proof["test"] == true)
    };
    let verify = &params["verifyPushProof"];
    let matches = verify.is_object() && !differs(verify);
    let scoped = !matches && params["scopePushProof"] == true || !params["scopeFrom"].is_null();
    let scope = scoped.then(|| {
        if params["scopeFrom"]["retired"] == true {
            return json!({"unknown": "proof retired"});
        }
        if let Some(now) = tracker.studio.last() {
            let since = [&params["scopeFrom"], verify].into_iter().find_map(version);
            let since = since.and_then(|version| tracker.studio.get(version - 1..));
            return match since.and_then(|held| Some((held.first()?, held))) {
                Some((since, held)) => {
                    // What came and went again in between counts too.
                    let steps = held.windows(2).map(|step| (&step[0], &step[1]));
                    let steps = steps.chain([(since, now)]).collect::<Vec<_>>();
                    let services = (steps.iter())
                        .flat_map(|(was, now)| was.services_unlike(now))
                        .collect::<BTreeSet<_>>();
                    let values_only = (services.iter())
                        .map(|service| {
                            let mut steps = steps.iter();
                            (
                                *service,
                                steps.all(|(was, now)| was.places_as(now, service)),
                            )
                        })
                        .collect::<BTreeMap<_, _>>();
                    let around = verify.is_object() && params["scopeFrom"].is_object();
                    let touched = (values_only.iter().filter(|(_, only)| around && **only))
                        .map(|(service, _)| (*service, since.values_unlike(now, service)))
                        .collect::<BTreeMap<_, _>>();
                    json!({"services": services, "touched": touched, "valuesOnly": values_only})
                }
                None => json!({"unknown": "proof retired"}),
            };
        }
        tracker.answer.clone().unwrap_or_else(|| {
            tracker.scope.as_ref().map_or_else(
                || json!({"unknown": "Terrain unavailable"}),
                |services| json!({"services": services, "touched": {}}),
            )
        })
    });
    let proof = match tracker.studio.len() {
        _ if holds_back => Value::Null,
        0 => json!({"test": true}),
        version => json!({"version": version}),
    };
    let retain = &params["retainPushProof"];
    let retained = match params["keepCachedProof"] == true {
        true => Some(proof.clone()),
        false => (!retain.is_null() && !differs(retain)).then(|| retain.clone()),
    };
    let unmoved = || {
        let services = sync_services().into_iter();
        services
            .map(|service| (service, json!(0)))
            .collect::<Map<_, _>>()
    };
    let mut reply = json!({
        "pushProofMatches": matches, "pushProofScope": scope,
        "retainedPushProof": retained, "retainedPushProofLocal": true,
        "pushProofContinues": !params["continuesPushProof"].is_null() && retained.is_some(),
        "verifiedPushProof": proof,
        "runtimeId": runtime,
        "seq": 0, "tracking": true,
        "serviceGenerations": match tracker.studio.is_empty() {
            true => tracker.edits.clone(),
            false => unmoved(),
        },
        "changedAt": tracker.changed_at,
        "edited": tracker.edited,
        "syncbackProperties": !tracker.switches[0],
        "onlyCodeMode": tracker.switches[1],
    });
    if tracker.proves && params["keepForPull"] == true {
        reply["keptForPull"] = json!(true);
    }
    if tracker.checkpoint {
        let mut generations = unmoved();
        for (at, sides) in tracker.studio.windows(2).enumerate() {
            for service in sides[0].services_unlike(&sides[1]) {
                generations.insert(service.to_string(), json!(at + 1));
            }
        }
        reply["trackedServices"] = json!(generations.len());
        reply["dirtyServices"] = json!(tracker.dirty);
        reply["fullSyncServices"] = json!([]);
        reply["changeTrackerVersion"] = json!(1);
        reply["checkpointGenerations"] = Value::Object(generations);
    }
    if params["includeGenerations"] != true {
        for told in ["serviceGenerations", "checkpointGenerations"] {
            reply.as_object_mut().unwrap().remove(told);
        }
    }
    reply
}

fn fixture_runtime(
    bridge: &BridgeServer,
    (runtime, channel): (&'static str, usize),
    tracker: Arc<Mutex<Tracker>>,
) -> thread::JoinHandle<()> {
    let stream = crate::studio::bridge::routing_tests::connect(
        bridge,
        channel,
        crate::studio::bridge::routing_tests::edit_info(runtime, 20),
    );
    thread::spawn(move || {
        let mut socket = WebSocket::from_raw_socket(stream, Role::Client, None);
        while let Ok(message) = socket.read() {
            // A baseline's connection check probes the socket.
            let Message::Text(text) = message else {
                if let Message::Ping(bytes) = message {
                    let _ = socket.send(Message::Pong(bytes));
                }
                continue;
            };
            let request: Value = serde_json::from_str(&text).unwrap();
            let method = request["method"].as_str().unwrap();
            let answered = [
                "cancelRequestLease",
                "getStudioChangeState",
                "getStudioState",
                "recordSyncCompletion",
            ];
            let params = &request["params"];
            let (fail_error, result) = {
                let mut state = tracker.lock().unwrap();
                assert!(
                    state.script.is_some() || answered.contains(&method),
                    "{request}"
                );
                let beside = params["next"]["method"].as_str();
                let steps = std::iter::once(method).chain(beside).collect::<Vec<_>>();
                state.asked.push(steps.join("+"));
                state.keep(params);
                if let Some(error) = state.fail_requests {
                    (Some(error), Value::Null)
                } else {
                    if params["scopePushProof"] == true && params["start"] != true {
                        state.scopes += 1;
                    } else if params["verifyPushProof"]["test"] == true {
                        state.proofs += 1;
                        let count = state.proofs;
                        if let Some((_, change)) = state.late.take_if(|(at, _)| *at == count) {
                            change(&mut state);
                        }
                    }
                    if params["retainPushProof"]["test"] == true
                        && state.edit_on_release
                        && let Some((path, bytes)) = state.edit.take()
                    {
                        fs::write(path, bytes).unwrap();
                    }
                    if params["verifyPushProof"].is_object()
                        && let Some((path, bytes)) = state.edit_on_verify.take()
                    {
                        fs::write(path, bytes).unwrap();
                    }
                    (None, step_reply(&mut state, (method, params), runtime))
                }
            };
            let reply = if let Some(error) = fail_error {
                json!({"id": request["id"], "ok": false, "error": error})
            } else {
                json!({"id": request["id"], "ok": true, "result": result})
            };
            if socket
                .send(Message::Text(reply.to_string().into()))
                .is_err()
            {
                break;
            }
        }
    })
}

impl Fixture {
    pub(super) fn new() -> Result<Self> {
        Self::for_service("ReplicatedStorage")
    }

    fn for_service(service_name: &str) -> Result<Self> {
        let root = crate::tests::support::temp_dir("push-coordinator-settle");
        fs::write(
            root.join("renium.project.jsonc"),
            r#"{"schemaVersion":1,"sourceRoot":"src","tree":{}}"#,
        )?;
        let service = Path::new("src").join(service_name);
        fs::create_dir_all(root.join(&service))?;
        let document = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![
                SettingsBytecodeInstance::new(
                    "root".into(),
                    service_name.into(),
                    service_name.into(),
                    None,
                ),
                SettingsBytecodeInstance::new(
                    "folder".into(),
                    "Imported".into(),
                    "Folder".into(),
                    Some(0),
                ),
            ],
        };
        fs::write(
            root.join(service_settings_path(&service)),
            encode_settings_bytecode(&document)?,
        )?;
        config::load_project(None, Some(&root))?;
        let desired = capture_snapshot(&root, &["src".into(), "instances".into()])?;
        let context = BoundContext {
            id: 1,
            initialized: true,
            project: root.join("renium.project.jsonc").display().to_string(),
            root: root.display().to_string(),
            source: root.join("src").display().to_string(),
            experience: root.display().to_string(),
            resource_lease: None,
            place_id: Some(20),
            game_id: Some(10),
            selector: String::new(),
            runtime_id: Some("push-fixture".into()),
            plugin_build: None,
            fingerprint: String::new(),
        };
        let bridge = crate::studio::bridge::routing_tests::fixture();
        let tracker = Arc::new(Mutex::new(Tracker::default()));
        let plugin = fixture_runtime(&bridge, ("push-fixture", 0), Arc::clone(&tracker));
        CAPTURES.with(|slot| {
            slot.borrow_mut()
                .push_back(Box::new(|_| Ok(ProjectSnapshot::default())))
        });
        Ok(Self {
            _selection: bound_context::select_for_thread(&context),
            context,
            service: service_name.into(),
            bridge: Some(bridge),
            plugin: Some(plugin),
            tracker,
            desired,
        })
    }

    fn run(&self) -> Result<Map<String, Value>> {
        self.push(false)
    }

    fn push(&self, slow_import: bool) -> Result<Map<String, Value>> {
        let guard = StudioChangeGuard {
            runtime_id: "push-fixture".into(),
            change_seq: 0,
            tracking_guard_id: None,
            service_generations: BTreeMap::new(),
        };
        self.push_with(
            std::slice::from_ref(&self.service),
            Some(&guard),
            (slow_import, true),
        )
    }

    fn push_args(&self) -> PushEditorChangesArgs {
        let mut args = PushEditorChangesArgs::new(
            crate::cli::ProjectSourceArgs {
                project_root: self.context.root.clone().into(),
                src_root: "src".into(),
            },
            crate::cli::BridgeConnectionArgs::local(0.1),
        );
        args.replace_studio = true;
        args
    }

    /// A push whose caller takes an early reply where `answers_early`.
    fn push_with(
        &self,
        services: &[String],
        guard: Option<&StudioChangeGuard>,
        (slow_import, answers_early): (bool, bool),
    ) -> Result<Map<String, Value>> {
        let _reply = answers_early.then(crate::daemon::fixture_early_response);
        let bridge = self.bridge.as_ref().unwrap();
        let lease = Arc::new(crate::studio::bridge::BridgeRequestLease::new(
            "push-fixture".into(),
        ));
        let _lease = bridge.activate_request_lease(lease)?;
        let _cleanup = import_settle::RequestCleanup;
        let mut args = self.push_args();
        args.slow_import = slow_import;
        let result = push_project(&self.context, bridge, services, args, guard, (true, &[]));
        import_settle::finish_request(
            result
                .as_ref()
                .err()
                .map(|error| error.to_string())
                .as_deref(),
        )?;
        result
    }
}

pub(super) fn replace_capture(snapshot: ProjectSnapshot) {
    CAPTURES.with(|slot| {
        let mut captures = slot.borrow_mut();
        captures.clear();
        captures.push_back(Box::new(|_| Ok(snapshot)));
    });
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = import_settle::finish_request(Some("test ended"));
        CAPTURES.with(|slot| slot.borrow_mut().clear());
        MUTATION.with(|slot| slot.borrow_mut().take());
        EXPORT.with(|slot| slot.borrow_mut().take());
        crate::snapshot::export::STUDIO_EXPORT.with(|slot| slot.borrow_mut().take());
        drop(self.bridge.take());
        self.plugin.take().unwrap().join().unwrap();
        let _ = fs::remove_dir_all(&self.context.root);
    }
}

fn summary(verified: bool) -> Map<String, Value> {
    let mut summary = Map::from_iter([
        ("ok".into(), json!(true)),
        ("sourceVerifyFailed".into(), json!(0)),
    ]);
    if verified {
        summary.insert(
            "nativeVerifiedServices".into(),
            json!(["ReplicatedStorage"]),
        );
        summary.insert("verifiedPushProof".into(), json!({"test":true}));
    }
    summary
}

#[test]
fn pull_protection_tracks_the_latest_sync_of_each_path() -> Result<()> {
    use crate::snapshot::export::file_publish_state;
    use crate::tests::support::{settings_document, settings_instance};
    let fixture = Fixture::new()?;
    let context = &fixture.context;
    let bridge = fixture.bridge.as_ref().unwrap();
    let root = Path::new(&context.root);
    let key = PairIdentity::from_context(context, bridge)?.pair_key();
    let service = PathBuf::from("src/ReplicatedStorage");
    let file = service.join("New.luau");
    let store = PathBuf::from("instances/ReplicatedStorage.renium");
    let synced = || synced_files(context, bridge);
    assert!(synced()?.hashes.is_empty());
    let paths = vec![service.clone(), store.clone()];
    remember_pushed(context, bridge, &paths, &fixture.desired)?;
    bridge.verified_full_pushes.lock_recover().insert(
        "push-fixture".into(),
        VerifiedFullPush {
            connections: bridge.runtime_connection_signature("push-fixture"),
            input: json!({"root":context.root}),
            project: fixture.desired.clone(),
            paths,
            proof: json!({"id":1}),
            expires: Instant::now() + Duration::from_secs(60),
            sourcemap: None,
            pulled: None,
            left: LeftAlone::default(),
            held_back: None,
            relay: None,
        },
    );
    synced()?.remember(
        &[service],
        &[],
        &PathMap::from([(file.clone(), file_publish_state(b"new"))]),
        PathMap::new(),
    )?;
    let snapshot = |bytes: &[u8]| ProjectSnapshot {
        entries: PathMap::from([(store.clone(), SnapshotEntry::file(bytes.to_vec()))]),
    };
    remember_pushed(
        context,
        bridge,
        std::slice::from_ref(&store),
        &snapshot(b"manual"),
    )?;
    assert_eq!(
        synced()?.hashes[&store],
        crate::system::files::sha256_hex(b"manual")
    );
    // What was sent is kept of a store that was edited before its push settled.
    fs::write(root.join(&store), b"edited")?;
    let sent = std::slice::from_ref(&store);
    super::types::remember_beside_edits(context, bridge, sent, &snapshot(b"sent"))?;
    assert!(synced()?.kept(&store) == Some("sent".into()));
    let mut live = StoredSnapshot::write(root, &key, &fixture.desired)?;
    live.replace_scopes(root, &key, std::slice::from_ref(&store), &snapshot(b"live"))?;
    remember_sent(
        context,
        bridge,
        (std::slice::from_ref(&store), std::slice::from_ref(&store)),
        &snapshot(b"unsent"),
        (&BTreeMap::new(), Default::default()),
    )?;
    assert_eq!(
        synced()?.hashes[&store],
        crate::system::files::sha256_hex(b"live")
    );
    assert_eq!(
        synced()?.hashes[&file],
        crate::system::files::sha256_hex(b"new")
    );
    // What both sides held of a script that Studio has otherwise moves with it.
    let services = ["ReplicatedStorage", "ServerStorage"];
    let file_of = |[service, name]: [&str; 2]| format!("src/{service}/{name}.luau").into();
    let project = |script: [&str; 2], text: &str| -> Result<ProjectSnapshot> {
        let mut entries = BTreeMap::from([(file_of(script), text.as_bytes().to_vec())]);
        for service in services {
            let mut rows = vec![settings_instance("root", service, service, None)];
            let row = settings_instance("one", script[1], "ModuleScript", Some(0));
            rows.extend((script[0] == service).then_some(row));
            let store = encode_settings_bytecode(&settings_document(rows))?;
            let path = PathBuf::from(format!("instances/{service}.renium"));
            crate::system::files::atomic_write_file(&root.join(&path), &store)?;
            entries.insert(path, store);
        }
        let entries = entries.into_iter();
        let entries = entries.map(|(path, held)| (path, SnapshotEntry::file(held)));
        Ok(ProjectSnapshot {
            entries: entries.collect(),
        })
    };
    let all: [PathBuf; 2] = ["src".into(), "instances".into()];
    let was = [services[0], "Shared"];
    for is in [[services[0], "Renamed"], [services[1], "Shared"]] {
        remember_pushed(context, bridge, &all, &project(was, "held")?)?;
        let unsent = [file_of(is)];
        let moved = project(is, "files")?;
        let settled = (&BTreeMap::new(), Default::default());
        remember_sent(context, bridge, (&all, &unsent), &moved, settled)?;
        let hashes = synced()?.hashes;
        let held = crate::system::files::sha256_hex(b"held");
        assert_eq!(hashes.get(&unsent[0]), Some(&held), "{is:?}");
        assert!(!hashes.contains_key(file_of(was)), "{is:?}");
    }
    Ok(())
}

/// `git clean` takes the record of the last sync while Renium runs on.
#[test]
fn a_push_of_unchanged_files_writes_a_lost_record_again() -> Result<()> {
    let mut fixture = Fixture::new()?;
    (fixture.context.game_id, fixture.context.place_id) = (None, None);
    let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
    let root = Path::new(&context.root);
    let place = root.join("Place.rbxl");
    fs::write(&place, "saved")?;
    let identity = PairIdentity {
        local_file: Some(canonical_string(&place)?),
        ..PairIdentity::from_context(context, bridge)?
    };
    let pair = || {
        write_record(
            context,
            &identity.pair_key(),
            &day_sim::no_record(&identity),
        )
    };
    pair()?;
    let paths: Vec<PathBuf> = vec!["src".into(), "instances".into()];
    remember_pushed(context, bridge, &paths, &fixture.desired)?;
    let services = std::slice::from_ref(&fixture.service);
    let mut args = fixture.push_args();
    args.yes = true;
    let baseline = || -> Result<VerifiedFullPush> {
        Ok(VerifiedFullPush {
            connections: bridge.runtime_connection_signature("push-fixture"),
            input: full_push_cache_input(&args, services)?,
            project: fixture.desired.clone(),
            paths: paths.clone(),
            proof: json!({"test": true}),
            expires: Instant::now() + Duration::from_secs(60),
            sourcemap: None,
            pulled: None,
            left: LeftAlone::default(),
            held_back: None,
            relay: None,
        })
    };
    let push = || {
        let mut pushes = bridge.verified_full_pushes.lock_recover();
        pushes.insert("push-fixture".into(), baseline()?);
        drop(pushes);
        push_project_replacement(context, bridge, services, args.clone())
    };
    let hashes = synced_files(context, bridge)?.hashes;
    fs::remove_dir_all(root.join(".renium"))?;
    pair()?;
    assert_eq!(push()?["unchanged"], true);
    assert!(!hashes.is_empty());
    assert_eq!(synced_files(context, bridge)?.hashes, hashes);
    let held = SyncedFiles::read(place_state_path(root, &place)?)?;
    assert_eq!(held.map(|held| held.hashes), Some(hashes));
    // A record that is there and names no file is not a lost one.
    fs::remove_dir_all(root.join(".renium"))?;
    pair()?;
    let key = PairIdentity::from_context(context, bridge)?.pair_key();
    let record = pull_state_path(root, &key);
    SyncedFiles::default().copy_to(&record)?;
    assert!(record.exists());
    assert_eq!(push()?["unchanged"], true);
    assert!(synced_files(context, bridge)?.hashes.is_empty());
    // `git checkout` took the stores back to others with it.
    let store = Path::new("instances/ReplicatedStorage.renium");
    fs::write(root.join(store), "older")?;
    fs::remove_dir_all(root.join(".renium"))?;
    pair()?;
    write_lost_record(context, bridge, &baseline()?)?;
    let kept = synced_files(context, bridge)?.kept(store);
    assert!(
        kept.is_some()
            && kept.map(SnapshotEntry::file) == fixture.desired.entries.get(store).cloned()
    );
    Ok(())
}

/// The store may hold more than Studio when a script goes out by itself: work
/// of the files' own, and that script already, of a push that was refused.
#[test]
fn a_store_only_a_script_push_wrote_stays_synced_and_one_edited_before_does_not() -> Result<()> {
    use crate::editor::sync::{EditorSettingsTransaction, collect_editor_changes, store_writes};
    use crate::editor::types::SentParts;
    use crate::snapshot::export::file_publish_state;
    use crate::tests::support::settings_instance;
    let store = PathBuf::from("instances/ReplicatedStorage.renium");
    for (edited, held) in [(false, false), (true, false), (true, true)] {
        let fixture = Fixture::new()?;
        let context = &fixture.context;
        let bridge = fixture.bridge.as_ref().unwrap();
        let root = Path::new(&context.root);
        let all: [PathBuf; 2] = ["src".into(), "instances".into()];
        remember_pushed(context, bridge, &all, &fixture.desired)?;
        if edited {
            let mut document = decode_settings_bytecode(&fs::read(root.join(&store))?)?;
            document.instances[1].name = "Renamed".into();
            if held {
                let pets = settings_instance("editor:pets", "Pets", "ModuleScript", Some(0));
                document.instances.push(pets);
            }
            let edit = encode_settings_bytecode(&document)?;
            crate::system::files::atomic_write_note(&root.join(&store), &edit)?;
        }
        let script = root.join("src/ReplicatedStorage/Pets.luau");
        fs::write(&script, "return {}\n")?;
        let mut args = fixture.push_args();
        args.changed_paths = vec![script.clone()];
        let mut changes = collect_editor_changes(&args)?;
        let parts = SentParts {
            instances: SentParts::instances_of(&changes, None),
            ..SentParts::default()
        };
        let before = fs::read(root.join(&store))?;
        let paths = std::slice::from_ref(&store);
        let stamped = stamps(root, paths)?;
        let sent = crate::snapshot::export::collect_publish_hashes(root, paths)?;
        EditorSettingsTransaction::apply(&mut changes, (root, root))?.commit();
        let written = store_writes(&changes)?;
        assert_eq!(written.len(), usize::from(!held));
        let holds = |written: &[_]| hold_what_was_sent((root, paths), (&stamped, &sent), written);
        assert!(holds(&written)?);
        assert_eq!(holds(&[])?, held);
        let pushed = fs::read(root.join(&store))?;
        fs::write(root.join(&store), b"another program's")?;
        assert!(!holds(&written)?);
        fs::write(root.join(&store), pushed)?;
        let synced = synced_files(context, bridge)?;
        let mut settled = PathMap::new();
        let replaced = [(root.join(&store), Some(before))].into();
        let sent = crate::snapshot::export::collect_publish_hashes(
            root,
            &[script.strip_prefix(root)?.to_path_buf()],
        )?;
        let writes = (&written[..], &replaced);
        let own = common_state::settle_written((&synced, root), &sent, writes, &mut settled)?;
        let own = own.context("what the push wrote is known")?;
        assert_eq!(own.is_empty(), !edited);
        common_state::settle_beside_work(&synced, own, &parts, &mut settled)?;
        let synced = synced.advance(&[], &[], std::iter::empty(), settled)?;
        let both = decode_settings_bytecode(&synced.kept(&store).unwrap())?;
        let names = both.instances[1..].iter().map(|instance| &*instance.name);
        let names = names.collect::<Vec<_>>();
        assert!(
            names.contains(&"Pets") && !names.contains(&"Renamed"),
            "{names:?}"
        );
        let now = file_publish_state(&fs::read(root.join(&store))?);
        let guard = synced_files(context, bridge)?.guard();
        assert_eq!(guard.synced(&store, Some(&now)), !edited);
    }
    Ok(())
}

/// A push of single instances sends a part of a store that the files had as it
/// is, beside work of theirs that stays.
#[test]
fn the_undo_of_a_push_takes_back_the_part_of_a_store_it_sent() -> Result<()> {
    use crate::editor::types::{FoundValues, SentParts};
    use crate::tests::support::{settings_document, settings_instance};
    let store = PathBuf::from("instances/ReplicatedStorage.renium");
    let held = |rows: &[(&str, usize, &str)]| {
        let service = settings_instance("root", "ReplicatedStorage", "ReplicatedStorage", None);
        let rows = rows.iter().map(|(name, parent, value)| {
            let mut row = settings_instance(*name, *name, "StringValue", Some(*parent));
            row.properties.insert("Value".into(), json!(value));
            row
        });
        let rows = std::iter::once(service).chain(rows).collect();
        encode_settings_bytecode(&settings_document(rows))
    };
    let named = |store: &[u8]| -> Result<String> {
        let rows = decode_settings_bytecode(store)?.instances.into_iter();
        let rows = rows.skip(1).map(|row| {
            let value = row.properties.get("Value").and_then(Value::as_str);
            row.name + value.unwrap_or_default()
        });
        Ok(rows
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
            .join(" "))
    };
    let files = [
        ("Old", 0, "2"),
        ("Shop", 0, ""),
        ("Main", 2, ""),
        ("Other", 0, ""),
    ];
    let beside = [&files[..], &[("Frame", 2, "")]].concat();
    let parts = || SentParts {
        instances: ["Old", "Shop", "Main"]
            .map(|id| (("ReplicatedStorage".into(), id.into()), None))
            .into(),
        ..SentParts::default()
    };
    let unchanged = [("Old", 0, "1")];
    for (rows, is_synced, left) in [
        (&files[..], true, "Old1 Other"),
        (&beside, true, "Frame Old1 Other Shop"),
        (&files, false, "Other"),
        (&unchanged, true, "Old7"),
    ] {
        let studio_rows = [("Old", 0, "1")][..usize::from(is_synced)].to_vec();
        let studio = ["", "Old1"][usize::from(is_synced)];
        let fixture = Fixture::new()?;
        let context = &fixture.context;
        let bridge = fixture.bridge.as_ref().unwrap();
        let root = Path::new(&context.root);
        let last = held(&[("Old", 0, "1")])?;
        let now = held(rows)?;
        fs::write(root.join(&store), &now)?;
        let know = |held: &[u8]| {
            let synced = synced_files(context, bridge)?;
            let digest = synced.keep(&store, held)?;
            let settled = PathMap::from([(store.clone(), Some(digest))]);
            synced.advance(&[], &[], std::iter::empty(), settled)
        };
        if is_synced {
            know(&last)?;
        }
        let synced = synced_files(context, bridge)?;
        // Studio gave Old another value itself.
        let mut found = FoundValues::default();
        if is_synced {
            let at = ("Old".to_string(), "Value".to_string());
            found.values.insert(at, Some(json!("7")));
        }
        let paths = std::slice::from_ref(&store);
        let sent = crate::snapshot::export::collect_publish_hashes(root, paths)?;
        let (tell, told) = std::sync::mpsc::channel();
        tell.send(parts())?;
        let push = common_state::SentPush::of((paths, &sent), paths, told);
        let settled =
            common_state::settled_by_edit(&synced, root, (None, Some(push)), BTreeMap::new())?;
        let mut summary = Map::new();
        let told = (&mut BTreeMap::new(), &mut summary);
        let before = (settled.before, &found);
        super::push_flow::keep_named_push(context, (None, before), told)?;
        let mut id = summary["historyId"].as_str().unwrap().to_string();
        let names_it =
            |note: &str| note.starts_with("Studio had changed ReplicatedStorage.Old.Value itself");
        assert_eq!(
            summary
                .get("note")
                .and_then(Value::as_str)
                .is_some_and(names_it),
            is_synced
        );
        if rows == unchanged {
            history::revert_sync(root, Path::new(&context.source), &id)?;
            assert_eq!(named(&fs::read(root.join(&store))?)?, left);
            continue;
        }
        let sent = held(&[("Old", 0, "2"), ("Shop", 0, ""), ("Main", 2, "")])?;
        let undone = (left.to_owned(), studio, sent);
        let all = named(&now)?;
        let redone = (all, "Main Old2 Shop", held(&studio_rows)?);
        let beside = left.replace("Old1", "Old7");
        for ((files, studio, both), beside) in [(undone, Some(beside)), (redone, None)] {
            let _command = crate::app::context::run_as("rev");
            history::revert_sync(root, Path::new(&context.source), &id)?;
            assert_eq!(named(&fs::read(root.join(&store))?)?, files);
            let edit = common_state::SentEdit::of(&root.join(&store), &[]);
            let edit = edit.context("it is an edit")?.merging();
            let project = capture_snapshot(root, std::slice::from_ref(&store))?;
            let synced = know(&both)?;
            let settled = edit.settled_beside_work(root, &synced, &project)?;
            assert_eq!(named(&settled[&store])?, studio);
            let start = edit.held_before(root, &synced, &store)?;
            let start = named(&start.context("a sync knows the store")?)?;
            let own = ["", "Old7"][usize::from(is_synced)];
            assert_eq!(
                start,
                ["Main Old2 Shop", own][usize::from(beside.is_none())]
            );
            let own = edit.with_own_values(root, &project)?;
            let own = own.map(|(own, _)| match &own.entries[&store] {
                SnapshotEntry::File(store) => named(store),
                _ => bail!("a store is a file"),
            });
            assert_eq!(own.transpose()?, beside.filter(|_| is_synced));
            id = edit.entry;
        }
    }
    let changed = [
        held(&[("Old", 0, "1"), ("Gone", 0, "")])?,
        held(&[("Old", 0, "2"), ("New", 0, "3")])?,
    ];
    let changed = changed.map(SnapshotEntry::file);
    let alone = [
        held(&[("Old", 0, "1")])?,
        held(&[("Old", 0, "2"), ("New", 0, "3")])?,
        held(&[("Old", 0, "3"), ("New", 0, "3")])?,
    ];
    let alone = alone.map(SnapshotEntry::file);
    let mut args = Fixture::new()?.push_args();
    args.upsert_instances_only = true;
    for (from, part) in [(0, "Gone New3 Old2"), (1, "Gone Old2")] {
        let taken = common_state::part_of_change(changed.each_ref(), &args)?;
        assert_eq!(named(&taken.context("the rest stays")?)?, part);
        let all = common_state::part_of_change([&alone[from], &alone[from + 1]], &args)?;
        assert!(all.is_none(), "nothing else changed from {from}");
        args.target_properties = vec!["value".into()];
    }
    Ok(())
}

/// A saved place has UniqueIds that the Studio it came from does not show.
/// Without a sync before, a push that removes nothing holds each instance once.
#[test]
fn a_first_push_from_a_saved_place_doubles_nothing() -> Result<()> {
    use crate::tests::support::{settings_document, settings_instance};
    let place = |of_files: bool| {
        let side = ["studio", "file"][usize::from(of_files)];
        let root = settings_instance(side, "Workspace", "Workspace", None);
        let names = ["Crate", "Crate", "New"];
        let parts = names.iter().enumerate().take(2 + usize::from(of_files));
        let parts = parts.map(|(at, name)| {
            let mut part = settings_instance(format!("{side}-{at}"), *name, "Part", Some(0));
            part.properties.insert("Transparency".into(), json!(at));
            if of_files {
                let id = json!({"_type": "UniqueId", "value": format!("{:032x}", at + 1)});
                part.properties.insert("UniqueId".into(), id);
            }
            part
        });
        encode_settings_bytecode(&settings_document(
            std::iter::once(root).chain(parts).collect(),
        ))
    };
    let store = PathBuf::from("instances/Workspace.renium");
    let [files, studio] = [place(true)?, place(false)?].map(|held| ProjectSnapshot {
        entries: [(store.clone(), SnapshotEntry::file(held))].into(),
    });
    let own = |path: &Path| match &files.entries[path] {
        SnapshotEntry::File(held) => Some(held.clone()),
        _ => None,
    };
    let ids = (|_: &Path| None, own);
    let aligned = super::unlike_rows::with_the_files_ids(&files, &studio, ids);
    let mut args = Fixture::new()?.push_args();
    args.upsert_instances_only = true;
    let sides = [&aligned, &files].map(|side| &side.entries[&store]);
    assert!(common_state::part_of_change(sides, &args)?.is_none());
    Ok(())
}

#[test]
fn a_push_of_an_instance_sends_what_studio_has_otherwise() -> Result<()> {
    use crate::editor::types::{EditorChangeSet, EditorPropertyChange, FoundValues};
    use crate::tests::support::{settings_document, settings_instance};
    let fixture = Fixture::new()?;
    let synced = synced_files(&fixture.context, fixture.bridge.as_ref().unwrap())?;
    let store = PathBuf::from("instances/ReplicatedStorage.renium");
    let service = settings_instance("root", "ReplicatedStorage", "ReplicatedStorage", None);
    let mut decal = settings_instance("Decal", "Decal", "Decal", Some(0));
    decal.properties.extend([
        ("TextureContent".to_string(), json!("rbxassetid://1")),
        ("TexturePack".to_string(), json!("")),
        ("Transparency".to_string(), json!(0.5)),
        (
            "UVScale".to_string(),
            json!({"_type": "Vector2", "x": 2.0, "y": 2.0}),
        ),
        ("ZIndex".to_string(), json!(2)),
    ]);
    decal.attributes.insert("Kept".into(), json!(1));
    let held = encode_settings_bytecode(&settings_document(vec![service, decal]))?;
    let settled = PathMap::from([(store.clone(), Some(synced.keep(&store, &held)?))]);
    let synced = synced.advance(&[], &[], std::iter::empty(), settled)?;
    let place = vec!["ReplicatedStorage".to_string(), "Decal".to_string()];
    let (pack, others) = (
        "TexturePackContent",
        ["TextureContent", "Transparency", "ZIndex"],
    );
    let given = ["TextureContent", pack, "Transparency", "ZIndex"];
    // Studio has what it tells under another name too, and a default.
    let told = json!({
        "Texture": "rbxassetid://1", "TextureContent": "rbxassetid://1", "Transparency": 0.5,
        "ZIndex": 2, "Color3": {"_type": "Color3", "r": 1.0, "g": 0.0, "b": 0.0}, "UVOffset":
        {"_type": "Vector2", "x": 0.0, "y": 0.0}, "Tags": ["Own"],
    });
    let own = ["Color3", "Tags"];
    for (packed, own_places, told, whole, sent, reset) in [
        (
            "",
            Some(vec![]),
            json!({}),
            true,
            &["ZIndex"][..],
            &["UVScale"][..],
        ),
        ("", Some(vec![]), json!({}), false, &["ZIndex"], &[]),
        (
            "",
            Some(vec![place.clone()]),
            told.clone(),
            true,
            &others,
            &own,
        ),
        ("", None, told.clone(), true, &others, &own),
        ("", None, told.clone(), false, &others, &[]),
        ("rbxassetid://5", None, told, true, &given, &own),
        ("", None, Value::Null, true, &given, &[]),
    ] {
        let is_left = own_places == Some(vec![]);
        let values = told.as_object().into_iter().flatten();
        let mut found = FoundValues {
            own_places: own_places.map(HashSet::from_iter),
            values: values
                .map(|(name, value)| (("Decal".into(), name.clone()), Some(value.clone())))
                .collect(),
            told: told
                .is_object()
                .then(|| "Decal".into())
                .into_iter()
                .collect(),
            ..FoundValues::default()
        };
        let mut changes = EditorChangeSet::default();
        changes.property_changes.push(EditorPropertyChange {
            service: "ReplicatedStorage".into(),
            settings_id: Some("Decal".into()),
            path_segments: place.clone(),
            path_ordinals: vec![1, 1],
            class_name: "Decal".into(),
            properties: Map::from_iter([
                ("TextureContent".into(), json!("rbxassetid://1")),
                (pack.into(), json!(packed)),
                ("Transparency".into(), json!(0.5)),
                ("ZIndex".into(), json!(3)),
            ]),
            reset_properties: Vec::new(),
            attributes: Map::from_iter([("Kept".into(), json!(1))]),
            deleted_attributes: Vec::new(),
            attributes_complete: true,
            ..Default::default()
        });
        common_state::leave_held_values(&mut changes, &synced.path, &mut found, whole)?;
        let row = &changes.property_changes[0];
        assert_eq!(
            row.properties.keys().collect::<Vec<_>>(),
            sent,
            "{told}, {whole}"
        );
        assert_eq!(row.reset_properties, reset, "{told}, {whole}");
        assert_eq!(row.attributes_complete, !is_left);
        if whole {
            let left = found.values.keys().map(|(_, name)| name.as_str());
            let left = left
                .filter(|name| !given.contains(name))
                .collect::<BTreeSet<_>>();
            assert_eq!(left, reset.iter().copied().filter(|_| !is_left).collect());
        }
    }
    Ok(())
}

#[test]
fn the_files_take_what_studio_changed_along_without_its_own_changes() -> Result<()> {
    use crate::tests::support::{settings_document, settings_instance};
    let document = |values: &[(&str, Value)], own: bool| {
        let service = settings_instance("root", "ReplicatedStorage", "ReplicatedStorage", None);
        let mut seat = settings_instance("Seat", "Seat", "VehicleSeat", Some(0));
        let values = values
            .iter()
            .map(|(name, value)| (name.to_string(), value.clone()));
        seat.properties.extend(values);
        (seat.attributes).extend(own.then(|| ("Own".to_string(), json!(true))));
        encode_settings_bytecode(&settings_document(vec![service, seat]))
    };
    let both = [("SteerFloat", json!(0.5)), ("Steer", json!(1))];
    // Whether Studio has changes of its own, and whether the stores the push
    // wrote hold only what Studio reported, which it need not show again.
    for (own, reported) in [(true, false), (true, true), (false, false), (false, true)] {
        let fixture = Fixture::new()?;
        let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
        let root = Path::new(&context.root);
        let scopes = [PathBuf::from("src"), PathBuf::from("instances")];
        let store = PathBuf::from("instances/ReplicatedStorage.renium");
        let write =
            |bytes: Vec<u8>| crate::system::files::atomic_write_file(&root.join(&store), &bytes);
        write(document(&[], false)?)?;
        let synced = capture_snapshot(root, &scopes)?;
        remember_pushed(context, bridge, &scopes, &synced)?;
        write(document(&both[..1], false)?)?;
        CAPTURES.with(|slot| slot.borrow_mut().clear());
        let after = document(&both, own)?;
        for studio in [document(&[], own)?, after.clone(), after] {
            let mut held = synced.clone();
            (held.entries).insert(store.clone(), SnapshotEntry::file(studio));
            CAPTURES.with(|slot| slot.borrow_mut().push_back(Box::new(move |_| Ok(held))));
        }
        let of_push = store.clone();
        let at_push = std::rc::Rc::new(std::cell::Cell::new(0));
        let asked = std::rc::Rc::clone(&at_push);
        MUTATION.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |_, mut input| {
                asked.set(capture_requests());
                let mut changes = EditorChangeSet::default();
                let staged = input.args.project.project_root.join(&of_push);
                // A store that is not staged is read from the project.
                let project = input.args.link_project_root.as_ref();
                let project = project.filter(|_| !reported);
                let held = project.map_or(staged.clone(), |root| root.join(&of_push));
                changes.edit_store_values(staged, &held, |document, read| {
                    read(document, &[1])?;
                    (document.instances[1].properties).insert("Steer".into(), json!(1));
                    Ok(true)
                })?;
                let mut summary = summary(true);
                let mark = crate::editor::followers::REPORTED.to_string();
                summary.extend(reported.then_some((mark, json!(true))));
                Ok(StagedPushResult::of(input.written(&mut changes)?, summary))
            }));
        });
        let mut args = fixture.push_args();
        args.replace_studio = false;
        let services = std::slice::from_ref(&fixture.service);
        let answer = push_project_replacement(context, bridge, services, args.clone())?;
        let case = format!("{own} {reported} {answer:?}");
        let read = capture_requests() - at_push.get();
        assert_eq!(read, usize::from(!reported), "{case}");
        assert!(!answer.keys().any(|key| key.starts_with('_')), "{case}");
        let note = answer.get("note").and_then(Value::as_str);
        let left = note.is_some_and(|note| note.contains("left alone"));
        assert_eq!(left, own, "{case}");
        let written = decode_settings_bytecode(&fs::read(root.join(&store))?)?;
        let expected = decode_settings_bytecode(&document(&both, false)?)?;
        assert_eq!(written, expected, "{case}");
        let studio = SnapshotEntry::file(document(&both, own)?);
        let is_held = (bridge.verified_full_pushes.lock_recover())
            .get("push-fixture")
            .is_none_or(|held| held.project.entries.get(&store) == Some(&studio));
        assert!(is_held, "{case}");
        // Nothing is left to send.
        let sent = next_push();
        let answer = push_project_replacement(context, bridge, services, args)?;
        assert!(sent().is_none(), "{case} {answer:?}");
    }
    Ok(())
}

#[test]
fn the_hour_of_a_place_that_rojo_built_is_no_change_of_studio() -> Result<()> {
    use crate::tests::support::{settings_document, settings_instance};
    let document = |values: Value| {
        let mut lighting = settings_instance("root", "Lighting", "Lighting", None);
        lighting.properties = values.as_object().unwrap().clone();
        encode_settings_bytecode(&settings_document(vec![lighting]))
    };
    // Whether the push gives Studio all that the files hold, the hour there, and
    // what is sent.
    for (replace, hour, text, expected) in [
        (false, 14.5, "14:30:00", None),
        (true, 14.5, "14:30:00", None),
        (true, 10.0, "10:00:00", Some("14:30:00")),
    ] {
        let fixture = Fixture::for_service("Lighting")?;
        let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
        let root = Path::new(&context.root);
        let scopes = [PathBuf::from("src"), PathBuf::from("instances")];
        let mut files = capture_snapshot(root, &scopes)?;
        let store = PathBuf::from("instances/Lighting.renium");
        let given = json!({ "Brightness": 3.0, "ClockTime": 14.5 });
        crate::system::files::atomic_write_file(&root.join(&store), &document(given)?)?;
        let studio = json!({ "Brightness": 3.0, "ClockTime": hour, "TimeOfDay": text, "PrioritizeLightingQuality": true });
        (files.entries).insert(store.clone(), SnapshotEntry::file(document(studio)?));
        replace_capture(files);
        let sent = Arc::new(Mutex::new(None));
        let seen = Arc::clone(&sent);
        MUTATION.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |_, input| {
                let changes = input.collected()?;
                let rows = (input.plan.property_removals.iter())
                    .chain(&input.plan.extra_property_changes)
                    .chain(&changes.property_changes)
                    .map(|row| (row.properties.clone(), row.reset_properties.clone()))
                    .collect::<Vec<_>>();
                *seen.lock().unwrap() = Some(rows);
                Ok(StagedPushResult {
                    read: HashSet::new(),
                    generated: ProjectSnapshot::default(),
                    summary: Map::from_iter([("heldForReview".into(), json!(true))]),
                })
            }));
        });
        let mut args = fixture.push_args();
        args.replace_studio = replace;
        let services = std::slice::from_ref(&fixture.service);
        push_project_replacement(context, bridge, services, args)?;
        let sent = sent.lock().unwrap().take();
        let expected = expected.map(|hour| {
            let given = json!({ "Brightness": 3.0, "TimeOfDay": hour });
            vec![(given.as_object().unwrap().clone(), Vec::<String>::new())]
        });
        assert_eq!(sent, expected, "replace {replace}, {text} in Studio");
    }
    Ok(())
}

/// Stores of a version that did not know these values yet.
#[test]
fn a_replacing_push_leaves_values_an_older_store_could_not_tell_of() -> Result<()> {
    use crate::tests::support::{settings_document, settings_instance};
    let item = |name: &str| json!({ "_type": "EnumItem", "name": name });
    for (service, files, studio, sends) in [
        (
            "StarterGui",
            json!({ "ShowDevelopmentGui": false }),
            json!({ "ShowDevelopmentGui": false, "InteractionMode": item("FocusSelection") }),
            false,
        ),
        (
            "Lighting",
            json!({ "Brightness": 3.0, "LightAttenuationMode": item("1") }),
            json!({ "Brightness": 3.0, "LightAttenuationMode": item("Realistic") }),
            false,
        ),
        (
            "Lighting",
            json!({ "Brightness": 3.0, "LightAttenuationMode": item("0") }),
            json!({ "Brightness": 3.0, "LightAttenuationMode": item("Realistic") }),
            true,
        ),
    ] {
        let fixture = Fixture::for_service(service)?;
        let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
        let root = Path::new(&context.root);
        let document = |values: &Value| {
            let mut row = settings_instance("root", service, service, None);
            row.properties = values.as_object().unwrap().clone();
            encode_settings_bytecode(&settings_document(vec![row]))
        };
        let mut held = capture_snapshot(root, &[PathBuf::from("src"), PathBuf::from("instances")])?;
        let store = PathBuf::from(format!("instances/{service}.renium"));
        crate::system::files::atomic_write_file(&root.join(&store), &document(&files)?)?;
        (held.entries).insert(store, SnapshotEntry::file(document(&studio)?));
        replace_capture(held);
        let sent = Arc::new(Mutex::new(false));
        let seen = Arc::clone(&sent);
        MUTATION.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |_, _| {
                *seen.lock().unwrap() = true;
                Ok(StagedPushResult {
                    read: HashSet::new(),
                    generated: ProjectSnapshot::default(),
                    summary: Map::from_iter([("heldForReview".into(), json!(true))]),
                })
            }));
        });
        let mut args = fixture.push_args();
        args.replace_studio = true;
        let services = std::slice::from_ref(&fixture.service);
        push_project_replacement(context, bridge, services, args)?;
        assert_eq!(*sent.lock().unwrap(), sends, "{files} over {studio}");
    }
    Ok(())
}

/// The files removed the last attribute of an instance, which Studio still has.
#[test]
fn a_whole_instance_without_a_value_is_sent_where_it_loses_attributes() -> Result<()> {
    use crate::editor::types::{EditorChangeSet, EditorPropertyChange, FoundValues};
    use crate::tests::support::{settings_document, settings_instance};
    let fixture = Fixture::new()?;
    let synced = synced_files(&fixture.context, fixture.bridge.as_ref().unwrap())?;
    let store = PathBuf::from("instances/ReplicatedStorage.renium");
    let service = settings_instance("root", "ReplicatedStorage", "ReplicatedStorage", None);
    let mut block = settings_instance("Block", "Block", "Part", Some(0));
    let owner = Map::from_iter([("Owner".to_string(), json!("Ann"))]);
    block.attributes = owner.clone();
    let held = encode_settings_bytecode(&settings_document(vec![service, block]))?;
    let settled = PathMap::from([(store.clone(), Some(synced.keep(&store, &held)?))]);
    let synced = synced.advance(&[], &[], std::iter::empty(), settled)?;
    for (is_told, attributes, sent) in [
        (false, Map::new(), true),
        (true, Map::new(), true),
        (true, owner, false),
    ] {
        let case = format!("{is_told} {attributes:?}");
        let mut found = FoundValues {
            own_places: is_told.then(HashSet::new),
            ..FoundValues::default()
        };
        let mut changes = EditorChangeSet::default();
        changes.property_changes.push(EditorPropertyChange {
            service: "ReplicatedStorage".into(),
            settings_id: Some("Block".into()),
            path_segments: vec!["ReplicatedStorage".into(), "Block".into()],
            path_ordinals: vec![1, 1],
            class_name: "Part".into(),
            attributes,
            attributes_complete: true,
            ..Default::default()
        });
        common_state::leave_held_values(&mut changes, &synced.path, &mut found, false)?;
        assert_eq!(changes.property_changes.len(), usize::from(sent), "{case}");
    }
    Ok(())
}

/// Studio changes some values itself as it opens a place that Renium made.
#[test]
fn a_push_says_whether_studio_itself_changed_what_it_left_alone() -> Result<()> {
    let mut fixture = Fixture::new()?;
    (fixture.context.game_id, fixture.context.place_id) = (None, None);
    let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
    let root = Path::new(&context.root);
    let place = root.join("Place.rbxl");
    fs::write(&place, "made")?;
    let identity = PairIdentity {
        local_file: Some(canonical_string(&place)?),
        ..PairIdentity::from_context(context, bridge)?
    };
    write_record(
        context,
        &identity.pair_key(),
        &day_sim::no_record(&identity),
    )?;
    let scopes: [PathBuf; 2] = ["src".into(), "instances".into()];
    super::open_place::remember_place(root, &place, &scopes, &PathMap::new())?;
    let store = "instances/ReplicatedStorage.renium";
    let script = "src/ReplicatedStorage/Mine.luau";
    let says = |paths: &[&str], edited| -> Result<String> {
        fixture.tracker.lock().unwrap().edited = edited;
        let mut left = LeftAlone::default();
        let told = paths.iter().map(|path| (path.into(), "changed".into()));
        left.told = told.collect();
        let services = std::slice::from_ref(&fixture.service);
        let answer = own_changes::unchanged_answer(context, bridge, services, &left)?;
        let note = answer["note"].as_str().unwrap();
        for path in paths {
            assert!(note.contains(path), "{note}");
        }
        Ok(note.split(',').next().unwrap().to_string())
    };
    let itself = "Studio itself changed values when it opened the place";
    let own = "Studio has changes of its own";
    assert_eq!(says(&[store], Some(false))?, itself);
    assert_eq!(says(&[script], Some(false))?, own);
    assert_eq!(says(&[script, store], Some(false))?, own);
    assert_eq!(says(&[store], Some(true))?, own);
    assert_eq!(says(&[store], None)?, own, "an older plugin");
    fs::write(&place, "saved by somebody")?;
    assert_eq!(says(&[store], Some(false))?, own);
    Ok(())
}

#[test]
fn an_edited_value_goes_without_the_one_studio_changes_along() -> Result<()> {
    use crate::editor::types::{EditorChangeSet, EditorPropertyChange, FoundValues};
    use crate::tests::support::{settings_document, settings_instance};
    let fixture = Fixture::new()?;
    let synced = synced_files(&fixture.context, fixture.bridge.as_ref().unwrap())?;
    let store = PathBuf::from("instances/ReplicatedStorage.renium");
    let service = settings_instance("root", "ReplicatedStorage", "ReplicatedStorage", None);
    let mut seat = settings_instance("Seat", "Seat", "VehicleSeat", Some(0));
    seat.properties.extend([
        ("Throttle".to_string(), json!(-1)),
        ("ThrottleFloat".to_string(), json!(-1.0)),
    ]);
    let held = encode_settings_bytecode(&settings_document(vec![service, seat]))?;
    let settled = PathMap::from([(store.clone(), Some(synced.keep(&store, &held)?))]);
    let synced = synced.advance(&[], &[], std::iter::empty(), settled)?;
    // What the files give, what Studio has, and what the push sends.
    for (given, told, sent) in [
        ([Some(1), Some(-1)], [-1, -1], &["Throttle"][..]),
        ([Some(-1), Some(0)], [-1, -1], &["ThrottleFloat"]),
        ([Some(1), Some(1)], [-1, -1], &["Throttle", "ThrottleFloat"]),
        ([Some(1), Some(-1)], [0, 0], &["Throttle", "ThrottleFloat"]),
        ([Some(1), None], [-1, -1], &["Throttle"]),
    ] {
        let names = ["Throttle", "ThrottleFloat"];
        let values = names.iter().zip(told);
        let values = values.map(|(name, value)| {
            let at = ("Seat".to_string(), name.to_string());
            (at, Some(json!(value)))
        });
        let mut found = FoundValues {
            values: values.collect(),
            told: HashSet::from(["Seat".to_string()]),
            ..FoundValues::default()
        };
        let mut changes = EditorChangeSet::default();
        let given = names.iter().zip(given);
        let given = given.filter_map(|(name, value)| Some((name.to_string(), json!(value?))));
        changes.property_changes.push(EditorPropertyChange {
            service: "ReplicatedStorage".into(),
            settings_id: Some("Seat".into()),
            path_segments: vec!["ReplicatedStorage".into(), "Seat".into()],
            path_ordinals: vec![1, 1],
            class_name: "VehicleSeat".into(),
            properties: given.collect(),
            reset_properties: Vec::new(),
            attributes: Map::new(),
            deleted_attributes: Vec::new(),
            attributes_complete: true,
            ..Default::default()
        });
        common_state::leave_held_values(&mut changes, &synced.path, &mut found, true)?;
        let row = &changes.property_changes[0];
        assert_eq!(row.properties.keys().collect::<Vec<_>>(), sent, "{told:?}");
        assert!(row.reset_properties.is_empty(), "{told:?}");
    }
    Ok(())
}

#[test]
fn committed_deferred_failures_survive_full_push_readback_without_masking_other_fields()
-> Result<()> {
    use crate::editor::types::PendingImportFields;
    for mutation in [
        "",
        "unreported",
        "wrong_target",
        "wrong_value",
        "wrong_class",
        "wrong_ordinal",
    ] {
        let fixture = Fixture::new()?;
        let root = Path::new(&fixture.context.root);
        let store = fixture
            .desired
            .entries
            .keys()
            .find(|path| path.extension().is_some_and(|ext| ext == "renium"))
            .unwrap()
            .clone();
        // An empty folder is nothing Studio could hold.
        fs::create_dir_all(root.join("src/ReplicatedStorage/Empty"))?;
        let mut desired = decode_settings_bytecode(&fs::read(root.join(&store))?)?;
        let mut pending = Vec::new();
        for index in 0..33 {
            let id = format!("part{index}");
            let name = format!("Part{index}");
            let mut part =
                SettingsBytecodeInstance::new(id.clone(), name.clone(), "Part".into(), Some(0));
            part.properties.insert("Transparency".into(), json!(0.75));
            part.properties.insert("Anchored".into(), json!(true));
            desired.instances.push(part);
            pending.push(PendingImportFields {
                service: "ReplicatedStorage".into(),
                settings_id: Some(id),
                class_name: "Part".into(),
                path_segments: vec!["ReplicatedStorage".into(), name],
                path_ordinals: vec![1, 1],
                properties: Map::from_iter([("Transparency".into(), json!(0.75))]),
            });
        }
        let bytes = encode_settings_bytecode(&desired)?;
        fs::write(root.join(&store), &bytes)?;
        let mut observed = desired.clone();
        for part in observed.instances.iter_mut().skip(2) {
            part.properties.insert("Transparency".into(), json!(0.0));
        }
        match mutation {
            "unreported" => {
                observed.instances[2]
                    .properties
                    .insert("Anchored".into(), json!(false));
            }
            "wrong_target" => pending[0].settings_id = Some("part1".into()),
            "wrong_value" => {
                pending[0]
                    .properties
                    .insert("Transparency".into(), json!(0.5));
            }
            "wrong_class" => pending[0].class_name = "Folder".into(),
            "wrong_ordinal" => pending[0].path_ordinals[1] = 2,
            _ => {}
        }
        let mut readback = fixture.desired.clone();
        readback.entries.insert(
            store.clone(),
            SnapshotEntry::file(encode_settings_bytecode(&observed)?),
        );
        CAPTURES.with(|slot| slot.borrow_mut().push_back(Box::new(move |_| Ok(readback))));
        MUTATION.with(|slot| *slot.borrow_mut() = Some(Box::new(move |_, request| {
            assert!(request.args.slow_import);
            let mut committed = summary(false);
            committed.insert("supplementalImportPendingWrites".into(), json!(33));
            committed.insert("supplementalImportPendingFields".into(), json!(pending));
            committed.insert("unsupportedProperties".into(), json!(["deferred write failed; the import committed, retry the push to write this field"]));
            Ok(StagedPushResult { read: HashSet::new(), generated:ProjectSnapshot::default(), summary:committed })
        })));
        let result = fixture.push(true);
        if mutation.is_empty() {
            let result = result?;
            assert_eq!(result["supplementalImportPendingWrites"], 33);
            assert_eq!(result["verified"], false);
            assert!(
                result["unsupportedProperties"][0]
                    .as_str()
                    .unwrap()
                    .contains("retry the push")
            );
            let id = result["historyId"].as_str().unwrap();
            assert!(
                root.join(".renium/editor-history/sync")
                    .join(id)
                    .join("entry.rmp")
                    .is_file()
            );
        } else {
            let named = match mutation {
                "unreported" => "ReplicatedStorage.Part0.Anchored (Studio holds false)",
                _ => "ReplicatedStorage.Part0.Transparency (Studio holds 0.0)",
            };
            let result = result?;
            let names = result["unsupportedProperties"].as_array().unwrap();
            assert_eq!(names.len(), 2, "{mutation}: {names:?}");
            assert_eq!(names[0], named, "{mutation}");
            let kept = KnownUnkept::read(unkept_path(
                root,
                &PairIdentity::from_context(&fixture.context, fixture.bridge.as_ref().unwrap())?
                    .pair_key(),
            ))?;
            let actual = encode_settings_bytecode(&observed)?;
            let read = |bytes: &[u8]| Ok(bytes.to_vec());
            let stood_in = |files: &[u8], studio: &[u8]| {
                let mut kept = kept.clone();
                kept.stand_in(&store, || read(files), || read(studio))
            };
            let given = decode_settings_bytecode(&stood_in(&bytes, &actual)?.unwrap())?;
            let mut wanted = observed.clone();
            let (field, _) = names[0].as_str().unwrap().split_once(" (").unwrap();
            let field = field.rsplit('.').next().unwrap();
            wanted.instances[2].properties[field] = desired.instances[2].properties[field].clone();
            assert_eq!(
                given.instances[2].properties,
                wanted.instances[2].properties
            );
            assert!(stood_in(&actual, &actual)?.is_none(), "the files changed");
            if field == "Transparency" {
                // Once the files change the value again, Studio stands for the
                // one that was sent, where the last sync holds that.
                let mut edited = desired.clone();
                edited.instances[2].properties[field] = json!(0.25);
                let edited = encode_settings_bytecode(&edited)?;
                assert!(stood_in(&edited, &actual)?.is_none(), "{mutation}");
                let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
                let paths = std::slice::from_ref(&store);
                remember_pushed(context, bridge, paths, &capture_snapshot(root, paths)?)?;
                let again = decode_settings_bytecode(&stood_in(&edited, &actual)?.unwrap())?;
                assert_eq!(again.instances[2].properties, given.instances[2].properties);
                // Once a sync leaves the files Studio's value, theirs is an edit.
                fs::write(root.join(&store), &actual)?;
                remember_pushed(context, bridge, paths, &capture_snapshot(root, paths)?)?;
                let mut known = KnownUnkept::read(synced_files(context, bridge)?.unkept_path())?;
                let again = known.stand_in(&store, || read(&bytes), || read(&actual))?;
                assert!(again.is_none(), "{mutation}");
                fs::write(root.join(&store), &bytes)?;
            }
        }
        assert_eq!(
            fs::read(root.join(&store))?,
            bytes,
            "pending requested values were lost"
        );
        assert!(!import_settle::pending(&fixture.context));
    }
    Ok(())
}

#[test]
fn a_value_studio_did_not_take_is_sent_and_named_by_every_push_until_it_does() -> Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.context.experience.clone_from(&fixture.context.root);
    let context = &fixture.context;
    let bridge = fixture.bridge.as_ref().unwrap();
    let root = Path::new(&context.root);
    let store = PathBuf::from("instances/ReplicatedStorage.renium");
    let mut document = decode_settings_bytecode(&fs::read(root.join(&store))?)?;
    let mut part =
        SettingsBytecodeInstance::new("part".into(), "Part".into(), "Part".into(), Some(0));
    part.properties = serde_json::from_value(json!({"Transparency": 0.0, "Anchored": false}))?;
    document.instances.push(part);
    let mut holding = |transparency: f64, anchored: bool| {
        let properties = &mut document.instances[2].properties;
        properties.insert("Transparency".into(), json!(transparency));
        properties.insert("Anchored".into(), json!(anchored));
        encode_settings_bytecode(&document)
    };
    let scopes = [PathBuf::from("src"), PathBuf::from("instances")];
    fs::write(root.join(&store), holding(0.0, false)?)?;
    remember_pushed(context, bridge, &scopes, &capture_snapshot(root, &scopes)?)?;
    let files = holding(0.5, true)?;
    fs::write(root.join(&store), &files)?;
    let held = capture_snapshot(root, &scopes)?;
    let mut push = |before: (f64, bool), after: (f64, bool)| {
        let mut studio = |(transparency, anchored)| {
            let mut studio = held.clone();
            let bytes = holding(transparency, anchored)?;
            (studio.entries).insert(store.clone(), SnapshotEntry::file(bytes));
            anyhow::Ok(studio)
        };
        replace_capture(studio(before)?);
        let after = studio(after)?;
        CAPTURES.with(|slot| slot.borrow_mut().push_back(Box::new(move |_| Ok(after))));
        MUTATION.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(|_, input| {
                assert!(input.args.pair_state.is_some());
                Ok(StagedPushResult {
                    read: HashSet::new(),
                    generated: ProjectSnapshot::default(),
                    summary: summary(false),
                })
            }))
        });
        let mut args = fixture.push_args();
        args.replace_studio = false;
        let services = std::slice::from_ref(&fixture.service);
        let answer = push_project_replacement(context, bridge, services, args)?;
        assert_eq!(fs::read(root.join(&store))?, files);
        let sent = MUTATION.with(|slot| slot.borrow_mut().take().is_none());
        let named = answer.get("unsupportedProperties").cloned();
        anyhow::Ok((sent, named.unwrap_or_default()))
    };
    let named = json!(["ReplicatedStorage.Part.Transparency (Studio holds 0.0)"]);
    assert_eq!(push((0.0, false), (0.0, true))?, (true, named.clone()));
    assert_eq!(push((0.0, true), (0.0, true))?, (true, named));
    let setup = Coordinator::default().prepare(context, bridge, writing_pair())?;
    let noted = || unkept_note(root, &setup.key);
    assert!(noted()?.is_some_and(|note| note.contains("Transparency (Studio holds 0.0)")));
    // What nothing can read of Studio is what it took, not what the files have.
    let state = synced_files(context, bridge)?.path;
    let taken = last_synced_store(&state, &fixture.service).unwrap();
    let taken = &decode_settings_bytecode(&taken)?.instances[2];
    assert_eq!(taken.properties["Transparency"], json!(0.0));
    assert_eq!(taken.properties["Anchored"], json!(true));
    assert_eq!(push((0.0, true), (0.5, true))?, (true, Value::Null));
    assert_eq!(noted()?, None);
    assert_eq!(push((0.5, true), (0.5, true))?, (false, Value::Null));
    // Studio's own change since is Studio's.
    assert_eq!(push((0.0, true), (0.0, true))?, (false, Value::Null));
    Ok(())
}

/// Such a value differs for good, as the project has it: no push calls it one
/// that Studio did not take, and what the files have of it stays theirs.
#[test]
fn a_push_names_no_value_that_a_filter_leaves_to_studio() -> Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.context.experience.clone_from(&fixture.context.root);
    let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
    let root = Path::new(&context.root);
    let store = PathBuf::from("instances/ReplicatedStorage.renium");
    let empty = decode_settings_bytecode(&fs::read(root.join(&store))?)?;
    let holding = |transparency: f64, held: f64, reflectance: f64| {
        let mut document = empty.clone();
        for name in ["Part", "Other"] {
            let id = name.to_lowercase();
            let mut part = SettingsBytecodeInstance::new(id, name.into(), "Part".into(), Some(0));
            part.properties
                .insert("Transparency".into(), json!(transparency));
            part.properties
                .insert("Reflectance".into(), json!(reflectance));
            part.attributes.insert("Held".into(), json!(held));
            document.instances.push(part);
        }
        encode_settings_bytecode(&document)
    };
    let scopes = [PathBuf::from("src"), PathBuf::from("instances")];
    fs::write(root.join(&store), holding(0.0, 0.0, 0.0)?)?;
    let (files, there) = (holding(0.5, 0.5, 0.5)?, holding(0.0, 0.0, 0.5)?);
    let setup = Coordinator::default().prepare(context, bridge, writing_pair())?;
    let push = |filters: Value, direction: &str| {
        let filters = filters.as_array().unwrap().iter().map(|filter| {
            let mut filter = filter.clone();
            filter["direction"] = json!(direction);
            filter
        });
        let project = json!({"schemaVersion": 1, "filters": filters.collect::<Vec<_>>()});
        fs::write(root.join("renium.project.jsonc"), project.to_string())?;
        fs::write(root.join(&store), holding(0.0, 0.0, 0.0)?)?;
        remember_pushed(context, bridge, &scopes, &capture_snapshot(root, &scopes)?)?;
        let mut studio = capture_snapshot(root, &scopes)?;
        fs::write(root.join(&store), &files)?;
        replace_capture(studio.clone());
        (studio.entries).insert(store.clone(), SnapshotEntry::file(there.clone()));
        CAPTURES.with(|slot| slot.borrow_mut().push_back(Box::new(move |_| Ok(studio))));
        MUTATION.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(|_, _| {
                Ok(StagedPushResult {
                    read: HashSet::new(),
                    generated: ProjectSnapshot::default(),
                    summary: summary(false),
                })
            }))
        });
        let mut args = fixture.push_args();
        args.replace_studio = false;
        let services = std::slice::from_ref(&fixture.service);
        let answer = push_project_replacement(context, bridge, services, args)?;
        assert!(MUTATION.with(|slot| slot.borrow_mut().take().is_none()));
        assert_eq!(fs::read(root.join(&store))?, files);
        // A pull takes nothing of it for a change of Studio's.
        let mut known = KnownUnkept::read(synced_files(context, bridge)?.unkept_path())?;
        let stood = known.stand_in(&store, || Ok(files.clone()), || Ok(there.clone()))?;
        let stood = decode_settings_bytecode(&stood.context("Studio's values stand")?)?;
        for row in &stood.instances[2..] {
            let held = [&row.properties["Transparency"], &row.attributes["Held"]];
            assert_eq!(
                held,
                [&json!(0.5); 2],
                "{filters:?}",
                filters = project["filters"]
            );
        }
        let named = answer
            .get("unsupportedProperties")
            .cloned()
            .unwrap_or_default();
        let noted = unkept_note(root, &setup.key)?.unwrap_or_default();
        for name in [
            "Part.Transparency",
            "Other.Transparency",
            "Part.Held",
            "Other.Held",
        ] {
            let is_named = named.to_string().contains(name);
            assert_eq!(noted.contains(name), is_named, "{named} {noted}");
        }
        anyhow::Ok(named)
    };
    let of = |names: &[&str]| -> Value {
        let named = names
            .iter()
            .map(|name| format!("ReplicatedStorage.{name} (Studio holds 0.0)"));
        named.collect()
    };
    let all = [
        "Other.Held",
        "Other.Transparency",
        "Part.Held",
        "Part.Transparency",
    ];
    for (filters, named) in [
        (json!([]), of(&all)),
        (
            json!([{"property": "Transparency"}]),
            of(&["Other.Held", "Part.Held"]),
        ),
        (
            json!([{"attribute": "Held"}]),
            of(&["Other.Transparency", "Part.Transparency"]),
        ),
        (
            json!([{"property": "Transparency"}, {"attribute": "Held"}]),
            Value::Null,
        ),
        (
            json!([{"property": "Transparency", "name": "Part"}, {"attribute": "Held", "name": "Part"}]),
            of(&["Other.Held", "Other.Transparency"]),
        ),
        // Once no filter does, it is a value as any other.
        (json!([]), of(&all)),
    ] {
        assert_eq!(
            push(filters.clone(), "files-to-studio")?,
            named,
            "{filters}"
        );
    }
    let studio_to_files = json!([{"property": "Transparency"}, {"attribute": "Held"}]);
    assert_eq!(push(studio_to_files, "studio-to-files")?, of(&all));
    Ok(())
}

#[test]
fn files_remove_and_rename_an_instance_with_a_value_studio_did_not_take() -> Result<()> {
    for renames in [false, true] {
        let mut fixture = Fixture::new()?;
        fixture.context.experience.clone_from(&fixture.context.root);
        let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
        let root = Path::new(&context.root);
        let store = PathBuf::from("instances/ReplicatedStorage.renium");
        let without = fs::read(root.join(&store))?;
        let holding = |name: &str, transparency: f64| {
            let mut document = decode_settings_bytecode(&without)?;
            let mut part =
                SettingsBytecodeInstance::new("part".into(), name.into(), "Part".into(), Some(0));
            (part.properties).insert("Transparency".into(), json!(transparency));
            document.instances.push(part);
            encode_settings_bytecode(&document)
        };
        let scopes = [PathBuf::from("src"), PathBuf::from("instances")];
        fs::write(root.join(&store), holding("Part", 0.0)?)?;
        remember_pushed(context, bridge, &scopes, &capture_snapshot(root, &scopes)?)?;
        let held = capture_snapshot(root, &scopes)?;
        let push = |files: &[u8], before: Vec<u8>, after: Vec<u8>| {
            fs::write(root.join(&store), files)?;
            let studio = |bytes: Vec<u8>| {
                let mut studio = held.clone();
                (studio.entries).insert(store.clone(), SnapshotEntry::file(bytes));
                studio
            };
            replace_capture(studio(before));
            let after = studio(after);
            CAPTURES.with(|slot| slot.borrow_mut().push_back(Box::new(move |_| Ok(after))));
            MUTATION.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(|_, _| {
                    Ok(StagedPushResult {
                        read: HashSet::new(),
                        generated: ProjectSnapshot::default(),
                        summary: summary(false),
                    })
                }))
            });
            let mut args = fixture.push_args();
            args.replace_studio = false;
            let services = std::slice::from_ref(&fixture.service);
            let answer = push_project_replacement(context, bridge, services, args)?;
            CAPTURES.with(|slot| slot.borrow_mut().clear());
            let sent = MUTATION.with(|slot| slot.borrow_mut().take().is_none());
            anyhow::Ok((sent, answer))
        };
        let (sent, answer) = push(
            &holding("Part", 0.5)?,
            holding("Part", 0.0)?,
            holding("Part", 0.0)?,
        )?;
        let named = json!(["ReplicatedStorage.Part.Transparency (Studio holds 0.0)"]);
        assert_eq!((sent, &answer["unsupportedProperties"]), (true, &named));
        let (files, after) = match renames {
            true => (holding("Other", 0.5)?, holding("Other", 0.0)?),
            false => (without.clone(), without.clone()),
        };
        // A pull and Live Sync take nothing of that for a change of Studio's.
        let mut known = KnownUnkept::read(synced_files(context, bridge)?.unkept_path())?;
        let there = || holding("Part", 0.0);
        let stood = known.stand_in(&store, || Ok(files.clone()), there)?;
        let stood = decode_settings_bytecode(&stood.context("Studio's value stands")?)?;
        assert_eq!(stood.instances[2].properties["Transparency"], json!(0.5));
        let (sent, answer) = push(&files, holding("Part", 0.0)?, after)?;
        assert!(sent, "renames {renames}: {answer:?}");
        let note = unkept_note(
            root,
            &PairIdentity::from_context(context, bridge)?.pair_key(),
        )?;
        let named = |name: &str| note.as_ref().is_some_and(|note| note.contains(name));
        assert!(!named("Storage.Part"), "renames {renames}: {note:?}");
        assert_eq!(named("Storage.Other"), renames, "{note:?}");
    }
    Ok(())
}

#[test]
fn live_sync_follows_an_instance_with_a_value_studio_did_not_take() -> Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.context.experience.clone_from(&fixture.context.root);
    let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
    let root = Path::new(&context.root);
    let store = PathBuf::from("instances/ReplicatedStorage.renium");
    let without = fs::read(root.join(&store))?;
    let holding = |name: &str, transparency: f64| {
        let mut document = decode_settings_bytecode(&without)?;
        let mut part =
            SettingsBytecodeInstance::new("part".into(), name.into(), "Part".into(), Some(0));
        (part.properties).insert("Transparency".into(), json!(transparency));
        document.instances.push(part);
        encode_settings_bytecode(&document)
    };
    let scopes = [PathBuf::from("src"), PathBuf::from("instances")];
    let synced = capture_snapshot(root, &scopes)?;
    remember_pushed(context, bridge, &scopes, &synced)?;
    let coordinator = Coordinator::default();
    let setup = coordinator.prepare(context, bridge, writing_pair())?;
    let mut record = load_record(context, &setup.key)?.unwrap();
    record.baseline = Some(StoredSnapshot::write(root, &setup.key, &synced)?);
    write_record(context, &setup.key, &record)?;
    let push = |files: &[u8], made: u32| {
        fs::write(root.join(&store), files)?;
        MUTATION.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |_, _| {
                let mut summary = summary(false);
                summary.insert("instanceCreated".into(), json!(made));
                Ok(StagedPushResult {
                    read: HashSet::new(),
                    generated: ProjectSnapshot::default(),
                    summary,
                })
            }))
        });
        let paths = std::slice::from_ref(&store);
        let pushed =
            coordinator.push_editor_changes(context, &setup.key, bridge, paths, (None, None))?;
        assert!(MUTATION.with(|slot| slot.borrow_mut().take().is_none()));
        anyhow::Ok(pushed.summary)
    };
    let mut studio = synced.clone();
    (studio.entries).insert(store.clone(), SnapshotEntry::file(holding("Part", 0.0)?));
    replace_capture(studio);
    let told = push(&holding("Part", 0.5)?, 1)?;
    let named = json!(["ReplicatedStorage.Part.Transparency (Studio holds 0.0)"]);
    assert_eq!(told["unsupportedProperties"], named);
    push(&holding("Other", 0.5)?, 0)?;
    let note = unkept_note(root, &setup.key)?.context("the value is still known")?;
    assert!(
        note.contains("ReplicatedStorage.Other.Transparency"),
        "{note}"
    );
    assert!(!note.contains("Storage.Part"), "{note}");
    push(&without, 0)?;
    assert_eq!(unkept_note(root, &setup.key)?, None);
    Ok(())
}

#[test]
fn live_sync_reads_nothing_back_after_a_new_folder_of_scripts() -> Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.context.experience.clone_from(&fixture.context.root);
    let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
    let root = Path::new(&context.root);
    let scopes = [PathBuf::from("src"), PathBuf::from("instances")];
    let synced = capture_snapshot(root, &scopes)?;
    remember_pushed(context, bridge, &scopes, &synced)?;
    let coordinator = Coordinator::default();
    let setup = coordinator.prepare(context, bridge, writing_pair())?;
    let mut record = load_record(context, &setup.key)?.unwrap();
    record.baseline = Some(StoredSnapshot::write(root, &setup.key, &synced)?);
    write_record(context, &setup.key, &record)?;
    let folder = PathBuf::from("src/ReplicatedStorage/Made");
    fs::create_dir_all(root.join(&folder))?;
    for name in ["init.luau", "In.luau"] {
        fs::write(root.join(&folder).join(name), "return 1\n")?;
    }
    MUTATION.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(|_, _| {
            let mut summary = summary(false);
            summary.insert("instanceCreated".into(), json!(2));
            summary.insert("sourceVerified".into(), json!(2));
            Ok(StagedPushResult {
                read: HashSet::new(),
                generated: ProjectSnapshot::default(),
                summary,
            })
        }));
    });
    CAPTURES.with(|slot| slot.borrow_mut().clear());
    replace_capture(synced);
    let paths = [&folder, &folder.join("init.luau"), &folder.join("In.luau")].map(Clone::clone);
    coordinator.push_editor_changes(context, &setup.key, bridge, &paths, (None, None))?;
    assert!(MUTATION.with(|slot| slot.borrow_mut().take().is_none()));
    assert_eq!(CAPTURES.with(|slot| slot.borrow_mut().drain(..).count()), 1);
    Ok(())
}

/// An instance is the one that has its id, also where a twin of it holds now
/// what it held before.
#[test]
fn a_filter_keeps_out_each_of_two_twins_that_swapped_what_it_names() -> Result<()> {
    use super::kept_out::LeftOut;
    use crate::tests::support::{settings_document as document_of, settings_instance};
    let mut fixture = Fixture::new()?;
    fixture.context.experience.clone_from(&fixture.context.root);
    let root = Path::new(&fixture.context.root);
    let filter = json!({"tag": "Draft", "direction": "files-to-studio"});
    let project = json!({"schemaVersion": 1, "filters": [filter]});
    fs::write(root.join("renium.project.jsonc"), project.to_string())?;
    let path = PathBuf::from("instances/ReplicatedStorage.renium");
    let side = |twins: [Value; 2]| {
        let service = "ReplicatedStorage";
        let mut rows = vec![settings_instance(service, service, service, None)];
        for (at, values) in twins.into_iter().enumerate() {
            let mut row = settings_instance(format!("debug:0_{at}"), "Twin", "Part", Some(0));
            row.properties = values.as_object().unwrap().clone();
            rows.push(row);
        }
        let store = encode_settings_bytecode(&document_of(rows))?;
        let entries = [(path.clone(), SnapshotEntry::file(store))];
        anyhow::Ok(ProjectSnapshot {
            entries: entries.into_iter().collect(),
        })
    };
    let draft = json!({"Tags": ["Draft"], "Transparency": 0.25});
    let last = side([draft.clone(), json!({"Transparency": 0.5})])?;
    let files = side([json!({"Transparency": 0.75}), draft])?;
    let differences = HashSet::from([path.clone()]);
    let left = LeftOut::of(&fixture.context, [&last, &files], &differences)?;
    let left = left.context("a filter keeps something out")?;
    let rows = |side: &ProjectSnapshot| {
        let rows = settings_document(side.entries.get(&path))?.instances;
        let rows = rows
            .into_iter()
            .map(|row| (row.settings_id, row.properties));
        anyhow::Ok(rows.collect::<BTreeMap<_, _>>())
    };
    assert_eq!(rows(&left.both)?, rows(&last)?);
    Ok(())
}

#[test]
fn what_filters_keep_out_of_a_push_stays_the_files_work() -> Result<()> {
    for replaces in [false, true] {
        let mut fixture = Fixture::new()?;
        fixture.context.experience.clone_from(&fixture.context.root);
        let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
        let root = Path::new(&context.root);
        let filter = |action: &str, key: &str, value: &str| json!({"action": action, "direction": "files-to-studio", key: value});
        let project = json!({"schemaVersion": 1, "filters": [
            filter("ignore", "name", "Guarded"), filter("ignore", "class", "ModuleScript"),
            filter("include", "name", "Shared"),
        ]});
        fs::write(root.join("renium.project.jsonc"), project.to_string())?;
        let store = PathBuf::from("instances/ReplicatedStorage.renium");
        let empty = decode_settings_bytecode(&fs::read(root.join(&store))?)?;
        // (id, name, class, what holds it, Reflectance)
        let holding = |rows: &[(&str, &str, &str, usize, f64)]| {
            let mut document = empty.clone();
            for (id, name, class, parent, value) in rows {
                let [id, name, class] = [id, name, class].map(|text| (*text).to_string());
                let mut row = SettingsBytecodeInstance::new(id, name, class.clone(), Some(*parent));
                if class == "Part" {
                    row.properties.insert("Reflectance".into(), json!(value));
                }
                document.instances.push(row);
            }
            encode_settings_bytecode(&document)
        };
        let script = |name: &str| PathBuf::from(format!("src/ReplicatedStorage/{name}.luau"));
        let write = |name: &str, text: &str| fs::write(root.join(script(name)), text);
        let modules = [
            ("code", "Code", "ModuleScript", 0, 0.0),
            ("shared", "Shared", "ModuleScript", 0, 0.0),
        ];
        let parts = [
            ("guarded", "Guarded", "Part", 0, 0.0),
            ("open", "Open", "Part", 0, 0.0),
            ("other", "Other", "Part", 0, 0.0),
        ];
        fs::write(
            root.join(&store),
            holding(&[&modules[..], &parts].concat())?,
        )?;
        write("Code", "return 1\n")?;
        write("Shared", "return 1\n")?;
        let scopes = [PathBuf::from("src"), PathBuf::from("instances")];
        let mut studio = capture_snapshot(root, &scopes)?;
        remember_pushed(context, bridge, &scopes, &studio)?;
        let edited = [
            ("open", "Open", "Part", 0, 0.25),
            ("new", "Guarded", "Folder", 1, 0.0),
            ("below", "Below", "Part", 5, 0.25),
        ];
        let files = holding(&[&modules[..], &edited].concat())?;
        fs::write(root.join(&store), &files)?;
        write("Code", "return 2\n")?;
        write("Shared", "return 2\n")?;
        write("New", "return 2\n")?;
        let held = Rc::new(RefCell::new(None));
        for is_first in [true, false] {
            replace_capture(studio.clone());
            let told = Rc::clone(&held);
            CAPTURES.with(|slot| {
                let read = move |_: &BoundContext| Ok(told.borrow().clone().unwrap());
                slot.borrow_mut().push_back(Box::new(read));
            });
            let sent = Rc::clone(&held);
            MUTATION.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move |_, input| {
                    *sent.borrow_mut() = input.merged.map(|merged| merged.clone());
                    Ok(StagedPushResult {
                        read: HashSet::new(),
                        generated: ProjectSnapshot::default(),
                        summary: summary(false),
                    })
                }))
            });
            let mut args = fixture.push_args();
            args.replace_studio = replaces;
            let services = std::slice::from_ref(&fixture.service);
            let answer = push_project_replacement(context, bridge, services, args)?;
            let went = MUTATION.with(|slot| slot.borrow_mut().take().is_none());
            assert_eq!(went, is_first, "replaces {replaces}: {answer:?}");
            assert_eq!(answer["ok"], true, "replaces {replaces}: {answer:?}");
            assert_eq!(answer.get("unsupportedProperties"), None, "{answer:?}");
            assert_eq!(fs::read(root.join(&store))?, files);
            studio = held.borrow().clone().context("the push says what goes")?;
            let text = |name: &str| match studio.entries.get(script(name)) {
                Some(SnapshotEntry::File(text)) => Some(text.to_vec()),
                _ => None,
            };
            assert_eq!(text("Code").unwrap(), b"return 1\n");
            assert_eq!(text("Shared").unwrap(), b"return 2\n");
            assert_eq!(text("New"), None);
            let there = settings_document(studio.entries.get(&store))?;
            let mut there = (there.instances.iter().skip(2))
                .map(|row| {
                    (
                        &*row.settings_id,
                        row.properties.get("Reflectance").cloned(),
                    )
                })
                .collect::<Vec<_>>();
            there.sort_by_key(|(id, _)| *id);
            let [none, some] = [0.0, 0.25].map(|value| Some(json!(value)));
            let wanted = [
                ("code", None),
                ("guarded", none),
                ("open", some),
                ("shared", None),
            ];
            assert_eq!(there, wanted, "replaces {replaces}");
            let synced = synced_files(context, bridge)?;
            let last = decode_settings_bytecode(&synced.kept(&store).unwrap())?;
            assert!(
                last.instances
                    .iter()
                    .any(|row| row.settings_id == "guarded")
            );
            assert!(last.instances.iter().all(|row| row.settings_id != "new"));
            assert!(super::file_edits::held_at_last_sync(
                &synced,
                &script("New"),
                None
            ));
            let code = Some(&SnapshotEntry::file(b"return 1\n"));
            assert!(super::file_edits::held_at_last_sync(
                &synced,
                &script("Code"),
                code
            ));
        }
    }
    Ok(())
}

/// Studio numbers its instances itself. What a filter leaves there stays in the
/// folder that the files have too, and no push makes that one twice.
#[test]
fn what_a_filter_leaves_in_studio_stays_in_the_folder_of_the_files() -> Result<()> {
    use crate::tests::support::{settings_document as document_of, settings_instance};

    let mut wrong = Vec::new();
    for (replaces, knows) in [(false, true), (true, false), (true, true)] {
        let mut fixture = Fixture::new()?;
        fixture.context.experience.clone_from(&fixture.context.root);
        let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
        let root = Path::new(&context.root);
        let project = json!({"schemaVersion": 1, "filters": [{"tag": "StudioOnly"}]});
        fs::write(root.join("renium.project.jsonc"), project.to_string())?;
        let store = PathBuf::from("instances/ReplicatedStorage.renium");
        let holding = |number: &str, value: f64, others: &[&str]| {
            let id = |at: usize| format!("{number}:{at}");
            let service = "ReplicatedStorage";
            let root = if number == "debug" { "1" } else { service };
            let mut rows = vec![
                settings_instance(root, service, service, None),
                settings_instance(id(1), "Props", "Folder", Some(0)),
                settings_instance(id(2), "Crate", "Part", Some(1)),
                settings_instance(id(3), "Sign", "Part", Some(1)),
            ];
            rows[2]
                .properties
                .insert("Reflectance".into(), json!(value));
            for (at, name) in others.iter().enumerate() {
                let mut row = settings_instance(id(at + 4), *name, "Folder", Some(1));
                if *name == "Guarded" {
                    row.properties.insert("Tags".into(), json!(["StudioOnly"]));
                }
                rows.push(row);
            }
            encode_settings_bytecode(&document_of(rows))
        };
        fs::write(root.join(&store), holding("editor", 0.0, &[])?)?;
        let scopes = [PathBuf::from("src"), PathBuf::from("instances")];
        let mut studio = capture_snapshot(root, &scopes)?;
        if knows {
            remember_pushed(context, bridge, &scopes, &studio)?;
        }
        let there = holding("debug", 0.0, &["Guarded", "Plain"])?;
        (studio.entries).insert(store.clone(), SnapshotEntry::file(there));
        fs::write(root.join(&store), holding("editor", 0.5, &["New"])?)?;
        replace_capture(studio);
        let sent = Rc::new(RefCell::new(None::<ProjectSnapshot>));
        let told = Rc::clone(&sent);
        CAPTURES.with(|slot| {
            let read = move |_: &BoundContext| Ok(told.borrow().clone().unwrap());
            slot.borrow_mut().push_back(Box::new(read));
        });
        let told = Rc::clone(&sent);
        MUTATION.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |_, input| {
                *told.borrow_mut() = input.merged.map(|merged| merged.clone());
                Ok(StagedPushResult {
                    read: HashSet::new(),
                    generated: ProjectSnapshot::default(),
                    summary: summary(false),
                })
            }))
        });
        let mut args = fixture.push_args();
        args.replace_studio = replaces;
        let services = std::slice::from_ref(&fixture.service);
        let answer = push_project_replacement(context, bridge, services, args);
        MUTATION.with(|slot| slot.borrow_mut().take());
        let merged = sent.borrow_mut().take();
        let merged = merged
            .as_ref()
            .and_then(|merged| merged.entries.get(&store));
        let merged = settings_document(merged)?;
        let rows = merged.instances.iter().skip(1).map(|row| {
            let above = row.parent_index.map(|above| &*merged.instances[above].name);
            format!("{}.{}", above.unwrap_or_default(), row.name)
        });
        let mut rows = rows.collect::<Vec<_>>();
        rows.sort_unstable();
        let mut wanted = vec!["Props.Crate", "Props.Guarded", "Props.New", "Props.Sign"];
        wanted.push("ReplicatedStorage.Props");
        if !replaces {
            wanted.insert(3, "Props.Plain");
        }
        if rows != wanted || answer.is_err() {
            wrong.push(format!(
                "replaces {replaces}, knows {knows}: {rows:?} {answer:?}"
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}

#[test]
fn live_sync_leaves_to_the_files_what_filters_keep_from_studio() -> Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.context.experience.clone_from(&fixture.context.root);
    let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
    let root = Path::new(&context.root);
    let filter = |action: &str, key: &str, value: &str| json!({"action": action, "direction": "files-to-studio", key: value});
    let project = json!({"schemaVersion": 1, "filters": [
        filter("ignore", "name", "Guarded"), filter("ignore", "class", "ModuleScript"),
        filter("include", "name", "Shared"),
    ]});
    fs::write(root.join("renium.project.jsonc"), project.to_string())?;
    let store = PathBuf::from("instances/ReplicatedStorage.renium");
    let empty = decode_settings_bytecode(&fs::read(root.join(&store))?)?;
    // (id, name, class, what holds it, Reflectance)
    let holding = |rows: &[(&str, &str, &str, usize, f64)]| {
        let mut document = empty.clone();
        for (id, name, class, parent, value) in rows {
            let [id, name, class] = [id, name, class].map(|text| (*text).to_string());
            let mut row = SettingsBytecodeInstance::new(id, name, class.clone(), Some(*parent));
            if class == "Part" {
                row.properties.insert("Reflectance".into(), json!(value));
            }
            document.instances.push(row);
        }
        encode_settings_bytecode(&document)
    };
    let script = |name: &str| PathBuf::from(format!("src/ReplicatedStorage/{name}.luau"));
    let write = |name: &str, text: &str| {
        crate::system::files::atomic_write_file(&root.join(script(name)), text.as_bytes())
    };
    let modules = |folder| {
        [
            ("code", "Code", "ModuleScript", 0, 0.0),
            ("shared", "Shared", "ModuleScript", 0, 0.0),
            ("box", folder, "Folder", 0, 0.0),
            ("inner", "Inner", "ModuleScript", 4, 0.0),
        ]
    };
    let guarded = ("guarded", "Guarded", "Part", 0, 0.0);
    let open = |value| ("open", "Open", "Part", 0, value);
    let made = |value| ("made", "Made", "Part", 0, value);
    let stored = |parts: &[(&str, &str, &str, usize, f64)]| {
        holding(&[&modules("Crate")[..], parts].concat())
    };
    fs::write(
        root.join(&store),
        holding(&[&modules("Box")[..], &[guarded, open(0.0)]].concat())?,
    )?;
    for name in ["Code", "Shared", "Box/Inner"] {
        write(name, "return 1\n")?;
    }
    let scopes = [PathBuf::from("src"), PathBuf::from("instances")];
    let synced = capture_snapshot(root, &scopes)?;
    remember_pushed(context, bridge, &scopes, &synced)?;
    let coordinator = Coordinator::default();
    let mut setup = coordinator.prepare(context, bridge, writing_pair())?;
    let key = setup.key.clone();
    let mut record = load_record(context, &key)?.unwrap();
    record.baseline = Some(StoredSnapshot::write(root, &key, &synced)?);
    write_record(context, &key, &record)?;
    let last = || -> Result<ProjectSnapshot> {
        let record = load_record(context, &key)?.unwrap();
        record.baseline.unwrap().load(root, &key)
    };
    let values = |entry: Option<&SnapshotEntry>| -> Result<Vec<(String, f64)>> {
        let document = settings_document(entry)?;
        let parts = (document.instances.iter()).filter_map(|row| {
            let value = row.properties.get("Reflectance")?.as_f64()?;
            Some((row.name.clone(), value))
        });
        let mut parts = parts.collect::<Vec<_>>();
        parts.sort_by(|left, right| left.0.cmp(&right.0));
        Ok(parts)
    };
    let holds = |when: &str, files: &[(&str, f64)], synced: &[(&str, f64)]| -> Result<()> {
        let named = |parts: &[(&str, f64)]| {
            let parts = parts
                .iter()
                .map(|(name, value)| ((*name).to_string(), *value));
            parts.collect::<Vec<_>>()
        };
        let here = capture_snapshot(root, &scopes)?;
        assert_eq!(values(here.entries.get(&store))?, named(files), "{when}");
        let last = last()?;
        assert_eq!(values(last.entries.get(&store))?, named(synced), "{when}");
        for (name, text, known) in [
            ("Code", Some(2), Some(1)),
            ("Shared", Some(2), Some(2)),
            ("New", Some(2), None),
            ("Crate/Inner", Some(2), Some(1)),
            ("Box/Inner", None, None),
        ] {
            let held = |number: Option<i32>| {
                number.map(|number| SnapshotEntry::file(format!("return {number}\n")))
            };
            let sides = [&here, &last].map(|side| side.entries.get(script(name)).cloned());
            assert!(sides == [held(text), held(known)], "{when}: {name}");
        }
        Ok(())
    };

    fs::write(root.join(&store), stored(&[open(0.25)])?)?;
    fs::remove_dir_all(root.join("src/ReplicatedStorage/Box"))?;
    for name in ["Code", "Shared", "New", "Crate/Inner"] {
        write(name, "return 2\n")?;
    }
    let after = stored(&[guarded, open(0.25), made(0.0)])?;
    MUTATION.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |_, input| {
            assert!(input.plan.instance_deletes.is_empty());
            let changes = input.collected()?;
            let sent = (changes.source_changes.iter())
                .map(|change| (change.settings_id.as_deref(), change.source.as_deref()))
                .collect::<Vec<_>>();
            let places = (changes.source_changes.iter())
                .map(|change| (change.path_segments.join("."), change.settings_id.clone()))
                .collect::<Vec<_>>();
            let moved = (Some("inner"), Some("return 1\n"));
            let edited = (Some("shared"), Some("return 2\n"));
            assert_eq!(sent, [moved, edited], "{places:?}");
            let store = PathBuf::from("instances/ReplicatedStorage.renium");
            assert!(input.kept_stores.contains(&store));
            Ok(StagedPushResult {
                read: HashSet::new(),
                generated: ProjectSnapshot {
                    entries: [(store, SnapshotEntry::file(after))].into_iter().collect(),
                },
                summary: summary(false),
            })
        }));
    });
    let is_sent = || MUTATION.with(|slot| slot.borrow().is_none());
    // The store is not named: a script says nothing of what it is.
    let scripts = ["Code", "Shared", "New", "Crate/Inner", "Box/Inner"].map(script);
    let push = |paths: &[PathBuf]| {
        coordinator.push_editor_changes(context, &key, bridge, paths, (None, None))
    };
    let pushed = push(&scripts)?;
    assert!(is_sent());
    let files = [("Made", 0.0), ("Open", 0.25)];
    let synced = [("Guarded", 0.0), ("Made", 0.0), ("Open", 0.25)];
    holds("sent", &files, &synced)?;
    let here = capture_snapshot(root, &scopes)?;
    for path in scripts.iter().chain([&store]) {
        let held = here.entries.get(path).map(super::entry_publish_state);
        assert!(
            pushed.accepted.get(root.join(path)) == Some(&held),
            "{}",
            path.display()
        );
    }

    let none: Mutation = Box::new(|_, _| bail!("nothing is to be sent"));
    MUTATION.with(|slot| *slot.borrow_mut() = Some(none));
    let pushed = push(&[&scripts[..], std::slice::from_ref(&store)].concat())?;
    assert_eq!(pushed.summary["unchanged"], true);
    holds("sent again", &files, &synced)?;

    // Studio changes a part of its own in the same store.
    let studio = |parts: &[(&str, &str, &str, usize, f64)]| -> Result<ProjectSnapshot> {
        let mut studio = last()?;
        // A start reads services, not the folders they are in.
        (studio.entries).retain(|path, _| !scopes.contains(path));
        (studio.entries).insert(store.clone(), SnapshotEntry::file(stored(parts)?));
        Ok(studio)
    };
    replace_capture(studio(&[guarded, open(0.5), made(0.0)])?);
    coordinator.reconcile_with_gate_held(context, bridge, &mut setup)?;
    assert_eq!(setup.error, None);
    assert!(!is_sent());
    let files = [("Made", 0.0), ("Open", 0.5)];
    let synced = [("Guarded", 0.0), ("Made", 0.0), ("Open", 0.5)];
    holds("started", &files, &synced)?;
    assert!(setup.unsynced_paths.contains(&store));

    fs::write(root.join(&store), stored(&[open(0.5), made(0.75)])?)?;
    replace_capture(studio(&[guarded, open(0.125), made(0.0)])?);
    let now = studio(&[guarded, open(0.125), made(0.75)])?;
    CAPTURES.with(|slot| slot.borrow_mut().push_back(Box::new(|_| Ok(now))));
    MUTATION.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(|_, input| {
            assert!(input.plan.instance_deletes.is_empty());
            assert!(input.collected()?.source_changes.is_empty());
            Ok(StagedPushResult {
                read: HashSet::new(),
                generated: ProjectSnapshot::default(),
                summary: summary(false),
            })
        }));
    });
    coordinator.reconcile_with_gate_held(context, bridge, &mut setup)?;
    assert_eq!(setup.error, None);
    assert!(is_sent());
    let files = [("Made", 0.75), ("Open", 0.125)];
    let synced = [("Guarded", 0.0), ("Made", 0.75), ("Open", 0.125)];
    holds("started with edits of both", &files, &synced)
}

#[test]
fn a_held_push_goes_where_a_value_studio_did_not_take_is_in_no_store() -> Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.context.experience.clone_from(&fixture.context.root);
    let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
    let root = Path::new(&context.root);
    let store = PathBuf::from("instances/ReplicatedStorage.renium");
    let mut document = decode_settings_bytecode(&fs::read(root.join(&store))?)?;
    let mut part =
        SettingsBytecodeInstance::new("part".into(), "Part".into(), "Part".into(), Some(0));
    part.properties.insert("Transparency".into(), json!(0.5));
    document.instances.push(part);
    let project = ProjectSnapshot {
        entries: BTreeMap::from([
            (store.clone(), encode_settings_bytecode(&document)?),
            (
                "renium.project.jsonc/ReplicatedStorage".into(),
                b"{}".to_vec(),
            ),
        ])
        .into_iter()
        .map(|(path, bytes)| (path, SnapshotEntry::file(bytes)))
        .collect(),
    };
    let key = PairIdentity::from_context(context, bridge)?.pair_key();
    let stored = json!({
        "pathSegments": ["ReplicatedStorage", "Part"], "className": "Part",
        "name": "Transparency", "value": 0.5, "holds": 0.0, "differs": true,
    });
    let described = json!({
        "pathSegments": ["ReplicatedStorage", "Kit", "Lamp"], "className": "Sound",
        "name": "Volume", "value": 50, "holds": 10, "differs": true,
    });
    let transparency = |project: &ProjectSnapshot| -> Result<Value> {
        let document = settings_document(project.entries.get(&store))?;
        Ok(document.instances.last().unwrap().properties["Transparency"].clone())
    };
    // The files of the last push may still follow what Studio took.
    for (rows, stays, follows) in [
        (json!([stored]), true, true),
        (json!([stored]), true, false),
        (json!([stored, described]), false, false),
    ] {
        atomic_write_file(&unkept_path(root, &key), &serde_json::to_vec(&rows)?)?;
        let known = |project| VerifiedFullPush {
            connections: bridge.runtime_connection_signature("push-fixture"),
            input: json!({"root": context.root}),
            project,
            paths: Vec::new(),
            proof: json!({"id": 1}),
            expires: Instant::now() + Duration::from_secs(60),
            sourcemap: None,
            pulled: None,
            left: LeftAlone::default(),
            held_back: None,
            relay: None,
        };
        let whole = known(project.clone());
        if follows {
            let held = known(ProjectSnapshot::default());
            let files = Some(std::thread::spawn(|| Some(whole)));
            FollowedBaseline { held, files }.keep(bridge, "push-fixture", "test");
        } else {
            (bridge.verified_full_pushes.lock_recover()).insert("push-fixture".into(), whole);
        }
        let captured = super::unkept::as_captured(context, bridge, &project)?;
        let captured = ProjectSnapshot {
            entries: (captured.into_iter())
                .filter_map(|(path, entry)| Some((path, entry?)))
                .collect(),
        };
        assert_eq!(transparency(&captured)?, json!(0.0), "{rows}");
        let services = std::slice::from_ref(&fixture.service);
        super::unkept::before_push(context, bridge, (&key, services))?;
        let held = bridge.verified_full_pushes.lock_recover();
        assert_eq!(held.contains_key("push-fixture"), stays, "{rows}");
        // The push compares with what Studio has.
        if let Some(held) = held.get("push-fixture") {
            assert_eq!(transparency(&held.project)?, json!(0.0), "{rows}");
        }
    }
    // A sync that leaves a store without the value forgets it, unless another
    // file gives it.
    document.instances.last_mut().unwrap().properties.clear();
    let bytes = encode_settings_bytecode(&document)?;
    fs::write(root.join(&store), &bytes)?;
    for described in [false, true] {
        let mut row = stored.clone();
        row["described"] = json!(described);
        atomic_write_file(&unkept_path(root, &key), &serde_json::to_vec(&[row])?)?;
        let paths = std::slice::from_ref(&store);
        remember_pushed(context, bridge, paths, &capture_snapshot(root, paths)?)?;
        let mut known = KnownUnkept::read(unkept_path(root, &key))?;
        let read = || Ok(bytes.clone());
        assert!(known.stand_in(&store, read, read)?.is_none());
        known.save()?;
        assert_eq!(unkept_note(root, &key)?.is_some(), described);
    }
    // The store of its service says nothing of an instance in a folder that has
    // a store of its own.
    let folder = PathBuf::from("instances/ReplicatedStorage/Kit.renium");
    document.instances[0].class_name = "Folder".into();
    document.instances[0].name = "Kit".into();
    (document.instances.last_mut().unwrap().properties).insert("Transparency".into(), json!(0.5));
    fs::create_dir_all(root.join(&folder).parent().unwrap())?;
    fs::write(root.join(&folder), encode_settings_bytecode(&document)?)?;
    let paths = [folder];
    remember_pushed(context, bridge, &paths, &capture_snapshot(root, &paths)?)?;
    let mut row = stored;
    row["pathSegments"] = json!(["ReplicatedStorage", "Kit", "Part"]);
    atomic_write_file(&unkept_path(root, &key), &serde_json::to_vec(&[row])?)?;
    let paths = std::slice::from_ref(&store);
    remember_pushed(context, bridge, paths, &capture_snapshot(root, paths)?)?;
    assert!(unkept_note(root, &key)?.is_some());
    Ok(())
}

#[test]
fn a_reference_whose_target_studio_lacks_is_known_as_empty() -> Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.context.experience.clone_from(&fixture.context.root);
    let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
    let store = PathBuf::from("instances/ReplicatedStorage.renium");
    let bytes = fs::read(Path::new(&context.root).join(&store))?;
    let mut document = decode_settings_bytecode(&bytes)?;
    let named = json!({"_type": "Ref", "pathSegments": ["Workspace", "Unsent"]});
    let class = "ObjectValue".to_string();
    let mut holder =
        SettingsBytecodeInstance::new("holder".into(), "Holder".into(), class, Some(0));
    holder.properties.insert("Value".into(), named.clone());
    document.instances.push(holder);
    let mut summary = summary(false);
    summary.insert(
        "protectedWrites".into(),
        json!([{
            "kind": "property", "className": "ObjectValue", "name": "Value", "value": named,
            "pathSegments": ["ReplicatedStorage", "Holder"], "pathOrdinals": [1, 1],
            "missing": true, "notKept": "Studio does not have Workspace.Unsent",
        }]),
    );
    crate::editor::sync::take_unretained_writes(&mut summary, false)?;
    assert_eq!(
        summary["unsupportedProperties"],
        json!(["ReplicatedStorage.Holder.Value (Studio does not have Workspace.Unsent)"])
    );
    assert!(super::unkept::lacks_targets_alone(&summary));
    let mut other = summary.clone();
    other["unsupportedProperties"] = json!(["Workspace.Part.Locked", "Workspace.Part.Size"]);
    assert!(!super::unkept::lacks_targets_alone(&other));
    let filtered = json!({
        "pathSegments": ["ReplicatedStorage", "Holder"], "className": "ObjectValue",
        "name": "Tags", "differs": true, "filtered": true,
    });
    let mut other = summary.clone();
    settle_unkept(
        context,
        bridge,
        &mut other,
        vec![serde_json::from_value(filtered)?],
    )?;
    assert_eq!(other["leftByFilters"], json!(1));
    other.retain(|name, _| name == "leftByFilters");
    assert!(!super::unkept::lacks_targets_alone(&other));
    settle_unkept(context, bridge, &mut summary, Vec::new())?;
    let files = synced_files(context, bridge)?;
    let sent = encode_settings_bytecode(&document)?;
    let taken = KnownUnkept::taken(&files, &fixture.service, sent)?;
    let taken = decode_settings_bytecode(&taken)?;
    assert_eq!(
        taken.instances.last().unwrap().properties.get("Value"),
        None
    );
    Ok(())
}

#[test]
fn what_studio_did_not_take_is_known_where_the_files_have_it_now() -> Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.context.experience.clone_from(&fixture.context.root);
    let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
    let root = Path::new(&context.root);
    let store = PathBuf::from("instances/ReplicatedStorage.renium");
    let key = PairIdentity::from_context(context, bridge)?.pair_key();
    let target = |name: &str| json!({"_type": "Ref", "pathSegments": ["Workspace", name]});
    let held = |name: &str| -> Result<Vec<u8>> {
        let mut document = decode_settings_bytecode(&fs::read(root.join(&store))?)?;
        let class = "ObjectValue".to_string();
        document.instances.truncate(1);
        let mut row = SettingsBytecodeInstance::new("holder".into(), name.into(), class, Some(0));
        row.properties.insert("Value".into(), target("New"));
        row.properties.insert("Archivable".into(), json!(false));
        document.instances.push(row);
        encode_settings_bytecode(&document)
    };
    let know =
        |rows: &Value| atomic_write_file(&unkept_path(root, &key), rows.to_string().as_bytes());
    let known =
        || -> Result<Value> { Ok(serde_json::from_slice(&fs::read(unkept_path(root, &key))?)?) };
    let row = |name: &str, value: Value| {
        json!({
            "pathSegments": ["ReplicatedStorage", "Holder"], "pathOrdinals": [1, 1],
            "id": "holder", "className": "ObjectValue", "name": name, "value": value,
            "differs": true,
        })
    };
    fs::write(root.join(&store), held("Holder")?)?;
    let sent = row("Value", target("Old"));
    let mut edited = sent.clone();
    edited["edited"] = json!(true);
    // Where a reference leads now is no edit of it, and another value is one.
    for (row, renamed, now) in [
        (&sent, true, target("New")),
        (&sent, false, target("Old")),
        (&edited, true, target("Old")),
        (&row("Archivable", json!(true)), true, json!(true)),
        (&row("Value", Value::Null), true, Value::Null),
    ] {
        know(&json!([row]))?;
        follow_unkept(root, &key, std::iter::once(&*store), renamed)?;
        assert_eq!(known()?[0]["value"], now, "{row}, {renamed}");
    }

    let side = |bytes: Vec<u8>| ProjectSnapshot {
        entries: [(store.clone(), SnapshotEntry::file(bytes))]
            .into_iter()
            .collect(),
    };
    let sides = [side(held("Holder")?), side(held("Named")?)];
    super::unkept::after_live_push(
        (context, bridge, &key),
        (&sides[0], &sides[1]),
        (&HashSet::from([store.clone()]), &HashSet::new()),
        &mut Map::new(),
    );
    let named = json!(["ReplicatedStorage", "Named"]);
    assert_eq!(known()?[0]["pathSegments"], named);

    let mut document = decode_settings_bytecode(&held("Holder")?)?;
    document.instances.truncate(1);
    fs::write(root.join(&store), encode_settings_bytecode(&document)?)?;
    let paths = std::slice::from_ref(&store);
    remember_pushed(context, bridge, paths, &capture_snapshot(root, paths)?)?;
    assert_eq!(known()?, json!([]), "its instance is gone");
    Ok(())
}

#[test]
fn both_live_coordinator_paths_remove_undo_on_an_uncommitted_refusal() -> Result<()> {
    for incremental in [false, true] {
        let mut fixture = Fixture::new()?;
        fixture.context.experience.clone_from(&fixture.context.root);
        let root = Path::new(&fixture.context.root);
        let context = &fixture.context;
        let bridge = fixture.bridge.as_ref().unwrap();
        let coordinator = Coordinator::default();
        let mut setup = coordinator.prepare(
            context,
            bridge,
            PairConfiguration {
                mode: PairMode::Reconcile,
                conflict_preference: ConflictPreference::Editor,
                resolution_preference: Some(ConflictPreference::Editor),
                decisions: Default::default(),
                runtime_settings: Map::new(),
            },
        )?;
        let mut record = load_record(context, &setup.key)?.unwrap();
        record.baseline = Some(StoredSnapshot::write(
            root,
            &setup.key,
            &ProjectSnapshot::default(),
        )?);
        write_record(context, &setup.key, &record)?;
        let undo = root.join(".renium/editor-history/sync");
        let previous = undo.join("previous");
        fs::create_dir_all(&previous)?;
        MUTATION.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(|_, request| {
                assert!(
                    !request
                        .args
                        .mutation_started
                        .as_ref()
                        .unwrap()
                        .load(std::sync::atomic::Ordering::Acquire)
                );
                bail!("fixture preflight refusal")
            }))
        });
        let error = if incremental {
            let path = fixture
                .desired
                .entries
                .keys()
                .find(|p| p.extension().is_some_and(|ext| ext == "renium"))
                .unwrap();
            coordinator
                .push_editor_changes(
                    context,
                    &setup.key,
                    bridge,
                    std::slice::from_ref(path),
                    (None, None),
                )
                .err()
        } else {
            coordinator
                .reconcile_with_gate_held(context, bridge, &mut setup)
                .err()
        }
        .context("expected a staged refusal")?;
        assert!(
            error.to_string().contains("fixture preflight refusal"),
            "{error:#}"
        );
        assert!(MUTATION.with(|slot| slot.borrow().is_none()));
        assert!(previous.is_dir());
        let entries = (fs::read_dir(undo)?.flatten()).filter(|entry| entry.path().is_dir());
        assert_eq!(entries.count(), 1);
    }
    Ok(())
}

#[test]
fn reconcile_keeps_pending_deferred_fields_and_retries_against_the_actual_baseline() -> Result<()> {
    for remote_edit in [false, true] {
        for unreported in [false, true] {
            let mut fixture = Fixture::new()?;
            fixture.context.experience.clone_from(&fixture.context.root);
            let root = Path::new(&fixture.context.root);
            let store = fixture
                .desired
                .entries
                .keys()
                .find(|path| path.extension().is_some_and(|ext| ext == "renium"))
                .unwrap()
                .clone();
            let mut document = decode_settings_bytecode(&fs::read(root.join(&store))?)?;
            let mut part =
                SettingsBytecodeInstance::new("part".into(), "Part".into(), "Part".into(), Some(0));
            part.properties = serde_json::from_value(
                json!({"Transparency":0.0,"Anchored":false,"CanCollide":false}),
            )?;
            document.instances.push(part);
            let snapshot = |doc: &SettingsBytecode| -> Result<ProjectSnapshot> {
                let mut snapshot = fixture.desired.clone();
                // Reconcile captures services, not their containing source root.
                snapshot.entries.remove(Path::new("src"));
                snapshot.entries.remove(Path::new("instances"));
                snapshot.entries.insert(
                    store.clone(),
                    SnapshotEntry::file(encode_settings_bytecode(doc)?),
                );
                Ok(snapshot)
            };
            let baseline = snapshot(&document)?;
            let mut before = document.clone();
            before.instances[2]
                .properties
                .insert("CanCollide".into(), json!(remote_edit));
            let mut desired = document.clone();
            desired.instances[2]
                .properties
                .insert("Transparency".into(), json!(0.75));
            desired.instances[2]
                .properties
                .insert("Anchored".into(), json!(true));
            fs::write(root.join(&store), encode_settings_bytecode(&desired)?)?;
            let mut actual = before.clone();
            actual.instances[2]
                .properties
                .insert("Anchored".into(), json!(!unreported));
            let mut settled = actual.clone();
            settled.instances[2]
                .properties
                .insert("Anchored".into(), json!(true));
            let (actual, settled) = (snapshot(&actual)?, snapshot(&settled)?);
            replace_capture(snapshot(&before)?);
            CAPTURES.with(|slot| slot.borrow_mut().push_back(Box::new(move |_| Ok(actual))));
            let bridge = fixture.bridge.as_ref().unwrap();
            let coordinator = Coordinator::default();
            let mut setup = coordinator.prepare(
                &fixture.context,
                bridge,
                PairConfiguration {
                    mode: PairMode::Reconcile,
                    conflict_preference: ConflictPreference::Editor,
                    resolution_preference: Some(ConflictPreference::Editor),
                    decisions: Default::default(),
                    runtime_settings: Map::new(),
                },
            )?;
            let mut record = load_record(&fixture.context, &setup.key)?.unwrap();
            // A pairing that has no baseline yet gets one from this reconcile.
            record.baseline = if remote_edit || unreported {
                Some(StoredSnapshot::write(root, &setup.key, &baseline)?)
            } else {
                None
            };
            // What an earlier comparison left open is settled by this one.
            record
                .differences
                .push("push: an earlier difference".into());
            record.resolution_required = true;
            write_record(&fixture.context, &setup.key, &record)?;
            MUTATION.with(|slot| *slot.borrow_mut() = Some(Box::new(|_, _| {
                let mut committed = summary(false);
                committed.insert("supplementalImportPendingWrites".into(), json!(1));
                committed.insert("supplementalImportPendingFields".into(), json!([{
                    "service":"ReplicatedStorage","settingsId":"part","className":"Part",
                    "pathSegments":["ReplicatedStorage","Part"],"pathOrdinals":[1,1],"properties":{"Transparency":0.75}
                }]));
                Ok(StagedPushResult { read: HashSet::new(), generated: ProjectSnapshot::default(), summary: committed })
            })));
            let result = coordinator.reconcile_with_gate_held(&fixture.context, bridge, &mut setup);
            result.with_context(|| format!("pending reconcile remote_edit={remote_edit}"))?;
            let named = setup.note.as_deref().unwrap_or_default();
            assert_eq!(
                named.contains("Anchored (Studio holds false)"),
                unreported,
                "{named}"
            );
            assert!(!named.contains("Transparency (Studio holds"), "{named}");
            assert!(setup.error.as_ref().is_some_and(|message| message.contains("pending") && message.contains("Retry")));
            assert!(setup.unsynced_paths.contains(&store));
            let files = decode_settings_bytecode(&fs::read(root.join(&store))?)?;
            assert_eq!(files.instances[2].properties["Transparency"], 0.75);
            assert_eq!(files.instances[2].properties["CanCollide"], remote_edit);
            let record = load_record(&fixture.context, &setup.key)?.unwrap();
            assert!(record.differences.is_empty() && record.conflicts.is_empty());
            assert!(!record.resolution_required && !setup.resolution_required);
            let saved = record.baseline.unwrap().load(root, &setup.key)?;
            assert!(
                snapshot_path_differences(&saved, &settled, &HashSet::from([store.clone()]))?
                    .is_empty()
            );
            let undo = root.join(".renium/editor-history/sync");
            assert!(
                fs::read_dir(undo)?
                    .filter_map(std::result::Result::ok)
                    .any(|entry| entry.path().join("entry.rmp").is_file())
            );
        }
    }
    Ok(())
}

#[test]
fn push_coordinator_precommit_failures_never_create_a_journal() -> Result<()> {
    for reason in [
        "client cancelled",
        "review timed out; nothing was applied",
        "skipped at the Studio review",
        "protected writes rolled back",
        "WebSocket closed",
    ] {
        let fixture = Fixture::new()?;
        MUTATION.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |context, request| {
                assert!(
                    request
                        .plan
                        .initial_native_services
                        .contains("ReplicatedStorage")
                );
                assert!(
                    !import_settle::pending(context),
                    "uncommitted import was journaled"
                );
                bail!("{reason}")
            }))
        });
        assert!(fixture.run().unwrap_err().to_string().contains(reason));
        assert!(!import_settle::pending(&fixture.context));
        assert!(
            import_settle::before_request(
                &fixture.context,
                fixture.bridge.as_ref().unwrap(),
                crate::automation::op::PUSH,
                &json!({})
            )?
            .is_none()
        );
    }
    Ok(())
}

#[test]
fn source_edit_after_the_early_reply_is_never_published_over() -> Result<()> {
    let fixture = Fixture::new()?;
    let desired = fixture.desired.clone();
    MUTATION.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(|_, _| {
            Ok(StagedPushResult {
                read: HashSet::new(),
                generated: ProjectSnapshot::default(),
                summary: summary(true),
            })
        }))
    });
    CAPTURES.with(|slot| {
        slot.borrow_mut().push_back(Box::new(move |context| {
            assert!(!crate::daemon::can_respond_before_settle());
            fs::write(
                Path::new(&context.source).join("ReplicatedStorage/New.luau"),
                "return 42",
            )?;
            Ok(desired)
        }))
    });
    fixture.run()?;
    assert_eq!(
        fs::read_to_string(Path::new(&fixture.context.source).join("ReplicatedStorage/New.luau"))?,
        "return 42"
    );
    assert!(!import_settle::pending(&fixture.context));
    Ok(())
}

/// What a Live Sync start left: its outcome, the pair's setup and record,
/// the last-sync copy and the files, whether it pushed to Studio, and how
/// many files it left to push.
#[derive(PartialEq)]
struct Started {
    outcome: String,
    setup: String,
    record: String,
    last_sync: Option<ProjectSnapshot>,
    files: ProjectSnapshot,
    pushed: bool,
    pending: usize,
}

impl Started {
    fn describe(&self) -> String {
        format!(
            "{} | {} | {} | last sync {:?} | {} files | pushed {} | {} pending",
            self.outcome,
            self.setup,
            self.record,
            self.last_sync
                .as_ref()
                .map(|snapshot| snapshot.entries.len()),
            self.files.entries.len(),
            self.pushed,
            self.pending
        )
    }
}

/// The configuration of a pair that writes, with no preference or decision.
fn writing_pair() -> PairConfiguration {
    PairConfiguration {
        mode: PairMode::Reconcile,
        conflict_preference: ConflictPreference::None,
        resolution_preference: None,
        decisions: BTreeMap::new(),
        runtime_settings: Map::new(),
    }
}

/// What a push sent to Studio: what its stage held at each path it planned,
/// and the identities its plan targets, recreates and deletes.
type Sent = (PathMap<Option<SnapshotEntry>>, String);

/// The seed whose edits also add 2,000 instances to a store.
const HEAVY_SEED: u64 = 24;

/// The file edits of `seed` to a project a pull wrote: scripts renamed,
/// moved to another service, given a same-named sibling, edited or removed,
/// and same-named instances added to a store or one of them renamed.
fn seeded_script_edits(seed: u64, root: &Path, store: &Path) -> Result<Vec<String>> {
    let mut rng = crate::tests::support::SimRng(seed);
    let source = root.join("src");
    let mut done = Vec::new();
    if seed == HEAVY_SEED {
        let mut document = decode_settings_bytecode(&fs::read(root.join(store))?)?;
        for index in 0..2000 {
            (document.instances).push(SettingsBytecodeInstance::new(
                format!("heavy{index}"),
                format!("Heavy{index}"),
                "Folder".into(),
                Some(0),
            ));
        }
        fs::write(root.join(store), encode_settings_bytecode(&document)?)?;
        done.push("heavy".into());
    }
    for _ in 0..1 + rng.below(4) {
        let what = rng.below(7);
        let moved = |from: &str, to: &str| -> Result<bool> {
            if !source.join(from).is_file() || source.join(to).exists() {
                return Ok(false);
            }
            fs::create_dir_all(source.join(to).parent().unwrap())?;
            fs::rename(source.join(from), source.join(to))?;
            Ok(true)
        };
        let applied = match what {
            0 => moved(
                "ReplicatedStorage/Shared.luau",
                "ReplicatedStorage/Renamed.luau",
            )?,
            1 => moved("ReplicatedStorage/Folder/Twin.luau", "Workspace/Twin.luau")?,
            2 => {
                fs::write(
                    source.join("ReplicatedStorage/Folder/Twin.server.luau"),
                    "print(2)",
                )?;
                true
            }
            3 => {
                let path = source.join("Workspace/Thing.server.luau");
                path.is_file() && fs::write(path, format!("print({})", seed + 100)).is_ok()
            }
            4 => fs::remove_file(source.join("ReplicatedStorage/Shared.luau")).is_ok(),
            _ => {
                let mut document = decode_settings_bytecode(&fs::read(root.join(store))?)?;
                let twins = (document.instances.iter())
                    .filter(|instance| instance.name == "Twin")
                    .count();
                if what == 5 || twins == 0 {
                    for _ in 0..2 {
                        let id = format!("twin{}", document.instances.len());
                        (document.instances).push(SettingsBytecodeInstance::new(
                            id,
                            "Twin".into(),
                            "Part".into(),
                            Some(0),
                        ));
                    }
                } else if let Some(twin) =
                    (document.instances.iter_mut()).rfind(|instance| instance.name == "Twin")
                {
                    twin.name = "Single".into();
                }
                fs::write(root.join(store), encode_settings_bytecode(&document)?)?;
                true
            }
        };
        if applied {
            done.push(what.to_string());
        }
    }
    Ok(done)
}

/// Checks that each instance the documents a push prepared read from a
/// store, under `source`, is the one the push's stage holds there, under the
/// same parent; answers how many it checked.
fn prepared_as_staged(
    source: &Path,
    prepared: &HashMap<String, Arc<SettingsBytecode>>,
) -> Result<usize> {
    let described = |document: &SettingsBytecode| -> Result<HashMap<String, Value>> {
        (document.instances.iter())
            .filter(|instance| !crate::settings::held::stands_unchanged(&instance.properties))
            .map(|instance| {
                let mut value = serde_json::to_value(instance)?;
                value["parentIndex"] = json!(
                    (instance.parent_index).map(|index| &document.instances[index].settings_id)
                );
                Ok((instance.settings_id.clone(), value))
            })
            .collect()
    };
    let mut checked = 0;
    for (service, document) in prepared {
        let store = service_settings_path(&source.join(service));
        let staged = described(&decode_settings_bytecode(&fs::read(&store)?)?)?;
        for (id, instance) in described(document)? {
            anyhow::ensure!(
                staged.get(&id) == Some(&instance),
                "{service}: the prepared {id} is not the staged one: {instance} against {:?}",
                staged.get(&id)
            );
            checked += 1;
        }
    }
    Ok(checked)
}

/// One Live Sync start of a fresh fixture with scripts in two services,
/// whose files the edits of `seed` moved from what a pull wrote, which the
/// last sync holds: with that pull's baseline held, or Studio captured as it
/// holds it. What the start left, what its push sent, which edits ran, and
/// how many instances of the documents it prepared were checked against its
/// stage.
fn start_over_seeded_edits(seed: u64, hold: bool) -> Result<(Started, Sent, Vec<String>, usize)> {
    let mut fixture = Fixture::new()?;
    fixture.context.experience.clone_from(&fixture.context.root);
    let context = &fixture.context;
    let root = Path::new(&context.root);
    let bridge = fixture.bridge.as_ref().unwrap();
    for (path, text) in [
        ("ReplicatedStorage/Shared.luau", "return 1"),
        ("ReplicatedStorage/Folder/Twin.luau", "return 2"),
        ("Workspace/Thing.server.luau", "print(3)"),
    ] {
        let path = Path::new(&context.source).join(path);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, text)?;
    }
    let store = (fixture.desired.entries.keys())
        .find(|path| path.extension().is_some_and(|ext| ext == "renium"))
        .unwrap()
        .clone();
    let paths = project_comparison_stage(context, &sync_services())?
        .publish_paths()
        .to_vec();
    let pulled = capture_snapshot(root, &paths)?;
    let coordinator = Coordinator::default();
    let mut setup = coordinator.prepare(
        context,
        bridge,
        PairConfiguration {
            mode: PairMode::Reconcile,
            conflict_preference: ConflictPreference::None,
            resolution_preference: None,
            decisions: BTreeMap::new(),
            runtime_settings: Map::new(),
        },
    )?;
    let mut record = load_record(context, &setup.key)?.unwrap();
    record.baseline = Some(StoredSnapshot::write(root, &setup.key, &pulled)?);
    write_record(context, &setup.key, &record)?;
    let edits = seeded_script_edits(seed, root, &store)?;
    if hold {
        bridge.verified_full_pushes.lock_recover().insert(
            "push-fixture".into(),
            VerifiedFullPush {
                connections: bridge.runtime_connection_signature("push-fixture"),
                input: plain_push_input(&automation_push_args(context, &json!({}), false)?)?,
                project: pulled.clone(),
                paths: paths.clone(),
                proof: json!({"id": 1}),
                expires: Instant::now() + Duration::from_secs(600),
                sourcemap: Some(Box::default()),
                pulled: None,
                left: LeftAlone::default(),
                held_back: None,
                relay: None,
            },
        );
    }
    replace_capture(pulled);
    let sent = std::rc::Rc::new(RefCell::new(Sent::default()));
    let seen = sent.clone();
    let checked = std::rc::Rc::new(std::cell::Cell::new(0));
    let compared = checked.clone();
    let project = (root.to_path_buf(), paths.clone());
    MUTATION.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |_, input| {
            let after_push = capture_snapshot(&project.0, &project.1)?;
            let changed = input.plan.changed_paths.clone();
            let mut staged = input.sent()?;
            let sorted = |ids: Vec<String>| ids.into_iter().collect::<BTreeSet<_>>();
            let deletes = (input.plan.instance_deletes.iter())
                .map(serde_json::to_string)
                .collect::<serde_json::Result<BTreeSet<_>>>()?;
            compared.set(prepared_as_staged(
                &input.args.project.src_root,
                input.prepared,
            )?);
            *seen.borrow_mut() = (
                (changed.into_iter())
                    .map(|path| {
                        let entry = staged.entries.remove(&path);
                        (path, entry)
                    })
                    .collect(),
                format!(
                    "targets {:?} recreated {:?} deletes {:?} replaced {:?}",
                    sorted(input.plan.target_settings_ids.clone()),
                    sorted(input.plan.recreated_settings_ids.iter().cloned().collect()),
                    deletes,
                    sorted(input.plan.initial_native_services.iter().cloned().collect())
                ),
            );
            CAPTURES.with(|slot| {
                slot.borrow_mut()
                    .push_front(Box::new(move |_| Ok(after_push)));
            });
            Ok(StagedPushResult {
                read: HashSet::new(),
                generated: ProjectSnapshot::default(),
                summary: summary(true),
            })
        }));
    });
    let outcome = coordinator.reconcile_with_gate_held(context, bridge, &mut setup);
    let pushed = MUTATION.with(|slot| slot.borrow().is_none());
    let record = load_record(context, &setup.key)?.unwrap();
    let anonymous = |text: &str| text.replace(&context.root, "<root>");
    let started = Started {
        outcome: outcome.map_or_else(|error| anonymous(&format!("{error:#}")), |()| "ok".into()),
        setup: format!(
            "{:?} {:?} {} {:?} {:?} {:?}",
            setup.mode,
            setup.error.as_deref().map(anonymous),
            setup.resolution_required,
            setup.conflicts.len(),
            setup.differences,
            setup.unsynced_paths
        ),
        record: format!(
            "{:?} {} {} {:?} {}",
            record.mode,
            record.resolution_required,
            record.conflicts.len(),
            record.differences,
            record.studio_checkpoint.is_some()
        ),
        last_sync: record
            .baseline
            .map(|baseline| baseline.load(root, &setup.key))
            .transpose()?,
        files: capture_snapshot(root, &paths)?,
        pushed,
        pending: setup.unsynced_paths.len(),
    };
    let sent = sent.take();
    Ok((started, sent, edits, checked.get()))
}

/// A Live Sync start under a pull's baseline Studio still holds, whose
/// files moved since by renames, moves across services, same-named siblings
/// in folders and stores, and script edits, pushes what a start that
/// captures Studio pushes and leaves the pair as it leaves it: the same
/// paths, targets, recreations and deletes, with the documents it prepared
/// as its stage holds them.
#[test]
fn seeded_file_edits_push_over_a_held_pull_as_a_capture_does() -> Result<()> {
    let mut checked = 0;
    for seed in 0..=HEAVY_SEED {
        let (started, sent, edits, prepared) = start_over_seeded_edits(seed, true)?;
        let (oracle, expected, _, _) = start_over_seeded_edits(seed, false)?;
        checked += prepared;
        assert!(
            started == oracle && sent == expected,
            "seed {seed}, edits {edits:?}: {}\nsent {:?} {}\nagainst a capture: {}\nsent {:?} {}",
            started.describe(),
            sent.0.keys().collect::<Vec<_>>(),
            sent.1,
            oracle.describe(),
            expected.0.keys().collect::<Vec<_>>(),
            expected.1
        );
        assert!(
            edits.is_empty() || started.pushed,
            "seed {seed}, edits {edits:?}: nothing pushed: {}",
            started.describe()
        );
    }
    assert!(checked > 0, "no prepared instance checked");
    Ok(())
}

/// How the sides of a drawn start stand since the held pull: the files moved
/// or Studio did, and the pair's last sync holds the pull's files, those of
/// an older sync, or there is none.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Drawn {
    Files,
    FilesOlder,
    FilesFirst,
    Studio,
    StudioOlder,
}

impl Drawn {
    fn files_move(self) -> bool {
        matches!(self, Self::Files | Self::FilesOlder | Self::FilesFirst)
    }
}

const DRAWN_OUTCOMES: [&str; 6] = [
    "pushed the files' edits over the last sync",
    "pushed the files' edits over a pull the last sync did not hold",
    "pulled what Studio moved through the export",
    "captured the services Studio moved in through the export",
    "refused a PackageLink Studio moved where the last sync is the pull",
    "read what a push and Studio changed since the pull",
];

static DRAWN_COUNTS: [std::sync::atomic::AtomicUsize; 6] =
    [const { std::sync::atomic::AtomicUsize::new(0) }; 6];

/// What one drawn start left and whether that leaves nothing open, what its
/// push sent, how often it captured Studio whole or read it back, how often
/// it exported services, and whether a pull of its own kept a baseline.
struct DrawnEnd {
    started: Started,
    settled: bool,
    sent: Sent,
    captures: usize,
    exports: usize,
    pulled: bool,
}

/// Gives `studio` the folders a capture of it writes: those of its scripts
/// under the service `folders`, and no other.
fn with_script_folders(studio: &mut ProjectSnapshot, folders: &[&PathBuf]) {
    let nested = |path: &Path| {
        folders
            .iter()
            .any(|folder| path.starts_with(folder) && path != *folder)
    };
    (studio.entries)
        .retain(|path, entry| !matches!(entry, SnapshotEntry::Directory) || !nested(path));
    let above = (studio.entries.keys())
        .flat_map(|path| path.ancestors().skip(1))
        .filter(|path| nested(path))
        .map(Path::to_path_buf)
        .collect::<Vec<_>>();
    (studio.entries).extend(
        above
            .into_iter()
            .map(|path| (path, SnapshotEntry::Directory)),
    );
}

/// The ordinals of the first of the siblings `studio` holds alike in `store`
/// with the instance `removal` names, with nothing under them or naming them:
/// which of them a push removes makes no difference.
fn first_alike(
    studio: &ProjectSnapshot,
    store: &Path,
    removal: &crate::editor::types::EditorInstanceDescriptor,
) -> Result<Vec<usize>> {
    let stores = (studio.entries.iter())
        .filter(|(path, _)| crate::snapshot::export::is_store_path(path))
        .map(|(_, entry)| settings_document(Some(entry)))
        .collect::<Result<Vec<_>>>()?;
    let named = |id: &str| {
        (stores.iter().flat_map(|store| &store.instances))
            .any(|row| (row.properties.values()).any(|value| value["settingsId"] == id))
    };
    let store = settings_document(studio.entries.get(store))?;
    let paths =
        crate::editor::paths::build_editor_instance_paths(&store, &removal.path_segments[0]);
    let rows = &store.instances;
    let gone = (paths.iter())
        .position(|path| {
            path.as_ref().is_some_and(|path| {
                (&path.path_segments, &path.path_ordinals)
                    == (&removal.path_segments, &removal.path_ordinals)
            })
        })
        .context("a push removes what Studio does not hold")?;
    let content = |row: usize| {
        let row = &rows[row];
        let place = (row.parent_index, &row.name, &row.class_name);
        (place, &row.properties, &row.attributes)
    };
    let alone = |row: usize| {
        !named(&rows[row].settings_id) && rows.iter().all(|other| other.parent_index != Some(row))
    };
    let first = (0..gone)
        .find(|row| content(*row) == content(gone) && alone(*row) && alone(gone))
        .unwrap_or(gone);
    let path = paths[first].as_ref().context("an instance has no path")?;
    Ok(path.path_ordinals.clone())
}

/// The kind and the model's start of `seed`.
fn drawn_of(seed: u64, log: &mut Vec<String>) -> (Drawn, super::sim::DrawnStart) {
    let mut rng = crate::tests::support::SimRng(seed);
    let kind = [
        Drawn::Files,
        Drawn::FilesOlder,
        Drawn::FilesFirst,
        Drawn::Studio,
        Drawn::Studio,
        Drawn::StudioOlder,
    ][rng.below(6)];
    log.push(format!("{kind:?}"));
    let drawn = super::sim::drawn_start(&mut rng, kind.files_move(), log);
    (kind, drawn)
}

/// Writes `project` as the files under `root`; answers them as a read of
/// `paths` holds them.
fn write_project(
    root: &Path,
    paths: &[PathBuf],
    project: &ProjectSnapshot,
) -> Result<ProjectSnapshot> {
    let before = capture_snapshot(root, paths)?;
    let written = (before.entries.keys().chain(project.entries.keys()))
        .cloned()
        .collect::<HashSet<_>>();
    apply_snapshot_paths(root, &written, project)?;
    capture_snapshot(root, paths)
}

/// The folder and the store of each service the project of `context`
/// syncs, by its path from the project's root.
fn service_scopes(context: &BoundContext) -> Result<BTreeMap<String, [PathBuf; 2]>> {
    let relative =
        |path: PathBuf| -> Result<PathBuf> { Ok(path.strip_prefix(&context.root)?.to_path_buf()) };
    (sync_services().into_iter())
        .map(|service| {
            let folder = Path::new(&context.source).join(&service);
            let scopes = [relative(service_settings_path(&folder))?, relative(folder)?];
            Ok((service, scopes))
        })
        .collect()
}

/// The model's `project` with each store where the project of `context`
/// keeps the store of its service.
fn laid_out(context: &BoundContext, project: &ProjectSnapshot) -> Result<ProjectSnapshot> {
    let scopes = service_scopes(context)?;
    let entries = (project.entries.iter())
        .map(|(path, entry)| {
            let service = (path.parent())
                .filter(|_| {
                    (path.file_name().and_then(|name| name.to_str()))
                        .is_some_and(is_service_settings_file_name)
                })
                .and_then(|folder| folder.file_name()?.to_str());
            let path = match service {
                Some(service) => scopes
                    .get(service)
                    .with_context(|| format!("{service} is no synced service"))?[0]
                    .clone(),
                None => path.clone(),
            };
            Ok((path, entry.clone()))
        })
        .collect::<Result<_>>()?;
    Ok(ProjectSnapshot { entries })
}

/// How often `cmp studio` took Studio from the held pull.
static COMPARED_HELD: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Holds the folder `cmp studio` reads in place of the open place to what
/// Studio holds: the services it answers stand there as Studio has them, the
/// files hold the others as it does, and the pull stays held.
fn compared_beside_files(
    fixture: &Fixture,
    paths: &[PathBuf],
    studio: &ProjectSnapshot,
) -> Result<()> {
    let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
    let folder = Path::new(&context.root).join(".renium").join("beside");
    let Some(services) = studio_beside_files(context, bridge, &folder, Vec::new())? else {
        return Ok(());
    };
    COMPARED_HELD.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let config = crate::project::config::load_project(None, Some(Path::new(&context.root)))?;
    let config = folder.join(config.path.strip_prefix(&context.root)?);
    anyhow::ensure!(config.is_file(), "no project file beside the files");
    let mut read = capture_snapshot(Path::new(&context.root), paths)?;
    let scopes = service_scopes(context)?;
    let scope = ScopeSet::new(services.iter().flat_map(|service| &scopes[service]));
    read.entries.retain(|path, _| !scope.contains(path));
    let beside = capture_snapshot(&folder, paths)?;
    (read.entries).extend(
        beside
            .entries
            .into_iter()
            .filter(|(path, _)| scope.contains(path)),
    );
    if let Some(why) = super::sim::unsettled(&read, studio)? {
        bail!("cmp studio reads {services:?} otherwise than Studio holds them: {why}");
    }
    fs::remove_dir_all(folder)?;
    let kept = bridge.verified_full_pushes.lock_recover();
    anyhow::ensure!(
        kept.contains_key("push-fixture"),
        "cmp studio let the pull go"
    );
    Ok(())
}

/// What holds the pull a start begins from.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Hold {
    /// Nothing: the start captures Studio.
    Nothing,
    /// Its baseline.
    Pull,
    /// The baseline of a push after a pull of the older files.
    Push,
}

/// What a read of `services` of the model's `studio` leaves in the stage at
/// `stage` over the files under `root`: these services alone, their stores as
/// a pull aligns them.
fn read_services(
    studio: &ProjectSnapshot,
    (scopes, services): (&BTreeMap<String, [PathBuf; 2]>, &[String]),
    (root, stage): (&Path, &Path),
) -> Result<ProjectSnapshot> {
    let scopes = (services.iter())
        .filter_map(|service| scopes.get(service).cloned())
        .flatten()
        .collect::<Vec<_>>();
    let files = capture_snapshot(root, &scopes)?;
    let scope = ScopeSet::new(&scopes);
    let mut studio = studio.clone();
    studio.entries.retain(|path, _| scope.contains(path));
    let captured = super::sim::pulled_over(&files, &studio)?;
    let staged = (captured.entries.keys().chain(files.entries.keys()))
        .cloned()
        .collect::<HashSet<_>>();
    apply_snapshot_paths(stage, &staged, &captured)?;
    Ok(captured)
}

/// One Live Sync start of the model's start `drawn`, with the pull's
/// baseline held or Studio captured. Studio is the model's: a capture
/// stages what it holds over the files, an export writes the services it is
/// asked for into its stage, and a push leaves it holding the paths the
/// push planned and the stores of the services it touched as the push's
/// stage holds them. A start that leaves nothing open leaves the files,
/// Studio and the last sync alike. Without the pull's baseline, the last sync
/// of a start whose files moved is the pull's files: what a capture start
/// merges from where the pull wrote it, and what a push leaves.
fn drawn_live_start(kind: Drawn, drawn: &super::sim::DrawnStart, hold: Hold) -> Result<DrawnEnd> {
    let mut fixture = Fixture::new()?;
    fixture.context.experience.clone_from(&fixture.context.root);
    let context = &fixture.context;
    let root = Path::new(&context.root);
    let bridge = fixture.bridge.as_ref().unwrap();
    let paths = project_comparison_stage(context, &sync_services())?
        .publish_paths()
        .to_vec();
    let written = |project: &ProjectSnapshot| -> Result<ProjectSnapshot> {
        write_project(root, &paths, &laid_out(context, project)?)
    };
    let older = written(&drawn.older)?;
    let studio = written(&drawn.studio)?;
    let pulled = written(&drawn.pulled)?;
    let scopes = std::rc::Rc::new(service_scopes(context)?);
    let coordinator = Coordinator::default();
    let mut setup = coordinator.prepare(context, bridge, writing_pair())?;
    let last_sync = match (kind, hold) {
        (Drawn::StudioOlder, _) | (Drawn::FilesOlder, Hold::Pull) => Some(&older),
        (Drawn::FilesFirst, Hold::Pull) => None,
        _ => Some(&pulled),
    };
    let mut record = load_record(context, &setup.key)?.unwrap();
    record.baseline = last_sync
        .map(|synced| StoredSnapshot::write(root, &setup.key, synced))
        .transpose()?;
    write_record(context, &setup.key, &record)?;
    if kind.files_move() {
        written(&drawn.files)?;
    }
    if hold != Hold::Nothing {
        let proof = if kind.files_move() {
            json!({"id": 1})
        } else {
            json!({"expired": true})
        };
        let (sourcemap, then) = match hold {
            Hold::Push => (None, proof.clone()),
            // The pull that a stop of Live Sync proved again since.
            _ => (Some(Box::default()), json!({"retired": true})),
        };
        let before = super::types::Pulled {
            proof: then,
            sourcemap: Box::default(),
            files: HeldEntries::new(),
            captured: false,
            held_back: None,
            exact: false,
        };
        bridge.verified_full_pushes.lock_recover().insert(
            "push-fixture".into(),
            VerifiedFullPush {
                connections: bridge.runtime_connection_signature("push-fixture"),
                input: plain_push_input(&automation_push_args(context, &json!({}), false)?)?,
                project: pulled.clone(),
                paths: paths.clone(),
                proof,
                expires: Instant::now() + Duration::from_secs(600),
                sourcemap,
                pulled: Some(before.follow(&older, &pulled)),
                left: LeftAlone::default(),
                held_back: None,
                relay: None,
            },
        );
    }
    fixture.tracker.lock().unwrap().answer = Some(drawn.scope.clone());
    let (studio_drawn, studio) = (studio.clone(), std::rc::Rc::new(RefCell::new(studio)));
    CAPTURES.with(|slot| {
        let mut captures = slot.borrow_mut();
        captures.clear();
        for _ in 0..9 {
            let (studio, root, scopes) = (studio.clone(), root.to_path_buf(), scopes.clone());
            captures.push_back(Box::new(move |_| {
                let (services, stage) = last_requested();
                read_services(&studio.borrow(), (&scopes, &services), (&root, &stage))
            }));
        }
    });
    if hold != Hold::Nothing {
        compared_beside_files(&fixture, &paths, &studio.borrow())?;
    }
    let requested = capture_requests();
    let exports = std::rc::Rc::new(std::cell::Cell::new(0));
    let (exported, held, by_service) = (exports.clone(), studio.clone(), scopes.clone());
    crate::snapshot::export::STUDIO_EXPORT.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |services, stage| {
            exported.set(exported.get() + 1);
            let stage = stage.import_project_root.as_path();
            read_services(&held.borrow(), (&by_service, services), (stage, stage)).map(|_| ())
        }));
    });
    let sent = std::rc::Rc::new(RefCell::new(Sent::default()));
    let (seen, pushed_to) = (sent.clone(), studio.clone());
    let read_at_push = std::rc::Rc::new(std::cell::Cell::new(None));
    let (at_push, exported) = (read_at_push.clone(), exports.clone());
    MUTATION.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |_, input| {
            at_push.set(Some((capture_requests(), exported.get())));
            let changed = input.plan.changed_paths.clone();
            let staged = input.sent()?;
            let sorted = |ids: Vec<String>| ids.into_iter().collect::<BTreeSet<_>>();
            let mut deleted_in = BTreeSet::new();
            let mut deletes = BTreeSet::new();
            for delete in &input.plan.instance_deletes {
                deleted_in.insert(delete.service.clone());
                let store = &scopes[&delete.service][0];
                for instance in &delete.instances {
                    let mut instance = instance.clone();
                    let gone = first_alike(&pushed_to.borrow(), store, &instance)?;
                    if gone != instance.path_ordinals
                        || instance.previous_settings_id.as_ref() == Some(&instance.settings_id)
                    {
                        instance.previous_settings_id = None;
                    }
                    instance.path_ordinals = gone;
                    deletes.insert(format!(
                        "{} {}",
                        delete.mode,
                        serde_json::to_string(&instance)?
                    ));
                }
            }
            *seen.borrow_mut() = (
                (changed.iter())
                    .map(|path| (path.clone(), staged.entries.get(path).cloned()))
                    .collect(),
                format!(
                    "targets {:?} recreated {:?} deletes {:?} replaced {:?}",
                    sorted(input.plan.target_settings_ids.clone()),
                    sorted(input.plan.recreated_settings_ids.iter().cloned().collect()),
                    deletes,
                    sorted(input.plan.initial_native_services.iter().cloned().collect())
                ),
            );
            let touched = (scopes.iter())
                .filter(|(service, scopes)| {
                    let within = ScopeSet::new(scopes.iter());
                    changed.iter().any(|path| within.contains(path))
                        || input.prepared.contains_key(*service)
                        || deleted_in.contains(*service)
                })
                .collect::<Vec<_>>();
            let stores = (touched.iter())
                .map(|(_, scopes)| scopes[0].clone())
                .collect::<Vec<_>>();
            let stores = capture_snapshot(&input.args.project.project_root, &stores)?;
            let scope = ScopeSet::new(&changed);
            let mut studio = pushed_to.borrow_mut();
            studio.entries.retain(|path, _| !scope.contains(path));
            studio.entries.extend(staged.entries);
            studio.entries.extend(stores.entries);
            let folders = scopes.values().map(|scopes| &scopes[1]).collect::<Vec<_>>();
            with_script_folders(&mut studio, &folders);
            let verified = touched
                .iter()
                .map(|(service, _)| service)
                .collect::<Vec<_>>();
            let mut summary = summary(true);
            summary.insert("nativeVerifiedServices".into(), json!(verified));
            Ok(StagedPushResult {
                read: HashSet::new(),
                generated: ProjectSnapshot::default(),
                summary,
            })
        }));
    });
    let outcome = coordinator.reconcile_with_gate_held(context, bridge, &mut setup);
    let pushed = MUTATION.with(|slot| slot.borrow().is_none());
    let record = load_record(context, &setup.key)?.unwrap();
    let open = setup.error.is_some()
        || setup.resolution_required
        || !setup.conflicts.is_empty()
        || !setup.differences.is_empty()
        || !setup.unsynced_paths.is_empty();
    let anonymous = |text: &str| text.replace(&context.root, "<root>");
    let conflicts = setup.conflicts.iter().cloned().map(|mut conflict| {
        conflict.files_changed_at = None;
        format!("{conflict:?}")
    });
    let mut conflicts = conflicts.collect::<Vec<_>>();
    for name in &drawn.numbered_apart {
        for conflict in &mut conflicts {
            for number in 1..9 {
                *conflict = conflict.replace(&format!("{name}[{number}]"), name);
            }
        }
        conflicts.sort();
    }
    let started = Started {
        outcome: outcome.map_or_else(|error| anonymous(&format!("{error:#}")), |()| "ok".into()),
        setup: format!(
            "{:?} {:?} {} {:?} {:?} {:?}",
            setup.mode,
            setup.error.as_deref().map(anonymous),
            setup.resolution_required,
            conflicts,
            setup.differences,
            setup.unsynced_paths
        ),
        record: format!(
            "{:?} {} {} {:?} {}",
            record.mode,
            record.resolution_required,
            record.conflicts.len(),
            record.differences,
            record.studio_checkpoint.is_some()
        ),
        last_sync: record
            .baseline
            .map(|baseline| baseline.load(root, &setup.key))
            .transpose()?,
        files: capture_snapshot(root, &paths)?,
        pushed,
        pending: setup.unsynced_paths.len(),
    };
    let settled = started.outcome == "ok" && !open;
    if settled {
        let read = (capture_requests(), exports.get());
        anyhow::ensure!(
            read_at_push.get().is_none_or(|at_push| at_push == read),
            "{kind:?}, held {hold:?}: what Studio verified is read back: {}",
            started.describe()
        );
        if let Some(unsettled) = super::sim::unsettled(&started.files, &studio.borrow())? {
            let sent = sent.borrow();
            bail!(
                "{kind:?}, held {hold:?}: {unsettled}: {}; sent {:?} {}",
                started.describe(),
                sent.0.keys().collect::<Vec<_>>(),
                sent.1
            );
        }
        anyhow::ensure!(
            started.last_sync.as_ref() == Some(&started.files),
            "{kind:?}, held {hold:?}: the last sync is not the files: {}",
            started.describe()
        );
    }
    let pulled = (bridge.verified_full_pushes.lock_recover())
        .get("push-fixture")
        .is_some_and(|kept| kept.proof == json!({"test": true}));
    if settled {
        let state = {
            let mut tracker = fixture.tracker.lock().unwrap();
            tracker.checkpoint = true;
            tracker_reply(
                &tracker,
                &json!({"includeGenerations": true}),
                "push-fixture",
            )
        };
        coordinator.record_studio_checkpoint(context, &setup.key, (&state, false))?;
        let mut stop = || {
            let stop = json!({"stop": true, "keepCachedProof": true});
            bridge.call_for_runtime_with_timeout(
                "getStudioChangeState",
                stop,
                BridgeTarget::Edit,
                "push-fixture",
                None,
            )
        };
        coordinator.hold_last_sync(context, &setup.key, bridge, (Some(&mut stop), true, None))?;
        let kept = (bridge.verified_full_pushes.lock_recover())
            .get("push-fixture")
            .is_some_and(|kept| kept.project == started.files);
        anyhow::ensure!(
            kept,
            "{kind:?}, held {hold:?}: a stop does not keep what both sides hold: {}",
            started.describe()
        );
        fixture.tracker.lock().unwrap().checkpoint = false;
        let read = (capture_requests(), exports.get());
        for studio_moved in [false, true] {
            if studio_moved {
                fixture.tracker.lock().unwrap().answer =
                    Some(json!({"services": [], "touched": {}}));
                let mut kept = bridge.verified_full_pushes.lock_recover();
                let kept = (kept.get_mut("push-fixture")).context("the start keeps no baseline")?;
                kept.proof = json!({"expired": true});
                kept.pulled = None;
            }
            // What Studio moved comes with its order of same-named siblings.
            let asks = studio_moved
                && !studio_order::kept_namesakes(&pull_state_path(root, &setup.key))?.is_empty();
            let mut again = coordinator.prepare(context, bridge, writing_pair())?;
            coordinator.reconcile_with_gate_held(context, bridge, &mut again)?;
            anyhow::ensure!(
                again.error.is_none()
                    && again.unsynced_paths.is_empty()
                    && (asks || (capture_requests(), exports.get()) == read),
                "{kind:?}, held {hold:?}, Studio moved {studio_moved}: the start after a stop reads Studio again: {}",
                started.describe()
            );
        }
        for (now, known) in [(&studio_drawn, true), (&started.files, false)] {
            let case =
                format!("{kind:?}, held {hold:?}, a live pull, Studio's changes known {known}");
            let files = capture_snapshot(root, &paths)?;
            let changed = project_replacement_paths(&files, now);
            let services = services_for_snapshot_paths(context, &changed);
            studio.borrow_mut().clone_from(now);
            let mut tracker = fixture.tracker.lock().unwrap();
            tracker.answer = Some(match known {
                true => json!({"services": services, "touched": {}}),
                false => json!({"unknown": "proof retired"}),
            });
            tracker.changed_since_commit = true;
            drop(tracker);
            let mut args = automation_pull_args(context, &json!({}))?;
            args.guard = Some(PullGuard::new(|_, _| true));
            args.pair_state = Some(pair_state(context, bridge)?);
            let info = bridge.cached_bridge_info_for_target(BridgeTarget::Edit)?;
            let changes = LiveChanges {
                services: &services,
                paths_moved: false,
            };
            let session = (context, setup.key.as_str());
            let mut published =
                (coordinator.pull_live_changes(session, bridge, &info, &mut args, &changes)?).0;
            let pulled = published.take_pulled();
            coordinator.advance_pulled_baseline(context, bridge, &setup.key, pulled)?;
            let files = capture_snapshot(root, &paths)?;
            if let Some(unsettled) = super::sim::unsettled(&files, now)? {
                bail!("{case}: {unsettled}");
            }
            let record = load_record(context, &setup.key)?.unwrap();
            let last_sync = record.baseline.unwrap_or_default().load(root, &setup.key)?;
            anyhow::ensure!(last_sync == files, "{case}: the last sync is not the files");
            let kept = bridge.verified_full_pushes.lock_recover();
            let kept = kept.get("push-fixture");
            anyhow::ensure!(
                kept.is_some_and(
                    |kept| kept.project == files && kept.proof == json!({"test": true})
                ),
                "{case}: it keeps no baseline for the next one"
            );
        }
    }
    Ok(DrawnEnd {
        started,
        settled,
        sent: sent.take(),
        captures: capture_requests() - requested,
        exports: exports.get(),
        pulled,
    })
}

/// Where two starts' ends differ: the fields, and the first path the files
/// hold otherwise, or the last sync where `with_last_sync`, and whether only
/// one pushed where `with_pushed`.
fn started_difference(
    (left, right): (&Started, &Started),
    (with_last_sync, with_pushed): (bool, bool),
) -> String {
    let path = |left: &ProjectSnapshot, right: &ProjectSnapshot| {
        (left.entries.keys().chain(right.entries.keys()))
            .find(|path| left.entries.get(*path) != right.entries.get(*path))
            .map(|path| path.display().to_string())
    };
    let mut differences = Vec::new();
    for (what, left, right) in [
        ("outcome", &left.outcome, &right.outcome),
        ("setup", &left.setup, &right.setup),
        ("record", &left.record, &right.record),
    ] {
        if left != right {
            differences.push(format!("{what}: {left} against {right}"));
        }
    }
    if let Some(path) = path(&left.files, &right.files) {
        differences.push(format!("files at {path}"));
    }
    match (&left.last_sync, &right.last_sync) {
        _ if !with_last_sync => {}
        (Some(left), Some(right)) => {
            differences.extend(path(left, right).map(|path| format!("last sync at {path}")));
        }
        (None, None) => {}
        _ => differences.push("one has no last sync".into()),
    }
    if with_pushed && left.pushed != right.pushed || left.pending != right.pending {
        differences.push(format!(
            "pushed {} with {} pending against {} with {}",
            left.pushed, left.pending, right.pushed, right.pending
        ));
    }
    differences.join("; ")
}

fn run_drawn_start_seed(seed: u64, log: &mut Vec<String>) -> Result<(), String> {
    let (kind, drawn) = drawn_of(seed, log);
    let start = |hold| drawn_live_start(kind, &drawn, hold).map_err(|error| format!("{error:#}"));
    let (held, oracle) = (start(Hold::Pull)?, start(Hold::Nothing)?);
    same_drawn_end(kind, &drawn, (&held, &oracle))?;
    let pushed = start(Hold::Push)?;
    same_drawn_end(kind, &drawn, (&pushed, &oracle))
        .map_err(|error| format!("after a push, {error}"))?;
    if kind == Drawn::StudioOlder && pushed.exports > 0 {
        DRAWN_COUNTS[5].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    let reached = match kind {
        Drawn::Files if held.started.pushed && held.captures == 0 => Some(0),
        Drawn::FilesOlder | Drawn::FilesFirst if held.started.pushed && held.captures == 0 => {
            Some(1)
        }
        Drawn::Studio if held.pulled && held.captures == 0 => Some(2),
        Drawn::Studio if held.started.setup.contains("PackageLink") => Some(4),
        Drawn::StudioOlder if held.exports > 0 => Some(3),
        _ => None,
    };
    if let Some(index) = reached {
        DRAWN_COUNTS[index].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    Ok(())
}

/// Whether the start `held` ends as `oracle`, which captured Studio.
fn same_drawn_end(
    kind: Drawn,
    drawn: &super::sim::DrawnStart,
    (held, oracle): (&DrawnEnd, &DrawnEnd),
) -> Result<(), String> {
    // A start that leaves a review open leaves the last sync it began from,
    // which the one that captures Studio begins from the pull's files for.
    let same_sync = oracle.settled || !matches!(kind, Drawn::FilesOlder | Drawn::FilesFirst);
    // A push by identity removes an instance and makes the one of its name
    // and class that took its place, which a merge takes for the same.
    let same_push = !drawn.replaced_alike;
    let starts = (&held.started, &oracle.started);
    let difference = started_difference(starts, (same_sync, same_push));
    if !difference.is_empty() || held.sent != oracle.sent && same_push {
        return Err(format!(
            "{kind:?}: a start from the held pull ends otherwise than one that captures Studio: {difference}\nsent {:?} {}\nagainst {:?} {}",
            held.sent.0.keys().collect::<Vec<_>>(),
            held.sent.1,
            oracle.sent.0.keys().collect::<Vec<_>>(),
            oracle.sent.1
        ));
    }
    Ok(())
}

/// A Live Sync start under a held pull ends as a start that captures Studio
/// and merges whole ends, on both of its routes: with the files moved since
/// the pull it pushes what that one pushes, and with Studio moved it pulls
/// through the export what that one writes, or compares a capture of the
/// services Studio moved in where the last sync is older than the pull.
/// The model draws values, references, attributes, tags, sources, renames,
/// moves within and between services, removals and their undo, additions,
/// twins and PackageLinks. A start that leaves nothing open leaves files a
/// pull would not write and a push would send nothing of.
#[test]
fn seeded_starts_over_a_held_pull_end_as_a_capture_and_merge_do() {
    crate::tests::support::run_seeds_and(
        120,
        &[
            200,
            440,
            911,
            1141,
            1496,
            5382,
            997_101_354,
            998_008_940,
            2_900_000_222,
            2_900_002_472,
            3_100_000_617,
        ],
        run_drawn_start_seed,
    );
    // Some chosen starts need not reach each outcome.
    let chosen = ["RENIUM_SIM_SEED", "RENIUM_SIM_SEEDS"].map(std::env::var_os);
    if chosen.iter().any(Option::is_some) {
        return;
    }
    assert!(
        COMPARED_HELD.load(std::sync::atomic::Ordering::Relaxed) > 0,
        "no comparison read the held pull"
    );
    for (count, what) in DRAWN_COUNTS.iter().zip(DRAWN_OUTCOMES) {
        assert!(
            count.load(std::sync::atomic::Ordering::Relaxed) > 0,
            "no seed reached: {what}"
        );
    }
}

/// What Studio moved may leave the sourcemap as it is: the baseline of the
/// pull a start makes of it keeps the one before.
#[test]
fn a_start_begins_again_from_the_baseline_its_own_pull_keeps() -> Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.context.experience.clone_from(&fixture.context.root);
    let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
    let root = Path::new(&context.root);
    let paths = project_comparison_stage(context, &sync_services())?
        .publish_paths()
        .to_vec();
    let files = capture_snapshot(root, &paths)?;
    bridge.verified_full_pushes.lock_recover().insert(
        "push-fixture".into(),
        VerifiedFullPush {
            connections: bridge.runtime_connection_signature("push-fixture"),
            input: plain_push_input(&automation_push_args(context, &json!({}), false)?)?,
            project: files.clone(),
            paths,
            proof: json!({"expired": true}),
            expires: Instant::now() + Duration::from_secs(600),
            sourcemap: Some(Box::default()),
            pulled: None,
            left: LeftAlone::default(),
            held_back: None,
            relay: None,
        },
    );
    let last_sync = StoredSnapshot::write(root, "pair", &files)?;
    let pulled = pull_what_studio_moved(context, bridge, &last_sync)?;
    assert!(pulled.is_some_and(|(paths, _)| paths.is_empty()));
    let kept = bridge.verified_full_pushes.lock_recover();
    let kept = &kept["push-fixture"];
    assert_eq!(kept.proof, json!({"test": true}));
    assert!(kept.sourcemap == Some(Box::default()));
    Ok(())
}

const SETTLE_SERVICES: [&str; 2] = ["ReplicatedStorage", "ServerStorage"];
const SETTLE_SCRIPT: &str = "src/ServerStorage/Foo.luau";

/// What a push that imports ReplicatedStorage finds of ServerStorage, which
/// it writes nothing to. A pull of both wrote the files, a script among
/// them, and Renium holds them as its baseline.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Elsewhere {
    /// Studio's copy is the files'.
    Untouched,
    /// Studio edits it during the import, which moves its generation.
    Edited,
    /// Studio edits it during the import where no event tracks it, as with
    /// Terrain voxels, and says it differs from the held proof there.
    EditedUnseen,
    /// As `EditedUnseen`, where Studio cannot say where it differs.
    Unscoped,
    /// Studio edits it once the push committed, while a push that answers
    /// only after its settlement reads Studio back.
    EditedLate,
    /// The import moves the target of its reference into ReplicatedStorage.
    Referring,
    /// Its store is the older encoder's spelling of Studio's copy, under a
    /// baseline a push kept: that says what Studio holds, not how a pull
    /// spells it.
    Respelled,
    /// Its store is the older encoder's spelling of Studio's copy, which the
    /// pull found alike and left as it was.
    Unwitnessed,
    /// Its store is edited in the files during the import.
    EditedFile,
    /// No baseline is held, and Studio edits it during the import where no
    /// event tracks it.
    Fresh,
    /// A tool rewrote the sourcemap after the pull.
    Remapped,
    /// A tool rewrites the sourcemap once the push committed, as the push
    /// asks Studio of its commit before it answers, which a push that
    /// answers only after its settlement never does.
    RemappedLate,
    /// Its store is edited in the files once the settlement wrote Studio's
    /// copy.
    EditedAfterSwaps,
    /// Studio edits it once the settlement wrote Studio's copy.
    ChangedAfterSwaps,
    /// ReplicatedStorage's store is saved after the settlement found the
    /// files unchanged and before it moves that store aside.
    SavedDuringSwap,
    /// A push of its script, which the editor saved with a final line break,
    /// kept the baseline, and Studio holds the script without that break.
    PushedScript,
}

/// How the push writes ReplicatedStorage, where Studio generates an
/// identity for the folder it adds.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Import {
    /// It imports the whole service.
    Whole,
    /// The pull left an instance there, so it imports the folder's root
    /// beside it, with a field receipt.
    AddedRoot,
    /// As `AddedRoot`, where the instance there is a read-only package.
    Linked,
    /// As `AddedRoot`, where the importer replaces the service whole all the
    /// same, for a saved field no setter writes, with its loader receipt.
    Replaced,
    /// As `Whole`, where the push also adds roots to ServerStorage, with a
    /// field receipt.
    Mixed,
}

impl Import {
    /// Whether the pull left an instance in ReplicatedStorage.
    fn beside_kept(self) -> bool {
        matches!(self, Self::AddedRoot | Self::Linked | Self::Replaced)
    }
}

impl Elsewhere {
    const ALL: [Self; 16] = [
        Self::Untouched,
        Self::Edited,
        Self::EditedUnseen,
        Self::Unscoped,
        Self::EditedLate,
        Self::Referring,
        Self::Respelled,
        Self::Unwitnessed,
        Self::EditedFile,
        Self::Fresh,
        Self::Remapped,
        Self::RemappedLate,
        Self::EditedAfterSwaps,
        Self::ChangedAfterSwaps,
        Self::SavedDuringSwap,
        Self::PushedScript,
    ];

    /// Whether the pull left the older encoder's store.
    fn respelled(self) -> bool {
        matches!(self, Self::Respelled | Self::Unwitnessed)
    }

    /// Where Studio says it differs from the held proof once the push
    /// committed.
    fn scope(self) -> Option<Vec<&'static str>> {
        match self {
            Self::Edited | Self::EditedUnseen => Some(SETTLE_SERVICES.to_vec()),
            Self::Unscoped => None,
            _ => Some(SETTLE_SERVICES[..1].to_vec()),
        }
    }
}

/// ServerStorage as the pull wrote it, as Studio holds it before the push
/// and as Studio holds it after the import.
struct Documents {
    pulled: SettingsBytecode,
    before: SettingsBytecode,
    after: SettingsBytecode,
}

fn elsewhere_documents(seed: u64, elsewhere: Elsewhere) -> Documents {
    let mut rng = crate::tests::support::SimRng(seed);
    let mut pulled = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![SettingsBytecodeInstance::new(
            "root".into(),
            "ServerStorage".into(),
            "ServerStorage".into(),
            None,
        )],
    };
    for index in 0..1 + rng.below(4) {
        let mut value = SettingsBytecodeInstance::new(
            format!("item{index}"),
            format!("Item{index}"),
            "StringValue".into(),
            Some(0),
        );
        value.properties.insert(
            "Value".into(),
            json!(format!("s{seed}v{}", rng.below(1000))),
        );
        pulled.instances.push(value);
    }
    let reference = |ordinal: u64| {
        json!({
            "_type": "Ref",
            "settingsId": "folder",
            "pathSegments": ["ReplicatedStorage", "Imported"],
            "pathOrdinals": [1, ordinal],
        })
    };
    if elsewhere == Elsewhere::Referring {
        let mut link = SettingsBytecodeInstance::new(
            "link".into(),
            "Link".into(),
            "ObjectValue".into(),
            Some(0),
        );
        link.properties.insert("Value".into(), reference(1));
        pulled.instances.push(link);
    }
    let before = pulled.clone();
    let mut after = before.clone();
    match elsewhere {
        Elsewhere::Edited
        | Elsewhere::EditedUnseen
        | Elsewhere::Unscoped
        | Elsewhere::EditedLate
        | Elsewhere::Fresh => {
            let index = 1 + rng.below(after.instances.len() - 1);
            after.instances[index]
                .properties
                .insert("Value".into(), json!(format!("edited{seed}")));
        }
        Elsewhere::Referring => {
            let link = after.instances.last_mut().unwrap();
            link.properties.insert("Value".into(), reference(2));
        }
        _ => {}
    }
    Documents {
        pulled,
        before,
        after,
    }
}

/// The sourcemap entry a capture writes for a service holding `document`.
fn sourcemap_node(document: &SettingsBytecode) -> Value {
    let (root, children) = document
        .instances
        .split_first()
        .expect("a store holds its service");
    json!({
        "name": root.name,
        "className": root.class_name,
        "children": children
            .iter()
            .map(|child| json!({"name": child.name, "className": child.class_name}))
            .collect::<Vec<_>>(),
    })
}

/// The sourcemap `bytes` with `nodes` over the entries of their services.
fn with_sourcemap_nodes(bytes: Option<&[u8]>, nodes: &[Value]) -> Result<Vec<u8>> {
    let mut map = bytes
        .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok())
        .unwrap_or_else(|| json!({"name": "Game", "className": "DataModel", "children": []}));
    let children = map["children"]
        .as_array_mut()
        .context("the sourcemap has no services")?;
    for node in nodes {
        match children
            .iter_mut()
            .find(|child| child["name"] == node["name"])
        {
            Some(child) => child.clone_from(node),
            None => children.push(node.clone()),
        }
    }
    Ok(serde_json::to_vec(&map)?)
}

fn write_sourcemap_nodes(path: &Path, nodes: &[Value]) -> Result<()> {
    let map = with_sourcemap_nodes(fs::read(path).ok().as_deref(), nodes)?;
    fs::write(path, map)?;
    Ok(())
}

/// A baseline's files and the sourcemap it holds them with.
type Kept = (ProjectSnapshot, Option<Box<SourcemapState>>);

struct Settled {
    files: ProjectSnapshot,
    sourcemap: Vec<u8>,
    read_back: Vec<String>,
    baseline: Option<Kept>,
    /// What a whole capture of Studio writes after the push, and the
    /// sourcemap it writes.
    whole: (ProjectSnapshot, Vec<u8>),
    /// The files as the push found them.
    pushed: ProjectSnapshot,
    /// ServerStorage's store as an edit in the files during the import
    /// leaves it.
    file_edit: (PathBuf, SnapshotEntry),
    /// ReplicatedStorage's store as a save during the settlement's swaps
    /// leaves it.
    saved: (PathBuf, SnapshotEntry),
    /// How often the push asked Studio whether it holds the commit's proof,
    /// and where it differs from the held one.
    asks: (usize, usize),
    /// How often it compared the files with Studio's to find the services
    /// its settlement reads back.
    compared: usize,
    /// The push's error, and the error its unsettled journal holds.
    failed: Option<String>,
    unsettled: Option<String>,
}

/// Files as a pull of both services leaves them: what it wrote, where, and
/// the sourcemap it wrote.
struct Pulled {
    paths: Vec<PathBuf>,
    held: ProjectSnapshot,
    sourcemap: Vec<u8>,
}

/// Pulls ReplicatedStorage as `replicated` and ServerStorage as `documents`
/// say.
fn pull_settle_services(
    root: &Path,
    (imported, other): (&Path, &Path),
    (replicated, documents): (&SettingsBytecode, &Documents),
    elsewhere: Elsewhere,
) -> Result<Pulled> {
    let services = SETTLE_SERVICES.map(String::from);
    let pulled = if elsewhere.respelled() {
        crate::settings::bytecode::encode_settings_bytecode_v11(&documents.pulled)?
    } else {
        encode_settings_bytecode(&documents.pulled)?
    };
    fs::write(root.join(imported), encode_settings_bytecode(replicated)?)?;
    fs::write(root.join(other), pulled)?;
    fs::create_dir_all(root.join("src/ServerStorage"))?;
    fs::write(root.join(SETTLE_SCRIPT), "return 1")?;
    let sourcemap = root.join("sourcemap.json");
    write_sourcemap_nodes(
        &sourcemap,
        &[
            sourcemap_node(replicated),
            sourcemap_node(&documents.pulled),
        ],
    )?;
    if elsewhere != Elsewhere::Unwitnessed {
        crate::snapshot::import::remember_pulled_encoding(
            &fs::read(root.join(other))?,
            "ServerStorage",
        )?;
    }
    let paths = ExportProjectStage::create_for_comparison(root, Path::new("src"), &services)?
        .publish_paths()
        .to_vec();
    Ok(Pulled {
        held: capture_snapshot(root, &paths)?,
        sourcemap: fs::read(sourcemap)?,
        paths,
    })
}

/// A whole push that imports into ReplicatedStorage as `import` says after
/// a pull of both services, into a Studio holding ServerStorage as
/// `documents` say. In `full`, Studio cannot say where it differs from the
/// held proof, so every service settles. A `synchronous` push has no caller
/// to answer early, so it settles before it answers.
fn settle_import(
    (import, elsewhere): (Import, Elsewhere),
    documents: &Documents,
    full: bool,
    synchronous: bool,
) -> Result<Settled> {
    let fixture = Fixture::new()?;
    let bridge = fixture
        .bridge
        .as_ref()
        .context("the fixture has no bridge")?;
    let root = PathBuf::from(&fixture.context.root);
    let services = SETTLE_SERVICES.map(String::from);
    let imported = fixture
        .desired
        .entries
        .keys()
        .find(|path| path.extension().is_some_and(|ext| ext == "renium"))
        .context("missing fixture store")?
        .clone();
    let other = PathBuf::from(
        imported
            .to_string_lossy()
            .replace("ReplicatedStorage", "ServerStorage"),
    );
    fs::create_dir_all(root.join(other.parent().context("store has no parent")?))?;
    let mut imported_store = fs::read(root.join(&imported))?;
    let mut replicated = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![SettingsBytecodeInstance::new(
            "root".into(),
            "ReplicatedStorage".into(),
            "ReplicatedStorage".into(),
            None,
        )],
    };
    if import.beside_kept() {
        let kept =
            SettingsBytecodeInstance::new("kept".into(), "Kept".into(), "Folder".into(), Some(0));
        if import == Import::Linked {
            let mut package = kept.clone();
            package.parent_index = None;
            let package = SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances: vec![package],
            };
            fs::create_dir_all(root.join("links"))?;
            fs::write(
                root.join("links/kept.renium"),
                encode_settings_bytecode(&package)?,
            )?;
            let links = json!({"version": 1, "broken": [], "links": [{
                "id": "kept", "readOnly": true,
                "source": {"type": "local", "path": "links/kept.renium"},
                "targets": [{"service": "ReplicatedStorage", "path": ["ReplicatedStorage", "Kept"]}],
            }]});
            fs::write(root.join("renium-link.json"), links.to_string())?;
        }
        replicated.instances.push(kept.clone());
        let mut desired = crate::settings::bytecode::decode_settings_bytecode(&imported_store)?;
        desired.instances.insert(1, kept);
        imported_store = encode_settings_bytecode(&desired)?;
    }
    REQUESTED.with(|slot| slot.borrow_mut().clear());
    verify::SETTLED_COMPARISONS.with(|count| count.set(0));
    let Pulled {
        paths,
        held,
        sourcemap,
    } = pull_settle_services(
        &root,
        (&imported, &other),
        (&replicated, documents),
        elsewhere,
    )?;
    let held_sourcemap =
        crate::snapshot::export::collect_publish_hashes(&root, &[PathBuf::from("sourcemap.json")])?;
    let remapped = with_sourcemap_nodes(
        Some(&sourcemap),
        &[json!({
            "name": "ServerStorage", "className": "ServerStorage",
            "filePaths": ["src/ServerStorage"], "children": [],
        })],
    )?;
    if elsewhere == Elsewhere::Remapped {
        fs::write(root.join("sourcemap.json"), &remapped)?;
    }
    fs::write(root.join(&imported), &imported_store)?;
    let pushed = capture_snapshot(&root, &paths)?;
    let mut readback = pushed.clone();
    let mut generated = crate::settings::bytecode::decode_settings_bytecode(&imported_store)?;
    generated
        .instances
        .iter_mut()
        .find(|instance| instance.name == "Imported")
        .context("the push adds no folder")?
        .properties
        .insert(
            "UniqueId".into(),
            json!({"_type": "UniqueId", "value": format!("{:032x}", 7)}),
        );
    readback.entries.insert(
        imported.clone(),
        SnapshotEntry::file(encode_settings_bytecode(&generated)?),
    );
    readback.entries.insert(
        other.clone(),
        SnapshotEntry::file(encode_settings_bytecode(&documents.after)?),
    );
    if elsewhere == Elsewhere::PushedScript {
        readback
            .entries
            .insert(SETTLE_SCRIPT.into(), SnapshotEntry::file(b"return 2"));
    }
    let nodes = [
        (
            SETTLE_SERVICES[0],
            sourcemap_node(&crate::settings::bytecode::decode_settings_bytecode(
                &imported_store,
            )?),
        ),
        (SETTLE_SERVICES[1], sourcemap_node(&documents.after)),
    ];
    let whole_sourcemap = with_sourcemap_nodes(
        Some(&sourcemap),
        &nodes
            .iter()
            .map(|(_, node)| node.clone())
            .collect::<Vec<_>>(),
    )?;
    let whole = readback.clone();
    CAPTURES.with(|slot| slot.borrow_mut().clear());
    if elsewhere == Elsewhere::Fresh {
        // Studio's capture before the push reads nothing back.
        CAPTURES.with(|slot| {
            slot.borrow_mut().push_back(Box::new(|_| {
                REQUESTED.with(|slot| slot.borrow_mut().clear());
                Ok(held)
            }))
        });
    } else {
        let mut baseline = VerifiedFullPush {
            connections: bridge.runtime_connection_signature("push-fixture"),
            input: full_push_cache_input(&fixture.push_args(), &services)?,
            project: held,
            paths: paths.clone(),
            proof: json!({"held": true}),
            expires: Instant::now() + Duration::from_secs(60),
            sourcemap: (elsewhere != Elsewhere::Respelled).then(|| Box::new(held_sourcemap)),
            pulled: None,
            left: LeftAlone::default(),
            held_back: None,
            relay: None,
        };
        if elsewhere == Elsewhere::PushedScript {
            fs::write(root.join(SETTLE_SCRIPT), "return 2\n")?;
            let mut pushed = baseline.project.clone();
            pushed
                .entries
                .insert(SETTLE_SCRIPT.into(), SnapshotEntry::file(b"return 2\n"));
            let verified = Map::from_iter([("sourceInexact".to_string(), json!(1))]);
            baseline.sourcemap = sourcemap_after_push(&baseline, &pushed, &verified);
            baseline.project = pushed;
        }
        keep_baseline(bridge, "push-fixture", baseline, "a pull");
    }
    let mut edited = documents.before.clone();
    edited.instances[1]
        .properties
        .insert("Value".into(), json!("file edit"));
    let file_edit = (other.clone(), encode_settings_bytecode(&edited)?);
    let edit = (root.join(&other), file_edit.1.clone());
    let saved = (imported.clone(), encode_settings_bytecode(&replicated)?);
    let tracker = Arc::clone(&fixture.tracker);
    CAPTURES.with(|slot| {
        slot.borrow_mut().push_back(Box::new(move |context| {
            anyhow::ensure!(
                import_settle::pending(context) != synchronous,
                "the settlement ran on the other path"
            );
            // A daemon that stops during it reads the same of the journal.
            if !synchronous {
                let journal =
                    fs::read_dir(Path::new(&context.root).join(".renium/import-settlement"))?
                        .next()
                        .context("no settlement journal")??
                        .path();
                let record: Value = rmp_serde::from_slice(&fs::read(journal.join("pending.rmp"))?)?;
                anyhow::ensure!(
                    record["optional"] == (import == Import::Linked),
                    "the journal is optional: {}",
                    record["optional"]
                );
                // Nothing loads an optional record's copies of the files.
                anyhow::ensure!(
                    record["optional"] == false || !journal.join("packs").exists(),
                    "the optional journal copied the files"
                );
            }
            {
                let mut tracker = tracker.lock().unwrap();
                if let Some((path, bytes)) = tracker.edit.take() {
                    fs::write(path, bytes)?;
                }
                if elsewhere == Elsewhere::EditedLate {
                    tracker.edits.insert("ServerStorage".into(), json!(1));
                    tracker.changed_since_commit = true;
                }
            }
            let (requested, stage) = last_requested();
            let read = |service: &str| requested.iter().any(|name| name == service);
            readback
                .entries
                .retain(|path, _| of_services(path, &requested));
            write_sourcemap_nodes(
                &stage.join("sourcemap.json"),
                &nodes
                    .iter()
                    .filter(|(service, _)| read(service))
                    .map(|(_, node)| node.clone())
                    .collect::<Vec<_>>(),
            )?;
            Ok(readback)
        }))
    });
    {
        let mut tracker = fixture.tracker.lock().unwrap();
        tracker.edits = crate::roblox::services::DEFAULT_SYNC_SERVICES
            .iter()
            .map(|service| ((*service).to_string(), json!(0)))
            .collect();
        tracker.scope = elsewhere.scope().filter(|_| !full);
        let sourcemap = root.join("sourcemap.json");
        tracker.late = (elsewhere == Elsewhere::RemappedLate)
            .then(|| late(1, move |_| fs::write(sourcemap, remapped).unwrap()))
            .flatten();
        tracker.edit = (elsewhere == Elsewhere::EditedFile).then(|| edit.clone());
        // A push that reads nothing back still meets the edit.
        tracker.edit_on_release = import.beside_kept();
    }
    let mut unsaved =
        (elsewhere == Elsewhere::SavedDuringSwap).then(|| (root.join(&saved.0), saved.1.clone()));
    let tracker = Arc::clone(&fixture.tracker);
    let mut after_swaps: Option<Box<dyn FnOnce()>> = match elsewhere {
        Elsewhere::EditedAfterSwaps => Some(Box::new(move || fs::write(edit.0, edit.1).unwrap())),
        Elsewhere::ChangedAfterSwaps => Some(Box::new(move || {
            let mut tracker = tracker.lock().unwrap();
            tracker.edits.insert("ServerStorage".into(), json!(1));
            tracker.changed_since_commit = true;
        })),
        _ => None,
    };
    let store = imported.clone();
    let _hook = hook_publication_steps(move |step| match step {
        PublicationStep::MoveAside(path) if store.starts_with(path) => {
            if let Some((path, bytes)) = unsaved.take() {
                fs::write(path, bytes).unwrap();
            }
        }
        PublicationStep::Swapped => {
            if let Some(change) = after_swaps.take() {
                change();
            }
        }
        _ => {}
    });
    let tracker = Arc::clone(&fixture.tracker);
    MUTATION.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |_, request| {
            anyhow::ensure!(
                request.plan.initial_native_services.is_empty() == import.beside_kept(),
                "the push imports {:?} whole",
                request.plan.initial_native_services
            );
            let mut tracker = tracker.lock().unwrap();
            tracker.committed = true;
            if elsewhere == Elsewhere::Edited {
                tracker.edits.insert("ServerStorage".into(), json!(1));
            }
            let mut committed = summary(true);
            match import {
                Import::Whole => {
                    committed.insert("nativeVerifiedServices".into(), json!(SETTLE_SERVICES));
                }
                Import::AddedRoot | Import::Linked => {
                    committed.remove("nativeVerifiedServices");
                    committed.insert("fieldVerifiedServices".into(), json!(SETTLE_SERVICES));
                }
                Import::Replaced => {}
                Import::Mixed => {
                    committed.insert("fieldVerifiedServices".into(), json!(["ServerStorage"]));
                }
            }
            if import != Import::Whole {
                committed.insert("binaryInstances".into(), json!(1));
            }
            Ok(StagedPushResult {
                read: HashSet::new(),
                generated: ProjectSnapshot::default(),
                summary: committed,
            })
        }))
    });
    // Only a settlement beside a package fails a push that answered, where
    // Studio changes during it.
    let fails = import == Import::Linked
        && matches!(
            elsewhere,
            Elsewhere::EditedLate | Elsewhere::ChangedAfterSwaps
        );
    let failed = match fixture.push_with(&services, None, (false, !synchronous)) {
        Ok(_) => None,
        Err(error) if fails => Some(format!("{error:#}")),
        Err(error) => return Err(error),
    };
    let unsettled = if import_settle::pending(&fixture.context) {
        let journal = fs::read_dir(root.join(".renium/import-settlement"))?
            .next()
            .context("no settlement journal")??
            .path();
        let record: Value = rmp_serde::from_slice(&fs::read(journal.join("pending.rmp"))?)?;
        Some(record["error"].as_str().unwrap_or_default().to_string())
    } else {
        None
    };
    anyhow::ensure!(
        unsettled.is_none() || fails,
        "the settlement kept its journal"
    );
    let baseline = bridge
        .verified_full_pushes
        .lock_recover()
        .get("push-fixture")
        .map(|kept| {
            let pulls = kept.sourcemap.is_some()
                || kept.pulled_proof() == Some(&json!({"held": true}))
                || matches!(elsewhere, Elsewhere::Fresh | Elsewhere::Respelled);
            anyhow::ensure!(pulls, "the baseline lost the pull before the push");
            Ok((kept.project.clone(), kept.sourcemap.clone()))
        })
        .transpose()?;
    let (asks, edit_left) = {
        let tracker = fixture.tracker.lock().unwrap();
        ((tracker.proofs, tracker.scopes), tracker.edit.is_some())
    };
    let settled = Settled {
        files: capture_snapshot(&root, &paths)?,
        sourcemap: fs::read(root.join("sourcemap.json"))?,
        read_back: last_requested().0,
        baseline,
        whole: (whole, whole_sourcemap),
        pushed,
        file_edit: (file_edit.0, SnapshotEntry::file(file_edit.1)),
        saved: (saved.0, SnapshotEntry::file(saved.1)),
        asks,
        compared: verify::SETTLED_COMPARISONS.get(),
        failed,
        unsettled,
    };
    if import.beside_kept() && elsewhere == Elsewhere::EditedFile {
        anyhow::ensure!(!edit_left, "the file edit was not made");
        // The next push sends the file edit on the baseline this one kept.
        // It reads Studio only back, where it imports the edited service
        // whole, and Studio then holds what the files hold.
        let read = paths.clone();
        CAPTURES.with(|slot| {
            let mut captures = slot.borrow_mut();
            captures.clear();
            captures.push_back(Box::new(move |context| {
                anyhow::ensure!(
                    MUTATION.with(|slot| slot.borrow().is_none()),
                    "the push after the edit captured Studio"
                );
                let mut held = capture_snapshot(Path::new(&context.root), &read)?;
                let (requested, _) = last_requested();
                held.entries.retain(|path, _| of_services(path, &requested));
                Ok(held)
            }));
        });
        let sent = std::rc::Rc::new(RefCell::new(Vec::new()));
        let plan_paths = std::rc::Rc::clone(&sent);
        MUTATION.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |_, request| {
                plan_paths
                    .borrow_mut()
                    .clone_from(&request.plan.changed_paths);
                let mut committed = summary(false);
                committed.insert("fieldVerifiedServices".into(), json!(["ServerStorage"]));
                committed.insert("verifiedPushProof".into(), json!({"test": true}));
                Ok(StagedPushResult {
                    read: HashSet::new(),
                    generated: ProjectSnapshot::default(),
                    summary: committed,
                })
            }))
        });
        fixture.push_with(&services, None, (false, true))?;
        anyhow::ensure!(
            MUTATION.with(|slot| slot.borrow().is_none()),
            "the push after the edit sent nothing"
        );
        let sent = sent.borrow();
        anyhow::ensure!(
            sent.iter().any(|path| path.ends_with(&other)),
            "the push after the edit sent {sent:?}, not {}",
            other.display()
        );
    }
    Ok(settled)
}

/// Whether `path` is a file of one of `services`: its store or under its
/// folder.
fn of_services(path: &Path, services: &[String]) -> bool {
    path.components().any(|part| {
        services.iter().any(|service| {
            part.as_os_str() == service.as_str()
                || part.as_os_str() == format!("{service}.renium").as_str()
        })
    })
}

type Late = Option<(usize, Box<dyn FnOnce(&mut Tracker) + Send>)>;

/// `change` made when Studio is asked of the commit's proof for the `at`th
/// time.
fn late(at: usize, change: impl FnOnce(&mut Tracker) + Send + 'static) -> Late {
    Some((at, Box::new(change)))
}

fn store_bytes<'a>(files: &'a ProjectSnapshot, service: &str) -> Option<&'a [u8]> {
    files.entries.iter().find_map(|(path, entry)| match entry {
        SnapshotEntry::File(bytes)
            if path.extension().is_some_and(|ext| ext == "renium")
                && path.to_string_lossy().contains(service) =>
        {
            Some(bytes.as_slice())
        }
        _ => None,
    })
}

/// A settlement that skips services leaves what the full one leaves, and a
/// baseline either keeps is what a whole capture of Studio writes, its
/// sourcemap included.
fn narrowed_like_full(narrow: &Settled, full: &Settled) -> Result<(), String> {
    let differing = narrow
        .files
        .entries
        .keys()
        .chain(full.files.entries.keys())
        .filter(|path| narrow.files.entries.get(*path) != full.files.entries.get(*path))
        .collect::<BTreeSet<_>>();
    if !differing.is_empty() || narrow.sourcemap != full.sourcemap {
        return Err(format!(
            "the settled files differ at {differing:?}, sourcemap equal: {}",
            narrow.sourcemap == full.sourcemap
        ));
    }
    if narrow.baseline != full.baseline {
        return Err(format!(
            "kept a baseline: {} and, in full, {}",
            narrow.baseline.is_some(),
            full.baseline.is_some()
        ));
    }
    kept_as_whole(full)
}

/// A baseline `settled` keeps is what a whole capture of Studio writes, its
/// sourcemap included.
fn kept_as_whole(settled: &Settled) -> Result<(), String> {
    let (whole, sourcemap) = &settled.whole;
    let captured = SourcemapState::from([(
        PathBuf::from("sourcemap.json"),
        crate::snapshot::export::file_publish_state(sourcemap),
    )]);
    match &settled.baseline {
        Some((files, _)) if files != whole => Err(format!(
            "a kept baseline's files are not what a whole capture writes at {:?}",
            files
                .entries
                .keys()
                .chain(whole.entries.keys())
                .filter(|path| files.entries.get(*path) != whole.entries.get(*path))
                .collect::<BTreeSet<_>>()
        )),
        Some((_, kept)) if kept.as_deref() != Some(&captured) => {
            Err("a kept baseline does not hold the sourcemap a whole capture writes".into())
        }
        _ => Ok(()),
    }
}

/// A push that adds roots reads nothing back: its files are as the push found
/// them but for newer edits, and stay its baseline, with no pull's sourcemap,
/// while Studio holds its commit. Beside a read-only package one that answered
/// settles: its files are then what a whole capture writes but for newer
/// edits. A Studio change during that fails it, which leaves it unsettled only
/// once it wrote Studio's copy.
fn added_roots_left(
    (import, elsewhere, synchronous): (Import, Elsewhere, bool),
    settled: &Settled,
    full: bool,
) -> Result<(), String> {
    use Elsewhere::*;
    let reads = import == Import::Linked && !synchronous;
    let publishes = reads && !matches!(elsewhere, EditedLate | EditedFile | SavedDuringSwap);
    let stopped = reads && matches!(elsewhere, EditedAfterSwaps | ChangedAfterSwaps);
    let failed = reads && matches!(elsewhere, EditedLate | ChangedAfterSwaps);
    // Only a settlement that wrote Studio's copy leaves one unsettled.
    let unsettled = reads && elsewhere == ChangedAfterSwaps;
    let studio_changed = |error: &Option<String>| {
        error
            .as_deref()
            .is_some_and(|error| error.contains("Studio changed during import settlement"))
    };
    if (settled.failed.is_some(), settled.unsettled.is_some()) != (failed, unsettled)
        || failed && !studio_changed(&settled.failed)
        || unsettled && !studio_changed(&settled.unsettled)
    {
        return Err(format!(
            "the push failed with {:?}, its journal holds {:?}, full={full}",
            settled.failed, settled.unsettled
        ));
    }
    let expected = match (reads, full) {
        (false, _) => &[],
        (true, false) => &SETTLE_SERVICES[..1],
        (true, true) => &SETTLE_SERVICES[..],
    };
    if settled.read_back != expected {
        return Err(format!("read back {:?}, full={full}", settled.read_back));
    }
    let mut wanted = if publishes {
        settled.whole.0.clone()
    } else {
        settled.pushed.clone()
    };
    let edits = [
        (elsewhere == EditedFile, &settled.file_edit),
        (reads && elsewhere == EditedAfterSwaps, &settled.file_edit),
        (reads && elsewhere == SavedDuringSwap, &settled.saved),
    ];
    for (_, (path, entry)) in edits.into_iter().filter(|(made, _)| *made) {
        wanted.entries.insert(path.clone(), entry.clone());
    }
    if settled.files != wanted {
        return Err(format!(
            "the files are not {} at {:?}, full={full}",
            if publishes {
                "what a whole capture writes"
            } else {
                "as the push found them"
            },
            (settled.files.entries.keys().chain(wanted.entries.keys()))
                .filter(|path| settled.files.entries.get(*path) != wanted.entries.get(*path))
                .collect::<BTreeSet<_>>()
        ));
    }
    let studio_moved = elsewhere == Edited || (reads && elsewhere == EditedLate);
    let kept = match &settled.baseline {
        None => studio_moved || stopped,
        Some((_, Some(_))) => publishes && !stopped,
        Some((files, None)) => !publishes && !studio_moved && files == &settled.pushed,
    };
    if !kept {
        return Err(format!(
            "kept a baseline: {}, a pull's sourcemap: {}, full={full}",
            settled.baseline.is_some(),
            (settled.baseline.as_ref()).is_some_and(|(_, sourcemap)| sourcemap.is_some())
        ));
    }
    // A settlement asks of the commit's proof before the push answers, then
    // before and after its swaps, up to where it stops.
    let asks = match (reads, elsewhere) {
        (false, _) => (0, 0),
        (true, EditedLate | EditedFile | SavedDuringSwap) => (2, 1),
        (true, _) => (3, 1),
    };
    if asks != settled.asks {
        return Err(format!(
            "asked Studio of the commit's proof and where it differs {:?} times, not {asks:?}, full={full}",
            settled.asks
        ));
    }
    if publishes && !stopped {
        kept_as_whole(settled)?;
    }
    Ok(())
}

// The oracle is the settlement that reads every service back. Reading back
// only what the push wrote, what Studio says differs from the held proof and
// what refers into those must leave the same files and keep the same
// baseline, which must be what a whole capture of Studio writes.
#[test]
fn seeded_import_settlement_reads_back_only_what_can_differ() {
    use Elsewhere::*;
    let scenarios = Elsewhere::ALL
        .map(|elsewhere| (Import::Whole, elsewhere))
        .into_iter()
        .chain(
            [Untouched, Edited, EditedFile, Fresh].map(|elsewhere| (Import::AddedRoot, elsewhere)),
        )
        .chain(
            [
                Untouched,
                EditedLate,
                EditedFile,
                EditedAfterSwaps,
                ChangedAfterSwaps,
                SavedDuringSwap,
            ]
            .map(|elsewhere| (Import::Linked, elsewhere)),
        )
        .chain([(Import::Replaced, Untouched), (Import::Mixed, Untouched)])
        .collect::<Vec<_>>();
    let count = scenarios.len() as u64;
    crate::tests::support::run_seeds(2 * count, |seed, log| {
        let (import, elsewhere) = scenarios[(seed % count) as usize];
        // A whole import that answers before its settlement fails on a
        // Studio that changes during it, and leaves it to the next command.
        let synchronous = (import == Import::Whole
            && matches!(elsewhere, EditedLate | ChangedAfterSwaps))
            || seed / count % 2 == 1;
        let documents = elsewhere_documents(seed, elsewhere);
        log.push(format!(
            "{import:?} with {elsewhere:?} and {} ServerStorage instances, synchronous={synchronous}",
            documents.before.instances.len()
        ));
        let run = |full| {
            settle_import((import, elsewhere), &documents, full, synchronous)
                .map_err(|error| format!("{error:#}"))
        };
        let (narrow, mut full) = (run(false)?, run(true)?);
        // The files are compared only where Studio says which services it
        // differs in and the push and those leave a service out.
        // An import after a read of all of Studio asks for its instances first.
        let asked = 1 + usize::from(!import.beside_kept());
        let compares =
            narrow.asks.1 == asked && !matches!(elsewhere, Edited | EditedUnseen | Unscoped);
        if (narrow.compared, full.compared) != (usize::from(compares), 0) {
            return Err(format!(
                "compared the files {} times and, in full, {}",
                narrow.compared, full.compared
            ));
        }
        if import.beside_kept() {
            added_roots_left((import, elsewhere, synchronous), &narrow, false)?;
            return added_roots_left((import, elsewhere, synchronous), &full, true);
        }
        let studio =
            encode_settings_bytecode(&documents.after).map_err(|error| error.to_string())?;
        if matches!(elsewhere, EditedFile | EditedAfterSwaps)
            == (store_bytes(&full.files, "ServerStorage") == Some(studio.as_slice()))
        {
            return Err("the full settlement did not write Studio's copy".into());
        }
        let script: &[u8] = if elsewhere == PushedScript {
            b"return 2"
        } else {
            b"return 1"
        };
        if full.files.entries.get(Path::new(SETTLE_SCRIPT)) != Some(&SnapshotEntry::file(script)) {
            return Err("the full settlement did not write Studio's script".into());
        }
        let newer = matches!(
            elsewhere,
            Edited
                | EditedLate
                | EditedFile
                | EditedAfterSwaps
                | ChangedAfterSwaps
                | SavedDuringSwap
        );
        if full.baseline.is_some() == newer {
            return Err(format!("kept a baseline: {}", full.baseline.is_some()));
        }
        if elsewhere == EditedLate {
            // Studio's edit during the readback is for the next pull.
            let pulled = narrow.pushed.entries.get(&full.file_edit.0).cloned();
            full.files
                .entries
                .extend(pulled.map(|pulled| (full.file_edit.0.clone(), pulled)));
        }
        narrowed_like_full(&narrow, &full)?;
        let narrows = matches!(
            elsewhere,
            Untouched
                | EditedLate
                | EditedFile
                | EditedAfterSwaps
                | ChangedAfterSwaps
                | SavedDuringSwap
        ) || synchronous && elsewhere == RemappedLate;
        let expected = if narrows {
            &SETTLE_SERVICES[..1]
        } else {
            &SETTLE_SERVICES[..]
        };
        if narrow.read_back != expected || full.read_back != SETTLE_SERVICES {
            return Err(format!(
                "read back {:?} and, in full, {:?}",
                narrow.read_back, full.read_back
            ));
        }
        Ok(())
    });
}

#[test]
fn zero_capture_verification_paths_checks_all_normal_route_guards() {
    use super::push_flow::zero_capture_verification_paths;
    let root = crate::tests::support::temp_dir("zc-verify-guards");
    let ctx = BoundContext {
        id: 1,
        initialized: true,
        project: root.join("renium.project.jsonc").display().to_string(),
        root: root.display().to_string(),
        source: root.join("src").display().to_string(),
        experience: String::new(),
        resource_lease: None,
        place_id: None,
        game_id: None,
        selector: String::new(),
        runtime_id: Some("rt-1".into()),
        plugin_build: None,
        fingerprint: String::new(),
    };
    let ws_store = PathBuf::from("src/Workspace/.renium.settings.bin");
    let lit_store = PathBuf::from("src/Lighting/.renium.settings.bin");
    let script_path = PathBuf::from("src/ServerScriptService/Main.server.luau");
    let mut mutation_paths = HashSet::new();
    mutation_paths.insert(ws_store.clone());
    mutation_paths.insert(lit_store.clone());

    let mut summary = Map::new();
    summary.insert(
        "fieldVerifiedServices".into(),
        json!(["Workspace", "Lighting"]),
    );
    summary.insert("sourceVerifyFailed".into(), json!(0));
    let empty_gen = HashSet::new();

    assert!(
        zero_capture_verification_paths(
            &ctx,
            &summary,
            &empty_gen,
            &mutation_paths,
            None,
            None,
            false,
            false,
        )
        .is_empty()
    );

    let mut partial_verified = summary.clone();
    partial_verified.insert("fieldVerifiedServices".into(), json!(["Workspace"]));
    let paths = zero_capture_verification_paths(
        &ctx,
        &partial_verified,
        &empty_gen,
        &mutation_paths,
        None,
        None,
        false,
        false,
    );
    assert!(paths.contains(&lit_store));
    assert!(!paths.contains(&ws_store));

    partial_verified.insert("nativeVerifiedServices".into(), json!(["Lighting"]));
    partial_verified.insert("changedAlong".into(), json!({"count": 1}));
    assert!(
        zero_capture_verification_paths(
            &ctx,
            &partial_verified,
            &empty_gen,
            &mutation_paths,
            None,
            None,
            false,
            false,
        )
        .is_empty()
    );

    let mut src_failed = summary.clone();
    src_failed.insert("sourceVerifyFailed".into(), json!(1));
    assert_eq!(
        zero_capture_verification_paths(
            &ctx,
            &src_failed,
            &empty_gen,
            &mutation_paths,
            None,
            None,
            false,
            false,
        )
        .len(),
        2
    );

    for (key, val) in [
        (
            "supplementalImportPendingFields",
            json!([{"service": "Lighting"}]),
        ),
        ("supplementalImportPendingWrites", json!(1)),
        ("protectedPending", json!(1)),
        ("unsupportedProperties", json!(["Foo"])),
        ("changedAlong", json!({"notInFiles": {"count": 1}})),
        ("movedAlong", json!({"notInFiles": {"count": 1}})),
    ] {
        let mut s = summary.clone();
        s.insert(key.into(), val);
        assert_eq!(
            zero_capture_verification_paths(
                &ctx,
                &s,
                &empty_gen,
                &mutation_paths,
                None,
                None,
                false,
                false,
            )
            .len(),
            2,
            "expected {key} to force readback"
        );
    }

    let mut gen_paths = HashSet::new();
    gen_paths.insert(script_path.clone());
    let paths = zero_capture_verification_paths(
        &ctx,
        &summary,
        &gen_paths,
        &mutation_paths,
        None,
        None,
        false,
        false,
    );
    assert!(paths.contains(&script_path));

    assert_eq!(
        zero_capture_verification_paths(
            &ctx,
            &summary,
            &empty_gen,
            &mutation_paths,
            None,
            None,
            true,
            false,
        )
        .len(),
        2
    );
    assert_eq!(
        zero_capture_verification_paths(
            &ctx,
            &summary,
            &empty_gen,
            &mutation_paths,
            None,
            None,
            false,
            true,
        )
        .len(),
        2
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn try_zero_capture_bulk_restore_handles_terrain_fallback_without_retry_and_commits_history()
-> Result<()> {
    let fixture = Fixture::for_service("Workspace")?;
    let root = PathBuf::from(&fixture.context.root);
    let src_dir = PathBuf::from(&fixture.context.source);
    let store_rel = PathBuf::from("instances/Workspace.renium");
    let mut part =
        SettingsBytecodeInstance::new("part-1".into(), "Block".into(), "Part".into(), Some(0));
    part.properties.insert("Transparency".into(), json!(0.25));
    let doc = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![
            SettingsBytecodeInstance::new(
                "ws-0".into(),
                "Workspace".into(),
                "Workspace".into(),
                None,
            ),
            part,
        ],
    };
    let desired_bytes = encode_settings_bytecode(&doc)?;
    fs::write(root.join(&store_rel), &desired_bytes)?;
    let held_project = capture_snapshot(&root, &["src".into(), "instances".into()])?;
    let bridge = fixture.bridge.as_ref().unwrap();
    let runtime = fixture.context.runtime_id.clone().unwrap();
    let stage =
        ExportProjectStage::create_for_comparison(&root, Path::new("src"), &["Workspace".into()])?;
    let source_paths = stage.publish_paths().to_vec();
    let guard = StudioChangeGuard {
        runtime_id: runtime.clone(),
        change_seq: 0,
        tracking_guard_id: None,
        service_generations: BTreeMap::new(),
    };
    let mut push_args = fixture.push_args();
    push_args.yes = true;
    let services = vec!["Workspace".to_string()];
    let initial_state = json!({
        "pushProofScope": {
            "services": ["Workspace"],
            "valuesOnly": { "Workspace": true },
            "changedClassProps": {
                "Workspace": { "Part": ["Transparency"] }
            },
            "expectedTerrainDigest": "digest-1"
        }
    });
    let zctx = ZeroCaptureContext {
        context: &fixture.context,
        bridge,
        services: &services,
        root: &root,
        src_dir: &src_dir,
        source_paths: &source_paths,
        stage: &stage,
        guard: &guard,
        push_args: &push_args,
        initial_state: &initial_state,
        cache_input: None,
    };

    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls_ref = Arc::clone(&calls);
    MUTATION.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |_ctx, _input| {
            calls_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(StagedPushResult {
                read: HashSet::new(),
                generated: ProjectSnapshot::default(),
                summary: Map::from_iter([
                    ("ok".into(), json!(true)),
                    ("fallbackFullCapture".into(), json!(true)),
                    ("fallbackReason".into(), json!("terrain_voxels")),
                ]),
            })
        }));
    });
    let mut scoped_a = Some(held_project.clone());
    let mut sm_a = None;
    let mut release_a = StudioTrackingGuardRelease::new(bridge, &runtime, None);
    let mut relay_a = None;
    let res_a = try_zero_capture_bulk_restore(
        &zctx,
        &mut scoped_a,
        (&mut sm_a, &mut None),
        &mut release_a,
        &mut relay_a,
    )?;
    assert!(
        res_a.is_none(),
        "R5: terrain_voxels fallback must return Ok(None) to run full capture"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "R5: try_zero_capture_bulk_restore must never retry terrain_voxels in place"
    );
    assert!(
        scoped_a.is_some(),
        "R5: fallback must leave scoped_baseline intact for full capture"
    );

    MUTATION.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |_ctx, input| {
            assert_eq!(input.plan.bulk_property_patches.len(), 1);
            assert_eq!(
                input.plan.bulk_property_patches[0]
                    .expected_terrain_digest
                    .as_deref(),
                Some("digest-1")
            );
            Ok(StagedPushResult {
                read: HashSet::new(),
                generated: ProjectSnapshot::default(),
                summary: Map::from_iter([
                    ("ok".into(), json!(true)),
                    ("propertyUpdated".into(), json!(1)),
                    ("sourceVerifyFailed".into(), json!(0)),
                    ("fieldVerifiedServices".into(), json!(["Workspace"])),
                    ("verifiedPushProof".into(), json!({"test": true})),
                    (
                        "_bulkOldValueColumns".into(),
                        json!({
                            "Workspace": [{
                                "propertyName": "Transparency",
                                "encoding": "f32",
                                "count": 1,
                                "rows": "AQAAAA==",
                                "values": "AABAPw=="
                            }]
                        }),
                    ),
                ]),
            })
        }));
    });
    let mut scoped_b = Some(held_project);
    let mut sm_b = None;
    let mut release_b = StudioTrackingGuardRelease::new(bridge, &runtime, None);
    let mut relay_b = None;
    let summary_b = try_zero_capture_bulk_restore(
        &zctx,
        &mut scoped_b,
        (&mut sm_b, &mut None),
        &mut release_b,
        &mut relay_b,
    )?
    .expect("Earlier 2: zero-capture bulk restore must succeed and return summary");
    let history_id = summary_b
        .get("historyId")
        .and_then(Value::as_str)
        .expect("Earlier 2: zero-capture restore must commit a SyncHistory entry");
    assert!(!history_id.is_empty());
    Ok(())
}

#[test]
fn imported_large_store_keeps_retained_previous_and_catches_unchanged_missing_field() -> Result<()>
{
    let make_part = |id: &str, name: &str, uid: &str, props: Vec<(&str, Value)>| {
        let mut inst =
            SettingsBytecodeInstance::new(id.into(), name.into(), "Part".into(), Some(0));
        inst.properties.insert("UniqueId".into(), json!(uid));
        for (k, v) in props {
            inst.properties.insert(k.into(), v);
        }
        inst
    };
    let root =
        || SettingsBytecodeInstance::new("ws".into(), "Workspace".into(), "Workspace".into(), None);

    let mut before_instances = vec![
        root(),
        make_part(
            "part-a",
            "PartA",
            "uid-part-a",
            vec![("Reflectance", json!(0.5))],
        ),
    ];
    let mut desired_instances = vec![
        root(),
        make_part(
            "part-a",
            "PartA",
            "uid-part-a",
            vec![("Reflectance", json!(0.5))],
        ),
    ];
    let mut observed_instances = vec![root(), make_part("part-a", "PartA", "uid-part-a", vec![])];
    for i in 1..16 {
        let id = format!("part-{i}");
        let name = format!("Part_{i}");
        let uid = format!("uid-{i}");
        before_instances.push(make_part(
            &id,
            &name,
            &uid,
            vec![("Transparency", json!(0.1))],
        ));
        desired_instances.push(make_part(
            &id,
            &name,
            &uid,
            vec![("Transparency", json!(0.9))],
        ));
        observed_instances.push(make_part(
            &id,
            &name,
            &uid,
            vec![("Transparency", json!(0.9))],
        ));
    }

    let before_doc = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: before_instances,
    };
    let desired_doc = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: desired_instances,
    };
    let observed_doc = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: observed_instances,
    };
    let retained_previous = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![root()],
    };

    let before_bytes = encode_settings_bytecode(&before_doc)?;
    let desired_bytes = encode_settings_bytecode(&desired_doc)?;
    let observed_bytes = encode_settings_bytecode(&observed_doc)?;
    assert!(crate::settings::bytecode::blocks::is_block_store(
        &desired_bytes
    ));
    assert!(desired_doc.instances.len() >= super::verify::rows::MIN_ROWS);

    let path = PathBuf::from("src/Workspace/Workspace.renium");
    let desired_snap = ProjectSnapshot {
        entries: PathMap::from([(path.clone(), SnapshotEntry::file(desired_bytes.clone()))]),
    };
    let prepared_settings = HashMap::from([(
        path.clone(),
        PreparedEditorSettingsChange {
            previous: retained_previous,
            current: desired_doc,
        },
    )]);
    let (_docs, mut prepared_verification) =
        split_prepared_settings_for_push(prepared_settings, &desired_snap)?;
    let kept = prepared_verification
        .remove(&path)
        .expect("C1: small retained-only previous must be kept for large imported store");
    assert_eq!(kept.previous.instances.len(), 1);
    assert!(
        kept.desired.is_none(),
        "C1: large imported store must not pin whole desired document in prepared_verification"
    );

    let before_entry = SnapshotEntry::file(before_bytes);
    let desired_entry = SnapshotEntry::file(desired_bytes);
    let observed_entry = SnapshotEntry::file(observed_bytes);

    let (mismatch_with_retained, _) = verify::settings_delta_outcome(
        &path,
        (&before_entry, &desired_entry, &observed_entry),
        Some(kept),
        (&[], None),
        (false, false),
    )?;
    let detail = mismatch_with_retained
        .expect("C1: row verification with retained-only previous must catch PartA.Reflectance missing in Studio");
    assert!(
        detail.contains("PartA") && detail.contains("Reflectance"),
        "expected mismatch on PartA.Reflectance, got: {detail}"
    );
    Ok(())
}

/// Only a large store that was read whole is checked row by row, and lets go of
/// what the push wants of it.
#[test]
fn a_store_is_checked_by_its_rows_where_it_is_large_and_read_whole() -> Result<()> {
    use crate::tests::support::{settings_document, settings_instance};
    let path = PathBuf::from("src/Workspace/Workspace.renium");
    for (count, is_unread, keeps) in [(1, false, true), (3, true, true), (3, false, false)] {
        let rows = (0..count).map(|row: usize| {
            let name = ["Workspace", "A", "B"][row];
            let class = if row == 0 { "Workspace" } else { "Folder" };
            settings_instance(name, name, class, (row > 0).then_some(0))
        });
        let mut document = settings_document(rows.collect());
        let bytes = encode_settings_bytecode(&document)?;
        if is_unread {
            crate::settings::held::stand_unchanged(&mut document.instances[2].properties);
        }
        let project = ProjectSnapshot {
            entries: PathMap::from([(path.clone(), SnapshotEntry::file(bytes))]),
        };
        let mut previous = document.clone();
        previous.instances.truncate(3);
        let change = PreparedEditorSettingsChange {
            previous,
            current: document,
        };
        let (_, checked) =
            split_prepared_settings_for_push([(path.clone(), change)].into(), &project)?;
        let desired = checked.get(&path).and_then(|it| it.desired.as_ref());
        assert_eq!(desired.is_some(), keeps, "{count} {is_unread}");
    }
    Ok(())
}

/// The stage gets what Studio read back also where it holds no script of the files:
/// a folder that is new, and a script that changed in one the files have.
#[test]
fn a_readback_brings_new_folders_and_changed_scripts_into_the_stage() -> Result<()> {
    let root = crate::tests::support::temp_dir("readback-folders");
    let _cleanup = OnDrop::new(|| {
        let _ = fs::remove_dir_all(&root);
    });
    let service = Path::new("src/ReplicatedStorage");
    let (script, new) = (service.join("Kit/A.luau"), service.join("New"));
    fs::create_dir_all(root.join(service.join("Kit")))?;
    fs::write(root.join(&script), "return 1")?;
    let services = ["ReplicatedStorage".to_string()];
    let mut stage =
        ExportProjectStage::create_with_background_copy(&root, Path::new("src"), &services)?;
    assert!(stage.virtual_scripts().is_some());
    let files = capture_snapshot(&root, stage.publish_paths())?;
    let mut readback = files.clone();
    let changed = SnapshotEntry::file(b"return 2".to_vec());
    readback.entries.insert(script.clone(), changed);
    readback
        .entries
        .insert(new.clone(), SnapshotEntry::Directory);
    super::push_flow::stage_verified_import_readback(&mut stage, &readback, files.entries.keys())?;
    stage.publish(&root, false)?;
    assert_eq!(fs::read_to_string(root.join(&script))?, "return 2");
    assert!(root.join(&new).is_dir());
    Ok(())
}

#[test]
fn what_studio_did_not_take_is_still_to_be_told() {
    use super::push_flow::summary_has_pending_or_unsupported as is_open;
    for name in [
        "protectedPending",
        "supplementalImportPendingWrites",
        "unsupportedProperties",
        "leftByFilters",
    ] {
        assert!(
            is_open(&Map::from_iter([(name.into(), json!(1))])),
            "{name}"
        );
    }
    assert!(!is_open(&Map::from_iter([("changed".into(), json!(1))])));
}

/// What a file made of a place that was saved with it is known when the file
/// is long gone from the last sync.
#[test]
fn a_saved_place_keeps_the_files_that_describe_its_instances() -> Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.context.experience.clone_from(&fixture.context.root);
    let context = &fixture.context;
    let root = Path::new(&context.root);
    let data = PathBuf::from("src/ReplicatedStorage/Data.json");
    fs::write(root.join(&data), "[1]")?;
    let rojo = r#"{"name":"g","tree":{"ReplicatedStorage":{"$path":"src/ReplicatedStorage"}}}"#;
    fs::write(root.join("default.project.json"), rojo)?;
    let shared = r#"{"schemaVersion":1,"rojoProject":"default.project.json"}"#;
    fs::write(&context.project, shared)?;
    let coordinator = Coordinator::default();
    let setup = coordinator.prepare(context, fixture.bridge.as_ref().unwrap(), writing_pair())?;
    let mut record = load_record(context, &setup.key)?.unwrap();
    let mut sync = |files: &ProjectSnapshot| -> Result<SyncedFiles> {
        record.baseline = Some(StoredSnapshot::write(root, &setup.key, files)?);
        write_record(context, &setup.key, &record)?;
        super::open_place::recorded_sync(root, &setup.key, &record).context("No last sync")
    };
    let mut files = capture_snapshot(root, &["src".into(), "instances".into()])?;
    let state = pull_state_path(root, "place");
    let place = sync(&files)?.copy_to(&state)?;
    fs::remove_file(root.join(&data))?;
    files.entries.remove(&data);
    assert_eq!(sync(&files)?.kept(&data), None);
    let kept = place.kept(&data).context("The file is not kept")?;
    assert_eq!(&*kept, b"[1]");
    Ok(())
}

/// The stores, the projects in folders and the files that describe instances,
/// but none that says nothing of Studio.
#[test]
fn a_saved_place_keeps_the_files_a_sync_reads_and_no_others() -> Result<()> {
    use crate::tests::support::{settings_document, settings_instance};
    let mut fixture = Fixture::new()?;
    fixture.context.experience.clone_from(&fixture.context.root);
    let context = &fixture.context;
    let root = Path::new(&context.root);
    let service = settings_instance("rs", "ReplicatedStorage", "ReplicatedStorage", None);
    let store =
        crate::settings::bytecode::encode_settings_bytecode(&settings_document(vec![service]))?;
    let of_kit = br#"{"name":"Kit","tree":{"$className":"Folder"}}"#;
    let files: [(&str, &[u8], bool); 4] = [
        ("instances/ReplicatedStorage.renium", &store, true),
        (
            "src/ReplicatedStorage/Kit/default.project.json",
            of_kit,
            true,
        ),
        (
            "src/ReplicatedStorage/Told/init.meta.json",
            b"{\"id\":1}",
            true,
        ),
        ("src/ReplicatedStorage/notes.txt", b"mine", false),
    ];
    for (path, bytes, _) in files {
        fs::create_dir_all(root.join(path).parent().unwrap())?;
        fs::write(root.join(path), bytes)?;
    }
    let coordinator = Coordinator::default();
    let setup = coordinator.prepare(context, fixture.bridge.as_ref().unwrap(), writing_pair())?;
    let mut record = load_record(context, &setup.key)?.unwrap();
    let snapshot = capture_snapshot(root, &["src".into(), "instances".into()])?;
    record.baseline = Some(StoredSnapshot::write(root, &setup.key, &snapshot)?);
    write_record(context, &setup.key, &record)?;
    let last = super::open_place::recorded_sync(root, &setup.key, &record).context("No sync")?;
    let place = last.copy_to(&pull_state_path(root, "place"))?;
    for (path, bytes, is_kept) in files {
        let kept = place.kept(Path::new(path));
        let wanted = is_kept.then_some(bytes);
        assert_eq!(kept.as_ref().map(|kept| kept.as_slice()), wanted, "{path}");
    }
    Ok(())
}

#[test]
fn a_record_that_says_nothing_new_is_not_written_again() -> Result<()> {
    let fixture = Fixture::new()?;
    let context = &fixture.context;
    let identity = PairIdentity {
        experience: "experience".into(),
        project: "project".into(),
        fingerprint: String::new(),
        game_id: None,
        place_id: None,
        local_file: None,
    };
    let mut record = day_sim::no_record(&identity);
    write_record(context, "pair", &record)?;
    let path = record_path(context, "pair");
    let long_ago = std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    fs::File::options()
        .write(true)
        .open(&path)?
        .set_modified(long_ago)?;
    write_record(context, "pair", &record)?;
    assert_eq!(fs::metadata(&path)?.modified()?, long_ago);
    record.last_runtime_id = Some("next".into());
    write_record(context, "pair", &record)?;
    assert_ne!(fs::metadata(&path)?.modified()?, long_ago);
    Ok(())
}

/// At a commit from before Renium a start sends the scripts Git changed and
/// writes no store: not the ids that a push gives one, and not with its folder.
#[test]
fn a_start_before_renium_leaves_every_store_unwritten() -> Result<()> {
    use crate::tests::support::settings_instance;

    for (mapped, studio_known) in [(false, false), (false, true), (true, false)] {
        let mut fixture = Fixture::new()?;
        fixture.context.experience.clone_from(&fixture.context.root);
        let context = &fixture.context;
        let bridge = fixture.bridge.as_ref().unwrap();
        let root = Path::new(&context.root);
        let service = PathBuf::from("instances/ReplicatedStorage.renium");
        let (store, script, tree) = match mapped {
            false => (
                service.clone(),
                "src/ReplicatedStorage/Main.luau",
                r#"{"$path":"src/ReplicatedStorage"}"#,
            ),
            true => (
                PathBuf::from("instances/ReplicatedStorage/Shared.renium"),
                "src/shared/Main.luau",
                r#"{"Shared":{"$path":"src/shared"}}"#,
            ),
        };
        let script = PathBuf::from(script);
        let mut document = SettingsBytecode::read_file(&root.join(&service))?;
        if mapped {
            (document.instances).push(settings_instance("Shared", "Shared", "Folder", Some(0)));
            document.write_file(&root.join(&service))?;
            document.instances = vec![settings_instance("Shared", "Shared", "Folder", None)];
        }
        let main = settings_instance("Main", "Main", "ModuleScript", Some(0));
        document.instances.push(main);
        for path in [&store, &script] {
            fs::create_dir_all(root.join(path).parent().unwrap())?;
        }
        document.write_file(&root.join(&store))?;
        fs::write(root.join(&script), "return 1")?;
        let rojo = format!(r#"{{"name":"g","tree":{{"ReplicatedStorage":{tree}}}}}"#);
        fs::write(root.join("default.project.json"), rojo)?;
        let shared = r#"{"schemaVersion":1,"rojoProject":"default.project.json"}"#;
        fs::write(&context.project, shared)?;
        let _selection = bound_context::select_for_thread(context);
        let mut synced = capture_snapshot(root, &["src".into(), "instances".into()])?;
        // A comparison reads what holds services, not the folders around.
        for around in ["src", "instances"] {
            synced.entries.remove(Path::new(around));
        }
        replace_capture(synced.clone());
        let mut after = synced.clone();
        (after.entries).insert(script.clone(), SnapshotEntry::file(b"return 2".to_vec()));
        CAPTURES.with(|slot| slot.borrow_mut().push_back(Box::new(move |_| Ok(after))));
        let coordinator = Coordinator::default();
        let mut setup = coordinator.prepare(context, bridge, writing_pair())?;
        let mut record = load_record(context, &setup.key)?.unwrap();
        record.baseline = Some(StoredSnapshot::write(root, &setup.key, &synced)?);
        write_record(context, &setup.key, &record)?;
        if studio_known {
            let mut tracker = fixture.tracker.lock().unwrap();
            tracker.checkpoint = true;
            let state = tracker_reply(
                &tracker,
                &json!({"includeGenerations": true}),
                "push-fixture",
            );
            drop(tracker);
            coordinator.record_studio_checkpoint(context, &setup.key, (&state, false))?;
            setup.requires_reconcile = false;
        }
        fs::remove_dir_all(root.join("instances"))?;
        fs::write(root.join(&script), "return 2")?;
        let (written, sent) = (store.clone(), script.clone());
        MUTATION.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |_, input| {
                assert!(input.kept_stores.contains(&written));
                // Nor one that no side has yet, where a script gets its row.
                let new = Path::new("instances/ServerStorage.renium");
                assert!(input.kept_stores.contains(new));
                assert_eq!(input.plan.changed_paths, [sent]);
                Ok(StagedPushResult {
                    read: HashSet::new(),
                    generated: ProjectSnapshot::default(),
                    summary: summary(true),
                })
            }));
        });
        coordinator.reconcile_with_gate_held(context, bridge, &mut setup)?;
        assert!(MUTATION.with(|slot| slot.borrow().is_none()));
        assert!(setup.conflicts.is_empty() && setup.error.is_none());
        assert!(!root.join("instances").exists());
        let baseline = load_record(context, &setup.key)?.unwrap().baseline.unwrap();
        let baseline = baseline.load(root, &setup.key)?;
        assert!(baseline.entries.contains_key(&store));
    }
    Ok(())
}

/// Git takes a store away together with the script below another, whose file
/// is `Main.luau` then.
#[test]
fn live_sync_sends_a_script_whose_file_changed_its_form_with_a_lost_store() -> Result<()> {
    use crate::tests::support::settings_instance;

    let mut fixture = Fixture::new()?;
    fixture.context.experience.clone_from(&fixture.context.root);
    let context = &fixture.context;
    let bridge = fixture.bridge.as_ref().unwrap();
    let root = Path::new(&context.root);
    let [store, plain, init, below] = [
        "instances/ReplicatedStorage.renium",
        "src/ReplicatedStorage/Main.luau",
        "src/ReplicatedStorage/Main/init.luau",
        "src/ReplicatedStorage/Main/Below.luau",
    ]
    .map(PathBuf::from);
    let mut document = SettingsBytecode::read_file(&root.join(&store))?;
    let main = document.instances.len();
    for (name, parent) in [("Main", 0), ("Below", main)] {
        (document.instances).push(settings_instance(name, name, "ModuleScript", Some(parent)));
    }
    let bytes = encode_settings_bytecode(&document)?;
    let write = |path: &Path, bytes: &[u8]| {
        crate::system::files::atomic_write_file(&root.join(path), bytes)
    };
    write(&store, &bytes)?;
    write(&init, b"return 2")?;
    write(&below, b"return 3")?;
    let other = root.join("instances/ServerStorage.renium");
    let mut document = crate::bytecode::add_batch::new_store_document(&other, "ServerStorage")?;
    (document.instances).push(settings_instance("Box", "Box", "Folder", Some(0)));
    document.write_file(&other)?;
    let scopes = ["src".into(), "instances".into()];
    let synced = capture_snapshot(root, &scopes)?;
    remember_pushed(context, bridge, &scopes, &synced)?;
    let coordinator = Coordinator::default();
    let setup = coordinator.prepare(context, bridge, writing_pair())?;
    let mut record = load_record(context, &setup.key)?.unwrap();
    record.baseline = Some(StoredSnapshot::write(root, &setup.key, &synced)?);
    write_record(context, &setup.key, &record)?;

    let push = |paths: &[&PathBuf], text: &'static str, kept: usize| -> Result<()> {
        MUTATION.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |_, input| {
                assert!(input.plan.instance_deletes.is_empty());
                let changes = input.collected()?;
                assert_eq!(input.kept_stores.len(), kept);
                let sent = (changes.source_changes.iter())
                    .map(|change| (change.settings_id.as_deref(), change.source.as_deref()))
                    .collect::<Vec<_>>();
                assert_eq!(sent, [(Some("Main"), Some(text))]);
                Ok(StagedPushResult {
                    read: HashSet::new(),
                    generated: ProjectSnapshot::default(),
                    summary: summary(false),
                })
            }));
        });
        let paths = paths.iter().copied().cloned().collect::<Vec<_>>();
        coordinator.push_editor_changes(context, &setup.key, bridge, &paths, (None, None))?;
        assert!(
            MUTATION.with(|slot| slot.borrow_mut().take()).is_none(),
            "nothing was sent"
        );
        Ok(())
    };
    for (gone, text) in [(&init, "return 7"), (&store, "return 8")] {
        write(&init, text.as_bytes())?;
        crate::system::files::away_for_a_moment(&root.join(gone));
        push(&[&init], text, 0)?;
        assert_eq!(fs::read(root.join(&store))?, bytes);
    }
    let take_away = || -> Result<()> {
        fs::remove_dir_all(root.join("src/ReplicatedStorage/Main"))?;
        fs::remove_file(root.join(&store))?;
        write(&plain, b"return 1")
    };
    take_away()?;
    let source = root.join("src");
    let is_lost = |path: &Path| lost_with_a_store([root, &source], path, |lost| lost == store);
    assert_eq!(
        [&store, &init, &below].map(|path| is_lost(path)),
        [true, false, true]
    );
    push(&[&plain], "return 1", 1)?;
    assert!(!root.join(&store).exists());
    let refused = |changed_paths: &[&str]| {
        let mut args = fixture.push_args();
        args.changed_paths = changed_paths.iter().map(PathBuf::from).collect();
        args.replace_studio = false;
        let refused = super::moved_files::follow_before_push(context, bridge, &mut args, false);
        refused.unwrap_err().to_string()
    };
    let never = refused(&["src/ReplicatedStorage/Never.luau"]);
    assert!(never.contains("nor at the last sync"), "{never}");
    // One that is nowhere does not keep the others from Studio.
    let mut args = fixture.push_args();
    let named = [
        "src/ReplicatedStorage/Never.luau",
        "src/ReplicatedStorage/Main.luau",
    ];
    (args.changed_paths, args.replace_studio) = (named.map(PathBuf::from).into(), false);
    let nowhere = super::moved_files::follow_before_push(context, bridge, &mut args, false)?;
    assert_eq!(nowhere, [Path::new(named[0])]);
    assert!(args.changed_paths.contains(&PathBuf::from(named[1])));
    assert!(!args.changed_paths.contains(&nowhere[0]));
    // A service with nothing but mapped folders is named without a store.
    let mut args = fixture.push_args();
    (args.services, args.replace_studio) = (vec!["SoundService".into()], false);
    super::moved_files::follow_before_push(context, bridge, &mut args, false)?;
    document.instances.truncate(1);
    document.write_file(&other)?;
    let taken = refused(&[]);
    assert!(
        taken.starts_with("ServerStorage/Box was deleted or moved into a service"),
        "{taken}"
    );
    (document.instances).push(settings_instance("Box", "Box", "Folder", Some(0)));
    document.write_file(&other)?;

    fs::remove_file(root.join(&plain))?;
    write(&store, &bytes)?;
    write(&init, b"return 2")?;
    write(&below, b"return 3")?;
    push(&[&plain], "return 2", 0)?;

    // The store comes back last: the other form of the file is news before.
    take_away()?;
    push(&[&plain], "return 1", 1)?;
    fs::remove_file(root.join(&plain))?;
    write(&init, b"return 2")?;
    write(&below, b"return 3")?;
    push(&[&init], "return 2", 1)?;
    write(&store, &bytes)?;
    let paths = [plain, init, below, store];
    let pushed =
        coordinator.push_editor_changes(context, &setup.key, bridge, &paths, (None, None))?;
    assert_eq!(pushed.summary["unchanged"], true);

    // An editor that has the file open from before saves it there again.
    let [plain, init, ..] = &paths;
    let synced = capture_snapshot(root, &scopes)?;
    remember_pushed(context, bridge, &scopes, &synced)?;
    write(plain, b"return 4")?;
    push(&[plain], "return 4", 0)?;
    assert!(!root.join(plain).exists());
    assert_eq!(fs::read(root.join(init))?, b"return 4");
    write(plain, b"return 5")?;
    write(init, b"return 6")?;
    let refused =
        coordinator.push_editor_changes(context, &setup.key, bridge, &paths[..2], (None, None));
    let refused = refused.err().map(|error| error.to_string());
    assert!(refused.is_some_and(|error| error.contains("both were edited")));

    // Nothing is written while something waits for a decision, and the
    // refusal names every way to make one.
    let mut record = load_record(context, &setup.key)?.unwrap();
    record.differences = vec!["pull: instances/Workspace.renium".into()];
    write_record(context, &setup.key, &record)?;
    let held =
        coordinator.push_editor_changes(context, &setup.key, bridge, &paths[..1], (None, None));
    let held = held.err().map(|error| error.to_string()).unwrap();
    for way in [
        "rbx lst",
        "--resolve ID=studio|editor",
        "--prefer studio|editor",
        "rbx lof",
    ] {
        assert!(held.contains(way), "{way}: {held}");
    }
    Ok(())
}

/// A start compares both sides whole only where something calls for it.
#[test]
fn a_repeated_start_goes_on_from_the_last_sync() -> Result<()> {
    let fixture = Fixture::new()?;
    let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
    let coordinator = Coordinator::default();
    let first = coordinator.prepare(context, bridge, writing_pair())?;
    assert!(first.requires_reconcile);
    let mut record = load_record(context, &first.key)?.unwrap();
    let root = Path::new(&context.root);
    record.baseline = Some(StoredSnapshot::write(root, &first.key, &fixture.desired)?);
    write_record(context, &first.key, &record)?;
    let again = coordinator.prepare(context, bridge, writing_pair())?;
    assert!(!again.requires_reconcile);
    Ok(())
}

#[test]
fn a_push_of_chosen_files_looks_at_the_mapped_folders_only_where_a_store_is_lost() -> Result<()> {
    let fixture = Fixture::new()?;
    let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
    let root = Path::new(&context.root);
    fs::write(
        root.join("renium.project.jsonc"),
        r#"{"schemaVersion":1,"tree":{"ReplicatedStorage":{"Shared":{"$path":"src/shared"}}}}"#,
    )?;
    let script = PathBuf::from("src/shared/A.luau");
    fs::create_dir_all(root.join("src/shared"))?;
    fs::write(root.join(&script), "return 1")?;
    let scopes = ["src".into(), "instances".into()];
    remember_pushed(context, bridge, &scopes, &capture_snapshot(root, &scopes)?)?;
    let synced = synced_files(context, bridge)?;
    let searches = || config::LOOKED_UP.with(|[_, elsewhere]| elsewhere.take());
    searches();
    let lost = || lost_beside(context, &synced, std::slice::from_ref(&script));
    assert_eq!((lost(), searches()), (Vec::new(), 0));
    let store = PathBuf::from("instances/ReplicatedStorage.renium");
    fs::remove_file(root.join(&store))?;
    assert_eq!((lost(), searches()), (vec![store], 1));
    Ok(())
}

/// The store of a mapped folder has a row for an empty folder in it, which
/// goes with the folder unless it holds more than the files can.
#[test]
fn live_sync_sends_that_an_empty_folder_is_gone() -> Result<()> {
    use crate::tests::support::settings_instance;

    let mut fixture = Fixture::new()?;
    fixture.context.experience.clone_from(&fixture.context.root);
    let context = &fixture.context;
    let bridge = fixture.bridge.as_ref().unwrap();
    let root = Path::new(&context.root);
    fs::write(
        root.join("renium.project.jsonc"),
        r#"{"schemaVersion":1,"tree":{"ReplicatedStorage":{"Shared":{"$path":"src/shared"}}}}"#,
    )?;
    let folders = ["Empty", "Empty/Deep", "Holder"];
    let folders = folders.map(|name| Path::new("src/shared").join(name));
    for folder in &folders {
        fs::create_dir_all(root.join(folder))?;
    }
    fs::write(root.join("src/shared/A.luau"), "return 1")?;
    config::load_project(None, Some(root))?;
    let store = service_settings_path(&root.join("src/shared"));
    assert!(store.ends_with("ReplicatedStorage/Shared.renium"));
    let rows = [
        ("Shared", "Folder", None),
        ("A", "ModuleScript", Some(0)),
        ("Empty", "Folder", Some(0)),
        ("Deep", "Folder", Some(2)),
        ("Holder", "Folder", Some(0)),
        ("Part", "Part", Some(4)),
    ];
    let document = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: (rows.into_iter())
            .map(|(name, class, parent)| settings_instance(name, name, class, parent))
            .collect(),
    };
    fs::create_dir_all(store.parent().unwrap())?;
    document.write_file(&store)?;
    let scopes = ["src".into(), "instances".into()];
    let synced = capture_snapshot(root, &scopes)?;
    remember_pushed(context, bridge, &scopes, &synced)?;
    let coordinator = Coordinator::default();
    let setup = coordinator.prepare(context, bridge, writing_pair())?;
    let mut record = load_record(context, &setup.key)?.unwrap();
    record.baseline = Some(StoredSnapshot::write(root, &setup.key, &synced)?);
    write_record(context, &setup.key, &record)?;

    for folder in &folders[..] {
        let _ = fs::remove_dir_all(root.join(folder));
    }
    MUTATION.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |_, input| {
            let deletes = input.plan.instance_deletes.iter();
            let deleted = deletes.flat_map(|delete| &delete.instances);
            let deleted = deleted.filter_map(|it| it.path_segments.last());
            let deleted = deleted.map(String::as_str).collect::<HashSet<_>>();
            assert!(deleted.contains("Empty"), "{deleted:?}");
            assert!(!deleted.contains("Holder") && !deleted.contains("Part"));
            Ok(StagedPushResult {
                read: HashSet::new(),
                generated: ProjectSnapshot::default(),
                summary: summary(false),
            })
        }));
    });
    coordinator.push_editor_changes(context, &setup.key, bridge, &folders, (None, None))?;
    assert!(
        MUTATION.with(|slot| slot.borrow_mut().take()).is_none(),
        "nothing was sent"
    );
    let held = SettingsBytecode::read_file(&store)?;
    let names = held.instances.iter().map(|row| &*row.name);
    assert_eq!(names.collect::<Vec<_>>(), ["Shared", "A", "Holder", "Part"]);
    Ok(())
}

/// A folder that goes in one step leaves no Folder in Studio, also where an
/// `init` made it a script.
#[test]
fn live_sync_sends_that_a_folder_with_scripts_is_gone() -> Result<()> {
    use crate::tests::support::settings_instance;

    let mut fixture = Fixture::new()?;
    fixture.context.experience.clone_from(&fixture.context.root);
    let context = &fixture.context;
    let bridge = fixture.bridge.as_ref().unwrap();
    let root = Path::new(&context.root);
    fs::write(
        root.join("renium.project.jsonc"),
        r#"{"schemaVersion":1,"tree":{"ReplicatedStorage":{"Shared":{"$path":"src/shared"}}}}"#,
    )?;
    let files = [
        "Plain/x.luau",
        "Plain/Deep/y.luau",
        "Kit/init.luau",
        "Kit/In.luau",
        "Kit/Sub/z.luau",
        "Holder/K/init.luau",
        "Holder/K/w.luau",
        "Lone.luau",
        "Lone/v.luau",
    ];
    let files = files.map(|file| Path::new("src/shared").join(file));
    for file in &files {
        fs::create_dir_all(root.join(file).parent().unwrap())?;
        fs::write(root.join(file), "return 1")?;
    }
    fs::write(root.join("src/shared/A.luau"), "return 1")?;
    config::load_project(None, Some(root))?;
    let store = service_settings_path(&root.join("src/shared"));
    let rows = [
        ("Shared", "Folder", None),
        ("A", "ModuleScript", Some(0)),
        ("Plain", "Folder", Some(0)),
        ("x", "ModuleScript", Some(2)),
        ("Deep", "Folder", Some(2)),
        ("y", "ModuleScript", Some(4)),
        ("Kit", "ModuleScript", Some(0)),
        ("In", "ModuleScript", Some(6)),
        ("Sub", "Folder", Some(6)),
        ("z", "ModuleScript", Some(8)),
        ("Holder", "Folder", Some(0)),
        ("K", "ModuleScript", Some(10)),
        ("w", "ModuleScript", Some(11)),
        ("Lone", "ModuleScript", Some(0)),
        ("v", "ModuleScript", Some(13)),
    ];
    let document = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: (rows.into_iter())
            .map(|(name, class, parent)| settings_instance(name, name, class, parent))
            .collect(),
    };
    fs::create_dir_all(store.parent().unwrap())?;
    document.write_file(&store)?;
    let scopes = ["src".into(), "instances".into()];
    let synced = capture_snapshot(root, &scopes)?;
    remember_pushed(context, bridge, &scopes, &synced)?;
    let coordinator = Coordinator::default();
    let setup = coordinator.prepare(context, bridge, writing_pair())?;
    let mut record = load_record(context, &setup.key)?.unwrap();
    record.baseline = Some(StoredSnapshot::write(root, &setup.key, &synced)?);
    write_record(context, &setup.key, &record)?;

    // The copy of the project that is sent is kept from the push before.
    fs::write(root.join(&files[0]), "return 2")?;
    MUTATION.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(|_, input| {
            crate::editor::sync::collect_project_editor_changes(input.args)?;
            Ok(StagedPushResult {
                read: HashSet::new(),
                generated: ProjectSnapshot::default(),
                summary: summary(false),
            })
        }));
    });
    coordinator.push_editor_changes(context, &setup.key, bridge, &files[..1], (None, None))?;
    fs::remove_file(root.join("src/shared/Lone.luau"))?;
    for folder in ["Plain", "Kit", "Holder", "Lone"] {
        fs::remove_dir_all(root.join("src/shared").join(folder))?;
    }
    MUTATION.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |_, input| {
            let (changes, _) = crate::editor::sync::collect_project_editor_changes(input.args)?;
            let planned = input.plan.instance_deletes.iter();
            let deletes = (planned.chain(&changes.instance_changes))
                .filter(|change| change.mode == "deleteInstances")
                .flat_map(|change| &change.instances);
            let deleted = deletes.filter_map(|it| it.path_segments.last());
            let deleted = deleted.map(String::as_str).collect::<HashSet<_>>();
            for gone in ["Plain", "Kit", "Holder", "Lone"] {
                assert!(deleted.contains(gone), "{gone} of {deleted:?}");
            }
            Ok(StagedPushResult {
                read: HashSet::new(),
                generated: ProjectSnapshot::default(),
                summary: summary(false),
            })
        }));
    });
    coordinator.push_editor_changes(context, &setup.key, bridge, &files, (None, None))?;
    assert!(
        MUTATION.with(|slot| slot.borrow_mut().take()).is_none(),
        "nothing was sent"
    );
    Ok(())
}

/// A Rojo project of `files` and `A.luau` that Live Sync keeps in sync, with the
/// key of the two.
fn synced_rojo_project(
    (source, tree): (&str, &str),
    files: &[&str],
) -> Result<(Fixture, Coordinator, String)> {
    let mut fixture = Fixture::new()?;
    fixture.context.experience.clone_from(&fixture.context.root);
    let project = Path::new(&fixture.context.root).join("default.project.json");
    fixture.context.project = project.display().to_string();
    let context = &fixture.context;
    let bridge = fixture.bridge.as_ref().unwrap();
    let root = Path::new(&context.root);
    let _ = fs::remove_file(root.join("renium.project.jsonc"));
    for folder in ["src", "instances"] {
        let _ = fs::remove_dir_all(root.join(folder));
    }
    fs::write(
        root.join("default.project.json"),
        format!(
            r#"{{ "name": "x", "tree": {{ "$className": "DataModel", "ReplicatedStorage": {tree} }} }}"#
        ),
    )?;
    for file in files.iter().chain([&"A.luau"]) {
        let text = match *file {
            "T/default.project.json" if files.contains(&"T/main.luau") => {
                r#"{ "name": "T", "tree": { "$path": "main.luau" } }"#
            }
            "T/default.project.json" => r#"{ "name": "T", "tree": { "$path": "lib" } }"#,
            _ => "return 1",
        };
        let file = root.join(source).join(file);
        fs::create_dir_all(file.parent().unwrap())?;
        fs::write(file, text)?;
    }
    // The store has the instances as the push of these files left it.
    let services = ["ReplicatedStorage".to_string()];
    let mut sent = config::services_to_send((root, root), &services, &[])?;
    let mut document = sent.remove("ReplicatedStorage").context("No service")?;
    if source == "src/shared" {
        document.instances.remove(0);
        for row in &mut document.instances {
            row.parent_index = row.parent_index.and_then(|above| above.checked_sub(1));
        }
    }
    let store = service_settings_path(&root.join(source));
    fs::create_dir_all(store.parent().unwrap())?;
    document.write_file(&store)?;
    let scopes = ["src".into(), "instances".into()];
    let synced = capture_snapshot(root, &scopes)?;
    remember_pushed(context, bridge, &scopes, &synced)?;
    let coordinator = Coordinator::default();
    let setup = coordinator.prepare(context, bridge, writing_pair())?;
    let mut record = load_record(context, &setup.key)?.unwrap();
    record.baseline = Some(StoredSnapshot::write(root, &setup.key, &synced)?);
    write_record(context, &setup.key, &record)?;
    Ok((fixture, coordinator, setup.key))
}

/// Of the files of one name in a Rojo project, those that go take their own
/// instances with them, whether the project maps a whole service or a folder.
#[test]
fn live_sync_takes_away_the_instances_of_deleted_files_of_one_name() -> Result<()> {
    type Case<'a> = (&'a [&'a str], &'a [&'a str], &'a [&'a str]);
    let cases: [Case; 7] = [
        (
            &["T.luau", "T/default.project.json", "T/main.luau"],
            &["T.luau"],
            &["T ModuleScript"],
        ),
        (
            &["T.server.luau", "T/default.project.json", "T/main.luau"],
            &["T.server.luau"],
            &["T Script"],
        ),
        (
            &["T.luau", "T/default.project.json", "T/lib/init.luau"],
            &["T.luau"],
            &["T ModuleScript"],
        ),
        (
            &["T.server.luau", "T/default.project.json", "T/lib/init.luau"],
            &["T.server.luau"],
            &["T Script"],
        ),
        (
            &["T.client.luau", "T/init.luau"],
            &["T.client.luau", "T"],
            &["T LocalScript", "T ModuleScript"],
        ),
        (
            &["T.lua", "T.luau", "T/init.luau"],
            &["T.lua", "T.luau", "T"],
            &["T ModuleScript", "T ModuleScript", "T ModuleScript"],
        ),
        (
            &["T/init.lua", "T.client.lua", "T/In.lua"],
            &["T"],
            &["T ModuleScript"],
        ),
    ];
    let shapes = [
        (
            "src/ReplicatedStorage",
            r#"{ "$path": "src/ReplicatedStorage" }"#,
        ),
        ("src/shared", r#"{ "Shared": { "$path": "src/shared" } }"#),
    ];
    for (source, tree) in shapes {
        for (files, gone, wanted) in cases {
            let (fixture, coordinator, key) = synced_rojo_project((source, tree), files)?;
            let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
            let root = Path::new(&context.root);
            for path in gone {
                let path = root.join(source).join(path);
                match path.is_dir() {
                    true => fs::remove_dir_all(path)?,
                    false => fs::remove_file(path)?,
                }
            }
            let sent = std::rc::Rc::new(RefCell::new(Vec::new()));
            let told = std::rc::Rc::clone(&sent);
            MUTATION.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move |_, input| {
                    let (changes, _) =
                        crate::editor::sync::collect_project_editor_changes(input.args)?;
                    let planned = input.plan.instance_deletes.iter();
                    for change in planned.chain(&changes.instance_changes) {
                        told.borrow_mut().extend(change.instances.iter().map(|row| {
                            let name = row.path_segments.last().map_or("", String::as_str);
                            format!("{} {name} {}", change.mode, row.class_name)
                        }));
                    }
                    Ok(StagedPushResult {
                        read: HashSet::new(),
                        generated: ProjectSnapshot::default(),
                        summary: summary(false),
                    })
                }));
            });
            let paths = gone.iter().map(|path| Path::new(source).join(path));
            let paths = paths.collect::<Vec<_>>();
            coordinator.push_editor_changes(context, &key, bridge, &paths, (None, None))?;
            let mut sent = sent.take();
            sent.sort();
            let wanted = wanted.iter().map(|row| format!("deleteInstances {row}"));
            assert_eq!(sent, wanted.collect::<Vec<_>>(), "{tree} {files:?}");
        }
    }
    Ok(())
}

/// A renamed folder stays the one it was in Studio with what is in it, also where
/// a file in it that is no script makes an instance.
#[test]
fn live_sync_renames_a_folder_that_holds_a_text() -> Result<()> {
    for shape in RojoPair::SHAPES {
        let files = ["Deep/Er/B.luau", "Deep/Er/Words.txt"];
        let (fixture, coordinator, key) = synced_rojo_project(shape, &files)?;
        let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
        let folder = Path::new(&context.root).join(shape.0);
        fs::rename(folder.join("Deep"), folder.join("Deeper"))?;
        let sent = std::rc::Rc::new(RefCell::new(Vec::new()));
        let told = std::rc::Rc::clone(&sent);
        MUTATION.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |_, input| {
                let (changes, _) = crate::editor::sync::collect_project_editor_changes(input.args)?;
                let named = |path: &[String]| {
                    let below = path.iter().skip_while(|name| !name.starts_with("Deep"));
                    below.map(String::as_str).collect::<Vec<_>>().join(".")
                };
                let deletes = input.plan.instance_deletes.iter();
                let gone = deletes.flat_map(|change| &change.instances);
                let gone = gone.map(|row| (named(&row.path_segments), String::new()));
                let upserts = changes.instance_changes.iter().flat_map(|change| {
                    let rows = change.instances.iter();
                    rows.map(|row| (row, (change.service.clone(), row.settings_id.clone())))
                });
                let there = upserts.map(|(row, id)| {
                    let before = input.plan.previous_paths.get(&id);
                    let before = before.map_or("new".into(), |place| named(&place.path_segments));
                    (before, named(&row.path_segments))
                });
                told.borrow_mut().extend(gone.chain(there));
                Ok(StagedPushResult {
                    read: HashSet::new(),
                    generated: ProjectSnapshot::default(),
                    summary: summary(false),
                })
            }));
        });
        let paths =
            (files.iter()).flat_map(|file| [(*file).into(), file.replace("Deep", "Deeper")]);
        let paths = paths.map(|file: String| Path::new(shape.0).join(file));
        let paths = paths.collect::<Vec<_>>();
        coordinator.push_editor_changes(context, &key, bridge, &paths, (None, None))?;
        let mut sent = sent.take();
        sent.retain(|(before, now)| !(before.is_empty() && now.is_empty()));
        let wanted = [
            ("Deep", "Deeper"),
            ("Deep.Er", "Deeper.Er"),
            ("Deep.Er.Words", "Deeper.Er.Words"),
        ];
        let wanted = wanted.map(|(before, now)| (before.to_string(), now.to_string()));
        assert_eq!(sent, wanted, "{shape:?}");
    }
    Ok(())
}

/// A Rojo project with a Studio beside it, which holds what a push is told.
struct RojoPair {
    fixture: Fixture,
    source: &'static str,
    /// The ids that pushes gave the instances, which Studio keeps.
    ids: Arc<Mutex<Vec<(String, String, String)>>>,
    /// The names of those the last push takes as none of Studio's.
    made: Arc<Mutex<Vec<String>>>,
}

/// An instance in the mapped folder: its name, its class and its attribute. That
/// of a folder's script ends with `/init`, and one below it starts with its name.
type Held = (&'static str, &'static str, Option<u8>);

impl RojoPair {
    /// One that maps a folder below the service, and one that maps all of it.
    const SHAPES: [(&str, &str); 2] = [
        ("src/shared", r#"{ "Shared": { "$path": "src/shared" } }"#),
        (
            "src/ReplicatedStorage",
            r#"{ "$path": "src/ReplicatedStorage" }"#,
        ),
    ];

    fn new((source, tree): (&'static str, &str)) -> Result<Self> {
        let mut fixture = Fixture::new()?;
        fixture.context.experience.clone_from(&fixture.context.root);
        let root = PathBuf::from(&fixture.context.root);
        let project = root.join("default.project.json");
        fixture.context.project = project.display().to_string();
        fs::remove_file(root.join("renium.project.jsonc"))?;
        for folder in ["src", "instances"] {
            fs::remove_dir_all(root.join(folder))?;
        }
        let tree = format!(
            r#"{{ "name": "x", "tree": {{ "$className": "DataModel", "ReplicatedStorage": {tree} }} }}"#
        );
        fs::write(&project, tree)?;
        fs::create_dir_all(root.join(source))?;
        fixture.tracker.lock().unwrap().edits = (sync_services().into_iter())
            .map(|service| (service, json!(0)))
            .collect();
        CAPTURES.with(|slot| slot.borrow_mut().clear());
        Ok(Self {
            fixture,
            source,
            ids: Arc::default(),
            made: Arc::default(),
        })
    }

    fn file(&self, name: &str) -> PathBuf {
        let root = Path::new(&self.fixture.context.root);
        root.join(self.source).join(name)
    }

    /// Gives what `studio` holds to each look at Studio.
    fn show(&self, studio: &Arc<Mutex<Vec<Held>>>) {
        use crate::tests::support::{settings_document, settings_instance};

        let (source, held) = (self.source, Arc::clone(studio));
        let given = Arc::clone(&self.ids);
        crate::snapshot::export::STUDIO_EXPORT.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |services, stage| {
                for name in services {
                    let mut rows = vec![settings_instance(name, name, name, None)];
                    let captured = stage.import_project_root.join(name);
                    let _ = fs::remove_dir_all(&captured);
                    fs::create_dir_all(&captured)?;
                    if name == "ReplicatedStorage" {
                        let mut below = captured.clone();
                        if source == "src/shared" {
                            rows.push(settings_instance("s", "Shared", "Folder", Some(0)));
                            below.push("Shared");
                            fs::create_dir(&below)?;
                        }
                        let above = Some(rows.len() - 1);
                        for &(name, class, attribute) in &*held.lock().unwrap() {
                            let file = format!(
                                "{}.luau",
                                match class {
                                    "LocalScript" => format!("{name}.client"),
                                    "Script" => format!("{name}.server"),
                                    _ => name.to_string(),
                                }
                            );
                            let text = match name {
                                "Twin/init" => "return 2",
                                _ => "return 1",
                            };
                            let name = name.trim_end_matches("/init");
                            let (folder, name) = name.rsplit_once('/').unwrap_or(("", name));
                            let folder = folder.rsplit('/').next().unwrap_or_default();
                            let folder = rows.iter().rposition(|row| row.name == folder);
                            let beside = rows
                                .iter()
                                .filter(|row| row.name == name && row.class_name == class)
                                .count();
                            let given = given.lock().unwrap();
                            let mut given = given
                                .iter()
                                .filter(|(_, own, of)| own == name && of == class);
                            let id = given.nth(beside).map(|(id, ..)| id.clone());
                            let id = id.unwrap_or_else(|| format!("{name} {class} {beside}"));
                            let mut row = settings_instance(id, name, class, folder.or(above));
                            let attribute = attribute.map(|value| ("N".into(), json!(value)));
                            row.attributes.extend(attribute);
                            if class == "StringValue" {
                                row.properties.insert("Value".into(), json!("x"));
                            }
                            rows.push(row);
                            if class.ends_with("Script") {
                                let file = below.join(file);
                                fs::create_dir_all(file.parent().unwrap())?;
                                fs::write(file, text)?;
                            }
                        }
                    }
                    settings_document(rows).write_file(&service_settings_path(&captured))?;
                }
                Ok(())
            }));
        });
    }

    /// Takes what Studio holds into the files, as `rbx pl` or as Live Sync does.
    fn pull(&self, studio: &[Held], live: bool) -> Result<Value> {
        self.show(&Arc::new(Mutex::new(studio.to_vec())));
        let (context, bridge) = (&self.fixture.context, self.fixture.bridge.as_ref().unwrap());
        let services = json!({ "services": ["ReplicatedStorage"] });
        let pulled = crate::automation::runtime::pull_into_files(context, &services, bridge, live)?;
        Ok(pulled.0)
    }

    /// What `rbx ps` sends to a Studio that holds the first of `studio` and the
    /// second after it, and its answer. Studio changed since the last push where
    /// `edited`.
    fn push(
        &self,
        studio: [&[Held]; 2],
        edited: bool,
    ) -> Result<(Vec<String>, Map<String, Value>)> {
        let [before, after] = studio.map(<[Held]>::to_vec);
        let studio = Arc::new(Mutex::new(before));
        self.show(&studio);
        {
            let mut tracker = self.fixture.tracker.lock().unwrap();
            tracker.changed_since_commit = edited;
            tracker.scope = Some(vec!["ReplicatedStorage"]);
        }
        let sent = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&sent);
        self.made.lock().unwrap().clear();
        let made = Arc::clone(&self.made);
        let ids = Arc::clone(&self.ids);
        MUTATION.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |_, mut input| {
                // A plan that names nothing is all there is to send.
                let is_named = !input.args.target_settings_ids.is_empty()
                    || !input.args.changed_paths.is_empty();
                let collected = crate::editor::sync::collect_project_editor_changes;
                let changes = is_named.then(|| collected(input.args)).transpose()?;
                let mut changes = changes.map(|(it, _)| it).unwrap_or_default();
                let collected = &changes.instance_changes;
                for change in input.plan.instance_deletes.iter().chain(collected) {
                    // Studio leaves an instance that it knows by another id.
                    let known = ids.lock().unwrap().clone();
                    let is_other = |name: &str, id: &str| {
                        let named = known.iter().filter(|(_, own, _)| own == name);
                        let ids = named.map(|(id, ..)| id).collect::<Vec<_>>();
                        change.mode == "deleteInstances"
                            && !ids.is_empty()
                            && ids.iter().all(|own| *own != id)
                    };
                    let rows = change.instances.iter().map(|row| {
                        let name = row.path_segments.last().map_or("", String::as_str);
                        if is_other(name, &row.settings_id) {
                            return format!("leaves {name}, as its id is another");
                        }
                        let id = (change.service.clone(), row.settings_id.clone());
                        let was = input.plan.previous_class_names.get(&id);
                        let was = was.map_or(String::new(), |class| format!(" for a {class}"));
                        let came_from = input.plan.previous_paths.get(&id);
                        let came_from = came_from.and_then(|place| place.path_segments.last());
                        let stood = studio.lock().unwrap();
                        let is_there = |from: &String| {
                            let mut names = stood.iter().map(|(name, ..)| {
                                name.trim_end_matches("/init").rsplit('/').next()
                            });
                            names.any(|name| name == Some(from.as_str()))
                        };
                        let was =
                            match came_from.filter(|from| *from != "Shared" && !is_there(from)) {
                                Some(_) => format!("{was}, and Studio has none"),
                                None => was,
                            };
                        let has_text = |it: &crate::editor::types::EditorSourceChange| {
                            it.source.is_some() && it.path_segments == row.path_segments
                        };
                        let is_empty = row.class_name.ends_with("Script")
                            && change.mode != "deleteInstances"
                            && (input.plan).recreates(&change.service, &row.settings_id)
                            && !changes.source_changes.iter().any(has_text);
                        let text = if is_empty { " without its text" } else { "" };
                        format!("{} {name}{was}{text}", change.mode)
                    });
                    seen.lock().unwrap().extend(rows);
                    let new = (change.instances.iter())
                        .filter(|row| input.plan.recreates(&change.service, &row.settings_id))
                        .filter_map(|row| row.path_segments.last().cloned());
                    made.lock().unwrap().extend(new);
                    let mut ids = ids.lock().unwrap();
                    for row in &change.instances {
                        ids.retain(|(id, ..)| *id != row.settings_id);
                        if change.mode != "deleteInstances" {
                            let name = row.path_segments.last().cloned().unwrap_or_default();
                            ids.push((row.settings_id.clone(), name, row.class_name.clone()));
                        }
                    }
                }
                *studio.lock().unwrap() = after;
                let deletes = input.plan.instance_deletes.iter().cloned();
                changes.instance_changes.extend(deletes);
                let (generated, read) = input.written(&mut changes)?;
                Ok(StagedPushResult {
                    read,
                    generated,
                    summary: summary(true),
                })
            }));
        });
        let mut args = self.fixture.push_args();
        args.replace_studio = false;
        let (context, bridge) = (&self.fixture.context, self.fixture.bridge.as_ref().unwrap());
        // As every command that pushes does.
        let _listed = crate::system::listing::ListedOnce::begin();
        super::moved_files::follow_before_push(context, bridge, &mut args, false)?;
        let answer = push_project_replacement(context, bridge, &sync_services(), args)?;
        let mut sent = std::mem::take(&mut *sent.lock().unwrap());
        // What is new names the folder it goes into, too.
        sent.retain(|row| row != "upsertInstances Shared");
        Ok((sent, answer))
    }
}

/// The store names the files of a project in a folder by their own places once an
/// edit wrote it. A push of it makes none of what Studio has of the project again.
#[test]
fn a_push_of_a_value_makes_no_project_of_a_folder_again() -> Result<()> {
    use crate::bytecode::{add_batch::new_store_document, take_in_script_files, write_store};

    for shape in RojoPair::SHAPES {
        let pair = RojoPair::new(shape)?;
        let put = |name: &str| -> Result<()> {
            fs::create_dir(pair.file(name))?;
            let project = format!(r#"{{"name":"{name}","tree":{{"$path":"main.luau"}}}}"#);
            fs::write(pair.file(&format!("{name}/default.project.json")), project)?;
            Ok(fs::write(
                pair.file(&format!("{name}/main.luau")),
                "return 1",
            )?)
        };
        fs::write(pair.file("A.luau"), "return 1")?;
        let store = Path::new(&pair.fixture.context.root).join(match pair.source {
            "src/shared" => "instances/ReplicatedStorage/Shared.renium",
            _ => "instances/ReplicatedStorage.renium",
        });
        write_store(&store, &new_store_document(&store, "")?)?;
        take_in_script_files(&store)?;
        put("N")?;
        let held = ["A", "N"].map(|name| (name, "ModuleScript", None));
        let (sent, answer) = pair.push([&held[..1], &held], false)?;
        assert_eq!(sent, ["upsertInstances N"], "{shape:?} {answer:?}");
        take_in_script_files(&store)?;
        let mut document = SettingsBytecode::read_file(&store)?;
        let row = document.instances.iter_mut().find(|row| row.name == "N");
        let attributes = &mut row.context("No N")?.attributes;
        attributes.insert("N".into(), json!(1));
        write_store(&store, &document)?;
        let edited = [held[0], ("N", "ModuleScript", Some(1))];
        let (sent, answer) = pair.push([&held, &edited], false)?;
        assert_eq!(sent, ["upsertInstances N"], "{shape:?} {answer:?}");
        assert_eq!(*pair.made.lock().unwrap(), [""; 0], "{shape:?}");

        // Studio changed something since, so the two are merged.
        put("M")?;
        let more = [edited[0], edited[1], ("M", "ModuleScript", None)];
        let (sent, answer) = pair.push([&edited, &more], true)?;
        assert_eq!(sent, ["upsertInstances M"], "{shape:?} {answer:?}");
        assert!(pair.file("N/main.luau").is_file());
        let (sent, answer) = pair.push([&more; 2], true)?;
        assert_eq!(sent, [""; 0], "{shape:?} {answer:?}");

        // The store tells a project from the script that came beside it.
        fs::create_dir_all(pair.file("Lib/src"))?;
        let project = r#"{"name":"Lib","tree":{"$path":"src"}}"#;
        fs::write(pair.file("Lib/default.project.json"), project)?;
        fs::write(pair.file("Lib/src/init.luau"), "return 1")?;
        let library = [&more[..], &[("Lib", "ModuleScript", None)]].concat();
        let (sent, answer) = pair.push([&more, &library], false)?;
        assert_eq!(sent, ["upsertInstances Lib"], "{shape:?} {answer:?}");
        fs::write(pair.file("Lib.luau"), "return 1")?;
        let beside = [&library[..], &library[3..]].concat();
        let (sent, answer) = pair.push([&library, &beside], false)?;
        assert_eq!(sent, ["upsertInstances Lib"; 2], "{shape:?} {answer:?}");
        let rows = SettingsBytecode::read_file(&store)?.instances;
        let rows = rows.iter().filter(|row| row.name == "Lib");
        let classes = rows.map(|row| row.class_name.as_str()).collect::<Vec<_>>();
        assert_eq!(classes, ["Folder", "ModuleScript"], "{shape:?}");
    }
    Ok(())
}

/// Renium made the store of a folder that Studio has too, whose id it takes with
/// the first push. That one goes through, and nothing is left to send.
#[test]
fn a_first_push_of_a_store_that_renium_made_goes_through() -> Result<()> {
    use crate::bytecode::{add_batch::new_store_document, write_store};

    let pair = RojoPair::new(RojoPair::SHAPES[0])?;
    for file in ["A.luau", "T.luau"] {
        fs::write(pair.file(file), "return 1")?;
    }
    let store = Path::new(&pair.fixture.context.root);
    let store = store.join("instances/ReplicatedStorage/Shared.renium");
    write_store(&store, &new_store_document(&store, "")?)?;
    let held = ["A", "T"].map(|name| (name, "ModuleScript", None));
    let (_, answer) = pair.push([&held[..1], &held], false)?;
    assert_eq!(answer["ok"], true, "{answer:?}");
    let rows = SettingsBytecode::read_file(&store)?.instances;
    let rows = rows.iter().map(|row| (&*row.settings_id, &*row.name));
    let rows = rows.collect::<Vec<_>>();
    assert_eq!(rows[0], ("s", "Shared"));
    assert_eq!(rows.iter().filter(|(_, name)| *name == "T").count(), 1);
    for edited in [false, true] {
        let (sent, answer) = pair.push([&held; 2], edited)?;
        assert_eq!(sent, [""; 0], "{edited} {answer:?}");
        assert_eq!(answer["unchanged"], true, "{edited} {answer:?}");
    }
    Ok(())
}

/// A script that the store has a row of stays the same one where its file says
/// another kind, also where each file of its name is an instance and the push
/// brings another value beside it.
#[test]
fn a_push_makes_a_script_another_kind_beside_a_changed_value() -> Result<()> {
    for twin in [None, Some(("T.server.luau", "Script"))] {
        let pair = RojoPair::new(RojoPair::SHAPES[0])?;
        fs::write(pair.file("A.luau"), "return 1")?;
        let held = |note: Option<u8>, class: &'static str| {
            let twin = twin.map(|(_, class)| ("T", class, None));
            let rows = [("A", "ModuleScript", note), ("T", class, None)];
            rows.into_iter().chain(twin).collect::<Vec<_>>()
        };
        let before = held(None, "ModuleScript");
        pair.push([&before[..1]; 2], false)?;
        for file in ["T.luau"].into_iter().chain(twin.map(|(file, _)| file)) {
            fs::write(pair.file(file), "return 1")?;
        }
        let (sent, answer) = pair.push([&before[..1], &before], false)?;
        assert_eq!(sent.len(), before.len() - 1, "{twin:?} {answer:?}");

        // An edit of a store that is not there has it pulled.
        pair.pull(&before, false)?;
        let store = Path::new(&pair.fixture.context.root);
        let store = store.join("instances/ReplicatedStorage/Shared.renium");
        let mut document = SettingsBytecode::read_file(&store)?;
        let row = document.instances.iter_mut().find(|row| row.name == "A");
        let attributes = &mut row.context("No A")?.attributes;
        attributes.insert("N".into(), json!(1));
        crate::bytecode::write_store(&store, &document)?;
        fs::rename(pair.file("T.luau"), pair.file("T.client.luau"))?;
        let after = held(Some(1), "LocalScript");
        let (sent, answer) = pair.push([&before, &after], false)?;
        let is_replaced = sent.iter().any(|row| row == "replaceInstances T");
        let is_deleted = sent.iter().any(|row| row.starts_with("deleteInstances"));
        assert!(is_replaced && !is_deleted, "{twin:?} {sent:?} {answer:?}");
        let rows = SettingsBytecode::read_file(&store)?.instances;
        let rows = rows.iter().filter(|row| row.name == "T");
        let mut classes = rows.map(|row| &*row.class_name).collect::<Vec<_>>();
        classes.sort_unstable();
        let wanted = ["LocalScript"]
            .into_iter()
            .chain(twin.map(|(_, class)| class));
        assert_eq!(classes, wanted.collect::<Vec<_>>(), "{twin:?}");
    }
    Ok(())
}

/// Studio has the scripts of one name as Rojo builds them, that of the folder
/// first. A first push finds each where it is, so there is nothing to send.
#[test]
fn a_first_push_finds_the_scripts_that_rojo_built_beside_a_folder() -> Result<()> {
    let library = (
        "Twin/default.project.json",
        r#"{"name":"Twin","tree":{"$path":"lib"}}"#,
    );
    let (own, below) = (("Twin/lib/init.luau", "return 2"), "Twin/lib/In.luau");
    let (init, beside) = (("Twin/init.luau", "return 2"), "Twin/In.luau");
    let kinds: [&[_]; 4] = [
        &[library, own, (below, "return 1")],
        &[library, own],
        &[init, (beside, "return 1")],
        &[init],
    ];
    let shapes = RojoPair::SHAPES.iter();
    for (shape, files) in shapes.flat_map(|shape| kinds.map(|files| (*shape, files))) {
        // In the folder of a service those of a folder are files of one script.
        if shape == RojoPair::SHAPES[1] && !files.contains(&library) {
            continue;
        }
        let pair = RojoPair::new(shape)?;
        for (file, text) in files.iter().chain(&[("Twin.luau", "return 1")]) {
            let file = pair.file(file);
            fs::create_dir_all(file.parent().unwrap())?;
            fs::write(file, text)?;
        }
        let has_child = files.iter().any(|(file, _)| file.ends_with("In.luau"));
        let mut held = vec!["Twin/init", "Twin/In", "Twin"];
        held.retain(|name| has_child || !name.ends_with("In"));
        let held = held.iter().map(|name| (*name, "ModuleScript", None));
        let held = held.collect::<Vec<_>>();
        let (sent, answer) = pair.push([&held, &held], false)?;
        assert_eq!(answer["ok"], json!(true), "{shape:?} {files:?} {answer:?}");
        assert_eq!(sent, [""; 0], "{shape:?} {files:?} {answer:?}");
        // Nor did Studio change anything.
        assert!(
            !answer.contains_key("note"),
            "{shape:?} {files:?} {answer:?}"
        );
    }
    Ok(())
}

/// A library whose folder was deleted goes in Studio too, also where that changed
/// something since, and so do a folder with a script, beside one of its name as
/// well, and a folder that only says its class.
#[test]
fn a_push_sends_that_a_library_or_folder_went() -> Result<()> {
    let library = (
        "Twin/default.project.json",
        r#"{"name":"Twin","tree":{"$path":"lib"}}"#,
    );
    let one_file = (library.0, r#"{"name":"Twin","tree":{"$path":"main.luau"}}"#);
    let (own, below) = (("Twin/lib/init.luau", "return 2"), "Twin/lib/In.luau");
    let (init, beside) = (("Twin/init.luau", "return 2"), "Twin/In.luau");
    let class = ("Twin/init.meta.json", r#"{"className":"Configuration"}"#);
    let kinds: [&[_]; 6] = [
        &[library, own, (below, "return 1")],
        &[library, own],
        &[one_file, ("Twin/main.luau", "return 2")],
        &[init, (beside, "return 1")],
        &[init],
        &[class],
    ];
    let shapes = RojoPair::SHAPES.iter();
    let kinds = shapes.flat_map(|shape| kinds.map(|files| (*shape, files)));
    let kinds = kinds.flat_map(|kind| [None, Some("Twin")].map(|twin| (kind, twin)));
    let mut wrong = Vec::new();
    for (((shape, files), twin), edited) in
        kinds.flat_map(|it| [false, true].map(|edited| (it, edited)))
    {
        // Two scripts without children look alike to a merge in one store, and
        // plain scripts of a whole service are read by another way than this.
        let is_plain = !files.contains(&library) && !files.contains(&one_file);
        if twin.is_some() && files.len() == 1 || is_plain && shape == RojoPair::SHAPES[1] {
            continue;
        }
        let pair = RojoPair::new(shape)?;
        let beside = twin.map(|_| ("Twin.luau", "return 1"));
        let others = beside.iter().chain(&[("A.luau", "return 1")]);
        for (file, text) in files.iter().chain(others) {
            let file = pair.file(file);
            fs::create_dir_all(file.parent().unwrap())?;
            fs::write(file, text)?;
        }
        let has_child = files.iter().any(|(file, _)| file.ends_with("In.luau"));
        let child = has_child.then_some("Twin/In");
        let own = match files.contains(&class) {
            true => ("Twin", "Configuration"),
            false => ("Twin/init", "ModuleScript"),
        };
        let held = |value: Option<u8>| {
            let scripts = [child, twin, Some("A")].into_iter().flatten();
            let held = [own]
                .into_iter()
                .chain(scripts.map(|name| (name, "ModuleScript")));
            let held = held.map(|(name, class)| (name, class, value.filter(|_| name == "A")));
            held.collect::<Vec<_>>()
        };
        let (sent, answer) = pair.push([&held(None); 2], false)?;
        assert_eq!(sent, [""; 0], "{shape:?} {files:?} {twin:?} {answer:?}");
        fs::remove_dir_all(pair.file("Twin"))?;
        let (now, later) = (held(edited.then_some(1)), held(None));
        let left = &later[1 + usize::from(has_child)..];
        let (mut sent, _) = pair.push([&now, left], edited)?;
        sent.retain(|row| row != "deleteInstances In");
        let text = fs::read_to_string(pair.file("Twin.luau")).ok();
        if sent != ["deleteInstances Twin"] || text.as_deref() != twin.map(|_| "return 1") {
            wrong.push(format!(
                "{} {files:?} {twin:?} edited {edited}: {sent:?} {text:?}",
                shape.0
            ));
        }
    }
    assert_eq!(wrong, [""; 0]);
    Ok(())
}

/// A pull takes the files as they were at the last sync, and leaves none of them.
#[test]
fn a_library_or_folder_that_the_files_lost_stays_gone_in_a_pull() -> Result<()> {
    let project = r#"{"name":"Twin","tree":{"$path":"lib"}}"#;
    let library: &[_] = &[
        ("Twin/default.project.json", project),
        ("Twin/lib/init.luau", "return 2"),
    ];
    let class = [("Twin/init.meta.json", r#"{"className":"Configuration"}"#)];
    for (files, own) in [
        (library, ("Twin/init", "ModuleScript", None)),
        (&class, ("Twin", "Configuration", None)),
    ] {
        for (live, studio_has) in [(false, false), (true, false), (false, true), (true, true)] {
            let pair = RojoPair::new(RojoPair::SHAPES[0])?;
            for (file, text) in files.iter().chain(&[("A.luau", "return 1")]) {
                let file = pair.file(file);
                fs::create_dir_all(file.parent().unwrap())?;
                fs::write(file, text)?;
            }
            let held = [own, ("A", "ModuleScript", None)];
            pair.push([&held; 2], false)?;
            fs::remove_dir_all(pair.file("Twin"))?;
            let told = pair.pull(&held[usize::from(!studio_has)..], live)?;
            let case = format!("{files:?} live {live}, Studio has it {studio_has}: {told}");
            assert!(!pair.file("Twin").exists(), "{case}");
            assert_eq!(told["note"], Value::Null, "{case}");
            assert_eq!(told["keptFiles"].is_null(), !studio_has, "{case}");
        }
    }
    Ok(())
}

/// A new library or folder comes as what it is, also with a file beside it that is
/// none of Studio's, and goes again with its files: in a project that has a store for
/// what only Studio holds as well.
#[test]
fn a_push_brings_a_new_folder_and_takes_it_away_again() -> Result<()> {
    type Files = &'static [(&'static str, &'static str)];
    const OF_FILE: &str = r#"{"name":"N","tree":{"$path":"main.luau"}}"#;
    const OF_IN: &str = r#"{"name":"In","tree":{"$path":"lib"}}"#;
    const OF_FOLDER: &str = r#"{"name":"N","tree":{"$path":"lib"}}"#;
    let kinds: [(Files, &str, Option<Held>); 11] = [
        (
            &[("default.project.json", OF_FILE), ("main.luau", "return 1")],
            "ModuleScript",
            None,
        ),
        (
            &[
                ("default.project.json", OF_FOLDER),
                ("lib/init.luau", "return 1"),
            ],
            "ModuleScript",
            None,
        ),
        (
            &[("init.meta.json", r#"{"className":"Configuration"}"#)],
            "Configuration",
            None,
        ),
        (
            &[("Data.json", "1")],
            "Folder",
            Some(("N/Data", "ModuleScript", None)),
        ),
        (
            &[("Deep.model.json", r#"{"ClassName":"Folder"}"#)],
            "Folder",
            Some(("N/Deep", "Folder", None)),
        ),
        (
            &[("Deep.model.json", r#"{"ClassName":"Part"}"#)],
            "Folder",
            Some(("N/Deep", "Part", None)),
        ),
        (
            &[
                ("In/default.project.json", OF_IN),
                ("In/lib/init.luau", "return 1"),
            ],
            "Folder",
            Some(("N/In", "ModuleScript", None)),
        ),
        (
            &[("In.luau", "return 1")],
            "Folder",
            Some(("N/In", "ModuleScript", None)),
        ),
        (
            &[("In/init.meta.json", r#"{"className":"Configuration"}"#)],
            "Folder",
            Some(("N/In", "Configuration", None)),
        ),
        (
            &[("init.luau", "return 1"), ("Data.json", "1")],
            "ModuleScript",
            Some(("N/Data", "ModuleScript", None)),
        ),
        (
            &[("init.luau", "return 1"), ("In.luau", "return 1")],
            "ModuleScript",
            Some(("N/In", "ModuleScript", None)),
        ),
    ];
    let mut wrong = Vec::new();
    for shape in RojoPair::SHAPES {
        for (files, class, inner) in kinds {
            for [readme, has_store, edited] in [
                [false, false, true],
                [true, false, false],
                [false, true, false],
                [true, true, true],
            ] {
                let pair = RojoPair::new(shape)?;
                fs::write(pair.file("A.luau"), "return 1")?;
                fs::create_dir_all(pair.file("L/lib"))?;
                fs::write(
                    pair.file("L/default.project.json"),
                    OF_FOLDER.replace("\"N\"", "\"L\""),
                )?;
                fs::write(pair.file("L/lib/init.luau"), "return 1")?;
                let value = has_store.then_some(("V", "StringValue", None));
                let held = ["A", "L"].map(|name| (name, "ModuleScript", None));
                let held = held.into_iter().chain(value);
                let before = held.collect::<Vec<_>>();
                pair.push([&before[..2]; 2], false)?;
                if has_store {
                    pair.pull(&before, false)?;
                }
                let own = if inner.is_some() && class == "ModuleScript" {
                    "N/init"
                } else {
                    "N"
                };
                let after = before.iter().copied().chain([(own, class, None)]);
                let after = after.chain(inner).collect::<Vec<_>>();
                for (file, text) in files {
                    let file = pair.file("N").join(file);
                    fs::create_dir_all(file.parent().unwrap())?;
                    fs::write(file, text)?;
                }
                if readme {
                    fs::write(pair.file("N/README.md"), "words")?;
                }
                let came = pair.push([&before, &after], false);
                fs::remove_dir_all(pair.file("N"))?;
                let with = |mut held: Vec<Held>| {
                    held[0].2 = edited.then_some(1);
                    held
                };
                let went = pair.push([&with(after), &with(before)], edited);
                let told = [came, went].map(|turn| match turn {
                    Ok((sent, _)) => sent.join(", "),
                    Err(error) => format!("{error:#}"),
                });
                let inner = inner.map(|(name, ..)| format!(", upsertInstances {}", &name[2..]));
                let came = format!("upsertInstances N{}", inner.unwrap_or_default());
                if told != [came, "deleteInstances N".to_owned()] {
                    let what = files[0].1;
                    wrong.push(format!(
                        "{} {what} readme {readme} store {has_store} edited {edited}: {told:?}",
                        shape.0
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}

/// Of a folder that the files lost, what Studio put into it stays, with the folder. One
/// that Studio lost too is no matter, and a pull in between changes nothing. A folder
/// that stood with a README alone is not made again for what comes into it.
#[test]
fn a_push_of_a_lost_folder_leaves_what_studio_put_into_it() -> Result<()> {
    let class = ("init.meta.json", r#"{"className":"Configuration"}"#);
    let kinds: [(_, _, Option<Held>); 3] = [
        (class, "Configuration", None),
        (
            ("Data.json", "1"),
            "Folder",
            Some(("N/Data", "ModuleScript", None)),
        ),
        (
            ("In.luau", "return 1"),
            "Folder",
            Some(("N/In", "ModuleScript", None)),
        ),
    ];
    let mut wrong = Vec::new();
    for shape in RojoPair::SHAPES {
        for ((file, text), class, inner) in kinds {
            for turn in ["own", "gone", "pulled", "readme"] {
                let pair = RojoPair::new(shape)?;
                for folder in ["L/lib", "N"] {
                    fs::create_dir_all(pair.file(folder))?;
                }
                let library = r#"{"name":"L","tree":{"$path":"lib"}}"#;
                fs::write(pair.file("L/default.project.json"), library)?;
                fs::write(pair.file("L/lib/init.luau"), "return 1")?;
                fs::write(pair.file("A.luau"), "return 1")?;
                let held = ["A", "L"].map(|name| (name, "ModuleScript", None));
                let with = |class, more: Option<Held>| {
                    let made = held.into_iter().chain([("N", class, None)]);
                    made.chain(more).collect::<Vec<_>>()
                };
                let whole = with(class, inner);
                let (before, after) = match turn {
                    "readme" => {
                        fs::write(pair.file("N/README.md"), "words")?;
                        let empty = with("Folder", None);
                        pair.push([&empty; 2], false)?;
                        fs::write(pair.file("N").join(file), text)?;
                        (empty, whole)
                    }
                    _ => {
                        fs::write(pair.file("N").join(file), text)?;
                        pair.push([&whole; 2], false)?;
                        fs::remove_dir_all(pair.file("N"))?;
                        let mut now = whole.clone();
                        now.extend((turn == "own").then_some(("N/Own", "Part", None)));
                        match turn {
                            "gone" => (held.to_vec(), held.to_vec()),
                            "own" => (now, with(class, Some(("N/Own", "Part", None)))),
                            _ => (now, held.to_vec()),
                        }
                    }
                };
                if turn == "pulled" {
                    pair.pull(&before, false)?;
                }
                let sent = match pair.push([&before, &after], turn != "readme") {
                    Ok((sent, _)) => sent.join(", "),
                    Err(error) => format!("{error:#}"),
                };
                let name = inner.map(|(name, ..)| &name[2..]);
                let meant = match (turn, name) {
                    ("own", Some(name)) => format!("deleteInstances {name}"),
                    ("own", None) | ("gone", _) => String::new(),
                    // The service tells of a script of its own by its text alone.
                    ("readme", Some("In")) if shape == RojoPair::SHAPES[1] => String::new(),
                    ("readme", Some(name)) => format!("upsertInstances N, upsertInstances {name}"),
                    ("readme", None) => "upsertInstances N for a Folder".into(),
                    _ => "deleteInstances N".into(),
                };
                let stands = pair.file("N").exists();
                if sent != meant || stands != (turn == "readme") {
                    wrong.push(format!("{} {file} {turn}: {sent}, {stands}", shape.0));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}

/// A library that lost its own script first, as when its files are deleted one by one,
/// is a folder with what is left, also where the store knows it as a script.
#[test]
fn a_push_of_a_library_without_its_script_sends_a_folder() -> Result<()> {
    for shape in RojoPair::SHAPES {
        let pair = RojoPair::new(shape)?;
        fs::create_dir_all(pair.file("N/lib"))?;
        let library = r#"{"name":"N","tree":{"$path":"lib"}}"#;
        fs::write(pair.file("N/default.project.json"), library)?;
        fs::write(pair.file("N/lib/init.luau"), "return 1")?;
        fs::write(pair.file("N/lib/In.luau"), "return 1")?;
        let with = |own| {
            let script = ("N/In", "ModuleScript", None);
            [own, script]
        };
        let (plain, edited) = (
            ("N/init", "ModuleScript", None),
            ("N/init", "ModuleScript", Some(1)),
        );
        pair.push([&with(plain); 2], false)?;
        pair.pull(&with(edited), false)?;
        fs::remove_file(pair.file("N/lib/init.luau"))?;
        let folder = with(("N", "Folder", Some(1)));
        let (sent, answer) = pair.push([&with(edited), &folder], true)?;
        assert_eq!(sent, ["replaceInstances N"], "{shape:?} {answer:?}");
        fs::remove_dir_all(pair.file("N"))?;
        let (sent, answer) = pair.push([&folder, &[]], false)?;
        assert!(
            sent.contains(&"deleteInstances N".into()),
            "{shape:?} {sent:?} {answer:?}"
        );
    }
    Ok(())
}

/// The files of a library can go in any order, with a push at each moment: the last one
/// leaves nothing of it, and the next library comes as if none had been there.
#[test]
fn a_push_leaves_nothing_of_a_library_that_goes_file_by_file() -> Result<()> {
    const PROJECT: &str = "default.project.json";
    const CLASS: &str = "init.meta.json";
    /// What Studio has of the files of `N`, where they make something.
    fn made(files: &[&str]) -> Option<Vec<Held>> {
        let has = |file: &str| files.contains(&file);
        let of = |at: [&'static str; 4], init: bool, others: [bool; 2]| {
            let own = if init && others != [false; 2] {
                at[1]
            } else {
                at[0]
            };
            let own = (own, if init { "ModuleScript" } else { "Folder" }, None);
            let others = [(at[2], others[0]), (at[3], others[1])];
            let others = others.into_iter().filter(|(_, has)| *has);
            let others = others.map(|(name, _)| (name, "ModuleScript", None));
            [own].into_iter().chain(others).collect::<Vec<_>>()
        };
        let (init, data, script) = (
            has("lib/init.luau"),
            has("lib/Data.json"),
            has("lib/In.luau"),
        );
        let of_lib = init || data || script;
        let of_main = has("main.luau");
        if has(PROJECT) {
            return match (of_lib, of_main) {
                (true, _) => Some(of(["N", "N/init", "N/Data", "N/In"], init, [data, script])),
                (_, true) => Some(vec![("N", "ModuleScript", None)]),
                _ => None,
            };
        }
        let class = if has(CLASS) {
            "Configuration"
        } else {
            "Folder"
        };
        let mut held = vec![("N", class, None)];
        held.extend(has("Data.json").then_some(("N/Data", "ModuleScript", None)));
        held.extend(has("In.luau").then_some(("N/In", "ModuleScript", None)));
        if of_lib {
            let names = ["N/lib", "N/lib/init", "N/lib/Data", "N/lib/In"];
            held.extend(of(names, init, [data, script]));
        }
        held.extend(of_main.then_some(("N/main", "ModuleScript", None)));
        Some(held)
    }
    let kinds: [&[&str]; 6] = [
        &[CLASS, "Data.json"],
        &[CLASS, "In.luau"],
        &[PROJECT, "lib/init.luau"],
        &[PROJECT, "lib/init.luau", "lib/Data.json"],
        &[PROJECT, "lib/init.luau", "lib/In.luau"],
        &[PROJECT, "main.luau"],
    ];
    let mut checks = Cases::default();
    for shape in RojoPair::SHAPES {
        for files in kinds {
            for left in 1..(1 << files.len()) - 1 {
                checks.add(move |_| {
                    let pair = RojoPair::new(shape)?;
                    fs::write(pair.file("A.luau"), "return 1")?;
                    fs::write(pair.file("B.json"), "1")?;
                    let own = [
                        ("A", "ModuleScript", None),
                        ("B", "ModuleScript", None),
                        ("V", "StringValue", None),
                    ];
                    let with = |held: &[Held]| [&own[..], held].concat();
                    let source = if files.contains(&"main.luau") {
                        "main.luau"
                    } else {
                        "lib"
                    };
                    let project = format!(r#"{{"name":"N","tree":{{"$path":"{source}"}}}}"#);
                    let write = || -> Result<()> {
                        for file in files {
                            let text = match *file {
                                PROJECT => &project,
                                CLASS => r#"{"className": "Configuration"}"#,
                                "Data.json" | "lib/Data.json" => "1",
                                _ => "return 1",
                            };
                            let file = pair.file("N").join(file);
                            fs::create_dir_all(file.parent().unwrap())?;
                            fs::write(file, text)?;
                        }
                        Ok(())
                    };
                    pair.push([&own[..2]; 2], false)?;
                    pair.pull(&own, false)?;
                    write()?;
                    let whole = with(&made(files).unwrap());
                    pair.push([&own, &whole], false)?;
                    let stays = (files.iter().enumerate())
                        .filter(|(at, _)| left & (1 << at) != 0)
                        .map(|(_, file)| *file)
                        .collect::<Vec<_>>();
                    for file in files.iter().filter(|file| !stays.contains(file)) {
                        fs::remove_file(pair.file("N").join(file))?;
                    }
                    let what = format!("{} {files:?} first to {stays:?}", shape.0);
                    let (half, steps) = match made(&stays) {
                        Some(half) => {
                            let half = with(&half);
                            let (sent, _) = pair.push([&whole, &half], false)?;
                            (half, sent)
                        }
                        None => (whole.clone(), Vec::new()),
                    };
                    fs::remove_dir_all(pair.file("N"))?;
                    let (sent, _) = pair.push([&half, &own], false)?;
                    let top = sent
                        .iter()
                        .filter(|row| !row.starts_with("deleteInstances"));
                    assert!(
                        sent.contains(&"deleteInstances N".into()) && top.count() == 0,
                        "{what}: {steps:?}, then {sent:?}"
                    );
                    write()?;
                    let (sent, _) = pair.push([&own, &whole], false)?;
                    let odd = sent.iter().filter(|row| {
                        !row.starts_with("upsertInstances")
                            || row.contains(" for a ")
                            || row.contains("none")
                    });
                    assert!(
                        sent.contains(&"upsertInstances N".into()) && odd.count() == 0,
                        "{what}: {steps:?}, and again {sent:?}"
                    );
                    Ok(())
                });
            }
        }
    }
    checks.run()
}

/// What a library holds besides scripts is in a store of its own, which goes with it: of
/// its files one may go before the others.
#[test]
fn a_library_that_goes_file_by_file_goes_with_its_store() -> Result<()> {
    let (own, folder) = (("N/init", "ModuleScript", None), ("N", "Folder", None));
    let data = ("N/Data", "ModuleScript", None);
    let parts = [
        (None, &[][..], &[][..]),
        (
            Some("lib/init.luau"),
            &[folder, data],
            &["replaceInstances N"],
        ),
        (Some("lib/Data.json"), &[own], &["deleteInstances Data"]),
    ];
    let mut wrong = Vec::new();
    for (shape, edited) in RojoPair::SHAPES
        .iter()
        .flat_map(|it| [(it, false), (it, true)])
    {
        for (part, left, tells) in parts {
            let pair = RojoPair::new(*shape)?;
            fs::create_dir_all(pair.file("N/lib"))?;
            let library = r#"{"name":"N","tree":{"$path":"lib"}}"#;
            fs::write(pair.file("N/default.project.json"), library)?;
            fs::write(pair.file("N/lib/init.luau"), "return 1")?;
            fs::write(pair.file("N/lib/Data.json"), "1")?;
            let whole = [own, data];
            pair.push([&[], &whole], false)?;
            let mut held = &whole[..];
            let mut told = Vec::new();
            if let Some(part) = part {
                fs::remove_file(pair.file("N").join(part))?;
                let (sent, _) = pair.push([held, left], edited)?;
                told = sent;
                held = left;
            }
            fs::remove_dir_all(pair.file("N"))?;
            let (sent, _) = pair.push([held, &[]], edited)?;
            if told != tells || sent != ["deleteInstances N"] {
                wrong.push(format!(
                    "{} {part:?} edited {edited}: {told:?}, then {sent:?}",
                    shape.0
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}

/// A folder of a mapped project that holds nothing is an instance too: a push
/// sends it as it comes and as it goes, and leaves what Studio did to one.
#[test]
fn a_push_sends_an_empty_folder_that_came_or_went() -> Result<()> {
    for shape in RojoPair::SHAPES {
        let pair = RojoPair::new(shape)?;
        fs::create_dir(pair.file("Empty"))?;
        fs::write(pair.file("A.luau"), "return 1")?;
        let script = ("A", "ModuleScript", None);
        let with = |folder| [script, (folder, "Folder", None)];
        let (sent, answer) = pair.push([&with("Empty"); 2], false)?;
        assert_eq!(sent, [""; 0], "{shape:?} {answer:?}");
        fs::remove_dir(pair.file("Empty"))?;
        let (sent, answer) = pair.push([&with("Empty"), &[script]], false)?;
        assert_eq!(sent, ["deleteInstances Empty"], "{shape:?} {answer:?}");
        fs::create_dir(pair.file("New"))?;
        let (sent, answer) = pair.push([&[script], &with("New")], false)?;
        assert_eq!(sent, ["upsertInstances New"], "{shape:?} {answer:?}");
        let (sent, answer) = pair.push([&with("Studios"); 2], true)?;
        assert_eq!(sent, [""; 0], "{shape:?} {answer:?}");
    }
    Ok(())
}

/// No file and no store tells Live Sync of such a folder in a Rojo project.
#[test]
fn live_sync_sends_an_empty_folder_of_a_rojo_project() -> Result<()> {
    for shape in RojoPair::SHAPES {
        let pair = RojoPair::new(shape)?;
        let (context, bridge) = (&pair.fixture.context, pair.fixture.bridge.as_ref().unwrap());
        let root = Path::new(&context.root);
        fs::write(pair.file("A.luau"), "return 1")?;
        let scopes = ["src".into(), "instances".into()];
        let synced = capture_snapshot(root, &scopes)?;
        remember_pushed(context, bridge, &scopes, &synced)?;
        let coordinator = Coordinator::default();
        let setup = coordinator.prepare(context, bridge, writing_pair())?;
        let mut record = load_record(context, &setup.key)?.unwrap();
        record.baseline = Some(StoredSnapshot::write(root, &setup.key, &synced)?);
        write_record(context, &setup.key, &record)?;
        fs::create_dir(pair.file("New"))?;
        let new = Path::new(shape.0).join("New");
        let sent = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&sent);
        MUTATION.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |_, input| {
                (seen.lock().unwrap()).extend(input.plan.changed_paths.iter().cloned());
                Ok(StagedPushResult {
                    read: HashSet::new(),
                    generated: ProjectSnapshot::default(),
                    summary: summary(false),
                })
            }));
        });
        let changed = std::slice::from_ref(&new);
        coordinator.push_editor_changes(context, &setup.key, bridge, changed, (None, None))?;
        assert_eq!(*sent.lock().unwrap(), [new], "{shape:?}");
    }
    Ok(())
}

/// A script goes with the file that gives it values, whether the last push
/// brought both or they were there before.
#[test]
fn a_push_sends_that_a_script_went_with_its_meta_file() -> Result<()> {
    for shape in RojoPair::SHAPES {
        for is_new in [false, true] {
            let pair = RojoPair::new(shape)?;
            fs::write(pair.file("A.luau"), "return 1")?;
            fs::write(pair.file("A.meta.json"), "{}")?;
            let script = ("A", "ModuleScript", None);
            let alone = [script];
            let both = [script, ("T", "ModuleScript", Some(1))];
            if is_new {
                let (sent, answer) = pair.push([&alone; 2], false)?;
                assert_eq!(sent, [""; 0], "{shape:?} {answer:?}");
            }
            fs::write(pair.file("T.luau"), "return 1")?;
            let meta = r#"{"attributes":{"N":1}}"#;
            fs::write(pair.file("T.meta.json"), meta)?;
            let before = if is_new { &alone[..] } else { &both };
            let (sent, answer) = pair.push([before, &both], false)?;
            assert_eq!(!sent.is_empty(), is_new, "{shape:?} {sent:?} {answer:?}");
            for name in ["T.luau", "T.meta.json"] {
                fs::remove_file(pair.file(name))?;
            }
            let (sent, answer) = pair.push([&both, &alone], false)?;
            assert_eq!(sent, ["deleteInstances T"], "{shape:?} {is_new} {answer:?}");
        }
    }
    Ok(())
}

/// Files of one name go, with or beside a script that has a meta file, and leave
/// no rows in the stores.
#[test]
fn a_push_sends_that_files_of_one_name_went() -> Result<()> {
    let (text, meta) = ("return 1", r#"{"attributes":{"N":1}}"#);
    let model = r#"{"className":"StringValue","properties":{"Value":"x"}}"#;
    let script = ("A", "ModuleScript", None);
    let [module, local, value] =
        ["ModuleScript", "LocalScript", "StringValue"].map(|class| ("T", class, None));
    let marked = ("T.x", "LocalScript", Some(1));
    let of_marked = [("T.x.client.luau", text), ("T.x.meta.json", meta)];
    let beside = |files: &[(&'static str, &'static str)]| [files, &of_marked].concat();
    let both = [("T.luau", text), ("T.client.luau", text)];
    let cases = [
        (
            beside(&[both[0], both[1], ("T.model.json", model)]),
            vec![module, local, marked, value],
        ),
        (
            beside(&[both[0], ("T.txt", "x")]),
            vec![module, value, marked],
        ),
        (
            [&both[..], &[("T.meta.json", meta)]].concat(),
            vec![
                ("T", "ModuleScript", Some(1)),
                ("T", "LocalScript", Some(1)),
            ],
        ),
        (
            [&both[..], &[("T.meta.json", meta), ("T.txt", "x")]].concat(),
            vec![
                ("T", "ModuleScript", Some(1)),
                ("T", "LocalScript", Some(1)),
                ("T", "StringValue", Some(1)),
            ],
        ),
    ];
    let mut checks = Cases::default();
    for shape in RojoPair::SHAPES {
        for (files, made) in &cases {
            checks.add(move |_| {
                let pair = RojoPair::new(shape)?;
                fs::write(pair.file("A.luau"), text)?;
                fs::write(pair.file("A.meta.json"), "{}")?;
                let (sent, answer) = pair.push([&[script]; 2], false)?;
                assert_eq!(sent, [""; 0], "{shape:?} {answer:?}");
                for (file, text) in files {
                    fs::write(pair.file(file), text)?;
                }
                let all = [&[script], &made[..]].concat();
                let (sent, answer) = pair.push([&[script], &all], false)?;
                assert_eq!(sent.len(), made.len(), "{shape:?} {files:?} {answer:?}");
                for (file, _) in files {
                    fs::remove_file(pair.file(file))?;
                }
                let (mut sent, answer) = pair.push([&all, &[script]], false)?;
                sent.sort();
                let wanted = made.iter().map(|row| format!("deleteInstances {}", row.0));
                let mut wanted = wanted.collect::<Vec<_>>();
                wanted.sort();
                assert_eq!(sent, wanted, "{shape:?} {files:?} {answer:?}");
                let store = Path::new(&pair.fixture.context.root).join(match pair.source {
                    "src/shared" => "instances/ReplicatedStorage/Shared.renium",
                    _ => "instances/ReplicatedStorage.renium",
                });
                if store.exists() {
                    let mut held = SettingsBytecode::read_file(&store)?.instances;
                    held.retain(|row| row.name.starts_with('T'));
                    assert_eq!(held.len(), 0, "{shape:?} {files:?}");
                }
                Ok(())
            });
        }
    }
    checks.run()
}

/// Files of one name go after the folder of that name did.
#[test]
fn a_push_sends_that_files_went_after_the_folder_of_their_name() -> Result<()> {
    let text = "return 1";
    let beside = [
        ("T.x.luau", text),
        ("T.x.client.luau", text),
        ("T.x.txt", "x"),
        ("T.x.meta.json", r#"{"attributes":{"N":1}}"#),
    ];
    let script = ("A", "ModuleScript", None);
    let of = |class, attribute| ("T.x", class, attribute);
    let left = [
        script,
        of("ModuleScript", Some(1)),
        of("LocalScript", Some(1)),
        of("StringValue", Some(1)),
    ];
    let all = [&[script, ("T.x/init", "ModuleScript", None)], &left[1..]].concat();
    for shape in RojoPair::SHAPES {
        let pair = RojoPair::new(shape)?;
        fs::write(pair.file("A.luau"), text)?;
        fs::write(pair.file("A.meta.json"), "{}")?;
        let (sent, answer) = pair.push([&[script]; 2], false)?;
        assert_eq!(sent, [""; 0], "{shape:?} {answer:?}");
        for (file, text) in beside {
            fs::write(pair.file(file), text)?;
        }
        fs::create_dir(pair.file("T.x"))?;
        fs::write(pair.file("T.x").join("init.luau"), text)?;
        let (sent, answer) = pair.push([&[script], &all], false)?;
        assert_eq!(sent.len(), 4, "{shape:?} {answer:?}");
        fs::remove_dir_all(pair.file("T.x"))?;
        let (sent, answer) = pair.push([&all, &left], false)?;
        assert_eq!(sent, ["deleteInstances T.x"], "{shape:?} {answer:?}");
        for (file, _) in beside {
            fs::remove_file(pair.file(file))?;
        }
        let (sent, answer) = pair.push([&left, &[script]], false)?;
        assert_eq!(sent, ["deleteInstances T.x"; 3], "{shape:?} {answer:?}");
    }
    Ok(())
}

/// The parts of a project file go for it, and only what a service is given
/// otherwise than before is sent.
#[test]
fn live_sync_sends_the_values_of_a_project_file_alone() -> Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.context.experience.clone_from(&fixture.context.root);
    let context = &fixture.context;
    let bridge = fixture.bridge.as_ref().unwrap();
    let root = Path::new(&context.root);
    let write = |hour: u8| {
        let tree = format!(
            r#"{{"Lighting":{{"$properties":{{"ClockTime":{hour}}}}},"Workspace":{{"$properties":{{"Gravity":150}}}}}}"#
        );
        let project = format!(r#"{{"schemaVersion":1,"sourceRoot":"src","tree":{tree}}}"#);
        fs::write(root.join("renium.project.jsonc"), project)
    };
    write(9)?;
    let parts = ["Lighting", "Workspace"].map(|it| Path::new("renium.project.jsonc").join(it));
    let scopes = [
        "src".into(),
        "instances".into(),
        parts[0].clone(),
        parts[1].clone(),
    ];
    let synced = capture_snapshot(root, &scopes)?;
    remember_pushed(context, bridge, &scopes, &synced)?;
    let coordinator = Coordinator::default();
    let setup = coordinator.prepare(context, bridge, writing_pair())?;
    let mut record = load_record(context, &setup.key)?.unwrap();
    record.baseline = Some(StoredSnapshot::write(root, &setup.key, &synced)?);
    write_record(context, &setup.key, &record)?;

    write(7)?;
    MUTATION.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |_, input| {
            assert_eq!(
                input.plan.changed_paths,
                [Path::new("instances/Lighting.renium")]
            );
            Ok(StagedPushResult {
                read: HashSet::new(),
                generated: ProjectSnapshot::default(),
                summary: summary(false),
            })
        }));
    });
    let push =
        || coordinator.push_editor_changes(context, &setup.key, bridge, &parts, (None, None));
    push()?;
    assert!(MUTATION.with(|slot| slot.borrow_mut().take()).is_none());
    assert_eq!(push()?.summary["unchanged"], true);
    Ok(())
}

/// `rbx ps NEW.luau` gives the script a row in the store too. Live Sync, which
/// finds both changed, would make it a second time.
#[test]
fn live_sync_sends_nothing_again_that_a_command_sent() -> Result<()> {
    use crate::tests::support::settings_instance;

    let mut fixture = Fixture::new()?;
    fixture.context.experience.clone_from(&fixture.context.root);
    let context = &fixture.context;
    let bridge = fixture.bridge.as_ref().unwrap();
    let root = Path::new(&context.root);
    let [store, new] = [
        "instances/ReplicatedStorage.renium",
        "src/ReplicatedStorage/New.luau",
    ]
    .map(PathBuf::from);
    let scopes = ["src".into(), "instances".into()];
    let synced = capture_snapshot(root, &scopes)?;
    remember_pushed(context, bridge, &scopes, &synced)?;
    let coordinator = Coordinator::default();
    let setup = coordinator.prepare(context, bridge, writing_pair())?;
    let mut record = load_record(context, &setup.key)?.unwrap();
    record.baseline = Some(StoredSnapshot::write(root, &setup.key, &synced)?);
    write_record(context, &setup.key, &record)?;

    let mut document = SettingsBytecode::read_file(&root.join(&store))?;
    (document.instances).push(settings_instance("New", "New", "ModuleScript", Some(0)));
    document.write_file(&root.join(&store))?;
    crate::system::files::atomic_write_file(&root.join(&new), b"return 1")?;
    remember_pushed(context, bridge, &scopes, &capture_snapshot(root, &scopes)?)?;
    let paths = [new.clone(), store];
    let pushed =
        coordinator.push_editor_changes(context, &setup.key, bridge, &paths, (None, None))?;
    assert_eq!(pushed.summary["unchanged"], true);

    // Live Sync knows of the script from then on.
    fs::remove_file(root.join(&new))?;
    MUTATION.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |_, input| {
            assert!(input.plan.changed_paths.contains(&new));
            Ok(StagedPushResult {
                read: HashSet::new(),
                generated: ProjectSnapshot::default(),
                summary: summary(false),
            })
        }));
    });
    coordinator.push_editor_changes(context, &setup.key, bridge, &paths[..1], (None, None))?;
    assert!(MUTATION.with(|slot| slot.borrow_mut().take()).is_none());
    Ok(())
}

/// A script whose file is gone for a moment may be taken for one that moved to
/// a new file. Its own file is that of a new script once it is back.
#[test]
fn a_file_that_is_back_where_a_script_moved_from_is_sent() -> Result<()> {
    use super::moved_files::{Chosen, Reach, follow_moved_files, with_moved};
    use crate::tests::support::settings_instance;

    let mut fixture = Fixture::new()?;
    fixture.context.experience.clone_from(&fixture.context.root);
    let context = &fixture.context;
    let bridge = fixture.bridge.as_ref().unwrap();
    let root = Path::new(&context.root);
    let store = root.join("instances/ReplicatedStorage.renium");
    let [old, new, respelled] =
        ["Old", "New", "old"].map(|name| root.join(format!("src/ReplicatedStorage/{name}.luau")));
    let mut document = SettingsBytecode::read_file(&store)?;
    (document.instances).push(settings_instance("Old", "Old", "ModuleScript", Some(0)));
    document.write_file(&store)?;
    crate::system::files::atomic_write_file(&old, b"return 1")?;
    let scopes = ["src".into(), "instances".into()];
    remember_pushed(context, bridge, &scopes, &capture_snapshot(root, &scopes)?)?;
    let synced = synced_files(context, bridge)?;
    let held = fs::read(&store)?;

    for (now, is_back) in [(new, true), (respelled, false)] {
        fs::rename(&old, &now)?;
        let chosen = Chosen::new(root, std::slice::from_ref(&now));
        let followed = follow_moved_files(context, bridge, &synced, Reach::Some(&chosen))?;
        if is_back {
            fs::copy(&now, &old)?;
        }
        let sent = with_moved(context, &synced, followed, &chosen)?;
        let mut expected = vec![store.clone(), now.clone()];
        if is_back || !old.exists() {
            expected.push(old.clone());
        }
        expected.sort();
        assert_eq!(sent, expected);
        fs::rename(&now, &old)?;
        crate::system::files::atomic_write_file(&store, &held)?;
    }

    // The store has the script there already, as a command that renamed it left it.
    document.instances.last_mut().unwrap().name = "New".into();
    document.write_file(&store)?;
    let new = old.with_file_name("New.luau");
    fs::copy(&old, &new)?;
    let chosen = Chosen::new(root, std::slice::from_ref(&new));
    let followed = follow_moved_files(context, bridge, &synced, Reach::Some(&chosen))?;
    let sent = with_moved(context, &synced, followed, &chosen)?;
    assert_eq!(sent, [store, new, old]);
    Ok(())
}

/// Without the store Studio would make a second script of the file.
#[test]
fn a_script_renamed_beside_the_project_is_sent_with_its_store() -> Result<()> {
    use super::moved_files::{Chosen, Reach, follow_moved_files, with_moved};
    use crate::tests::support::settings_instance;

    let mut fixture = Fixture::new()?;
    fixture.context.experience.clone_from(&fixture.context.root);
    let context = &fixture.context;
    let bridge = fixture.bridge.as_ref().unwrap();
    let root = Path::new(&context.root);
    let name = format!("{}-beside", root.file_name().unwrap().to_string_lossy());
    let beside = root.join("..").join(&name);
    let _clean = OnDrop::new(|| {
        let _ = fs::remove_dir_all(&beside);
    });
    fs::create_dir_all(beside.join("Kit"))?;
    fs::remove_file(root.join("renium.project.jsonc"))?;
    let mapped = json!({"Common": {"$path": format!("../{name}")}});
    let tree = json!({"$className": "DataModel", "ReplicatedStorage": mapped});
    fs::write(
        root.join("default.project.json"),
        json!({"name": "game", "tree": tree}).to_string(),
    )?;
    config::load_project(None, Some(root))?;
    let store = service_settings_path(&beside);
    assert!(
        store.starts_with(root.join("instances")),
        "{}",
        store.display()
    );
    let rows = [
        ("Common", "Folder", None),
        ("Kit", "Folder", Some(0)),
        ("Old", "ModuleScript", Some(1)),
    ];
    let document = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: (rows.into_iter())
            .map(|(name, class, parent)| settings_instance(name, name, class, parent))
            .collect(),
    };
    fs::create_dir_all(store.parent().unwrap())?;
    document.write_file(&store)?;
    let [old, new] = ["Old", "New"].map(|name| beside.join(format!("Kit/{name}.luau")));
    fs::write(&old, "return 1")?;
    let scopes = [PathBuf::from(format!("../{name}")), "instances".into()];
    remember_pushed(context, bridge, &scopes, &capture_snapshot(root, &scopes)?)?;
    let synced = synced_files(context, bridge)?;

    fs::rename(&old, &new)?;
    let chosen = Chosen::new(root, &[old.clone(), new.clone()]);
    let followed = follow_moved_files(context, bridge, &synced, Reach::Some(&chosen))?;
    let mut expected = vec![store.clone(), new, old];
    expected.sort();
    assert_eq!(with_moved(context, &synced, followed, &chosen)?, expected);
    let held = SettingsBytecode::read_file(&store)?;
    assert_eq!(held.instances[2].settings_id, "Old");
    assert_eq!(held.instances[2].name, "New");
    Ok(())
}

/// A copy that stands where a script moved from has the text of the last sync,
/// so nothing tells Live Sync of it. Studio gets it as the text of a new script.
#[test]
fn live_sync_sends_a_file_that_a_moved_script_left() -> Result<()> {
    use crate::tests::support::settings_instance;

    let mut fixture = Fixture::new()?;
    fixture.context.experience.clone_from(&fixture.context.root);
    let context = &fixture.context;
    let bridge = fixture.bridge.as_ref().unwrap();
    let root = Path::new(&context.root);
    let [store, old, new] = [
        "instances/ReplicatedStorage.renium",
        "src/ReplicatedStorage/Old.luau",
        "src/ReplicatedStorage/New.luau",
    ]
    .map(PathBuf::from);
    let mut document = SettingsBytecode::read_file(&root.join(&store))?;
    (document.instances).push(settings_instance("Main", "Old", "ModuleScript", Some(0)));
    document.write_file(&root.join(&store))?;
    crate::system::files::atomic_write_file(&root.join(&old), b"return 1")?;
    let scopes = ["src".into(), "instances".into()];
    let synced = capture_snapshot(root, &scopes)?;
    remember_pushed(context, bridge, &scopes, &synced)?;
    let coordinator = Coordinator::default();
    let setup = coordinator.prepare(context, bridge, writing_pair())?;
    let mut record = load_record(context, &setup.key)?.unwrap();
    record.baseline = Some(StoredSnapshot::write(root, &setup.key, &synced)?);
    write_record(context, &setup.key, &record)?;

    document.instances.last_mut().unwrap().name = "New".into();
    document.write_file(&root.join(&store))?;
    fs::copy(root.join(&old), root.join(&new))?;
    MUTATION.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(|_, input| {
            let changes = input.collected()?;
            let sent = (changes.source_changes.iter())
                .map(|script| (&*script.path_segments[1], script.source.as_deref()));
            let text = Some("return 1");
            assert_eq!(
                sent.collect::<BTreeMap<_, _>>(),
                [("New", text), ("Old", text)].into()
            );
            Ok(StagedPushResult {
                read: HashSet::new(),
                generated: ProjectSnapshot::default(),
                summary: summary(false),
            })
        }));
    });
    coordinator.push_editor_changes(context, &setup.key, bridge, &[store, new], (None, None))?;
    assert!(MUTATION.with(|slot| slot.borrow_mut().take()).is_none());
    Ok(())
}

#[test]
fn live_sync_sends_a_rename_in_case_alone_there_and_back() -> Result<()> {
    use crate::tests::support::settings_instance;

    let mut fixture = Fixture::new()?;
    fixture.context.experience.clone_from(&fixture.context.root);
    let context = &fixture.context;
    let bridge = fixture.bridge.as_ref().unwrap();
    let root = Path::new(&context.root);
    let store = root.join("instances/ReplicatedStorage.renium");
    let [upper, lower] = ["Config", "config"]
        .map(|name| PathBuf::from(format!("src/ReplicatedStorage/{name}.luau")));
    let mut document = SettingsBytecode::read_file(&store)?;
    (document.instances).push(settings_instance("Main", "Config", "ModuleScript", Some(0)));
    document.write_file(&store)?;
    crate::system::files::atomic_write_file(&root.join(&upper), b"return 1")?;
    let scopes = ["src".into(), "instances".into()];
    let synced = capture_snapshot(root, &scopes)?;
    remember_pushed(context, bridge, &scopes, &synced)?;
    let coordinator = Coordinator::default();
    let setup = coordinator.prepare(context, bridge, writing_pair())?;
    let mut record = load_record(context, &setup.key)?.unwrap();
    record.baseline = Some(StoredSnapshot::write(root, &setup.key, &synced)?);
    write_record(context, &setup.key, &record)?;

    for (old, new, name) in [(&upper, &lower, "config"), (&lower, &upper, "Config")] {
        // Wine leaves a file as it is where only the case of its name changes.
        fs::rename(root.join(old), root.join("aside"))?;
        fs::rename(root.join("aside"), root.join(new))?;
        MUTATION.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(|_, _| {
                Ok(StagedPushResult {
                    read: HashSet::new(),
                    generated: ProjectSnapshot::default(),
                    summary: summary(false),
                })
            }));
        });
        let paths = [old.clone(), new.clone()];
        let sent =
            coordinator.push_editor_changes(context, &setup.key, bridge, &paths, (None, None))?;
        assert!(MUTATION.with(|slot| slot.borrow_mut().take()).is_none());
        let held = SettingsBytecode::read_file(&store)?;
        assert_eq!(held.instances.last().unwrap().name, name);
        let accepted = (sent.accepted.iter())
            .filter(|(path, _)| is_source_path(path))
            .map(|(path, state)| (path.strip_prefix(root).unwrap(), state.is_some()));
        assert_eq!(
            accepted.collect::<BTreeMap<_, _>>(),
            [(old.as_path(), false), (new.as_path(), true)].into()
        );
        let record = load_record(context, &setup.key)?.unwrap();
        let baseline = record.baseline.unwrap();
        assert!(!baseline.holds(old) && baseline.holds(new));
    }
    Ok(())
}

/// Files that are gone for a moment take their scripts out of the store. One
/// that is there gives its script back, or Studio would keep that for good, and
/// one that is not is sent when it comes.
#[test]
fn live_sync_goes_by_the_files_of_the_scripts_a_store_lost() -> Result<()> {
    use crate::tests::support::settings_instance;

    let mut fixture = Fixture::new()?;
    fixture.context.experience.clone_from(&fixture.context.root);
    let context = &fixture.context;
    let bridge = fixture.bridge.as_ref().unwrap();
    let root = Path::new(&context.root);
    let [store, file] = [
        "instances/ReplicatedStorage.renium",
        "src/ReplicatedStorage/Main.luau",
    ]
    .map(PathBuf::from);
    let without = fs::read(root.join(&store))?;
    let mut document = SettingsBytecode::read_file(&root.join(&store))?;
    (document.instances).push(settings_instance("Main", "Main", "ModuleScript", Some(0)));
    document.write_file(&root.join(&store))?;
    crate::system::files::atomic_write_file(&root.join(&file), b"return 1")?;
    let scopes = ["src".into(), "instances".into()];
    let synced = capture_snapshot(root, &scopes)?;
    remember_pushed(context, bridge, &scopes, &synced)?;
    let coordinator = Coordinator::default();
    let setup = coordinator.prepare(context, bridge, writing_pair())?;
    let mut record = load_record(context, &setup.key)?.unwrap();
    record.baseline = Some(StoredSnapshot::write(root, &setup.key, &synced)?);
    write_record(context, &setup.key, &record)?;

    let push = |paths: &[&PathBuf], deletes: bool| -> Result<bool> {
        MUTATION.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |_, input| {
                assert_eq!(input.plan.instance_deletes.is_empty(), !deletes);
                Ok(StagedPushResult {
                    read: HashSet::new(),
                    generated: ProjectSnapshot::default(),
                    summary: summary(false),
                })
            }));
        });
        let paths = paths.iter().copied().cloned().collect::<Vec<_>>();
        coordinator.push_editor_changes(context, &setup.key, bridge, &paths, (None, None))?;
        Ok(MUTATION.with(|slot| slot.borrow_mut().take()).is_none())
    };
    let write = |path: &Path, bytes: &[u8]| {
        crate::system::files::atomic_write_file(&root.join(path), bytes)
    };
    for text in ["return 1", "return 2"] {
        write(&store, &without)?;
        write(&file, text.as_bytes())?;
        assert_eq!(push(&[&store, &file], false)?, text == "return 2");
        let held = SettingsBytecode::read_file(&root.join(&store))?;
        assert!((held.instances.iter()).any(|row| row.settings_id == "Main"));
    }
    write(&store, &without)?;
    fs::remove_file(root.join(&file))?;
    assert!(push(&[&store], true)?);
    write(&file, b"return 2")?;
    assert!(push(&[&file], false)?);
    Ok(())
}

/// A push that Studio's review holds leaves the order that is kept of Studio's
/// same-named siblings as it was, and one that Studio takes does not.
#[test]
fn studios_order_is_kept_once_it_took_the_push() -> Result<()> {
    use crate::tests::support::settings_instance;

    let fixture = Fixture::new()?;
    let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
    let root = Path::new(&context.root);
    let store = PathBuf::from("instances/ReplicatedStorage.renium");
    let root_row = SettingsBytecode::read_file(&root.join(&store))?.instances[0].clone();
    let cars = |cars: &[(&str, i64)]| {
        let mut document = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![root_row.clone()],
        };
        for (id, value) in cars {
            let mut car = settings_instance(*id, "Car", "IntValue", Some(0));
            car.properties.insert("Value".into(), json!(value));
            document.instances.push(car);
        }
        encode_settings_bytecode(&document)
    };
    let write =
        |bytes: Vec<u8>| crate::system::files::atomic_write_file(&root.join(&store), &bytes);
    write(cars(&[("a", 1), ("b", 2), ("c", 3), ("d", 4)])?)?;
    let scopes = ["src".into(), "instances".into()];
    let synced = capture_snapshot(root, &scopes)?;
    remember_pushed(context, bridge, &scopes, &synced)?;
    let state = pair_state(context, bridge)?.state;
    let ids = |ids: &[&str]| ids.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
    let apart = studio_order::Apart {
        ids: ids(&["a", "d", "c", "b"]),
        namesakes: true,
    };
    studio_order::keep_new_order(&state, vec![(store.clone(), Some(apart))])?;
    let mut studio = synced;
    let stands = SnapshotEntry::file(cars(&[("a", 1), ("b", 4), ("c", 3), ("d", 2)])?);
    studio.entries.insert(store.clone(), stands);
    write(cars(&[("a", 1), ("c", 3), ("d", 4)])?)?;
    let mut args = fixture.push_args();
    args.replace_studio = false;
    for (held, order) in [(true, &["a", "d", "c", "b"][..]), (false, &["a", "d", "c"])] {
        replace_capture(studio.clone());
        MUTATION.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |_, input| {
                let gone =
                    (input.plan.instance_deletes.iter()).flat_map(|change| &change.instances);
                let gone = gone.map(|gone| gone.path_ordinals.clone());
                assert_eq!(gone.collect::<Vec<_>>(), [[1, 4]]);
                let mut summary = summary(true);
                summary.insert("heldForReview".into(), json!(held));
                Ok(StagedPushResult {
                    read: HashSet::new(),
                    generated: ProjectSnapshot::default(),
                    summary,
                })
            }));
        });
        let services = std::slice::from_ref(&fixture.service);
        push_project_replacement(context, bridge, services, args.clone())?;
        assert!(MUTATION.with(|slot| slot.borrow().is_none()));
        let kept = kept_order(&state)?.remove(&store).map(|apart| apart.ids);
        assert_eq!(kept, Some(ids(order)));
    }
    Ok(())
}

/// A push by id needs no comparison to tell same-named siblings apart where
/// Studio still holds the last sync, unless the files made or removed some and
/// it chose another.
#[test]
fn a_push_by_id_follows_the_order_studio_is_known_to_have() -> Result<()> {
    use crate::tests::support::settings_instance;

    let fixture = Fixture::new()?;
    let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
    let root = Path::new(&context.root);
    let stores = [PathBuf::from("instances/ReplicatedStorage.renium")];
    let mut document = SettingsBytecode::read_file(&root.join(&stores[0]))?;
    document.instances.truncate(1);
    let cars = ["a", "b", "c", "d"].map(|id| settings_instance(id, "Car", "IntValue", Some(0)));
    document.instances.extend(cars);
    document.write_file(&root.join(&stores[0]))?;
    let scopes = [PathBuf::from("src"), PathBuf::from("instances")];
    let project = capture_snapshot(root, &scopes)?;
    remember_pushed(context, bridge, &scopes, &project)?;
    let state = pair_state(context, bridge)?.state;
    let apart = studio_order::Apart {
        ids: ["a", "d", "c", "b"].map(String::from).into(),
        namesakes: true,
    };
    studio_order::keep_new_order(&state, vec![(stores[0].clone(), Some(apart))])?;
    let args = automation_push_args(context, &json!({}), false)?;
    let value = json!(5);
    document.instances[2]
        .properties
        .insert("Value".into(), value);
    let edited = document.clone();
    let car = settings_instance("e", "Car", "IntValue", Some(0));
    document.instances.push(car);
    for (files, is_alike) in [(edited, true), (document, false)] {
        files.write_file(&root.join(&stores[0]))?;
        let mut left = LeftAlone::default();
        left.stands = studio_order::kept_namesakes(&state)?;
        bridge.verified_full_pushes.lock_recover().insert(
            "push-fixture".into(),
            VerifiedFullPush {
                connections: bridge.runtime_connection_signature("push-fixture"),
                input: plain_push_input(&args)?,
                project: project.clone(),
                paths: scopes.to_vec(),
                proof: json!({"test": true}),
                expires: Instant::now() + Duration::from_secs(600),
                sourcemap: None,
                pulled: None,
                left,
                held_back: None,
                relay: None,
            },
        );
        let mut leased =
            LeasedBaseline::take(context, bridge, &args)?.context("nothing is held")?;
        leased.wait_for_files();
        let synced = synced_files(context, bridge)?;
        assert!(leased.store(&stores[0]) != synced.kept(&stores[0]).as_deref().map(Vec::as_slice));
        assert!(leased.hold_last_sync(&synced, &stores));
        let places = leased.own_places(root, &synced, &stores);
        assert_eq!(places, is_alike.then(HashSet::new));
        for (id, is_known, compares) in [("b", true, true), ("e", false, true), ("e", true, false)]
        {
            let mut args = args.clone();
            args.target_settings_ids = vec![id.into()];
            let unplaced = chose_unplaced(root, &args, (&stores, &synced), is_known)?;
            assert_eq!(unplaced.is_some(), compares, "{id}, {is_known}, {is_alike}");
            if is_alike {
                break;
            }
        }
    }
    Ok(())
}

/// Without the observer no later pull of the session gets a proof, and each
/// reads the services whole.
#[cfg(target_os = "linux")]
#[test]
fn a_live_sync_that_drops_the_baseline_keeps_its_observer() -> Result<()> {
    let fixture = Fixture::new()?;
    let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
    let args = automation_push_args(context, &json!({}), false)?;
    for is_kept in [true, false] {
        let held = VerifiedFullPush {
            connections: bridge.runtime_connection_signature("push-fixture"),
            input: plain_push_input(&args)?,
            project: ProjectSnapshot::default(),
            paths: Vec::new(),
            proof: json!({"test": true}),
            expires: Instant::now() + Duration::from_secs(600),
            sourcemap: None,
            pulled: None,
            left: LeftAlone::default(),
            held_back: None,
            relay: Some(NativeRelay::of_nothing()),
        };
        keep_baseline(bridge, "push-fixture", held, "test");
        let relay = LiveRelay::hold(bridge, "push-fixture");
        let held = take_followed_baseline(context, bridge, &plain_push_input(&args)?);
        let held = held.context("nothing is held")?;
        assert!(held.held.relay.is_none());
        if is_kept {
            held.keep(bridge, "push-fixture", "test");
        }
        drop(relay);
        let kept = bridge.verified_full_pushes.lock_recover();
        let kept = kept.get("push-fixture").map(|held| held.relay.is_some());
        assert_eq!(kept, is_kept.then_some(true));
        let live = bridge.live_attribute_relays.lock_recover();
        assert_eq!(live.contains_key("push-fixture"), !is_kept);
    }
    Ok(())
}

/// Live Sync names same-named siblings by their order in Studio, which it keeps
/// with what a push tells of it.
#[test]
fn a_live_push_names_same_named_siblings_by_studios_order() -> Result<()> {
    use crate::tests::support::settings_instance;

    let mut fixture = Fixture::new()?;
    fixture.context.experience.clone_from(&fixture.context.root);
    let context = &fixture.context;
    let bridge = fixture.bridge.as_ref().unwrap();
    let root = Path::new(&context.root);
    let store = PathBuf::from("instances/ReplicatedStorage.renium");
    let mut document = SettingsBytecode::read_file(&root.join(&store))?;
    document.instances.truncate(1);
    let cars = ["a", "b", "c", "d"].map(|id| settings_instance(id, "Car", "IntValue", Some(0)));
    document.instances.extend(cars);
    document.write_file(&root.join(&store))?;
    let scopes = ["src".into(), "instances".into()];
    let synced = capture_snapshot(root, &scopes)?;
    remember_pushed(context, bridge, &scopes, &synced)?;
    let coordinator = Coordinator::default();
    let setup = coordinator.prepare(context, bridge, writing_pair())?;
    let mut record = load_record(context, &setup.key)?.unwrap();
    record.baseline = Some(StoredSnapshot::write(root, &setup.key, &synced)?);
    write_record(context, &setup.key, &record)?;
    let state = pair_state(context, bridge)?.state;
    let ids = |ids: &[&str]| ids.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
    let apart = studio_order::Apart {
        ids: ids(&["a", "d", "c", "b"]),
        namesakes: true,
    };
    studio_order::keep_new_order(&state, vec![(store.clone(), Some(apart))])?;

    let push = |document: &SettingsBytecode, jumped: Value| -> Result<Vec<Vec<usize>>> {
        document.write_file(&root.join(&store))?;
        let sent = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&sent);
        MUTATION.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |_, input| {
                let mut changes = crate::editor::sync::collect_editor_changes(input.args)?;
                studio_order::name_in_order(&mut changes, &input.plan.order);
                let gone =
                    (input.plan.instance_deletes.iter()).flat_map(|change| &change.instances);
                let gone = gone.map(|gone| gone.path_ordinals.clone());
                let set = (changes.property_changes.iter())
                    .filter(|change| change.properties.contains_key("Value"))
                    .map(|change| change.path_ordinals.clone());
                seen.lock().unwrap().extend(gone.chain(set));
                let mut summary = summary(false);
                summary.insert("jumped".into(), jumped);
                Ok(StagedPushResult {
                    read: HashSet::new(),
                    generated: ProjectSnapshot::default(),
                    summary,
                })
            }));
        });
        let paths = std::slice::from_ref(&store);
        coordinator.push_editor_changes(context, &setup.key, bridge, paths, (None, None))?;
        Ok(std::mem::take(&mut sent.lock().unwrap()))
    };
    let kept = || anyhow::Ok(kept_order(&state)?.remove(&store).map(|apart| apart.ids));
    document.instances.remove(2);
    let jumped = json!([{"names": ["ReplicatedStorage", "Car"], "ordinals": [1, 1], "now": 3}]);
    assert_eq!(push(&document, jumped)?, [[1, 4]]);
    assert_eq!(kept()?, Some(ids(&["d", "c", "a"])));
    let set = |document: &mut SettingsBytecode, row: usize, value: i64| {
        (document.instances[row].properties).insert("Value".into(), json!(value));
    };
    set(&mut document, 1, 7);
    assert_eq!(push(&document, Value::Null)?, [[1, 3]]);
    assert_eq!(kept()?, Some(ids(&["d", "c", "a"])));
    (document.instances).push(settings_instance("e", "Car", "IntValue", Some(0)));
    set(&mut document, 3, 8);
    assert_eq!(push(&document, Value::Null)?[0], [1, 1]);
    assert_eq!(kept()?, Some(ids(&["d", "c", "a", "e"])));
    Ok(())
}

/// A store goes whole, with the names of all its scripts.
#[test]
fn a_push_of_one_renamed_script_takes_the_others_of_its_store_along() -> Result<()> {
    use crate::tests::support::settings_instance;

    let mut fixture = Fixture::new()?;
    fixture.context.experience.clone_from(&fixture.context.root);
    let context = &fixture.context;
    let bridge = fixture.bridge.as_ref().unwrap();
    let root = Path::new(&context.root);
    let store = root.join("instances/ReplicatedStorage.renium");
    let mut document = SettingsBytecode::read_file(&store)?;
    let file = |name: &str| PathBuf::from(format!("src/ReplicatedStorage/{name}.luau"));
    for name in ["One", "Two"] {
        (document.instances).push(settings_instance(name, name, "ModuleScript", Some(0)));
        let text = format!("return '{name}'");
        crate::system::files::atomic_write_file(&root.join(file(name)), text.as_bytes())?;
    }
    document.write_file(&store)?;
    let scopes = ["src".into(), "instances".into()];
    let synced = capture_snapshot(root, &scopes)?;
    remember_pushed(context, bridge, &scopes, &synced)?;
    let coordinator = Coordinator::default();
    let setup = coordinator.prepare(context, bridge, writing_pair())?;
    let mut record = load_record(context, &setup.key)?.unwrap();
    record.baseline = Some(StoredSnapshot::write(root, &setup.key, &synced)?);
    write_record(context, &setup.key, &record)?;

    for name in ["One", "Two"] {
        let to = file(&format!("{name}2"));
        fs::rename(root.join(file(name)), root.join(to))?;
    }
    MUTATION.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(|_, _| {
            Ok(StagedPushResult {
                read: HashSet::new(),
                generated: ProjectSnapshot::default(),
                summary: summary(false),
            })
        }));
    });
    let paths = ["One", "One2"].map(file);
    coordinator.push_editor_changes(context, &setup.key, bridge, &paths, (None, None))?;
    let record = load_record(context, &setup.key)?.unwrap();
    let last = record.baseline.unwrap();
    assert_eq!(
        ["One", "One2", "Two", "Two2"].map(|name| last.holds(&file(name))),
        [false, true, false, true]
    );
    Ok(())
}

#[test]
fn bare_push_uses_the_unchanged_store_for_script_edits() -> Result<()> {
    use crate::tests::support::settings_instance;

    let fixture = Fixture::new()?;
    let root = Path::new(&fixture.context.root);
    let store = root.join("instances/ReplicatedStorage.renium");
    let mut document = SettingsBytecode::read_file(&store)?;
    document.instances.push(settings_instance(
        "original",
        "Main",
        "ModuleScript",
        Some(0),
    ));
    document.write_file(&store)?;
    let script = root.join("src/ReplicatedStorage/Main.luau");
    fs::write(&script, "return 1")?;
    let scopes = ["src".into(), "instances".into()];
    let synced = capture_snapshot(root, &scopes)?;
    let bridge = fixture.bridge.as_ref().unwrap();
    remember_pushed(&fixture.context, bridge, &scopes, &synced)?;
    let mut held = synced;
    let without_scripts = "src/ReplicatedStorage/Emptied".into();
    (held.entries).insert(without_scripts, SnapshotEntry::Directory);
    fs::write(&script, "return 2")?;
    let push = || {
        replace_capture(held.clone());
        MUTATION.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(|_, input| {
                let sent = [PathBuf::from("src/ReplicatedStorage/Main.luau")];
                assert_eq!(input.plan.changed_paths, sent);
                let changes = input.collected()?;
                assert!(changes.settings_writes.is_empty());
                assert_eq!(changes.source_changes.len(), 1);
                let source = &changes.source_changes[0];
                assert_eq!(source.settings_id.as_deref(), Some("original"));
                assert_eq!(source.source.as_deref(), Some("return 2"));
                Ok(StagedPushResult {
                    read: HashSet::new(),
                    generated: ProjectSnapshot::default(),
                    summary: Map::from_iter([("heldForReview".into(), json!(true))]),
                })
            }));
        });
        push_project_replacement(
            &fixture.context,
            bridge,
            std::slice::from_ref(&fixture.service),
            fixture.push_args(),
        )
    };
    assert_eq!(push()?["heldForReview"], true);
    for gone in [&script, &store] {
        crate::system::files::away_for_a_moment(&root.join(gone));
        let pushed = push()?;
        assert_eq!(pushed["heldForReview"], true);
        assert!(gone.exists() && !pushed.contains_key("note"), "{pushed:?}");
    }
    fs::remove_file(store)?;
    let without_store = push()?;
    assert_eq!(without_store["heldForReview"], true);
    let note = without_store["note"].as_str().unwrap();
    assert!(
        note.starts_with("instances/ReplicatedStorage.renium is missing."),
        "{note}"
    );
    Ok(())
}

/// No store of a project that was never pulled knows its scripts.
#[test]
fn a_replacing_push_keeps_every_script_that_has_a_file() -> Result<()> {
    use crate::tests::support::settings_instance;

    for mounts in [
        "",
        r#","mounts":[{"source":"lib","target":"ServerStorage.Lib"}]"#,
    ] {
        let fixture = Fixture::new()?;
        let root = Path::new(&fixture.context.root);
        let store = root.join("instances/ReplicatedStorage.renium");
        let mut document = SettingsBytecode::read_file(&store)?;
        let file = |name: &str| PathBuf::from(format!("src/ReplicatedStorage/{name}.luau"));
        for name in ["Kept", "Edited"] {
            (document.instances).push(settings_instance(name, name, "ModuleScript", Some(0)));
            fs::write(root.join(file(name)), "return 1")?;
        }
        document.write_file(&store)?;
        crate::system::files::atomic_write_file(&root.join("lib/Tool.luau"), b"return 1")?;
        let project = format!(r#"{{"schemaVersion":1,"sourceRoot":"src"{mounts}}}"#);
        fs::write(&fixture.context.project, project)?;
        config::load_project(None, Some(root))?;
        let studio = capture_snapshot(root, &["src".into(), "instances".into()])?;
        fs::remove_file(&store)?;
        fs::write(root.join(file("Edited")), "return 2")?;
        replace_capture(studio);
        let sent = next_push();
        push_project_replacement(
            &fixture.context,
            fixture.bridge.as_ref().unwrap(),
            std::slice::from_ref(&fixture.service),
            fixture.push_args(),
        )?;
        let expected = (vec![file("Edited")], Vec::new());
        assert_eq!(sent(), Some(expected), "{mounts}");
    }
    Ok(())
}

#[test]
fn a_plain_push_sends_the_file_edits_and_leaves_studios_own_changes_alone() -> Result<()> {
    use crate::tests::support::settings_instance;

    type Rows<'a> = &'a [(&'a str, &'a str)];
    #[derive(Clone, Copy)]
    struct Case<'a> {
        synced: Option<Rows<'a>>,
        files: Option<Rows<'a>>,
        studio: Rows<'a>,
        edits_a_script: bool,
        deletes: &'a [&'a str],
        /// The text of `Shared` at the last sync, in the files and in
        /// Studio; empty where it has none.
        shared: [&'a str; 3],
        /// The conflict that keeps everything back.
        conflict: Option<&'a str>,
    }
    let store = PathBuf::from("instances/ReplicatedStorage.renium");
    let shared = PathBuf::from("src/ReplicatedStorage/Shared.luau");
    let mine = PathBuf::from("src/ReplicatedStorage/Mine.luau");
    let theirs = PathBuf::from("src/ReplicatedStorage/Theirs.luau");
    let document = |instances: &[(&str, &str)], text: &str, ids: &str| {
        let root = settings_instance("root", "ReplicatedStorage", "ReplicatedStorage", None);
        let shared = (!text.is_empty()).then_some(("Shared", "ModuleScript"));
        encode_settings_bytecode(&SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: std::iter::once(root)
                .chain(shared.iter().chain(instances).map(|(name, class)| {
                    settings_instance(format!("{ids}{name}"), *name, *class, Some(0))
                }))
                .collect(),
        })
    };
    let (kept, removed) = (("Kept", "Folder"), ("Removed", "Folder"));
    let module = ("Theirs", "ModuleScript");
    let both: Rows = &[kept, removed];
    let studio: Rows = &[kept, removed, module];
    let another_class: Rows = &[("Kept", "Model"), removed, module];
    let first = Case {
        synced: Some(both),
        files: Some(&both[..1]),
        studio,
        edits_a_script: true,
        deletes: &["Removed"],
        shared: [""; 3],
        conflict: None,
    };
    let of_script = |shared, conflict| Case {
        shared,
        conflict,
        ..first
    };
    let cases = [
        first,
        Case {
            synced: None,
            deletes: &[],
            ..first
        },
        Case {
            synced: None,
            files: None,
            deletes: &[],
            ..first
        },
        Case {
            synced: None,
            studio: another_class,
            deletes: &[],
            conflict: Some(
                "has different classes for ReplicatedStorage/Kept: Studio has \"Model\", the files have \"Folder\"",
            ),
            ..first
        },
        Case {
            files: Some(both),
            edits_a_script: false,
            deletes: &[],
            ..first
        },
        Case {
            files: None,
            deletes: &[],
            ..first
        },
        Case {
            files: None,
            edits_a_script: false,
            deletes: &[],
            ..first
        },
        // The project never had a store for the service.
        Case {
            synced: Some(&[]),
            files: None,
            deletes: &["Shared"],
            shared: ["one\n", "", "one\n"],
            ..first
        },
        of_script(
            ["one\n", "files\n", "studio\n"],
            Some("src/ReplicatedStorage/Shared.luau changed on both sides"),
        ),
        of_script(["1\n2\n3\n", "one\n2\n3\n", "1\n2\nthree\n"], None),
        // A program left the lines of the file with ends of both kinds.
        of_script(["1\r\n2\n", "one\r\n2\n", "1\n2\n"], None),
        of_script(
            ["1\r\n2\n3\n", "one\r\n2\n3\n", "1\n2\nthree\n"],
            Some("src/ReplicatedStorage/Shared.luau changed on both sides"),
        ),
        of_script(["one\n", "one\n", ""], None),
        of_script(
            ["one\n", "files\n", ""],
            Some("Shared.luau: the files changed it and Studio removed it"),
        ),
        of_script(
            ["one\n", "", "studio\n"],
            Some("Shared.luau: Studio changed it and the files removed it"),
        ),
    ];
    for (index, case) in cases.into_iter().enumerate() {
        let fixture = Fixture::new()?;
        let context = &fixture.context;
        let bridge = fixture.bridge.as_ref().unwrap();
        let root = Path::new(&context.root);
        let scopes = [PathBuf::from("src"), PathBuf::from("instances")];
        let write = |path: &Path, content: &[u8]| {
            crate::system::files::atomic_write_file(&root.join(path), content)
        };
        let [synced, edited, live] = case.shared;
        let write_shared = |text: &str| match text {
            "" => remove_path(&root.join(&shared)),
            text => write(&shared, text.as_bytes()),
        };
        write_shared(synced)?;
        if let Some(rows) = case.synced {
            match rows {
                [] => remove_path(&root.join(&store))?,
                rows => write(&store, &document(rows, synced, "")?)?,
            }
            remember_pushed(context, bridge, &scopes, &capture_snapshot(root, &scopes)?)?;
        }
        match case.files {
            Some(rows) => write(&store, &document(rows, edited, "")?)?,
            None => remove_path(&root.join(&store))?,
        }
        write_shared(edited)?;
        let mut held = capture_snapshot(root, &scopes)?;
        held.entries.insert(
            store.clone(),
            SnapshotEntry::file(document(case.studio, live, "live-")?),
        );
        held.entries.remove(&shared);
        if !live.is_empty() {
            let text = SnapshotEntry::file(live.as_bytes().to_vec());
            held.entries.insert(shared.clone(), text);
        }
        held.entries
            .insert(theirs.clone(), SnapshotEntry::file(b"return 1"));
        replace_capture(held.clone());
        if case.edits_a_script {
            write(&mine, b"return 'mine'")?;
        }
        let pushed = next_push();
        let mut args = fixture.push_args();
        args.replace_studio = false;
        let services = std::slice::from_ref(&fixture.service);
        let answer = push_project_replacement(context, bridge, services, args.clone())?;
        let sent = pushed();
        if let Some(conflict) = case.conflict {
            assert!(sent.is_none(), "{index}");
            assert_eq!(answer["ok"], false, "{index}");
            let listed = answer["conflicts"].to_string().replace("\\\"", "\"");
            assert!(listed.contains(conflict), "{index}: {listed}");
            args.changed_paths = vec![root.join(&store)];
            sends_the_rest(&fixture, args, &held, pushed, conflict)?;
            continue;
        }
        let note = answer.get("note").and_then(Value::as_str).unwrap_or("");
        let own = note.split_once("which this push left alone (");
        let (files, next) = own.and_then(|(_, own)| own.split_once(')')).unwrap();
        assert!(
            files.contains(&*conflict::conflict_path(&theirs)),
            "{index}: {note}"
        );
        assert!(
            next.starts_with("; `rbx cmp studio` shows them, `rbx pl -s ReplicatedStorage`"),
            "{index}: {note}"
        );
        let had_store = case.synced.is_some_and(|rows| !rows.is_empty());
        let lost = had_store && case.files.is_none();
        let missing = "instances/ReplicatedStorage.renium is missing.";
        assert_eq!(note.starts_with(missing), lost, "{index}: {note}");
        assert_eq!(root.join(&store).exists(), case.files.is_some(), "{index}");
        assert_eq!(sent.is_some(), case.edits_a_script, "{index}");
        assert_eq!(
            answer.contains_key("nothingSent"),
            !case.edits_a_script,
            "{index}"
        );
        if let Some((paths, deleted)) = sent {
            let edits_shared = edited != synced && edited != live;
            assert_eq!(paths.contains(&shared), edits_shared, "{index}: {paths:?}");
            assert!(paths.contains(&mine), "{index}: {paths:?}");
            assert!(!paths.contains(&theirs), "{index}: {paths:?}");
            assert!(!lost || paths == [mine.clone()], "{index}: {paths:?}");
            assert_eq!(deleted, case.deletes, "{index}");
            if edits_shared {
                args.changed_paths = vec![root.join(&shared)];
                sends_only_the_named(&fixture, args, held, synced)?;
            }
            continue;
        }
        if !lost {
            leaves_the_same_alone_again(&fixture, args, held)?;
        }
    }
    Ok(())
}

/// Each push after a pull keeps the pull's proof and what it left wherever the
/// files hold another now, also where Studio's own changes stay beside them,
/// where the files take what Studio changed along with the push, or where it
/// does not take a value, which each push sends again from what is held.
#[test]
fn pushes_after_a_pull_keep_what_it_left() -> Result<()> {
    use crate::tests::support::settings_instance;

    let fixture = Fixture::new()?;
    let (context, services) = (&fixture.context, sync_services());
    let bridge = fixture.bridge.as_ref().unwrap();
    let root = Path::new(&context.root);
    let store = PathBuf::from("instances/ReplicatedStorage.renium");
    let bytes = |sent: &str, own: &str| {
        let mut document = SettingsBytecode::read_file(&root.join(&store))?;
        document.instances.truncate(2);
        for (name, value) in [("Sent", sent), ("Own", own)] {
            let mut row = settings_instance(name, name, "StringValue", Some(0));
            row.properties.insert("Value".into(), json!(value));
            document.instances.push(row);
        }
        encode_settings_bytecode(&document)
    };
    let first = bytes("first", "first")?;
    let write = |bytes: &[u8]| crate::system::files::atomic_write_file(&root.join(&store), bytes);
    write(&first)?;
    let stage = ExportProjectStage::create_for_comparison(root, Path::new("src"), &services)?;
    let paths = stage.publish_paths().to_vec();
    let pulled = capture_snapshot(root, &paths)?;
    remember_pushed(context, bridge, &paths, &pulled)?;
    let scopes = paths.clone();
    let mut args = fixture.push_args();
    (args.yes, args.replace_studio) = (true, false);
    bridge.verified_full_pushes.lock_recover().insert(
        "push-fixture".into(),
        VerifiedFullPush {
            connections: bridge.runtime_connection_signature("push-fixture"),
            input: full_push_cache_input(&args, &services)?,
            project: pulled,
            paths,
            proof: json!({"held": true}),
            expires: Instant::now() + Duration::from_secs(600),
            sourcemap: Some(Box::default()),
            pulled: None,
            left: LeftAlone::default(),
            held_back: None,
            relay: None,
        },
    );
    fixture.tracker.lock().unwrap().edits = (services.iter())
        .map(|service| (service.clone(), json!(0)))
        .collect();
    for (sent, own, takes) in [
        ("second", "first", true),
        ("third", "first", true),
        ("unlike", "first", false),
        ("unlike", "first", false),
        ("third", "first", true),
        ("fourth", "studio", true),
        ("first", "studio", true),
    ] {
        let now = bytes(sent, "first")?;
        write(&now)?;
        if !takes {
            let mut studio = capture_snapshot(root, &scopes)?;
            let bytes = bytes("third", own)?;
            (studio.entries).insert(store.clone(), SnapshotEntry::file(bytes));
            replace_capture(studio);
        }
        if own == "studio" {
            let mut tracker = fixture.tracker.lock().unwrap();
            tracker.changed_since_commit = true;
            tracker.scope = Some(vec!["ReplicatedStorage"]);
            let mut studio = capture_snapshot(root, std::slice::from_ref(&store))?;
            let before = if sent == "first" { "fourth" } else { "third" };
            (studio.entries).insert(store.clone(), SnapshotEntry::file(bytes(before, own)?));
            replace_capture(studio);
        }
        let tracker = Arc::clone(&fixture.tracker);
        let along = (sent == "second").then(|| bytes(sent, "along"));
        let (along, at) = (along.transpose()?, (root.join(&store), store.clone()));
        MUTATION.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |_, _| {
                let mut tracker = tracker.lock().unwrap();
                (tracker.committed, tracker.changed_since_commit) = (true, false);
                let mut summary = summary(takes);
                summary.insert("verifiedPushProof".into(), json!({"test": true}));
                let (mut generated, mut read) = (ProjectSnapshot::default(), HashSet::new());
                if let Some(along) = along {
                    crate::system::files::atomic_write_file(&at.0, &along)?;
                    read.insert(at.1.clone());
                    (generated.entries).insert(at.1, SnapshotEntry::file(along));
                    summary.insert(crate::editor::followers::REPORTED.into(), json!(true));
                }
                Ok(StagedPushResult::of((generated, read), summary))
            }));
        });
        // Naming all that changed is as good as naming nothing.
        let answer = if sent == "third" {
            let mut args = args.clone();
            args.changed_paths.push(root.join(&store));
            push_project_delta(context, bridge, &["ReplicatedStorage".into()], args, None)?
        } else {
            push_project_replacement(context, bridge, &services, args.clone())?
        };
        let named =
            (!takes).then(|| json!(["ReplicatedStorage.Sent.Value (Studio holds \"third\")"]));
        assert_eq!(
            answer.get("unsupportedProperties"),
            named.as_ref(),
            "{sent}"
        );
        let held = bridge.verified_full_pushes.lock_recover();
        let held = held.get("push-fixture");
        let held = held.with_context(|| format!("no baseline is held: {answer:?}"))?;
        let kept = held.pulled.as_ref().context("what the pull left is gone")?;
        assert_eq!(kept.proof, json!({"held": true}), "{sent}: {answer:?}");
        let left = Some(SnapshotEntry::file(first.clone()));
        let expected = HeldEntries::from_iter((now != first).then_some((store.clone(), left)));
        assert!(
            kept.files == expected,
            "{sent}: {:?}",
            kept.files.keys().collect::<Vec<_>>()
        );
        assert_eq!(held.left.files.contains_key(&store), own == "studio");
        assert!(held.sourcemap.is_none(), "{sent}");
    }
    takes_an_edit_beside_studios_own_back(&fixture, args, (&store, &first), &bytes)
}

/// A push of one service sends nothing of another that the files changed too, and
/// what Studio holds stays known by its very bytes, also where the other gained an
/// instance.
#[test]
fn a_push_by_name_keeps_the_place_known_beside_other_edits() -> Result<()> {
    [false, true]
        .into_iter()
        .try_for_each(pushes_by_name_beside)
}

fn pushes_by_name_beside(gains: bool) -> Result<()> {
    use crate::tests::support::{settings_document, settings_instance};

    let fixture = Fixture::new()?;
    let (context, services) = (&fixture.context, sync_services());
    let bridge = fixture.bridge.as_ref().unwrap();
    let root = Path::new(&context.root);
    let names = ["ReplicatedStorage", "ServerStorage"];
    let stores = names.map(|name| PathBuf::from(format!("instances/{name}.renium")));
    let write = |value: &str| {
        (names.into_iter().zip(&stores)).try_for_each(|(name, store)| {
            let mut row = settings_instance("sent", "Sent", "StringValue", Some(0));
            row.properties.insert("Value".into(), json!(value));
            row.properties.insert("VertexCount".into(), json!(7));
            let mut rows = vec![settings_instance("root", name, name, None), row];
            if gains && (name, value) == (names[1], "second") {
                rows.push(settings_instance("new", "New", "Folder", Some(0)));
            }
            settings_document(rows).write_file(&root.join(store))
        })
    };
    write("first")?;
    let stage = ExportProjectStage::create_for_comparison(root, Path::new("src"), &services)?;
    let paths = stage.publish_paths().to_vec();
    let project = capture_snapshot(root, &paths)?;
    remember_pushed(context, bridge, &paths, &project)?;
    let mut args = fixture.push_args();
    (args.yes, args.replace_studio) = (true, false);
    let known = VerifiedFullPush {
        connections: bridge.runtime_connection_signature("push-fixture"),
        input: full_push_cache_input(&args, &services)?,
        project: project.clone(),
        paths,
        proof: json!({"held": true}),
        expires: Instant::now() + Duration::from_secs(600),
        sourcemap: None,
        pulled: Some(super::types::Pulled {
            proof: json!({"held": true}),
            sourcemap: Box::default(),
            files: HeldEntries::new(),
            captured: false,
            held_back: None,
            exact: false,
        }),
        left: LeftAlone::default(),
        held_back: None,
        relay: None,
    };
    (bridge.verified_full_pushes.lock_recover()).insert("push-fixture".into(), known);
    let unmoved = services.iter().map(|service| (service.clone(), json!(0)));
    fixture.tracker.lock().unwrap().edits = unmoved.collect();
    write("second")?;
    let files = capture_snapshot(root, &stores)?;
    let sent = Arc::new(Mutex::new(BTreeSet::new()));
    let (seen, tracker) = (Arc::clone(&sent), Arc::clone(&fixture.tracker));
    MUTATION.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |_, input| {
            let ids = input.plan.target_settings_ids.iter();
            let ids = ids.filter_map(|id| id.split('/').next().map(String::from));
            let patches = input.plan.bulk_property_patches.iter();
            let patches = patches.map(|patch| patch.service.clone());
            seen.lock().unwrap().extend(ids.chain(patches));
            tracker.lock().unwrap().committed = true;
            Ok(StagedPushResult {
                read: HashSet::new(),
                generated: ProjectSnapshot::default(),
                summary: summary(true),
            })
        }));
    });
    args.changed_paths.push(root.join(&stores[0]));
    push_project_delta(context, bridge, &[names[0].into()], args, None)?;
    assert_eq!(*sent.lock().unwrap(), [names[0].into()].into());
    let held = (bridge.verified_full_pushes.lock_recover()).remove("push-fixture");
    let held = held.context("no baseline is held")?;
    for (store, side) in stores.iter().zip([&files, &project]) {
        let is_as_sent = held.project.entries[store] == side.entries[store];
        assert!(is_as_sent, "{}", store.display());
    }
    // A pull reads what the push sent, and nothing of what stayed unsent.
    let sent = held.before_pushes().map(|files| files.keys().collect());
    assert_eq!(sent, Some(vec![&stores[0]]));
    Ok(())
}

/// A push of files that Studio held already changes nothing, so the place is as
/// known after it as before. So it is after an edit whose request took the lease
/// and gave it back, which nothing makes under one where Studio changed itself.
/// Only what a push put over a change of Studio's own is not known.
#[test]
fn a_push_of_what_studio_holds_keeps_the_place_known() -> Result<()> {
    let fixture = Fixture::new()?;
    let (context, services) = (&fixture.context, sync_services());
    let bridge = fixture.bridge.as_ref().unwrap();
    let unmoved = services
        .iter()
        .map(|service| (service.to_string(), json!(0)));
    fixture.tracker.lock().unwrap().edits = unmoved.collect();
    let root = Path::new(&context.root);
    let store = PathBuf::from("instances/ReplicatedStorage.renium");
    let scopes = [PathBuf::from("src"), PathBuf::from("instances")];
    let project = capture_snapshot(root, &scopes)?;
    remember_pushed(context, bridge, &scopes, &project)?;
    let mut args = fixture.push_args();
    (args.yes, args.replace_studio) = (true, false);
    let nothing = ["instanceQueued", "sourceQueued", "propertyQueued"];
    let nothing = Map::from_iter(nothing.map(|key| (key.into(), json!(0))));
    let hold = || -> Result<()> {
        let known = VerifiedFullPush {
            connections: bridge.runtime_connection_signature("push-fixture"),
            input: full_push_cache_input(&args, &services)?,
            project: project.clone(),
            paths: scopes.to_vec(),
            proof: json!({"held": true}),
            expires: Instant::now() + Duration::from_secs(600),
            sourcemap: None,
            pulled: None,
            left: LeftAlone::default(),
            held_back: None,
            relay: None,
        };
        (bridge.verified_full_pushes.lock_recover()).insert("push-fixture".into(), known);
        Ok(())
    };
    let unasked = || LeasedBaseline::unasked(context, bridge, &args)?.context("nothing is held");
    let reply = |params: &Value| {
        let tracker = fixture.tracker.lock().unwrap();
        tracker_reply(&tracker, params, "push-fixture")
    };
    let done = json!({"results": [{"renamed": 1}]});
    for (summary, (replaces, has_own), is_known) in [
        (Some(&nothing), (false, false), true),
        (Some(&nothing), (false, false), true),
        (Some(&Map::new()), (false, false), false),
        (None, (false, false), true),
        (Some(&nothing), (true, false), true),
        (Some(&nothing), (false, true), true),
        (Some(&nothing), (true, true), false),
    ] {
        hold()?;
        if has_own {
            let mut held = bridge.verified_full_pushes.lock_recover();
            let held = held.get_mut("push-fixture").context("nothing is held")?;
            held.left.changed.insert(store.clone());
        }
        let (leased, proof) = if summary.is_some() {
            let leased = LeasedBaseline::take(context, bridge, &args)?;
            (leased.context("nothing is held")?, None)
        } else {
            let mut leased = unasked()?;
            let answer = leased.run(context, bridge, &|tracking| {
                let mut tracking = tracking.context("no lease is asked for")?;
                let left = std::mem::replace(
                    &mut tracking["release"]["retainPushProof"],
                    json!({"test": true}),
                );
                assert_eq!(left, true);
                let mut answer = done.clone();
                answer["lease"] = reply(&tracking["lease"]);
                answer["releaseResult"] = reply(&tracking["release"]);
                Ok(answer)
            })?;
            assert_eq!(answer.as_ref(), Some(&done));
            let proof = leased.proof_left();
            assert_eq!(proof, Some(json!({"test": true})));
            (leased, proof)
        };
        assert!(leased.guard().is_some());
        let summary = summary.unwrap_or(&nothing);
        let paths = [store.clone()].into();
        let mut edit = history::SyncHistory::begin(root, Path::new("src"), &project, &paths)?;
        let edit = edit.commit(&project, &ProjectSnapshot::default())?;
        let edit = serde_json::from_value(json!({"entry": edit, "later": [], "taken_in": []}))?;
        let synced = synced_files(context, bridge)?;
        let mut taken = TakenFiles::by_edit(context, synced, (edit, Took::told(true, None)));
        taken.replaced.extend(replaces.then(|| store.clone()));
        leased.follow(context, bridge, (proof, summary), Some(taken));
        let next = LeasedBaseline::take(context, bridge, &args)?;
        let is_held =
            next.is_some_and(|next| next.guard().is_some() && next.followed.with_files().is_some());
        assert_eq!(is_held, is_known, "{summary:?} {replaces} {has_own}");
    }
    fixture.tracker.lock().unwrap().committed = true;
    hold()?;
    let mut leased = unasked()?;
    let refused = leased.run(context, bridge, &|tracking| {
        let lease = reply(&tracking.context("no lease is asked for")?["lease"]);
        Ok(json!({"ok": true, "lease": lease}))
    })?;
    assert_eq!(refused, None);
    let again = leased.run(context, bridge, &|_| bail!("a refused lease is asked for"))?;
    assert_eq!(again, None);
    // An older plugin knows of no lease.
    hold()?;
    let mut leased = unasked()?;
    let answer = leased.run(context, bridge, &|_| Ok(done.clone()))?;
    assert_eq!(answer, Some(done.clone()));
    assert!(leased.guard().is_none());
    Ok(())
}

/// The lease that keeps the place known goes with the first question of a push.
/// One that Studio refuses, since it changed something itself, ends the push
/// before it changes anything, which then goes on without a lease.
#[test]
fn the_lease_of_a_push_goes_with_its_first_question() -> Result<()> {
    use crate::tests::support::{settings_document, settings_instance};
    const TOGETHER: &str = "getStudioChangeState+getLiveSourceBatch";
    for (changed, asked) in [
        (false, &[TOGETHER, "beginEditorTransaction"][..]),
        (
            true,
            &[TOGETHER, "getLiveSourceBatch", "beginEditorTransaction"],
        ),
    ] {
        let fixture = Fixture::new()?;
        let (context, services) = (&fixture.context, sync_services());
        let bridge = fixture.bridge.as_ref().unwrap();
        let root = Path::new(&context.root);
        let script = root.join("src/ReplicatedStorage/Main.luau");
        settings_document(vec![
            settings_instance("root", "ReplicatedStorage", "ReplicatedStorage", None),
            settings_instance("main", "Main", "ModuleScript", Some(0)),
        ])
        .write_file(&root.join("instances/ReplicatedStorage.renium"))?;
        fs::write(&script, "return 1\n")?;
        let scopes = [PathBuf::from("src"), PathBuf::from("instances")];
        let project = capture_snapshot(root, &scopes)?;
        remember_pushed(context, bridge, &scopes, &project)?;
        let mut args = fixture.push_args();
        (args.yes, args.replace_studio) = (true, false);
        let known = VerifiedFullPush {
            connections: bridge.runtime_connection_signature("push-fixture"),
            input: full_push_cache_input(&args, &services)?,
            project,
            paths: scopes.to_vec(),
            proof: json!({"held": true}),
            expires: Instant::now() + Duration::from_secs(600),
            sourcemap: None,
            pulled: None,
            left: LeftAlone::default(),
            held_back: None,
            relay: None,
        };
        (bridge.verified_full_pushes.lock_recover()).insert("push-fixture".into(), known);
        {
            let mut tracker = fixture.tracker.lock().unwrap();
            let unmoved = services.iter().map(|service| (service.clone(), json!(0)));
            tracker.edits = unmoved.collect();
            (tracker.script, tracker.committed) = (Some("return 1\n"), changed);
        }
        fs::write(&script, "return 2\n")?;
        let mut push = args.clone();
        push.changed_paths = vec![script];
        crate::editor::native_roots::RECORDED_WRITES.set(Some(Vec::new()));
        let summary = push_targeted(context, bridge, push);
        crate::editor::native_roots::RECORDED_WRITES.set(None);
        assert_eq!(summary?["sourceUpdated"].as_f64(), Some(1.0));
        assert_eq!(fixture.tracker.lock().unwrap().asked[..asked.len()], *asked);
        let next = LeasedBaseline::take(context, bridge, &args)?;
        let is_held = next.is_some_and(|next| next.guard().is_some());
        assert_eq!(is_held, !changed);
    }
    Ok(())
}

#[test]
fn a_push_of_one_mapped_script_goes_without_a_lost_store() -> Result<()> {
    use crate::tests::support::{settings_document, settings_instance};
    let fixture = Fixture::new()?;
    let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
    let root = Path::new(&context.root);
    let script = root.join("src/shared/Main.luau");
    let store = root.join("instances/ReplicatedStorage.renium");
    fs::write(
        root.join("renium.project.jsonc"),
        r#"{"schemaVersion":1,"tree":{"ReplicatedStorage":{"Shared":{"$path":"src/shared"}}}}"#,
    )?;
    fs::create_dir_all(root.join("src/shared"))?;
    settings_document(vec![
        settings_instance("root", "ReplicatedStorage", "ReplicatedStorage", None),
        settings_instance("level", "Level", "Folder", Some(0)),
    ])
    .write_file(&store)?;
    fs::write(&script, "return 1\n")?;
    let scopes = [PathBuf::from("src"), PathBuf::from("instances")];
    remember_pushed(context, bridge, &scopes, &capture_snapshot(root, &scopes)?)?;
    fs::remove_file(&store)?;
    fixture.tracker.lock().unwrap().script = Some("return 1\n");
    fs::write(&script, "return 2\n")?;
    let mut args = fixture.push_args();
    (args.yes, args.replace_studio) = (true, false);
    args.changed_paths = vec![script];
    crate::editor::native_roots::RECORDED_WRITES.set(Some(Vec::new()));
    let summary = push_targeted(context, bridge, args);
    crate::editor::native_roots::RECORDED_WRITES.set(None);
    assert_eq!(summary?["sourceUpdated"].as_f64(), Some(1.0));
    assert!(!store.exists());
    Ok(())
}

#[test]
fn a_sent_script_is_known_though_its_file_was_edited_right_after() -> Result<()> {
    let root = crate::tests::support::project_dir("sent-text-known");
    let script = PathBuf::from("src/ReplicatedStorage/A.luau");
    fs::create_dir_all(root.join("src/ReplicatedStorage"))?;
    fs::write(root.join(&script), "return 3")?;
    let synced = |text: &[u8]| SyncedFiles {
        hashes: Arc::new(PathMap::from([(
            script.clone(),
            crate::system::files::sha256_hex(text),
        )])),
        ..Default::default()
    };
    let syncs = [&synced(b"return 1"), &synced(b"return 2")];
    let sent = HashMap::from([(script.clone(), b"return 2".to_vec())]);
    let paths = [PathBuf::from("src")];
    assert_eq!(files_after((&root, &paths), syncs, sent.clone())?, sent);
    assert!(files_after((&root, &paths), syncs, HashMap::new())?.is_empty());
    Ok(())
}

/// A script of a mapped folder asks Studio for as much as any other: the lease
/// of its push ends with the commit.
#[test]
fn a_whole_push_of_a_mapped_script_asks_studio_for_no_more() -> Result<()> {
    use crate::tests::support::{settings_document, settings_instance};
    let asked = [
        ("src/ReplicatedStorage/Main.luau", ""),
        (
            "lib/Main.luau",
            r#","mounts":[{"source":"lib/Main.luau","target":"ReplicatedStorage.Main"}]"#,
        ),
    ]
    .map(|(script, mounts)| -> Result<Vec<String>> {
        let fixture = Fixture::new()?;
        let (context, services) = (&fixture.context, sync_services());
        let bridge = fixture.bridge.as_ref().unwrap();
        let root = Path::new(&context.root);
        let config = format!(r#"{{"schemaVersion":1,"sourceRoot":"src"{mounts}}}"#);
        fs::write(&context.project, config)?;
        let mut rows = vec![settings_instance(
            "root",
            "ReplicatedStorage",
            "ReplicatedStorage",
            None,
        )];
        if mounts.is_empty() {
            rows.push(settings_instance("main", "Main", "ModuleScript", Some(0)));
        }
        settings_document(rows).write_file(&root.join("instances/ReplicatedStorage.renium"))?;
        crate::system::files::atomic_write_file(&root.join(script), b"return 1\n")?;
        let mut args = fixture.push_args();
        (args.yes, args.replace_studio) = (true, false);
        let stage = ExportProjectStage::create_for_comparison(root, Path::new("src"), &services)?;
        let scopes = stage.publish_paths().to_vec();
        let project = capture_snapshot(root, &scopes)?;
        remember_pushed(context, bridge, &scopes, &project)?;
        let known = VerifiedFullPush {
            connections: bridge.runtime_connection_signature("push-fixture"),
            input: full_push_cache_input(&args, &services)?,
            project,
            paths: scopes,
            proof: json!({"held": true}),
            expires: Instant::now() + Duration::from_secs(600),
            sourcemap: None,
            pulled: None,
            left: LeftAlone::default(),
            held_back: None,
            relay: None,
        };
        (bridge.verified_full_pushes.lock_recover()).insert("push-fixture".into(), known);
        {
            let mut tracker = fixture.tracker.lock().unwrap();
            let unmoved = services.iter().map(|service| (service.clone(), json!(0)));
            tracker.edits = unmoved.collect();
            tracker.script = Some("return 1\n");
        }
        fs::write(root.join(script), "return 2\n")?;
        crate::editor::native_roots::RECORDED_WRITES.set(Some(Vec::new()));
        let summary = push_project(context, bridge, &services, args, None, (true, &[]));
        crate::editor::native_roots::RECORDED_WRITES.set(None);
        assert_eq!(summary?["sourceUpdated"].as_f64(), Some(1.0));
        Ok(std::mem::take(&mut fixture.tracker.lock().unwrap().asked))
    });
    let [plain, mapped] = asked;
    assert_eq!(mapped?, plain?);
    Ok(())
}

/// What a command had Studio take beside a change of Studio's own is no such
/// change: a push takes it back where the files do. What Studio changed itself
/// is not removed with the instance that a command removes.
fn takes_an_edit_beside_studios_own_back(
    fixture: &Fixture,
    mut args: PushEditorChangesArgs,
    (store, first): (&Path, &[u8]),
    bytes: &dyn Fn(&str, &str) -> Result<Vec<u8>>,
) -> Result<()> {
    let context = &fixture.context;
    let bridge = fixture.bridge.as_ref().unwrap();
    let root = Path::new(&context.root);
    let stores = [store.to_path_buf()];
    let write = |bytes: &[u8]| crate::system::files::atomic_write_file(&root.join(store), bytes);
    fixture.tracker.lock().unwrap().changed_since_commit = true;
    let mut leased =
        LeasedBaseline::take(context, bridge, &args)?.context("no baseline is held")?;
    assert!(leased.guard().is_none());
    let paths = stores.iter().cloned().collect();
    let edited = |bytes: &[u8]| -> Result<SentEdit> {
        let before = capture_snapshot(root, &stores)?;
        let mut edit = history::SyncHistory::begin(root, Path::new("src"), &before, &paths)?;
        write(bytes)?;
        let after = capture_snapshot(root, &stores)?;
        let edit = edit.commit(&after, &ProjectSnapshot::default())?;
        let edit = json!({"entry": edit, "later": [], "taken_in": []});
        Ok(serde_json::from_value(edit)?)
    };
    let fourth = std::fs::read(root.join(store))?;
    let mut without = SettingsBytecode::read_file(&root.join(store))?;
    without.instances.pop();
    let removal = edited(&encode_settings_bytecode(&without)?)?;
    let at = |name: &str| {
        json!({"services": ["ReplicatedStorage"], "touched": {"ReplicatedStorage": [
            {"kind": "values", "pathSegments": ["ReplicatedStorage", name], "pathOrdinals": [1, 1]}
        ]}})
    };
    for (answer, changed) in [
        (at("Own"), true),
        (at("Sent"), false),
        (
            json!({"services": ["ReplicatedStorage"], "touched": {"ReplicatedStorage": "whole"}}),
            true,
        ),
        (json!({"services": ["Workspace"], "touched": {}}), false),
        (json!({"unknown": "Terrain unavailable"}), true),
    ] {
        leased.lease = Err(ProofScope::parse(&answer));
        let goes = leased.studio_changed_what_goes(context, &removal)?;
        assert_eq!(goes, changed, "{answer}");
        // A value alone leaves the children where they are.
        let whole = answer["touched"]["ReplicatedStorage"] == "whole";
        let order = (!whole && answer["unknown"].is_null()).then(Vec::new);
        assert_eq!(leased.reordered(store), order, "{answer}");
    }
    let parents = Some(vec![vec!["ReplicatedStorage".to_string()]]);
    for (kind, parents) in [("children", parents), ("other", None)] {
        let mut answer = at("Own");
        let touched = &mut answer["touched"]["ReplicatedStorage"][0];
        touched["kind"] = json!(kind);
        touched["pathSegments"] = json!(["ReplicatedStorage"]);
        leased.lease = Err(ProofScope::parse(&answer));
        assert_eq!(leased.reordered(store), parents, "{answer}");
    }
    write(&fourth)?;
    let edit = edited(&bytes("fifth", "first")?)?;
    assert!(!leased.studio_changed_what_goes(context, &edit)?);
    let taken = TakenFiles::by_edit(
        context,
        synced_files(context, bridge)?,
        (edit, Took::told(true, None)),
    );
    leased.follow(context, bridge, (None, &Map::new()), Some(taken));
    let mut studio = capture_snapshot(root, &stores)?;
    let held = SnapshotEntry::file(bytes("fifth", "studio")?);
    studio.entries.insert(store.to_path_buf(), held);
    replace_capture(studio);
    write(first)?;
    let sent = next_push();
    push_project_replacement(context, bridge, &sync_services(), args.clone())?;
    assert_eq!(sent().map(|(paths, _)| paths), Some(stores.to_vec()));
    // Work of the files that nobody sent stays out of a command's edit, also
    // where Studio changed nothing itself.
    let synced = bytes("fifth", "first")?;
    write(&synced)?;
    let last = synced_files(context, bridge)?;
    assert!(last.kept(store) == Some(synced.clone().into()));
    replace_capture(capture_snapshot(root, &stores)?);
    write(&bytes("fifth", "unsent")?)?;
    let edit = edited(&bytes("sixth", "unsent")?)?.merging();
    args.merged_from = edit.merged_from(root)?.map(Arc::new);
    args.sent_edit = Some(edit);
    MUTATION.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(|_, input| {
            let sent = &input.plan.target_settings_ids;
            assert_eq!(sent, &["ReplicatedStorage/Sent"]);
            Ok(StagedPushResult {
                read: HashSet::new(),
                generated: ProjectSnapshot::default(),
                summary: Map::from_iter([("heldForReview".into(), json!(true))]),
            })
        }));
    });
    push_project_replacement(context, bridge, &sync_services(), args)?;
    assert!(MUTATION.with(|slot| slot.borrow().is_none()));
    Ok(())
}

/// What the files moved to another service leaves the one it was in with the
/// push of its id, also where it has another id now, and nothing else does. An
/// edit of it is such a push.
#[test]
fn a_push_by_id_takes_what_moved_to_another_service_from_its_old_one() -> Result<()> {
    use crate::tests::support::{settings_document, settings_instance};
    const SERVICES: [&str; 2] = ["ReplicatedStorage", "ServerStorage"];
    let services = SERVICES;
    let stores = services.map(|service| PathBuf::from(format!("instances/{service}.renium")));
    let scripts = services.map(|service| PathBuf::from(format!("src/{service}/Tools/Main.luau")));
    let held = |service: &str, kit: Option<[&str; 2]>, others: &[&str]| {
        let mut rows = vec![settings_instance("root", service, service, None)];
        for other in others {
            rows.push(settings_instance(*other, *other, "Folder", Some(0)));
        }
        if let Some([kit, main]) = kit {
            let top = rows.len();
            rows.push(settings_instance(kit, "Tools", "Folder", Some(0)));
            rows.push(settings_instance(main, "Main", "ModuleScript", Some(top)));
            for (row, own) in rows[top..].iter_mut().zip(["one", "two"]) {
                let own = json!({"_type": "UniqueId", "value": own});
                row.properties.insert("UniqueId".into(), own);
            }
        }
        encode_settings_bytecode(&settings_document(rows))
    };
    let here = Some(["kit", "main"]);
    for (now, there) in [
        (["kit", "main"], &["Other"][..]),
        (["new", "main"], &["kit"]),
    ] {
        let fixture = Fixture::new()?;
        let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
        let root = Path::new(&context.root);
        let scopes = [PathBuf::from("src"), PathBuf::from("instances")];
        let write = |path: &Path, bytes: &[u8]| {
            crate::system::files::atomic_write_file(&root.join(path), bytes)
        };
        write(&stores[0], &held(services[0], here, &["Gone", "Stays"])?)?;
        write(&stores[1], &held(services[1], None, there)?)?;
        write(&scripts[0], b"return 1")?;
        let last = capture_snapshot(root, &scopes)?;
        remember_pushed(context, bridge, &scopes, &last)?;
        replace_capture(last);
        write(&stores[0], &held(services[0], None, &["Stays"])?)?;
        write(&stores[1], &held(services[1], Some(now), there)?)?;
        fs::remove_dir_all(root.join(&scripts[0]).parent().unwrap())?;
        write(&scripts[1], b"return 1")?;
        let mut args = fixture.push_args();
        (args.yes, args.replace_studio) = (true, false);
        args.target_settings_ids = vec![now[0].into()];
        args.changed_paths = [&stores[1], &scripts[1]].map(|path| root.join(path)).into();
        let edited = |id: &str, goes_out: bool| -> Result<Option<NamesakesNotPlaced>> {
            let was = fs::read(root.join(&stores[1]))?;
            let before = capture_snapshot(root, &scopes)?;
            let paths = [stores[1].clone()].into();
            let mut entry = history::SyncHistory::begin(root, Path::new("src"), &before, &paths)?;
            let mut store = SettingsBytecode::read_file(&root.join(&stores[1]))?;
            let mut rows = store.instances.iter_mut();
            let row = rows.find(|row| row.settings_id == id).context("no row")?;
            row.attributes.insert("Edited".into(), json!(true));
            if goes_out {
                row.parent_index = Some(0);
            }
            write(&stores[1], &encode_settings_bytecode(&store)?)?;
            let after = capture_snapshot(root, &scopes)?;
            let entry = entry.commit(&after, &ProjectSnapshot::default())?;
            let edit = json!({"entry": entry, "later": [], "taken_in": []});
            let edit = serde_json::from_value::<SentEdit>(edit)?;
            let moved = edit.moved_from_elsewhere(root, &synced_files(context, bridge)?);
            write(&stores[1], &was)?;
            moved
        };
        assert!(edited(there[0], false)?.is_none());
        let out = edited("main", true)?.context("the edit goes alone")?;
        let sent = edited("main", false)?.context("the edit goes alone")?;
        assert_eq!(out.ids, sent.ids, "its old place goes along as before");
        let mut ids = sent.ids;
        ids.sort_unstable();
        let there_now = [now[0], "main"].map(|id| format!("ServerStorage/{id}"));
        let mut wanted = ["ReplicatedStorage/kit", "ReplicatedStorage/main"]
            .map(String::from)
            .to_vec();
        wanted.extend(there_now);
        wanted.sort_unstable();
        assert_eq!(ids, wanted);
        let files = [&stores[1], &scripts[1], &stores[0], &scripts[0]];
        assert_eq!(sent.files, files.map(|path| root.join(path)));
        let refused = push_targeted(context, bridge, args.clone()).unwrap_err();
        let left = refused.downcast::<NamesakesNotPlaced>()?;
        assert_eq!(
            left.ids,
            ["ReplicatedStorage/kit", "ReplicatedStorage/main"]
        );
        assert_eq!(
            left.files,
            [&stores[0], &scripts[0]].map(|path| root.join(path))
        );
        args.only_named = true;
        args.changed_paths.extend(left.files);
        args.target_settings_ids.extend(left.ids);
        let sent = committed_push_to(&fixture, &SERVICES);
        push_project_delta(context, bridge, &services.map(String::from), args, None)?;
        let plan = sent().context("nothing was sent")?;
        let gone = (plan.instance_deletes.iter()).flat_map(|change| &change.instances);
        let gone = gone.map(|instance| instance.path_segments.join("."));
        assert_eq!(gone.collect::<Vec<_>>(), ["ReplicatedStorage.Tools"]);
        let last = synced_files(context, bridge)?;
        let names = |store| -> Result<Vec<String>> {
            let store = SettingsBytecode::decode_structure(&last.kept(store).context("no store")?)?;
            Ok((store.instances.into_iter().skip(1))
                .map(|row| row.name)
                .collect())
        };
        assert_eq!(names(&stores[0])?, ["Gone", "Stays"]);
        assert_eq!(names(&stores[1])?, [there, &["Tools", "Main"]].concat());
        assert!(
            scripts
                .each_ref()
                .map(|script| last.hashes.contains_key(script))
                == [false, true]
        );
    }
    Ok(())
}

/// What a request reads early and what it asks meanwhile share one result, and
/// neither waits for a thread that waits for it.
#[test]
fn an_edit_read_ahead_answers_the_request_that_asks_meanwhile() -> Result<()> {
    use crate::tests::support::settings_instance;

    let fixture = Fixture::new()?;
    let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
    let root = PathBuf::from(&context.root);
    let stores = [PathBuf::from("instances/ReplicatedStorage.renium")];
    let mut document = SettingsBytecode::read_file(&root.join(&stores[0]))?;
    document.instances.truncate(1);
    for row in 0..5000 {
        let (id, name) = (format!("id{row}"), format!("Part{row}"));
        let row = settings_instance(&id, &name, "Folder", Some(0));
        document.instances.push(row);
    }
    let write = |document: &SettingsBytecode| -> Result<()> {
        let bytes = encode_settings_bytecode(document)?;
        crate::system::files::atomic_write_file(&root.join(&stores[0]), &bytes)
    };
    let paths = stores.iter().cloned().collect();
    write(&document)?;
    let before = capture_snapshot(&root, &stores)?;
    remember_pushed(context, bridge, &stores, &before)?;
    let mut edit = history::SyncHistory::begin(&root, Path::new("src"), &before, &paths)?;
    document.instances.pop();
    write(&document)?;
    let after = capture_snapshot(&root, &stores)?;
    let edit = edit.commit(&after, &ProjectSnapshot::default())?;
    let edit = json!({"entry": edit, "later": [], "taken_in": []});
    let synced = synced_files(context, bridge)?;
    let (done, answers) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for _ in 0..300 {
            let edit = serde_json::from_value::<SentEdit>(edit.clone())?;
            edit.read_ahead(&root, synced.clone());
            done.send(edit.names_untold(&root, &synced, |_| None)?)?;
        }
        anyhow::Ok(())
    });
    for round in 0..300 {
        let answer = answers.recv_timeout(Duration::from_secs(20));
        assert_eq!(answer, Ok(false), "round {round}");
    }
    Ok(())
}

/// An edit of one of same-named siblings goes by a merge only below a parent
/// whose children Studio may have in another order, or where a sync sent it
/// before.
#[test]
fn an_edit_among_moved_namesakes_goes_by_a_merge() -> Result<()> {
    use crate::tests::support::settings_instance;

    let fixture = Fixture::new()?;
    let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
    let root = Path::new(&context.root);
    let stores = [PathBuf::from("instances/ReplicatedStorage.renium")];
    let mut document = SettingsBytecode::read_file(&root.join(&stores[0]))?;
    document.instances.truncate(1);
    for (id, name, parent) in [
        ("lot", "Lot", 0),
        ("first", "Car", 1),
        ("second", "Car", 1),
        ("door", "Door", 1),
        ("yard", "Yard", 0),
    ] {
        let row = settings_instance(id, name, "Folder", Some(parent));
        document.instances.push(row);
    }
    let write = |document: &SettingsBytecode| -> Result<()> {
        let bytes = encode_settings_bytecode(document)?;
        crate::system::files::atomic_write_file(&root.join(&stores[0]), &bytes)
    };
    let paths = stores.iter().cloned().collect();
    let below = |name: &str| Some(vec![vec!["ReplicatedStorage".into(), name.into()]]);
    for (edited, among) in [
        ("second", true),
        ("door", false),
        ("yard", false),
        ("new", true),
    ] {
        write(&document)?;
        let before = capture_snapshot(root, &stores)?;
        remember_pushed(context, bridge, &stores, &before)?;
        let mut edit = history::SyncHistory::begin(root, Path::new("src"), &before, &paths)?;
        let mut after = document.clone();
        match edited {
            "new" => (after.instances).push(settings_instance("new", "Car", "Folder", Some(1))),
            gone => after.instances.retain(|row| row.settings_id != gone),
        }
        write(&after)?;
        let after = capture_snapshot(root, &stores)?;
        let edit = edit.commit(&after, &ProjectSnapshot::default())?;
        let edit = json!({"entry": edit, "later": [], "taken_in": []});
        let edit = serde_json::from_value::<SentEdit>(edit)?;
        let synced = synced_files(context, bridge)?;
        for (reordered, merges) in [
            (None, among),
            (below("Lot"), among),
            (below("Yard"), false),
            (Some(Vec::new()), false),
        ] {
            let untold = edit.names_untold(root, &synced, |_| reordered.clone())?;
            assert_eq!(untold, merges, "{edited}, {reordered:?}");
        }
        remember_pushed(context, bridge, &stores, &after)?;
        let sent = synced_files(context, bridge)?;
        assert!(edit.names_untold(root, &sent, |_| Some(Vec::new()))?);
        assert!(!edit.merging().names_untold(root, &sent, |_| None)?);
    }
    Ok(())
}

/// A push beside unsent work holds the values of all the instances by which
/// Studio finds what it sends: each on the way there, with its namesakes.
#[test]
fn a_push_beside_unsent_work_holds_what_tells_namesakes_apart() -> Result<()> {
    use crate::tests::support::{settings_document, settings_instance};
    const SERVICES: [&str; 2] = ["ReplicatedStorage", "ServerStorage"];

    let stores = SERVICES.map(|service| PathBuf::from(format!("instances/{service}.renium")));
    let fixture = Fixture::new()?;
    let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
    let root = Path::new(&context.root);
    let write = |own: &str, cars: [&[&str]; 2]| -> Result<ProjectSnapshot> {
        for ((service, store), cars) in SERVICES.iter().zip(&stores).zip(cars) {
            let mut rows = vec![settings_instance("root", *service, *service, None)];
            for (id, name) in [("own", own), ("lot", "Lot"), ("other", "Lot")] {
                rows.push(settings_instance(id, name, "Folder", Some(0)));
            }
            for id in cars {
                rows.push(settings_instance(*id, "Car", "IntValue", Some(2)));
            }
            for (value, row) in rows.iter_mut().enumerate().skip(1) {
                let name = match row.class_name.as_str() {
                    "IntValue" => "Value",
                    _ => "SourceAssetId",
                };
                row.properties.insert(name.into(), json!(value));
            }
            let held = encode_settings_bytecode(&settings_document(rows))?;
            crate::system::files::atomic_write_file(&root.join(store), &held)?;
        }
        capture_snapshot(root, &stores)
    };
    let (here, there) = (["a", "b"], ["c", "d", "e"]);
    let synced = write("Own", [&here, &there])?;
    remember_pushed(context, bridge, &stores, &synced)?;
    replace_capture(synced);
    let before = write("Unsent", [&here, &there])?;
    let changed = stores.iter().cloned().collect();
    let mut edit = history::SyncHistory::begin(root, Path::new("src"), &before, &changed)?;
    let after = write("Unsent", [&["a", "b", "e"], &["c", "d"]])?;
    let edit = edit.commit(&after, &ProjectSnapshot::default())?;
    let edit = json!({"entry": edit, "later": [], "taken_in": []});
    let edit = serde_json::from_value::<SentEdit>(edit)?.merging();
    let mut args = fixture.push_args();
    (args.yes, args.replace_studio) = (true, false);
    args.merged_from = edit.merged_from(root)?.map(Arc::new);
    args.sent_edit = Some(edit);
    let sent = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&sent);
    MUTATION.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |_, input| {
            let document = &input.prepared["ReplicatedStorage"];
            let rows = crate::editor::diff::editor_rows_to_find(
                document,
                "ReplicatedStorage",
                &["e"].into(),
            );
            let ids = (rows.iter())
                .map(|row| row.settings_id.clone())
                .collect::<BTreeSet<_>>();
            let unread = crate::settings::held::names_unchanged(&serde_json::to_value(&rows)?);
            *seen.lock().unwrap() = Some((input.plan.target_settings_ids.clone(), ids, unread));
            Ok(StagedPushResult {
                read: HashSet::new(),
                generated: ProjectSnapshot::default(),
                summary: Map::from_iter([("heldForReview".into(), json!(true))]),
            })
        }));
    });
    push_project_delta(context, bridge, &SERVICES.map(String::from), args, None)?;
    let (targets, ids, unread) = sent.lock().unwrap().take().context("nothing was sent")?;
    assert_eq!(targets, ["ReplicatedStorage/e"]);
    assert_eq!(
        ids,
        ["a", "b", "e", "lot", "other"].map(String::from).into()
    );
    assert!(!unread);
    Ok(())
}

/// Holds the next push and tells the paths it sends and the instances it
/// deletes.
fn next_push() -> impl Fn() -> Option<(Vec<PathBuf>, Vec<String>)> {
    let sent = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&sent);
    MUTATION.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |_, input| {
            let deleted = input
                .plan
                .instance_deletes
                .iter()
                .flat_map(|change| &change.instances)
                .filter_map(|instance| instance.path_segments.last().cloned())
                .collect::<Vec<_>>();
            *seen.lock().unwrap() = Some((input.plan.changed_paths.clone(), deleted));
            Ok(StagedPushResult {
                read: HashSet::new(),
                generated: ProjectSnapshot::default(),
                summary: Map::from_iter([("heldForReview".into(), json!(true))]),
            })
        }));
    });
    move || sent.lock().unwrap().take()
}

/// What the next push sends, which Studio takes as it is.
fn committed_push(fixture: &Fixture) -> impl Fn() -> Option<ReconcilePushPlan> + use<> {
    committed_push_to(fixture, &["ReplicatedStorage"])
}

fn committed_push_to(
    fixture: &Fixture,
    services: &'static [&str],
) -> impl Fn() -> Option<ReconcilePushPlan> + use<> {
    let sent = Arc::new(Mutex::new(None));
    let (seen, tracker) = (Arc::clone(&sent), Arc::clone(&fixture.tracker));
    MUTATION.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |_, input| {
            *seen.lock().unwrap() = Some(input.plan.clone());
            tracker.lock().unwrap().committed = true;
            let mut summary = summary(true);
            summary.insert("nativeVerifiedServices".into(), json!(services));
            Ok(StagedPushResult {
                read: HashSet::new(),
                generated: ProjectSnapshot::default(),
                summary,
            })
        }));
    });
    move || sent.lock().unwrap().take()
}

/// Where Studio changed a named script too, the push merges that one and
/// sends no other edit of its service, nor what a command did not change.
fn sends_only_the_named(
    fixture: &Fixture,
    mut args: PushEditorChangesArgs,
    studio: ProjectSnapshot,
    synced: &str,
) -> Result<()> {
    let root = Path::new(&fixture.context.root);
    let named = args.changed_paths[0].clone();
    let relative = named.strip_prefix(root)?;
    if !named.exists() {
        return takes_the_first_script_back(fixture, args, studio, (relative, synced));
    }
    args.only_named = true;
    let services = std::slice::from_ref(&fixture.service);
    let bridge = fixture.bridge.as_ref().unwrap();
    let sent = next_push();
    replace_capture(studio.clone());
    push_project_delta(&fixture.context, bridge, services, args.clone(), None)?;
    assert_eq!(sent(), Some((vec![relative.to_path_buf()], Vec::new())));
    let held = std::fs::read(&named)?;
    args.merged_from = Some(Arc::new([(relative.to_path_buf(), Some(held))].into()));
    replace_capture(studio);
    push_project_delta(&fixture.context, bridge, services, args, None)?;
    assert_eq!(sent(), None);
    Ok(())
}

/// The undo of a script that holds one nobody sent takes the first out of
/// Studio, and makes no folder there for the other. Nor does it take out one
/// whose file somebody removed.
#[test]
fn an_undo_leaves_a_script_nobody_sent_where_it_is() -> Result<()> {
    let fixture = Fixture::new()?;
    let context = &fixture.context;
    let bridge = fixture.bridge.as_ref().unwrap();
    let root = Path::new(&context.root);
    let scopes = [PathBuf::from("src"), PathBuf::from("instances")];
    let store = PathBuf::from("instances/ReplicatedStorage.renium");
    let kit = PathBuf::from("src/ReplicatedStorage/Kit/init.luau");
    let removed = root.join("src/ReplicatedStorage/Removed.luau");
    let mut document = decode_settings_bytecode(&fs::read(root.join(&store))?)?;
    let row =
        |id, name| crate::tests::support::settings_instance(id, name, "ModuleScript", Some(0));
    document.instances.push(row("removed", "Removed"));
    let before = encode_settings_bytecode(&document)?;
    document.instances.push(row("kit", "Kit"));
    let pushed = encode_settings_bytecode(&document)?;
    crate::system::files::atomic_write_file(&root.join(&store), &pushed)?;
    crate::system::files::atomic_write_file(&root.join(&kit), b"return 1")?;
    fs::write(&removed, "return 3")?;
    let studio = capture_snapshot(root, &scopes)?;
    remember_pushed(context, bridge, &scopes, &studio)?;
    fs::write(
        root.join("src/ReplicatedStorage/Kit/Unsent.luau"),
        "return 2",
    )?;
    fs::remove_file(&removed)?;
    let replaced = [(root.join(&store), Some(before)), (root.join(&kit), None)].into();
    let id = history::keep_pushed(root, Path::new(&context.source), None, &replaced)?;
    let _command = crate::app::context::run_as("rev");
    let id = id.context("the push has an entry")?;
    history::revert_sync(root, Path::new(&context.source), &id)?;
    let edit = common_state::SentEdit::of(&root.join(&store), &[]);
    let edit = edit.context("the undo is an edit")?.merging();
    let mut args = fixture.push_args();
    args.replace_studio = false;
    args.merged_from = edit.merged_from(root)?.map(Arc::new);
    args.sent_edit = Some(edit);
    super::moved_files::follow_before_push(context, bridge, &mut args, false)?;
    replace_capture(studio);
    let sent = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&sent);
    MUTATION.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |_, input| {
            *seen.lock().unwrap() = Some(input.plan.clone());
            Ok(StagedPushResult {
                read: HashSet::new(),
                generated: ProjectSnapshot::default(),
                summary: Map::from_iter([("heldForReview".into(), json!(true))]),
            })
        }));
    });
    let services = std::slice::from_ref(&fixture.service);
    push_project_replacement(context, bridge, services, args)?;
    let plan = sent
        .lock()
        .unwrap()
        .take()
        .context("the undo sent nothing")?;
    let deleted = plan
        .instance_deletes
        .iter()
        .flat_map(|change| &change.instances);
    let deleted = deleted.map(|row| row.path_segments.join("."));
    assert_eq!(deleted.collect::<Vec<_>>(), ["ReplicatedStorage.Kit"]);
    let made = (&plan.target_settings_ids, &plan.changed_paths);
    assert_eq!(made, (&Vec::new(), &vec![kit]));
    Ok(())
}

/// An edit of an instance that got another class before, which nobody sent, has
/// Studio make it anew with that class and all its values, and both sides hold
/// that after it. Other edits stay out.
#[test]
fn an_edit_takes_along_the_class_that_nobody_sent() -> Result<()> {
    use crate::tests::support::settings_instance;

    let scopes = [PathBuf::from("src"), PathBuf::from("instances")];
    let store = PathBuf::from("instances/ReplicatedStorage.renium");
    for (name, value) in [("ScrollBarThickness", json!(4)), ("Visible", json!(false))] {
        let fixture = Fixture::new()?;
        let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
        let root = Path::new(&context.root);
        let mut document = SettingsBytecode::read_file(&root.join(&store))?;
        for (name, parent) in [("Box", 0), ("Other", 0)] {
            let row = settings_instance(name, name, "Frame", Some(parent));
            document.instances.push(row);
        }
        let [first, other] = [2, 1].map(|back| document.instances.len() - back);
        document.write_file(&root.join(&store))?;
        let studio = capture_snapshot(root, &scopes)?;
        remember_pushed(context, bridge, &scopes, &studio)?;
        replace_capture(studio);

        let edit = |document: &SettingsBytecode| {
            let (path, now) = (root.join(&store), encode_settings_bytecode(document)?);
            let before = fs::read(&path)?;
            history::keep_files([(path.as_path(), [Some(&*before), Some(&*now)])])?;
            crate::system::files::atomic_write_file(&path, &now)
        };
        {
            let _command = crate::app::context::run_as("bs");
            document.instances[first].class_name = "ScrollingFrame".into();
            let values = &mut document.instances[other].properties;
            values.insert("ZIndex".into(), json!(7));
            edit(&document)?;
        }
        let _command = crate::app::context::run_as("bs");
        let values = &mut document.instances[first].properties;
        values.insert(name.into(), value.clone());
        edit(&document)?;
        let sent_edit = common_state::SentEdit::of(&root.join(&store), &[]);
        let sent_edit = sent_edit.context("it is an edit")?.merging();
        let mut args = fixture.push_args();
        args.replace_studio = false;
        args.merged_from = sent_edit.merged_from(root)?.map(Arc::new);
        args.sent_edit = Some(sent_edit);
        let sent = committed_push_to(&fixture, &["ReplicatedStorage"]);
        let services = std::slice::from_ref(&fixture.service);
        push_project_delta(context, bridge, services, args, None)?;
        let plan = sent().context("nothing was sent")?;
        let remade = plan.previous_class_names.into_iter();
        let remade = remade.map(|((_, id), class)| (id, class));
        let expected = [("Box".to_string(), "Frame".to_string())];
        assert_eq!(remade.collect::<Vec<_>>(), expected, "{name}");
        let last = synced_files(context, bridge)?;
        let last = last.kept(&store).context("a sync knows the store")?;
        let last = decode_settings_bytecode(&last)?.instances;
        let held = [&last[first], &last[other]].map(|row| (&*row.class_name, &row.properties));
        let other = Map::new();
        let first = Map::from_iter([(name.to_string(), value)]);
        assert_eq!(held, [("ScrollingFrame", &first), ("Frame", &other)]);
    }
    Ok(())
}

/// A push of a new file that holds a script of a folder that is gone moves that
/// script. The others of the folder stay in Studio, since nobody named them.
/// Where the script's old file stays, that is a new script's, and a push of
/// that one moves the other as well. One that is back when the push already
/// took its script along goes with the next push.
#[test]
fn a_push_of_a_moved_script_leaves_the_others_of_its_folder() -> Result<()> {
    use crate::tests::support::settings_instance;

    let scopes = [PathBuf::from("src"), PathBuf::from("instances")];
    let store = PathBuf::from("instances/ReplicatedStorage.renium");
    let [one, two, new] = ["Kit/One", "Kit/Two", "New"]
        .map(|name| PathBuf::from(format!("src/ReplicatedStorage/{name}.luau")));
    for (stays, back, named) in [
        (false, false, &new),
        (false, true, &new),
        (true, false, &new),
        (true, false, &one),
    ] {
        let fixture = Fixture::new()?;
        let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
        let root = Path::new(&context.root);
        let mut document = SettingsBytecode::read_file(&root.join(&store))?;
        document.instances.truncate(1);
        for (name, class, parent) in [
            ("Kit", "Folder", 0),
            ("One", "ModuleScript", 1),
            ("Two", "ModuleScript", 1),
        ] {
            let row = settings_instance(name, name, class, Some(parent));
            document.instances.push(row);
        }
        document.write_file(&root.join(&store))?;
        fs::remove_dir_all(root.join("src/ReplicatedStorage"))?;
        crate::system::files::atomic_write_file(&root.join(&one), b"return 1")?;
        crate::system::files::atomic_write_file(&root.join(&two), b"return 2")?;
        let studio = capture_snapshot(root, &scopes)?;
        remember_pushed(context, bridge, &scopes, &studio)?;
        replace_capture(studio);
        fs::copy(root.join(&one), root.join(&new))?;
        if stays {
            let row = &mut document.instances[2];
            (row.name, row.parent_index) = ("New".into(), Some(0));
            document.write_file(&root.join(&store))?;
        } else {
            fs::remove_dir_all(root.join("src/ReplicatedStorage/Kit"))?;
        }

        let mut args = fixture.push_args();
        args.replace_studio = false;
        args.changed_paths = vec![root.join(named)];
        super::moved_files::follow_before_push(context, bridge, &mut args, *named == one)?;
        if back {
            crate::system::files::atomic_write_file(&root.join(&one), b"return 1")?;
        }
        let services = selected_push_delta_services(context, &args)?;
        let services = services.context("the script did not move")?;
        let sent = committed_push_to(&fixture, &["ReplicatedStorage"]);
        push_project_delta(context, bridge, &services, args, None)?;
        let plan = sent().context("nothing was sent")?;
        let gone = (plan.instance_deletes.iter()).flat_map(|change| &change.instances);
        let gone = gone.map(|instance| instance.path_segments.join("."));
        assert_eq!(gone.collect::<Vec<_>>(), Vec::<String>::new());
        let last = synced_files(context, bridge)?;
        let known = [&one, &two, &new].map(|path| last.hashes.contains_key(path));
        assert_eq!(known, [stays, true, true]);
        let rows = SettingsBytecode::read_file(&root.join(&store))?.instances;
        let at = |name| rows.iter().find(|row| row.name == name);
        assert_eq!(at("New").map(|row| &*row.settings_id), Some("One"));
        assert_eq!(
            at("One").map(|row| row.parent_index),
            stays.then_some(Some(1))
        );
    }
    Ok(())
}

/// A command's edit that goes by a merge leaves alone what Studio changed
/// itself and what the files hold that nobody sent, and the last sync knows of
/// neither, also where a baseline is held.
#[test]
fn a_merged_edit_tells_the_last_sync_of_nothing_else() -> Result<()> {
    use crate::tests::support::settings_instance;

    for holds in [false, true] {
        let fixture = Fixture::new()?;
        let context = &fixture.context;
        let bridge = fixture.bridge.as_ref().unwrap();
        let root = Path::new(&context.root);
        let store = PathBuf::from("instances/ReplicatedStorage.renium");
        let mut service = decode_settings_bytecode(&fs::read(root.join(&store))?)?;
        service.instances.truncate(1);
        let write = |names: &[(&str, &str)]| {
            let mut document = service.clone();
            let rows =
                (names.iter()).map(|(id, name)| settings_instance(*id, *name, "Folder", Some(0)));
            document.instances.extend(rows);
            let store = encode_settings_bytecode(&document)?;
            crate::system::files::atomic_write_file(
                &root.join("instances/ReplicatedStorage.renium"),
                &store,
            )
        };
        let services = sync_services();
        let stage = ExportProjectStage::create_for_comparison(root, Path::new("src"), &services)?;
        let scopes = stage.publish_paths().to_vec();
        write(&[("a", "Car"), ("b", "Car"), ("c", "Car")])?;
        let synced = capture_snapshot(root, &scopes)?;
        remember_pushed(context, bridge, &scopes, &synced)?;
        let mut args = fixture.push_args();
        args.replace_studio = false;
        if holds {
            let baseline = VerifiedFullPush {
                connections: bridge.runtime_connection_signature("push-fixture"),
                input: full_push_cache_input(&args, &services)?,
                project: synced,
                paths: scopes.clone(),
                proof: json!({"held": true}),
                expires: Instant::now() + Duration::from_secs(600),
                sourcemap: Some(Box::default()),
                pulled: None,
                left: LeftAlone::default(),
                held_back: None,
                relay: None,
            };
            let mut held = bridge.verified_full_pushes.lock_recover();
            held.insert("push-fixture".into(), baseline);
            let mut tracker = fixture.tracker.lock().unwrap();
            tracker.edits = (services.iter())
                .map(|service| (service.clone(), json!(0)))
                .collect();
            tracker.changed_since_commit = true;
            tracker.scope = Some(vec!["ReplicatedStorage"]);
        }
        write(&[("a", "Studio"), ("b", "Car"), ("c", "Car")])?;
        let taken = if holds {
            std::slice::from_ref(&store)
        } else {
            &scopes[..]
        };
        replace_capture(capture_snapshot(root, taken)?);
        write(&[("a", "Car"), ("b", "Files"), ("c", "Car")])?;
        let paths = std::slice::from_ref(&store);
        let before = capture_snapshot(root, paths)?;
        let changed = paths.iter().cloned().collect();
        let mut entry = history::SyncHistory::begin(root, Path::new("src"), &before, &changed)?;
        write(&[("a", "Car"), ("b", "Files")])?;
        let after = capture_snapshot(root, paths)?;
        let entry = entry.commit(&after, &ProjectSnapshot::default())?;
        let edit = json!({"entry": entry, "later": [], "taken_in": []});
        let edit = serde_json::from_value::<SentEdit>(edit)?.merging();
        args.merged_from = edit.merged_from(root)?.map(Arc::new);
        args.sent_edit = Some(edit);
        let sent = committed_push(&fixture);
        push_project_replacement(context, bridge, &services, args)?;
        let plan = sent().context("the edit was not sent")?;
        assert_eq!(plan.instance_deletes.len(), 1, "{holds}");
        let last = synced_files(context, bridge)?.kept(&store);
        let last = SettingsBytecode::decode_structure(&last.context("the store is known")?)?;
        let names = last.instances[1..].iter().map(|row| row.name.as_str());
        assert_eq!(names.collect::<Vec<_>>(), ["Car", "Car"], "{holds}");
    }
    Ok(())
}

/// The files of scripts are named by the place of what they are in among its
/// namesakes. A push that leaves another's rename unsent sends and remembers
/// each as the names stand without that rename.
#[test]
fn a_push_beside_an_unsent_rename_takes_each_script_for_its_own() -> Result<()> {
    use super::merge::script_paths_of;
    use crate::tests::support::{settings_document, settings_instance};

    let store = PathBuf::from("instances/ReplicatedStorage.renium");
    let scopes = [PathBuf::from("src"), PathBuf::from("instances")];
    let hold = |names: [&str; 4]| -> Result<(Vec<u8>, PathMap<String>)> {
        let service = "ReplicatedStorage";
        let mut rows = vec![settings_instance("root", service, service, None)];
        for (id, name) in ["a", "b", "c", "d"].into_iter().zip(names) {
            let parent = Some(rows.len());
            rows.push(settings_instance(id, name, "Folder", Some(0)));
            rows.push(settings_instance(
                format!("{id}-main"),
                "Main",
                "ModuleScript",
                parent,
            ));
        }
        let document = settings_document(rows);
        let scripts = script_paths_of(&document, Path::new("instances/ReplicatedStorage.renium"))?;
        let scripts = scripts.into_iter().map(|(id, path)| (path, id)).collect();
        Ok((encode_settings_bytecode(&document)?, scripts))
    };
    for case in (0..16).filter(|case| case & 9 != 8) {
        let [by_id, alike, studio_edits, removes] = [1, 2, 4, 8].map(|bit| case & bit != 0);
        let text = |id: &str| match alike {
            true => "return 1\n".to_string(),
            false => format!("return '{id}'\n"),
        };
        let fixture = Fixture::new()?;
        let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
        let root = Path::new(&context.root);
        let write = |names: [&str; 4]| -> Result<ProjectSnapshot> {
            let (held, scripts) = hold(names)?;
            fs::remove_dir_all(root.join("src/ReplicatedStorage"))?;
            crate::system::files::atomic_write_file(&root.join(&store), &held)?;
            for (path, id) in &scripts {
                let path = root.join(path);
                fs::create_dir_all(path.parent().unwrap())?;
                fs::write(path, text(id))?;
            }
            capture_snapshot(root, &scopes)
        };
        let synced = write(["Car"; 4])?;
        remember_pushed(context, bridge, &scopes, &synced)?;
        let mut studio = synced.clone();
        if studio_edits {
            let last = PathBuf::from("src/ReplicatedStorage/Car_4/Main.luau");
            let theirs = SnapshotEntry::file(b"return 'theirs'\n");
            studio.entries.insert(last, theirs);
        }
        replace_capture(studio);
        let before = write(["Car", "Car", "Ren", "Car"])?;
        let changed = (hold(["Car"; 4])?.1.into_keys())
            .chain(hold(["Ren"; 4])?.1.into_keys())
            .chain([store.clone()])
            .collect();
        let mut edit = history::SyncHistory::begin(root, Path::new("src"), &before, &changed)?;
        let after = write(["Ren", "Car", "Ren", "Car"])?;
        let edit = edit.commit(&after, &ProjectSnapshot::default())?;
        let mut args = fixture.push_args();
        (args.yes, args.replace_studio) = (true, false);
        if by_id {
            args.only_named = true;
            args.target_settings_ids = vec!["a".into()];
            let script = root.join("src/ReplicatedStorage/Ren/Main.luau");
            if removes {
                fs::remove_file(&script)?;
            }
            args.changed_paths = vec![root.join(&store), script];
        } else {
            let edit = json!({"entry": edit, "later": [], "taken_in": []});
            let edit = serde_json::from_value::<SentEdit>(edit)?.merging();
            args.merged_from = edit.merged_from(root)?.map(Arc::new);
            args.sent_edit = Some(edit);
        }
        let sent = Arc::new(Mutex::new(None));
        let (seen, tracker) = (Arc::clone(&sent), Arc::clone(&fixture.tracker));
        MUTATION.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |_, input| {
                let held = input.sent()?;
                let staged = |path: &PathBuf| {
                    let text = match held.entries.get(path) {
                        Some(SnapshotEntry::File(text)) => String::from_utf8(text.to_vec()).ok(),
                        _ => None,
                    };
                    (path.clone(), text)
                };
                let paths = input.plan.changed_paths.iter();
                let scripts = paths.filter(|path| is_source_path(path)).map(staged);
                let targets = input.plan.target_settings_ids.clone();
                *seen.lock().unwrap() = Some((targets, scripts.collect::<Vec<_>>()));
                tracker.lock().unwrap().committed = true;
                let mut summary = summary(true);
                summary.insert(
                    "nativeVerifiedServices".into(),
                    json!(["ReplicatedStorage"]),
                );
                Ok(StagedPushResult {
                    read: HashSet::new(),
                    generated: ProjectSnapshot::default(),
                    summary,
                })
            }));
        });
        let services = std::slice::from_ref(&fixture.service);
        let case = format!(
            "by id {by_id}, alike {alike}, Studio's edit {studio_edits}, removes {removes}"
        );
        let answer = push_project_delta(context, bridge, services, args, None)?;
        let sent = sent.lock().unwrap().take();
        let (targets, scripts) = sent.with_context(|| format!("{case}: {answer:?}"))?;
        assert_eq!(targets, ["ReplicatedStorage/a"], "{case}");
        let (_, mut held) = hold(["Ren", "Car", "Car", "Car"])?;
        held.retain(|_, id| !(removes && id == "a-main"));
        for (path, staged) in scripts {
            let theirs = studio_edits && held.get(&path).is_some_and(|id| id == "d-main");
            let expected = held.get(&path).map(|id| match theirs {
                true => "return 'theirs'\n".to_string(),
                false => text(id),
            });
            assert_eq!(staged, expected, "{case}: {}", path.display());
        }
        let digest = |id: &String| crate::system::files::sha256_hex(text(id).as_bytes());
        let expected = (held.iter()).map(|(path, id)| (path.clone(), digest(id)));
        let last = synced_files(context, bridge)?;
        let last = last.hashes.iter().filter(|(path, _)| is_source_path(path));
        let last = last.map(|(path, digest)| (path.clone(), digest.clone()));
        assert_eq!(
            last.collect::<BTreeMap<_, _>>(),
            expected.collect::<BTreeMap<_, _>>(),
            "{case}"
        );
    }
    Ok(())
}

/// In a service without a store the undo of a script file removes the
/// script, and sends no edit beside it.
fn takes_the_first_script_back(
    fixture: &Fixture,
    mut args: PushEditorChangesArgs,
    studio: ProjectSnapshot,
    (script, before): (&Path, &str),
) -> Result<()> {
    let before = Some(before.as_bytes().to_vec());
    args.changed_paths.clear();
    args.merged_from = Some(Arc::new([(script.to_path_buf(), before)].into()));
    let services = std::slice::from_ref(&fixture.service);
    let bridge = fixture.bridge.as_ref().unwrap();
    let sent = next_push();
    replace_capture(studio);
    push_project_replacement(&fixture.context, bridge, services, args)?;
    let (paths, deleted) = sent().context("the undo sent nothing")?;
    let name = script.file_stem().unwrap().to_str().unwrap();
    assert_eq!(deleted, [name]);
    let edits = paths.iter().filter(|path| is_source_path(path));
    assert!(edits.eq([script]), "{paths:?}");
    Ok(())
}

/// Studio puts an instance that comes back behind its namesakes, whatever
/// place the files give it, and the last sync tells which one came back where
/// the files have no UniqueIds. The push after it finds them in what the first
/// left there.
#[test]
fn a_push_finds_same_named_siblings_where_studio_has_them() -> Result<()> {
    let rows = |order: &[usize], second: &str, (prefix, unique): (&str, bool)| {
        let service = "ReplicatedStorage".to_string();
        let root = SettingsBytecodeInstance::new("root".into(), service.clone(), service, None);
        let mut instances = vec![root];
        instances.extend(order.iter().enumerate().flat_map(|(at, twin)| {
            let id = format!("{prefix}{twin}");
            let mut part = SettingsBytecodeInstance::new(
                format!("{id}-part"),
                "Part".into(),
                "StringValue".into(),
                Some(2 * at + 1),
            );
            part.properties
                .insert("Value".into(), json!(format!("part {twin}")));
            let mut row =
                SettingsBytecodeInstance::new(id, "Twin".into(), "StringValue".into(), Some(0));
            if unique {
                let unique = json!({"_type": "UniqueId", "value": format!("{twin:032x}")});
                row.properties.insert("UniqueId".into(), unique);
            }
            let value = if *twin == 2 { second } else { "same" };
            row.properties.insert("Value".into(), json!(value));
            row.attributes.insert("Id".into(), json!(twin));
            if prefix == "debug:1_" {
                let icon = json!({"_type": "Content", "value": ""});
                row.properties.insert("ExplorerIconContent".into(), icon);
            }
            [row, part]
        }));
        encode_settings_bytecode(&SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances,
        })
    };
    // An opened place gives its instances other ids and values of its own.
    for (synced, mut held, edited, unique, opened) in [
        (vec![1, 2, 3], vec![1, 3, 2], vec![1, 2, 3], true, false),
        (vec![1, 3, 4], vec![1, 3, 4], vec![1, 2, 3, 4], false, false),
        (vec![1, 2, 3], vec![1, 3, 2], vec![1, 2, 3], false, false),
        (vec![1, 2, 3], vec![1, 3, 2], vec![1, 2, 3], false, true),
    ] {
        let fixture = Fixture::new()?;
        let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
        let services = sync_services();
        let store = Path::new("instances/ReplicatedStorage.renium");
        fixture.tracker.lock().unwrap().edits = (services.iter())
            .map(|service| (service.clone(), json!(0)))
            .collect();
        let scopes = [PathBuf::from("src"), PathBuf::from("instances")];
        let write = |order: &[usize], second: &str| {
            let store = Path::new(&context.root).join(store);
            let rows = rows(order, second, ("twin-", unique))?;
            crate::system::files::atomic_write_file(&store, &rows)
        };
        write(&synced, "two")?;
        let files = capture_snapshot(Path::new(&context.root), &scopes)?;
        remember_pushed(context, bridge, &scopes, &files)?;
        let mut studio = files;
        let ids = if opened { "debug:1_" } else { "debug:0_" };
        let store_held = SnapshotEntry::file(rows(&held, "two", (ids, !opened))?);
        if opened {
            let apart = studio_order::Apart {
                ids: held.iter().map(|twin| format!("twin-{twin}")).collect(),
                namesakes: true,
            };
            let state = pair_state(context, bridge)?.state;
            studio_order::keep_new_order(&state, vec![(store.into(), Some(apart))])?;
        }
        studio.entries.insert(store.into(), store_held);
        replace_capture(studio);
        let mut args = fixture.push_args();
        (args.yes, args.replace_studio) = (true, false);
        for value in ["second", "third"] {
            write(&edited, value)?;
            let sent = Arc::new(Mutex::new(None));
            let (seen, tracker) = (Arc::clone(&sent), Arc::clone(&fixture.tracker));
            MUTATION.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move |_, input| {
                    let targets = input.plan.target_settings_ids.clone();
                    *seen.lock().unwrap() = Some((targets, input.plan.previous_paths.clone()));
                    tracker.lock().unwrap().committed = true;
                    Ok(StagedPushResult {
                        read: HashSet::new(),
                        generated: ProjectSnapshot::default(),
                        summary: summary(true),
                    })
                }));
            });
            let captures = capture_requests();
            let answer = push_project_replacement(context, bridge, &services, args.clone())?;
            let sent = sent.lock().unwrap().take();
            let (targets, stood) = sent.with_context(|| format!("{answer:?}"))?;
            let of_twins = |target: &String| !target.ends_with("-part");
            let targets = targets.into_iter().filter(of_twins).collect::<Vec<_>>();
            assert_eq!(targets, ["ReplicatedStorage/twin-2"], "{held:?}");
            assert_eq!(
                stood.keys().any(|(_, id)| id == "twin-2"),
                held.contains(&2)
            );
            for ((_, id), path) in &stood {
                let place = (held.iter()).position(|twin| *id == format!("twin-{twin}"));
                assert_eq!(path.path_ordinals, [1, place.unwrap() + 1], "{id}");
            }
            if !held.contains(&2) {
                held.push(2);
            }
            assert_eq!(capture_requests() > captures, value == "second");
        }
    }
    Ok(())
}

/// Of the changes on both sides, a push by id sends the chosen instance as the
/// files have it, also one that Studio lost of several of the same name, and its
/// undo takes back that alone.
#[test]
fn a_push_by_id_sends_the_chosen_instance_alone() -> Result<()> {
    use crate::tests::support::{settings_document, settings_instance};
    type Cars<'a> = &'a [(usize, &'a str)];
    type Case<'a> = (&'a str, [Cars<'a>; 2], [&'a [&'a str]; 2], [&'a str; 2]);
    let store = PathBuf::from("instances/ReplicatedStorage.renium");
    let script = PathBuf::from("src/ReplicatedStorage/Kit/Main.luau");
    let held = |prefix: &str, cars: Cars, other: &str, has_kit: bool| {
        let id = |id: &str| format!("{prefix}{id}");
        let service = "ReplicatedStorage";
        let mut rows = vec![
            settings_instance("root", service, service, None),
            settings_instance(id("kit"), "Kit", "Folder", Some(0)),
            settings_instance(id("main"), "Main", "ModuleScript", Some(1)),
        ];
        rows.truncate(if has_kit { 3 } else { 1 });
        let named = cars
            .iter()
            .map(|(at, value)| (format!("car{at}"), "Car", *at, *value));
        for (own, name, at, value) in named.chain([("other".into(), "Other", 9, other)]) {
            let mut row = settings_instance(id(&own), name, "StringValue", Some(0));
            row.properties.insert("Value".into(), json!(value));
            row.attributes.insert("Id".into(), json!(at));
            rows.push(row);
        }
        encode_settings_bytecode(&settings_document(rows))
    };
    let named = |store: &[u8]| -> Result<String> {
        let rows = decode_settings_bytecode(store)?.instances.into_iter();
        let mut rows = rows
            .filter_map(|row| Some(row.settings_id + "=" + row.properties.get("Value")?.as_str()?))
            .collect::<Vec<_>>();
        rows.sort();
        Ok(rows.join(" "))
    };
    let synced: Cars = &[(1, "1"), (2, "2"), (3, "3"), (4, "4")];
    let [one, mine, theirs] = ["a\nb\nc\n", "A\nb\nc\n", "a\nb\nC\n"];
    // The chosen instance, the files and Studio, what is sent and made, what
    // both sides hold then, and the files after the undo.
    let edited: Cars = &[(1, "1"), (2, "2"), (3, "30"), (4, "4")];
    let second: Cars = &[(1, "1"), (2, "20"), (3, "3"), (4, "4")];
    let left: Cars = &[(2, "2"), (4, "4")];
    let own: Cars = &[(2, "own"), (4, "own")];
    let cases: [Case; 6] = [
        (
            "car3",
            [edited, left],
            [&["car3"], &["car3"]],
            [
                "car1=1 car2=2 car3=30 car4=4 other=o",
                "car1=1 car2=2 car4=4 other=work",
            ],
        ),
        (
            "car3",
            [synced, left],
            [&["car3"], &["car3"]],
            [
                "car1=1 car2=2 car3=3 car4=4 other=o",
                "car1=1 car2=2 car4=4 other=work",
            ],
        ),
        (
            "car2",
            [second, own],
            [&["car2"], &[]],
            [
                "car1=1 car2=20 car3=3 car4=4 other=o",
                "car1=1 car2=own car3=3 car4=4 other=work",
            ],
        ),
        (
            "car2",
            [second, own],
            [&["car2"], &[]],
            [
                "car1=1 car2=20 car3=3 car4=4 other=o",
                "car1=1 car2=own car3=3 car4=4 other=work",
            ],
        ),
        (
            "kit",
            [synced, synced],
            [&[], &[]],
            [
                "car1=1 car2=2 car3=3 car4=4 other=o",
                "car1=1 car2=2 car3=3 car4=4 other=work",
            ],
        ),
        (
            "main",
            [synced, synced],
            [&["kit", "main"], &["kit", "main"]],
            [
                "car1=1 car2=2 car3=3 car4=4 other=o",
                "car1=1 car2=2 car3=3 car4=4 other=work",
            ],
        ),
    ];
    for (nth, (id, [files, studio], [sent, made], [after, undone])) in cases.into_iter().enumerate()
    {
        let fixture = Fixture::new()?;
        let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
        let root = Path::new(&context.root);
        let scopes = [PathBuf::from("src"), PathBuf::from("instances")];
        let write = |path: &Path, bytes: &[u8]| {
            crate::system::files::atomic_write_file(&root.join(path), bytes)
        };
        write(&store, &held("", synced, "o", true)?)?;
        write(&script, one.as_bytes())?;
        let last = capture_snapshot(root, &scopes)?;
        remember_pushed(context, bridge, &scopes, &last)?;
        let edits_script = id == "kit";
        let has_script = edits_script || id == "main";
        let mut there = last;
        let bytes = SnapshotEntry::file(held("live-", studio, "o", id != "main")?);
        there.entries.insert(store.clone(), bytes);
        if edits_script {
            let text = SnapshotEntry::file(theirs.as_bytes().to_vec());
            there.entries.insert(script.clone(), text);
            write(&script, mine.as_bytes())?;
        } else if has_script {
            there.entries.remove(&script);
            there.entries.remove(script.parent().unwrap());
        }
        replace_capture(there);
        write(&store, &held("", files, "work", true)?)?;
        let mut args = fixture.push_args();
        (args.yes, args.replace_studio, args.only_named) = (true, false, true);
        args.target_settings_ids = vec![id.into()];
        if nth == 3 {
            args.target_properties = vec!["Value".into()];
        }
        args.changed_paths = vec![root.join(&store), root.join(&script)];
        if !has_script {
            let refused = push_targeted(context, bridge, args.clone());
            assert!(refused.unwrap_err().is::<NamesakesNotPlaced>(), "{id}");
        }
        let seen = committed_push(&fixture);
        let services = std::slice::from_ref(&fixture.service);
        let answer = push_project_delta(context, bridge, services, args, None)?;
        let plan = seen().with_context(|| format!("{id}: nothing was sent: {answer:?}"))?;
        let sent = sent.iter().map(|id| format!("ReplicatedStorage/{id}"));
        assert_eq!(plan.target_settings_ids, Vec::from_iter(sent), "{id}");
        assert!(plan.instance_deletes.is_empty(), "{id}");
        let recreated = plan.recreated_instances.values().flatten();
        let recreated = recreated.map(String::as_str).collect::<BTreeSet<_>>();
        assert_eq!(recreated, made.iter().copied().collect(), "{id}");
        assert_eq!(plan.changed_paths.contains(&script), has_script, "{id}");
        let last = synced_files(context, bridge)?;
        assert_eq!(
            named(&last.kept(&store).context("no store is kept")?)?,
            after
        );
        let note = answer.get("note").and_then(Value::as_str).unwrap_or("");
        assert_eq!(
            note.contains("this push replaced that"),
            !edits_script,
            "{note}"
        );
        let entry = answer["historyId"].as_str().context("no undo is kept")?;
        history::revert_sync(root, Path::new(&context.source), entry)?;
        assert_eq!(named(&fs::read(root.join(&store))?)?, undone, "{id}");
        if edits_script {
            assert_eq!(fs::read_to_string(root.join(&script))?, one);
        }
    }
    Ok(())
}

/// An instance that the files alone moved or renamed goes to its new place, and
/// nothing is made there beside the one Studio has.
#[test]
fn a_push_by_id_moves_what_the_files_moved() -> Result<()> {
    use crate::tests::support::{settings_document, settings_instance};
    let store = PathBuf::from("instances/ReplicatedStorage.renium");
    let held = |prefix: &str, holder: usize, name: &str, other: &str| {
        let id = |id: &str| format!("{prefix}{id}");
        let service = "ReplicatedStorage";
        let mut rows = vec![
            settings_instance("root", service, service, None),
            settings_instance(id("from"), "From", "Folder", Some(0)),
            settings_instance(id("to"), "To", "Folder", Some(0)),
            settings_instance(id("other"), "Other", "StringValue", Some(0)),
            settings_instance(id("door"), name, "Folder", Some(holder)),
            settings_instance(id("lock"), "Lock", "Folder", Some(4)),
        ];
        rows[3].properties.insert("Value".into(), json!(other));
        encode_settings_bytecode(&settings_document(rows))
    };
    let cases = [(2, "Door", ""), (1, "Gate", ""), (2, "Gate", "")];
    let edits = [(2, "Door", "Parent"), (1, "Gate", "Name")];
    for (holder, name, edited) in cases.into_iter().chain(edits) {
        let fixture = Fixture::new()?;
        let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
        let root = Path::new(&context.root);
        let scopes = [PathBuf::from("instances")];
        let write =
            |bytes: Vec<u8>| crate::system::files::atomic_write_file(&root.join(&store), &bytes);
        write(held("", 1, "Door", "o")?)?;
        let last = capture_snapshot(root, &scopes)?;
        remember_pushed(context, bridge, &scopes, &last)?;
        let mut there = last;
        let bytes = SnapshotEntry::file(held("live-", 1, "Door", "o")?);
        there.entries.insert(store.clone(), bytes);
        replace_capture(there);
        write(held("", holder, name, "work")?)?;
        let mut args = fixture.push_args();
        (args.yes, args.replace_studio) = (true, false);
        args.target_settings_ids = vec!["door".into()];
        args.changed_paths = vec![root.join(&store)];
        if !edited.is_empty() {
            // A command again that already gave the files what it gives.
            args.exact_target_ids = true;
            args.edited_values = vec![crate::editor::types::EditedValues {
                names: [edited.to_owned()].into(),
                ids: args.target_settings_ids.clone(),
            }];
        }
        let refused = push_targeted(context, bridge, args.clone());
        assert!(refused.unwrap_err().is::<NamesakesNotPlaced>());
        args.only_named = true;
        args.edited_values.clear();
        let sent = committed_push(&fixture);
        let services = std::slice::from_ref(&fixture.service);
        push_project_delta(context, bridge, services, args, None)?;
        let plan = sent().context("nothing was sent")?;
        assert_eq!(plan.target_settings_ids, ["ReplicatedStorage/door"]);
        assert!(
            plan.recreated_instances
                .values()
                .all(|made| made.is_empty())
        );
        assert!(plan.instance_deletes.is_empty());
        let last = synced_files(context, bridge)?.kept(&store);
        let last = decode_settings_bytecode(&last.context("no store is kept")?)?;
        let door = (last.instances.iter()).find(|row| row.settings_id == "door");
        let door = door.context("the instance stays")?;
        assert_eq!(
            (door.name.as_str(), door.parent_index),
            (name, Some(holder))
        );
        let other = last.instances.iter().find(|row| row.settings_id == "other");
        assert_eq!(other.context("it stays")?.properties["Value"], json!("o"));
    }
    Ok(())
}

/// `ps STORE -t PROPERTY` sends no script, also where the store has nothing else
/// to send, and `-u` no removal. The undo of either leaves what else the files
/// changed, also where Studio knows its instances by other ids.
#[test]
fn a_push_of_a_part_of_a_store_leaves_the_rest_and_so_does_its_undo() -> Result<()> {
    use crate::tests::support::{settings_document, settings_instance};
    let store = PathBuf::from("instances/ReplicatedStorage.renium");
    let script = PathBuf::from("src/ReplicatedStorage/Main.luau");
    let held = |prefix: &str, value: &str| {
        let service = "ReplicatedStorage";
        let id = |id: &str| format!("{prefix}{id}");
        let mut row = settings_instance(id("sent"), "Sent", "StringValue", Some(0));
        row.properties.insert("Value".into(), json!(value));
        row.attributes.insert("Other".into(), json!(value));
        let mut rows = vec![
            settings_instance("root", service, service, None),
            settings_instance(id("main"), "Main", "ModuleScript", Some(0)),
            row,
            settings_instance(id("gone"), "Gone", "Folder", Some(0)),
        ];
        rows.truncate(if value == "one" { 4 } else { 3 });
        encode_settings_bytecode(&settings_document(rows))
    };
    for upserts in [false, true] {
        let fixture = Fixture::new()?;
        let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
        let root = Path::new(&context.root);
        let write = |value: &str| {
            let bytes = held("", value)?;
            crate::system::files::atomic_write_file(&root.join(&store), &bytes)?;
            crate::system::files::atomic_write_file(&root.join(&script), value.as_bytes())
        };
        let scopes = [PathBuf::from("src"), PathBuf::from("instances")];
        write("one")?;
        let mut last = capture_snapshot(root, &scopes)?;
        remember_pushed(context, bridge, &scopes, &last)?;
        let there = SnapshotEntry::file(held("live-", "one")?);
        last.entries.insert(store.clone(), there);
        replace_capture(last);
        write("two")?;
        let mut args = fixture.push_args();
        (args.yes, args.replace_studio, args.upsert_instances_only) = (true, false, upserts);
        if !upserts {
            args.target_properties = vec!["Value".into()];
        }
        args.changed_paths = vec![root.join(&store)];
        let sent = committed_push(&fixture);
        let services = std::slice::from_ref(&fixture.service);
        let answer = push_project_delta(context, bridge, services, args, None)?;
        let sent = sent().context("nothing was sent")?;
        assert!(sent.changed_paths.contains(&store));
        assert_eq!(sent.changed_paths.contains(&script), upserts);
        assert!(sent.instance_deletes.is_empty());
        let entry = answer["historyId"].as_str().context("no undo is kept")?;
        history::revert_sync(root, Path::new(&context.source), entry)?;
        let left = decode_settings_bytecode(&fs::read(root.join(&store))?)?.instances;
        assert!(left.iter().all(|row| row.name != "Gone"));
        let row = left.iter().find(|row| row.settings_id == "sent");
        let row = row.context("the instance stays")?;
        let left = [&row.properties["Value"], &row.attributes["Other"]];
        let unsent = ["two", "one"][usize::from(upserts)];
        assert_eq!(left, ["one", unsent]);
        assert_eq!(fs::read_to_string(root.join(&script))?, unsent);
    }
    Ok(())
}

/// Studio opened again knows its instances by other ids and gives them empty
/// values that the files lack, so only the order kept tells which of the
/// same-named siblings is which.
#[test]
fn an_opened_place_has_its_siblings_in_the_order_kept() -> Result<()> {
    let fixture = Fixture::new()?;
    let _selection = bound_context::select_for_thread(&fixture.context);
    let paths = ["Workspace", "ReplicatedStorage"]
        .map(|service| PathBuf::from(format!("instances/{service}.renium")));
    let row = |id: &str, name: &str, class: &str, parent| {
        SettingsBytecodeInstance::new(id.into(), name.into(), class.into(), parent)
    };
    let link = |place: usize| json!({"_type": "Ref", "pathSegments": ["Workspace", "Item"], "pathOrdinals": [1, place]});
    let encode = |instances| {
        let version = SETTINGS_BINARY_VERSION;
        encode_settings_bytecode(&SettingsBytecode { version, instances }).unwrap()
    };
    let side = |items: &[usize], links: [usize; 2], opened: bool| {
        let mut workspace = vec![row("root", "Workspace", "Workspace", None)];
        for item in items {
            let id = if opened {
                format!("debug:1_{item}")
            } else {
                format!("item-{item}")
            };
            let mut model = row(&id, "Item", "Model", Some(0));
            (model.attributes).insert("Id".into(), json!(*item));
            if opened {
                let icon = json!({"_type": "Content", "value": ""});
                model.properties.insert("ExplorerIconContent".into(), icon);
            }
            let at = workspace.len();
            workspace.push(model);
            let mut main = row(&format!("{id}-main"), "Main", "Script", Some(at));
            (main.properties).insert(
                "Source".into(),
                json!(crate::settings::EXTERNAL_SOURCE_MARKER),
            );
            workspace.push(main);
        }
        let mut storage = vec![row("held", "ReplicatedStorage", "ReplicatedStorage", None)];
        for (number, place) in links.into_iter().enumerate() {
            let id = format!("link-{number}");
            let mut value = row(&id, &id, "ObjectValue", Some(0));
            value.properties.insert("Value".into(), link(place));
            storage.push(value);
        }
        let stores = paths
            .iter()
            .cloned()
            .zip([encode(workspace), encode(storage)]);
        let scripts = items.iter().enumerate().map(|(at, item)| {
            let folder = match at {
                0 => "Item".to_string(),
                _ => format!("Item_{}", at + 1),
            };
            let path = format!("src/Workspace/{folder}/Main.server.luau");
            (path.into(), format!("print({item})").into_bytes())
        });
        let files = stores.chain(scripts);
        let mut side = ProjectSnapshot {
            entries: files
                .map(|(path, bytes)| (path, SnapshotEntry::file(bytes)))
                .collect(),
        };
        for path in side.entries.keys().cloned().collect::<Vec<_>>() {
            for folder in path
                .ancestors()
                .skip(1)
                .filter(|path| path.iter().count() > 0)
            {
                side.entries.insert(folder.into(), SnapshotEntry::Directory);
            }
        }
        side
    };
    let ids = |side: &ProjectSnapshot| match &side.entries[&paths[0]] {
        SnapshotEntry::File(store) => (SettingsBytecode::decode_structure(store).unwrap())
            .instances
            .into_iter()
            .filter(|row| row.class_name == "Model")
            .map(|row| row.settings_id)
            .collect::<Vec<_>>(),
        _ => unreachable!(),
    };
    let state = Path::new(&fixture.context.root).join("pair.pull.rmp");
    let apart = studio_order::Apart {
        ids: ["item-1", "item-3", "item-2"].map(Into::into).into(),
        namesakes: true,
    };
    studio_order::keep_new_order(&state, vec![(paths[0].clone(), Some(apart))]).unwrap();
    let never = SyncedFiles {
        path: state.with_file_name("other.pull.rmp"),
        ..Default::default()
    };
    let synced = SyncedFiles {
        path: state,
        hashes: Arc::new(paths.clone().map(|path| (path, String::new())).into()),
        ..Default::default()
    };
    let files = side(&[1, 2, 3], [2, 3], false);
    for (held, links, stands) in [
        (vec![1, 3, 2], [3, 2], vec!["item-1", "item-3", "item-2"]),
        // Somebody put them back.
        (vec![1, 2, 3], [2, 3], Vec::new()),
        (vec![1, 3, 2, 4], [3, 2], vec!["item-1", "item-3", "item-2"]),
    ] {
        let mut studio = side(&held, links, true);
        // What they hold tells them too, where there was no sync.
        for synced in [&never, &synced] {
            studio = side(&held, links, true);
            studio_order::stores_in_kept_order(&files, &mut studio, synced)?;
            let known = ids(&studio)
                .into_iter()
                .filter(|id| id.starts_with("item-"));
            assert_eq!(known.collect::<Vec<_>>(), stands, "{held:?}");
        }
        let there = studio_order::stores_in_kept_order(&files, &mut studio, &synced)?;
        let mut standing = files.clone();
        studio_order::stand_as_studio(&mut standing, &files, &there).unwrap();
        if stands.is_empty() {
            assert!(standing == files);
            continue;
        }
        assert_eq!(ids(&standing), stands);
        let as_there = side(&[1, 3, 2], links, false);
        for path in as_there.entries.keys().filter(|path| **path != paths[0]) {
            let same = standing.entries.get(path) == as_there.entries.get(path)
                || *path == paths[1]
                    && settings_document(standing.entries.get(path)).unwrap()
                        == settings_document(as_there.entries.get(path)).unwrap();
            assert!(same, "{held:?} {}", path.display());
        }
        let [there_at, here] = [2, 3].map(|at| format!("src/Workspace/Item_{at}/Main.server.luau"));
        let conflict = Conflict::new(ConflictKind::Script, there_at.as_ref(), String::new());
        let mut conflicts = [conflict];
        let sides = [&standing, &files];
        studio_order::name_scripts_as_the_files(&mut conflicts, &there, sides)?;
        assert_eq!(conflicts[0].path, here);
    }
    // The files removed or renamed the second: what names it in Studio, where
    // it is the last, names it by the place it had.
    let was = side(&[1, 2, 3, 4], [1, 1], false);
    let renamed = |row: usize, links| {
        let mut files = side(&[1, 2, 3, 4], links, false);
        let mut store = settings_document(files.entries.get(&paths[0]))?.instances;
        store[row].name = "Other".into();
        let store = SnapshotEntry::file(encode(store));
        files.entries.insert(paths[0].clone(), store);
        anyhow::Ok(files)
    };
    let places = |side: &ProjectSnapshot| {
        let links = settings_document(side.entries.get(&paths[1]))?.instances;
        anyhow::Ok([1, 2].map(|row| links[row].properties["Value"]["pathOrdinals"].clone()))
    };
    let apart = studio_order::Apart {
        ids: ["item-1", "item-4", "item-3", "item-2"]
            .map(Into::into)
            .into(),
        namesakes: true,
    };
    studio_order::keep_new_order(&synced.path, vec![(paths[0].clone(), Some(apart))])?;
    let store = |side: &ProjectSnapshot| match &side.entries[&paths[0]] {
        SnapshotEntry::File(store) => store.clone(),
        _ => unreachable!(),
    };
    let digest = synced.keep(&paths[0], store(&was))?;
    let synced = SyncedFiles {
        hashes: Arc::new(PathMap::from([(paths[0].clone(), digest)])),
        ..synced
    };
    let align = |[was, files]: [&ProjectSnapshot; 2],
                 studio: &mut ProjectSnapshot,
                 synced: &SyncedFiles| {
        let held = |path: &Path| (*path == paths[0]).then(|| store(was));
        let known = (|_: &Path| true, held);
        let known = studio_order::ids_in_kept_order(files, studio, synced, known)?;
        let kept = |path: &Path| known.get(path).cloned();
        let named = (|_: &Path| true, &BTreeMap::new());
        studio_order::aligned_as_the_files(files, studio, kept, held, named, &BTreeMap::new())
    };
    for (what, files) in [
        ("removed", side(&[1, 3, 4], [1, 1], false)),
        ("renamed", renamed(3, [1, 1])?),
    ] {
        let studio = side(&[1, 4, 3, 2], [4, 3], true);
        // Without a sync, what they hold tells them from those of before.
        for synced in [&never, &synced] {
            let mut studio = studio.clone();
            align([&was, &files], &mut studio, synced)?;
            assert_eq!(places(&studio)?, [json!([1, 2]), json!([1, 2])], "{what}");
        }
    }
    // Without scripts only a reference to one of them is named otherwise, also
    // where the store keeps the name apart for its length.
    for (name, links, refers) in [
        ("Item".into(), [1, 1], false),
        ("Item".into(), [4, 3], true),
        ("Item".repeat(100), [4, 3], true),
    ] {
        let mut sides = [
            side(&[1, 2, 3, 4], [1, 1], false),
            side(&[1, 3, 4], [1, 1], false),
            side(&[1, 4, 3, 2], links, true),
        ];
        for side in &mut sides {
            (side.entries).retain(|path, _| !path.starts_with("src"));
            for path in &paths {
                let mut rows = settings_document(side.entries.get(path))?.instances;
                rows.retain(|row| row.class_name != "Script");
                for row in &mut rows {
                    if row.name == "Item" {
                        row.name.clone_from(&name);
                    }
                    if let Some(link) = row.properties.get_mut("Value") {
                        link["pathSegments"][1] = json!(name);
                    }
                }
                (side.entries).insert(path.clone(), SnapshotEntry::file(encode(rows)));
            }
        }
        let [was, files, mut studio] = sides;
        let named = align([&was, &files], &mut studio, &never)?.1;
        assert_eq!(named.is_some(), refers, "{name}");
        let place = if refers { 2 } else { 1 };
        assert_eq!(places(&studio)?, [json!([1, place]), json!([1, place])]);
    }
    // The files renamed the last, which Studio has before the others.
    let files = renamed(7, [2, 3])?;
    let mut studio = side(&[1, 4, 3, 2], [4, 3], true);
    let there = studio_order::stores_in_kept_order(&files, &mut studio, &synced)?;
    let mut standing = files.clone();
    studio_order::stand_as_studio(&mut standing, &files, &there)?;
    assert_eq!(places(&standing)?, [json!([1, 3]), json!([1, 2])]);
    Ok(())
}

/// A push that leaves the store of the siblings out goes by the order Studio
/// was last known to have them in.
#[test]
fn a_push_of_one_service_refers_to_same_named_siblings_of_another() -> Result<()> {
    let fixture = Fixture::new()?;
    let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
    let root = Path::new(&context.root);
    fixture.tracker.lock().unwrap().edits = (sync_services().into_iter())
        .map(|service| (service, json!(0)))
        .collect();
    let row = |id: &str, name: &str, class: &str, parent| {
        SettingsBytecodeInstance::new(id.into(), name.into(), class.into(), parent)
    };
    let encode = |instances| {
        let version = SETTINGS_BINARY_VERSION;
        encode_settings_bytecode(&SettingsBytecode { version, instances })
    };
    let store = Path::new("instances/ReplicatedStorage.renium");
    let link_to = |place: usize| {
        let mut link = row("link", "Link", "ObjectValue", Some(0));
        let twin = json!({"_type": "Ref", "pathSegments": ["ServerStorage", "Twin"], "pathOrdinals": [1, place]});
        link.properties.insert("Value".into(), twin);
        let service = "ReplicatedStorage";
        encode(vec![row("root", service, service, None), link])
    };
    let write = |path: &Path, bytes: Vec<u8>| {
        crate::system::files::atomic_write_file(&root.join(path), &bytes)
    };
    write(store, link_to(2)?)?;
    let twins = Path::new("instances/ServerStorage.renium");
    let twin = |id: &str| row(id, "Twin", "Folder", Some(0));
    let mut rows = vec![row("held", "ServerStorage", "ServerStorage", None)];
    rows.extend(["first", "second", "third"].map(twin));
    write(twins, encode(rows)?)?;
    let scopes = [PathBuf::from("src"), PathBuf::from("instances")];
    let files = capture_snapshot(root, &scopes)?;
    remember_pushed(context, bridge, &scopes, &files)?;
    let apart = studio_order::Apart {
        ids: ["first", "third", "second"].map(Into::into).into(),
        namesakes: true,
    };
    let state = pair_state(context, bridge)?.state;
    studio_order::keep_new_order(&state, vec![(twins.into(), Some(apart))])?;
    let mut studio = files;
    studio.entries.remove(twins);
    (studio.entries).insert(store.into(), SnapshotEntry::file(link_to(3)?));
    let mut args = fixture.push_args();
    args.replace_studio = false;
    let sent = Arc::new(Mutex::new(Vec::new()));
    let push = || {
        replace_capture(studio.clone());
        let seen = Arc::clone(&sent);
        MUTATION.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |_, input| {
                let mut changes = EditorChangeSet::default();
                let link = crate::editor::types::EditorPropertyChange {
                    properties: Map::from_iter([("Value".into(), json!({"_type": "Ref", "pathSegments": ["ServerStorage", "Twin"], "pathOrdinals": [1, 3]}))]),
                    ..Default::default()
                };
                changes.property_changes.push(link);
                studio_order::name_in_order(&mut changes, &input.plan.order);
                let link = &changes.property_changes[0].properties["Value"];
                seen.lock().unwrap().push(link["pathOrdinals"].clone());
                Ok(StagedPushResult {
                    read: HashSet::new(),
                    generated: ProjectSnapshot::default(),
                    summary: summary(true),
                })
            }));
        });
        let services = std::slice::from_ref(&fixture.service);
        push_project_replacement(context, bridge, services, args.clone())
    };
    let answer = Value::Object(push()?);
    assert_eq!(answer["ok"], true, "{answer}");
    assert!(
        sent.lock().unwrap().is_empty(),
        "nothing was edited: {answer}"
    );
    write(store, link_to(3)?)?;
    let answer = push()?;
    assert_eq!(*sent.lock().unwrap(), [json!([1, 2])], "{answer:?}");
    // A push of the siblings alone renames the second: the link, which it
    // leaves, names the third by its new place then, as it does in Studio.
    remember_pushed(context, bridge, &scopes, &capture_snapshot(root, &scopes)?)?;
    let mut rows = settings_document(capture_snapshot(root, &scopes)?.entries.get(twins))?;
    rows.instances[2].name = "Second".into();
    write(twins, encode(rows.instances)?)?;
    write(store, link_to(2)?)?;
    let files = capture_snapshot(root, &scopes)?;
    remember_pushed(context, bridge, &[twins.into()], &files)?;
    let held = synced_files(context, bridge)?.kept(store).unwrap();
    let link = &decode_settings_bytecode(&held)?.instances[1].properties["Value"];
    assert_eq!(link["pathOrdinals"], json!([1, 2]));
    Ok(())
}

/// The files of same-named scripts count by place, in Studio in another order.
#[test]
fn a_push_tells_same_named_scripts_apart_where_studio_has_another_order() -> Result<()> {
    for (synced, edited, sent) in [
        (&[1, 2, 3][..], &[1, 3][..], &[[1, 3]][..]),
        (&[1, 2, 3], &[1, 2], &[[1, 2]]),
        (&[1, 3, 2], &[1, 2, 3], &[]),
    ] {
        // What is held of Studio names them as the files had them, and what is
        // captured as Studio has them.
        let [captured, held] =
            [false, true].map(|held| tells_scripts_apart(held, [synced, edited], sent));
        assert_eq!(held?, captured?, "{synced:?} {edited:?}");
    }
    Ok(())
}

fn tells_scripts_apart(
    held: bool,
    [synced, edited]: [&[usize]; 2],
    sent: &[[usize; 2]],
) -> Result<Vec<PathBuf>> {
    let fixture = Fixture::new()?;
    let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
    let root = Path::new(&context.root);
    let store = Path::new("instances/ReplicatedStorage.renium");
    let file = |place: usize| {
        let name = ["Twin.luau", "Twin_2.luau", "Twin_3.luau"][place];
        Path::new("src/ReplicatedStorage").join(name)
    };
    let side = |twins: &[usize]| -> Result<ProjectSnapshot> {
        let service = "ReplicatedStorage".to_string();
        let root = SettingsBytecodeInstance::new("root".into(), service.clone(), service, None);
        let mut store_of = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: vec![root],
        };
        let mut side = ProjectSnapshot::default();
        for (place, twin) in twins.iter().enumerate() {
            let (id, name) = (format!("twin-{twin}"), "Twin".to_string());
            let mut row = SettingsBytecodeInstance::new(id, name, "ModuleScript".into(), Some(0));
            let marker = crate::settings::EXTERNAL_SOURCE_MARKER;
            row.properties.insert("Source".into(), json!(marker));
            row.attributes.insert("Id".into(), json!(twin));
            store_of.instances.push(row);
            let text = SnapshotEntry::file(format!("return {twin}").into_bytes());
            side.entries.insert(file(place), text);
        }
        let store_of = SnapshotEntry::file(encode_settings_bytecode(&store_of)?);
        side.entries.insert(store.into(), store_of);
        Ok(side)
    };
    let every = HashSet::from([file(0), file(1), file(2), store.to_path_buf()]);
    let scopes = [PathBuf::from("src"), PathBuf::from("instances")];
    fixture.tracker.lock().unwrap().edits = (sync_services().into_iter())
        .map(|service| (service, json!(0)))
        .collect();
    apply_snapshot_paths(root, &every, &side(synced)?)?;
    let files = capture_snapshot(root, &scopes)?;
    remember_pushed(context, bridge, &scopes, &files)?;
    let mut studio = files;
    studio.entries.extend(side(&[1, 3, 2])?.entries);
    let mut args = fixture.push_args();
    args.replace_studio = false;
    let deleted = Arc::new(Mutex::new((Vec::new(), Vec::new())));
    let push = || {
        replace_capture(studio.clone());
        let seen = Arc::clone(&deleted);
        MUTATION.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |_, input| {
                let deletes = input.plan.instance_deletes.iter();
                let places = (deletes.flat_map(|change| &change.instances))
                    .map(|instance| instance.path_ordinals.clone());
                let mut changed = input.plan.changed_paths.clone();
                changed.sort();
                *seen.lock().unwrap() = (places.collect(), changed);
                Ok(StagedPushResult {
                    read: HashSet::new(),
                    generated: ProjectSnapshot::default(),
                    summary: summary(true),
                })
            }));
        });
        let services = match held {
            true => sync_services(),
            false => vec![fixture.service.clone()],
        };
        push_project_replacement(context, bridge, &services, args.clone())
    };
    assert_eq!(Value::Object(push()?), json!({ "ok": true }));
    let captures = capture_requests();
    // The last sync's copy of it is a link.
    fs::remove_file(root.join(store))?;
    apply_snapshot_paths(root, &every, &side(edited)?)?;
    let answer = push()?;
    let case = format!("held {held} {synced:?} {edited:?}: {answer:?}");
    let (places, changed) = std::mem::take(&mut *deleted.lock().unwrap());
    assert_eq!(places, sent, "{case}");
    assert_eq!(answer.get("note"), None, "{case}");
    assert_eq!(capture_requests() == captures, held, "{case}");
    if let Some(id) = answer.get("historyId").and_then(Value::as_str) {
        history::revert_sync(root, Path::new("src"), id)?;
        let undone = capture_snapshot(root, &scopes)?;
        for (path, before) in side(synced)?.entries {
            let now = undone.entries.get(&path);
            assert!(now == Some(&before), "{case}: {}", path.display());
        }
    }
    Ok(changed)
}

/// A push that names other files than the one of a conflict leaves only that
/// one as it is; one that names its service sends nothing.
fn sends_the_rest(
    fixture: &Fixture,
    mut args: PushEditorChangesArgs,
    studio: &ProjectSnapshot,
    sent: impl Fn() -> Option<(Vec<PathBuf>, Vec<String>)>,
    conflict: &str,
) -> Result<()> {
    let (context, services) = (&fixture.context, std::slice::from_ref(&fixture.service));
    let bridge = fixture.bridge.as_ref().unwrap();
    let mut push = |named: &[String]| {
        args.services = named.to_vec();
        replace_capture(studio.clone());
        push_project_delta(context, bridge, services, args.clone(), None)
    };
    let answer = push(&[])?;
    let in_its_text = conflict.ends_with("changed on both sides");
    let refused = answer.get("ok").is_some_and(|ok| *ok == false);
    assert_eq!(refused, !in_its_text, "{conflict}: {answer:?}");
    if in_its_text {
        let [mine, shared] = ["Mine", "Shared"]
            .map(|name| PathBuf::from(format!("src/ReplicatedStorage/{name}.luau")));
        let (paths, _) = sent().unwrap();
        assert!(
            paths.contains(&mine) && !paths.contains(&shared),
            "{paths:?}"
        );
        let note = answer["note"].as_str().unwrap();
        let undecided = "Both sides changed src/ReplicatedStorage/Shared.luau since";
        assert!(note.starts_with(undecided), "{note}");
    }
    assert_eq!(push(services)?["ok"], false, "{conflict}");
    assert!(sent().is_none(), "{conflict}");
    Ok(())
}

/// A push that left Studio's own changes of `studio` alone has nothing to look
/// at again: not with the same files, nor where only another service changed.
fn leaves_the_same_alone_again(
    fixture: &Fixture,
    mut args: PushEditorChangesArgs,
    studio: ProjectSnapshot,
) -> Result<()> {
    let (context, services) = (&fixture.context, &*sync_services());
    let bridge = fixture.bridge.as_ref().unwrap();
    args.yes = true;
    fixture.tracker.lock().unwrap().edits = (sync_services()
        .into_iter()
        .map(|service| (service, json!(0))))
    .collect();
    let root = Path::new(&context.root);
    let files = capture_snapshot(root, &["src".into(), "instances".into()])?;
    // Studio takes them back, and has them once more.
    for (edit, studio) in [studio.clone(), files, studio].into_iter().enumerate() {
        let has_own = edit != 1;
        replace_capture(studio);
        {
            let mut tracker = fixture.tracker.lock().unwrap();
            tracker.changed_since_commit = !has_own;
            tracker.scope = Some(vec!["ReplicatedStorage"]);
        }
        let again = push_project_replacement(context, bridge, services, args.clone())?;
        let note = again.get("note").and_then(Value::as_str).unwrap_or("");
        assert_eq!(
            note.starts_with("Studio has changes of its own"),
            has_own,
            "{edit}: {again:?}"
        );
        assert_eq!(again.contains_key("nothingSent"), has_own, "{again:?}");
    }
    let mut held = take_verified_full_push(context, bridge, services, &args)?.unwrap();
    assert!(held.files_unchanged, "the same files again");
    let paths = held.cached.paths.clone();
    let over_studio = |project: &ProjectSnapshot| snapshot_matches_disk(root, &paths, project);
    assert!(!held.cached.says_nothing_new(true, over_studio)?);
    let mut files = capture_snapshot(root, &held.cached.paths)?;
    for (path, stands) in [
        ("src/Workspace/Other.luau", true),
        ("src/ReplicatedStorage/Other.luau", false),
    ] {
        let script = SnapshotEntry::file(b"return 2");
        files.entries.insert(path.into(), script);
        let sides = (&files, &held.cached.project);
        let taken = held.cached.left.taken_into(context, sides)?;
        assert_eq!(taken.is_some(), stands, "{path}");
    }
    Ok(())
}

#[test]
fn staged_push_keeps_undo_only_if_the_mutation_may_have_started() -> Result<()> {
    for result in ["held", "skipped", "preflight", "unknown outcome"] {
        let fixture = Fixture::new()?;
        MUTATION.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |_, args| {
                if result == "held" {
                    return Ok(StagedPushResult {
                        read: HashSet::new(),
                        generated: ProjectSnapshot::default(),
                        summary: Map::from_iter([("heldForReview".into(), json!(true))]),
                    });
                }
                if result == "skipped" {
                    return Err(SkippedPushReview.into());
                }
                if result == "unknown outcome" {
                    args.args
                        .mutation_started
                        .as_ref()
                        .unwrap()
                        .store(true, std::sync::atomic::Ordering::Release);
                }
                bail!("{result}")
            }));
        });
        let response = fixture.run();
        if result == "held" {
            assert_eq!(response?["heldForReview"], true);
        } else {
            assert!(response.is_err());
        }
        let directory = Path::new(&fixture.context.root).join(".renium/editor-history/sync");
        assert_eq!(
            fs::read_dir(directory)?.count(),
            usize::from(result == "unknown outcome"),
            "{result}"
        );
    }
    Ok(())
}

#[test]
fn a_new_library_takes_the_place_of_what_studio_has_there_alone() -> Result<()> {
    let mut checks = Cases::default();
    for case in 0..16 {
        checks.add(move |_| {
            let [is_twin, stood, has_more, is_file] = [0, 1, 2, 3].map(|bit| case >> bit & 1 == 1);
            let pair = RojoPair::new(RojoPair::SHAPES[0])?;
            let write = |file: &str, text: &str| {
                fs::create_dir_all(pair.file(file).parent().unwrap())?;
                fs::write(pair.file(file), text)
            };
            write("A.luau", "return 1")?;
            let mut held = vec![("A", "ModuleScript", None)];
            if is_twin {
                write(
                    "Twin/default.project.json",
                    r#"{"name":"Twin","tree":{"$path":"lib"}}"#,
                )?;
                write("Twin/lib/init.luau", "return 2")?;
                write("Twin/lib/In.luau", "return 1")?;
                write("Twin.luau", "return 1")?;
                held.extend(
                    ["Twin/init", "Twin/In", "Twin"].map(|name| (name, "ModuleScript", None)),
                );
            }
            if stood {
                fs::create_dir(pair.file("Lib"))?;
                held.push(("Lib", "Folder", None));
            }
            pair.push([&held; 2], false)?;
            let source = if is_file { "main.luau" } else { "lib" };
            let project = format!(r#"{{"name":"Lib","tree":{{"$path":"{source}"}}}}"#);
            write("Lib/default.project.json", &project)?;
            write(
                if is_file {
                    "Lib/main.luau"
                } else {
                    "Lib/lib/init.luau"
                },
                "return 1",
            )?;
            if has_more {
                write("Lib/README.md", "x")?;
            }
            let mut after = held.clone();
            after.retain(|(name, ..)| *name != "Lib");
            after.push(("Lib", "ModuleScript", None));
            let (sent, _) = pair.push([&held, &after], false)?;
            let sent = sent
                .iter()
                .filter(|row| row.contains("Lib"))
                .collect::<Vec<_>>();
            let rows = match stood {
                true if is_file && !is_twin => &["deleteInstances Lib", "upsertInstances Lib"][..],
                true => &["upsertInstances Lib for a Folder"],
                false => &["upsertInstances Lib"],
            };
            assert_eq!(sent, rows, "{is_twin} {stood} {has_more} {is_file}");
            Ok(())
        });
    }
    checks.run()
}

#[test]
fn a_pull_leaves_new_scripts_where_studio_has_folders() -> Result<()> {
    const LIB: &str = r#"{"name":"Lib","tree":{"$path":"lib"}}"#;
    const ONE: &str = r#"{"name":"One","tree":{"$path":"main.luau"}}"#;
    for live in [false, true] {
        let pair = RojoPair::new(RojoPair::SHAPES[0])?;
        fs::write(pair.file("A.luau"), "return 1")?;
        let held = [("A", "ModuleScript", None)];
        pair.push([&held; 2], false)?;
        let new = [
            ("Lib/default.project.json", LIB),
            ("Lib/lib/init.luau", "return 'mine'"),
            ("One/default.project.json", ONE),
            ("One/main.luau", "return 'mine'"),
            ("Init/init.luau", "return 'mine'"),
        ];
        for (file, text) in new {
            fs::create_dir_all(pair.file(file).parent().unwrap())?;
            fs::write(pair.file(file), text)?;
        }
        let folders = ["Lib", "One", "Init"].map(|name| (name, "Folder", None));
        let held = [&[("A", "ModuleScript", Some(1))], &folders[..]].concat();
        pair.pull(&held, live)?;
        for (file, text) in new {
            assert_eq!(fs::read_to_string(pair.file(file))?, text, "{file} {live}");
        }
        let store = Path::new(&pair.fixture.context.root);
        let store = store.join("instances/ReplicatedStorage/Shared.renium");
        let rows = SettingsBytecode::read_file(&store)?.instances;
        assert!(
            rows.iter().any(|row| row.attributes.contains_key("N")),
            "{live}"
        );
    }
    Ok(())
}

#[test]
fn a_deleted_library_is_not_made_again() -> Result<()> {
    let held = ["One/init", "One/Data", "Two/init", "Two/Data"];
    let held = held.map(|script| (script, "ModuleScript", None));
    for edited in [false, true] {
        let pair = RojoPair::new(RojoPair::SHAPES[0])?;
        for name in ["One", "Two"] {
            let library = pair.file(name);
            fs::create_dir_all(library.join("lib"))?;
            let project = json!({ "name": name, "tree": { "$path": "lib" } });
            fs::write(library.join("default.project.json"), project.to_string())?;
            fs::write(library.join("lib/init.luau"), "return 1")?;
            fs::write(library.join("lib/Data.json"), "1")?;
        }
        pair.push([&[], &held], false)?;
        for name in ["One", "Two"] {
            crate::system::files::retry_denied(|| fs::remove_dir_all(pair.file(name)))?;
        }
        let (mut sent, _) = pair.push([&held, &held], edited)?;
        sent.sort();
        assert_eq!(
            sent,
            ["deleteInstances One", "deleteInstances Two"],
            "{edited}"
        );
    }
    Ok(())
}

/// What a filter names stays as the files have it, also where Studio opened the
/// place again and has numbers of its own for all of it.
#[test]
fn a_filter_holds_where_studio_numbers_its_instances_anew() -> Result<()> {
    use crate::tests::support::{settings_document, settings_instance};

    let rows = |number: &str, value: f64, guarded: Option<&str>| {
        let id = |at: usize| format!("{number}:{at}");
        let service = "ReplicatedStorage";
        let mut rows = vec![
            settings_instance(service, service, service, None),
            settings_instance(id(1), "Props", "Folder", Some(0)),
            settings_instance(id(2), "Crate", "Part", Some(1)),
            settings_instance(id(3), "Crate", "Part", Some(1)),
            settings_instance(id(4), "Sign", "Folder", Some(1)),
        ];
        rows[3]
            .properties
            .insert("Transparency".into(), json!(value));
        rows[3].attributes.insert("Held".into(), json!(value));
        if let Some(number) = guarded {
            let mut row = settings_instance(format!("{number}:5"), "Guarded", "Part", Some(1));
            row.properties.insert("Tags".into(), json!(["StudioOnly"]));
            row.properties.insert("Reflectance".into(), json!(value));
            rows.push(row);
        }
        settings_document(rows)
    };
    let mut wrong = Vec::new();
    for (filter, mapped) in [
        (json!({ "tag": "StudioOnly" }), false),
        (json!({ "tag": "StudioOnly" }), true),
        (json!({ "name": "Guarded" }), true),
    ] {
        for guarded in [None, Some("debug"), Some("editor")] {
            let mut fixture = Fixture::new()?;
            fixture.context.experience.clone_from(&fixture.context.root);
            CAPTURES.with(|slot| slot.borrow_mut().clear());
            let root = PathBuf::from(&fixture.context.root);
            let filters = [
                filter.clone(),
                json!({ "property": "Transparency" }),
                json!({ "attribute": "Held" }),
            ];
            let mut project = json!({ "schemaVersion": 1, "filters": filters });
            if mapped {
                let folder = json!({ "source": "lib", "target": "ServerStorage.Lib" });
                project["mounts"] = json!([folder]);
                fs::create_dir_all(root.join("lib"))?;
                fs::write(root.join("lib/Main.luau"), "return 1\n")?;
            }
            fs::write(root.join("renium.project.jsonc"), project.to_string())?;
            let store = root.join("instances/ReplicatedStorage.renium");
            rows("editor", 0.5, guarded).write_file(&store)?;
            let studio = Arc::new(Mutex::new(SettingsBytecode::default()));
            let given = Arc::clone(&studio);
            crate::snapshot::export::STUDIO_EXPORT.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move |services, stage| {
                    for name in services {
                        let captured = stage.import_project_root.join(name);
                        fs::create_dir_all(&captured)?;
                        let given = given.lock().unwrap();
                        given.write_file(&service_settings_path(&captured))?;
                    }
                    Ok(())
                }));
            });
            let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
            let services = json!({ "services": ["ReplicatedStorage"] });
            let told = |document: &SettingsBytecode| {
                let rows = document.instances.iter().map(|row| {
                    format!(
                        "{} {} {:?} {:?} {:?}",
                        row.settings_id, row.name, row.parent_index, row.properties, row.attributes
                    )
                });
                let mut rows = rows.collect::<Vec<_>>();
                rows.sort_unstable();
                rows
            };
            // The second time the place was closed in between, and what filters
            // name changed beside a new folder.
            for (number, value) in [("debug", 0.25), ("again", 0.75)] {
                let mut wanted = rows("editor", 0.5, guarded);
                let mut there = rows(number, value, Some(number));
                if number == "again" {
                    for (document, id) in [(&mut there, "again:6"), (&mut wanted, "again:6")] {
                        let new = settings_instance(id, "New", "Folder", Some(1));
                        document.instances.push(new);
                    }
                }
                *studio.lock().unwrap() = there;
                let pull = crate::automation::runtime::pull_into_files;
                let error = pull(context, &services, bridge, false).err();
                let held = told(&SettingsBytecode::read_file(&store)?);
                if held != told(&wanted) || error.is_some() {
                    let error = error.map(|error| format!("{error:#}"));
                    let held = held.join("\n");
                    wrong.push(format!(
                        "{filter} {mapped} {guarded:?} {number}: {error:?}\n{held}"
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}
