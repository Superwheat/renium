use std::borrow::Cow;

use super::*;
use crate::project::package_links::LinkEnforcement;
use crate::snapshot::export::is_store_path;
use crate::system::files::sha256_hex;

pub(super) struct FileEdits {
    merged: ProjectSnapshot,
    changes: MergeChanges,
    unsent: Vec<PathBuf>,
    note: String,
}

pub(super) struct EditsPush<'a> {
    pub(super) stage: &'a ExportProjectStage,
    pub(super) project: &'a ProjectSnapshot,
    pub(super) studio: &'a ProjectSnapshot,
    pub(super) guard: &'a StudioChangeGuard,
    pub(super) link_enforcement: Option<&'a LinkEnforcement>,
    pub(super) bulk_eligible: bool,
    pub(super) args: PushEditorChangesArgs,
}

fn holds_digest(path: &Path, bytes: &[u8], digest: &str) -> bool {
    if sha256_hex(bytes) == digest {
        return true;
    }
    if !is_source_path(path) {
        return false;
    }
    let bytes = crate::system::text::normalized_source_bytes(bytes).collect::<Vec<u8>>();
    let text = String::from_utf8_lossy(&bytes);
    sha256_hex(text.as_bytes()) == digest
        || sha256_hex(text.replace('\n', "\r\n").as_bytes()) == digest
}

pub(super) fn held_at_last_sync(
    files: &SyncedFiles,
    path: &Path,
    entry: Option<&SnapshotEntry>,
) -> bool {
    use std::ops::Bound;
    let synced = || {
        files
            .hashes
            .range::<Path, _>((Bound::Included(path), Bound::Unbounded))
            .next()
            .is_some_and(|(file, _)| file.starts_with(path))
    };
    match entry {
        None => !synced(),
        Some(SnapshotEntry::Directory) => synced(),
        Some(SnapshotEntry::Symlink { .. }) => files
            .hashes
            .get(path)
            .is_some_and(|digest| digest == "link"),
        Some(SnapshotEntry::File(bytes)) => files
            .digest(path)
            .is_some_and(|digest| holds_digest(path, bytes, digest)),
    }
}

pub(super) fn edits_over_studio(
    context: &BoundContext,
    bridge: &BridgeServer,
    (project, studio): (&ProjectSnapshot, &ProjectSnapshot),
    differences: &HashSet<PathBuf>,
    prepared: &HashMap<PathBuf, PreparedEditorSettingsChange>,
) -> Result<Option<FileEdits>> {
    let files = synced_files(context, bridge)?;
    let mut studio_may_hold_more = false;
    let mut last_sync = Vec::new();
    for path in differences {
        let (file, held) = (project.entries.get(path), studio.entries.get(path));
        if held_at_last_sync(&files, path, file) {
            studio_may_hold_more = true;
            continue;
        }
        let entry = if held_at_last_sync(&files, path, held) {
            held.map(Cow::Borrowed)
        } else if !is_store_path(path) && !config::is_described_json(path) {
            studio_may_hold_more |= file.is_none();
            None
        } else if let Some(synced) = files.kept(path) {
            studio_may_hold_more = true;
            Some(Cow::Owned(SnapshotEntry::File(synced)))
        } else if !is_store_path(path) {
            studio_may_hold_more |= file.is_none();
            None
        } else if held.is_some() && service_has_only_native_containers(&settings_document(held)?) {
            held.map(Cow::Borrowed)
        } else {
            studio_may_hold_more |= held.is_some();
            None
        };
        last_sync.push((path, entry));
    }
    if !studio_may_hold_more {
        return Ok(None);
    }
    let mut baseline = project.clone();
    for (path, entry) in last_sync {
        match entry {
            Some(entry) => baseline.entries.insert(path.clone(), entry.into_owned()),
            None => baseline.entries.remove(path),
        };
    }
    let sides = SnapshotSides {
        baseline: Some(&baseline),
        editor: project,
        studio,
        paired: Some(prepared),
    };
    let (mut merged, open, mut changes) =
        merge_snapshot_sides(&sides, ConflictPreference::Editor.into(), Some(differences))?;
    let unsettled = differences
        .iter()
        .filter(|path| {
            open.iter()
                .any(|conflict| conflict.path == conflict_path(path))
        })
        .cloned()
        .collect::<HashSet<_>>();
    let left = left_to_studio(context, &unsettled, &merged, &changes);
    for path in &left {
        match studio.entries.get(path) {
            Some(entry) => merged.entries.insert(path.clone(), entry.clone()),
            None => merged.entries.remove(path),
        };
        changes.studio.remove(path);
        changes.editor.insert(path.clone());
    }
    changes.editor.retain(|path| {
        let entry = merged.entries.get(path).or(project.entries.get(path));
        !matches!(entry, Some(SnapshotEntry::Directory))
    });
    if changes.editor.is_empty() {
        return Ok(None);
    }
    let removed_here = changes.editor.iter().filter(|path| {
        !left.contains(*path)
            && !project.entries.contains_key(*path)
            && !held_at_last_sync(&files, path, None)
    });
    let unsent = left.iter().chain(removed_here).cloned().collect();
    let note = left_alone_note(context, &changes.editor, &unsettled);
    Ok(Some(FileEdits {
        merged,
        changes,
        unsent,
        note,
    }))
}

fn left_to_studio(
    context: &BoundContext,
    unsettled: &HashSet<PathBuf>,
    merged: &ProjectSnapshot,
    changes: &MergeChanges,
) -> HashSet<PathBuf> {
    if unsettled.is_empty() {
        return HashSet::new();
    }
    let services = services_for_snapshot_paths(context, unsettled);
    let removed = changes.studio.iter().filter(|path| {
        !merged.entries.contains_key(*path)
            && services_for_snapshot_paths(context, &HashSet::from([(*path).clone()]))
                .iter()
                .any(|service| services.contains(service))
    });
    unsettled.iter().chain(removed).cloned().collect()
}

fn left_alone_note(
    context: &BoundContext,
    studio_own: &HashSet<PathBuf>,
    unsettled: &HashSet<PathBuf>,
) -> String {
    let services = services_for_snapshot_paths(context, studio_own);
    let mut note = format!(
        "Studio has changes of its own in {}, which this push left alone. `rbx pl -s {}` brings them into the files.",
        services.join(", "),
        services.join(",")
    );
    if !unsettled.is_empty() {
        let mut paths = unsettled
            .iter()
            .map(|path| conflict_path(path))
            .collect::<Vec<_>>();
        paths.sort();
        let services = services_for_snapshot_paths(context, unsettled);
        note.push_str(&format!(
            " Not sent, because it could not be matched with Studio's version: {}. Choose one with `rbx pl -s {} --replace-local` (Studio's) or `rbx ps -s {} --replace-studio` (the files').",
            paths.join(", "),
            services.join(","),
            services.join(" -s ")
        ));
    }
    note
}

impl FileEdits {
    /// Sends the edits and answers, with the push's summary, what Studio holds
    /// after it where the push says so.
    pub(super) fn push(
        mut self,
        context: &BoundContext,
        bridge: &BridgeServer,
        push: EditsPush<'_>,
        tracking: &mut StudioTrackingGuardRelease<'_>,
    ) -> Result<(Map<String, Value>, Option<ProjectSnapshot>)> {
        let note = std::mem::take(&mut self.note);
        let (mut summary, held) = self.send(context, bridge, push, tracking)?;
        summary.insert("note".into(), json!(note));
        Ok((summary, held))
    }

    fn send(
        self,
        context: &BoundContext,
        bridge: &BridgeServer,
        push: EditsPush<'_>,
        tracking: &mut StudioTrackingGuardRelease<'_>,
    ) -> Result<(Map<String, Value>, Option<ProjectSnapshot>)> {
        let Self {
            mut merged,
            mut changes,
            unsent,
            ..
        } = self;
        let EditsPush {
            stage,
            project,
            studio,
            guard,
            link_enforcement,
            bulk_eligible,
            mut args,
        } = push;
        let root = Path::new(&context.root);
        let (plan, prepared_documents) = super::coordinator::build_reconcile_push_plan(
            context,
            (project, studio, &merged),
            &mut changes,
            (link_enforcement, bulk_eligible),
            &mut HashMap::new(),
            &mut args,
            Some(guard),
        )?;
        if plan.is_empty() {
            remember_sent(context, bridge, stage.publish_paths(), &unsent, project)?;
            let summary = Map::from_iter([
                ("ok".into(), json!(true)),
                ("unchanged".into(), json!(true)),
            ]);
            return Ok((summary, Some(studio.clone())));
        }
        let saved_fields = args.saved_fields.clone();
        let source = args.project.src_root.clone();
        let mut history =
            history::SyncHistory::begin_push(root, &source, studio, &changes.studio, &mut args)?;
        let mut staged = changes.studio.clone();
        staged.extend(supporting_settings_scopes(context, &changes.studio)?);
        apply_snapshot_paths(&stage.project_root, &staged, &merged)?;
        let StagedPushResult {
            mut generated,
            mut summary,
        } = push_staged_project(
            context,
            stage,
            bridge,
            StagedPushRequest {
                plan,
                studio,
                prepared_documents,
                virtual_files: None,
                guard: Some(guard),
                args,
                expected_project: Some(project),
                kept_stores: changes.editor.clone(),
            },
        )?;
        if push_applied_nothing(&summary) {
            return Ok((summary, Some(studio.clone())));
        }
        merged.entries.extend(generated.entries.clone());
        let written = generated.entries.keys().cloned().collect();
        apply_snapshot_paths(&stage.project_root, &written, &merged)?;
        generated
            .entries
            .retain(|path, _| !changes.editor.contains(path));
        summary.insert(
            "historyId".into(),
            json!(history.commit(project, &generated)?),
        );
        crate::editor::sync::finish_committed_saved_fields(
            saved_fields.as_deref(),
            root,
            bridge,
            &mut summary,
        );
        let pending = super::coordinator::deferred_fields(&summary)?;
        let recovering = summary
            .get("protectedOfflineApply")
            .is_some_and(|receipt| receipt["recoveryPending"] == true);
        if recovering {
            summary.insert("verified".into(), json!(false));
            return Ok((summary, None));
        }
        let reopened = reopened_push_context(context, &summary)?;
        let _selection = reopened.as_ref().map(bound_context::select);
        let context = reopened.as_ref().unwrap_or(context);
        if reopened.is_some() {
            tracking.guard_id = None;
            pin_edit_runtime(context, bridge)?;
        }
        let sent = changes
            .studio
            .into_iter()
            .filter(|path| !matches!(merged.entries.get(path), Some(SnapshotEntry::Directory)))
            .collect::<HashSet<_>>();
        let written = generated.entries.keys().cloned().collect();
        let unverified = push_flow::zero_capture_verification_paths(
            context,
            &summary,
            &written,
            &sent,
            None,
            None,
            (stage.loaded.as_ref()).is_some_and(|loaded| !loaded.project.adapters.is_empty()),
            reopened.is_some(),
        );
        if !unverified.is_empty() {
            let services = services_for_snapshot_paths(context, &unverified);
            let pushed = push_flow::requires_temporary_stage(root)?.then_some(stage);
            let (_, mut captured, _) =
                capture_push_readback(context, bridge, &services, &source, pushed, None, false)?;
            if let Some(enforcement) = link_enforcement {
                pack_read_only_link_scripts_with(enforcement, root, &merged, &mut captured)?;
            }
            let (mismatches, details) = verify::verify_committed_push_readback(
                studio,
                &merged,
                &mut captured,
                &unverified,
                &mut HashMap::new(),
                verify::Verification::of(
                    false,
                    &pending,
                    &verify::NewInstanceValues::of(bridge, context.runtime_id.as_deref()),
                ),
            )?;
            if !mismatches.is_empty() {
                return Err(retention_failure(
                    "pushed project changes",
                    &mismatches,
                    details.as_deref(),
                ));
            }
        }
        if pending.is_empty() {
            let mut held = project.clone();
            held.entries.extend(generated.entries);
            remember_sent(context, bridge, stage.publish_paths(), &unsent, &held)?;
        } else {
            summary.insert("verified".into(), json!(false));
        }
        let holds_merged = pending.is_empty() && reopened.is_none();
        Ok((summary, holds_merged.then_some(merged)))
    }
}
