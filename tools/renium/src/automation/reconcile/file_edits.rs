use super::*;
use crate::project::package_links::LinkEnforcement;
use crate::snapshot::export::is_store_path;
use crate::system::files::sha256_hex;

pub(super) enum FileEdits {
    Merged(Box<MergedEdits>),
    /// Nothing is sent: a decision may concern more than its own instance.
    Held(Vec<Conflict>),
}

pub(super) struct MergedEdits {
    merged: ProjectSnapshot,
    changes: MergeChanges,
    unsent: Vec<PathBuf>,
    note: Option<String>,
}

pub(super) struct EditsPush<'a> {
    pub(super) stage: &'a ExportProjectStage,
    pub(super) project: &'a ProjectSnapshot,
    pub(super) studio: &'a ProjectSnapshot,
    pub(super) guard: &'a StudioChangeGuard,
    pub(super) link_enforcement: Option<&'a LinkEnforcement>,
    pub(super) args: PushEditorChangesArgs,
}

/// The digests a file may have been remembered by: a script's text is the
/// same with either line ending.
pub(super) fn digests_of(path: &Path, bytes: &[u8]) -> impl Iterator<Item = String> {
    let text = is_source_path(path).then_some(bytes).into_iter();
    std::iter::once_with(|| sha256_hex(bytes)).chain(text.flat_map(|bytes| {
        let bytes = crate::system::text::normalized_source_bytes(bytes).collect::<Vec<u8>>();
        let text = String::from_utf8_lossy(&bytes);
        [
            sha256_hex(text.as_bytes()),
            sha256_hex(text.replace('\n', "\r\n").as_bytes()),
        ]
    }))
}

pub(crate) fn holds_digest(path: &Path, bytes: &[u8], digest: &str) -> bool {
    digests_of(path, bytes).any(|held| held == digest)
}

fn held_at_last_sync(files: &SyncedFiles, path: &Path, entry: Option<&SnapshotEntry>) -> bool {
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
            .hashes
            .get(path)
            .is_some_and(|digest| holds_digest(path, bytes, digest)),
    }
}

/// The text of a script the last sync left, where no copy of it is kept:
/// neither side's, and none a line can be merged against.
fn lost_text(digest: &str) -> SnapshotEntry {
    SnapshotEntry::File([&[0xff], digest.as_bytes()].concat())
}

/// The scripts of the last sync that neither side has there any more, of the
/// services `paths` belong to.
fn gone_from_both(
    context: &BoundContext,
    files: &SyncedFiles,
    (project, studio): (&ProjectSnapshot, &ProjectSnapshot),
    paths: &HashSet<PathBuf>,
) -> HashSet<PathBuf> {
    let services = services_for_snapshot_paths(context, paths);
    let of_them = |path: &PathBuf| {
        let service = services_for_snapshot_paths(context, &HashSet::from([path.clone()]));
        service.iter().any(|service| services.contains(service))
    };
    (files.hashes.keys())
        .filter(|path| is_source_path(path))
        .filter(|path| {
            ![project, studio]
                .iter()
                .any(|side| side.entries.contains_key(*path))
        })
        .filter(|path| of_them(path))
        .cloned()
        .collect()
}

/// The project as the last sync left it, and whether Studio holds it at
/// every path of `differences` and in every store: at each of those the
/// content its digest names, out of whichever side or copy still has it, and
/// elsewhere what both sides hold.
pub(super) fn last_sync(
    context: &BoundContext,
    files: &SyncedFiles,
    (project, studio): (&ProjectSnapshot, &ProjectSnapshot),
    differences: &HashSet<PathBuf>,
) -> Result<(ProjectSnapshot, bool)> {
    let mut last = project.clone();
    let mut studio_unchanged = true;
    let gone = gone_from_both(context, files, (project, studio), differences);
    let mut lost = gone.into_iter().collect::<Vec<_>>();
    for path in differences {
        let (file, held) = (project.entries.get(path), studio.entries.get(path));
        let studio_holds_it = held_at_last_sync(files, path, held);
        studio_unchanged &= studio_holds_it;
        let entry = if studio_holds_it {
            held.cloned()
        } else if held_at_last_sync(files, path, file) {
            continue;
        } else if !is_store_path(path) {
            lost.extend(files.hashes.contains_key(path).then(|| path.clone()));
            None
        } else if let Some(synced) = files.store(path) {
            Some(SnapshotEntry::File(synced))
        } else if held.is_some() && service_has_only_native_containers(&settings_document(held)?) {
            held.cloned()
        } else {
            None
        };
        match entry {
            Some(entry) => last.entries.insert(path.clone(), entry),
            None => last.entries.remove(path),
        };
    }
    // Studio removed what the files moved to another store.
    let stores = project.entries.iter().filter(|(path, entry)| {
        is_store_path(path)
            && !differences.contains(*path)
            && !held_at_last_sync(files, path, Some(entry))
    });
    for (path, _) in stores.filter(|_| differences.iter().any(|path| is_store_path(path))) {
        if let Some(synced) = files.store(path) {
            studio_unchanged = false;
            last.entries
                .insert(path.clone(), SnapshotEntry::File(synced));
        }
    }
    if !lost.is_empty() {
        let recorded = recorded_files(&files.path, &lost).unwrap_or_default();
        let moved = (differences.iter().filter(|path| is_source_path(path)))
            .flat_map(|path| [project, studio].map(|side| side.entries.get(path)))
            .flatten()
            .filter_map(|entry| match entry {
                SnapshotEntry::File(bytes) => Some((sha256_hex(bytes), entry)),
                _ => None,
            })
            .collect::<HashMap<_, _>>();
        for path in lost {
            let digest = &files.hashes[&path];
            let entry = (recorded.entries.get(&path))
                .filter(|entry| held_at_last_sync(files, &path, Some(entry)))
                .or(moved.get(digest).copied())
                .cloned()
                .unwrap_or_else(|| lost_text(digest));
            last.entries.insert(path, entry);
        }
    }
    Ok((last, studio_unchanged))
}

/// What a push of the file edits sends where Studio changed too: the merge
/// from the last sync, or nothing where both changed the same thing. `None`
/// where Studio has no change of its own.
pub(super) fn edits_over_studio(
    context: &BoundContext,
    bridge: &BridgeServer,
    (project, studio): (&ProjectSnapshot, &ProjectSnapshot),
    differences: &HashSet<PathBuf>,
    prepared: &HashMap<PathBuf, PreparedEditorSettingsChange>,
) -> Result<Option<FileEdits>> {
    let files = synced_files(context, bridge)?;
    let (baseline, studio_unchanged) = last_sync(context, &files, (project, studio), differences)?;
    if studio_unchanged {
        return Ok(None);
    }
    let sides = SnapshotSides {
        baseline: Some(&baseline),
        editor: project,
        studio,
        paired: Some(prepared),
    };
    let (merged, conflicts, mut changes) =
        merge_snapshot_sides(&sides, ConflictPreference::None.into(), Some(differences))?;
    if !conflicts.is_empty() {
        return Ok(Some(FileEdits::Held(conflicts)));
    }
    changes.editor.retain(|path| {
        let entry = merged.entries.get(path).or(project.entries.get(path));
        !matches!(entry, Some(SnapshotEntry::Directory))
    });
    if changes.editor.is_empty() {
        return Ok(None);
    }
    let removed_here = changes.editor.iter().filter(|path| {
        !project.entries.contains_key(*path) && !held_at_last_sync(&files, path, None)
    });
    let unsent = removed_here.cloned().collect::<Vec<_>>();
    let own = (changes.editor.iter().filter(|path| !unsent.contains(path)))
        .cloned()
        .collect::<HashSet<_>>();
    let note = (!own.is_empty()).then(|| left_alone_note(context, &own));
    Ok(Some(FileEdits::Merged(Box::new(MergedEdits {
        merged,
        changes,
        unsent,
        note,
    }))))
}

fn left_alone_note(context: &BoundContext, studio_own: &HashSet<PathBuf>) -> String {
    let services = services_for_snapshot_paths(context, studio_own);
    format!(
        "Studio has changes of its own in {}, which this push left alone. `rbx pl -s {}` brings them into the files.",
        services.join(", "),
        services.join(",")
    )
}

impl FileEdits {
    pub(super) fn push(
        self,
        context: &BoundContext,
        bridge: &BridgeServer,
        push: EditsPush<'_>,
        tracking: &mut StudioTrackingGuardRelease<'_>,
    ) -> Result<Map<String, Value>> {
        match self {
            Self::Merged(edits) => edits.push(context, bridge, push, tracking),
            Self::Held(conflicts) => {
                let paths = conflicts
                    .iter()
                    .map(|conflict| conflict.path.clone().into());
                let services = services_for_snapshot_paths(context, &paths.collect());
                Ok(unsent_answer(&conflicts, &services))
            }
        }
    }
}

impl MergedEdits {
    fn push(
        mut self,
        context: &BoundContext,
        bridge: &BridgeServer,
        push: EditsPush<'_>,
        tracking: &mut StudioTrackingGuardRelease<'_>,
    ) -> Result<Map<String, Value>> {
        let note = self.note.take();
        let mut summary = self.send(context, bridge, push, tracking)?;
        summary.extend(note.map(|note| ("note".into(), json!(note))));
        Ok(summary)
    }

    fn send(
        self,
        context: &BoundContext,
        bridge: &BridgeServer,
        push: EditsPush<'_>,
        tracking: &mut StudioTrackingGuardRelease<'_>,
    ) -> Result<Map<String, Value>> {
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
            mut args,
        } = push;
        let root = Path::new(&context.root);
        let (plan, prepared_documents) = super::coordinator::build_reconcile_push_plan(
            context,
            (project, studio, &merged),
            &mut changes,
            link_enforcement,
            &mut HashMap::new(),
            &mut args,
            Some(guard),
        )?;
        if plan.is_empty() {
            remember_sent(context, bridge, stage.publish_paths(), &unsent, project)?;
            return Ok(Map::from_iter([
                ("ok".into(), json!(true)),
                ("unchanged".into(), json!(true)),
            ]));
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
                prepared_documents,
                virtual_files: None,
                guard: Some(guard),
                args,
                expected_project: Some(project),
                later_edits_follow: false,
                kept_stores: changes.editor.clone(),
            },
        )?;
        if push_applied_nothing(&summary) {
            return Ok(summary);
        }
        merged.entries.extend(generated.entries.clone());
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
        summary.remove("verifiedPushProof");
        let pending = super::coordinator::deferred_fields(&summary)?;
        let recovering = summary
            .get("protectedOfflineApply")
            .is_some_and(|receipt| receipt["recoveryPending"] == true);
        if recovering {
            summary.insert("verified".into(), json!(false));
            return Ok(summary);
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
            .filter(|path| verify::holds_a_file([studio, &merged], path))
            .collect::<HashSet<_>>();
        if !exact_source_push_verified(&summary, &sent) {
            let services = services_for_snapshot_paths(context, &sent);
            let (_, mut captured) = capture_studio_services(context, bridge, &services, false)?;
            if let Some(enforcement) = link_enforcement {
                pack_read_only_link_scripts_with(enforcement, root, &merged, &mut captured)?;
            }
            let (mismatches, details) = verify::verify_committed_push_readback(
                studio,
                &merged,
                &mut captured,
                &sent,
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
        Ok(summary)
    }
}
