use std::borrow::Cow;

use super::common_state::{ChosenPart, part_of_change, scripts_placed_by, studio_store_after};
use super::kept_out::{KeptOut, rules_of_instances};
use super::kept_scripts::with_kept_scripts;
use super::lost_stores::with_stores_never_had;
use super::merge::{
    hold_same_scripts, paths_as_held, script_paths_by_settings_id, script_paths_of,
    scripts_document,
};
use super::unlike_rows::held_structure;
use super::*;
use crate::project::package_links::LinkEnforcement;
use crate::snapshot::export::{SettledFiles, is_store_path};
use crate::system::files::sha256_hex;

pub(super) enum FileEdits {
    Merged(Box<MergedEdits>),
    /// Nothing is sent: a decision may concern more than its own instance.
    /// Whether some of the files were `synced` before.
    Held {
        conflicts: Vec<Conflict>,
        synced: bool,
    },
}

#[derive(Default)]
pub(super) struct MergedEdits {
    merged: ProjectSnapshot,
    changes: MergeChanges,
    /// The changes `merged` makes in Studio's stores, where they were compared.
    prepared: HashMap<PathBuf, PreparedEditorSettingsChange>,
    unsent: Vec<PathBuf>,
    own: PathMap<String>,
    undecided: Vec<PathBuf>,
    /// The scripts left out with the stores of these (`scripts_placed_by`).
    placed: Vec<PathBuf>,
    /// Edits of files that an `only_named` push does not name, and removals
    /// of scripts that are no part of the push.
    unnamed: Vec<PathBuf>,
    /// The stores that both sides hold otherwise than the files after it.
    settled: BTreeMap<PathBuf, FileBytes>,
    /// The scripts of these, as both sides hold them (`ScriptsBeside`).
    scripts: SettledFiles,
    /// Where it goes over changes of Studio's own.
    replaced: Vec<String>,
}

impl MergedEdits {
    /// The files whose changes go to Studio.
    pub(super) fn sent(&self) -> &HashSet<PathBuf> {
        &self.changes.studio
    }
}

/// What Studio holds after a push, which of it the push left alone, and what
/// that leaves the files.
type Held = (LeftAlone, ProjectSnapshot, FilesLeft);

type Left = (LeftAlone, ProjectSnapshot, bool);

pub(super) enum FilesLeft {
    /// What a pull would, where they were that before.
    AsPulled,
    Other,
    /// More that the push did not send.
    Unsent,
}

/// What Studio held at some paths, for the undo (`as_last_synced`), with the ids
/// of the files' in the stores of which a part goes.
type AsSynced<'a> = dyn Fn(&mut HashSet<PathBuf>, &BTreeMap<PathBuf, FileBytes>) -> Result<Cow<'a, ProjectSnapshot>>
    + 'a;

pub(super) struct EditsPush<'a> {
    pub(super) stage: &'a ExportProjectStage,
    pub(super) project: &'a ProjectSnapshot,
    pub(super) studio: &'a ProjectSnapshot,
    /// `studio` with the ids of the files' (`with_the_files_ids`).
    pub(super) aligned: &'a ProjectSnapshot,
    /// `studio` where it names its instances as a capture does, so that the
    /// next push can start from it.
    pub(super) held: Option<&'a ProjectSnapshot>,
    /// What the push does not send (`stores_beside`).
    pub(super) beside: studio_order::StudiosOrder,
    pub(super) as_synced: &'a AsSynced<'a>,
    pub(super) left: LeftAlone,
    pub(super) guard: &'a StudioChangeGuard,
    pub(super) link_enforcement: Option<&'a LinkEnforcement>,
    pub(super) bulk_stores: &'a push_flow::BulkStores,
    /// Whether the push is known to take every instance of a store as the files
    /// hold it (`project_pushes_stores_as_held`).
    pub(super) takes_as_held: bool,
    /// Whether the project maps files that its stage composes.
    pub(super) composed: bool,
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

pub(super) fn held_at_last_sync(
    files: &SyncedFiles,
    path: &Path,
    entry: Option<&SnapshotEntry>,
) -> bool {
    let synced =
        || files.hashes.at_and_below(path).next().is_some() || files.folders.contains(path);
    match entry {
        None => !synced(),
        Some(SnapshotEntry::Directory) => synced(),
        Some(SnapshotEntry::Symlink { .. }) => files
            .hashes
            .get(path)
            .is_some_and(|digest| digest == "link"),
        Some(SnapshotEntry::File(bytes)) => {
            files
                .digest(path)
                .is_some_and(|digest| bytes.sha256() == digest || holds_digest(path, bytes, digest))
                || files.had_text(path, bytes)
        }
    }
}

/// The text of a script the last sync left, where neither side nor a copy
/// tells it: none a line can be merged against.
fn lost_text(digest: &str) -> SnapshotEntry {
    SnapshotEntry::file([&[0xff], digest.as_bytes()].concat())
}

pub(super) fn is_lost_text(entry: &SnapshotEntry) -> bool {
    matches!(entry, SnapshotEntry::File(bytes) if bytes.len() == 65 && bytes[0] == 0xff)
}

/// The script the last sync left, out of two that were edited at other lines.
fn edited_from(path: &Path, digest: &str, sides: [&ProjectSnapshot; 2]) -> Option<SnapshotEntry> {
    let [file, held] = sides.map(|side| match side.entries.get(path)? {
        SnapshotEntry::File(bytes) => {
            String::from_utf8(crate::system::text::normalized_source_bytes(bytes).collect()).ok()
        }
        _ => None,
    });
    let is_it = |text: &str| holds_digest(path, text.as_bytes(), digest);
    let text = super::text_merge::text_before([&file?, &held?], is_it)?;
    Some(SnapshotEntry::file(text.into_bytes()))
}

/// The project as the last sync left it, and whether Studio holds it at
/// every path of `differences` and in every store: at each of those the
/// content its digest names, out of whichever side or copy still has it, and
/// elsewhere what both sides hold. Where a push since `left` changes of
/// Studio's own alone, it is what Studio holds with them.
pub(super) fn last_sync(
    context: &BoundContext,
    files: (&SyncedFiles, &LeftAlone),
    sides: (&ProjectSnapshot, &ProjectSnapshot),
    differences: &HashSet<PathBuf>,
) -> Result<(ProjectSnapshot, bool)> {
    let services = services_for_snapshot_paths(context, differences);
    let of_them = |path: &Path| {
        let service = services_for_snapshot_paths(context, &HashSet::from([path.to_path_buf()]));
        service.iter().any(|service| services.contains(service))
    };
    let (mut last, studio_unchanged) = last_sync_of(files, sides, differences, &of_them)?;
    let root = Path::new(&context.root);
    for path in super::older_texts::older_in_studio(root, files.0, sides, differences) {
        let held = sides.1.entries.get(&path).cloned();
        last.entries.extend(held.map(|held| (path, held)));
    }
    Ok((last, studio_unchanged))
}

/// `last_sync` of the services that `within` holds the scripts of.
pub(super) fn last_sync_of(
    (files, left): (&SyncedFiles, &LeftAlone),
    (project, studio): (&ProjectSnapshot, &ProjectSnapshot),
    differences: &HashSet<PathBuf>,
    within: &dyn Fn(&Path) -> bool,
) -> Result<(ProjectSnapshot, bool)> {
    let mut last = project.clone();
    let mut studio_unchanged = true;
    let any_store = differences.iter().any(|path| is_store_path(path));
    // Both sides lost it, or have another script there: one took the place of
    // a same-named one that went.
    let gone = |path: &&PathBuf| {
        let file = project.entries.get(*path);
        is_source_path(path)
            && !differences.contains(*path)
            && match file {
                Some(_) => any_store && !held_at_last_sync(files, path, file),
                None => !studio.entries.contains_key(*path),
            }
    };
    let gone = files.hashes.par_iter().map(|(path, _)| path).filter(gone);
    let mut lost = gone.cloned().collect::<Vec<_>>();
    lost.retain(|path| within(path));
    for path in differences {
        let (file, held) = (project.entries.get(path), studio.entries.get(path));
        let stood = left.stood(files, path);
        let studio_holds_it = held_at_last_sync(files, path, held) || stood;
        studio_unchanged &= studio_holds_it;
        let entry = if studio_holds_it {
            // The scripts of the last sync are named as its files had them.
            let named = match (held, left.files.get(path)) {
                (Some(SnapshotEntry::File(held)), Some(Some(SnapshotEntry::File(was))))
                    if stood && is_store_path(path) =>
                {
                    studio_order::named_as(was, held)?
                }
                _ => None,
            };
            named.map(SnapshotEntry::file).or_else(|| held.cloned())
        } else if held_at_last_sync(files, path, file) {
            continue;
        } else if let Some(synced) = match is_source_path(path) {
            true => files.kept_script(path),
            false => files.kept(path),
        } {
            Some(SnapshotEntry::file(synced))
        } else if !is_store_path(path) {
            lost.extend(files.hashes.contains_key(path).then(|| path.clone()));
            None
        } else if let Some(there) = held
            && (file.is_none() && files.hashes.contains_key(path)
                || held_structure(there)
                    .is_some_and(|held| service_has_only_native_containers(&held)))
        {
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
    let stores = (project.entries.iter().filter(|_| any_store)).filter(|(path, entry)| {
        is_store_path(path)
            && !differences.contains(*path)
            && !held_at_last_sync(files, path, Some(entry))
            && !left.stood(files, path)
    });
    for (path, entry) in stores {
        let Some(synced) = files.kept(path).map(SnapshotEntry::file) else {
            continue;
        };
        let [now, was] = [entry, &synced].map(|store| settings_document(Some(store)));
        if !verify::differs_only_in_externally_managed_fields(&now?, &was?) {
            studio_unchanged = false;
            last.entries.insert(path.clone(), synced);
        }
    }
    if !lost.is_empty() {
        let recorded = recorded_files(&files.path, &lost).unwrap_or_default();
        let moved = (differences.iter().filter(|path| is_source_path(path)))
            .flat_map(|path| [project, studio].map(|side| side.entries.get(path)))
            .flatten()
            .filter_map(|entry| match entry {
                SnapshotEntry::File(bytes) => Some((bytes.sha256().to_owned(), entry)),
                _ => None,
            })
            .collect::<HashMap<_, _>>();
        for path in lost {
            let digest = &files.hashes[&path];
            let entry = (recorded.entries.get(&path))
                .filter(|entry| held_at_last_sync(files, &path, Some(entry)))
                .or(moved.get(digest).copied())
                .cloned()
                .or_else(|| edited_from(&path, digest, [project, studio]))
                .unwrap_or_else(|| lost_text(digest));
            last.entries.insert(path, entry);
        }
    }
    let root = files.path.ancestors().nth(3);
    let sides = [project, studio];
    super::common_state::with_moves_put_back(root, &mut last, sides, differences)?;
    Ok((last, studio_unchanged))
}

/// The files that the push `args` is for: one that names files or services is
/// for those, and one of a command's edit for what that changed.
fn named_by<'a>(
    context: &'a BoundContext,
    args: &'a PushEditorChangesArgs,
) -> Result<impl Fn(&Path) -> bool + 'a> {
    let root = Path::new(&context.root);
    let named = expand_editor_changed_paths(args)?;
    Ok(move |path: &Path| {
        if let Some(changed) = &args.merged_from {
            return changed.contains_key(path);
        }
        let holds = |named: &PathBuf| {
            let named = absolutize_under(root, named);
            (named.strip_prefix(root)).map_or(true, |named| path.starts_with(named))
        };
        let service = services_for_snapshot_paths(context, &HashSet::from([path.to_path_buf()]));
        named.is_empty()
            || named.iter().any(holds)
            || service
                .iter()
                .any(|service| args.services.contains(service))
    })
}

/// The stores that a command's edit `changed`, as the files have them with the
/// defaults that their silence means: what `project` holds as Studio does, as
/// the push before `left` that alone, is no part of the edit.
fn stores_of_edit(
    synced: &SyncedFiles,
    [files_alone, project, studio]: [&ProjectSnapshot; 3],
    changed: &crate::editor::types::ReplacedFiles,
    left: &LeftAlone,
) -> Result<ProjectSnapshot> {
    let mut stores = ProjectSnapshot::default();
    for path in changed.keys().filter(|path| is_store_path(path)) {
        let entry = |side: &ProjectSnapshot| side.entries.get(path).cloned();
        let mut store = entry(project);
        if left.changed.contains(path) {
            store = entry(files_alone);
            if let (Some(alone), Some(last), Some(held)) =
                (&store, synced.kept(path), studio.entries.get(path))
                && let Some(told) =
                    super::silence::with_own_defaults(alone, &SnapshotEntry::File(last), held)?
            {
                store = Some(told);
            }
        }
        stores
            .entries
            .extend(store.map(|store| (path.clone(), store)));
    }
    Ok(stores)
}

/// The scripts of a push that leaves work of the files in their stores unsent.
struct ScriptsBeside<'a> {
    files: &'a SyncedFiles,
    project: &'a ProjectSnapshot,
    studio: &'a ProjectSnapshot,
    /// What a command's edit found, where the push is of one.
    changed: Option<&'a crate::editor::types::ReplacedFiles>,
    /// Whether the push is for a script file.
    sends: &'a dyn Fn(&Path) -> bool,
}

impl ScriptsBeside<'_> {
    /// Puts the scripts of the stores `settled` where these have them, which is
    /// not where the files do if the work left out names or places something
    /// above one: in `both` those the push sends with their text and the others
    /// with the last sync's, in `baseline` what the push goes out from. Gives
    /// all the files that this is about as both sides hold them after it.
    fn settle(
        &self,
        settled: &BTreeMap<PathBuf, FileBytes>,
        [both, baseline]: [&mut ProjectSnapshot; 2],
    ) -> Result<SettledFiles> {
        let (synced, project) = (&self.files.hashes, &self.project.entries);
        let mut scripts = SettledFiles::new();
        for (path, held) in settled {
            let (Some(SnapshotEntry::File(now)), Some(last)) =
                (project.get(path), self.files.kept(path))
            else {
                continue;
            };
            let before = self.changed.and_then(|changed| changed.get(path));
            let before = before.and_then(Option::as_ref);
            if hold_same_scripts(held, now)
                && before.is_none_or(|before| hold_same_scripts(&last, before))
            {
                continue;
            }
            let named = |store: &[u8], holds: &dyn Fn(&Path) -> bool| {
                let store = SnapshotEntry::file(store);
                let names = script_paths_of(&scripts_document(Some(&store))?, path)?;
                anyhow::Ok(paths_as_held(names, holds))
            };
            let here = |path: &Path| project.contains_key(path);
            let found = |path: &Path| match self.changed.and_then(|changed| changed.get(path)) {
                Some(held) => held.clone().map(SnapshotEntry::file),
                None => project.get(path).cloned(),
            };
            let now = named(now, &here)?;
            let last = named(&last, &|path| synced.contains_key(path))?;
            let is = named(held, &|path| synced.contains_key(path) || here(path))?;
            let was = match before {
                Some(before) => named(before, &|path| found(path).is_some())?,
                None => HashMap::new(),
            };
            let sends = |id: &String| match (now.get(id), self.changed) {
                (Some(file), Some(_)) => {
                    let was = was.get(id).and_then(|path| found(path));
                    !entries_equivalent(file, was.as_ref(), project.get(file))
                }
                (Some(file), None) => (self.sends)(file),
                (None, _) => was.contains_key(id),
            };
            let texts = is.iter().filter_map(|(id, script)| {
                let (file, stood) = (now.get(id), last.get(id));
                let text = file.and_then(|file| project.get(file));
                let had = stood.and_then(|stood| baseline.entries.get(stood));
                match (text, had) {
                    (Some(SnapshotEntry::File(text)), had) if had.is_none() || sends(id) => {
                        let digest = Some(sha256_hex(text));
                        Some((script.clone(), SnapshotEntry::File(text.clone()), digest))
                    }
                    // The push takes its file away.
                    (None, _) if sends(id) => None,
                    (_, Some(had)) => {
                        Some((script.clone(), had.clone(), synced.get(stood?).cloned()))
                    }
                    _ => None,
                }
            });
            let texts = texts.collect::<Vec<_>>();
            for (id, stood) in last.iter().filter(|(id, _)| sends(id)) {
                let found = was.get(id).and_then(|path| found(path));
                // A chosen script that Studio removed comes back.
                let comes_back = self.changed.is_none() && !self.studio.entries.contains_key(stood);
                match found {
                    Some(found) => _ = baseline.entries.insert(stood.clone(), found),
                    None if comes_back => _ = baseline.entries.remove(stood),
                    None => {}
                }
            }
            for script in now.values() {
                both.entries.remove(script);
            }
            let all = [&now, &last, &was].into_iter().flat_map(HashMap::values);
            scripts.extend(all.map(|script| (script.clone(), None)));
            for (script, text, digest) in texts {
                both.entries.insert(script.clone(), text);
                scripts.insert(script, digest);
            }
        }
        Ok(scripts)
    }
}

/// Whether every file at `paths` is on both sides, and each store with the same
/// instances at the same places.
fn hold_the_same_places(sides: [&ProjectSnapshot; 2], paths: &HashSet<PathBuf>) -> bool {
    use crate::settings::bytecode::blocks::same_structure_frame;
    (paths.iter()).all(|path| match sides.map(|side| side.entries.get(path)) {
        [
            Some(SnapshotEntry::File(left)),
            Some(SnapshotEntry::File(right)),
        ] => !is_store_path(path) || same_structure_frame(left, right),
        _ => false,
    })
}

/// Whether two copies of a store say the same, with every reference by the same
/// path: they may spell a value otherwise, or lack what the engine works out.
fn say_the_same(left: &[u8], right: &[u8]) -> Result<bool> {
    use crate::settings::bytecode::blocks::{decode_rows_with_structure, values_unlike};
    use crate::settings::equivalence::{
        remove_reconciliation_derived_properties, settings_documents_equivalent,
    };
    if left == right {
        return Ok(true);
    }
    if !crate::settings::bytecode::blocks::same_structure_frame(left, right) {
        return Ok(false);
    }
    let unlike = values_unlike(left, right)?.unwrap_or_default();
    let rows = unlike.into_keys().collect::<Vec<_>>();
    let structure = SettingsBytecode::held_structure(left)?;
    let read = |store: &[u8]| -> Result<SettingsBytecode> {
        let held = decode_rows_with_structure(store, &structure.instances, &rows)?;
        let mut document = super::replacement::rows_read(structure.bare(), &rows, held, false)?;
        remove_reconciliation_derived_properties(&mut document);
        Ok(document)
    };
    let (left, right) = (read(left)?, read(right)?);
    Ok(settings_documents_equivalent(&left, &right)
        && super::named_otherwise(&left, &[&right]).is_empty())
}

/// The files at the `differences` that are `sent` as they are, and the others
/// as Studio has them.
fn files_beside(
    [files_alone, project, aligned]: [&ProjectSnapshot; 3],
    differences: &HashSet<PathBuf>,
    sent: impl Fn(&Path) -> bool,
    mut prepared: HashMap<PathBuf, PreparedEditorSettingsChange>,
    left: &LeftAlone,
) -> Result<MergedEdits> {
    let (named, unnamed) =
        (differences.iter().cloned()).partition::<HashSet<_>, _>(|path| sent(path));
    let mut merged = project.clone();
    for path in &unnamed {
        let there = aligned.entries[path].clone();
        merged.entries.insert(path.clone(), there);
    }
    prepared.retain(|path, _| !unnamed.contains(path));
    let own = own_changes([files_alone, project], &merged, (&left.new, left))?;
    let changes = MergeChanges {
        editor: left.changed.union(&unnamed).cloned().collect(),
        studio: named,
        ..Default::default()
    };
    let left_unsent = left.changed.iter().filter(|path| !is_store_path(path));
    Ok(MergedEdits {
        merged,
        changes,
        prepared,
        unsent: left_unsent.chain(&unnamed).cloned().collect(),
        own,
        unnamed: unnamed.into_iter().collect(),
        ..Default::default()
    })
}

/// Has each store of `merged` at `paths` that says what `side` does be its very
/// bytes, by which the next pull knows it.
fn keep_the_bytes_of<'a>(
    side: &ProjectSnapshot,
    paths: impl IntoIterator<Item = &'a PathBuf>,
    merged: &mut ProjectSnapshot,
) -> Result<()> {
    for path in paths.into_iter().filter(|path| is_store_path(path)) {
        if let Some(SnapshotEntry::File(held)) = merged.entries.get_mut(path)
            && let Some(SnapshotEntry::File(told)) = side.entries.get(path)
            && say_the_same(held, told)?
        {
            held.clone_from(told);
        }
    }
    Ok(())
}

/// Has the `last` sync be as the `files` at the paths that a push leaves `aside`, and have
/// nothing of what went with a store among these: it says as little as the store.
fn leave_aside(last: &mut ProjectSnapshot, files: &ProjectSnapshot, aside: [&[PathBuf]; 3]) {
    let has_file = |path: &Path| files.entries.contains_key(path);
    let aside = || aside.into_iter().flatten();
    let lost = aside()
        .filter(|path| is_store_path(path) && !has_file(path) && last.entries.contains_key(*path));
    let lost = lost.cloned().collect::<Vec<_>>();
    let went = gone_with_stores(&lost, last.entries.keys(), &has_file);
    let went = went.filter(|path| !is_store_path(path)).cloned();
    for path in went.collect::<Vec<_>>() {
        last.entries.remove(&path);
    }
    for path in aside() {
        match files.entries.get(path) {
            Some(entry) => last.entries.insert(path.clone(), entry.clone()),
            None => last.entries.remove(path),
        };
    }
}

/// What a push of the file edits sends where Studio changed too: the merge
/// from the last sync, or nothing where both changed the same thing in a file
/// that `args` name. One that `replace`s all of Studio leaves it the scripts
/// that have files, and each push leaves it what stands in the stores the
/// files `lost`. `None` where Studio keeps nothing of its own. What the push
/// before `left` alone still is, and `project`, which is `files_alone` else,
/// holds it as Studio does and has the defaults that the silence of the stores
/// `told` means (`with_defaults_told`). `aligned` is `studio` with the ids of the files'
/// (`with_the_files_ids`). The last sync had these empty `folders`, which one
/// side alone has.
pub(super) fn edits_over_studio(
    context: &BoundContext,
    files: &SyncedFiles,
    [files_alone, project, studio, aligned]: [&ProjectSnapshot; 4],
    differences: &HashSet<PathBuf>,
    prepared: &mut HashMap<PathBuf, PreparedEditorSettingsChange>,
    (replace, lost, left, told, folders): (bool, &[PathBuf], &LeftAlone, &[PathBuf], &[PathBuf]),
    args: &PushEditorChangesArgs,
) -> Result<Option<FileEdits>> {
    let has_file = |path: &Path| project.entries.contains_key(path);
    let mut whole = with_kept_scripts(project, prepared, &has_file)?;
    if replace {
        // A comparison prepares no change for a store the files lack.
        let lacks = |path: &&PathBuf| {
            is_store_path(path) && !has_file(path) && !prepared.contains_key(*path)
        };
        let cleared = (differences.iter().filter(lacks))
            .map(|path| {
                let previous = settings_document(aligned.entries.get(path))?;
                let current = settings_document(None)?;
                Ok((
                    path.clone(),
                    PreparedEditorSettingsChange { previous, current },
                ))
            })
            .collect::<Result<_>>()?;
        let files = whole.as_ref().unwrap_or(project);
        whole = with_kept_scripts(files, &cleared, &has_file)?.or(whole);
    }
    let kept = |path: &&PathBuf| {
        (whole.as_ref()).is_some_and(|whole| whole.entries.get(*path) != project.entries.get(*path))
    };
    let mut kept = (differences.iter().filter(kept))
        .chain(lost)
        .cloned()
        .collect::<Vec<_>>();
    let rules = rules_of_instances(Path::new(&context.root))?;
    if replace && kept.is_empty() && told.is_empty() && rules.is_none() {
        return Ok(None);
    }
    kept.extend(gone_with_stores(lost, files.hashes.keys(), &has_file).cloned());
    let (mut baseline, studio_unchanged) = if replace {
        (studio.clone(), true)
    } else {
        last_sync(context, (files, left), (project, aligned), differences)?
    };
    let had = (folders.iter()).map(|path| (path.clone(), SnapshotEntry::Directory));
    baseline.entries.extend(had);
    unkept::leave_unsent(files, (project, aligned), differences, &mut baseline)?;
    // Work in the files that nobody sent stays out of a command's edit.
    let mut settled = match (&args.merged_from, &args.sent_edit) {
        (Some(changed), Some(edit)) => {
            let stores = stores_of_edit(files, [files_alone, project, studio], changed, left)?;
            edit.settled_beside_work(Path::new(&context.root), files, &stores)?
        }
        _ => BTreeMap::new(),
    };
    settled.retain(|path, _| differences.contains(path));
    let names = named_by(context, args)?;
    let sends_parts = args.merged_from.is_none() && args.sends_parts_of_stores();
    let by_id = args.chooses_by_id();
    let only_named =
        args.only_named || args.merged_from.is_some() || !args.target_properties.is_empty();
    let (mut stayed, mut replaced) = (Vec::new(), Vec::new());
    for path in differences.iter().filter(|path| !is_source_path(path)) {
        let last = baseline.entries.get(path).or(aligned.entries.get(path));
        let sides = last.zip(project.entries.get(path));
        let is_part = sends_parts && is_store_path(path) && names(path);
        let part = sides.filter(|_| is_part);
        let there = aligned.entries.get(path).filter(|_| by_id);
        let part = match (part, there) {
            (
                Some((SnapshotEntry::File(last), SnapshotEntry::File(now))),
                Some(SnapshotEntry::File(there)),
            ) => {
                let mut part = ChosenPart::of([last, now, there], args)?;
                replaced.append(&mut part.places);
                let last = SnapshotEntry::file(part.last);
                baseline.entries.insert(path.clone(), last);
                part.both
            }
            (Some(sides), _) => part_of_change(sides.into(), args)?,
            (None, _) => None,
        };
        if let Some(part) = part {
            settled.insert(path.clone(), part);
        }
    }
    let sides = [&baseline, project, aligned];
    let mut out = KeptOut::of(context, rules.as_deref(), sides, (&settled, differences))?;
    settled.append(&mut out.stores);
    let mut both = Cow::Borrowed(project);
    let mut scripts = SettledFiles::new();
    if !settled.is_empty() {
        let beside = ScriptsBeside {
            files,
            project,
            studio,
            changed: args.merged_from.as_deref(),
            sends: &|path| !out.scripts.contains(path) && (!only_named || names(path)),
        };
        scripts = beside.settle(&settled, [both.to_mut(), &mut baseline])?;
    }
    let stores = lost.iter().filter(|_| replace);
    lost_stores::name_scripts_as_studio(&mut both, files, aligned, stores)?;
    for (path, store) in &settled {
        let store = SnapshotEntry::file(store.clone());
        both.to_mut().entries.insert(path.clone(), store);
    }
    stayed.extend(out.put_back(&mut both, &baseline, |path| scripts.contains_key(path)));
    kept.extend_from_slice(&stayed);
    let sent = (differences.iter()).filter(|path| !out.scripts.contains(*path));
    for path in sent.filter(|path| is_source_path(path)) {
        // The removal of a script is no part of the push.
        let is_settled = scripts.contains_key(path);
        let stays = args.upsert_instances_only || args.merged_from.is_some() && !names(path);
        if stays
            && !is_settled
            && !project.entries.contains_key(path)
            && baseline.entries.remove(path).is_some()
        {
            kept.push(path.clone());
            stayed.push(path.clone());
        }
        // A chosen script that Studio removed comes back.
        if by_id && !is_settled && names(path) && !studio.entries.contains_key(path) {
            baseline.entries.remove(path);
        }
    }
    let names = |path: &Path| scripts.contains_key(path) || names(path);
    let mut differences = Cow::Borrowed(differences);
    if !scripts.is_empty() {
        differences.to_mut().extend(scripts.keys().cloned());
    }
    let differences = &*differences;
    let found = args.merged_from.iter().flat_map(|files| files.iter());
    for (path, held) in found.filter(|(path, _)| !scripts.contains_key(*path)) {
        let edit = (args.sent_edit.as_ref()).filter(|_| settled.contains_key(path));
        let last = edit.map(|edit| edit.held_before(Path::new(&context.root), files, path));
        let last = last.transpose()?;
        match last.as_ref().unwrap_or(held) {
            Some(bytes) => {
                let held = SnapshotEntry::file(bytes.clone());
                baseline.entries.insert(path.clone(), held)
            }
            None => baseline.entries.remove(path),
        };
    }
    let source = Path::new(&context.source);
    let given = match replace {
        true => None,
        false => {
            let named = |file: &Path| !only_named || names(file);
            let had = |path: &Path| files.hashes.contains_key(path);
            with_stores_never_had(
                source,
                &had,
                (&both, studio),
                (differences, folders),
                &named,
            )?
        }
    };
    for store in given.iter().flat_map(|(_, stores)| stores) {
        let held = studio.entries[store].clone();
        baseline.entries.insert(store.clone(), held);
        kept.push(store.clone());
    }
    let is_all = args
        .merged_from
        .as_ref()
        .map_or(!args.only_named, |changed| {
            let as_synced = |(path, held): (&PathBuf, &Option<Vec<u8>>)| {
                let held = held.clone().map(SnapshotEntry::file);
                held_at_last_sync(files, path, held.as_ref())
            };
            differences.iter().all(|path| changed.contains_key(path))
                && changed.iter().all(as_synced)
        });
    let own = match (&args.merged_from, &args.sent_edit) {
        (Some(_), Some(edit)) => edit.with_own_values(Path::new(&context.root), &both)?,
        _ => None,
    };
    let is_named = !only_named || differences.iter().all(|path| names(path));
    let is_plain = own.is_none() && settled.is_empty() && out.scripts.is_empty();
    let is_all = is_all && is_named && is_plain;
    // The files' edits of a store go beside what `left` says of it.
    let left_unsent = left.changed.iter().filter(|path| !is_store_path(path));
    // A merge finds where the target of a reference stands that the files name
    // by another path than Studio.
    let is_named_otherwise = |path: &PathBuf| {
        (prepared.get(path)).is_some_and(|change| {
            !super::named_otherwise(&change.current, &[&change.previous]).is_empty()
        })
    };
    // Nor does it need one where it sends the files it names and the others
    // stand as Studio has them, unless an edit moved something between them.
    let is_of_files = is_plain && args.only_named && args.merged_from.is_none();
    let whole_files = is_of_files && !by_id && !sends_parts && !args.upsert_instances_only;
    let names_all = is_all || whole_files && hold_the_same_places([project, aligned], differences);
    let loses_class = |path: &PathBuf| config::names_its_folder(path) && !has_file(path);
    if studio_unchanged
        && names_all
        && kept.is_empty()
        && told.is_empty()
        && !differences.iter().any(is_named_otherwise)
        && !differences.iter().any(loses_class)
    {
        if is_all && left.changed.is_empty() {
            return Ok(None);
        }
        let sent = |path: &Path| is_all || names(path);
        let sides = [files_alone, project, aligned];
        let edits = files_beside(sides, differences, sent, std::mem::take(prepared), left)?;
        return Ok(Some(FileEdits::Merged(Box::new(edits))));
    }
    // A merge knows an instance's script file by its place.
    let ordered = studio_order::in_order_of_the_files(&both, aligned)?;
    let (ordered, moved) = ordered.unzip();
    let editor = (given.as_ref().or(own.as_ref())).map_or(&*both, |(files, _)| files);
    let merge = |baseline: &ProjectSnapshot| {
        let sides = SnapshotSides {
            baseline: Some(baseline),
            editor,
            studio: ordered.as_ref().unwrap_or(studio),
            paired: (std::ptr::eq(editor, project) && ordered.is_none()).then_some(&*prepared),
            aligned: Some(ordered.as_ref().unwrap_or(aligned)),
            lost: &[],
            circles: &[],
            beside: None,
        };
        let mut merge =
            merge_snapshot_sides(&sides, ConflictPreference::None.into(), Some(differences))?;
        // Only Studio's side of a lost store can stand, so a push does not ask.
        (merge.1).retain(|conflict| conflict.kind != ConflictKind::Store);
        Ok::<_, anyhow::Error>(merge)
    };
    let (mut merged, mut conflicts, mut changes) = merge(&baseline)?;
    let mut undecided = Vec::new();
    for conflict in &conflicts {
        let path = PathBuf::from(&conflict.path);
        if names(&path) {
            undecided.clear();
            break;
        }
        undecided.push(path);
    }
    undecided.sort();
    undecided.dedup();
    let is_given = |path: &PathBuf| given.iter().any(|(_, stores)| stores.contains(path));
    let mut unnamed = (changes.studio.iter())
        .filter(|path| only_named && !names(path) && !is_given(path))
        .cloned()
        .collect::<Vec<_>>();
    let mut placed = Vec::new();
    for store in undecided.iter().filter(|path| is_store_path(path)) {
        placed.extend(scripts_placed_by(store, [&baseline, &both])?);
    }
    placed.retain(|path| !undecided.contains(path));
    if !undecided.is_empty() || !unnamed.is_empty() {
        leave_aside(&mut baseline, &both, [&undecided, &placed, &unnamed]);
        let found = conflicts.into_iter().map(|conflict| conflict.id);
        let found = found.collect::<HashSet<_>>();
        (merged, conflicts, changes) = merge(&baseline)?;
        // What the files alone have in a store that stays behind was never
        // removed in Studio.
        conflicts.retain(|conflict| {
            conflict.kind != ConflictKind::Reference || found.contains(&conflict.id)
        });
        kept.extend(undecided.iter().chain(&placed).chain(&unnamed).cloned());
    }
    unnamed.extend(stayed);
    if let Some(moved) = moved {
        (changes.aligned_studio).retain(|path, _| !moved.contains(path));
    }
    let there = ordered.as_ref().unwrap_or(aligned);
    keep_the_bytes_of(there, &kept, &mut merged)?;
    keep_the_bytes_of(&both, &changes.studio, &mut merged)?;
    if !conflicts.is_empty() {
        let known = |held: &Conflict| files.hashes.contains_key(Path::new(&held.path));
        let synced = conflicts.iter().any(known);
        return Ok(Some(FileEdits::Held { conflicts, synced }));
    }
    changes.editor.extend(kept.iter().cloned());
    changes
        .editor
        .extend(own.into_iter().flat_map(|(_, stores)| stores));
    changes.editor.extend(left.changed.iter().cloned());
    changes.editor.retain(|path| {
        let entry = merged.entries.get(path).or(project.entries.get(path));
        !matches!(entry, Some(SnapshotEntry::Directory))
    });
    // A folder that stays for what nobody sent is none that goes.
    changes.studio.retain(|path| {
        let stays = matches!(project.entries.get(path), Some(SnapshotEntry::Directory));
        !stays || merged.entries.contains_key(path)
    });
    if changes.editor.is_empty() && settled.is_empty() {
        return Ok(None);
    }
    // The same script in the other form of its file is no change of Studio's.
    let as_here = |path: &PathBuf| {
        let Some(other) = other_file_form(path) else {
            return false;
        };
        [[path, &other], [&other, path]]
            .iter()
            .any(|[here, there]| {
                let here = both.entries.get(*here);
                here.is_some() && here == merged.entries.get(*there)
            })
    };
    let removed_here = (changes.editor.iter()).filter(|path| {
        !both.entries.contains_key(*path) && !held_at_last_sync(files, path, None) && !as_here(path)
    });
    let own = (changes
        .editor
        .difference(&removed_here.clone().cloned().collect()))
    .filter(|path| !as_here(path) && (!left.changed.contains(*path) || left.new.contains(*path)))
    .filter(|path| {
        ![&undecided, &placed, &unnamed]
            .iter()
            .any(|left| left.contains(path))
    })
    .cloned()
    .collect();
    let own = own_changes([files_alone, &both], &merged, (&own, left))?;
    // Of what no sync knows none tells whose change it is, unless the files got
    // it back as they had it.
    let is_back = |path: &PathBuf| {
        let last = baseline.entries.get(path);
        last.is_some() && last == both.entries.get(path)
    };
    let never =
        |path: &&PathBuf| !files.hashes.contains_key(*path) && !as_here(path) && !is_back(path);
    let unsent = (removed_here.chain(&kept))
        .chain(left_unsent)
        .chain(changes.editor.iter().filter(never))
        .cloned()
        .collect();
    Ok(Some(FileEdits::Merged(Box::new(MergedEdits {
        merged,
        changes,
        unsent,
        own,
        undecided,
        placed,
        unnamed,
        settled,
        scripts,
        replaced,
        ..Default::default()
    }))))
}

impl FileEdits {
    /// Has the stores with one of the `patches` compared anew: what was
    /// prepared beside it lacks its values.
    pub(super) fn beside(mut self, patches: &super::push_flow::BulkPatches) -> Self {
        if let Self::Merged(edits) = &mut self {
            (edits.prepared).retain(|path, _| !patches.contains_key(path));
        }
        self
    }

    /// Sends the edits and answers, with the push's summary, what Studio holds
    /// after it where the push says so.
    pub(super) fn push(
        self,
        context: &BoundContext,
        bridge: &BridgeServer,
        push: EditsPush<'_>,
        tracking: &mut StudioTrackingGuardRelease<'_>,
    ) -> Result<(Map<String, Value>, Option<Held>)> {
        match self {
            Self::Merged(edits) => edits.push(context, bridge, push, tracking),
            Self::Held { conflicts, synced } => {
                let paths = conflicts
                    .iter()
                    .map(|conflict| conflict.path.clone().into());
                let services = services_for_snapshot_paths(context, &paths.collect());
                let answer = unsent_answer((&conflicts, synced), &services);
                let held = push
                    .held
                    .map(|studio| (push.left, studio.clone(), FilesLeft::Other));
                Ok((answer, held))
            }
        }
    }
}

impl MergedEdits {
    fn push(
        mut self,
        context: &BoundContext,
        bridge: &BridgeServer,
        mut push: EditsPush<'_>,
        tracking: &mut StudioTrackingGuardRelease<'_>,
    ) -> Result<(Map<String, Value>, Option<Held>)> {
        let mut own = std::mem::take(&mut self.own);
        let told = std::mem::take(&mut push.left.told).into_iter();
        for (path, told) in told.filter(|(path, _)| !push.left.new.contains(path)) {
            own.or_insert(path, told);
        }
        let paths = push.stage.publish_paths().to_vec();
        let links = (self.changes.editor.iter())
            .filter(|path| {
                matches!(
                    self.merged.entries.get(*path),
                    Some(SnapshotEntry::Symlink { .. })
                )
            })
            .map(PathBuf::as_path);
        let links = super::push_plan::link_message(Path::new(&context.root), links);
        let undecided = (!self.undecided.is_empty()).then(|| {
            let is_there = |path: &&PathBuf| push.project.entries.contains_key(*path);
            let placed = (self.placed.iter().filter(is_there).cloned()).collect::<Vec<_>>();
            let placed = match placed.is_empty() {
                true => String::new(),
                false => format!(", nor {}", super::conflict::named_paths(&placed)),
            };
            format!(
                "Both sides changed {} since the last sync, and nothing of that was sent{placed}; `rbx ps` lists what to decide.",
                super::conflict::named_paths(&self.undecided)
            )
        });
        let sends_all = undecided.is_none() && self.unnamed.is_empty() && self.settled.is_empty();
        let replaced = std::mem::take(&mut self.replaced);
        let (mut summary, held) = self.send(context, bridge, push, tracking)?;
        let paths = (&*paths, summary.contains_key("unchanged"));
        let own_note = untold_changes(context, bridge, paths, &own)?;
        if paths.1 && (own_note.is_some() || undecided.is_some()) {
            summary.insert(NOTHING_SENT.into(), json!(true));
        }
        let replaced = Some(replaced).filter(|_| summary.contains_key("historyId"));
        let replaced = replaced.and_then(|places| super::push_flow::replaced_note(&places));
        let notes = [undecided, own_note, replaced, links];
        let note = notes.into_iter().flatten().collect::<Vec<_>>().join(" ");
        if !note.is_empty() {
            summary.insert("note".into(), json!(note));
        }
        let held = held.map(|(mut left, studio, as_pulled)| {
            left.told = own;
            let files = match (sends_all, as_pulled) {
                (false, _) => FilesLeft::Unsent,
                (true, true) => FilesLeft::AsPulled,
                (true, false) => FilesLeft::Other,
            };
            (left, studio, files)
        });
        Ok((summary, held))
    }

    fn send(
        self,
        context: &BoundContext,
        bridge: &BridgeServer,
        push: EditsPush<'_>,
        tracking: &mut StudioTrackingGuardRelease<'_>,
    ) -> Result<(Map<String, Value>, Option<Left>)> {
        let Self {
            mut merged,
            mut changes,
            mut prepared,
            unsent,
            settled,
            scripts,
            ..
        } = self;
        let EditsPush {
            stage,
            project,
            studio,
            aligned,
            held,
            beside,
            as_synced,
            left,
            guard,
            link_enforcement,
            bulk_stores,
            takes_as_held,
            composed,
            mut args,
        } = push;
        let root = Path::new(&context.root);
        let (mut plan, prepared_documents) = super::coordinator::build_reconcile_push_plan(
            context,
            (&merged, [aligned, studio], &merged),
            &mut changes,
            (link_enforcement, bulk_stores, takes_as_held),
            &mut prepared,
            &mut args,
            Some(guard),
        )?;
        (plan.changed_paths).extend(stage.lacked_folders(studio, &merged)?);
        let state = pair_state(context, bridge)?.state;
        if plan.is_empty() {
            let (order, sides) = (
                studios_order(&merged, aligned, &HashMap::new())?,
                [&merged, studio],
            );
            let order = studio_order::keep_order_taken(&state, order, sides, Took::PUSH)?;
            let paths = (stage.publish_paths(), &*unsent);
            remember_sent(context, bridge, paths, project, (&settled, scripts))?;
            let summary = Map::from_iter([
                ("ok".into(), json!(true)),
                ("unchanged".into(), json!(true)),
            ]);
            let left = LeftAlone::beside(project, &mut merged, &order, changes.editor)?;
            let as_pulled = merged.unlike(studio).next().is_none();
            return Ok((summary, Some((left, merged, as_pulled))));
        }
        plan.order.extend(beside);
        let order = plan.order.clone();
        let saved_fields = args.saved_fields.clone();
        let source = args.project.src_root.clone();
        let mut kept = changes.studio.clone();
        let mut before = as_synced(&mut kept, &settled)?;
        for (path, both) in settled.iter().filter(|_| args.sent_edit.is_none()) {
            if let (Some(SnapshotEntry::File(now)), Some(SnapshotEntry::File(last))) =
                (project.entries.get(path), before.entries.get(path))
            {
                let undone = studio_store_after(now, [both, last], (path, Took::PUSH))?;
                let undone = SnapshotEntry::file(undone);
                before.to_mut().entries.insert(path.clone(), undone);
            }
        }
        let mut history =
            history::SyncHistory::begin_push(root, &source, &before, &kept, &mut args)?;
        let mut staged = changes.studio.clone();
        staged.extend(supporting_settings_scopes(context, &changes.studio)?);
        let staged = (staged, &*plan.changed_paths);
        let virtual_files = push_flow::stage_sent_paths(stage, staged, &merged, composed)?;
        let values = push_flow::ValuesAlone::of(&plan, (&merged, aligned));
        let has_adapters =
            (stage.loaded.as_ref()).is_some_and(|loaded| !loaded.project.adapters.is_empty());
        // Studio's own changes stay the ones that the files lack.
        args.inline_release_tracking = push_flow::inline_release_tracking(
            &plan,
            json!({}),
            tracking,
            composed && has_adapters,
            link_enforcement.is_some(),
        );
        let StagedPushResult {
            generated,
            read,
            mut summary,
        } = push_staged_project(
            context,
            stage,
            bridge,
            StagedPushRequest {
                plan,
                studio,
                prepared_documents,
                virtual_files,
                guard: Some(guard),
                args,
                expected_project: Some(project),
                kept_stores: changes.editor.clone(),
                merged: Some(&mut merged),
            },
        )?;
        if let Some(released) = summary.remove("_inlineReleaseResult") {
            apply_release_tracking_result(guard, tracking, &released);
        }
        if push_applied_nothing(&summary) {
            return Ok((summary, held.map(|studio| (left, studio.clone(), false))));
        }
        let took = Took::told(false, Some(&mut summary));
        let order = studio_order::keep_order_taken(&state, order, [&merged, aligned], &took)?;
        let mut held = project.clone();
        for (path, now) in &generated.entries {
            held.entries.insert(path.clone(), now.clone());
            if !changes.editor.contains(path) {
                merged.entries.insert(path.clone(), now.clone());
            }
        }
        let written = generated.entries.keys().cloned().collect();
        apply_snapshot_paths(&stage.project_root, &written, &merged)?;
        history.note_studio(&changes.editor, [&held, &merged])?;
        history.commit_push(project, &generated, &mut summary)?;
        crate::editor::sync::finish_committed_saved_fields(
            saved_fields.as_deref(),
            root,
            bridge,
            &mut summary,
        );
        let pending = super::coordinator::deferred_fields(&summary)?;
        if push_flow::awaits_recovery(&summary) {
            summary.insert("verified".into(), json!(false));
            return Ok((summary, None));
        }
        let reopened = reopened_push_context(context, &summary)?;
        let _selection = reopened.as_ref().map(bound_context::select_for_thread);
        let context = reopened.as_ref().unwrap_or(context);
        if reopened.is_some() {
            tracking.guard_id = None;
            pin_edit_runtime(context, bridge)?;
        }
        let sent = changes
            .studio
            .into_iter()
            .filter(|path| !verify::only_a_folder(studio, &merged, path))
            .chain(generated.entries.keys().cloned())
            .collect::<HashSet<_>>();
        let unverified = push_flow::zero_capture_verification_paths(
            context,
            &summary,
            &read,
            &sent,
            None,
            None,
            has_adapters,
            reopened.is_some(),
        );
        if !unverified.is_empty() {
            let services = services_for_snapshot_paths(context, &unverified);
            let pushed = composed.then_some(stage);
            let (readback, mut captured, _) =
                capture_push_readback(context, bridge, &services, &source, pushed, None, false)?;
            if let Some(enforcement) = link_enforcement {
                pack_read_only_link_scripts_with(enforcement, root, &merged, &mut captured)?;
            }
            studio_order::refer_as_sent(&order, &merged, &mut captured)?;
            let unkept = unkept::verified_push(
                context,
                (bridge, &readback),
                (studio, &merged),
                &mut captured,
                &unverified,
                &pending,
            )?;
            unkept::settle(context, bridge, &mut summary, unkept)?;
        }
        if !pending.is_empty() {
            summary.insert("verified".into(), json!(false));
            return Ok((summary, None));
        }
        let paths = (stage.publish_paths(), &*unsent);
        remember_sent(context, bridge, paths, &held, (&settled, scripts))?;
        if reopened.is_some() || !stores_tell_scripts(root, project, &merged, &sent)? {
            return Ok((summary, None));
        }
        let left = LeftAlone::beside(&held, &mut merged, &order, changes.editor)?;
        let as_pulled = generated.entries.is_empty()
            && read.is_empty()
            && unverified.is_empty()
            && !push_flow::summary_has_pending_or_unsupported(&summary)
            && (values.landed(&summary) || sources_alone_as_pulled(studio, &merged, &summary));
        Ok((summary, Some((left, merged, as_pulled))))
    }
}

/// Whether Studio's stores that the `files` lack, which `held` has as they were
/// before a push, tell of the scripts there as it `sent` them.
fn stores_tell_scripts(
    root: &Path,
    files: &ProjectSnapshot,
    held: &ProjectSnapshot,
    sent: &HashSet<PathBuf>,
) -> Result<bool> {
    let lost = (held.entries.keys())
        .filter(|path| is_store_path(path) && !files.entries.contains_key(*path));
    for (store, folder) in super::common_state::script_folders(root, lost) {
        let scripts = (sent.iter())
            .filter(|path| is_source_path(path) && path.starts_with(&folder))
            .collect::<Vec<_>>();
        if scripts.is_empty() {
            continue;
        }
        let named = script_paths_by_settings_id(&held.entries, store)?;
        let named = named.into_values().collect::<HashSet<_>>();
        let tells = |path: &&PathBuf| named.contains(*path) == held.entries.contains_key(*path);
        if !scripts.iter().all(tells) {
            return Ok(false);
        }
    }
    Ok(true)
}
