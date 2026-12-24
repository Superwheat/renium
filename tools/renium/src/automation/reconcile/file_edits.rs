use super::kept_scripts::with_kept_scripts;
use super::*;
use crate::project::package_links::LinkEnforcement;
use crate::snapshot::export::is_store_path;
use crate::system::files::sha256_hex;

pub(super) struct FileEdits {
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
    pub(super) bulk_eligible: bool,
    pub(super) args: PushEditorChangesArgs,
}

/// The digests a file may have been remembered by: a script's text is the
/// same with either line ending.
fn digests_of(path: &Path, bytes: &[u8]) -> impl Iterator<Item = String> {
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

fn holds_digest(path: &Path, bytes: &[u8], digest: &str) -> bool {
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
/// every path of `differences`: at each of those the content its digest
/// names, out of whichever side or copy still has it, and elsewhere what
/// both sides hold.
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

pub(super) fn edits_over_studio(
    context: &BoundContext,
    bridge: &BridgeServer,
    (project, studio): (&ProjectSnapshot, &ProjectSnapshot),
    differences: &HashSet<PathBuf>,
    prepared: &HashMap<PathBuf, PreparedEditorSettingsChange>,
    (replace, stood_in): (bool, &HashSet<PathBuf>),
) -> Result<Option<FileEdits>> {
    let has_file = |path: &Path| project.entries.contains_key(path);
    let whole = with_kept_scripts(project, prepared, &has_file)?;
    let kept = |path: &&PathBuf| {
        (whole.as_ref()).is_some_and(|whole| whole.entries.get(*path) != project.entries.get(*path))
    };
    let kept = (differences.iter().filter(kept))
        .chain(stood_in)
        .cloned()
        .collect::<Vec<_>>();
    if replace && kept.is_empty() {
        return Ok(None);
    }
    let files = synced_files(context, bridge)?;
    let (baseline, studio_unchanged) = if replace {
        (studio.clone(), true)
    } else {
        last_sync(context, &files, (project, studio), differences)?
    };
    if studio_unchanged && kept.is_empty() {
        return Ok(None);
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
    changes.editor.extend(kept.iter().cloned());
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
    let unsent = (left.iter().chain(removed_here).chain(&kept))
        .cloned()
        .collect();
    let own = changes.editor.difference(stood_in).cloned().collect();
    let note = left_alone_note(context, &own, &unsettled);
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
) -> Option<String> {
    if studio_own.is_empty() {
        return None;
    }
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
    Some(note)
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
        let note = self.note.take();
        let (mut summary, held) = self.send(context, bridge, push, tracking)?;
        summary.extend(note.map(|note| ("note".into(), json!(note))));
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
            let unkept = unkept::verified_push(
                context,
                bridge,
                (studio, &merged),
                &mut captured,
                &unverified,
                &pending,
            )?;
            unkept::settle(context, bridge, &mut summary, unkept)?;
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
