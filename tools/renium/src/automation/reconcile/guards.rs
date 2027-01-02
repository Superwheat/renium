use super::*;

pub(crate) fn pin_edit_runtime(context: &BoundContext, bridge: &BridgeServer) -> Result<()> {
    let runtime_id = context
        .runtime_id
        .as_deref()
        .context("Live Sync context has no edit-mode Studio runtime")?;
    bridge.clear_runtime_pins();
    bridge.pin_runtime(BridgeTarget::Edit, runtime_id);
    Ok(())
}

pub(crate) fn studio_change_guard_from_state(
    context: &BoundContext,
    state: &Value,
) -> Result<StudioChangeGuard> {
    let runtime_id = context
        .runtime_id
        .as_deref()
        .context("Studio context has no edit-mode runtime")?;
    let state_runtime_id = state["runtimeId"]
        .as_str()
        .context("Studio change state did not include its runtime")?;
    if state_runtime_id != runtime_id {
        bail!("Studio change state came from a different runtime");
    }
    let service_generations = state["serviceGenerations"]
        .as_object()
        .context("Studio change state did not include service generations")?
        .iter()
        .map(|(service, generation)| {
            generation
                .as_u64()
                .map(|generation| (service.clone(), generation))
                .with_context(|| format!("Studio generation for {service} is invalid"))
        })
        .collect::<Result<BTreeMap<_, _>>>()?;
    Ok(StudioChangeGuard {
        runtime_id: state_runtime_id.to_string(),
        change_seq: state["seq"]
            .as_u64()
            .context("Studio change state did not include its sequence")?,
        tracking_guard_id: None,
        service_generations,
    })
}

pub(crate) fn read_studio_change_state(
    context: &BoundContext,
    bridge: &BridgeServer,
) -> Result<Value> {
    let runtime_id = context
        .runtime_id
        .as_deref()
        .context("Studio context has no edit-mode runtime")?;
    pin_edit_runtime(context, bridge)?;
    let state = bridge.call_for_runtime_with_timeout(
        "getStudioChangeState",
        json!({ "start": false, "includeGenerations": true }),
        BridgeTarget::Edit,
        runtime_id,
        Some(Duration::from_secs(10)),
    )?;
    ensure_plugin_api_ok(&state)?;
    Ok(state)
}

pub(crate) fn current_studio_checkpoint(
    context: &BoundContext,
    bridge: &BridgeServer,
) -> Option<StudioCheckpoint> {
    match read_studio_change_state(context, bridge) {
        Ok(state) => {
            let checkpoint = StudioCheckpoint::from_state(context, &state);
            if checkpoint.is_none() {
                log_global(
                    5,
                    format_args!(
                        "[renium] Studio checkpoint state rejected: tracking={:?} tracked={:?} dirty={} full={} runtime={:?} version={:?} seq={:?} generations={}",
                        state["tracking"].as_bool(),
                        state["trackedServices"].as_u64(),
                        state["dirtyServices"].as_array().map_or(0, Vec::len),
                        state["fullSyncServices"].as_array().map_or(0, Vec::len),
                        state["runtimeId"].as_str(),
                        state["changeTrackerVersion"].as_u64(),
                        state["seq"].as_u64(),
                        checkpoint_generations(&state).map_or(0, Map::len),
                    ),
                );
            }
            checkpoint
        }
        Err(error) => {
            log_global(
                5,
                format_args!("[renium] Studio checkpoint unavailable: {error:#}"),
            );
            None
        }
    }
}

pub(crate) fn reconciled_studio_checkpoint(
    context: &BoundContext,
    bridge: &BridgeServer,
    initial_state: &Value,
    guard: &StudioChangeGuard,
) -> Option<StudioCheckpoint> {
    let services = initial_state["dirtyServices"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect::<Vec<_>>();
    if services.is_empty() {
        return current_studio_checkpoint(context, bridge);
    }
    match acknowledge_pulled_changes(bridge, &services, guard.change_seq, &guard.runtime_id) {
        Ok(state) => StudioCheckpoint::from_state(context, &state),
        Err(error) => {
            log_global(
                5,
                format_args!("[renium] reconciled Studio acknowledgment failed: {error:#}"),
            );
            None
        }
    }
}

pub(crate) struct StudioTrackingGuardRelease<'a> {
    pub(crate) bridge: &'a BridgeServer,
    pub(crate) runtime_id: String,
    pub(crate) guard_id: Option<String>,
    pub(crate) proof: Option<Value>,
    pub(crate) retained_proof: Option<Value>,
    pub(crate) retained_proof_local: bool,
    /// The held proof the lease verified, to be continued by the new one.
    pub(crate) continues: Option<Value>,
    /// No tracked change reached Studio between the lease and its release.
    pub(crate) studio_unchanged: bool,
    /// The new proof stands on the observation of `continues`, with the same
    /// untracked state (Terrain voxels, open script buffers).
    pub(crate) proof_continues: bool,
}

impl<'a> StudioTrackingGuardRelease<'a> {
    pub(crate) fn new(
        bridge: &'a BridgeServer,
        runtime_id: &str,
        guard_id: Option<String>,
    ) -> Self {
        Self {
            bridge,
            runtime_id: runtime_id.to_string(),
            guard_id,
            proof: None,
            retained_proof: None,
            retained_proof_local: false,
            continues: None,
            studio_unchanged: false,
            proof_continues: false,
        }
    }

    /// What asks Studio to end the lease beside what `request` asks of it.
    pub(crate) fn request(&self, mut request: Value) -> Value {
        if request.get("services").is_none() {
            request["services"] = json!(sync_services());
        }
        request["start"] = json!(false);
        request["includeGenerations"] = json!(true);
        request["releaseTrackingGuardId"] = json!(self.guard_id);
        request["continuesPushProof"] = json!(self.continues);
        request["retainSeconds"] = json!(BASELINE_IDLE.as_secs());
        request
    }

    pub(crate) fn finish(&mut self) -> Result<()> {
        let Some(guard_id) = self.guard_id.as_ref() else {
            return Ok(());
        };
        let result = self.bridge.call_for_runtime_with_timeout(
            "getStudioChangeState",
            json!({
                "start": false,
                "releaseTrackingGuardId": guard_id,
            }),
            BridgeTarget::Edit,
            &self.runtime_id,
            Some(Duration::from_secs(10)),
        )?;
        ensure_plugin_api_ok(&result)?;
        self.guard_id = None;
        Ok(())
    }
}

impl Drop for StudioTrackingGuardRelease<'_> {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

/// What tells Studio that the files have its changes of `services` up to `guard`.
pub(crate) fn acknowledgment(services: &[String], guard: &StudioChangeGuard) -> Value {
    json!({"services": services, "ackSeq": guard.change_seq, "runtimeId": guard.runtime_id})
}

pub(crate) fn acknowledge_verified_push(
    bridge: &BridgeServer,
    services: &[String],
    guard: &StudioChangeGuard,
    tracking_release: &mut StudioTrackingGuardRelease<'_>,
) -> Result<()> {
    release_tracking_lease(
        bridge,
        guard,
        tracking_release,
        acknowledgment(services, guard),
    )
}

/// Ends a tracking lease and has Studio keep the proof `release` names while
/// it still holds. `request` adds what else the call does (an acknowledgment).
pub(crate) fn release_tracking_lease(
    bridge: &BridgeServer,
    guard: &StudioChangeGuard,
    release: &mut StudioTrackingGuardRelease<'_>,
    request: Value,
) -> Result<()> {
    let mut request = release.request(request);
    request["retainPushProof"] = json!(release.proof);
    let result = studio_change_state(bridge, &guard.runtime_id, request)?;
    apply_release_tracking_result(guard, release, &result);
    Ok(())
}

/// What Studio answers to `request` about its changes since a proof or a
/// lease. Where its Terrain has voxels, the native observer is attached to the
/// relay the answer offers: with it Studio does not hash an unchanged Terrain
/// again for every proof.
pub(crate) fn studio_change_state(
    bridge: &BridgeServer,
    runtime_id: &str,
    mut request: Value,
) -> Result<Value> {
    request["attachTerrainRelay"] = json!(true);
    let state = bridge.call_for_runtime_with_timeout(
        "getStudioChangeState",
        request,
        BridgeTarget::Edit,
        runtime_id,
        Some(Duration::from_secs(10)),
    )?;
    ensure_plugin_api_ok(&state)?;
    observe_offered_terrain(bridge, runtime_id, &state);
    Ok(state)
}

/// The same after `steps`, with what Studio answers to these: in one request
/// where they fit in one.
pub(crate) fn studio_change_state_after(
    bridge: &BridgeServer,
    runtime_id: &str,
    mut steps: Vec<(&'static str, Value)>,
    mut request: Value,
) -> Result<(Vec<Value>, Value)> {
    request["attachTerrainRelay"] = json!(true);
    steps.push(("getStudioChangeState", request));
    let count = steps.len();
    let mut answers = bridge.finish_in_turn(steps, None, Some(runtime_id))?;
    anyhow::ensure!(answers.len() == count, "Studio left a request unanswered");
    let state = answers.pop().unwrap_or_default();
    ensure_plugin_api_ok(&state)?;
    observe_offered_terrain(bridge, runtime_id, &state);
    Ok((answers, state))
}

/// Attaches the native observer to the relay that Studio's answer `state`
/// offers, if it does, once the command is answered.
pub(crate) fn observe_offered_terrain(bridge: &BridgeServer, runtime_id: &str, state: &Value) {
    let Ok(path) = serde_json::from_value::<Vec<String>>(state["terrainRelay"].clone()) else {
        return;
    };
    let runtime_id = runtime_id.to_string();
    crate::daemon::after_answer(bridge, move |bridge| {
        let started = Instant::now();
        if let Err(error) = observe_terrain(bridge, &runtime_id, &path, false) {
            log_global(
                5,
                format_args!("[renium] Terrain observation unavailable: {error:#}"),
            );
        }
        log_reconcile_timing("terrain observation", started);
    });
}

/// Has the native observer tell the relay at `path` of every change of
/// Terrain's voxels, for which Studio raises no event.
pub(crate) fn observe_terrain(
    bridge: &BridgeServer,
    runtime_id: &str,
    path: &[String],
    catch_up: bool,
) -> Result<()> {
    attach_terrain_observer(bridge, runtime_id, path, catch_up)?;
    let state = bridge.call_for_runtime_with_timeout(
        "getStudioChangeState",
        terrain_observed(path),
        BridgeTarget::Edit,
        runtime_id,
        Some(Duration::from_secs(3)),
    )?;
    ensure_plugin_api_ok(&state)
}

/// The same, where the plugin hears of it with this thread's next request, as
/// long as the step lives.
pub(crate) fn observe_terrain_beside(
    bridge: &BridgeServer,
    runtime_id: &str,
    path: &[String],
    catch_up: bool,
) -> Result<crate::studio::bridge::WaitingStep> {
    attach_terrain_observer(bridge, runtime_id, path, catch_up)?;
    let told = |state: Result<Value>| ensure_plugin_api_ok(&state?);
    Ok(BridgeServer::ask_beside(
        "getStudioChangeState",
        terrain_observed(path),
        told,
    ))
}

fn terrain_observed(path: &[String]) -> Value {
    json!({"start": false, "terrainRelayAttached": path.last()})
}

fn attach_terrain_observer(
    bridge: &BridgeServer,
    runtime_id: &str,
    path: &[String],
    catch_up: bool,
) -> Result<()> {
    let info = bridge.cached_bridge_info_for_runtime(BridgeTarget::Edit, runtime_id)?;
    let pid = bridge.studio_pid_for_runtime(BridgeTarget::Edit, runtime_id)?;
    let title = crate::studio::native::serializer::target_name(pid, &info.place_name)?;
    crate::studio::native::serializer::observe_terrain(pid, &title, path, catch_up)
}

pub(crate) fn apply_release_tracking_result(
    guard: &StudioChangeGuard,
    release: &mut StudioTrackingGuardRelease<'_>,
    result: &Value,
) {
    release.guard_id = None;
    release.retained_proof = result
        .get("retainedPushProof")
        .filter(|value| !value.is_null())
        .cloned();
    release.retained_proof_local = result["retainedPushProofLocal"] == true;
    if release.retained_proof.is_none()
        && let Some(reason) = result["pushProofMismatch"].as_str()
    {
        log_global(
            5,
            format_args!("[renium] tracking lease: its proof is not kept: {reason}"),
        );
    }
    release.proof_continues = result["pushProofContinues"] == true;
    release.studio_unchanged = generations_held(guard, result);
}

/// Whether no tracked change reached any synced service since `guard` was
/// taken: an edit outside the services a push wrote moves their generation
/// all the same, and Studio's own pushes are expected changes that do not.
fn generations_held(guard: &StudioChangeGuard, state: &Value) -> bool {
    let Some(now) = state["serviceGenerations"].as_object() else {
        return false;
    };
    sync_services().iter().all(|service| {
        guard
            .service_generations
            .get(service)
            .is_some_and(|held| now.get(service).and_then(Value::as_u64) == Some(*held))
    })
}

pub(crate) fn current_studio_change_guard_with_state(
    context: &BoundContext,
    bridge: &BridgeServer,
    arm_native: impl FnOnce(&Value) -> Result<()>,
) -> Result<(StudioChangeGuard, Value)> {
    current_studio_change_guard_verifying(context, bridge, None, None, arm_native)
}

pub(crate) fn current_studio_change_guard_verifying(
    context: &BoundContext,
    bridge: &BridgeServer,
    native_attribute_services: Option<&[String]>,
    verify_push_proof: Option<&Value>,
    arm_native: impl FnOnce(&Value) -> Result<()>,
) -> Result<(StudioChangeGuard, Value)> {
    current_studio_change_guard_verifying_continuing(
        context,
        bridge,
        native_attribute_services,
        (native_attribute_services.is_some(), true),
        (verify_push_proof, None),
        false,
        arm_native,
    )
}

/// Where it `proves`, the state of a lease that starts with the native
/// observer has Studio's proof too.
pub(crate) fn current_studio_change_guard_verifying_continuing(
    context: &BoundContext,
    bridge: &BridgeServer,
    native_attribute_services: Option<&[String]>,
    (capture_local_push_proof, proves): (bool, bool),
    (verify_push_proof, pulled_push_proof): (Option<&Value>, Option<&Value>),
    continue_native_relay: bool,
    arm_native: impl FnOnce(&Value) -> Result<()>,
) -> Result<(StudioChangeGuard, Value)> {
    let runtime_id = context
        .runtime_id
        .as_deref()
        .context("Studio context has no edit-mode runtime")?;
    // Acquire the lease and return its initial state atomically. A separate
    // read-then-start costs a round trip and races another tracking client.
    pin_edit_runtime(context, bridge)?;
    let guard_id = format!(
        "push-{}-{}-{}",
        std::process::id(),
        runtime_id,
        crate::app::timing::current_millis()
    );
    let mut state = bridge.call_for_runtime_with_timeout(
        "getStudioChangeState",
        json!({
            "start": true,
            "trackingGuardId": guard_id,
            "includeGenerations": true,
            "nativeAttributeRelay": native_attribute_services.is_some(),
            "deferNativeTracking": native_attribute_services.is_some(),
            "captureLocalPushProof": capture_local_push_proof,
            "services": native_attribute_services,
            "verifyPushProof": verify_push_proof,
            "pulledPushProof": pulled_push_proof,
            "scopePushProof": verify_push_proof.is_some(),
            "continueNativeRelay": continue_native_relay,
            "skipTerrainIfWorkspaceOverflow": false,
            "lazyTracking": native_attribute_services.is_some(),
        }),
        BridgeTarget::Edit,
        runtime_id,
        Some(Duration::from_secs(10)),
    )?;
    let mut release = StudioTrackingGuardRelease::new(bridge, runtime_id, Some(guard_id.clone()));
    ensure_plugin_api_ok(&state)?;
    arm_native(&state)?;
    log_global(
        5,
        format_args!(
            "[renium] tracking lease: deferred={} proofMatches={} mismatch={} verifying={} continued={} started={}",
            state["nativeTrackingDeferred"],
            state["pushProofMatches"],
            state["pushProofMismatch"],
            verify_push_proof.is_some(),
            state["nativeRelayContinued"],
            state["trackingStarted"]
        ),
    );
    if state["nativeTrackingDeferred"] == true {
        let initial_scope = state.get("pushProofScope").cloned();
        // The native handshake starts tracking with attribute observation already
        // armed. If discovery failed, this call starts ordinary local listeners.
        // In either case this is the initial, fully observed generation fence.
        let mut fence = json!({
            "start": true,
            "trackingGuardId": guard_id,
            "includeGenerations": true,
            "lazyTracking": native_attribute_services.is_some(),
        });
        if proves {
            fence["capturePushProof"] = json!(true);
            fence["attachTerrainRelay"] = json!(true);
        }
        state = bridge.call_for_runtime_with_timeout(
            "getStudioChangeState",
            fence,
            BridgeTarget::Edit,
            runtime_id,
            Some(Duration::from_secs(10)),
        )?;
        ensure_plugin_api_ok(&state)?;
        observe_offered_terrain(bridge, runtime_id, &state);
        // Nothing tracked Studio between the two calls, so a proof checked in
        // the first one says nothing of the fence the second one starts.
        if verify_push_proof.is_some() {
            state["pushProofMatches"] = json!(false);
            state["pushProofMismatch"] = json!("tracking restarted");
            if let Some(scope) = initial_scope {
                state["pushProofScope"] = scope;
            }
        }
    }
    let mut guard = studio_change_guard_from_state(context, &state)?;
    guard.tracking_guard_id = Some(guard_id);
    release.guard_id = None;
    Ok((guard, state))
}

pub(crate) fn current_studio_change_guard(
    context: &BoundContext,
    bridge: &BridgeServer,
) -> Result<StudioChangeGuard> {
    current_studio_change_guard_with_state(context, bridge, |_| Ok(())).map(|(guard, _)| guard)
}

pub(crate) fn studio_guard_matches_state(
    context: &BoundContext,
    guard: &StudioChangeGuard,
    state: &Value,
) -> bool {
    studio_change_guard_from_state(context, state).is_ok_and(|current| {
        current.runtime_id == guard.runtime_id
            && current.change_seq == guard.change_seq
            && current.service_generations == guard.service_generations
    })
}

pub(crate) fn studio_states_share_epoch(
    context: &BoundContext,
    left: &Value,
    right: &Value,
) -> bool {
    let services = sync_services();
    let expected_runtime = context.runtime_id.as_deref();
    let tracker_version = left["changeTrackerVersion"].as_u64();
    let seq = left["seq"].as_u64();
    let fields_match = left["tracking"].as_bool() == Some(true)
        && right["tracking"].as_bool() == Some(true)
        && left["trackedServices"].as_u64() == u64::try_from(services.len()).ok()
        && right["trackedServices"].as_u64() == u64::try_from(services.len()).ok()
        && left["runtimeId"].as_str() == expected_runtime
        && right["runtimeId"].as_str() == expected_runtime
        && tracker_version.is_some()
        && tracker_version == right["changeTrackerVersion"].as_u64()
        && seq.is_some()
        && seq == right["seq"].as_u64();
    if !fields_match {
        return false;
    }
    let (Some(left_generations), Some(right_generations)) =
        (checkpoint_generations(left), checkpoint_generations(right))
    else {
        return false;
    };
    if left_generations.len() != services.len() || right_generations.len() != services.len() {
        return false;
    }
    services.iter().all(|service| {
        left_generations.get(service).and_then(Value::as_u64)
            == right_generations.get(service).and_then(Value::as_u64)
    })
}

// Only the paths Studio contributed are published, so a project file edited
// meanwhile elsewhere is neither overwritten nor a reason to fail.
// Returns the Studio snapshot that was published.
pub(crate) fn publish_captured_studio(
    context: &BoundContext,
    bridge: &BridgeServer,
    stage: ExportProjectStage,
    studio: ProjectSnapshot,
    guard: &StudioChangeGuard,
    studio_paths: &HashSet<PathBuf>,
    captured_project: &ProjectSnapshot,
) -> Result<ProjectSnapshot> {
    let confirmed = read_studio_change_state(context, bridge)?;
    let (stage, studio) = if studio_guard_matches_state(context, guard, &confirmed) {
        (stage, studio)
    } else {
        let (stage, mut studio) = capture_studio_project(context, bridge)?;
        let key = PairIdentity::from_context(context, bridge)?.pair_key();
        let read = (&stage, &mut studio);
        super::unkept::stand_in(Path::new(&context.root), &key, captured_project, read)?;
        (stage, studio)
    };
    publish_studio_paths(context, stage, studio_paths, captured_project)?;
    Ok(studio)
}

pub(crate) fn publish_studio_paths(
    context: &BoundContext,
    mut stage: ExportProjectStage,
    studio_paths: &HashSet<PathBuf>,
    captured_project: &ProjectSnapshot,
) -> Result<()> {
    stage.restrict_publish_paths(studio_paths);
    carry_project_edits_into_stage(context, &mut stage, studio_paths, captured_project)?;
    let root = Path::new(&context.root);
    let mut published = stage.publish(root, false)?;
    if let Err(error) =
        history::record_published_files(root, &bound_context::source_dir(context)?, &published)
    {
        let retained = published
            .previous
            .take()
            .map(crate::snapshot::export::PublishBackups::retain);
        bail!(
            "Studio's changes were written to the project files, but undo history could not be recorded{}: {error:#}",
            retained
                .map(|kept| format!("; the replaced files are kept in {}", kept.display()))
                .unwrap_or_default()
        );
    }
    Ok(())
}

// A service store Studio changed may also have been edited in the project
// since the capture, for example another instance in the same service. Both
// sides' instance edits are kept. Any other file edited on both sides waits
// for the next reconcile, which reports a real conflict if one remains.
fn carry_project_edits_into_stage(
    context: &BoundContext,
    stage: &mut ExportProjectStage,
    studio_paths: &HashSet<PathBuf>,
    captured_project: &ProjectSnapshot,
) -> Result<()> {
    let root = Path::new(&context.root);
    let mut paths = studio_paths.iter().cloned().collect::<Vec<_>>();
    paths.sort();
    let current = capture_snapshot(root, &paths)?;
    let mut carried = Vec::new();
    for path in &paths {
        let captured = captured_project.entries.get(path);
        let now = current.entries.get(path);
        if captured == now {
            continue;
        }
        let is_store = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(is_service_settings_file_name);
        let (Some(captured), Some(now), true) = (captured, now, is_store) else {
            bail!(
                "Project file {} changed while Studio changes were being applied; retry the sync",
                path.display()
            );
        };
        let single = |entry: &SnapshotEntry| ProjectSnapshot {
            entries: PathMap::from([(path.clone(), entry.clone())]),
        };
        let studio = capture_snapshot(&stage.project_root, std::slice::from_ref(path))?;
        let (merged, conflicts, _) = merge_snapshots_with_changes(
            Some(&single(captured)),
            &single(now),
            &studio,
            ConflictPreference::None,
            None,
        )?;
        if !conflicts.is_empty() {
            bail!(
                "Project store {} changed while Studio changes to the same instances were being applied; retry the sync",
                path.display()
            );
        }
        apply_snapshot_paths(&stage.project_root, &HashSet::from([path.clone()]), &merged)?;
        carried.push(path.clone());
    }
    if !carried.is_empty() {
        log_global(
            5,
            format_args!(
                "[renium] reconcile kept project edits in Studio-changed stores: {}",
                carried
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        );
    }
    stage.accept_project_changes(root, &carried)
}

pub(crate) fn capture_studio_project(
    context: &BoundContext,
    bridge: &BridgeServer,
) -> Result<(ExportProjectStage, ProjectSnapshot)> {
    let services = sync_services();
    capture_studio_services(context, bridge, &services, true)
}

pub(crate) fn capture_studio_project_for_comparison(
    context: &BoundContext,
    bridge: &BridgeServer,
) -> Result<(ExportProjectStage, ProjectSnapshot)> {
    retry_where_studio_changed(|| {
        let services = sync_services();
        let mut stage = project_comparison_stage(context, &services)?;
        stage.capture_publish_baseline(Path::new(&context.root))?;
        capture_studio_services_with_stage(context, bridge, &services, true, stage)
    })
}

/// How long work begins anew while somebody types or builds in Studio. Most of
/// it fits into one of their pauses.
const STUDIO_IS_USED: Duration = Duration::from_secs(5);

/// Does `work` again, from what Studio holds by then, where Studio changed
/// while it was done.
pub(crate) fn retry_where_studio_changed<T>(work: impl FnMut() -> Result<T>) -> Result<T> {
    retry_within(STUDIO_IS_USED, work)
}

/// Once more at least, and then until `limit` has passed.
fn retry_within<T>(limit: Duration, mut work: impl FnMut() -> Result<T>) -> Result<T> {
    let began = Instant::now();
    let mut again = false;
    loop {
        match work() {
            Err(error) if is_studio_change(&error) && !(again && began.elapsed() >= limit) => {
                log_global(
                    5,
                    format_args!("[renium] Studio changed meanwhile; going once more: {error:#}"),
                );
                again = true;
            }
            result => return result,
        }
    }
}

fn is_studio_change(error: &anyhow::Error) -> bool {
    let message = format!("{error:#}");
    error.is::<crate::editor::sync::StudioChangedBeforePush>()
        || message.contains("Studio changed ") && message.contains("retry the sync")
}

/// The services Studio changed since `checkpoint`, with those `edited` in the
/// files. `None` where a start reads all of Studio, which tells it more.
pub(crate) fn selective_studio_services(
    context: &BoundContext,
    checkpoint: &StudioCheckpoint,
    state: &Value,
    edited: Vec<String>,
) -> Result<Option<Vec<String>>> {
    let Some(mut services) = checkpoint.changed_services(context, state) else {
        return Ok(None);
    };
    if services.is_empty() {
        return Ok(None);
    }
    services.extend(edited);
    services.sort();
    services.dedup();
    if services.len() == sync_services().len() {
        return Ok(None);
    }
    let root = Path::new(&context.root);
    Ok(config::try_load_project(None, Some(root))?
        .is_none_or(|loaded| loaded.project.adapters.is_empty())
        .then_some(services))
}

pub(crate) fn capture_changed_studio_services(
    context: &BoundContext,
    bridge: &BridgeServer,
    services: &[String],
    baseline: &ProjectSnapshot,
    initial_state: &Value,
    known_editor: Option<(ProjectSnapshot, Vec<PathBuf>)>,
) -> Result<Option<(ExportProjectStage, ProjectSnapshot, ProjectSnapshot)>> {
    let root = Path::new(&context.root);
    let all_services = sync_services();
    let src_dir = bound_context::source_dir(context)?;
    let scopes = crate::snapshot::export::service_publish_paths(root, &src_dir, services)?;
    let (stage, editor) = match known_editor {
        Some((editor, covered_paths)) => {
            let covered = ScopeSet::new(&covered_paths);
            let stage = ExportProjectStage::create_selective_background(
                root,
                &src_dir,
                &all_services,
                services,
                Some(&|paths| super::push_flow::publish_baseline(root, &editor, &covered, paths)),
            )?;
            (stage, editor)
        }
        None => {
            let stage = ExportProjectStage::create_selective_background(
                root,
                &src_dir,
                &all_services,
                services,
                None,
            )?;
            let editor = capture_snapshot(root, stage.publish_paths())?;
            (stage, editor)
        }
    };
    let mut stage = import_studio_services_into_stage(context, bridge, services, true, stage)?;
    let captured = capture_snapshot(&stage.project_root, &scopes)?;
    let scope_set = ScopeSet::new(&scopes);
    let mut studio = baseline.clone();
    studio.entries.retain(|path, _| !scope_set.contains(path));
    studio.entries.extend(captured.entries);
    let confirmed = read_studio_change_state(context, bridge)?;
    if !studio_states_share_epoch(context, initial_state, &confirmed) {
        return Ok(None);
    }
    let current_editor = capture_snapshot(root, stage.publish_paths())?;
    let uncaptured_stage_diffs = (editor.unlike(&studio))
        .chain(current_editor.unlike(&studio))
        .filter(|path| !scope_set.contains(path))
        .cloned()
        .collect::<HashSet<_>>();
    if !uncaptured_stage_diffs.is_empty() {
        stage.wait_for_copy()?;
        apply_snapshot_paths(&stage.project_root, &uncaptured_stage_diffs, &studio)?;
    }
    if editor != current_editor {
        let changed = editor.unlike(&current_editor).cloned().collect::<Vec<_>>();
        stage.accept_project_changes(root, &changed)?;
    }
    log_global(
        5,
        format_args!("[renium] selective Studio capture: {}", services.join(",")),
    );
    Ok(Some((stage, studio, current_editor)))
}

/// Every path a comparison of the whole project reads.
pub(crate) fn project_compared_paths(context: &BoundContext) -> Result<Vec<PathBuf>> {
    let source = bound_context::source_dir(context)?;
    let root = Path::new(&context.root);
    crate::snapshot::export::stage_publish_paths(root, &source, &sync_services())
}

pub(crate) fn project_comparison_stage(
    context: &BoundContext,
    services: &[String],
) -> Result<ExportProjectStage> {
    let root = PathBuf::from(&context.root);
    let src_dir = bound_context::source_dir(context)?;
    let requires_stage = config::try_load_project(None, Some(&root))?
        .as_ref()
        .map(config::project_requires_temporary_stage)
        .transpose()?
        .unwrap_or(false);
    if requires_stage {
        ExportProjectStage::create(&root, &src_dir, services)
    } else {
        ExportProjectStage::create_for_comparison(&root, &src_dir, services)
    }
}

pub(crate) fn push_project_delta(
    context: &BoundContext,
    bridge: &BridgeServer,
    services: &[String],
    push_args: PushEditorChangesArgs,
    guard: Option<&StudioChangeGuard>,
) -> Result<Map<String, Value>> {
    push_services(context, bridge, services, push_args, guard, false)
}

pub(crate) fn push_project_replacement(
    context: &BoundContext,
    bridge: &BridgeServer,
    services: &[String],
    push_args: PushEditorChangesArgs,
) -> Result<Map<String, Value>> {
    let replace = crate::editor::sync::native_editor_full_push_eligible(&push_args)?;
    push_services(context, bridge, services, push_args, None, replace)
}

/// Pushes `services`, of those whose store the files lost only the scripts
/// that are there, and names these stores.
fn push_services(
    context: &BoundContext,
    bridge: &BridgeServer,
    services: &[String],
    push_args: PushEditorChangesArgs,
    guard: Option<&StudioChangeGuard>,
    replace: bool,
) -> Result<Map<String, Value>> {
    let lost = lost_stores(context, bridge, services)?;
    let replace = replace && lost.is_empty();
    let mut summary = push_project(
        context,
        bridge,
        services,
        push_args,
        guard,
        (replace, &lost),
    )?;
    if !lost.is_empty() {
        let message = missing_store_message(&lost);
        super::open_place::add_note(&mut summary, format!("{message}."));
    }
    Ok(summary)
}

#[cfg(test)]
mod retry_tests {
    use super::*;

    #[test]
    fn a_push_finds_the_pause_of_who_types_in_studio() {
        let typed = || {
            anyhow::anyhow!(
                "Bridge method getEditorBinaryOverlayChunk failed: Studio changed ReplicatedStorage while native sync was staged: ReplicatedStorage.Shop (property Source); retry the sync"
            )
        };
        let after = |letters: usize, limit, error: &dyn Fn() -> anyhow::Error| {
            let mut tries = 0;
            let sent = retry_within(limit, || {
                tries += 1;
                if tries > letters {
                    Ok(())
                } else {
                    Err(error())
                }
            });
            (sent.is_ok(), tries)
        };
        let long = Duration::from_secs(60);
        assert_eq!(after(0, long, &typed), (true, 1));
        assert_eq!(after(6, long, &typed), (true, 7));
        let before = || crate::editor::sync::StudioChangedBeforePush.into();
        assert_eq!(after(3, long, &before), (true, 4));
        assert_eq!(after(9, Duration::ZERO, &typed), (false, 2), "it ends");
        let other = || anyhow::anyhow!("Studio has no script Shop");
        assert_eq!(after(1, long, &other), (false, 1));
    }
}
