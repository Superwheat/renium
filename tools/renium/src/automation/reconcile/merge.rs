use super::common_state::with_ids_since;
use super::file_edits::is_lost_text;
use super::kept_scripts::{with_kept_scripts, with_moved_scripts, with_synced_scripts};
use super::lost_files::LostFiles;
use super::lost_stores::are_script_and_folder;
use super::moves_across::{Misplaced, MovedAcross, holds_each_once, shares_ids, studio_moved};
use super::unlike_rows::unlike_rows;
use super::*;
use crate::editor::twins::files_of_name;
use crate::snapshot::export::is_store_path;
use crate::system::files::{normalized_child_stem_key, sanitized_name};
use std::ffi::OsStr;

#[cfg(test)]
pub(crate) fn merge_snapshots(
    baseline: Option<&ProjectSnapshot>,
    editor: &ProjectSnapshot,
    studio: &ProjectSnapshot,
    preference: ConflictPreference,
) -> Result<(ProjectSnapshot, Vec<Conflict>)> {
    let (merged, conflicts, _) =
        merge_snapshots_with_changes(baseline, editor, studio, preference, None)?;
    Ok((merged, conflicts))
}

/// Merges the files and Studio against the last sync. Each conflict takes
/// the side its decision names, else the preference's; the ones left are
/// returned open. A decision that names no conflict of this comparison, or
/// one no side can be chosen for, fails the merge with
/// [`RefusedDecisions`]. A decision whose conflict other decisions made
/// moot is reported in the changes, with those decisions.
pub(crate) fn merge_snapshots_with_changes(
    baseline: Option<&ProjectSnapshot>,
    editor: &ProjectSnapshot,
    studio: &ProjectSnapshot,
    decisions: impl Into<ConflictDecisions>,
    known_differences: Option<&HashSet<PathBuf>>,
) -> Result<(ProjectSnapshot, Vec<Conflict>, MergeChanges)> {
    let sides = SnapshotSides {
        baseline,
        editor,
        studio,
        paired: None,
        aligned: None,
        lost: &[],
        circles: &[],
        beside: None,
    };
    merge_snapshot_sides(&sides, decisions.into(), known_differences)
}

pub(crate) fn merge_snapshot_sides(
    sides: &SnapshotSides<'_>,
    decisions: ConflictDecisions,
    known_differences: Option<&HashSet<PathBuf>>,
) -> Result<(ProjectSnapshot, Vec<Conflict>, MergeChanges)> {
    let last = with_synced_scripts(sides)?;
    let sides = &SnapshotSides {
        baseline: last.as_ref().or(sides.baseline),
        ..*sides
    };
    let merge = merge_sides_with_scripts(sides, decisions.clone(), known_differences)?;
    let (merged, _, changes) = &merge;
    let (files, studio) = (&sides.editor.entries, &sides.studio.entries);
    let is_dropped = |path: &&PathBuf| {
        is_source_path(path) && !merged.entries.contains_key(*path) && files.contains_key(*path)
    };
    let dropped = (changes.editor.iter().filter(is_dropped)).collect::<HashSet<_>>();
    if dropped.is_empty() {
        return Ok(merge);
    }
    let given = with_moved_scripts(sides, &dropped)?;
    let drops_file = dropped.iter().any(|path| studio.contains_key(*path));
    if !drops_file && given.is_none() {
        return Ok(merge);
    }
    let editor = given.as_ref().unwrap_or(sides.editor);
    let mut prepared = HashMap::new();
    // A store that the files lost would hold those scripts alone.
    let is_lost = |path: &PathBuf| {
        let held = sides.baseline.map(|last| &last.entries);
        !files.contains_key(path) && held.is_some_and(|held| held.contains_key(path))
    };
    let stores = changes.studio.iter().filter(|path| is_store_path(path));
    for path in stores.filter(|path| drops_file && !is_lost(path)) {
        let current = settings_document(editor.entries.get(path))?;
        let mut previous = settings_document(studio.get(path))?;
        align_settings_ids_to_reference(&current, &mut previous);
        let change = PreparedEditorSettingsChange { previous, current };
        prepared.insert(path.clone(), change);
    }
    let has_file = |path: &Path| files.contains_key(path);
    let Some(files) = with_kept_scripts(editor, &prepared, &has_file)?.or(given) else {
        return Ok(merge);
    };
    let sides = SnapshotSides {
        editor: &files,
        paired: None,
        aligned: None,
        ..*sides
    };
    merge_sides_with_scripts(&sides, decisions, known_differences)
}

fn merge_sides_with_scripts(
    sides: &SnapshotSides<'_>,
    decisions: ConflictDecisions,
    known_differences: Option<&HashSet<PathBuf>>,
) -> Result<(ProjectSnapshot, Vec<Conflict>, MergeChanges)> {
    let lost = LostFiles::find(sides)?;
    let before = SnapshotSides {
        editor: lost.as_ref().map_or(sides.editor, |lost| &lost.files),
        ..*sides
    };
    let folders = lost.as_ref().map(|lost| &lost.scripts);
    let (mut merged, conflicts, mut changes) =
        merge_sides_with_stores(&before, folders, decisions, known_differences)?;
    if let Some(lost) = lost {
        lost.settle(sides, &mut merged, &mut changes)?;
    }
    super::lost_stores::drop_stores_of_libraries(sides, &mut merged, &mut changes)?;
    Ok((merged, conflicts, changes))
}

fn merge_sides_with_stores(
    sides: &SnapshotSides<'_>,
    folders: Option<&HashSet<String>>,
    decisions: ConflictDecisions,
    known_differences: Option<&HashSet<PathBuf>>,
) -> Result<(ProjectSnapshot, Vec<Conflict>, MergeChanges)> {
    let found = match with_lost_stores(sides)? {
        None => without_deleted_scripts(sides, folders)?,
        found => found,
    };
    let found = with_gone_classes(sides, with_gone_folders(sides, found)?)?;
    let Some(WithLostStores {
        baseline,
        files,
        lost,
        given,
    }) = found
    else {
        return merge_sides_across(sides, decisions, known_differences);
    };
    let differences =
        known_differences.map(|paths| paths.union(&given).cloned().collect::<HashSet<_>>());
    let with_lost = SnapshotSides {
        baseline: Some(&baseline),
        editor: &files,
        paired: None,
        aligned: None,
        lost: &lost,
        ..*sides
    };
    let (merged, conflicts, mut changes) =
        merge_sides_across(&with_lost, decisions, differences.as_ref())?;
    for path in given {
        let [is, was] = [&merged, sides.editor].map(|side| side.entries.get(&path));
        if entries_equivalent(&path, was, is) {
            changes.editor.remove(&path);
        } else {
            changes.editor.insert(path);
        }
    }
    Ok((merged, conflicts, changes))
}

fn merge_sides_across(
    sides: &SnapshotSides<'_>,
    decisions: ConflictDecisions,
    known_differences: Option<&HashSet<PathBuf>>,
) -> Result<(ProjectSnapshot, Vec<Conflict>, MergeChanges)> {
    let merge = |(follows_studio, asks_circles): (bool, bool), decisions| {
        let how = (follows_studio, asks_circles.then_some(&[][..]));
        merge_moves_across(sides, how, decisions, known_differences)
    };
    let stands = |merged: &Result<(ProjectSnapshot, _, MergeChanges)>| match merged {
        Ok((project, _, changes)) => {
            let is_once = !changes.stands_twice || shares_ids(sides)?;
            Ok(is_once && holds_each_once(sides, project)?)
        }
        Err(_) => anyhow::Ok(false),
    };
    let studio_crossed = studio_moved(sides, false)?;
    let beside_a_removal = studio_moved(sides, true)?;
    let first = (beside_a_removal, false);
    if !studio_crossed && !beside_a_removal {
        let merged = merge(first, decisions.clone());
        if merged.is_ok() {
            return merged;
        }
        let circled = merge((false, true), decisions);
        let asks = (circled.as_ref()).is_ok_and(|(_, asked, _)| !asked.is_empty());
        return if asks || stands(&circled)? {
            circled
        } else {
            merged
        };
    }
    let has_preference = decisions.preference != ConflictPreference::None;
    let is_decided = has_preference || !decisions.by_id.is_empty();
    // A preference would also decide what only this way asks about.
    if is_decided && !has_preference {
        let merged = merge(first, decisions.clone());
        let is_settled = (merged.as_ref()).is_ok_and(|(_, asked, _)| asked.is_empty());
        if is_settled && stands(&merged)? {
            return merged;
        }
    }
    // What is asked must not depend on the decisions, which name it.
    let ways = [(false, false), (false, true), (true, false), (true, true)];
    let mut found = Vec::new();
    for way in ways.into_iter().filter(|way| way.0 || !beside_a_removal) {
        let merged = merge(way, ConflictPreference::None.into());
        let Ok((_, asked, _)) = &merged else { continue };
        let asks = asked.len();
        if asks == 0 && !stands(&merged)? {
            continue;
        }
        found.push((way, asks, merged));
        if asks == 0 {
            break;
        }
    }
    found.sort_by_key(|(_, asks, _)| *asks);
    // Best where either side can be decided for, or else the files.
    let mut best = (0, 0);
    for (at, (way, asks, _)) in found.iter().enumerate() {
        let settled = |by: ConflictPreference| stands(&merge(*way, by.into()));
        let count = match asks {
            0 => 3,
            _ => {
                2 * usize::from(settled(ConflictPreference::Editor)?)
                    + usize::from(settled(ConflictPreference::Studio)?)
            }
        };
        if count > best.0 {
            best = (count, at);
        }
        if count == 3 {
            break;
        }
    }
    let (way, found) = match found.into_iter().nth(best.1) {
        Some((way, _, found)) => (way, Some(found)),
        None => (first, None),
    };
    let asked = decisions.by_id.keys().cloned().collect::<Vec<_>>();
    let merged = match found {
        Some(found) if !is_decided => return found,
        _ => merge(way, decisions),
    };
    let is_misplaced = match &merged {
        Ok((_, asked, _)) => asked.is_empty() && !stands(&merged)?,
        Err(error) => error.is::<Misplaced>(),
    };
    if !is_misplaced {
        return merged;
    }
    if asked.is_empty() {
        return Err(Misplaced.into());
    }
    Err(RefusedDecisions {
        reasons: Vec::new(),
        unknown: asked,
        open: Vec::new(),
    }
    .into())
}

/// `circles` has what both sides moved into one another, where that is looked for.
fn merge_moves_across(
    sides: &SnapshotSides<'_>,
    (follows_studio, circles): (bool, Option<&[Conflict]>),
    decisions: ConflictDecisions,
    known_differences: Option<&HashSet<PathBuf>>,
) -> Result<(ProjectSnapshot, Vec<Conflict>, MergeChanges)> {
    if !follows_studio {
        return merge_files_across(sides, circles, decisions, known_differences);
    }
    let turned = SnapshotSides {
        editor: sides.studio,
        studio: sides.editor,
        paired: None,
        aligned: None,
        ..*sides
    };
    let Some(moved) = MovedAcross::find(
        &turned,
        known_differences,
        (ConflictSide::Studio, circles.is_some()),
    )?
    else {
        return merge_files_across(sides, circles, decisions, known_differences);
    };
    let before = SnapshotSides {
        studio: &moved.files,
        paired: None,
        aligned: None,
        ..*sides
    };
    let (mut merged, mut conflicts, mut changes) = merge_files_across(
        &before,
        circles.map(|_| &*moved.circles),
        decisions,
        moved.differences.as_ref(),
    )?;
    std::mem::swap(&mut changes.editor, &mut changes.studio);
    moved.settle(&turned, &mut merged, &mut conflicts, &mut changes)?;
    std::mem::swap(&mut changes.editor, &mut changes.studio);
    changes.aligned_studio.clear();
    Ok((merged, conflicts, changes))
}

fn merge_files_across(
    sides: &SnapshotSides<'_>,
    circles: Option<&[Conflict]>,
    decisions: ConflictDecisions,
    known_differences: Option<&HashSet<PathBuf>>,
) -> Result<(ProjectSnapshot, Vec<Conflict>, MergeChanges)> {
    let by = (ConflictSide::Editor, circles.is_some());
    let moved = MovedAcross::find(sides, known_differences, by)?;
    let of_files = moved.iter().flat_map(|moved| &moved.circles);
    let all = (circles.unwrap_or_default().iter().chain(of_files)).cloned();
    let all = all.collect::<Vec<_>>();
    if circles.is_some() && all.is_empty() {
        bail!("No moves of both sides hold each other");
    }
    let sides = &SnapshotSides {
        circles: &all,
        ..*sides
    };
    let Some(moved) = moved else {
        return merge_sides_deciding(sides, decisions, known_differences);
    };
    let before = SnapshotSides {
        editor: &moved.files,
        ..*sides
    };
    let (mut merged, mut conflicts, mut changes) =
        merge_sides_deciding(&before, decisions, moved.differences.as_ref())?;
    moved.settle(sides, &mut merged, &mut conflicts, &mut changes)?;
    Ok((merged, conflicts, changes))
}

fn merge_sides_deciding(
    sides: &SnapshotSides<'_>,
    decisions: ConflictDecisions,
    known_differences: Option<&HashSet<PathBuf>>,
) -> Result<(ProjectSnapshot, Vec<Conflict>, MergeChanges)> {
    let mut conflicts = ConflictLog::new(decisions.clone());
    let (merged, mut changes) = merge_sides(sides, &mut conflicts, known_differences)?;
    let unmatched = conflicts.unmatched_decisions();
    if !unmatched.is_empty() {
        let MetWhileDeciding { found, rounds } =
            conflicts_met_while_deciding(sides, &decisions, &conflicts, known_differences)?;
        let moot = unmatched
            .iter()
            .map(|id| found.get(id).map(|round| (id, &rounds[*round])))
            .collect::<Option<Vec<_>>>();
        conflicts.found_before_decisions(found.keys().cloned().collect());
        let probe = MootProbe {
            sides,
            decisions: &decisions,
            known_differences,
        };
        for (id, before) in moot.unwrap_or_default() {
            let suspects = decisions
                .by_id
                .keys()
                .filter(|suspect| *suspect != id && !before.contains_key(*suspect))
                .cloned()
                .collect();
            conflicts.made_moot(id, probe.decisions_making_moot(id, before, suspects)?);
        }
    }
    changes.moot_decisions = conflicts.moot();
    changes.preferred = conflicts.preferred_note();
    changes.decided = conflicts.decided();
    changes.settled = conflicts.take_preferred();
    Ok((merged, conflicts.finish()?, changes))
}

/// The conflicts met on the way to a comparison's decisions.
struct MetWhileDeciding {
    /// The round that first met each id.
    found: HashMap<String, usize>,
    /// The decisions each round took.
    rounds: Vec<BTreeMap<String, ConflictSide>>,
}

/// The conflicts a comparison meets on the way to its decisions: those it
/// meets undecided, then those that appear once the decisions naming them
/// are taken, and so on. One decision can make another's conflict moot (a
/// parent another one brings back); that decision still names a conflict
/// of this comparison, while one this never meets is stale. A round with
/// just the decisions `decided` applied is that comparison again, and takes
/// what it met instead of merging.
fn conflicts_met_while_deciding(
    sides: &SnapshotSides<'_>,
    decisions: &ConflictDecisions,
    decided: &ConflictLog,
    known_differences: Option<&HashSet<PathBuf>>,
) -> Result<MetWhileDeciding> {
    let mut found = HashMap::new();
    let mut rounds = Vec::new();
    if decisions.by_id.is_empty() {
        return Ok(MetWhileDeciding { found, rounds });
    }
    // Each round takes at least one more decision, so the rounds end.
    let mut taken = None;
    loop {
        let usable = decisions
            .by_id
            .iter()
            .filter(|(id, _)| found.contains_key(*id))
            .map(|(id, side)| (id.clone(), *side))
            .collect::<BTreeMap<_, _>>();
        if usable.len() == decisions.by_id.len() || taken == Some(usable.len()) {
            return Ok(MetWhileDeciding { found, rounds });
        }
        taken = Some(usable.len());
        let met = if usable.keys().eq(decided.applied()) {
            decided.met()
        } else {
            let mut probe = ConflictLog::new(ConflictDecisions {
                preference: decisions.preference,
                by_id: usable.clone(),
            });
            merge_sides(sides, &mut probe, known_differences)?;
            probe.met()
        };
        for id in met {
            found.entry(id).or_insert(rounds.len());
        }
        rounds.push(usable);
    }
}

/// Runs a comparison again with fewer decisions, to find which ones made
/// another decision's conflict moot.
struct MootProbe<'a> {
    sides: &'a SnapshotSides<'a>,
    decisions: &'a ConflictDecisions,
    known_differences: Option<&'a HashSet<PathBuf>>,
}

impl MootProbe<'_> {
    /// Whether the comparison with the decisions `before` and `extra`
    /// meets the conflict `id`.
    fn meets(
        &self,
        id: &str,
        before: &BTreeMap<String, ConflictSide>,
        extra: &[String],
    ) -> Result<bool> {
        let mut by_id = before.clone();
        by_id.extend(
            extra
                .iter()
                .map(|suspect| (suspect.clone(), self.decisions.by_id[suspect])),
        );
        let mut probe = ConflictLog::new(ConflictDecisions {
            preference: self.decisions.preference,
            by_id,
        });
        merge_sides(self.sides, &mut probe, self.known_differences)?;
        Ok(probe.has_met(id))
    }

    /// The decisions that make the conflict `id` moot: of the `suspects`,
    /// taken beyond the decisions `before` (with which the comparison meets
    /// it), the half that keeps it from being met, halved again until one
    /// is left or only both halves together do.
    fn decisions_making_moot(
        &self,
        id: &str,
        before: &BTreeMap<String, ConflictSide>,
        mut suspects: Vec<String>,
    ) -> Result<Vec<String>> {
        while suspects.len() > 1 {
            let rest = suspects.split_off(suspects.len() / 2);
            if !self.meets(id, before, &suspects)? {
                continue;
            }
            if !self.meets(id, before, &rest)? {
                suspects = rest;
                continue;
            }
            suspects.extend(rest);
            break;
        }
        Ok(suspects)
    }
}

fn merge_sides(
    sides: &SnapshotSides<'_>,
    conflicts: &mut ConflictLog,
    known_differences: Option<&HashSet<PathBuf>>,
) -> Result<(ProjectSnapshot, MergeChanges)> {
    // Only Studio's store may stand, never an empty service, so that is asked.
    for store in sides.lost {
        let message = missing_store_message(&[store]);
        let mut conflict =
            Conflict::new(ConflictKind::Store, store, message).only(ConflictSide::Studio);
        conflict.absent = vec!["files".to_string()];
        conflicts.settle(conflict);
    }
    for circle in sides.circles {
        conflicts.settle(circle.clone());
    }
    merge_each_path(sides, conflicts, known_differences)
}

struct WithLostStores<'a> {
    baseline: std::borrow::Cow<'a, ProjectSnapshot>,
    files: ProjectSnapshot,
    /// Those to ask about.
    lost: Vec<PathBuf>,
    /// The paths where these files are not as they are.
    given: HashSet<PathBuf>,
}

impl<'a> WithLostStores<'a> {
    fn none(baseline: &'a ProjectSnapshot, files: &ProjectSnapshot) -> Self {
        Self {
            baseline: std::borrow::Cow::Borrowed(baseline),
            files: files.clone(),
            lost: Vec::new(),
            given: HashSet::new(),
        }
    }
}

/// The same with the folders that the files lost in the stores of the last sync, which
/// Studio's alone may tell of. A pull leaves them to the next push.
fn with_gone_folders<'a>(
    sides: &SnapshotSides<'a>,
    mut found: Option<WithLostStores<'a>>,
) -> Result<Option<WithLostStores<'a>>> {
    let Some(baseline) = sides.baseline.filter(|_| sides.beside.is_none()) else {
        return Ok(found);
    };
    let (before, files) = match &found {
        Some(found) => (&*found.baseline, &found.files),
        None => (baseline, sides.editor),
    };
    for store in super::gone_folders::stores_with_gone_folders(before, files, sides.studio)? {
        let found = found.get_or_insert_with(|| WithLostStores::none(baseline, sides.editor));
        let put = |side: &mut ProjectSnapshot, document: &SettingsBytecode| -> Result<()> {
            let bytes = SnapshotEntry::file(encode_settings_bytecode(document)?);
            side.entries.insert(store.path.clone(), bytes);
            Ok(())
        };
        put(found.baseline.to_mut(), &store.before)?;
        if let Some(files) = &store.files {
            put(&mut found.files, files)?;
        }
        found.given.insert(store.path);
    }
    Ok(found)
}

/// The same with plain folders in the stores of the files where a file said another class
/// and is gone. A pull leaves them to the next push.
fn with_gone_classes<'a>(
    sides: &SnapshotSides<'a>,
    mut found: Option<WithLostStores<'a>>,
) -> Result<Option<WithLostStores<'a>>> {
    let Some(baseline) = sides.baseline.filter(|_| sides.beside.is_none()) else {
        return Ok(found);
    };
    let files = found.as_ref().map_or(sides.editor, |found| &found.files);
    let classes = super::gone_folders::gone_classes(baseline, files);
    for (path, store) in
        super::gone_folders::stores_with_classes(files.entries.iter(), &classes, false)?
    {
        let found = found.get_or_insert_with(|| WithLostStores::none(baseline, sides.editor));
        let store = SnapshotEntry::file(encode_settings_bytecode(&store)?);
        found.files.entries.insert(path.clone(), store);
        found.given.insert(path);
    }
    Ok(found)
}

/// The last sync, and the files with each store they lost and what is gone
/// with it as that sync left them, but for what moved to another store: they
/// say nothing of the service. The other scripts there go by the form of file
/// that Studio's side has.
fn with_lost_stores<'a>(sides: &SnapshotSides<'a>) -> Result<Option<WithLostStores<'a>>> {
    let Some(baseline) = sides.baseline else {
        return Ok(None);
    };
    let files = &sides.editor.entries;
    let lost = (baseline.entries.keys())
        .filter(|path| {
            is_store_path(path)
                && !files.contains_key(*path)
                && sides.studio.entries.contains_key(*path)
                && !super::lost_stores::went_with_its_library(path, [&baseline.entries, files])
        })
        .cloned()
        .collect::<Vec<_>>();
    if lost.is_empty() {
        return Ok(None);
    }
    let before_renium = is_from_before_renium(files);
    let mut baseline = std::borrow::Cow::Borrowed(baseline);
    for [from, to] in scripts_in_other_form(&baseline, &lost, &[sides.studio], false) {
        let entries = &mut baseline.to_mut().entries;
        let text = entries.remove(&from);
        entries.extend(text.map(|text| (to, text)));
    }
    for store in &lost {
        let sides = [&*baseline, sides.studio].map(|side| side.entries.get(store));
        if let [
            Some(SnapshotEntry::File(held)),
            Some(SnapshotEntry::File(studio)),
        ] = sides
            && let Some(held) = with_ids_since(held, studio)?
        {
            (baseline.to_mut().entries).insert(store.clone(), SnapshotEntry::file(held));
        }
    }
    let last = (baseline.entries.iter())
        .filter(|(_, entry)| !matches!(entry, SnapshotEntry::Directory))
        .map(|(path, _)| path)
        .filter(|_| !before_renium);
    let mut given = gone_with_stores(&lost, last, &|path| files.contains_key(path))
        .cloned()
        .collect::<HashSet<_>>();
    given.extend(lost.iter().cloned());
    let lost_texts = given.extract_if(|path| is_lost_text(&baseline.entries[path]));
    let mut unknown = BTreeMap::new();
    for path in lost_texts.collect::<Vec<_>>() {
        unknown.extend(baseline.to_mut().entries.remove_entry(&path));
    }
    let mut files = sides.editor.clone();
    for path in &given {
        files
            .entries
            .insert(path.clone(), baseline.entries[path].clone());
    }
    let went = leave_what_moved(&mut files, &baseline, &lost, &|path| given.contains(path))?;
    for path in &went {
        if let Some((path, text)) = unknown.remove_entry(path) {
            baseline.to_mut().entries.insert(path, text);
        }
    }
    given.retain(|path| files.entries.contains_key(path));
    if before_renium {
        leave_scripts_without_a_file(&mut files, &baseline, &lost)?;
    } else {
        let of = |store: &PathBuf| lost.contains(store);
        let known = [&*baseline, sides.studio];
        given.extend(with_what_may_have_moved(&mut files, known, &lost, &of)?.paths);
    }
    let known = [sides.studio, &*baseline];
    for [from, to] in scripts_in_other_form(&files, &lost, &known, true) {
        let text = files.entries.remove(&from);
        files.entries.extend(text.map(|text| (to.clone(), text)));
        given.extend([from, to]);
    }
    Ok(Some(WithLostStores {
        baseline,
        files,
        lost: if before_renium { Vec::new() } else { lost },
        given,
    }))
}

/// The files with the stores that still have scripts whose files are gone since
/// the last sync, as those of a project that maps folders do, without these. One
/// that holds something else stays, and so does one that is among the `folders`
/// of `LostFiles`. A pull, which has a store `beside`, leaves them to the next
/// push, but for those that Studio moved into another service. What Studio gave a
/// value since is in a store that the files never had, with the scripts of its folder:
/// those that went are no news of Studio there.
fn without_deleted_scripts<'a>(
    sides: &SnapshotSides<'a>,
    folders: Option<&HashSet<String>>,
) -> Result<Option<WithLostStores<'a>>> {
    let Some(baseline) = sides.baseline else {
        return Ok(None);
    };
    let files = &sides.editor.entries;
    let mut gone = (baseline.entries.iter())
        .filter(|(path, text)| {
            is_source_path(path) && !files.contains_key(*path) && !is_lost_text(text)
        })
        .map(|(path, _)| path)
        .collect::<HashSet<_>>();
    if sides.beside.is_some() && !gone.is_empty() {
        let crossed = scripts_moved_across(baseline, sides.studio, &gone)?;
        gone.retain(|path| crossed.contains(*path));
    }
    if gone.is_empty() {
        return Ok(None);
    }
    let mut found = None;
    for (path, store) in files.iter().filter(|(path, _)| is_store_path(path)) {
        let there = sides.studio.entries.get(path);
        if there.is_none_or(|there| there == store) || !baseline.entries.contains_key(path) {
            continue;
        }
        let Some(store) = store_without_scripts((path, store), files, (&gone, folders))? else {
            continue;
        };
        let found = found.get_or_insert_with(|| WithLostStores::none(baseline, sides.editor));
        let store = SnapshotEntry::file(encode_settings_bytecode(&store)?);
        found.files.entries.insert(path.clone(), store);
        found.given.insert(path.clone());
    }
    let forms = gone.iter().filter_map(|path| other_file_form(path));
    let forms = forms
        .filter(|form| !files.contains_key(form))
        .collect::<Vec<_>>();
    let gone = gone.iter().copied().chain(&forms).collect::<HashSet<_>>();
    let is_new = |path: &PathBuf| {
        is_store_path(path) && !files.contains_key(path) && !baseline.entries.contains_key(path)
    };
    for (path, held) in sides.studio.entries.iter().filter(|(path, _)| is_new(path)) {
        let Some(left) = store_without_scripts((path, held), files, (&gone, folders))? else {
            continue;
        };
        let mut before = settings_document(Some(held))?;
        let stays = (left.instances.iter())
            .map(|row| row.settings_id.as_str())
            .collect::<HashSet<_>>();
        for row in &mut before.instances {
            if !stays.contains(row.settings_id.as_str()) {
                *row = row.bare();
            }
        }
        let found = found.get_or_insert_with(|| WithLostStores::none(baseline, sides.editor));
        for (side, store) in [
            (found.baseline.to_mut(), &before),
            (&mut found.files, &left),
        ] {
            let store = SnapshotEntry::file(encode_settings_bytecode(store)?);
            side.entries.insert(path.clone(), store);
        }
        found.given.insert(path.clone());
    }
    Ok(found)
}

/// Those of the files `gone` since the `last` sync whose scripts Studio has in
/// another service now.
fn scripts_moved_across(
    last: &ProjectSnapshot,
    studio: &ProjectSnapshot,
    gone: &HashSet<&PathBuf>,
) -> Result<HashSet<PathBuf>> {
    let mut left = HashMap::new();
    let mut ids = HashMap::new();
    let stores = studio.entries.iter().filter(|(path, now)| {
        is_store_path(path) && last.entries.get(*path).is_none_or(|was| was != *now)
    });
    let stores = stores.collect::<Vec<_>>();
    if stores.len() < 2 {
        return Ok(HashSet::new());
    }
    for (path, now) in stores {
        let now = scripts_document(Some(now))?;
        let now = now.instances.into_iter().map(|script| script.settings_id);
        ids.insert(path, now.collect::<HashSet<_>>());
        let Some(was) = last.entries.get(path) else {
            continue;
        };
        let was = scripts_document(Some(was))?;
        let files = source_paths_by_settings_index(&was, path)?;
        for (script, file) in was.instances.into_iter().zip(files) {
            if let Some(file) =
                file.filter(|file| gone.contains(file) && !ids[path].contains(&script.settings_id))
            {
                left.insert(script.settings_id, file);
            }
        }
    }
    left.retain(|id, _| ids.values().any(|ids| ids.contains(id)));
    Ok(left.into_values().collect())
}

/// The `store` at `path` without the scripts whose files are `gone`, where it
/// has such: one that holds something else stays, one of the `folders`, and one
/// that goes on with a new file of its name among the `standing`.
pub(super) fn store_without_scripts(
    (path, store): (&Path, &SnapshotEntry),
    standing: &PathMap<SnapshotEntry>,
    (gone, folders): (&HashSet<&PathBuf>, Option<&HashSet<String>>),
) -> Result<Option<SettingsBytecode>> {
    let folder = script_folder_in_project(path)?;
    let gone_there = || gone.iter().filter(|file| file.starts_with(&folder));
    if gone_there().next().is_none() || !may_have_scripts_at(path, store, gone_there())? {
        return Ok(None);
    }
    let _span = crate::app::profile::span("scripts without files taken out of a store");
    let scripts = scripts_document(Some(store))?;
    let instances = &scripts.instances;
    let files = source_paths_by_settings_index(&scripts, path)?;
    let mut taken = files.iter().flatten().cloned().collect::<HashSet<_>>();
    let mut goes_on = |file: &Path| {
        let others = files_of_name(file).into_iter().flatten();
        let mut standing = others.filter(|other| standing.contains_key(other));
        standing.any(|other| taken.insert(other))
    };
    let mut goes = (files.iter().zip(instances))
        .map(|(file, script)| {
            file.as_ref().is_some_and(|file| {
                gone.contains(file)
                    && !crate::editor::paths::has_own_text(script)
                    && !folders.is_some_and(|folders| folders.contains(&script.settings_id))
                    && !goes_on(file)
            })
        })
        .collect::<Vec<_>>();
    for row in 0..instances.len() {
        let mut above = instances[row].parent_index.filter(|_| !goes[row]);
        while let Some(row) = above {
            goes[row] = false;
            above = instances[row].parent_index;
        }
    }
    let goes = (0..goes.len()).filter(|row| goes[*row]).collect::<Vec<_>>();
    if goes.is_empty() {
        return Ok(None);
    }
    let service = service_of(path).context("The store of a script names no service")?;
    let (folder, _) = folder_of_scripts(path)?;
    let mut document = settings_document(Some(store))?;
    crate::editor::paths::remove_scripts_without_files(&mut document, &service, &folder, goes)?;
    Ok(Some(document))
}

/// Whether a script of the `store` at `path` can stand at one of `files`: its
/// name begins that of its file or, for an `init`, of the folder. One that moved
/// has another name by then, which takes no reading of the store to see.
pub(super) fn may_have_scripts_at<'a>(
    path: &Path,
    store: &SnapshotEntry,
    files: impl Iterator<Item = &'a &'a PathBuf>,
) -> Result<bool> {
    let Some(structure) = super::unlike_rows::held_structure(store) else {
        return Ok(true);
    };
    let key = |name: &OsStr| normalized_child_stem_key(&name.to_string_lossy());
    let names = files.flat_map(|file| {
        let name = file.file_name().map(key);
        let is_init = name.as_ref().is_some_and(|name| name.starts_with("init"));
        let folder = file.parent().filter(|_| is_init).and_then(Path::file_name);
        [name, folder.map(key)].into_iter().flatten()
    });
    let names = names.collect::<Vec<_>>();
    let may_stand = structure.instances.iter().any(|script| {
        let begins = || {
            let name = normalized_child_stem_key(&sanitized_name(&script.name));
            names.iter().any(|file| file.starts_with(&name))
        };
        is_lua_source_class(&script.class_name) && (script.parent_index.is_none() || begins())
    });
    // A staged copy can have a script at a file of another name.
    Ok(may_stand || !config::lent::scripts_of_rows(&folder_of_scripts(path)?.0).is_empty())
}

/// The most instances of stores that are merged at a time: a merge holds each
/// that differs three times.
const MERGED_AT_ONCE: usize = 100_000;

/// Every store of the three sides but the ones `is_left` names, merged beside
/// the others, with the conflicts met in it.
fn merge_stores<'a>(
    (sides, known): (&SnapshotSides<'a>, &'a PathMap<SnapshotEntry>),
    is_left: impl Fn(&Path) -> bool,
    conflicts: &ConflictLog,
) -> HashMap<&'a Path, (Result<MergedEntry>, ConflictLog)> {
    let count = |entry: Option<&SnapshotEntry>| match entry {
        Some(SnapshotEntry::File(store)) => {
            crate::settings::bytecode::blocks::instance_count(store).unwrap_or(MERGED_AT_ONCE)
        }
        _ => 0,
    };
    let stores = together([known, &sides.editor.entries, &sides.studio.entries])
        .filter(|(path, _)| {
            let name = path.file_name().and_then(|name| name.to_str());
            name.is_some_and(is_service_settings_file_name) && !is_left(path)
        })
        .map(|(path, [base, files, studio])| {
            let held = match files == studio {
                true => 0,
                false => count(files).max(count(studio)),
            };
            (path.as_path(), base.is_none(), held)
        })
        .collect::<Vec<_>>();
    let selected = crate::app::context::thread_selection();
    let (mut merged, mut rest) = (HashMap::new(), &stores[..]);
    while !rest.is_empty() {
        let mut held = 0;
        let fits = rest.iter().take_while(|(.., count)| {
            held += count;
            held <= MERGED_AT_ONCE
        });
        let (now, later) = rest.split_at(fits.count().max(1));
        merged.par_extend(now.par_iter().map(|(path, first_pairing, _)| {
            let _selected = crate::app::context::select_as(selected.clone());
            let mut met = conflicts.apart();
            let store = pass("store merge", || {
                merge_settings_entry(path, sides, *first_pairing, &mut met)
            });
            (*path, (store, met))
        }));
        rest = later;
    }
    merged
}

fn merge_each_path(
    sides: &SnapshotSides<'_>,
    conflicts: &mut ConflictLog,
    known_differences: Option<&HashSet<PathBuf>>,
) -> Result<(ProjectSnapshot, MergeChanges)> {
    let SnapshotSides {
        baseline,
        editor,
        studio,
        ..
    } = *sides;
    let nothing = PathMap::new();
    let known = baseline.map_or(&nothing, |snapshot| &snapshot.entries);
    let mut merged = PathMap::new();
    let mut changes = MergeChanges::default();
    let mut otherwise = Vec::new();
    let is_left = |path: &Path| known_differences.is_some_and(|paths| !paths.contains(path));
    let mut stores = merge_stores((sides, known), is_left, conflicts);
    for (path, sides_there) in together([known, &editor.entries, &studio.entries]) {
        let [base, editor_entry, studio_entry] = sides_there;
        let result = if is_left(path) {
            MergedEntry {
                value: editor_entry.cloned(),
                editor_changed: false,
                studio_changed: false,
                aligned_studio: None,
                editor_script_paths: None,
                named_otherwise: Vec::new(),
            }
        } else if let Some((store, met)) = stores.remove(path.as_path()) {
            let store = store?;
            match conflicts.take(met) {
                true => store,
                false => merge_settings_entry(path, sides, base.is_none(), conflicts)?,
            }
        } else {
            merge_entry(
                path,
                base,
                editor_entry,
                studio_entry,
                baseline.is_none(),
                conflicts,
            )
        };
        if result.editor_changed {
            changes.editor.insert(path.clone());
        }
        if result.studio_changed {
            changes.studio.insert(path.clone());
            if let Some(document) = result.aligned_studio {
                changes.aligned_studio.insert(path.clone(), document);
            }
        }
        if !result.named_otherwise.is_empty() {
            otherwise.push((path.clone(), result.named_otherwise));
        }
        if let Some(paths) = result.editor_script_paths {
            changes.editor_script_paths.insert(path.clone(), paths);
        }
        if let Some(value) = result.value {
            merged.insert(path.clone(), value);
        }
    }
    pass("merge: references between stores", || {
        reference_settlement::settle_references_between_stores(
            sides,
            &mut merged,
            conflicts,
            &mut changes,
        )?;
        reference_settlement::refer_to_where_it_stands(sides, &mut merged, otherwise, &mut changes)
    })?;
    keep_directories_implied_by_files(&mut merged, sides, &mut changes);
    pass("merge: script paths settled", || {
        settle_script_paths(sides, &mut merged, conflicts, &mut changes)
    })?;
    Ok((ProjectSnapshot { entries: merged }, changes))
}

/// A directory stands as long as a file beneath it does. A capture of a
/// service whose folder lost its last script carries no entry for the folder,
/// so a merge that keeps that script (an edit preferred over Studio's
/// deletion) would otherwise drop the folder the files hold it in and fail the
/// readback against the folder Studio recreated around the script.
fn keep_directories_implied_by_files(
    merged: &mut PathMap<SnapshotEntry>,
    sides: &SnapshotSides<'_>,
    changes: &mut MergeChanges,
) {
    let files = merged
        .iter()
        .filter(|(_, entry)| matches!(entry, SnapshotEntry::File(_)))
        .map(|(path, _)| path.clone())
        .collect::<Vec<_>>();
    for file in files {
        keep_directories_implied_by_file(&file, merged, sides, changes);
    }
}

fn keep_directories_implied_by_file(
    file: &Path,
    merged: &mut PathMap<SnapshotEntry>,
    sides: &SnapshotSides<'_>,
    changes: &mut MergeChanges,
) {
    let is_directory = |snapshot: &ProjectSnapshot, path: &Path| {
        matches!(snapshot.entries.get(path), Some(SnapshotEntry::Directory))
    };
    for ancestor in file.ancestors().skip(1) {
        if merged.contains_key(ancestor) {
            continue;
        }
        let known = is_directory(sides.editor, ancestor)
            || is_directory(sides.studio, ancestor)
            || sides
                .baseline
                .is_some_and(|baseline| is_directory(baseline, ancestor));
        if !known {
            continue;
        }
        merged.insert(ancestor.to_path_buf(), SnapshotEntry::Directory);
        if is_directory(sides.editor, ancestor) {
            changes.editor.remove(ancestor);
        } else {
            changes.editor.insert(ancestor.to_path_buf());
        }
        if is_directory(sides.studio, ancestor) {
            changes.studio.remove(ancestor);
        } else {
            changes.studio.insert(ancestor.to_path_buf());
        }
    }
}

pub(crate) fn script_paths_by_settings_id(
    entries: &PathMap<SnapshotEntry>,
    settings_path: &Path,
) -> Result<HashMap<String, PathBuf>> {
    let Some(entry) = entries.get(settings_path) else {
        return Ok(HashMap::new());
    };
    let paths = script_paths_of(&scripts_document(Some(entry))?, settings_path)?;
    Ok(paths_as_held(paths, |path| entries.contains_key(path)))
}

/// Script files as `holds` has them: one another tool wrote may stand at
/// `Name/init.luau` where its script holds nothing, or the other way around.
pub(super) fn paths_as_held(
    mut paths: HashMap<String, PathBuf>,
    holds: impl Fn(&Path) -> bool,
) -> HashMap<String, PathBuf> {
    for path in paths.values_mut() {
        if !holds(path)
            && let Some(held) = other_file_form(path).filter(|held| holds(held))
        {
            *path = held;
        }
    }
    paths
}

/// A store's instances with the values of its scripts alone, which is all
/// their paths are read from.
pub(super) fn scripts_document(entry: Option<&SnapshotEntry>) -> Result<SettingsBytecode> {
    use crate::settings::bytecode::blocks::{BlockStore, decode_rows_with_structure};
    let Some(SnapshotEntry::File(bytes)) = entry else {
        return settings_document(entry);
    };
    let structure = BlockStore::open(bytes.as_slice())?.held_structure()?;
    let scripts = (structure.instances.iter().enumerate())
        .filter(|(_, instance)| is_lua_source_class(&instance.class_name))
        .map(|(row, _)| row)
        .collect::<Vec<_>>();
    let rows = decode_rows_with_structure(bytes, &structure.instances, &scripts)?;
    super::replacement::rows_read(structure.bare(), &scripts, rows, false)
}

/// Whether two stores hold the same instances and each script of them the
/// same way, but for its text: they have them in the same files.
pub(crate) fn hold_same_scripts(left: &[u8], right: &[u8]) -> bool {
    use crate::settings::bytecode::blocks::BlockStore;
    let same = || {
        let (left, right) = (BlockStore::open(left)?, BlockStore::open(right)?);
        if !left.holds_structure_of(&right) {
            return Ok(false);
        }
        let structure = left.held_structure()?;
        let scripts = (left.blocks_held_by(&right)?.into_iter().enumerate())
            .filter(|(_, shared)| !shared)
            .flat_map(|(block, _)| left.rows_of_block(block))
            .filter(|row| is_lua_source_class(&structure.instances[*row].class_name))
            .collect::<Vec<_>>();
        let read = |store: &BlockStore<'_>| {
            let mut rows = store.rows(&scripts)?;
            (rows.iter_mut()).for_each(|(_, row)| drop(row.properties.remove("Source")));
            anyhow::Ok(rows)
        };
        anyhow::Ok(read(&left)? == read(&right)?)
    };
    left == right || same().unwrap_or(false)
}

/// Whether a store holds a PackageLink. A store in blocks answers from its
/// structure, read in place: no instance is built where it does not hold
/// the class's name.
pub(crate) fn holds_package_link(entry: Option<&SnapshotEntry>) -> Result<bool> {
    use crate::settings::bytecode::blocks::BlockStore;
    const CLASS: &str = "PackageLink";
    let document = match entry {
        Some(SnapshotEntry::File(bytes)) => {
            let store = BlockStore::open(bytes.as_slice())?;
            if !store.structure_holds(CLASS)? {
                return Ok(false);
            }
            store.structure()?
        }
        _ => settings_document(entry)?,
    };
    Ok((document.instances.iter()).any(|instance| instance.class_name == CLASS))
}

pub(super) fn script_paths_of(
    document: &SettingsBytecode,
    settings_path: &Path,
) -> Result<HashMap<String, PathBuf>> {
    Ok(document
        .instances
        .iter()
        .zip(source_paths_by_settings_index(document, settings_path)?)
        .filter_map(|(instance, path)| path.map(|path| (instance.settings_id.clone(), path)))
        .collect())
}

pub(crate) fn source_paths_by_settings_index(
    document: &SettingsBytecode,
    settings_path: &Path,
) -> Result<Vec<Option<PathBuf>>> {
    let scripts = (document.instances.iter().enumerate())
        .filter(|(_, instance)| is_lua_source_class(&instance.class_name))
        .map(|(row, _)| row)
        .collect::<Vec<_>>();
    let mut paths = vec![None; document.instances.len()];
    let of_scripts = source_paths_of_rows(document, settings_path, &scripts)?;
    for (row, path) in scripts.into_iter().zip(of_scripts) {
        paths[row] = path;
    }
    Ok(paths)
}

/// The folder of the scripts of the store at `settings_path`, and the root of
/// its project unless the folder is named from there.
fn folder_of_scripts(settings_path: &Path) -> Result<(PathBuf, Option<PathBuf>)> {
    if settings_path
        .file_name()
        .is_some_and(|name| name == crate::system::files::SERVICE_SETTINGS_FILE_NAME)
    {
        let folder = settings_path
            .parent()
            .context("A service settings path has no parent")?;
        return Ok((folder.to_path_buf(), None));
    }
    let project = crate::app::context::project_override()
        .context("Script reconciliation requires the selected project")?;
    let root = project.parent().context("Selected project has no root")?;
    Ok((
        crate::project::storage::source_directory(&root.join(settings_path)),
        Some(root.to_path_buf()),
    ))
}

/// The same folder from the root of the project.
pub(super) fn script_folder_in_project(settings_path: &Path) -> Result<PathBuf> {
    let (folder, root) = folder_of_scripts(settings_path)?;
    let Some(root) = root else {
        return Ok(folder);
    };
    (folder.strip_prefix(&root).map(Path::to_path_buf))
        .context("Script source is outside its project")
}

/// The files of the scripts at `rows`.
pub(super) fn source_paths_of_rows(
    document: &SettingsBytecode,
    settings_path: &Path,
    rows: &[usize],
) -> Result<Vec<Option<PathBuf>>> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let (service_dir, project_root) = folder_of_scripts(settings_path)?;
    let service = document
        .instances
        .iter()
        .find(|instance| instance.parent_index.is_none())
        .context("A service settings document has no root")?;
    let paths = crate::editor::paths::selected_editor_source_paths(
        document,
        &service.name,
        &service_dir,
        rows,
    );
    let Some(root) = project_root else {
        return Ok(paths);
    };
    paths
        .into_iter()
        .map(|path| {
            path.map(|path| {
                path.strip_prefix(&root)
                    .map(Path::to_path_buf)
                    .context("Script source is outside its project")
            })
            .transpose()
        })
        .collect()
}

/// The entry of the script at `path`, which another tool may have written in
/// the other form of its file.
pub(super) fn script_entry<'a>(
    entries: &'a PathMap<SnapshotEntry>,
    path: &Path,
) -> Option<&'a SnapshotEntry> {
    let entry = entries.get(path);
    entry.or_else(|| entries.get(&other_file_form(path)?))
}

/// The file the `files` have for the script at `desired` where that is in its
/// other form and their store, whose scripts are `named`, has no script there.
fn unnamed_script(
    files: &ProjectSnapshot,
    desired: &Path,
    named: &HashMap<String, PathBuf>,
) -> Option<PathBuf> {
    let file = other_file_form(desired).filter(|file| files.entries.contains_key(file))?;
    let is_named = files.entries.contains_key(desired) || named.values().any(|path| *path == file);
    (!is_named).then_some(file)
}

pub(crate) fn changed_script_source_ids(
    settings_path: &Path,
    (baseline, baseline_paths): (&SettingsBytecode, &[Option<PathBuf>]),
    baseline_entries: &PathMap<SnapshotEntry>,
    observed: &SettingsBytecode,
    observed_entries: &PathMap<SnapshotEntry>,
) -> Result<HashSet<String>> {
    let baseline_indices = baseline
        .instances
        .iter()
        .enumerate()
        .map(|(index, instance)| (instance.settings_id.as_str(), index))
        .collect::<HashMap<_, _>>();
    let observed_paths = source_paths_by_settings_index(observed, settings_path)?;
    Ok(observed
        .instances
        .iter()
        .zip(observed_paths)
        .filter_map(|(instance, observed_path)| {
            let observed_path = observed_path?;
            let baseline_entry = baseline_indices
                .get(instance.settings_id.as_str())
                .and_then(|index| baseline_paths[*index].as_ref())
                .and_then(|path| script_entry(baseline_entries, path));
            // A script whose file is gone is removed, not edited.
            let observed_entry = script_entry(observed_entries, &observed_path)?;
            (!entries_equivalent(&observed_path, baseline_entry, Some(observed_entry)))
                .then(|| instance.settings_id.clone())
        })
        .collect())
}

/// The source a script ends with when its file does not stand at one path on
/// every side: one side renamed or moved the script, or something above it,
/// or gave it its first child or took its last, while the other side may have
/// edited the text. The files merged path by path know nothing of that, so
/// the text is merged by the script's identity instead. A conflict names the
/// path the files hold the script at, and the script in the merged store.
fn source_merged_by_identity(
    paths: (&Path, &Path),
    script: (&str, &SettingsBytecode, &InstanceNames<'_>),
    baseline: Option<&SnapshotEntry>,
    (editor, studio): (Option<&SnapshotEntry>, Option<&SnapshotEntry>),
    conflicts: &mut ConflictLog,
    open: &mut Vec<Conflict>,
) -> Option<SnapshotEntry> {
    let (desired, editor_path) = paths;
    let (Some(editor @ SnapshotEntry::File(_)), Some(studio @ SnapshotEntry::File(_))) =
        (editor, studio)
    else {
        return None;
    };
    let same = |left: &SnapshotEntry, right: Option<&SnapshotEntry>| {
        entries_equivalent(desired, Some(left), right)
    };
    let source = if same(editor, Some(studio)) || same(studio, baseline) {
        editor
    } else if same(editor, baseline) {
        studio
    } else if let Some(merged) = merged_source(baseline, editor, studio) {
        return Some(merged);
    } else {
        let (id, store, names) = script;
        let at = names.row(store, id).map(|row| names.path(store, row));
        let mut conflict = Conflict::new(
            ConflictKind::Script,
            editor_path,
            format!("{} changed on both sides", conflict_path(editor_path)),
        )
        .instance(id, at.unwrap_or_default())
        .texts(baseline, Some(editor), Some(studio));
        match conflicts.consult(&mut conflict, None) {
            Some(ConflictSide::Editor) => editor,
            Some(ConflictSide::Studio) => studio,
            None => {
                open.push(conflict);
                editor
            }
        }
    };
    Some(source.clone())
}

/// Adds the folders a placed script file needs that no side has yet, up to
/// the nearest folder some side knows.
fn place_directories_above(
    file: &Path,
    merged: &mut PathMap<SnapshotEntry>,
    sides: &SnapshotSides<'_>,
    touched: &mut BTreeSet<PathBuf>,
) {
    let known = |path: &Path| {
        let is_directory = |snapshot: &ProjectSnapshot| {
            matches!(snapshot.entries.get(path), Some(SnapshotEntry::Directory))
        };
        is_directory(sides.editor)
            || is_directory(sides.studio)
            || sides.baseline.is_some_and(is_directory)
    };
    let mut missing = Vec::new();
    for ancestor in file.ancestors().skip(1) {
        if ancestor.as_os_str().is_empty() {
            return;
        }
        if matches!(merged.get(ancestor), Some(SnapshotEntry::Directory)) || known(ancestor) {
            break;
        }
        missing.push(ancestor.to_path_buf());
    }
    for directory in missing {
        merged.insert(directory.clone(), SnapshotEntry::Directory);
        touched.insert(directory);
    }
}

/// Removes the folders above a script file that left its place, as far up as
/// they hold nothing any more. A folder a side holds with nothing in it does
/// not stand there for its scripts (a service's folder stays when its last
/// script goes), so it is kept.
fn drop_directories_emptied_above(
    file: &Path,
    merged: &mut PathMap<SnapshotEntry>,
    sides: &SnapshotSides<'_>,
    touched: &mut BTreeSet<PathBuf>,
) {
    let holds_something =
        |entries: &PathMap<SnapshotEntry>, folder: &Path| entries.below(folder).next().is_some();
    let stands_empty = |snapshot: &ProjectSnapshot, folder: &Path| {
        matches!(snapshot.entries.get(folder), Some(SnapshotEntry::Directory))
            && !holds_something(&snapshot.entries, folder)
    };
    for ancestor in file.ancestors().skip(1) {
        if ancestor.as_os_str().is_empty()
            || holds_something(merged, ancestor)
            || stands_empty(sides.editor, ancestor)
            || stands_empty(sides.studio, ancestor)
        {
            return;
        }
        if matches!(merged.get(ancestor), Some(SnapshotEntry::Directory)) {
            merged.remove(ancestor);
            touched.insert(ancestor.to_path_buf());
        }
    }
}

/// For each of these stores the first that holds the same scripts.
fn first_with_same_scripts(stores: [Option<&SnapshotEntry>; 4]) -> [usize; 4] {
    let mut first = [0, 1, 2, 3];
    for at in 1..stores.len() {
        let same = |other: &usize| match (stores[*other], stores[at]) {
            (Some(SnapshotEntry::File(left)), Some(SnapshotEntry::File(right))) => {
                first[*other] == *other && hold_same_scripts(left, right)
            }
            _ => false,
        };
        first[at] = (0..at).find(same).unwrap_or(at);
    }
    first
}

/// Whether every side holds each of these script files.
fn stand_on_all_sides(sides: &SnapshotSides<'_>, scripts: &HashMap<String, PathBuf>) -> bool {
    let sides = [
        sides.baseline.unwrap_or(sides.editor),
        sides.editor,
        sides.studio,
    ];
    (scripts.values()).all(|path| sides.iter().all(|side| side.entries.contains_key(path)))
}

/// Brings the script files of every store the merge changed in line with
/// the merged store. A script whose file stands at different paths on the
/// two sides gets its source, merged by its identity, at the path the merged
/// store gives it. A script only one side has gets that side's source there.
/// A file at a path no script of the merged store has is removed, with the
/// folders that leaves empty.
pub(crate) fn settle_script_paths(
    sides: &SnapshotSides<'_>,
    merged: &mut PathMap<SnapshotEntry>,
    conflicts: &mut ConflictLog,
    changes: &mut MergeChanges,
) -> Result<()> {
    let (baseline, editor, studio) = (sides.baseline, sides.editor, sides.studio);
    let is_store = |path: &&PathBuf| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(is_service_settings_file_name)
    };
    // A script stands elsewhere without a change of its store too: one side
    // removed the file, the other gave it its first child or took its last.
    let gone = |(path, _): (&PathBuf, &SnapshotEntry)| {
        is_source_path(path)
            && !editor.entries.contains_key(path)
            && !studio.entries.contains_key(path)
    };
    let gone_from_both = baseline.is_some_and(|baseline| baseline.entries.iter().any(gone));
    // The other side still has the file it had before that.
    let in_two_forms = || {
        let sides = [&editor.entries, &studio.entries];
        (changes.editor.iter().chain(&changes.studio)).any(|path| {
            is_source_path(path)
                && sides[0].contains_key(path) != sides[1].contains_key(path)
                && other_file_form(path)
                    .is_some_and(|other| sides.iter().any(|side| side.contains_key(&other)))
        })
    };
    let every = gone_from_both || in_two_forms();
    let every_store = merged.keys().filter(|_| every).filter(is_store);
    // A store both sides changed from the shared state moved its scripts on
    // both sides too, even where they now hold it alike: a sync that stopped
    // halfway leaves one side holding the result of the other's rename.
    let changed_on_both_sides = baseline.into_iter().flat_map(|baseline| {
        baseline
            .entries
            .iter()
            .filter(|(path, _)| is_store(path))
            .filter_map(|(path, entry)| {
                (editor.entries.get(path) != Some(entry) && studio.entries.get(path) != Some(entry))
                    .then_some(path)
            })
    });
    let settings_paths = changes
        .editor
        .iter()
        .chain(changes.studio.iter())
        .filter(is_store)
        .chain(changed_on_both_sides)
        .chain(every_store)
        .filter(|path| merged.contains_key(*path))
        .cloned()
        .collect::<BTreeSet<_>>();
    let mut touched = BTreeSet::new();
    let mut placed = Vec::new();
    let mut vacated = Vec::new();
    let mut settled_by_identity = HashSet::new();
    let mut identity_conflicts = Vec::new();
    let mut removed = Vec::new();
    for settings_path in settings_paths {
        // Studio's copy has its scripts in the same files under other ids.
        let studio_side = match changes.aligned_studio.contains_key(&settings_path) {
            true => sides.aligned.unwrap_or(studio),
            false => studio,
        };
        let stores = [
            baseline.and_then(|snapshot| snapshot.entries.get(&settings_path)),
            editor.entries.get(&settings_path),
            studio_side.entries.get(&settings_path),
            merged.get(&settings_path),
        ];
        // The copies that hold the same scripts are read once.
        let first = first_with_same_scripts(stores);
        let read = ([0, 1, 2, 3].into_par_iter())
            .map(|at| match stores[at].filter(|_| first[at] == at) {
                Some(store) => scripts_document(Some(store)).map(Some),
                None => Ok(None),
            })
            .collect::<Result<Vec<_>>>()?;
        let selection = crate::app::context::thread_selection();
        let paths = (read.par_iter())
            .map(|store| {
                let _selected = crate::app::context::select_as(selection.clone());
                match store {
                    Some(store) => script_paths_of(store, &settings_path),
                    None => Ok(HashMap::new()),
                }
            })
            .collect::<Result<Vec<_>>>()?;
        let [baseline_paths, editor_paths, studio_paths, merged_paths] =
            first.map(|at| paths[at].clone());
        // A script whose form did not change stays in the file both sides have,
        // but not one that held instances at the last sync or on both sides.
        // Files that lost the store have it in Studio's form only, and one that
        // Studio alone has stays in the file it has there.
        let lost = sides.lost.contains(&settings_path);
        let [had, files_name, studio_names] = [&baseline_paths, &editor_paths, &studio_paths]
            .map(|paths| paths.values().map(PathBuf::as_path).collect::<HashSet<_>>());
        let stands = |path: &Path| [editor, studio].map(|side| side.entries.contains_key(path));
        let merged_paths = paths_as_held(merged_paths, |path| {
            let named = (lost || files_name.contains(path)) && studio_names.contains(path);
            match stands(path) {
                [true, true] => !had.contains(path) && !named,
                [false, true] => other_file_form(path)
                    .is_some_and(|it| studio_names.contains(&*it) && stands(&it) == [false; 2]),
                _ => false,
            }
        });
        if first == [0; 4] && merged_paths == paths[0] && stand_on_all_sides(sides, &merged_paths) {
            (read.into_iter().flatten()).for_each(drop_settings_document);
            continue;
        }
        let merged_store =
            (read[first[3]].as_ref()).context("The merge holds each store it settles")?;
        let baseline_paths = match baseline {
            Some(baseline) => {
                paths_as_held(baseline_paths, |path| baseline.entries.contains_key(path))
            }
            None => baseline_paths,
        };
        // Where the last sync had a script's file under its new name and the
        // store still under the old one, a file there now is another script's.
        let synced =
            |path: &&PathBuf| baseline.is_some_and(|baseline| baseline.entries.contains_key(*path));
        let (named, mut renamed) = (baseline_paths.values()).partition::<HashSet<_>, _>(synced);
        if !renamed.is_empty()
            && !(merged_paths.values()).any(|path| synced(&path) && !named.contains(path))
        {
            renamed.clear();
        }
        // Each side by the identities the merged store uses. Where the merge
        // left a side's store as it was, that store is the merged one.
        let mut editor_by_merged_id = match changes.editor_script_paths.get(&settings_path) {
            Some(paths) => paths_as_held(paths.clone(), |path| editor.entries.contains_key(path)),
            None => paths_as_held(editor_paths.clone(), |path| {
                editor.entries.contains_key(path)
            }),
        };
        editor_by_merged_id.retain(|_, path| !renamed.contains(path));
        let studio_by_merged_id = paths_as_held(
            match changes.aligned_studio.get(&settings_path) {
                Some(aligned) => script_paths_of(aligned, &settings_path)?,
                None if !changes.studio.contains(&settings_path) => merged_paths.clone(),
                None => studio_paths.clone(),
            },
            |path| studio.entries.contains_key(path),
        );
        let no_text = SnapshotEntry::file(Vec::new());
        let [files_have, studio_has] = [&editor_by_merged_id, &studio_by_merged_id].map(|side| {
            std::cell::LazyCell::new(|| side.values().map(PathBuf::as_path).collect::<HashSet<_>>())
        });
        let mut one_sided = Vec::new();
        let mut without_text = HashSet::new();
        let mut unnamed = Vec::new();
        let names = InstanceNames::default();
        for (id, desired) in &merged_paths {
            let found = match (editor_by_merged_id.get(id), studio_by_merged_id.get(id)) {
                (None, Some(_)) => unnamed_script(editor, desired, &editor_by_merged_id),
                _ => None,
            };
            let editor_path = editor_by_merged_id.get(id).or(found.as_ref());
            let (editor_path, studio_path) = match (editor_path, studio_by_merged_id.get(id)) {
                (Some(editor_path), Some(studio_path)) => (editor_path, studio_path),
                (Some(path), None) => {
                    // Where its text went with the store, Studio gets it empty.
                    let text = editor.entries.get(path).or(lost.then_some(&no_text));
                    let unknown = text.is_none() && !baseline_paths.contains_key(id);
                    without_text.extend(unknown.then_some(id.as_str()));
                    let others = path != desired && files_have.contains(desired.as_path());
                    one_sided.push((desired, text, others));
                    continue;
                }
                (None, Some(path)) => {
                    let others = path != desired && studio_has.contains(desired.as_path());
                    one_sided.push((desired, studio.entries.get(path), others));
                    continue;
                }
                (None, None) => continue,
            };
            let baseline_path = baseline_paths.get(id).or(found.as_ref());
            if editor_path == desired
                && studio_path == desired
                && baseline_path.is_none_or(|path| path == desired)
            {
                continue;
            }
            let base = baseline_path
                .and_then(|path| baseline.and_then(|side| script_entry(&side.entries, path)));
            // The files moved it to where Studio did, and lost its store. What
            // stands there in either form may still be another script's file.
            let moved = || {
                let forms = [Some(desired.clone()), other_file_form(desired)];
                let at = (forms.into_iter().flatten())
                    .find(|path| editor.entries.contains_key(path))
                    .filter(|at| !editor_by_merged_id.values().any(|path| path == at))?;
                editor.entries.get(&at)
            };
            let sources = (
                moved().or_else(|| editor.entries.get(editor_path)),
                studio.entries.get(studio_path),
            );
            let source = match (base, sources) {
                // The last sync tells no text of it, so none removed it.
                (None, (Some(text), None) | (None, Some(text))) => Some(text.clone()),
                _ => source_merged_by_identity(
                    (desired, editor_path),
                    (id, merged_store, &names),
                    base,
                    sources,
                    conflicts,
                    &mut identity_conflicts,
                ),
            };
            // One side removed the file, the other moved the script.
            let gone =
                source.is_none() && base.is_some() && sources.0.is_none() != sources.1.is_none();
            if source.is_none() && !gone {
                continue;
            }
            settled_by_identity.extend(
                [
                    Some(desired),
                    Some(editor_path),
                    Some(studio_path),
                    baseline_path,
                ]
                .into_iter()
                .flatten()
                .cloned(),
            );
            match source {
                Some(source) => {
                    merged.insert(desired.clone(), source);
                    placed.push(desired.clone());
                }
                None => removed.push((desired.clone(), base, sources)),
            }
            unnamed.extend(found);
        }
        // A script only one side has takes its text from that side: where a
        // preference brought it back against the other side's removal, and
        // where its path is one that another script had, so the file found there
        // is that script's.
        for (desired, source, others) in one_sided {
            let Some(source @ SnapshotEntry::File(_)) = source else {
                continue;
            };
            if matches!(merged.get(desired), Some(SnapshotEntry::File(_)))
                && !settled_by_identity.contains(desired)
                && !others
            {
                continue;
            }
            merged.insert(desired.clone(), source.clone());
            placed.push(desired.clone());
        }
        leave_out_scripts(merged, &settings_path, &without_text, &mut touched)?;
        let desired_paths = merged_paths.values().collect::<HashSet<_>>();
        let stale = baseline_paths
            .values()
            .chain(editor_paths.values())
            .chain(studio_paths.values())
            .chain(&unnamed)
            .filter(|path| !desired_paths.contains(path) && !renamed.contains(path))
            .cloned()
            .collect::<BTreeSet<_>>();
        for path in stale {
            merged.remove(&path);
            vacated.push(path);
        }
        (read.into_iter().flatten()).for_each(drop_settings_document);
    }
    if baseline.is_none() {
        for path in editor.entries.keys() {
            let Some(plain) = script_file_form(path, false).filter(|plain| {
                is_source_path(path)
                    && studio.entries.contains_key(plain)
                    && !editor.entries.contains_key(plain)
                    && !studio.entries.contains_key(path)
                    && [path, plain].iter().all(|path| merged.contains_key(*path))
            }) else {
                continue;
            };
            let sources = (editor.entries.get(path), studio.entries.get(&plain));
            let source = merge_entry(&plain, None, sources.0, sources.1, true, conflicts).value;
            merged.remove(path);
            merged.extend(source.map(|source| (plain.clone(), source)));
            touched.extend([path.clone(), plain]);
            vacated.push(path.clone());
        }
    }
    // What the path by path merge said about those files is void: a file one
    // side moved away and the other edited is no conflict of its own.
    let settled_paths = settled_by_identity
        .iter()
        .map(|path| conflict_path(path))
        .collect::<HashSet<_>>();
    conflicts.retain(|conflict| {
        !(matches!(
            conflict.kind,
            ConflictKind::Script | ConflictKind::File | ConflictKind::Removal
        ) && conflict.instance.is_none()
            && settled_paths.contains(&conflict.path))
    });
    for conflict in identity_conflicts {
        conflicts.record(conflict);
    }
    for (path, base, (editor, studio)) in removed {
        match merge_entry(&path, base, editor, studio, false, conflicts).value {
            Some(source) => {
                merged.insert(path.clone(), source);
                placed.push(path);
            }
            None => {
                merged.remove(&path);
                vacated.push(path);
            }
        }
    }
    settle_placed_scripts(sides, merged, changes, &placed, &vacated, touched);
    Ok(())
}

/// Takes the `scripts` that neither side has a text of out of a merged store,
/// as a push does: their files went before any sync knew them.
fn leave_out_scripts(
    merged: &mut PathMap<SnapshotEntry>,
    store: &Path,
    scripts: &HashSet<&str>,
    touched: &mut BTreeSet<PathBuf>,
) -> Result<()> {
    if scripts.is_empty() {
        return Ok(());
    }
    let mut document = settings_document(merged.get(store))?;
    let gone = (document.instances.iter().enumerate())
        .filter(|(_, row)| scripts.contains(row.settings_id.as_str()))
        .filter(|(_, row)| !crate::editor::paths::has_own_text(row))
        .map(|(row, _)| row)
        .collect::<Vec<_>>();
    if gone.is_empty() {
        return Ok(());
    }
    let service = service_of(store).context("The store of a script names no service")?;
    let (folder, _) = folder_of_scripts(store)?;
    crate::editor::paths::remove_scripts_without_files(&mut document, &service, &folder, gone)?;
    let held = SnapshotEntry::file(encode_settings_bytecode(&document)?);
    merged.insert(store.to_path_buf(), held);
    touched.insert(store.to_path_buf());
    Ok(())
}

/// Brings the folders of the script files a merge placed and took away, and
/// what it changed on either side, in line with them.
pub(super) fn settle_placed_scripts(
    sides: &SnapshotSides<'_>,
    merged: &mut PathMap<SnapshotEntry>,
    changes: &mut MergeChanges,
    placed: &[PathBuf],
    vacated: &[PathBuf],
    mut touched: BTreeSet<PathBuf>,
) {
    let (editor, studio) = (sides.editor, sides.studio);
    touched.extend(placed.iter().chain(vacated).cloned());
    for path in placed {
        place_directories_above(path, merged, sides, &mut touched);
    }
    for path in vacated {
        drop_directories_emptied_above(path, merged, sides, &mut touched);
    }
    for path in touched {
        let merged_entry = merged.get(&path);
        if entries_equivalent(&path, editor.entries.get(&path), merged_entry) {
            changes.editor.remove(&path);
        } else {
            changes.editor.insert(path.clone());
        }
        if entries_equivalent(&path, studio.entries.get(&path), merged_entry) {
            changes.studio.remove(&path);
        } else {
            changes.studio.insert(path);
        }
    }
    for path in placed {
        keep_directories_implied_by_file(path, merged, sides, changes);
    }
}

pub(crate) fn merge_entry(
    path: &Path,
    base: Option<&SnapshotEntry>,
    editor: Option<&SnapshotEntry>,
    studio: Option<&SnapshotEntry>,
    first_pairing: bool,
    conflicts: &mut ConflictLog,
) -> MergedEntry {
    // A part of the project file that no sync had yet gave nothing.
    let nothing = SnapshotEntry::file(b"{}");
    let (base, first_pairing) = match base {
        None if config::project_part(path).is_some() => (Some(&nothing), false),
        _ => (base, first_pairing),
    };
    let unchanged = |side: Option<&SnapshotEntry>| {
        if first_pairing {
            side.is_none()
        } else {
            entries_equivalent(path, side, base)
        }
    };
    let value = if entries_equivalent(path, editor, studio) {
        editor.cloned()
    } else if unchanged(editor) {
        studio.cloned()
    } else if unchanged(studio) {
        editor.cloned()
    } else {
        merge_conflicting_entry(path, base, editor, studio, first_pairing, conflicts)
    };
    MergedEntry {
        editor_changed: !entries_equivalent(path, editor, value.as_ref()),
        studio_changed: !entries_equivalent(path, studio, value.as_ref()),
        value,
        aligned_studio: None,
        editor_script_paths: None,
        named_otherwise: Vec::new(),
    }
}

/// What a path both sides changed ends as: the line merge of a script, else
/// the side its conflict takes. A conflict where a folder or a link stands
/// on a side is never settled by choosing a side; it keeps the files.
pub(crate) fn merge_conflicting_entry(
    path: &Path,
    base: Option<&SnapshotEntry>,
    editor: Option<&SnapshotEntry>,
    studio: Option<&SnapshotEntry>,
    first_pairing: bool,
    conflicts: &mut ConflictLog,
) -> Option<SnapshotEntry> {
    let ordinary_file_conflict = ((first_pairing || base.is_none())
        && matches!(editor, Some(SnapshotEntry::File(_)))
        && matches!(studio, Some(SnapshotEntry::File(_))))
        || (matches!(base, Some(SnapshotEntry::File(_)))
            && matches!(editor, None | Some(SnapshotEntry::File(_)))
            && matches!(studio, None | Some(SnapshotEntry::File(_))));
    if !first_pairing
        && is_source_path(path)
        && let (Some(editor), Some(studio)) = (editor, studio)
        && let Some(merged) = merged_source(base, editor, studio)
    {
        return Some(merged);
    }
    let values = (!first_pairing && config::is_described_json(path))
        .then(|| merged_values(base, editor, studio))
        .flatten();
    if let Some((merged, false)) = values {
        return Some(merged);
    }
    let removed_by = match (base, editor, studio) {
        (Some(SnapshotEntry::File(_)), None, Some(_)) => Some("the files"),
        (Some(SnapshotEntry::File(_)), Some(_), None) => Some("Studio"),
        _ => None,
    };
    let shown = conflict_path(path);
    let (kind, detail) = match removed_by {
        Some(remover) => (
            ConflictKind::Removal,
            format!(
                "{shown}: {} changed it and {remover} removed it",
                if remover == "Studio" {
                    "the files"
                } else {
                    "Studio"
                }
            ),
        ),
        None if is_source_path(path) => (
            ConflictKind::Script,
            format!("{shown} changed on both sides"),
        ),
        None => (ConflictKind::File, format!("{shown} changed on both sides")),
    };
    let mut conflict = Conflict::new(kind, path, detail).texts(base, editor, studio);
    if !ordinary_file_conflict {
        conflict = conflict.undecidable();
        conflict
            .detail
            .push_str("; a folder or link stands on one side, so settle it by hand");
    }
    match conflicts.settle(conflict) {
        Some(ConflictSide::Studio) => studio.cloned(),
        Some(ConflictSide::Editor) => values.map(|(merged, _)| merged).or_else(|| editor.cloned()),
        None => editor.cloned(),
    }
}

/// A file of values both sides edited since the last sync, merged value by
/// value in the layout of the files' side, whose value stands where both
/// changed one, and whether there is such a value.
fn merged_values(
    base: Option<&SnapshotEntry>,
    editor: Option<&SnapshotEntry>,
    studio: Option<&SnapshotEntry>,
) -> Option<(SnapshotEntry, bool)> {
    let text = |entry: Option<&SnapshotEntry>| match entry {
        Some(SnapshotEntry::File(bytes)) => String::from_utf8(bytes.to_vec()).ok(),
        _ => None,
    };
    let (base, editor, studio) = (text(base)?, text(editor)?, text(studio)?);
    let [base, mine, theirs] =
        [&base, &editor, &studio].map(|text| config::parse_jsonc_value(text).ok());
    let mut clashed = false;
    let merged = config::merged_json(Some(&base?), Some(&mine?), Some(&theirs?), &mut clashed)?;
    let written = config::jsonc_holding(&editor, &merged).ok()?;
    Some((SnapshotEntry::file(written.into_bytes()), clashed))
}

/// A script both sides edited since the last sync, merged line by line (see
/// `text_merge`): an edit of one side to lines the other left alone is kept,
/// whichever side made it. Where the two edits conflict there is no merged
/// text: the script is one choice between the two sides' whole texts.
fn merged_source(
    base: Option<&SnapshotEntry>,
    editor: &SnapshotEntry,
    studio: &SnapshotEntry,
) -> Option<SnapshotEntry> {
    use crate::collab::document::with_line_endings_of;

    let (Some(SnapshotEntry::File(base)), SnapshotEntry::File(editor), SnapshotEntry::File(studio)) =
        (base, editor, studio)
    else {
        return None;
    };
    // Studio holds a script with line feeds alone; the three texts are merged
    // that way and the file keeps the line endings it had.
    let text = |bytes: &[u8]| {
        String::from_utf8(crate::system::text::normalized_source_bytes(bytes).collect()).ok()
    };
    // A file that mixes line endings, or ends lines with a carriage return
    // alone, cannot get its own endings back after the merge; it keeps the
    // old handling.
    if crate::system::text::has_mixed_line_ends(editor) {
        return None;
    }
    let (base, editor_text, studio) = (text(base)?, text(editor)?, text(studio)?);
    let merged = text_merge::merge_script_lines(&base, &editor_text, &studio)?;
    let merged = with_line_endings_of(merged, std::str::from_utf8(editor).ok()?);
    Some(SnapshotEntry::file(merged.into_bytes()))
}

pub(crate) fn is_source_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| matches!(extension.to_ascii_lowercase().as_str(), "lua" | "luau"))
}

pub(crate) fn entries_equivalent(
    path: &Path,
    left: Option<&SnapshotEntry>,
    right: Option<&SnapshotEntry>,
) -> bool {
    match (left, right) {
        (Some(SnapshotEntry::File(left)), Some(SnapshotEntry::File(right)))
            if is_source_path(path) =>
        {
            left == right
                || crate::system::text::normalized_source_bytes(left)
                    .eq(crate::system::text::normalized_source_bytes(right))
        }
        (Some(SnapshotEntry::File(left)), Some(SnapshotEntry::File(right)))
            if left != right && config::is_described_json(path) =>
        {
            let values = |bytes: &[u8]| {
                let text = std::str::from_utf8(bytes).ok()?;
                config::parse_jsonc_value(text).ok()
            };
            values(left).is_some_and(|left| values(right) == Some(left))
        }
        _ => left == right,
    }
}

pub(crate) fn decoded_settings_document(entry: Option<&SnapshotEntry>) -> Result<SettingsBytecode> {
    let mut document = match entry {
        Some(SnapshotEntry::File(bytes)) => {
            crate::settings::bytecode::decode_settings_bytecode_holding(bytes)
        }
        None => Ok(SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: Vec::new(),
        }),
        Some(_) => bail!("A Renium settings store is not a regular file"),
    }?;
    stabilize_settings_reference_ids(&mut document);
    // The references that took ids stand in objects of their own.
    document.instances.par_iter_mut().for_each(|instance| {
        instance.properties.share();
        instance.attributes.share();
    });
    Ok(document)
}

pub(crate) fn editor_settings_document(entry: Option<&SnapshotEntry>) -> Result<SettingsBytecode> {
    decoded_settings_document(entry)
}

pub(crate) fn settings_document(entry: Option<&SnapshotEntry>) -> Result<SettingsBytecode> {
    let mut document = decoded_settings_document(entry)?;
    canonicalize_settings_property_names(&mut document)?;
    Ok(document)
}

/// Stores that the last sync knew and the files no longer hold say nothing
/// about their services: they are never read as "every instance deleted".
pub(crate) fn missing_store_message<P: AsRef<Path>>(paths: &[P]) -> String {
    let named = super::conflict::named_paths(paths);
    if let [path] = paths {
        let service = service_of(path.as_ref()).unwrap_or_else(|| "SERVICE".into());
        return format!(
            "{named} is missing. A deleted store never empties its service in Studio. Restore the file and push it with `rbx ps {named} -u`, or write it from Studio again with `rbx pl -s {service}`"
        );
    }
    format!(
        "{named} are missing. A deleted store never empties its service in Studio. Restore the files and push them with `rbx ps`, or write them from Studio again with `rbx pl`"
    )
}

/// The service of the store at `path`, from the project's root.
pub(super) fn service_of(path: &Path) -> Option<String> {
    crate::project::storage::store_target(path)?
        .into_iter()
        .next()
}

pub(crate) fn short_reconciliation_value(value: Option<&Value>) -> String {
    let text = value.map_or_else(
        || "<absent>".to_string(),
        |value| crate::settings::held::resolve(value).to_string(),
    );
    if text.len() <= 96 {
        text
    } else {
        format!("{}...", text.chars().take(93).collect::<String>())
    }
}

pub(crate) fn first_record_difference(
    class_name: &str,
    observed: (&Map<String, Value>, &Map<String, Value>),
    expected: (&Map<String, Value>, &Map<String, Value>),
) -> Option<String> {
    let mut names = observed
        .0
        .keys()
        .chain(expected.0.keys())
        .collect::<Vec<_>>();
    names.sort();
    names.dedup();
    let database = rbx_reflection_database::get().ok();
    for name in names {
        let left = observed.0.get(name);
        let right = expected.0.get(name);
        if !crate::settings::equivalence::reconciliation_property_compares(
            database,
            class_name,
            name,
            left.or(right).unwrap_or(&Value::Null),
            left.is_some(),
            right.is_some(),
        ) {
            continue;
        }
        if !reconciliation_property_values_equal(class_name, name, left, right) {
            return Some(format!(
                "Studio {name} is {}; the files have {}",
                short_reconciliation_value(left),
                short_reconciliation_value(right)
            ));
        }
    }
    let mut names = observed
        .1
        .keys()
        .chain(expected.1.keys())
        .collect::<Vec<_>>();
    names.sort();
    names.dedup();
    for name in names {
        if crate::settings::equivalence::is_engine_managed_attribute(name) {
            continue;
        }
        let left = observed.1.get(name);
        let right = expected.1.get(name);
        let equal = left
            .zip(right)
            .is_some_and(|(left, right)| reconciliation_values_equal(left, right, false));
        if !equal {
            return Some(format!(
                "Studio attribute {name} is {}; the files have {}",
                short_reconciliation_value(left),
                short_reconciliation_value(right)
            ));
        }
    }
    None
}

pub(crate) fn first_three_way_property_difference(
    baseline: &SettingsBytecode,
    editor: &SettingsBytecode,
    studio: &SettingsBytecode,
) -> Option<String> {
    let editor_by_id = editor
        .instances
        .iter()
        .map(|instance| (instance.settings_id.as_str(), instance))
        .collect::<HashMap<_, _>>();
    let studio_by_id = studio
        .instances
        .iter()
        .map(|instance| (instance.settings_id.as_str(), instance))
        .collect::<HashMap<_, _>>();
    for base in &baseline.instances {
        let (Some(editor), Some(studio)) = (
            editor_by_id.get(base.settings_id.as_str()).copied(),
            studio_by_id.get(base.settings_id.as_str()).copied(),
        ) else {
            continue;
        };
        if base.properties == editor.properties && base.properties == studio.properties {
            continue;
        }
        let keys = base
            .properties
            .keys()
            .chain(editor.properties.keys())
            .chain(studio.properties.keys())
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        for name in keys {
            let baseline_value = reconciliation_property_value(&base.properties, name);
            let editor_value = reconciliation_property_value(&editor.properties, name);
            let studio_value = reconciliation_property_value(&studio.properties, name);
            let editor_changed = !reconciliation_property_values_equal(
                &base.class_name,
                name,
                baseline_value,
                editor_value,
            );
            let studio_changed = !reconciliation_property_values_equal(
                &base.class_name,
                name,
                baseline_value,
                studio_value,
            );
            if editor_changed || studio_changed {
                return Some(format!(
                    "{} ({}) {name}: baseline={} editor={} studio={} editor_changed={editor_changed} studio_changed={studio_changed}",
                    base.name,
                    base.settings_id,
                    short_reconciliation_value(baseline_value),
                    short_reconciliation_value(editor_value),
                    short_reconciliation_value(studio_value),
                ));
            }
        }
    }
    None
}

fn pass<T>(label: &str, run: impl FnOnce() -> T) -> T {
    let _span = crate::app::profile::span(label);
    run()
}

pub(crate) fn merge_settings_entry(
    path: &Path,
    sides: &SnapshotSides<'_>,
    first_pairing: bool,
    conflicts: &mut ConflictLog,
) -> Result<MergedEntry> {
    let base = sides
        .baseline
        .and_then(|snapshot| snapshot.entries.get(path));
    let editor = sides.editor.entries.get(path);
    let studio = sides.studio.entries.get(path);
    if editor == studio {
        return Ok(MergedEntry {
            value: editor.cloned(),
            editor_changed: false,
            studio_changed: false,
            aligned_studio: None,
            editor_script_paths: None,
            named_otherwise: Vec::new(),
        });
    }
    let open_before = conflicts.open().len();
    let unlike = pass("store merge: instances that differ read", || {
        let paired = sides.paired.and_then(|changes| changes.get(path));
        let aligned = sides.aligned.and_then(|studio| studio.entries.get(path));
        unlike_rows([base, editor, studio], paired, aligned)
    })
    .with_context(|| format!("Could not merge {}", path.display()))?;
    let (rows, base_doc, mut editor_doc, mut studio_doc) = match unlike {
        Some(([base, editor, studio], rows)) => (Some(rows), Some(base), editor, studio),
        None => (
            None,
            None,
            pass("store merge: files decoded", || settings_document(editor))
                .with_context(|| format!("Could not read the store {}", path.display()))?,
            pass("store merge: Studio decoded", || settings_document(studio))
                .with_context(|| format!("Could not read Studio's copy of {}", path.display()))?,
        ),
    };
    if pass("store merge: sides compared", || {
        settings_documents_equivalent(&editor_doc, &studio_doc)
            || super::verify::differs_only_in_externally_managed_fields(&editor_doc, &studio_doc)
    }) {
        return Ok(MergedEntry {
            value: editor.cloned(),
            editor_changed: false,
            studio_changed: false,
            aligned_studio: None,
            editor_script_paths: None,
            named_otherwise: named_otherwise(&editor_doc, &[&studio_doc]),
        });
    }
    pass("store merge: derived properties removed", || {
        remove_reconciliation_derived_properties(&mut editor_doc);
        remove_reconciliation_derived_properties(&mut studio_doc);
    });
    let mut names = (rows.as_ref()).map_or_else(Default::default, |rows| rows.names());
    let editor_script_paths;
    let mut taken_from_files = false;
    let mut otherwise = Vec::new();
    let (merged, editor_equivalent, studio_equivalent, aligned_studio) = if first_pairing {
        let previous_conflicts = conflicts.open().len();
        super::verify::align_externally_managed_root_properties(&editor_doc, &mut studio_doc);
        let alignment = align_first_pairing(
            path,
            &mut editor_doc,
            &mut studio_doc,
            &mut names,
            conflicts,
        );
        editor_script_paths = script_paths_of(&editor_doc, path)?;
        crate::settings::equivalence::inherit_workspace_viewport_reference(
            &mut editor_doc,
            &studio_doc,
        );
        align_reconciliation_protected_workspace_cameras(&editor_doc, &mut studio_doc);
        if conflicts.open().len() > previous_conflicts {
            let studio_equivalent = settings_documents_equivalent(&studio_doc, &editor_doc);
            (editor_doc, true, studio_equivalent, Some(studio_doc))
        } else {
            let no_source_changes = HashSet::new();
            let empty = SettingsBytecode {
                version: editor_doc.version.max(studio_doc.version),
                instances: Vec::new(),
            };
            let merged = merge_reconciliation_settings_documents(
                path,
                [&empty, &editor_doc, &studio_doc],
                &names,
                conflicts,
                &no_source_changes,
                &no_source_changes,
            );
            let editor_equivalent = !alignment.editor_overwritten
                && settings_documents_equivalent(&editor_doc, &merged);
            let studio_equivalent = alignment.studio_before.is_none()
                && settings_documents_equivalent(&studio_doc, &merged);
            (
                merged,
                editor_equivalent,
                studio_equivalent,
                Some(alignment.studio_before.unwrap_or(studio_doc)),
            )
        }
    } else {
        let mut base_doc = match base_doc {
            Some(document) => document,
            None => pass("store merge: last sync decoded", || settings_document(base))?,
        };
        pass("store merge: derived properties removed", || {
            remove_reconciliation_derived_properties(&mut base_doc);
        });
        if rows.is_none() {
            let referenced_elsewhere = pass("store merge: reassigned ids", || {
                reassigned_ids_referenced_by_other_stores(
                    path,
                    sides.editor,
                    &base_doc,
                    &editor_doc,
                )
            })?;
            release_reassigned_editor_ids(
                &base_doc,
                &mut editor_doc,
                &studio_doc,
                &referenced_elsewhere,
            );
            pass("store merge: ids aligned to the last sync", || {
                super::pairing::align_editor_ids_to_baseline(&base_doc, &mut editor_doc);
                align_observation_ids_to_baseline(&base_doc, &mut studio_doc);
            });
        }
        pass("store merge: new instances paired", || {
            align_new_instance_ids(&base_doc, &editor_doc, &mut studio_doc)
        })?;
        pass("store merge: viewport camera", || {
            crate::settings::equivalence::inherit_workspace_viewport_reference(
                &mut editor_doc,
                &studio_doc,
            );
            align_reconciliation_protected_workspace_cameras(&editor_doc, &mut studio_doc);
            super::verify::align_externally_managed_root_properties(&editor_doc, &mut base_doc);
            super::verify::align_externally_managed_root_properties(&editor_doc, &mut studio_doc);
        });
        pass("store merge: equivalent values aligned", || {
            otherwise = named_otherwise(&editor_doc, &[&base_doc, &studio_doc]);
            let there = sides.aligned.unwrap_or(sides.studio);
            let (mut files_trees, mut studio_trees) = (HashMap::new(), HashMap::new());
            let standing_at = reference_settlement::standing_at;
            follow_moved_targets(
                &mut base_doc,
                [&mut editor_doc, &mut studio_doc],
                |[files, studio]| {
                    let files = standing_at(files, &sides.editor.entries, &mut files_trees)?;
                    let studio = standing_at(studio, &there.entries, &mut studio_trees)?;
                    Ok(files.is_some() && files == studio)
                },
            )?;
            super::silence::say_what_studio_held(&mut base_doc, [&editor_doc, &studio_doc]);
            align_equivalent_values(&base_doc, &mut editor_doc);
            align_equivalent_values(&base_doc, &mut studio_doc);
            align_equivalent_values(&editor_doc, &mut studio_doc);
            Ok::<_, anyhow::Error>(())
        })?;
        pass("store merge: package links", || {
            protect_package_links(
                path,
                Some(&base_doc),
                &mut editor_doc,
                &mut studio_doc,
                &names,
                conflicts,
            );
        });
        pass("store merge: script guids", || {
            align_transient_script_guids(&mut base_doc, &mut editor_doc, &mut studio_doc);
        });
        editor_script_paths = pass("store merge: script paths", || {
            script_paths_of(&editor_doc, path)
        })?;
        if global_log_enabled(5) {
            let _span = crate::app::profile::span("store merge: first difference logged");
            log_global(
                5,
                format_args!(
                    "[renium] reconcile first property difference in {}: {}",
                    path.display(),
                    first_three_way_property_difference(&base_doc, &editor_doc, &studio_doc)
                        .unwrap_or_else(|| "none".to_string())
                ),
            );
        }
        let baseline_entries = &sides
            .baseline
            .context("A reconciliation baseline is missing")?
            .entries;
        let (editor_source_changes, studio_source_changes) =
            pass("store merge: script sources", || {
                let base_paths = source_paths_by_settings_index(&base_doc, path)?;
                let editor = changed_script_source_ids(
                    path,
                    (&base_doc, &base_paths),
                    baseline_entries,
                    &editor_doc,
                    &sides.editor.entries,
                )?;
                let studio = changed_script_source_ids(
                    path,
                    (&base_doc, &base_paths),
                    baseline_entries,
                    &studio_doc,
                    &sides.studio.entries,
                )?;
                anyhow::Ok((editor, studio))
            })?;
        let equivalent = |label, left: &SettingsBytecode, right: &SettingsBytecode| -> bool {
            pass(label, || settings_documents_equivalent(left, right))
        };
        let taken = |document: &mut SettingsBytecode| SettingsBytecode {
            version: document.version,
            instances: std::mem::take(&mut document.instances),
        };
        let settled = if equivalent(
            "store merge: aligned sides compared",
            &editor_doc,
            &studio_doc,
        ) {
            taken_from_files = true;
            (taken(&mut editor_doc), true, true, None)
        } else if editor_source_changes.is_empty()
            && equivalent(
                "store merge: files against the last sync",
                &editor_doc,
                &base_doc,
            )
        {
            (taken(&mut studio_doc), false, true, None)
        } else if studio_source_changes.is_empty()
            && equivalent(
                "store merge: Studio against the last sync",
                &studio_doc,
                &base_doc,
            )
        {
            taken_from_files = true;
            (
                taken(&mut editor_doc),
                true,
                false,
                Some(taken(&mut studio_doc)),
            )
        } else {
            let merged = pass("store merge: three-way merge", || {
                merge_reconciliation_settings_documents(
                    path,
                    [&base_doc, &editor_doc, &studio_doc],
                    &names,
                    conflicts,
                    &editor_source_changes,
                    &studio_source_changes,
                )
            });
            let editor_equivalent =
                equivalent("store merge: files against the merge", &editor_doc, &merged);
            let studio_equivalent = equivalent(
                "store merge: Studio against the merge",
                &studio_doc,
                &merged,
            );
            (
                merged,
                editor_equivalent,
                studio_equivalent,
                Some(taken(&mut studio_doc)),
            )
        };
        pass("store merge: documents dropped", || {
            drop_settings_documents(base_doc, editor_doc);
            drop_settings_document(studio_doc);
        });
        settled
    };
    // What waits for a decision may leave out an instance that holds others, or
    // have two hold each other; nothing of it is applied.
    let undecided = editor.filter(|_| conflicts.open().len() > open_before);
    let value = match undecided {
        Some(files) => files.clone(),
        None => SnapshotEntry::File(
            pass("store merge: merged encoded", || match &rows {
                Some(rows) if taken_from_files => rows.files.encoded(merged, None),
                Some(rows) => rows.studio.encoded(merged, aligned_studio.as_ref()),
                None => {
                    let encoded = encode_settings_bytecode(&merged);
                    drop_settings_document(merged);
                    encoded
                }
            })
            .with_context(|| format!("Failed to merge {}", path.display()))?
            .into(),
        ),
    };
    let studio_changed = studio.is_none() || !studio_equivalent;
    Ok(MergedEntry {
        value: Some(value),
        editor_changed: editor.is_none() || !editor_equivalent,
        studio_changed,
        aligned_studio: aligned_studio
            .filter(|_| studio.is_some() && studio_changed)
            .map(|document| match &rows {
                Some(rows) => rows.studio.with_the_rest_unread(document),
                None => document,
            }),
        editor_script_paths: Some(editor_script_paths),
        named_otherwise: otherwise,
    })
}

/// The identities this store reuses for another instance that some other store
/// of the same files references; those stores are decoded only when a reuse
/// exists.
fn reassigned_ids_referenced_by_other_stores(
    path: &Path,
    editor: &ProjectSnapshot,
    base_doc: &SettingsBytecode,
    editor_doc: &SettingsBytecode,
) -> Result<HashSet<String>> {
    let reassigned = super::pairing::reassigned_ids(base_doc, editor_doc).collect::<HashSet<_>>();
    let mut referenced = HashSet::new();
    if reassigned.is_empty() {
        return Ok(referenced);
    }
    for (other_path, entry) in &editor.entries {
        if other_path == path
            || !other_path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(is_service_settings_file_name)
        {
            continue;
        }
        let document = settings_document(Some(entry))?;
        for instance in &document.instances {
            for value in instance
                .properties
                .values()
                .chain(instance.attributes.values())
            {
                collect_referenced_ids(value, &reassigned, &mut referenced);
            }
        }
    }
    Ok(referenced)
}

fn collect_referenced_ids(value: &Value, wanted: &HashSet<&str>, output: &mut HashSet<String>) {
    match value {
        Value::Array(values) => {
            for value in values {
                collect_referenced_ids(value, wanted, output);
            }
        }
        Value::Object(object) => {
            let reference = if object.get("_type").and_then(Value::as_str) == Some("Ref") {
                Some(object)
            } else {
                object.get("Ref").and_then(Value::as_object)
            };
            if let Some(reference) = reference {
                for selector in ["settingsId", "instanceId"] {
                    if let Some(id) = reference.get(selector).and_then(Value::as_str)
                        && wanted.contains(id)
                    {
                        output.insert(id.to_string());
                    }
                }
            }
            for (key, value) in object {
                if key != "Ref" {
                    collect_referenced_ids(value, wanted, output);
                }
            }
        }
        _ => {}
    }
}

/// Merges one store's three documents (the last sync, the files, Studio);
/// its conflicts go to `conflicts`, each settled by its decision first.
pub(crate) fn merge_reconciliation_settings_documents(
    store: &Path,
    documents: [&SettingsBytecode; 3],
    names: &[InstanceNames<'_>; 3],
    conflicts: &mut ConflictLog,
    editor_source_changes: &HashSet<String>,
    studio_source_changes: &HashSet<String>,
) -> SettingsBytecode {
    let [base, editor, studio] = documents;
    let aligned_additions = aligned_additions(editor, studio);
    let mut resolver = StoreResolver {
        store,
        documents,
        names,
        log: conflicts,
    };
    let (merged, open) = merge_aligned_settings_documents(
        base,
        studio,
        editor,
        &mut resolver,
        [&names[2], &names[1], &names[0]],
        (studio_source_changes, editor_source_changes),
        &aligned_additions,
    );
    // An orphan that is itself one side's removal is that removal's
    // conflict, which is open on its own.
    for conflict in open {
        if !conflict.part_of_removal {
            let conflict = resolver.conflict(&conflict);
            resolver.log.record(conflict);
        }
    }
    merged
}

/// The ids of the instances both sides hold as one.
fn aligned_additions(editor: &SettingsBytecode, studio: &SettingsBytecode) -> HashSet<String> {
    let mut interner = PathInterner::new();
    let editor_paths = structural_path_ids(editor, &mut interner);
    let studio_paths = structural_path_ids(studio, &mut interner);
    let editor_by_id = editor
        .instances
        .iter()
        .zip(editor_paths)
        .map(|(instance, path)| (instance.settings_id.as_str(), path))
        .collect::<HashMap<_, _>>();
    let editor_persistent = persistent_identity_index(editor);
    let studio_persistent = persistent_identity_index(studio);
    let rows = (editor.instances.iter())
        .map(|instance| (instance.settings_id.as_str(), instance))
        .collect::<HashMap<_, _>>();
    // The same place, but for a folder that stands for the script there.
    let is_in_place = |row: usize| {
        let mut above = Some(&studio.instances[row]);
        let mut stands_for_other = false;
        while let Some(instance) = above {
            let Some(other) = rows.get(instance.settings_id.as_str()) else {
                return false;
            };
            let as_folder = are_script_and_folder(instance, other);
            if instance.name != other.name || !as_folder && instance.class_name != other.class_name
            {
                return false;
            }
            stands_for_other |= as_folder;
            above = (instance.parent_index).map(|parent| &studio.instances[parent]);
        }
        stands_for_other
    };
    studio
        .instances
        .iter()
        .zip(studio_paths)
        .enumerate()
        .filter(|(index, (instance, path))| {
            editor_by_id.get(instance.settings_id.as_str()) == Some(path)
                || persistent_identity(instance).is_some_and(|id| {
                    studio_persistent.get(id) == Some(&Some(*index))
                        && editor_persistent.get(id).copied().flatten().is_some_and(
                            |editor_index| {
                                let matched = &editor.instances[editor_index];
                                matched.settings_id == instance.settings_id
                                    && matched.class_name == instance.class_name
                            },
                        )
                })
                || is_in_place(*index)
        })
        .map(|(_, (instance, _))| instance.settings_id.clone())
        .collect()
}

/// Settles a store merge's conflicts by the comparison's decisions. The
/// store merge's ours is Studio and its theirs the files.
struct StoreResolver<'a> {
    store: &'a Path,
    documents: [&'a SettingsBytecode; 3],
    names: &'a [InstanceNames<'a>; 3],
    log: &'a mut ConflictLog,
}

impl StoreResolver<'_> {
    fn conflict(&self, conflict: &VcMergeConflict) -> Conflict {
        let [in_studio, in_files] = [(0, 2), (1, 1)].map(|(side, at)| {
            conflict.rows[side].map(|row| self.names[at].path(self.documents[at], row))
        });
        store_conflict(
            self.store,
            conflict,
            in_files.as_deref(),
            in_studio.as_deref(),
        )
    }

    /// Whether the conflict is over what Studio itself keeps in a
    /// HumanoidDescription for its values. It goes with a description that
    /// the files removed and Studio left as it was.
    fn goes_with_its_description(&self, conflict: &VcMergeConflict) -> bool {
        let [base, editor, studio] = self.documents;
        let at = |document: &SettingsBytecode, id: &str| {
            (document.instances.iter()).position(|row| row.settings_id == id)
        };
        let is_removal = matches!(
            conflict.kind,
            VcConflictKind::Orphan | VcConflictKind::Removal
        );
        let part = is_removal.then(|| at(studio, &conflict.settings_id));
        let Some(above) = (part.flatten()).and_then(|row| studio.instances[row].parent_index)
        else {
            return false;
        };
        let description = &studio.instances[above];
        description.class_name == "HumanoidDescription"
            && at(editor, &description.settings_id).is_none()
            && at(base, &description.settings_id).is_some_and(|row| {
                super::pairing::settings_instances_equal(base, row, studio, above)
            })
    }
}

impl VcResolve for StoreResolver<'_> {
    fn resolve(&mut self, conflict: &VcMergeConflict) -> Option<bool> {
        if conflict.part_of_removal {
            return None;
        }
        if self.goes_with_its_description(conflict) {
            return Some(false);
        }
        let mut record = self.conflict(conflict);
        self.log
            .consult(&mut record, conflict.follows.map(studio_when))
            .map(|side| side == ConflictSide::Studio)
    }

    fn restored(&mut self, settings_id: &str, by: &VcMergeConflict) {
        let mut record = self.conflict(by);
        self.log
            .restored(&conflict_path(self.store), settings_id, &mut record);
    }
}

/// What deciding each side does, for a conflict whose outcome reaches
/// beyond its own field.
fn effects_sentence(conflict: &VcMergeConflict) -> String {
    conflict
        .effects
        .as_ref()
        .map(|[studio, files]| format!("; deciding studio {studio}; deciding editor {files}"))
        .unwrap_or_default()
}

fn studio_when(ours: bool) -> ConflictSide {
    if ours {
        ConflictSide::Studio
    } else {
        ConflictSide::Editor
    }
}

/// A store merge's conflict as a record, its sides named: the merge's ours
/// is Studio and its theirs the files.
fn store_conflict(
    store: &Path,
    conflict: &VcMergeConflict,
    in_files: Option<&str>,
    in_studio: Option<&str>,
) -> Conflict {
    let place = in_files.or(in_studio).unwrap_or_default();
    let at = place_on_both(place, in_studio);
    let field = conflict.field.as_deref().unwrap_or_default();
    let values = conflict.values.as_ref();
    let base = values.and_then(|values| values.base.as_ref());
    let studio = values.and_then(|values| values.ours.as_ref());
    let files = values.and_then(|values| values.theirs.as_ref());
    let holder = |studio: Option<&Value>| {
        if studio.is_some() {
            "Studio"
        } else {
            "the files"
        }
    };
    let other = |studio: Option<&Value>| {
        if studio.is_some() {
            "the files"
        } else {
            "Studio"
        }
    };
    let (kind, discriminator, detail) = match conflict.kind {
        VcConflictKind::Property | VcConflictKind::Attribute => {
            let kind = if conflict.kind == VcConflictKind::Property {
                ConflictKind::Property
            } else {
                ConflictKind::Attribute
            };
            (
                kind,
                "",
                values_sentence(
                    &format!("{at}: {} {field}", kind.name()),
                    Some(base),
                    files,
                    studio,
                ),
            )
        }
        VcConflictKind::Name => (
            ConflictKind::Name,
            "",
            values_sentence(&format!("{at}: name"), Some(base), files, studio),
        ),
        VcConflictKind::ClassName => (
            ConflictKind::Class,
            "",
            values_sentence(&format!("{at}: class"), Some(base), files, studio),
        ),
        VcConflictKind::Parent => (
            ConflictKind::Parent,
            "",
            values_sentence(&format!("{at}: parent"), Some(base), files, studio),
        ),
        VcConflictKind::Orphan => (
            ConflictKind::Removal,
            "orphan",
            format!(
                "{at}: {} put it under a parent {} removed{}",
                holder(studio),
                other(studio),
                effects_sentence(conflict)
            ),
        ),
        VcConflictKind::Removal => (
            ConflictKind::Removal,
            "",
            format!(
                "{at}: {} changed it and {} removed it{}",
                holder(studio),
                other(studio),
                effects_sentence(conflict)
            ),
        ),
        VcConflictKind::Cycle => (
            ConflictKind::Parent,
            if conflict.decidable {
                "cycle"
            } else {
                "cycle left"
            },
            format!(
                "{at}: {}{}",
                conflict
                    .detail
                    .strip_prefix("Parent: ")
                    .unwrap_or(&conflict.detail),
                if conflict.decidable {
                    ""
                } else {
                    " that a decision left standing"
                }
            ),
        ),
        VcConflictKind::Reference => (
            ConflictKind::Reference,
            "",
            format!(
                "{at}: {field} refers to {}, which {} removed{}",
                quoted_value(studio.or(files)),
                other(studio),
                effects_sentence(conflict)
            ),
        ),
    };
    let mut record = Conflict::new(kind, store, detail)
        .instance(&conflict.settings_id, place.to_string())
        .discriminated(discriminator);
    if let Some(field) = &conflict.field {
        record = record.field(field);
    }
    record = match conflict.kind {
        // What each side holds the parent or target at; the last sync's is
        // not known here.
        VcConflictKind::Orphan | VcConflictKind::Cycle | VcConflictKind::Reference => {
            let mut record = record.values(None, files, studio);
            record.absent.retain(|place| place != "base");
            record
        }
        _ => record.values(base, files, studio),
    };
    if !conflict.decidable {
        record = record.undecidable();
    }
    record
}

#[test]
fn the_first_difference_of_a_merge_names_who_has_it() {
    let store = |value: f64| {
        let mut door = crate::tests::support::settings_instance("door", "Door", "Part", Some(0));
        let transparency = serde_json::json!(value);
        door.properties.insert("Transparency".into(), transparency);
        crate::tests::support::settings_document(vec![
            crate::tests::support::settings_instance("root", "Workspace", "Workspace", None),
            door,
        ])
    };
    let (last, other) = (store(0.5), store(0.75));
    let told = first_three_way_property_difference(&last, &last, &other).unwrap();
    assert!(told.starts_with("Door (door) Transparency: "), "{told}");
    assert!(
        told.ends_with("editor_changed=false studio_changed=true"),
        "{told}"
    );
    assert_eq!(
        first_three_way_property_difference(&last, &last, &last),
        None
    );
}
