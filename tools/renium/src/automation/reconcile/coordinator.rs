use super::common_state::{PlacesTaken, values_beside_own_changes};
use super::kept_out::{LeftAtStart, LeftOut, keeps_instances_out, write_beside};
use super::lost_stores::with_stores_never_had;
use super::unlike_rows::{ids_under, with_ids};
use super::*;
use crate::automation::live::joined;
use crate::editor::twins::init_files;
use crate::editor::types::EditedValues;
use crate::project::storage::store_target;
use crate::settings::bytecode::blocks::{instance_count, same_structure_frame, values_unlike};
use crate::settings::bytecode::for_each_reference;
use crate::snapshot::export::is_store_path;

/// A failed push can leave the pair record holding its conflicts; the next
/// write names the ways out instead of stopping at the state.
const NO_SHARED_STATE: &str = "Live Sync has not finished its first comparison with this place, so a push of named paths has nothing to compare against; `rbx lst --details` lists the differences and `rbx lon --prefer studio|editor` settles them, or stop Live Sync with `rbx lof` and push the paths again";
const UNRESOLVED_CHANGES: &str = "Reconciliation state has unresolved changes. `rbx lst` lists them; decide each with `rbx lon --resolve ID=studio|editor`, or all with `rbx lon --prefer studio|editor` (either also pushes the other side's one-sided edits); `rbx lof` then a scoped push (`-p`/`-f` with `-u`) leaves the rest of Studio untouched";

#[derive(Default)]
pub(crate) struct TargetOwners {
    pub(crate) by_target: HashMap<String, (String, String)>,
    pub(crate) target_by_pair: HashMap<String, String>,
}

pub(crate) struct PairSetup {
    pub(crate) key: String,
    pub(crate) identity: PairIdentity,
    pub(crate) mode: PairMode,
    pub(crate) resolution_preference: Option<ConflictPreference>,
    /// The side each conflict decided by id takes in this comparison.
    pub(crate) decisions: BTreeMap<String, ConflictSide>,
    pub(crate) resolution_required: bool,
    pub(crate) error: Option<String>,
    pub(crate) conflicts: Arc<Vec<Conflict>>,
    /// What verify mode found different, path by path.
    pub(crate) differences: Vec<String>,
    pub(crate) requires_reconcile: bool,
    pub(crate) runtime_id: Option<String>,
    /// Project paths edited while the reconcile ran. Studio has not received
    /// them, so Live Sync keeps them pending instead of absorbing them.
    pub(crate) unsynced_paths: Vec<PathBuf>,
    /// What this run overwrote on one side, and found Studio not to hold of
    /// the files.
    pub(crate) note: Option<String>,
    /// The decisions the comparison took without effect.
    pub(crate) moot_decisions: Vec<MootDecision>,
    /// What Studio changed that no file of the project can say.
    pub(crate) unheld: Vec<config::Unheld>,
    /// The state of Studio in which it held the last sync, which a changed
    /// project no longer compares by.
    pub(crate) synced: Option<StudioCheckpoint>,
}

/// Names the scripts a first sync took from Studio that the files lack. Rojo
/// deletes such a script, so somebody used to it expects none in the files.
fn only_studio_had(
    changes: &MergeChanges,
    editor: &ProjectSnapshot,
    merged: &ProjectSnapshot,
) -> Option<String> {
    let mut gained = (changes.editor.iter())
        .filter(|path| is_source_path(path) && !editor.entries.contains_key(*path))
        .filter(|path| merged.entries.contains_key(*path))
        .map(|path| crate::system::files::exact_path_key(path))
        .collect::<Vec<_>>();
    gained.sort();
    (!gained.is_empty()).then(|| {
        format!(
            "Only Studio had these scripts, and they are files now: {}. If one is left over from before a rename or a deletion, delete its file, and it goes from Studio too.",
            crate::system::text::few(&gained)
        )
    })
}

/// What a comparison of the captured sides gives.
enum Comparison {
    /// Both sides hold the same project.
    Same,
    Merged {
        merged: ProjectSnapshot,
        conflicts: Vec<Conflict>,
        changes: Box<MergeChanges>,
    },
    /// Decisions the comparison could not take, with the conflicts open
    /// now; nothing is applied.
    Refused {
        message: String,
        open: Vec<Conflict>,
    },
}

#[derive(Default)]
pub(crate) struct Coordinator {
    pub(crate) pairs: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    pub(crate) owners: Mutex<TargetOwners>,
}

/// Captures both sides for a comparison: only the services Studio changed
/// since the stored checkpoint when the baseline allows it, else the whole
/// project, with packed link scripts folded into Studio's side.
struct ReconcileCapture {
    stage: ExportProjectStage,
    /// Studio's side; empty where the start knows it to be the files.
    studio: ProjectSnapshot,
    editor: ProjectSnapshot,
    /// Studio's stores whose same-named siblings it has in another order than
    /// the files, with the files as they stand in Studio.
    apart: Option<(ProjectSnapshot, ProjectSnapshot)>,
    loaded_baseline: Option<ProjectSnapshot>,
    link_enforcement: Option<crate::project::package_links::LinkEnforcement>,
    publish_paths: Vec<PathBuf>,
    held_back: Option<HeldAtStart>,
    /// Whether this is what Studio holds in every service, and not the last
    /// sync in some, which tells of nothing that is held back there.
    tells_studio: bool,
    /// The paths Studio was read for, where it is the last sync in some.
    read: Option<Vec<PathBuf>>,
}

/// A capture with the paths at which its sides differ, and the stores compared
/// for those.
type ComparedCapture = (
    ReconcileCapture,
    HashSet<PathBuf>,
    HashMap<PathBuf, PreparedEditorSettingsChange>,
);

/// What Studio's switches hold back of `there`, all that Studio holds, against
/// the `last` sync.
struct HeldAtStart {
    last: SyncedFiles,
    there: ProjectSnapshot,
    /// The same as the stores tell it, where they alone do.
    in_stores: Option<HeldAtPull>,
}

impl HeldAtStart {
    /// What a push sends for Studio to have the `merged` files beside what is
    /// held back of it, which `studio` is without, with Studio's side of that
    /// push, and what takes a decision. The `changes` of Studio are then those
    /// to all it holds.
    fn sent_beside(
        &self,
        [merged, studio]: [&ProjectSnapshot; 2],
        decisions: ConflictDecisions,
        changes: &mut MergeChanges,
    ) -> Result<(ProjectSnapshot, ProjectSnapshot, Vec<Conflict>)> {
        let _span = crate::app::profile::span("what is held back beside what is sent");
        let held = studio.unlike(&self.there).cloned();
        let mut held = held.collect::<HashSet<_>>();
        // A merge names all instances as its last sync does, and what was read
        // of Studio has ids of that read.
        let files = |path: &Path| match merged.entries.get(path) {
            Some(SnapshotEntry::File(bytes)) => Some(bytes.clone()),
            _ => None,
        };
        let under_ids =
            |side| super::unlike_rows::with_the_files_ids(merged, side, (|_: &Path| None, files));
        let (mut last, there) = rayon::join(|| under_ids(studio), || under_ids(&self.there));
        let (mut sent, mut named) = (merged.clone(), self.there.clone());
        for (path, [now, there]) in values_beside(&held, [&last, merged, &there])? {
            changes.let_go_of(&path);
            match now == there {
                true => changes.studio.remove(&path),
                false => changes.studio.insert(path.clone()),
            };
            held.remove(&path);
            last.entries.insert(path.clone(), there.clone());
            sent.entries.insert(path.clone(), now);
            named.entries.insert(path, there);
        }
        if held.is_empty() {
            return Ok((sent, named, Vec::new()));
        }
        let sides = SnapshotSides {
            baseline: Some(&last),
            editor: &sent,
            studio: &named,
            paired: None,
            aligned: None,
            lost: &[],
            circles: &[],
            beside: None,
        };
        let (sent, conflicts, now) = merge_snapshot_sides(&sides, decisions, Some(&held))?;
        for path in &held {
            changes.studio.remove(path);
            changes.let_go_of(path);
        }
        changes.studio.extend(now.studio);
        changes.aligned_studio.extend(now.aligned_studio);
        Ok((sent, named, conflicts))
    }

    /// What is held back once Studio has all that is `now`, under the ids of the
    /// `files` that the start left at `root`, which it `merged`. `None` where the
    /// stores do not tell it.
    fn left_there(
        &self,
        root: &Path,
        now: &ProjectSnapshot,
        [merged, files]: [&ProjectSnapshot; 2],
    ) -> Result<Option<HeldAtPull>> {
        let Some(HeldAtPull { switches, studio }) = &self.in_stores else {
            return Ok(None);
        };
        let synced = |path: &Path| match merged.entries.get(path) {
            Some(SnapshotEntry::File(bytes)) => Some(bytes.clone()),
            _ => None,
        };
        let mut studio = studio.clone();
        // What the files moved took along what is held back of it.
        for path in merged.unlike(now).filter(|path| is_store_path(path)) {
            studio.or_insert_with(path.clone(), || None);
        }
        let [mut own, now] = [merged, now].map(|side| {
            let held = studio.keys().filter_map(|path| {
                let entry = side.entries.get(path)?;
                Some((path.clone(), entry.clone()))
            });
            ProjectSnapshot {
                entries: held.collect(),
            }
        });
        let ids = (|_: &Path| None, synced);
        let mut now = super::unlike_rows::with_the_files_ids(&own, &now, ids);
        for (path, there) in &mut studio {
            let sides = [&mut own, &mut now].map(|side| side.entries.get_mut(path));
            if !take_ids_of(files.entries.get(path), sides)? {
                return Ok(None);
            }
            if let [
                Some(SnapshotEntry::File(own)),
                Some(SnapshotEntry::File(now)),
            ] = [&own, &now].map(|side| side.entries.get(path))
                && !super::held_back::has_scripts_alike((root, path), [own, now])?
            {
                return Ok(None);
            }
            *there = now.entries.remove(path);
        }
        let switches = *switches;
        Ok(Some(HeldAtPull { switches, studio }))
    }
}

/// A store that took edits, and what Studio has there.
type StoreBeside = (PathBuf, [SnapshotEntry; 2]);

/// What Studio has at those of `paths` once it took the edits that made `now`
/// of `was`, with what it has `there`, which are stores of the same instances
/// whose edits gave these other values alone. Beside what takes a merge these
/// are the ones where no such value leads to an instance, which may move in it.
fn values_beside(
    paths: &HashSet<PathBuf>,
    sides: [&ProjectSnapshot; 3],
) -> Result<Vec<StoreBeside>> {
    let beside = |path: &PathBuf| {
        let stores = sides.map(|side| match side.entries.get(path) {
            Some(SnapshotEntry::File(bytes)) if is_store_path(path) => Some(bytes),
            _ => None,
        });
        let [Some(was), Some(now), Some(there)] = stores else {
            return Ok(None);
        };
        let after = values_beside_own_changes([was, now, there])?.flatten();
        Ok(after.map(|after| {
            let there = SnapshotEntry::File(there.clone());
            (path.clone(), [SnapshotEntry::file(after), there])
        }))
    };
    let told = paths.par_iter().filter_map(|path| beside(path).transpose());
    let told = told.collect::<Result<Vec<_>>>()?;
    if told.len() == paths.len() {
        return Ok(told);
    }
    let leads_nowhere = |store: StoreBeside| {
        let [was, now, there] = sides.map(|side| side.entries.get(&store.0));
        let leads = values_lead_on([was, now])? || values_lead_on([was, there])?;
        Ok((!leads).then_some(store))
    };
    let alone = (told.into_iter()).filter_map(|store| leads_nowhere(store).transpose());
    alone.collect()
}

/// Drops the documents of `prepared` on all cores.
fn let_go_of_all(prepared: HashMap<PathBuf, PreparedEditorSettingsChange>) {
    for change in prepared.into_values() {
        drop_settings_documents(change.previous, change.current);
    }
}

/// Whether a value that two stores of the same instances hold otherwise leads
/// to an instance.
fn values_lead_on(sides: [Option<&SnapshotEntry>; 2]) -> Result<bool> {
    let [
        Some(SnapshotEntry::File(was)),
        Some(SnapshotEntry::File(is)),
    ] = sides
    else {
        return Ok(true);
    };
    let Some(unlike) = values_unlike(was, is)? else {
        return Ok(true);
    };
    let rows = unlike.into_keys().collect::<Vec<_>>();
    let structure = SettingsBytecode::held_structure(was)?;
    let read = |side| super::unlike_rows::instances_at(side, &structure.instances, &rows);
    let (was, is) = (read(was)?, read(is)?);
    let mut leads = false;
    for [one, other] in (was.iter().zip(&is)).flat_map(|(was, is)| [[was, is], [is, was]]) {
        let properties = (one.properties.iter())
            .filter(|(name, value)| other.properties.get(*name) != Some(*value));
        let attributes = (one.attributes.iter())
            .filter(|(name, value)| other.attributes.get(*name) != Some(*value));
        for (_, value) in properties.chain(attributes) {
            for_each_reference(value, &mut |_| leads = true);
        }
    }
    Ok(leads)
}

/// What the files get of what Studio holds `now` after a push: what that made
/// beside what was `sent` goes into what the `files` have, which are without
/// what the switches hold back. Where both changed something the files keep
/// theirs.
fn beside_held(
    [sent, files]: [&ProjectSnapshot; 2],
    now: &ProjectSnapshot,
) -> Result<ProjectSnapshot> {
    let mut with = files.clone();
    let mut is_told = true;
    for path in sent.unlike(now) {
        let sides = [sent, now, files].map(|side| side.entries.get(path));
        match edited_in_studio(sides)? {
            Some(edited) if is_store_path(path) => drop(with.entries.insert(path.clone(), edited)),
            _ => is_told = false,
        }
    }
    if is_told {
        return Ok(with);
    }
    let differ = sent.unlike(now).chain(sent.unlike(files)).cloned();
    let sides = SnapshotSides {
        baseline: Some(sent),
        editor: files,
        studio: now,
        paired: None,
        aligned: None,
        lost: &[],
        circles: &[],
        beside: None,
    };
    let decisions = ConflictPreference::Editor.into();
    let (with, ..) = merge_snapshot_sides(&sides, decisions, Some(&differ.collect()))?;
    Ok(with)
}

/// Takes the files a push made into the `merged` ones, and into what was sent
/// where that is `beside` what Studio's switches hold back. Answers their paths.
fn written_by_push(
    generated: ProjectSnapshot,
    beside: Option<&mut ProjectSnapshot>,
    merged: &mut ProjectSnapshot,
) -> Result<Vec<PathBuf>> {
    let written = generated.entries.keys().cloned().collect::<Vec<_>>();
    let Some(sent) = beside else {
        merged.entries.extend(generated.entries);
        return Ok(written);
    };
    let mut now = sent.clone();
    now.entries.extend(generated.entries);
    let mut files = beside_held([sent, merged], &now)?;
    for path in &written {
        if let Some(entry) = files.entries.remove(path) {
            merged.entries.insert(path.clone(), entry);
        }
    }
    *sent = now;
    Ok(written)
}

impl ReconcileCapture {
    fn of((stage, studio, editor): (ExportProjectStage, ProjectSnapshot, ProjectSnapshot)) -> Self {
        Self {
            publish_paths: stage.publish_paths().to_vec(),
            stage,
            studio,
            editor,
            apart: None,
            loaded_baseline: None,
            link_enforcement: None,
            held_back: None,
            tells_studio: false,
            read: None,
        }
    }

    /// The files that stand otherwise in Studio.
    fn placed_otherwise(&self) -> Vec<PathBuf> {
        let Some((_, standing)) = &self.apart else {
            return Vec::new();
        };
        self.editor.unlike(standing).cloned().collect()
    }
}

/// Studio is read `whole` or where it moved since the last sync.
fn capture_for_reconcile(
    context: &BoundContext,
    bridge: &BridgeServer,
    (setup, record): (&PairSetup, &PairRecord),
    studio_state: &Value,
    whole: bool,
) -> Result<ReconcileCapture> {
    let phase = Instant::now();
    let (mut files, mut read) = (None, None);
    let checkpoint = record.synced_checkpoint().filter(|_| !whole);
    let selective_services = match (checkpoint, record.baseline.as_ref()) {
        (Some(checkpoint), Some(baseline)) => {
            // The last sync tells of nothing Studio's switches hold back, and a
            // push needs all there is where the files changed something.
            let mut edited = Vec::new();
            let switches = HeldBack::told(studio_state);
            if switches.is_some() {
                let read = project_compared_paths(context)?;
                let editor = capture_snapshot(Path::new(&context.root), &read)?;
                let moved = baseline.moved_paths(&editor).into_iter().collect();
                edited = services_for_snapshot_paths(context, &moved);
                files = Some((editor, read));
            }
            let mut services =
                selective_studio_services(context, checkpoint, studio_state, edited)?;
            if let (Some(switches), Some(services)) = (switches, &mut services) {
                let state = pull_state_path(Path::new(&context.root), &setup.key);
                let known = services.iter().cloned().collect();
                services.extend(switches.read_together(&state, &known));
            }
            services
        }
        _ => None,
    };
    // A push or pull since the last Live Sync left a later last sync.
    let synced_since = saved_synced_files(Path::new(&context.root), &setup.key)?.is_some();
    let mut loaded_baseline = None;
    let selective_capture = if let Some(services) = selective_services {
        let baseline = record
            .baseline
            .as_ref()
            .context("Reconciliation baseline disappeared")?
            .load(Path::new(&context.root), &setup.key)?;
        let captured = capture_changed_studio_services(
            context,
            bridge,
            &services,
            &baseline,
            studio_state,
            files,
        )?;
        loaded_baseline = (!synced_since).then_some(baseline);
        if captured.is_some() {
            read = Some(crate::snapshot::export::service_publish_paths(
                Path::new(&context.root),
                &bound_context::source_dir(context)?,
                &services,
            )?);
        }
        captured
    } else {
        None
    };
    let tells_studio = selective_capture.is_none();
    let (stage, mut studio, editor) = if let Some(captured) = selective_capture {
        captured
    } else {
        let (stage, studio) = capture_studio_project_for_comparison(context, bridge)?;
        let editor = capture_snapshot(Path::new(&context.root), stage.publish_paths())?;
        (stage, studio, editor)
    };
    let (root, before) = (Path::new(&context.root), studio.entries.keys());
    let editor = seen_whole(root, stage.publish_paths(), before, editor)?;
    let link_enforcement =
        packing_link_enforcement(Path::new(&context.root), Path::new(&context.source))?;
    if let Some(enforcement) = &link_enforcement {
        pack_read_only_link_scripts_with(
            enforcement,
            Path::new(&context.root),
            &editor,
            &mut studio,
        )?;
    }
    let publish_paths = stage.publish_paths().to_vec();
    log_reconcile_timing("capture", phase);
    Ok(ReconcileCapture {
        stage,
        studio,
        editor,
        apart: None,
        loaded_baseline,
        link_enforcement,
        publish_paths,
        held_back: None,
        tells_studio,
        read,
    })
}

/// What a held pull baseline tells a Live Sync start of Studio.
enum HeldStart {
    /// None is held whose files are still as its pull wrote them.
    NotHeld,
    /// Studio still holds the baseline's proof, so it holds these files,
    /// read where the comparison's stage reads.
    Unchanged(Box<(ExportProjectStage, ProjectSnapshot)>),
    /// Studio moved since the proof of the baseline held again; outside the
    /// services it moved in it holds the baseline's files, which are still
    /// the files, and the last sync too where `synced`. The start merges
    /// from the last sync either way: nothing tells whether one that holds
    /// other files is older than the baseline's pull.
    Moved {
        synced: bool,
        editor: Box<(ProjectSnapshot, Vec<PathBuf>)>,
    },
    /// Studio still holds the baseline's proof, so it holds the baseline's
    /// files, and the files moved since.
    FilesMoved(Box<HeldFiles>),
}

impl HeldStart {
    /// The files as the start read them, where it did.
    fn files(&self) -> Option<&ProjectSnapshot> {
        if let Self::Unchanged(held) = self {
            return Some(&held.1);
        }
        if let Self::FilesMoved(held) = self {
            return Some(&held.editor);
        }
        None
    }
}

fn settle_script_files(
    context: &BoundContext,
    bridge: &BridgeServer,
    mode: PairMode,
) -> Result<()> {
    if !mode.writes() {
        return Ok(());
    }
    place_script_files(context, bridge, &synced_files(context, bridge)?, false).map(drop)
}

/// What both sides held at the last sync: at the last Live Sync, or at a push
/// or pull since.
fn synced_before(
    (context, bridge): (&BoundContext, &BridgeServer),
    (key, record): (&str, &PairRecord),
    sides: (&ProjectSnapshot, &ProjectSnapshot),
    differences: &HashSet<PathBuf>,
) -> Result<Option<ProjectSnapshot>> {
    let root = Path::new(&context.root);
    if let Some(baseline) = &record.baseline
        && saved_synced_files(root, key)?.is_none()
        && Aside::read(&pull_state_path(root, key))?.is_empty()
    {
        return Ok(Some(baseline.load(root, key)?));
    }
    let files = synced_files(context, bridge)?;
    if files.hashes.is_empty()
        && super::older_texts::older_in_studio(root, &files, sides, differences).is_empty()
    {
        return Ok(None);
    }
    let files = (&files, &LeftAlone::default());
    let (last, _) = super::file_edits::last_sync(context, files, sides, differences)?;
    Ok(Some(last))
}

/// Whether a start may take one side where only it moved since a held
/// baseline: it writes, and no decision or open review asks for a comparison.
fn takes_one_side(setup: &PairSetup, record: &PairRecord) -> bool {
    setup.mode.writes()
        && setup.decisions.is_empty()
        && !record.has_open_review()
        && !record.resolution_required
}

/// Holds `entry` again as the runtime's baseline for the commands after.
pub(super) fn hold_again(bridge: &BridgeServer, runtime: &str, entry: VerifiedFullPush) {
    bridge
        .verified_full_pushes
        .lock_recover()
        .insert(runtime.to_string(), entry);
}

/// A held baseline with the comparison's stage and its read of the baseline's
/// files, whether Studio may hold them otherwise since pushes `sent` some, and
/// whether they are the last sync too.
struct HeldFiles {
    entry: VerifiedFullPush,
    stage: ExportProjectStage,
    editor: ProjectSnapshot,
    sent: bool,
    synced: bool,
}

impl HeldFiles {
    /// Takes the runtime's baseline where a Live Sync start can begin from
    /// it, with files that moved since where `files_may_move`, and as the
    /// files without reading them where `files_known`. One whose files a push
    /// sent serves where they are the pair's `last_sync` or go back to a pull.
    /// One kept for another push is left as it is; one whose files the start
    /// cannot read as held stays held.
    fn take(
        context: &BoundContext,
        bridge: &BridgeServer,
        last_sync: Option<&StoredSnapshot>,
        files: (bool, bool),
    ) -> Option<Self> {
        let runtime = context.runtime_id.as_deref()?;
        let input = automation_push_args(context, &json!({}), false)
            .and_then(|args| plain_push_input(&args))
            .map_err(|error| {
                log_global(
                    5,
                    format_args!("[renium] baseline: none for this live start: {error:#}"),
                );
            })
            .ok()?;
        join_pending_targeted_baseline(bridge, runtime);
        let unusable = match bridge.verified_full_pushes.lock_recover().get(runtime) {
            None => return None,
            Some(held) if held.input != input => Some("it was kept for another push"),
            Some(_) => None,
        };
        let reason = if let Some(reason) = unusable {
            reason.to_string()
        } else {
            let entry = take_baseline_as_held(context, bridge, &input)?;
            let phase = Instant::now();
            // Studio has something there that the files are not to get.
            let beside = entry.held_back.is_some();
            let mut entry = entry;
            if beside {
                entry.exchange_left();
            }
            let is_synced = last_sync.is_some_and(|synced| synced.matches(&entry.project));
            if beside {
                entry.exchange_left();
            }
            let sent = entry.sourcemap.is_none()
                && !((beside || entry.left.files.is_empty()) && is_synced);
            let files = if sent && entry.pulled_proof().is_none() {
                Ok(Err("its files are what a push sent"))
            } else {
                let files = (files.0 || sent || beside, files.1 && !sent && !beside);
                held_comparison_files(context, &entry, files)
            };
            log_reconcile_timing("held baseline files", phase);
            let reason = match files {
                Ok(Ok((stage, editor))) => {
                    return Some(Self {
                        entry,
                        stage,
                        editor,
                        sent,
                        synced: false,
                    });
                }
                Ok(Err(reason)) => reason.to_string(),
                Err(error) => format!("{error:#}"),
            };
            hold_again(bridge, runtime, entry);
            reason
        };
        log_global(
            5,
            format_args!("[renium] baseline: live start captures every service: {reason}"),
        );
        None
    }

    /// What the lease that verified the proof found: Studio still holds the
    /// files, or it moved since, or the files moved since it; and, for a
    /// start that may take one side, given the pair's last sync as
    /// `one_side`, whether that holds the baseline's files. The baseline is
    /// held again for the commands after, renewed where it held, except
    /// where Studio holds it and the files moved: the start takes it then.
    fn settle(
        mut self,
        bridge: &BridgeServer,
        (runtime, state): (&str, &Value),
        one_side: Option<Option<&StoredSnapshot>>,
    ) -> HeldStart {
        let beside = self.entry.held_back.is_some();
        if beside {
            self.entry.exchange_left();
        }
        let files_moved = self.editor != self.entry.project;
        let compares = beside && (self.entry.switched(state) || files_moved && one_side.is_none());
        let holds = state["pushProofMatches"] == true && !self.sent && !compares;
        let synced = |project: &ProjectSnapshot| {
            let synced = one_side
                .flatten()
                .is_some_and(|stored| stored.matches(project));
            if one_side.is_some() && !synced {
                log_global(
                    5,
                    format_args!("[renium] baseline: live start: the last sync is not its files"),
                );
            }
            synced
        };
        if files_moved && holds {
            log_global(
                5,
                format_args!(
                    "[renium] baseline: live start from it: Studio holds it, the files moved since"
                ),
            );
            self.synced = synced(&self.entry.project);
            if beside {
                self.entry.exchange_left();
            }
            return HeldStart::FilesMoved(Box::new(self));
        }
        if beside {
            self.entry.exchange_left();
        }
        let Self {
            mut entry,
            stage,
            editor,
            sent,
            ..
        } = self;
        if !holds {
            log_global(
                5,
                format_args!(
                    "[renium] baseline: live start: Studio moved since it: {}",
                    (state["pushProofMismatch"].as_str())
                        .or(compares.then_some("a switch of its panel holds something back"))
                        .or(sent.then_some("it took pushes"))
                        .unwrap_or("Studio proof unavailable")
                ),
            );
            let synced = !files_moved && !beside && synced(&entry.project);
            let publish_paths = stage.publish_paths().to_vec();
            drop(stage);
            hold_again(bridge, runtime, entry);
            return HeldStart::Moved {
                synced,
                editor: Box::new((editor, publish_paths)),
            };
        }
        log_global(
            5,
            format_args!("[renium] baseline: live start from it: Studio and the files hold it"),
        );
        entry.renew();
        hold_again(bridge, runtime, entry);
        HeldStart::Unchanged(Box::new((stage, editor)))
    }
}

/// The paths a start pushes alone where Studio holds `held` and the files
/// moved since: those the files changed. `None` where it compares instead: no
/// path a push sends moved, a store was removed from the files, which a push
/// refuses, or a store that moved holds a PackageLink on either side, whose
/// changes the merge alone refuses.
fn pushed_alone(
    context: &BoundContext,
    (held, editor): (&ProjectSnapshot, &ProjectSnapshot),
) -> Result<Option<Vec<PathBuf>>> {
    let paths = held.unlike(editor).cloned().collect::<Vec<_>>();
    let compares = |reason: &str| {
        log_global(
            5,
            format_args!("[renium] baseline: live start compares the files moved since: {reason}"),
        );
        Ok(None)
    };
    if baseline_scopes(context, &paths)?.is_empty() {
        return compares("no path a push sends moved");
    }
    for path in &paths {
        let store = (path.file_name().and_then(|name| name.to_str()))
            .is_some_and(is_service_settings_file_name);
        if store && !editor.entries.contains_key(path) {
            return compares("a store was removed from the files");
        }
        if store
            && (holds_package_link(held.entries.get(path))?
                || holds_package_link(editor.entries.get(path))?)
        {
            return compares("a store that moved holds a PackageLink");
        }
    }
    Ok(Some(paths))
}

/// The comparison stage of a Live Sync start and the files it reads, where
/// `held` says what Studio holds there: no packed link script folds into
/// Studio's side, the comparison reads the paths the pull wrote, and the
/// files are as it wrote them, or moved since where `files_may_move`. Where
/// `files_known`, the start knows the files hold `held`'s and reads none:
/// what moved after is pending when it ends.
fn held_comparison_files(
    context: &BoundContext,
    held: &VerifiedFullPush,
    (files_may_move, files_known): (bool, bool),
) -> Result<std::result::Result<(ExportProjectStage, ProjectSnapshot), &'static str>> {
    let root = Path::new(&context.root);
    let enforcement = packing_link_enforcement(root, Path::new(&context.source))?;
    // Nobody reads the project composed in it: the files are read themselves.
    let source = bound_context::source_dir(context)?;
    let stage = ExportProjectStage::create_for_comparison(root, &source, &sync_services())?;
    let sorted = |paths: &[PathBuf]| {
        let mut paths = paths
            .iter()
            .filter(|path| !super::derived_project_path(path))
            .cloned()
            .collect::<Vec<_>>();
        paths.sort();
        paths
    };
    if sorted(stage.publish_paths()) != sorted(&held.paths) {
        return Ok(Err("the comparison reads other paths than the pull wrote"));
    }
    let editor = if files_known {
        held.project.clone()
    } else {
        let editor = capture_snapshot(root, stage.publish_paths())?;
        if !files_may_move && editor != held.project {
            return Ok(Err("the files changed since"));
        }
        editor
    };
    if let Some(enforcement) = enforcement.as_ref()
        && super::staging::has_inline_read_only_link_scripts(enforcement, &editor)?
    {
        return Ok(Err("the comparison folds packed link scripts"));
    }
    Ok(Ok((stage, editor)))
}

/// The lease a reconcile compares under. A held baseline a start can begin
/// from has its proof verified in the request that starts the lease, so no
/// edit falls between the two, and a proof that holds keeps the observation
/// it stands on running instead of tracking Studio anew. Files that moved
/// since the baseline begin from it in a start that may take `one_side`;
/// where `files_known`, the files are known to hold the baseline's and are
/// not read.
fn studio_lease(
    context: &BoundContext,
    bridge: &BridgeServer,
    last_sync: Option<&StoredSnapshot>,
    (one_side, files_known): (bool, bool),
) -> Result<(StudioChangeGuard, Value, HeldStart)> {
    let held = HeldFiles::take(context, bridge, last_sync, (one_side, files_known));
    let proofs = (held.as_ref()).map(|held| (&held.entry.proof, held.entry.pulled_proof()));
    let lease = current_studio_change_guard_verifying_continuing(
        context,
        bridge,
        None,
        (false, false),
        (
            proofs.map(|(held, _)| held),
            proofs.and_then(|(_, pulled)| pulled),
        ),
        false,
        |_| Ok(()),
    );
    let (guard, state) = match lease {
        Ok(lease) => lease,
        Err(error) => {
            if let (Some(held), Some(runtime)) = (held, context.runtime_id.as_deref()) {
                hold_again(bridge, runtime, held.entry);
            }
            return Err(error);
        }
    };
    let start = held.map_or(HeldStart::NotHeld, |held| {
        held.settle(
            bridge,
            (&guard.runtime_id, &state),
            one_side.then_some(last_sync),
        )
    });
    Ok((guard, state, start))
}

/// `compared_capture` with what the commands after the start go by where a
/// switch of Studio's panel may hold something back: Studio's proof from before
/// it was read and what is held back, unless Studio has something in another
/// order or out of its stores.
fn proved_capture(
    context: &BoundContext,
    bridge: &BridgeServer,
    pair: (&PairSetup, &PairRecord),
    studio_state: &Value,
    start: HeldStart,
) -> Result<(ComparedCapture, Option<(Value, HeldAtPull)>)> {
    let runtime =
        (context.runtime_id.as_deref()).context("Studio context has no edit-mode runtime")?;
    let since = match &start {
        HeldStart::Moved { .. } => {
            let held = bridge.verified_full_pushes.lock_recover();
            (held.get(runtime)).map(|held| held.since().clone())
        }
        _ => None,
    };
    let proved = match (&start, HeldBack::told(studio_state)) {
        (HeldStart::NotHeld | HeldStart::Moved { .. }, Some(switches)) => {
            prove_start(bridge, runtime, since.as_ref(), |_| true)?.map(|proof| (proof, switches))
        }
        _ => None,
    };
    let compared = compared_capture(context, bridge, pair, studio_state, start)?;
    let Some((proof, switches)) = proved.filter(|_| compared.0.tells_studio) else {
        return Ok((compared, None));
    };
    if since.is_some() && !keep_as_read(bridge, runtime, &proof)? {
        return Ok((compared, None));
    }
    let capture = &compared.0;
    let held = match &capture.held_back {
        _ if capture.apart.is_some() => None,
        Some(held) => held.in_stores.clone(),
        None => Some(HeldAtPull {
            switches,
            studio: HeldEntries::new(),
        }),
    };
    Ok((compared, held.map(|held| (proof, held))))
}

/// Both sides of a start's comparison and the paths at which they differ.
/// Sides a held baseline shows equal are neither captured nor compared;
/// where it shows Studio holds its files, those are Studio's side, staged
/// over a copy of the files as a capture stages Studio, and the common
/// ancestor the comparison merges from where the last sync holds other
/// files: Studio has taken no push since their pull.
fn compared_capture(
    context: &BoundContext,
    bridge: &BridgeServer,
    pair: (&PairSetup, &PairRecord),
    studio_state: &Value,
    start: HeldStart,
) -> Result<ComparedCapture> {
    let mut capture = match start {
        HeldStart::Unchanged(held) => {
            let (stage, editor) = *held;
            let capture = ReconcileCapture::of((stage, ProjectSnapshot::default(), editor));
            return Ok((capture, HashSet::new(), HashMap::new()));
        }
        HeldStart::Moved { editor, .. } => {
            match capture_moved_services(context, bridge, studio_state, *editor)? {
                Some(capture) => capture,
                None => capture_for_reconcile(context, bridge, pair, studio_state, false)?,
            }
        }
        HeldStart::FilesMoved(held) => {
            let HeldFiles {
                entry,
                stage,
                editor,
                synced,
                ..
            } = *held;
            let mut studio = entry.project.clone();
            let order = studio_order::stores_as_kept(&studio, &entry.left.stands)?;
            studio_order::stand_in_order(&mut studio, &order)?;
            studio.exchange(&mut unkept::as_captured(context, bridge, &studio)?);
            let ancestor = if synced {
                if let Some(runtime) = context.runtime_id.as_deref() {
                    hold_again(bridge, runtime, entry);
                }
                None
            } else {
                Some(entry.project)
            };
            let read = stage.publish_paths().to_vec();
            drop(stage);
            ReconcileCapture {
                loaded_baseline: ancestor,
                ..ReconcileCapture::of(studio_over_files(context, studio, (editor, &read))?)
            }
        }
        HeldStart::NotHeld => capture_for_reconcile(context, bridge, pair, studio_state, false)?,
    };
    #[cfg(test)]
    super::push_flow_tests::COMPARED.set(super::push_flow_tests::COMPARED.get() + 1);
    if !stands_as_synced((context, &pair.0.key), studio_state, &mut capture)? {
        capture = capture_for_reconcile(context, bridge, pair, studio_state, true)?;
        stands_as_synced((context, &pair.0.key), studio_state, &mut capture)?;
    }
    compared(context, &pair.0.key, capture)
}

/// Has Studio's side of a `capture` stand as the last sync where it does not
/// keep a value or its switches hold something back. Answers whether Studio was
/// read wherever that came from.
fn stands_as_synced(
    (context, key): (&BoundContext, &str),
    studio_state: &Value,
    capture: &mut ReconcileCapture,
) -> Result<bool> {
    let root = Path::new(&context.root);
    let read = (&capture.stage, &mut capture.studio);
    unkept::stand_in(root, key, &capture.editor, read)?;
    (capture.stage).settle_unheld(&mut capture.studio, Some(&capture.editor))?;
    if let Some(switches) = HeldBack::told(studio_state) {
        let state = pull_state_path(root, key);
        if let Some(last) = super::types::last_synced_files(&state) {
            let mut there = capture.studio.clone();
            let paths = (capture.read.as_deref()).unwrap_or(capture.stage.publish_paths());
            let staged = (&*capture.stage.project_root, paths);
            let sides = (&capture.editor, &mut capture.studio);
            let stood = switches.stand_in_capture((root, staged), (&state, &last), sides)?;
            let Some((is_held, in_stores)) = stood else {
                return Ok(false);
            };
            if is_held {
                in_another_order(root, key, (&capture.editor, &mut there))?;
                capture.held_back = Some(HeldAtStart {
                    last,
                    there,
                    in_stores,
                });
            }
        }
    }
    Ok(true)
}

/// The paths at which both sides of a `capture` differ.
fn compared(
    context: &BoundContext,
    key: &str,
    mut capture: ReconcileCapture,
) -> Result<ComparedCapture> {
    let root = Path::new(&context.root);
    capture.apart = in_another_order(root, key, (&capture.editor, &mut capture.studio))?;
    if let Some((there, _)) = &capture.apart {
        capture.stage.place(there)?;
    }
    let files = (capture.apart.as_ref()).map_or(&capture.editor, |(_, files)| files);
    let phase = Instant::now();
    // The files against Studio's capture, as a push compares them: a
    // store by the instances that differ where that says as much.
    let mut side_prepared = HashMap::new();
    let mut side_differences = super::replacement::snapshot_differences_prepared(
        files,
        &capture.studio,
        Some(&mut side_prepared),
        true,
    )?;
    side_differences.extend(capture.placed_otherwise());
    // The merge reads a much changed store itself, and its push goes as one
    // patch: only a few changed instances are worth holding until then.
    side_prepared.retain(|_, change| !reads_more_than(&change.previous, SENT_ONE_BY_ONE));
    log_reconcile_timing("side comparison", phase);
    Ok((capture, side_differences, side_prepared))
}

/// Studio's stores whose same-named siblings it has in another order than the
/// `files`, by the order kept beside the last sync, with the files as they
/// stand in Studio.
fn in_another_order(
    root: &Path,
    key: &str,
    (files, studio): (&ProjectSnapshot, &mut ProjectSnapshot),
) -> Result<Option<(ProjectSnapshot, ProjectSnapshot)>> {
    let state = super::types::pull_state_path(root, key);
    let synced = super::types::last_synced_files(&state).unwrap_or_else(|| SyncedFiles {
        path: state,
        ..Default::default()
    });
    let apart = studio_order::stores_in_kept_order(files, studio, &synced)?;
    if apart.entries.is_empty() {
        return Ok(None);
    }
    let mut standing = files.clone();
    studio_order::stand_as_studio(&mut standing, files, &apart)?;
    Ok((standing != *files).then_some((apart, standing)))
}

/// Where Studio `moved` since the proof of `held`, or why every service is
/// captured.
pub(super) fn moved_services(
    moved: std::result::Result<StudioMoved, String>,
    held: &ProjectSnapshot,
) -> Result<std::result::Result<StudioMoved, String>> {
    let moved = match moved {
        Ok(moved) => moved.referred_in(held)?,
        Err(reason) => return Ok(Err(reason)),
    };
    let services = moved.captured();
    if services.len() >= sync_services().len() {
        return Ok(Err("Studio moved in every service".to_string()));
    }
    log_global(
        5,
        format_args!(
            "[renium] baseline: live start captures [{}]: Studio moved [{}], stores referring to them [{}]",
            Vec::from_iter(services).join(", "),
            Vec::from_iter(moved.services.iter().cloned()).join(", "),
            Vec::from_iter(moved.referring.iter().cloned()).join(", ")
        ),
    );
    Ok(Ok(moved))
}

/// Studio's side where it moved since the held baseline's proof: the
/// services Studio says it moved in, captured, and the baseline's files
/// elsewhere. `None` where Studio cannot say where it moved or changed while
/// it was captured. The baseline is held again after.
fn capture_moved_services(
    context: &BoundContext,
    bridge: &BridgeServer,
    studio_state: &Value,
    known_editor: (ProjectSnapshot, Vec<PathBuf>),
) -> Result<Option<ReconcileCapture>> {
    let runtime = context
        .runtime_id
        .as_deref()
        .context("Studio context has no edit-mode runtime")?;
    let held = bridge.verified_full_pushes.lock_recover().remove(runtime);
    let Some(mut held) = held.and_then(VerifiedFullPush::settled) else {
        return Ok(None);
    };
    held.exchange_left();
    let captured = capture_moved_services_of(
        context,
        (bridge, runtime),
        &held,
        studio_state,
        known_editor,
    );
    held.exchange_left();
    hold_again(bridge, runtime, held);
    captured
}

/// Writes into `folder` the services Studio holds otherwise than the files,
/// and `asked`, as a project holds what Studio does: the held baseline with
/// what Studio moved since captured. Answers these services; `None` where no
/// baseline is held or Studio cannot say where it moved. The baseline stays
/// held.
pub(crate) fn studio_beside_files(
    context: &BoundContext,
    bridge: &BridgeServer,
    folder: &Path,
    asked: Vec<String>,
) -> Result<Option<BTreeSet<String>>> {
    let root = Path::new(&context.root);
    let (Some(runtime), Some(config)) = (
        context.runtime_id.as_deref(),
        config::try_load_project(None, Some(root))?,
    ) else {
        return Ok(None);
    };
    let files_as_laid_out = config.project.tree.is_empty()
        && config.project.mounts.is_empty()
        && config.project.adapters.is_empty();
    if !files_as_laid_out || super::push_flow::requires_temporary_stage(root)? {
        return Ok(None);
    }
    let Some(mut held) = HeldFiles::take(context, bridge, None, (true, false)) else {
        return Ok(None);
    };
    held.entry.exchange_left();
    let studio = studio_since(context, (bridge, runtime), &held);
    held.entry.exchange_left();
    let HeldFiles { entry, editor, .. } = held;
    hold_again(bridge, runtime, entry);
    let Some(studio) = studio? else {
        return Ok(None);
    };
    let moved = studio.unlike(&editor).cloned().collect::<HashSet<_>>();
    let mut services = BTreeSet::from_iter(services_for_snapshot_paths(context, &moved));
    services.extend(asked);
    let scopes = ScopeSet::new(&crate::snapshot::export::service_publish_paths(
        root,
        &bound_context::source_dir(context)?,
        &Vec::from_iter(services.iter().cloned()),
    )?);
    let paths = (studio.entries.keys())
        .filter(|path| scopes.contains(path))
        .cloned()
        .collect();
    super::replacement::stage_snapshot_paths(folder, &paths, &studio)?;
    make_folder(folder)?;
    let copy = folder.join(config.path.strip_prefix(root)?);
    reach(&config.path, |at| fs::copy(at, &copy))?;
    Ok(Some(services))
}

/// What Studio holds now of a held baseline; `None` where it cannot say
/// where it moved since.
fn studio_since(
    context: &BoundContext,
    (bridge, runtime): (&BridgeServer, &str),
    held: &HeldFiles,
) -> Result<Option<ProjectSnapshot>> {
    let project = &held.entry.project;
    let mut moved = match moved_since_pull(context, (bridge, runtime), &held.entry)? {
        None => return Ok(Some(project.clone())),
        Some(Ok(moved)) => moved,
        Some(Err(reason)) => {
            log_global(
                5,
                format_args!("[renium] baseline: Studio is compared whole: {reason}"),
            );
            return Ok(None);
        }
    };
    let (studio, sent) = held.entry.as_pulled(context, bridge, &mut moved)?;
    super::push_flow::capture_scoped_push_baseline(
        context,
        bridge,
        Path::new(&context.root),
        (&sync_services(), &moved),
        (&held.stage, false),
        (studio.unwrap_or_else(|| project.clone()), Some(&sent)),
    )
    .map(|(studio, ..)| Some(studio))
}

/// What Studio has of `services` right after a push that left the files as
/// `pushed`: read where the push or Studio changed something since the last
/// pull, and as the files elsewhere. `None` where only whole services tell.
pub(super) fn read_back_changed(
    context: &BoundContext,
    bridge: &BridgeServer,
    services: &[String],
    pushed: &VerifiedFullPush,
) -> Result<Option<ProjectSnapshot>> {
    let Some(runtime) = context.runtime_id.as_deref() else {
        return Ok(None);
    };
    let moved = moved_since_pull(context, (bridge, runtime), pushed)?;
    let Some(Ok(mut moved)) = moved else {
        return Ok(None);
    };
    let (studio, sent) = pushed.as_pulled(context, bridge, &mut moved)?;
    for of in [&mut moved.services, &mut moved.referring] {
        of.retain(|service| services.contains(service));
    }
    let moved = moved.mapped_whole(Path::new(&context.root))?;
    let mut studio = studio.unwrap_or_else(|| pushed.project.clone());
    let taken = super::instance_pull::touched_stores(
        (bridge, runtime),
        (&studio, &sent),
        (None, true),
        (&moved, false),
    )?;
    if taken.whole.iter().any(|service| services.contains(service)) {
        return Ok(None);
    }
    let mut stores = (taken.stores.into_iter())
        .map(|store| (store.path, store.now.map(SnapshotEntry::File)))
        .collect::<HeldEntries>();
    studio.exchange(&mut stores);
    Ok(Some(studio))
}

/// Asks whether Studio still holds `proof`, and where it moved since.
pub(super) fn moved_since_request(proof: &Value) -> Value {
    json!({"start": false, "verifyPushProof": proof, "scopePushProof": true})
}

/// Where Studio moved since the pull the files of `held` go back to, or why
/// every service is captured. `None` where it holds these files.
fn moved_since_pull(
    context: &BoundContext,
    (bridge, runtime): (&BridgeServer, &str),
    held: &VerifiedFullPush,
) -> Result<Option<std::result::Result<StudioMoved, String>>> {
    let state = studio_change_state(bridge, runtime, moved_since_request(held.since()))?;
    let scope = if state["pushProofMatches"] != true {
        ProofScope::parse(&state["pushProofScope"])
    } else if held.before_pushes().is_none() {
        return Ok(None);
    } else {
        ProofScope::nowhere()
    };
    moved_services(held.moved(context, scope)?, &held.project).map(Some)
}

/// Pulls what Studio moved since the held baseline into the files, which
/// still hold it as `last_sync` does, as a scoped `rbx pull` takes it: the
/// instances Studio named the values of, else the services it moved in,
/// keeping a baseline where Studio holds what it wrote. Answers the paths
/// the pull published and what they hold, which the last sync takes in their
/// place. `None`, having written nothing, where no baseline is held, a
/// scoped `rbx pull` would not run, the pull cannot be scoped, a store it
/// would write holds a PackageLink, whose removal, rename or move only a
/// comparison refuses, the files under the services it pulls moved from the
/// last sync before it wrote them or it failed before writing, and where it
/// kept files back, which only a comparison tells from edits; the baseline
/// stays held where the pull did not take it. A pull that failed, or wrote
/// files that moved after, where the files no longer hold what it read, is
/// an error: nothing tells its writes from edits.
pub(super) fn pull_what_studio_moved(
    context: &BoundContext,
    bridge: &BridgeServer,
    last_sync: &StoredSnapshot,
) -> Result<Option<(Vec<PathBuf>, ProjectSnapshot)>> {
    let phase = Instant::now();
    let root = Path::new(&context.root);
    let runtime = context
        .runtime_id
        .as_deref()
        .context("Studio context has no edit-mode runtime")?;
    let input = plain_push_input(&automation_push_args(context, &json!({}), false)?)?;
    let mut held = take_baseline(context, bridge, &input);
    let Some(paths) = held.as_ref().map(|entry| entry.paths.clone()) else {
        return Ok(None);
    };
    let files_moved = std::cell::Cell::new(false);
    let mut files_held = |scopes: &[PathBuf]| {
        if last_sync.holds_within(scopes, &capture_snapshot(root, scopes)?) {
            return Ok(());
        }
        files_moved.set(true);
        bail!("the files moved since the start read them")
    };
    let published = (|| -> Result<Option<crate::snapshot::export::PublishedProjectChanges>> {
        let mut args = automation_pull_args(context, &json!({}))?;
        if !pull_is_whole(&args)? {
            return Ok(None);
        }
        let Some(scoped) = plan_scoped_pull(context, bridge, &mut held, (None, None), None)? else {
            return Ok(None);
        };
        if scoped.holds_package_link()? {
            log_global(
                5,
                format_args!(
                    "[renium] baseline: live start compares what Studio moved: a store its pull would write holds a PackageLink"
                ),
            );
            held = Some(scoped.into_held());
            return Ok(None);
        }
        let info = bridge.cached_bridge_info_for_target(BridgeTarget::Main)?;
        scoped.run(context, bridge, &info, &mut args, &mut files_held)
    })();
    if let Some(entry) = held {
        hold_again(bridge, runtime, entry);
    }
    let pulled = published.and_then(|published| {
        let Some(published) = published else {
            return Ok(None);
        };
        if !published.preserved.is_empty()
            || !published.read_only_links_restored.is_empty()
            || !published.studio_overrides.is_empty()
        {
            log_global(
                5,
                format_args!("[renium] baseline: live start compares: its pull kept files back"),
            );
            return Ok(None);
        }
        let written = capture_snapshot(root, &published.publish_paths)?;
        anyhow::ensure!(
            publish_settled(&written, &published.settled),
            "the files changed as the pull wrote them"
        );
        Ok(Some((published.publish_paths, written)))
    });
    log_reconcile_timing("pull of what Studio moved", phase);
    match pulled {
        Err(error)
            if files_moved.get()
                || capture_snapshot(root, &paths).is_ok_and(|files| last_sync.matches(&files)) =>
        {
            log_global(
                5,
                format_args!("[renium] baseline: live start pull of what Studio moved wrote nothing: {error:#}"),
            );
            Ok(None)
        }
        pulled => pulled.context("The start's pull of what Studio moved failed and the files no longer hold what it read; pull again or start Live Sync again"),
    }
}

/// Studio's proof that what it moved counts from, which it has to keep through
/// a push.
pub(crate) fn held_pull_proof(bridge: &BridgeServer, runtime: &str) -> Option<Value> {
    let held = bridge.verified_full_pushes.lock_recover();
    held.get(runtime)?.pulled_proof().cloned()
}

/// The stores of `services` that a switch of Studio's panel keeps something of
/// Studio's out of, as the pulls and syncs before left them.
pub(crate) fn stores_held_back(
    bridge: &BridgeServer,
    runtime: &str,
    services: &[String],
) -> Vec<PathBuf> {
    let held = bridge.verified_full_pushes.lock_recover();
    let held = held.get(runtime).filter(|held| held.held_back.is_some());
    let stores = held.into_iter().flat_map(|held| held.left.files.keys());
    let pulled =
        |path: &&PathBuf| service_of_store(path).is_some_and(|service| services.contains(&service));
    stores.filter(pulled).cloned().collect()
}

/// Studio's proof from before a start reads it or after its push, which it
/// keeps as it keeps that of a pull where its state then `stands`. Where a
/// baseline is held, `since` is the proof that what is read counts from: Studio
/// keeps that one until `keep_as_read`.
fn prove_start(
    bridge: &BridgeServer,
    runtime: &str,
    since: Option<&Value>,
    stands: impl FnOnce(&Value) -> bool,
) -> Result<Option<Value>> {
    let asked = json!({
        "start": false,
        "capturePushProof": true,
        "captureLocalPushProof": true,
        "includeGenerations": true,
        "pulledPushProof": since,
        "keepForPull": since.is_none(),
    });
    let state = studio_change_state(bridge, runtime, asked)?;
    let is_kept = since.is_some() || state["keptForPull"] == true;
    Ok(super::types::told_proof(&state).filter(|_| is_kept && stands(&state)))
}

/// Studio's proof from a start and what its switches held back then, with the
/// files that the start gave Studio after it, as the last sync had them.
type KnownFromStart = ((Value, HeldAtPull), HeldEntries);

/// What a start that read all of Studio tells the commands after it once it is
/// through: Studio's proof of then, and what is held back beside the files it
/// left, which it `merged`. What it `sent` is all that Studio has, and where it
/// `sends` without that nothing tells what Studio has. Nor does anything where
/// it read some services alone, or Studio has something in another order or out
/// of its stores (`is_told`).
fn left_by_start(
    context: &BoundContext,
    bridge: &BridgeServer,
    (record, studio_state): (&PairRecord, &Value),
    (is_told, sends): (bool, bool),
    (held_back, sent, [merged, files]): (
        Option<&HeldAtStart>,
        Option<&ProjectSnapshot>,
        [&ProjectSnapshot; 2],
    ),
) -> Result<Option<KnownFromStart>> {
    let (Some(switches), Some(runtime)) =
        (HeldBack::told(studio_state), context.runtime_id.as_deref())
    else {
        return Ok(None);
    };
    let not_kept = |reason: &str| {
        log_global(
            5,
            format_args!("[renium] baseline: not kept as the start left it: {reason}"),
        );
        Ok(None)
    };
    let (true, Some(checkpoint)) = (is_told, &record.studio_checkpoint) else {
        return not_kept(match is_told {
            true => "Studio changed meanwhile",
            false => "it did not read all of Studio, or the files stand otherwise there",
        });
    };
    let left = match held_back {
        Some(held) => match sent.or((!sends).then_some(&held.there)) {
            Some(now) => held.left_there(Path::new(&context.root), now, [merged, files])?,
            None => None,
        },
        None => Some(HeldAtPull {
            switches,
            studio: HeldEntries::new(),
        }),
    };
    let Some(left) = left else {
        return not_kept("the stores do not tell what is held back");
    };
    let stands = |state: &Value| checkpoint.matches_state(context, state);
    match prove_start(bridge, runtime, None, stands)? {
        Some(proof) => Ok(Some(((proof, left), HeldEntries::new()))),
        None => not_kept("Studio gave no proof of what it was left with"),
    }
}

/// Has Studio keep its `proof` from before all of it was read, and answers
/// whether it still holds.
fn keep_as_read(bridge: &BridgeServer, runtime: &str, proof: &Value) -> Result<bool> {
    let asked = json!({
        "start": false,
        "verifyPushProof": proof,
        "pulledPushProof": proof,
    });
    Ok(studio_change_state(bridge, runtime, asked)?["pushProofMatches"] == true)
}

/// What a start that read all of Studio since its `proof` tells the commands
/// after it: the `files` as it left them, and what the switches held back in
/// `held`. `before` has the files it gave Studio as the last sync had them.
/// Says why where these do not tell what Studio holds now.
fn known_from_start(
    context: &BoundContext,
    bridge: &BridgeServer,
    (proof, held): (Value, HeldAtPull),
    (before, files): (&HeldEntries, &ProjectSnapshot),
) -> Result<std::result::Result<VerifiedFullPush, String>> {
    let input = plain_push_input(&automation_push_args(context, &json!({}), false)?)?;
    let (mut held, mut before) = (held, before.clone());
    for (path, was) in &mut before {
        let there = held.studio.get_mut(path).and_then(Option::as_mut);
        let sides = [was.as_mut(), there];
        if is_store_path(path) && !take_ids_of(files.entries.get(path), sides)? {
            let path = path.display();
            return Ok(Err(format!("nothing pairs the instances of {path}")));
        }
    }
    let mut now = held.studio.clone();
    for (path, was) in &before {
        let Some(there) = now.get_mut(path) else {
            continue;
        };
        let sides = [was.as_ref(), files.entries.get(path), there.as_ref()];
        let Some(edited) = edited_in_studio(sides)? else {
            let path = path.display();
            return Ok(Err(format!("nothing tells what Studio has at {path}")));
        };
        *there = Some(edited);
    }
    let switches = held.switches;
    let mut known = VerifiedFullPush {
        project: files.clone(),
        proof: proof.clone(),
        pulled: Some(Pulled {
            proof,
            sourcemap: Box::default(),
            files: before,
            captured: true,
            held_back: Some(held),
            exact: false,
        }),
        ..nothing_held(context, bridge, input)?
    };
    let studio = now;
    known.hold_back(HeldAtPull { switches, studio }, PathMap::new());
    Ok(Ok(known))
}

/// Has the commands after a start go by what it told (`known_from_start`).
fn keep_from_start(
    context: &BoundContext,
    bridge: &BridgeServer,
    runtime: &str,
    known: Option<KnownFromStart>,
    files: &ProjectSnapshot,
) -> Result<()> {
    let Some((known, before)) = known else {
        return Ok(());
    };
    match known_from_start(context, bridge, known, (&before, files))? {
        Ok(mut entry) => {
            log_global(
                5,
                format_args!("[renium] baseline: kept as the start read it"),
            );
            // Its proof counts from what the relay of the one before observes.
            let before = bridge.verified_full_pushes.lock_recover().remove(runtime);
            entry.relay = before.and_then(|held| held.relay);
            hold_again(bridge, runtime, entry);
        }
        Err(reason) => log_global(
            5,
            format_args!("[renium] baseline: not kept as the start read it: {reason}"),
        ),
    }
    Ok(())
}

/// Gives the store that the last sync has as `was` and Studio's `there` of it
/// the ids that the `files` have for the last sync's instances: they may hold
/// one under the id it had before it was made anew. `false` where nothing
/// pairs these, or Studio's other instances have one of the ids.
fn take_ids_of(
    files: Option<&SnapshotEntry>,
    [was, there]: [Option<&mut SnapshotEntry>; 2],
) -> Result<bool> {
    let (Some(SnapshotEntry::File(files)), Some(SnapshotEntry::File(was))) = (files, was) else {
        return Ok(true);
    };
    if same_structure_frame(files, was) {
        return Ok(true);
    }
    let Some(ids) = ids_under(files, was)? else {
        return Ok(false);
    };
    let known = SettingsBytecode::held_structure(was)?;
    let renamed = (known.instances.iter().zip(&ids))
        .filter(|(row, id)| row.settings_id != **id)
        .map(|(row, id)| (&*row.settings_id, id))
        .collect::<HashMap<_, _>>();
    if renamed.is_empty() {
        return Ok(true);
    }
    if let Some(SnapshotEntry::File(there)) = there {
        let held = SettingsBytecode::held_structure(there)?;
        let id = |row: &SettingsBytecodeInstance| match renamed.get(&*row.settings_id) {
            Some(id) => (*id).clone(),
            None => row.settings_id.clone(),
        };
        let ids = held.instances.iter().map(id).collect::<Vec<_>>();
        if ids.iter().collect::<HashSet<_>>().len() != ids.len() {
            return Ok(false);
        }
        *there = with_ids(there, &ids)?.into();
    }
    *was = with_ids(was, &ids)?.into();
    Ok(true)
}

/// A baseline of no files and no proof.
fn nothing_held(
    context: &BoundContext,
    bridge: &BridgeServer,
    input: Value,
) -> Result<VerifiedFullPush> {
    let runtime = context
        .runtime_id
        .as_deref()
        .context("Studio context has no edit-mode runtime")?;
    Ok(VerifiedFullPush {
        connections: bridge.runtime_connection_signature(runtime),
        input,
        project: ProjectSnapshot::default(),
        paths: project_compared_paths(context)?,
        proof: Value::Null,
        expires: Instant::now() + BASELINE_IDLE,
        sourcemap: None,
        pulled: None,
        left: LeftAlone::default(),
        held_back: None,
        relay: None,
    })
}

/// Whether Studio holds the proof of `held` itself, where that is another one
/// than what Studio moved counts from.
fn stands_as_held(
    (bridge, runtime): (&BridgeServer, &str),
    held: &VerifiedFullPush,
) -> Result<bool> {
    Ok(held.proof != *held.since()
        && studio_change_state(bridge, runtime, moved_since_request(&held.proof))?["pushProofMatches"]
            == true)
}

/// What Studio holds now of the stores that it or a push changed since the
/// pull that `held` goes back to, or why only a capture tells. `scope` says
/// where Studio moved since then; without it Studio is asked.
fn stores_moved_since(
    context: &BoundContext,
    studio: (&BridgeServer, &str),
    held: &mut VerifiedFullPush,
    scope: Option<ProofScope>,
) -> Result<std::result::Result<HeldEntries, String>> {
    held.exchange_left();
    let stores = stores_moved_since_of(context, studio, held, scope);
    held.exchange_left();
    stores
}

fn stores_moved_since_of(
    context: &BoundContext,
    (bridge, runtime): (&BridgeServer, &str),
    held: &VerifiedFullPush,
    scope: Option<ProofScope>,
) -> Result<std::result::Result<HeldEntries, String>> {
    let moved = match scope {
        Some(scope) => Some(moved_services(held.moved(context, scope)?, &held.project)?),
        None => moved_since_pull(context, (bridge, runtime), held)?,
    };
    let mut moved = match moved {
        None => return Ok(Ok(HeldEntries::new())),
        Some(Ok(moved)) => moved,
        Some(Err(reason)) => return Ok(Err(reason)),
    };
    let (studio, sent) = held.as_pulled(context, bridge, &mut moved)?;
    let studio = studio.as_ref().unwrap_or(&held.project);
    let moved = moved.mapped_whole(Path::new(&context.root))?;
    let taken = super::instance_pull::touched_stores(
        (bridge, runtime),
        (studio, &sent),
        (None, true),
        (&moved, false),
    )?;
    if !taken.whole.is_empty() {
        let whole = Vec::from_iter(taken.whole).join(", ");
        return Ok(Err(format!("only a whole capture tells of {whole}")));
    }
    let services = moved.captured();
    let is_moved = |path: &Path| {
        is_store_path(path)
            && service_of_store(path).is_some_and(|service| services.contains(&service))
    };
    let stores = (studio.entries.iter()).filter(|(path, _)| is_moved(path));
    let mut stores = stores
        .map(|(path, then)| (path.clone(), Some(then.clone())))
        .collect::<HeldEntries>();
    let now = (taken.stores.into_iter()).filter(|store| is_store_path(&store.path));
    stores.extend(now.map(|store| (store.path, store.now.map(SnapshotEntry::File))));
    Ok(Ok(stores))
}

/// An edit that only a comparison of both sides sends beside what a switch of
/// Studio's panel holds back.
#[derive(Debug)]
pub(crate) struct ComparedInstead;

impl std::fmt::Display for ComparedInstead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Studio changed the same thing, or nothing tells what it holds there")
    }
}

impl std::error::Error for ComparedInstead {}

/// How `Coordinator::hold_last_sync` holds one.
pub(crate) type HoldsLastSync<'a, 'b> = (
    Option<&'a mut (dyn FnMut() -> Result<Value> + 'b)>,
    bool,
    Option<&'a LeftByPush>,
);

/// What Studio holds once it took the edits of a store that the last sync has
/// as `was` and the files as `now`.
fn edited_in_studio(
    [was, now, there]: [Option<&SnapshotEntry>; 3],
) -> Result<Option<SnapshotEntry>> {
    let bytes = [was, now, there].map(|side| match side {
        Some(SnapshotEntry::File(bytes)) => Some(bytes.as_slice()),
        _ => None,
    });
    let [Some(was), Some(now), Some(there)] = bytes else {
        return Ok(None);
    };
    Ok(edits_beside_own_changes([was, now, there])?.map(SnapshotEntry::file))
}

/// The stores that Studio holds otherwise than the last sync, for a push of the
/// files' edits beside that.
#[derive(Default)]
pub(crate) struct StudioBeside {
    stores: HeldEntries,
    /// Some with what an edit made of the last sync's, and Studio's with it.
    edited: PathMap<[SnapshotEntry; 3]>,
}

impl From<HeldEntries> for StudioBeside {
    fn from(stores: HeldEntries) -> Self {
        Self {
            stores,
            ..Default::default()
        }
    }
}

impl StudioBeside {
    /// What Studio holds at `path` once it took what made `files` of the last
    /// sync's.
    fn with_edits(
        &self,
        path: &Path,
        files: [Option<&SnapshotEntry>; 2],
    ) -> Result<Option<SnapshotEntry>> {
        if let Some([was, now, after]) = self.edited.get(path)
            && files == [Some(was), Some(now)]
        {
            return Ok(Some(after.clone()));
        }
        let there = self.stores.get(path).and_then(Option::as_ref);
        edited_in_studio([files[0], files[1], there])
    }
}

/// What Studio holds otherwise than the files since a push or a start, which
/// know these as its own changes, for `switches` that hold them back.
fn left_beside(
    held: &VerifiedFullPush,
    switches: Option<HeldBack>,
) -> Option<(HeldBack, HeldEntries)> {
    let left = &held.left.files;
    if left.is_empty() || held.held_at_pull().is_some() {
        return None;
    }
    let there = left.keys().filter(|path| is_store_path(path));
    let there = there.map(|path| (path.clone(), held.project.entries.get(path).cloned()));
    Some((switches?, there.collect()))
}

/// The last sync with Studio at it, of a pair that has nothing to decide.
fn synced_alone(record: &PairRecord) -> Option<(&StoredSnapshot, &StudioCheckpoint)> {
    let is_settled = record.mode == PairMode::Reconcile
        && !record.has_open_review()
        && !record.resolution_required;
    (record.baseline.as_ref())
        .zip(record.synced_checkpoint())
        .filter(|_| is_settled)
}

/// `Coordinator::hold_last_sync` of a baseline that was taken. False where it is
/// left as it was, or holds the files alone where nothing tells what Studio has.
fn hold_as_synced(
    held: &mut VerifiedFullPush,
    (context, key, (bridge, runtime)): (&BoundContext, &str, (&BridgeServer, &str)),
    (baseline, checkpoint): (&StoredSnapshot, &StudioCheckpoint),
    (stop, asks, left): HoldsLastSync<'_, '_>,
) -> Result<bool> {
    let at_hand = left.map(|left| &left.synced);
    let left = left.filter(|_| asks && !held.proof.is_null());
    let from = match left {
        Some(_) => &held.proof,
        None => held.since(),
    };
    let from = Some(from.clone()).filter(|proof| asks && !proof.is_null());
    let was = left.map_or(&held.proof, |left| &left.proof);
    let was = Some(was).filter(|proof| asks && !proof.is_null());
    let state = studio_change_state(
        bridge,
        runtime,
        json!({
            "start": false,
            "includeGenerations": true,
            "capturePushProof": true,
            "captureLocalPushProof": true,
            "pulledPushProof": held.pulled_proof(),
            "verifyPushProof": was,
            "scopeFrom": from,
            "keepForSettlement": asks,
        }),
    )?;
    let not_kept = |reason: &str| {
        log_global(
            5,
            format_args!("[renium] baseline: not kept as Live Sync leaves it: {reason}"),
        );
        Ok(false)
    };
    let proof = &state["verifiedPushProof"];
    if proof.is_null() {
        return not_kept("Studio gave no proof");
    }
    if !checkpoint.matches_state(context, &state) {
        return not_kept("Studio moved since the last sync");
    }
    let there = match HeldBack::told(&state) {
        None => None,
        Some(switches) => {
            let studio = (bridge, runtime);
            let scope = ProofScope::parse(&state["pushProofScope"]);
            let is_as_left = state["pushProofMatches"] == true;
            let there = match left.filter(|_| is_as_left) {
                _ if !asks || held.since().is_null() => Err("nothing was held before".to_string()),
                None if is_as_left && held.left.files.is_empty() => Ok(HeldEntries::new()),
                Some(left) if super::instance_pull::is_of_push(&scope, &left.stores)? => {
                    let stores = left.stores.iter();
                    Ok(stores
                        .map(|(path, [_, now])| (path.clone(), Some(now.clone())))
                        .collect())
                }
                _ => {
                    let scope = Some(scope).filter(|_| from.as_ref() == Some(held.since()));
                    stores_moved_since(context, studio, held, scope)?
                }
            };
            match there {
                Ok(there) => Some((switches, there)),
                Err(reason) => {
                    return not_kept(&format!(
                        "what a switch of its panel holds back is not known: {reason}"
                    ));
                }
            }
        }
    };
    if let Some(stop) = stop {
        let live_relay = bridge.live_attribute_relays.lock_recover().remove(runtime);
        let kept = stop()?;
        if kept["retainedPushProof"] != *proof {
            return not_kept("Studio changed meanwhile");
        }
        held.relay = live_relay.or(held.relay.take());
        if held.relay.is_none() && kept["retainedPushProofLocal"] != true {
            return not_kept("no native attribute guard");
        }
    }
    let root = Path::new(&context.root);
    if hold_last_sync_in(held, (root, key), (baseline, at_hand), there)?.is_none() {
        return not_kept("nothing tells what Studio has beside the last sync");
    }
    held.left.stands = studio_order::kept_namesakes(&pull_state_path(root, key))?;
    held.proof = proof.clone();
    held.renew();
    Ok(true)
}

/// Has `held` take what the pair `key` synced since: its files become the last
/// sync's. `there` are the stores that Studio holds otherwise by now. Answers
/// whether it held other stores than that sync has; `None` where nothing tells
/// what Studio holds now, and it is of no use but for its files.
fn hold_last_sync_in(
    held: &mut VerifiedFullPush,
    (root, key): (&Path, &str),
    (last_sync, at_hand): (&StoredSnapshot, Option<&ProjectSnapshot>),
    there: Option<(HeldBack, HeldEntries)>,
) -> Result<Option<bool>> {
    if held.held_at_pull().is_some() || there.is_some() {
        held.exchange_left();
    }
    let mut held_back = held.held_since();
    let mut known = HashSet::new();
    if let Some((switches, there)) = there {
        known.extend(there.keys().cloned());
        // A pull still owes what other switches held back.
        let (switches, mut studio) = held_back.map_or((switches, HeldEntries::new()), |held| {
            (held.switches, held.studio)
        });
        studio.extend(there);
        held_back = Some(HeldAtPull { switches, studio });
    }
    let moved = last_sync.moved_paths(&held.project);
    let moved_stores = moved.iter().any(|path| is_store_path(path));
    let as_pulled = moved.iter().all(|path| super::merge::is_source_path(path))
        && sourcemap_as_left(root, held)?;
    let at_hand = |path: &PathBuf| {
        let entry = at_hand?.entries.get(path)?;
        (last_sync.holds_entry(path, entry)).then(|| (path.clone(), Some(entry.clone())))
    };
    let mut before = (moved.iter()).filter_map(at_hand).collect::<HeldEntries>();
    let stored = (moved.into_iter()).filter(|path| !before.contains_key(path));
    let stored = stored.collect::<Vec<_>>();
    let mut files = last_sync.load_scopes(root, key, &stored)?;
    before.extend(stored.into_iter().map(|path| {
        let entry = files.entries.remove(&path);
        (path, entry)
    }));
    held.project.exchange(&mut before);
    if !as_pulled {
        let pulled = held.take_pulled();
        held.pulled = pulled.map(|pulled| pulled.follow_from(&before, &held.project));
        held.sourcemap = None;
    }
    if let Some(HeldAtPull { studio, .. }) = &mut held_back {
        for (path, there) in studio {
            let now = held.project.entries.get(path);
            let sides = [before.get(path).map_or(now, Option::as_ref), now];
            if sides[0] == sides[1] || known.contains(path) {
                continue;
            }
            let now = edited_in_studio([sides[0], sides[1], there.as_ref()])?;
            let Some(now) = now else {
                (held.proof, held.sourcemap, held.pulled) = (Value::Null, None, None);
                (held.left, held.held_back) = (LeftAlone::default(), None);
                return Ok(None);
            };
            *there = Some(now);
        }
    }
    let told = held_back
        .as_ref()
        .map(|held_back| held.told_still(&held_back.studio, |path| !before.contains_key(path)));
    held.left = LeftAlone::default();
    if let Some(held_back) = held_back {
        held.hold_back(held_back, told.unwrap_or_default());
    }
    Ok(Some(moved_stores))
}

/// The fields a push's summary says Studio deferred: those of instances it
/// imported whose write after the import failed.
pub(super) fn deferred_fields(
    summary: &Map<String, Value>,
) -> Result<Vec<crate::editor::types::PendingImportFields>> {
    Ok((summary.get("supplementalImportPendingFields").cloned())
        .map(serde_json::from_value)
        .transpose()?
        .unwrap_or_default())
}

/// What a push sent of `changed` where it made instances whose values its
/// summary does not prove. A folder itself and what is gone have no values.
fn made_unproven(
    context: &BoundContext,
    summary: &Map<String, Value>,
    (changed, current): (&HashSet<PathBuf>, &ProjectSnapshot),
) -> HashSet<PathBuf> {
    let made = summary.get("instanceCreated").and_then(Value::as_f64);
    if made.is_none_or(|made| made == 0.0) {
        return HashSet::new();
    }
    let is_file = |path: &&PathBuf| {
        let entry = current.entries.get(*path);
        matches!(entry, Some(SnapshotEntry::File(_)))
    };
    let files = changed.iter().filter(is_file).cloned().collect();
    let none = HashSet::new();
    super::push_flow::zero_capture_verification_paths(
        context, summary, &none, &files, None, None, false, false,
    )
}

/// What a start or a push says of the fields Studio deferred.
fn deferred_fields_message(pending: &[crate::editor::types::PendingImportFields]) -> String {
    format!(
        "Studio committed; {} deferred fields remain pending. Retry the push to write them.",
        pending
            .iter()
            .map(|row| row.properties.len())
            .sum::<usize>()
    )
}

/// What a push says of the fields its summary names as deferred; `None`
/// where Studio deferred none.
pub(crate) fn deferred_fields_error(summary: &Map<String, Value>) -> Result<Option<String>> {
    let pending = deferred_fields(summary)?;
    Ok((!pending.is_empty()).then(|| deferred_fields_message(&pending)))
}

/// Makes the last sync what Studio holds at the paths a push wrote whose
/// fields Studio deferred: read back there, Studio must hold `sent` but for
/// those fields. Answers the paths at which it holds other than `sent`: the
/// files stay changed there, and the next push plans from what Studio holds.
fn record_deferred_push(
    context: &BoundContext,
    bridge: &BridgeServer,
    (key, record): (&str, &mut PairRecord),
    pushed: &HashSet<PathBuf>,
    (previous, sent): (&ProjectSnapshot, &ProjectSnapshot),
    (summary, pending): (
        &mut Map<String, Value>,
        &[crate::editor::types::PendingImportFields],
    ),
) -> Result<Vec<PathBuf>> {
    let services = services_for_snapshot_paths(context, pushed);
    let (stage, mut captured) = capture_sent_services(context, bridge, &services, (pushed, sent))?;
    let unkept = unkept::verified_push(
        context,
        (bridge, &stage),
        (previous, sent),
        &mut captured,
        pushed,
        pending,
    )?;
    unkept::settle(context, bridge, summary, unkept)?;
    record_pushed_baseline(context, key, record, pushed, &captured)?;
    let mut deferred = (pushed.iter())
        .filter(|path| {
            !entries_equivalent(path, captured.entries.get(*path), sent.entries.get(*path))
        })
        .cloned()
        .collect::<Vec<_>>();
    deferred.sort();
    Ok(deferred)
}

/// Leaves the paths at which Studio deferred fields of a push pending, with
/// the error that says so.
fn note_deferred(setup: &mut PairSetup, applied: &AppliedEditorChanges) -> Result<()> {
    if let Some(error) = deferred_fields_error(&applied.summary)? {
        setup.unsynced_paths.clone_from(&applied.deferred);
        setup.error = Some(error);
    }
    Ok(())
}

/// The comparison of `studio`, what Studio is known to hold, with the files
/// `editor`, read at the paths `read`: staged over a copy of the files as a
/// capture stages Studio.
fn studio_over_files(
    context: &BoundContext,
    studio: ProjectSnapshot,
    (editor, read): (ProjectSnapshot, &[PathBuf]),
) -> Result<(ExportProjectStage, ProjectSnapshot, ProjectSnapshot)> {
    let root = Path::new(&context.root);
    let read = ScopeSet::new(read);
    let stage = ExportProjectStage::create_with_baseline(
        root,
        &bound_context::source_dir(context)?,
        &sync_services(),
        &|paths| super::push_flow::publish_baseline(root, &editor, &read, paths),
    )?;
    let moved = studio.unlike(&editor).cloned().collect::<HashSet<_>>();
    apply_snapshot_paths(&stage.project_root, &moved, &studio)?;
    Ok((stage, studio, editor))
}

fn capture_moved_services_of(
    context: &BoundContext,
    (bridge, runtime): (&BridgeServer, &str),
    held: &VerifiedFullPush,
    studio_state: &Value,
    known_editor: (ProjectSnapshot, Vec<PathBuf>),
) -> Result<Option<ReconcileCapture>> {
    let phase = Instant::now();
    let mut moved = match moved_since_pull(context, (bridge, runtime), held) {
        Ok(None) => StudioMoved::default(),
        Ok(Some(Ok(moved))) => moved,
        Ok(Some(Err(reason))) => {
            log_global(
                5,
                format_args!("[renium] baseline: live start captures every service: {reason}"),
            );
            return Ok(None);
        }
        Err(error) => {
            log_global(
                5,
                format_args!("[renium] baseline: live start captures every service: {error:#}"),
            );
            return Ok(None);
        }
    };
    let (editor, read) = known_editor;
    let (studio, sent) = held.as_pulled(context, bridge, &mut moved)?;
    let moved = moved.mapped_whole(Path::new(&context.root))?;
    let mut studio = studio.unwrap_or_else(|| held.project.clone());
    let TouchedStores { stores, whole, .. } = super::instance_pull::touched_stores(
        (bridge, runtime),
        (&studio, &sent),
        (None, true),
        (&moved, false),
    )?;
    let mut restructured = Vec::new();
    let mut now = HeldEntries::new();
    for store in stores {
        restructured.extend((store.restructured).map(|document| (store.path.clone(), document)));
        now.insert(store.path, store.now.map(SnapshotEntry::File));
    }
    studio.exchange(&mut now);
    let captured = if whole.is_empty() {
        let state = read_studio_change_state(context, bridge)?;
        (studio_states_share_epoch(context, studio_state, &state))
            .then(|| studio_over_files(context, studio, (editor, &read)))
            .transpose()
    } else {
        capture_changed_studio_services(
            context,
            bridge,
            &Vec::from_iter(whole),
            &studio,
            studio_state,
            Some((editor, read)),
        )
    };
    let (stage, studio, editor) = match captured {
        Ok(Some(captured)) => captured,
        outcome => {
            let reason = match outcome {
                Err(error) => format!("{error:#}"),
                _ => "Studio changed during the capture".to_string(),
            };
            log_global(
                5,
                format_args!("[renium] baseline: live start captures every service: {reason}"),
            );
            return Ok(None);
        }
    };
    if !restructured.is_empty() {
        stage.wait_for_copy()?;
        let stores = (restructured.iter())
            .map(|(store, document)| (store.as_path(), document))
            .collect::<Vec<_>>();
        let root = Path::new(&context.root);
        crate::project::sourcemap::stage_restructured_stores(&stores, root, &stage.project_root)?;
    }
    log_reconcile_timing("capture of what Studio moved", phase);
    Ok(Some(ReconcileCapture {
        tells_studio: true,
        ..ReconcileCapture::of((stage, studio, editor))
    }))
}

fn finish_same_reconcile(
    context: &BoundContext,
    bridge: &BridgeServer,
    (setup, record): (&mut PairSetup, &mut PairRecord),
    (publish_paths, editor): (&[PathBuf], &ProjectSnapshot),
    (studio_state, studio_guard): (&Value, &StudioChangeGuard),
) -> Result<()> {
    let phase = Instant::now();
    setup.unsynced_paths = unsynced_project_paths(context, publish_paths, editor)?.0;
    let baseline_matches = record
        .baseline
        .as_ref()
        .is_some_and(|baseline| baseline.matches(editor));
    log_reconcile_timing("baseline comparison", phase);
    if !baseline_matches || record.has_open_review() || record.resolution_required {
        let phase = Instant::now();
        record.baseline = Some(StoredSnapshot::write(
            Path::new(&context.root),
            &setup.key,
            editor,
        )?);
        record.clear_review();
        record.resolution_required = false;
        log_reconcile_timing("baseline write", phase);
    }
    continue_clean_verify(setup, record);
    record.note_setup(setup);
    // What Studio changes after the comparison's lease is tracked as such.
    record.studio_checkpoint = StudioCheckpoint::from_state(context, studio_state)
        .or_else(|| reconciled_studio_checkpoint(context, bridge, studio_state, studio_guard));
    write_full_record(context, &setup.key, record, publish_paths)?;
    setup.resolution_required = false;
    Ok(())
}

/// `replace_scopes`, and what that changed in the last sync.
fn take_scopes(
    context: &BoundContext,
    key: &str,
    last_sync: &mut StoredSnapshot,
    (scopes, files): (&[PathBuf], &ProjectSnapshot),
) -> Result<super::open_place::Digests> {
    let within = ScopeSet::new(scopes);
    let digests = |sync: &StoredSnapshot| {
        let digests = sync.file_digests(|path| within.contains(path));
        digests.collect::<PathMap<_>>()
    };
    let last = digests(last_sync);
    last_sync.replace_scopes(Path::new(&context.root), key, scopes, files)?;
    Ok(super::open_place::changed_digests(
        &last,
        &digests(last_sync),
    ))
}

fn log_reconcile_merge_paths(conflict_count: usize, changes: &MergeChanges) {
    log_global(
        5,
        format_args!(
            "[renium] reconcile merge result: conflicts={} editor_paths={} studio_paths={}",
            conflict_count,
            changes.editor.len(),
            changes.studio.len()
        ),
    );
    if !changes.editor.is_empty() {
        let mut paths = changes
            .editor
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>();
        paths.sort();
        log_global(
            5,
            format_args!("[renium] reconcile project paths: {}", paths.join(", ")),
        );
    }
    if !changes.studio.is_empty() {
        let mut paths = changes
            .studio
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>();
        paths.sort();
        log_global(
            5,
            format_args!("[renium] reconcile Studio paths: {}", paths.join(", ")),
        );
    }
}

/// A store with more changed instances than this is pushed with one patch of
/// their plain values.
const SENT_ONE_BY_ONE: usize = if cfg!(test) { 64 } else { 256 };

/// The values two readings of a store give the same instances otherwise. None
/// where the instances are not the same.
fn values_edited(change: &PreparedEditorSettingsChange) -> Option<Vec<EditedValues>> {
    let (now, was) = (&change.current.instances, &change.previous.instances);
    if now.len() != was.len() {
        return None;
    }
    let differing = |now: &Map<String, Value>, was: &Map<String, Value>| {
        (now.iter()
            .filter(|(name, value)| was.get(*name) != Some(value)))
        .map(|(name, _)| name)
        .chain(was.keys().filter(|name| !now.contains_key(*name)))
        .cloned()
        .collect::<Vec<_>>()
    };
    let mut edited = HashMap::<BTreeSet<String>, Vec<String>>::new();
    for (now, was) in now.iter().zip(was) {
        if now.settings_id != was.settings_id
            || now.name != was.name
            || now.class_name != was.class_name
            || now.parent_index != was.parent_index
        {
            return None;
        }
        let attributes = differing(&now.attributes, &was.attributes);
        let names = (differing(&now.properties, &was.properties).into_iter())
            .chain(attributes.into_iter().map(|name| format!("@{name}")))
            .collect::<BTreeSet<_>>();
        if !names.is_empty() {
            (edited.entry(names).or_default()).push(now.settings_id.clone());
        }
    }
    let edited = (edited.into_iter()).map(|(names, ids)| EditedValues { names, ids });
    Some(edited.collect())
}

fn reads_more_than(document: &SettingsBytecode, instances: usize) -> bool {
    document
        .instances
        .iter()
        .filter(|instance| !crate::settings::held::stands_unchanged(&instance.properties))
        .nth(instances)
        .is_some()
}

type BuiltReconcilePushPlan = (ReconcilePushPlan, HashMap<String, Arc<SettingsBytecode>>);

/// The changes of those `stores` that hold the same instances in the merged
/// files and in Studio, under the same ids, read by the ones with other values.
fn other_values_alone(
    stores: &HashSet<PathBuf>,
    sides: [&ProjectSnapshot; 2],
) -> Vec<(PathBuf, PreparedEditorSettingsChange)> {
    let change = |path: &PathBuf| {
        let sides = sides.map(|side| side.entries.get(path));
        let [
            Some(SnapshotEntry::File(files)),
            Some(SnapshotEntry::File(held)),
        ] = sides
        else {
            return None;
        };
        let is_alike = same_structure_frame(files, held);
        let change = is_alike.then(|| super::replacement::edited_store_alone(sides[0], sides[1]));
        Some((path.clone(), change??))
    };
    stores.par_iter().filter_map(change).collect()
}

/// `studio` is Studio's copy, under the ids of the files' where it took them,
/// and `captured` the same copy as it came.
pub(super) fn build_reconcile_push_plan(
    context: &BoundContext,
    (editor, [studio, captured], merged): (
        &ProjectSnapshot,
        [&ProjectSnapshot; 2],
        &ProjectSnapshot,
    ),
    changes: &mut MergeChanges,
    (link_enforcement, bulk_stores, takes_as_held): (
        Option<&crate::project::package_links::LinkEnforcement>,
        &super::push_flow::BulkStores,
        bool,
    ),
    side_prepared: &mut HashMap<PathBuf, PreparedEditorSettingsChange>,
    args: &mut PushEditorChangesArgs,
    writes_saved_fields: Option<&StudioChangeGuard>,
) -> Result<BuiltReconcilePushPlan> {
    if changes.studio.is_empty() {
        return Ok((ReconcilePushPlan::default(), HashMap::new()));
    }
    // What was in the store of a deleted library goes with the instance that the library was.
    let of_libraries = changes.studio.extract_if(|path| {
        is_store_path(path)
            && !merged.entries.contains_key(path)
            && super::lost_stores::went_with_its_library(path, [&studio.entries, &merged.entries])
    });
    let of_libraries = of_libraries.collect::<Vec<_>>();
    let services = services_for_snapshot_paths(context, &changes.studio);
    let ro_untouched = !link_enforcement.is_some_and(|e| e.touches_services(&services));
    let stores_read =
        match super::push_flow::stores_read_of(ro_untouched, &changes.studio, merged, studio) {
            StoresRead::ChangedOfBoth
                if takes_as_held || crate::editor::sync::project_pushes_stores_as_held(args)? =>
            {
                StoresRead::ChangedOfBoth
            }
            _ => StoresRead::Changed,
        };
    let (mut prepared, mut bulk_patches) = (HashMap::new(), HashMap::new());
    let read = |path: &PathBuf| {
        let aligned = changes.aligned_studio.get(path);
        aligned.or_else(|| Some(&side_prepared.get(path)?.previous))
    };
    let heavy = (changes.studio.iter())
        .filter(|path| {
            read(path).is_none_or(|document| reads_more_than(document, SENT_ONE_BY_ONE))
                && bulk_stores.take(path)
        })
        .collect::<Vec<_>>();
    if !heavy.is_empty() {
        let told = super::push_flow::bulk_differences(
            &heavy,
            (merged, studio),
            &changes.aligned_studio,
            super::push_flow::changes_sources(&changes.studio, (merged, studio)),
            &mut prepared,
            &mut bulk_patches,
        )?;
        for path in &told {
            if let Some(document) = changes.aligned_studio.remove(path) {
                drop_settings_document(document);
            }
            if !prepared.contains_key(path) && !bulk_patches.contains_key(path) {
                changes.studio.remove(path);
            }
        }
    }
    prepared.extend(prepared_studio_settings_changes(
        merged,
        changes,
        stores_read,
    )?);
    let mut unprepared = changes
        .studio
        .iter()
        .filter(|path| {
            !prepared.contains_key(*path)
                && !bulk_patches.contains_key(*path)
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(is_service_settings_file_name)
        })
        .cloned()
        .collect::<HashSet<_>>();
    if stores_read == StoresRead::ChangedOfBoth {
        for (path, change) in other_values_alone(&unprepared, [merged, studio]) {
            unprepared.remove(&path);
            prepared.insert(path, change);
        }
    }
    if !unprepared.is_empty() {
        if stores_read == StoresRead::ChangedOfBoth && !side_prepared.is_empty() {
            unprepared.retain(|path| {
                // An import is prepared from less than Studio holds.
                let of_all = |change: &PreparedEditorSettingsChange| {
                    matches!(studio.entries.get(path), Some(SnapshotEntry::File(held))
                        if instance_count(held) == Some(change.previous.instances.len()))
                };
                if merged.entries.get(path) == editor.entries.get(path)
                    && side_prepared.get(path).is_some_and(of_all)
                    && let Some(change) = side_prepared.remove(path)
                {
                    prepared.insert(path.clone(), change);
                    return false;
                }
                true
            });
        }
        if !unprepared.is_empty() {
            let unchanged = prepare_project_replacement_importing(
                merged,
                studio,
                &unprepared,
                &mut prepared,
                (stores_read, false),
                None,
            )?;
            changes.studio.retain(|path| !unchanged.contains(path));
        }
    }
    let mut plan = super::push_flow::plan_with_bulk_patches(
        (stores_read, false, false),
        (merged, studio),
        &changes.studio,
        &mut prepared,
        bulk_patches,
    )?;
    let root = Path::new(&context.root);
    let folders = empty_folders_apart(root, &changes.studio, (merged, studio))?;
    plan.changed_paths.extend(folders);
    attach_capture_identities(&mut plan, captured, &prepared)?;
    plan.order = plan.placed(context, studios_order(merged, studio, &prepared)?);
    if let Some(guard) = writes_saved_fields {
        args.saved_fields =
            super::push_flow::collect_saved_field_differences(context, guard, &prepared);
    }
    let mut prepared_documents = HashMap::with_capacity(prepared.len());
    for (path, change) in prepared {
        let service = settings_service_name(&path, &change.current, &change.previous)?;
        drop_settings_document(change.previous);
        prepared_documents.insert(service, Arc::new(change.current));
    }
    changes.studio.extend(of_libraries);
    Ok((plan, prepared_documents))
}

impl Coordinator {
    pub(crate) fn saved_local_file(&self, context: &BoundContext) -> Result<Option<PathBuf>> {
        saved_local_file_for_context(context)
    }

    pub(crate) fn pair_key(&self, context: &BoundContext, bridge: &BridgeServer) -> Result<String> {
        Ok(PairIdentity::from_context(context, bridge)?.pair_key())
    }

    pub(crate) fn target_key(
        &self,
        context: &BoundContext,
        bridge: &BridgeServer,
    ) -> Result<String> {
        Ok(PairIdentity::from_context(context, bridge)?.target_key())
    }

    pub(crate) fn target_owner(
        &self,
        context: &BoundContext,
        bridge: &BridgeServer,
    ) -> Result<Option<String>> {
        let identity = PairIdentity::from_context(context, bridge)?;
        let pair = identity.pair_key();
        Ok(self
            .owners
            .lock_recover()
            .by_target
            .get(&identity.target_key())
            .filter(|(owner_pair, _)| owner_pair != &pair)
            .map(|(_, owner_project)| owner_project.clone()))
    }

    pub(crate) fn pair_lock(&self, key: &str) -> Arc<Mutex<()>> {
        let mut pairs = self.pairs.lock_recover();
        Arc::clone(
            pairs
                .entry(key.to_string())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    /// Refuses `decisions` for a running pair with nothing open, before its
    /// session is touched. Elsewhere the comparison they start checks them: a
    /// push that sent nothing names conflicts no record holds.
    pub(crate) fn refuse_stale_decisions(
        context: &BoundContext,
        key: &str,
        decisions: &BTreeMap<String, ConflictSide>,
    ) -> Result<()> {
        if decisions.is_empty()
            || load_record(context, key)?.is_some_and(|record| !record.conflicts.is_empty())
        {
            return Ok(());
        }
        let ids = decisions.keys().map(String::as_str).collect::<Vec<_>>();
        bail!("{}", unknown_decisions_message(&ids))
    }

    pub(crate) fn prepare(
        &self,
        context: &BoundContext,
        bridge: &BridgeServer,
        configuration: PairConfiguration,
    ) -> Result<PairSetup> {
        let identity = PairIdentity::from_context(context, bridge)?;
        super::open_place::follow_place(context, bridge, &identity)?;
        self.prepare_pair(context, identity, configuration)
    }

    fn prepare_pair(
        &self,
        context: &BoundContext,
        identity: PairIdentity,
        configuration: PairConfiguration,
    ) -> Result<PairSetup> {
        let PairConfiguration {
            mode: requested_mode,
            conflict_preference,
            resolution_preference,
            decisions,
            runtime_settings,
        } = configuration;
        let current_runtime_id = context.runtime_id.clone();
        let pair_key = identity.pair_key();
        let pair_lock = self.pair_lock(&pair_key);
        let _pair = pair_lock.lock_recover();
        let mut mode = requested_mode;
        let unresolved_local = identity.game_id.is_none()
            && identity.place_id.is_none()
            && identity.local_file.is_none();
        if unresolved_local {
            mode = PairMode::Verify;
        }
        let owner_conflict = if mode.writes() {
            self.claim_target(&identity)
        } else {
            None
        };
        if owner_conflict.is_some() {
            mode = PairMode::Verify;
        }
        let existing = load_record(context, &pair_key)?.filter(|record| {
            record.version == RECORD_VERSION && record.identity.same_pair(&identity)
        });
        let record_missing = existing.is_none();
        let mut record = existing.unwrap_or(PairRecord {
            version: RECORD_VERSION,
            identity: identity.clone(),
            mode,
            conflict_preference,
            runtime_settings: Map::new(),
            baseline: None,
            head: None,
            conflicts: Arc::default(),
            resolution_required: false,
            last_runtime_id: None,
            local_file_stamp: None,
            local_file_digest: None,
            studio_checkpoint: None,
            differences: Vec::new(),
            studio_differs: false,
        });
        let runtime_replaced =
            record.last_runtime_id.is_some() && record.last_runtime_id != current_runtime_id;
        let configuration_changed = record.identity.fingerprint != identity.fingerprint;
        let obsolete_head = record.head.take().is_some();
        let mode_changed = record.mode != mode
            && !(mode == PairMode::Verify && record.mode == PairMode::Reconcile);
        let record_changed = record_missing
            || obsolete_head
            || record.identity != identity
            || mode_changed
            || record.conflict_preference != conflict_preference
            || record.runtime_settings != runtime_settings;
        let requires_reconcile = record_missing
            || !decisions.is_empty()
            || configuration_changed
            || mode_changed
            || record.conflict_preference != conflict_preference
            || record.has_open_review()
            || record.baseline.is_none()
            || runtime_replaced;
        let synced = record.synced_checkpoint().cloned();
        if configuration_changed {
            note_configuration_change(&mut record);
        }
        let mode = continued_pair_mode(
            mode,
            (!record_missing).then_some(record.mode),
            requires_reconcile,
            unresolved_local || owner_conflict.is_some(),
        );
        record.identity = identity.clone();
        record.mode = mode;
        record.conflict_preference = conflict_preference;
        record.runtime_settings = runtime_settings;
        if record_changed {
            write_record(context, &pair_key, &record)?;
        }
        Ok(PairSetup {
            key: pair_key,
            identity,
            mode,
            resolution_preference,
            decisions,
            conflicts: record.conflicts.clone(),
            differences: record.differences.clone(),
            resolution_required: !unresolved_local
                && owner_conflict.is_none()
                && (record.resolution_required
                    || record.has_open_review()
                        && conflict_preference == ConflictPreference::None),
            error: unresolved_local
                .then(|| {
                    "Renium could not prove which local place file is open, so this pair is verify-only"
                        .to_string()
                })
                .or_else(|| {
                    owner_conflict.map(|owner| {
                        format!("This Studio place is already owned by {owner}; this project is verify-only")
                    })
                }),
            requires_reconcile,
            runtime_id: current_runtime_id,
            unsynced_paths: Vec::new(),
            note: None,
            moot_decisions: Vec::new(),
            unheld: Vec::new(),
            synced,
        })
    }

    pub(crate) fn claim_setup_target(&self, setup: &PairSetup) -> Option<String> {
        self.claim_target(&setup.identity)
    }

    pub(crate) fn reconcile(
        &self,
        context: &BoundContext,
        bridge: &BridgeServer,
        setup: &mut PairSetup,
    ) -> Result<()> {
        let _gate =
            bridge.acquire_edit_gate(context.runtime_id.as_deref(), &context.root, "live-sync");
        self.reconcile_with_gate_held(context, bridge, setup)
    }

    /// A clean restart whose files match the stored baseline continues the
    /// pair without a comparison, or pushes the file changes made meanwhile;
    /// answers whether the setup was finished that way, and whether it
    /// pushed. `files` is the files as the start read them, where it did.
    fn finish_clean_restart(
        &self,
        context: &BoundContext,
        bridge: &BridgeServer,
        (setup, record): (&mut PairSetup, &mut PairRecord),
        (studio_guard, studio_state): (&StudioChangeGuard, &Value),
        files: Option<&ProjectSnapshot>,
    ) -> Result<Option<bool>> {
        if !setup.requires_reconcile
            && let (Some(checkpoint), Some(baseline)) =
                (record.synced_checkpoint(), record.baseline.as_ref())
            && checkpoint.matches_state(context, studio_state)
        {
            let phase = Instant::now();
            let read = match files {
                Some(_) => None,
                None => Some(capture_snapshot(
                    Path::new(&context.root),
                    &project_compared_paths(context)?,
                )?),
            };
            let editor = files.or(read.as_ref()).context("no read of the files")?;
            log_reconcile_timing("clean restart comparison", phase);
            let differences = if baseline.matches(editor) {
                HashSet::new()
            } else {
                let previous = baseline.load(Path::new(&context.root), &setup.key)?;
                super::replacement::snapshot_differences_prepared(&previous, editor, None, true)?
            };
            if differences.is_empty() {
                continue_clean_verify(setup, record);
                record.note_setup(setup);
                write_record(context, &setup.key, record)?;
                setup.resolution_required = false;
                return Ok(Some(false));
            }
            // No push takes a store that is gone; the comparison knows it.
            if (differences.iter())
                .any(|path| is_store_path(path) && !editor.entries.contains_key(path))
            {
                return Ok(None);
            }
            let kept = |path: &Path| editor.entries.contains_key(path) && baseline.holds(path);
            if HeldBack::told(studio_state).is_some()
                && super::held_back::more_than_texts(&differences, kept)
            {
                return Ok(None);
            }
            let confirmed = read_studio_change_state(context, bridge)?;
            if checkpoint.matches_state(context, &confirmed) && setup.mode.writes() {
                let mut paths = differences.into_iter().collect::<Vec<_>>();
                paths.sort();
                record.note_setup(setup);
                let applied = self.push_editor_changes_locked(
                    context,
                    &setup.key,
                    bridge,
                    &paths,
                    (Some(studio_guard), None),
                    record,
                )?;
                note_deferred(setup, &applied)?;
                setup.resolution_required = false;
                return Ok(Some(true));
            }
        }
        Ok(None)
    }

    /// A start under a held baseline Studio still holds, whose files moved
    /// since: `paths`, which the files changed since, are pushed as Live Sync
    /// pushes the files' edits, from the baseline's files as the last sync.
    /// Where the last sync holds other files or there is none, those take
    /// its place first: Studio holds them and has taken no push since their
    /// pull, so every difference of the files is an edit made after it.
    /// Files that differ from what the push left as the last sync stay
    /// pending, those Studio deferred fields of among them. What a switch of
    /// Studio's panel holds back stays there beside the edits.
    fn push_over_held(
        &self,
        context: &BoundContext,
        bridge: &BridgeServer,
        (setup, record): (&mut PairSetup, &mut PairRecord),
        studio_guard: &StudioChangeGuard,
        (held, paths): (HeldFiles, Vec<PathBuf>),
    ) -> Result<()> {
        let HeldFiles {
            entry,
            stage,
            editor,
            synced,
            ..
        } = held;
        drop(editor);
        let root = Path::new(&context.root);
        let mut entry = entry;
        let beside = entry.held_back.is_some();
        if beside {
            entry.exchange_left();
        }
        if !synced {
            let phase = Instant::now();
            record.baseline = Some(StoredSnapshot::write(root, &setup.key, &entry.project)?);
            record.studio_checkpoint = None;
            log_reconcile_timing("held baseline as the last sync", phase);
        }
        let there = beside.then(|| StudioBeside::from(entry.left.files.clone()));
        if beside {
            entry.exchange_left();
        }
        if let Some(relay) = entry.relay.take() {
            bridge
                .live_attribute_relays
                .lock_recover()
                .insert(studio_guard.runtime_id.clone(), relay);
        }
        hold_again(bridge, &studio_guard.runtime_id, entry);
        continue_clean_verify(setup, record);
        record.note_setup(setup);
        let applied = self.push_editor_changes_locked(
            context,
            &setup.key,
            bridge,
            &paths,
            (Some(studio_guard), there.as_ref()),
            record,
        )?;
        note_deferred(setup, &applied)?;
        setup.resolution_required = false;
        let files = capture_snapshot(root, stage.publish_paths())?;
        setup.unsynced_paths = (record.baseline.as_ref())
            .context("Reconciliation baseline is missing")?
            .moved_paths(&files);
        Ok(())
    }

    /// Takes one side where the held baseline lets a start: pushes the files'
    /// changes over it, or pulls what Studio moved since and leases Studio
    /// again. Answers the lease the start compares under, or `None` where it
    /// ended.
    fn one_side_start(
        &self,
        context: &BoundContext,
        bridge: &BridgeServer,
        (setup, record): (&mut PairSetup, &mut PairRecord),
        (studio_guard, studio_state, start): (StudioChangeGuard, Value, HeldStart),
    ) -> Result<Option<(StudioChangeGuard, Value, HeldStart)>> {
        match start {
            HeldStart::FilesMoved(mut held) => {
                let beside = held.entry.held_back.is_some();
                if beside {
                    held.entry.exchange_left();
                }
                let alone = pushed_alone(context, (&held.entry.project, &held.editor));
                if beside {
                    held.entry.exchange_left();
                }
                let read = held.stage.publish_paths().to_vec();
                match alone {
                    Ok(Some(paths)) => {
                        let sent = self.push_over_held(
                            context,
                            bridge,
                            (setup, record),
                            &studio_guard,
                            (*held, paths),
                        );
                        match sent {
                            Err(error) if error.is::<ComparedInstead>() => {
                                let editor = capture_snapshot(Path::new(&context.root), &read)?;
                                let editor = Box::new((editor, read));
                                let synced = false;
                                let start = HeldStart::Moved { synced, editor };
                                Ok(Some((studio_guard, studio_state, start)))
                            }
                            sent => sent.map(|()| None),
                        }
                    }
                    Ok(None) if beside => {
                        let HeldFiles { entry, editor, .. } = *held;
                        hold_again(bridge, &studio_guard.runtime_id, entry);
                        let editor = Box::new((editor, read));
                        let synced = false;
                        let start = HeldStart::Moved { synced, editor };
                        Ok(Some((studio_guard, studio_state, start)))
                    }
                    Ok(None) => Ok(Some((
                        studio_guard,
                        studio_state,
                        HeldStart::FilesMoved(held),
                    ))),
                    Err(error) => {
                        hold_again(bridge, &studio_guard.runtime_id, held.entry);
                        Err(error)
                    }
                }
            }
            HeldStart::Moved { synced: true, .. } if HeldBack::told(&studio_state).is_none() => {
                let last_sync = record
                    .baseline
                    .as_mut()
                    .context("Reconciliation baseline is missing")?;
                // Files that go back to it after a push are edits.
                let root = Path::new(&context.root);
                let since = last_sync
                    .brought_since(root, &setup.key, |path| !super::derived_project_path(path))?;
                if let Some(path) = since.first() {
                    log_global(
                        5,
                        format_args!(
                            "[renium] baseline: live start merges: {} was synced since",
                            path.display()
                        ),
                    );
                    return Ok(Some((studio_guard, studio_state, start)));
                }
                let pulled = pull_what_studio_moved(context, bridge, last_sync);
                drop(StudioTrackingGuardRelease::new(
                    bridge,
                    &studio_guard.runtime_id,
                    studio_guard.tracking_guard_id.clone(),
                ));
                let Some((paths, written)) = pulled? else {
                    return studio_lease(context, bridge, Some(last_sync), (false, false))
                        .map(Some);
                };
                let taken = take_scopes(context, &setup.key, last_sync, (&paths, &written))?;
                write_record(context, &setup.key, record)?;
                let taken = (taken, Vec::new(), [&[][..]; 2]);
                super::open_place::learn_taken(context, bridge, &setup.identity, taken)?;
                studio_lease(context, bridge, record.baseline.as_ref(), (false, true)).map(Some)
            }
            start => Ok(Some((studio_guard, studio_state, start))),
        }
    }

    // Lock order everywhere: the Edit gate first (this Edit runtime's,
    // then the project's), then the Live Sync activity,
    // then the pair lock. A request holding the gate may wait for the sync
    // activity to clear, so a sync must never hold the activity while it waits
    // for the gate.
    pub(crate) fn reconcile_with_gate_held(
        &self,
        context: &BoundContext,
        bridge: &BridgeServer,
        setup: &mut PairSetup,
    ) -> Result<()> {
        let pair_lock = self.pair_lock(&setup.key);
        let _pair = pair_lock.lock_recover();
        let root = Path::new(&context.root);
        let mapped = config::mapped_places(root)?;
        self.reconcile_sides(context, bridge, setup)?;
        if setup.error.is_none() && !setup.resolution_required {
            let state = pull_state_path(root, &setup.key);
            remember_mapped((root, mapped), &state, &sync_services())?;
            let stores = crate::project::storage::store_files(root)?;
            let stores = stores
                .iter()
                .filter_map(|path| path.strip_prefix(root).ok());
            unkept::follow_unkept(root, &setup.key, stores, true)?;
        }
        let unkept = unkept_note(root, &setup.key)?;
        setup.note = joined([setup.note.take(), unkept]);
        Ok(())
    }

    /// Makes Studio as the files have it in the services with something the
    /// project no longer maps or maps `anew`, where Studio holds the last sync
    /// alone.
    fn follow_mappings(
        context: &BoundContext,
        bridge: &BridgeServer,
        setup: &PairSetup,
        (unmapped, anew): (&Mapped, &Mapped),
    ) -> Result<()> {
        let (guard, now) = current_studio_change_guard_with_state(context, bridge, |_| Ok(()))?;
        let is_synced = setup
            .synced
            .as_ref()
            .is_some_and(|it| it.matches_state(context, &now));
        log_global(
            5,
            format_args!(
                "[renium] no longer mapped: {} places, mapped anew: {}, Studio as last synced: {is_synced}",
                unmapped.len(),
                anew.len()
            ),
        );
        if !is_synced || !setup.mode.writes() {
            if unmapped.is_empty() {
                return Ok(());
            }
            bail!(unmapped_message(Path::new(&context.root), unmapped)?);
        }
        let services = unmapped
            .keys()
            .chain(anew.keys())
            .map(|target| target[0].clone());
        let services = Vec::from_iter(services.collect::<BTreeSet<_>>());
        let args = json!({ "verifySources": true, "yes": true });
        let args = automation_push_args(context, &args, false)?;
        push_project_delta(context, bridge, &services, args, Some(&guard))?;
        Ok(())
    }

    fn reconcile_sides(
        &self,
        context: &BoundContext,
        bridge: &BridgeServer,
        setup: &mut PairSetup,
    ) -> Result<()> {
        let mut record = load_record(context, &setup.key)?
            .context("Reconciliation state disappeared while starting Live Sync")?;
        let _selection = bound_context::select_for_thread(context);
        let root = Path::new(&context.root);
        let state = pull_state_path(root, &setup.key);
        let unmapped = unmapped_in_studio(bridge, (root, &state), &sync_services())?;
        let anew = mapped_anew(root, &state)?;
        if !unmapped.is_empty() || !anew.is_empty() {
            Self::follow_mappings(context, bridge, setup, (&unmapped, &anew))?;
        }
        settle_script_files(context, bridge, setup.mode)?;
        let one_side = takes_one_side(setup, &record);
        let (studio_guard, studio_state, start) =
            studio_lease(context, bridge, record.baseline.as_ref(), (one_side, false))?;
        log_global(
            5,
            format_args!(
                "[renium] clean restart checkpoint: stored={} matches={}",
                record.studio_checkpoint.is_some(),
                record
                    .studio_checkpoint
                    .as_ref()
                    .is_some_and(|checkpoint| checkpoint.matches_state(context, &studio_state))
            ),
        );
        let finished = self.finish_clean_restart(
            context,
            bridge,
            (setup, &mut record),
            (&studio_guard, &studio_state),
            start.files(),
        );
        if !matches!(finished, Ok(None)) {
            if let (Ok(Some(false)), HeldStart::FilesMoved(held)) = (&finished, start) {
                hold_again(bridge, &studio_guard.runtime_id, held.entry);
            }
            return finished.map(|_| ());
        }
        let Some((studio_guard, studio_state, start)) = self.one_side_start(
            context,
            bridge,
            (&mut *setup, &mut record),
            (studio_guard, studio_state, start),
        )?
        else {
            return Ok(());
        };
        let runtime = studio_guard.runtime_id.clone();
        let ((capture, side_differences, mut side_prepared), mut proved) =
            proved_capture(context, bridge, (&*setup, &record), &studio_state, start)?;
        let placed_otherwise = capture.placed_otherwise();
        let ReconcileCapture {
            mut stage,
            studio,
            editor,
            apart,
            loaded_baseline,
            link_enforcement,
            publish_paths,
            held_back,
            tells_studio,
            read: _,
        } = capture;
        let keep_known = |known, files: &ProjectSnapshot| {
            keep_from_start(context, bridge, &runtime, known, files)
        };
        let standing = apart.as_ref().map_or(&editor, |(_, files)| files);
        setup.unheld = stage.unheld();
        record.studio_differs = !setup.unheld.is_empty();
        let phase = Instant::now();
        let comparison = compare_sides(
            setup,
            &record,
            (Path::new(&context.source), [standing, &studio]),
            &side_differences,
            || {
                let phase = Instant::now();
                let mut baseline = match loaded_baseline {
                    Some(baseline) => Some(baseline),
                    None => synced_before(
                        (context, bridge),
                        (&setup.key, &record),
                        (&editor, &studio),
                        &side_differences,
                    )?,
                };
                if let (Some(baseline), Some((there, _))) = (&mut baseline, &apart) {
                    studio_order::stand_as_studio(baseline, &editor, there)?;
                }
                log_reconcile_timing("baseline load", phase);
                Ok(baseline)
            },
        )?;
        let (mut merged, mut conflicts, mut changes) = match comparison {
            Comparison::Merged {
                merged,
                conflicts,
                changes,
            } => (merged, conflicts, *changes),
            Comparison::Refused { message, open } => {
                return hold_refused(context, setup, &mut record, &studio_state, message, open);
            }
            Comparison::Same => {
                let none = MergeChanges::default();
                let compared = Some((&publish_paths[..], &none));
                super::open_place::learn_studio(context, bridge, (&studio, &editor), compared)?
                    .keep(context, bridge)?;
                finish_same_reconcile(
                    context,
                    bridge,
                    (setup, &mut record),
                    (&publish_paths, &editor),
                    (&studio_state, &studio_guard),
                )?;
                let known = proved.map(|proved| (proved, HeldEntries::new()));
                return keep_known(known, &editor);
            }
        };
        log_reconcile_merge_paths(conflicts.len(), &changes);
        log_reconcile_timing("merge", phase);

        if !conflicts.is_empty() {
            if let Some((there, standing)) = &apart {
                let sides = [standing, &editor];
                studio_order::name_scripts_as_the_files(&mut conflicts, there, sides)?;
            }
            return hold_for_conflicts(context, setup, &mut record, &studio_state, conflicts);
        }

        let mut left_out_there = LeftAtStart::take(context, &studio, &mut merged, &mut changes)?;
        if verify_mode_holds(context, setup, &mut record, &changes)? {
            return Ok(());
        }
        changes.editor.extend(placed_otherwise);
        let left_out = super::lost_stores::stores_left_out(
            &editor,
            record.baseline.as_ref(),
            (root, &setup.key),
        )?;
        let tells_left = tells_studio && apart.is_none() && left_out.is_none();
        // A folder is published with all it holds.
        let holds_stores = (left_out.iter())
            .flat_map(|left_out| left_out.entries.keys().chain(merged.entries.keys()))
            .filter(|path| is_store_path(path))
            .flat_map(|store| store.ancestors().skip(1).map(Path::to_path_buf))
            .collect::<HashSet<_>>();
        let is_left_out = |path: &Path| {
            left_out.is_some() && (is_store_path(path) || holds_stores.contains(path))
        };
        setup.moot_decisions = std::mem::take(&mut changes.moot_decisions);
        setup.note = changes.preferred.take();
        if record.baseline.is_none() && crate::automation::runtime::shares_with_rojo(context) {
            let gained = only_studio_had(&changes, &editor, &merged);
            setup.note = joined([setup.note.take(), gained]);
        }
        let compared = Some((&publish_paths[..], &changes));
        let mut files = std::borrow::Cow::Borrowed(&merged);
        if left_out.is_some() {
            files.to_mut().entries.retain(|path, _| !is_left_out(path));
        }
        let learned =
            super::open_place::learn_studio(context, bridge, (&studio, &files), compared)?;
        drop(files);
        // The files get instances of Studio under ids that nothing here tells.
        if changes.editor.iter().any(|path| is_store_path(path)) {
            proved = None;
        }
        // The last sync that what is held back goes by. Studio may have the
        // instances of a store in another order.
        let before = match &proved {
            None => HeldEntries::new(),
            Some(_) => {
                let last = match &held_back {
                    Some(held) => Some(held.last.clone()),
                    None => super::types::last_synced_files(&state),
                };
                let then = |path: &PathBuf| {
                    let kept = last.as_ref().filter(|_| is_store_path(path));
                    (kept
                        .and_then(|last| last.kept(path))
                        .map(SnapshotEntry::File))
                    .or_else(|| studio.entries.get(path).cloned())
                };
                let paths = changes.studio.iter();
                paths.map(|path| (path.clone(), then(path))).collect()
            }
        };

        let mut sync_history = None;
        let phase = Instant::now();
        let mut args = automation_push_args(context, &json!({ "yes": true }), false)?;
        let root = Path::new(&context.root);
        let composed = super::push_flow::requires_temporary_stage(root)?;
        let bulk_stores =
            super::push_flow::BulkStores::of(bridge, root, (composed, link_enforcement.is_some()))?;
        let places = PlacesTaken::of(
            (root, &state),
            [&editor, &studio, &merged],
            (&changes, &side_differences),
        )?;
        let mut named = places.name_in(&mut merged)?;
        named.extend(places.name_in(&mut left_out_there.files)?);
        changes.editor.extend(named.iter().cloned());
        named.extend(changes.named.iter().cloned());
        changes.editor.retain(|path| !is_left_out(path));
        let keeps_ids = |path: &Path, merged: &ProjectSnapshot| {
            super::unlike_rows::keeps_ids(editor.entries.get(path), merged.entries.get(path))
        };
        // An instance is sent with all its values: those Studio's switches hold
        // back go there as Studio has them. A script can have another file there
        // than in the project then.
        let (mut whole, mut named_there) = (None, left_out_there.there.take());
        let mut in_files = HashSet::new();
        if let Some(held) = held_back.as_ref().filter(|_| !changes.studio.is_empty()) {
            let decisions = comparison_decisions(setup, &record);
            in_files.clone_from(&changes.studio);
            let (sent, there, conflicts) =
                held.sent_beside([&merged, &studio], decisions, &mut changes)?;
            if !conflicts.is_empty() {
                return hold_for_conflicts(context, setup, &mut record, &studio_state, conflicts);
            }
            named_there = Some(there);
            whole = Some((sent, &held.there));
        }
        let there = whole.as_ref().map_or(&studio, |(_, there)| there);
        let (mut push_plan, prepared_documents) = build_reconcile_push_plan(
            context,
            (
                standing,
                [named_there.as_ref().unwrap_or(there), there],
                whole.as_ref().map_or(&merged, |(sent, _)| sent),
            ),
            &mut changes,
            (link_enforcement.as_ref(), &bulk_stores, false),
            &mut side_prepared,
            &mut args,
            Some(&studio_guard),
        )?;
        (push_plan.changed_paths).extend(stage.lacked_folders(&studio, &merged)?);
        let_go_of_all(side_prepared);
        let state = pull_state_path(root, &setup.key);
        let order = match push_plan.is_empty() {
            true => studios_order(&merged, &studio, &HashMap::new())?,
            false => push_plan.order.clone(),
        };
        log_reconcile_timing("push plan", phase);
        let sends = !push_plan.is_empty();
        let readback = if push_plan.is_empty() {
            studio_order::keep_order_taken(&state, order, [&merged, &studio], Took::PUSH)?;
            drop(prepared_documents);
            if changes.editor.is_empty() {
                studio
            } else {
                let mut studio = studio;
                overlay_snapshot_paths(&mut studio, &merged, &named);
                apply_snapshot_paths(&stage.project_root, &named, &merged)?;
                stage.note_placed(named.iter().filter(|path| keeps_ids(path, &merged)));
                left_out_there.publish(
                    (context, bridge),
                    (stage, studio, &studio_guard),
                    &changes.editor,
                    [&merged, &editor],
                )?
            }
        } else {
            let phase = Instant::now();
            sync_history = Some(history::SyncHistory::begin_push(
                Path::new(&context.root),
                &bound_context::source_dir(context)?,
                there,
                &changes.studio,
                &mut args,
            )?);
            let all_sent = whole.as_ref().map_or(&merged, |(sent, _)| sent);
            // The stores here are without what is held back, and the push writes a
            // new script into the one it finds.
            let beside = match whole {
                Some(_) => all_sent.unlike(&studio).cloned().collect::<HashSet<_>>(),
                None => HashSet::new(),
            };
            let sent = (changes.studio.union(&named)).chain(&beside);
            let sent = (sent.cloned().collect(), &*push_plan.changed_paths);
            let virtual_files =
                super::push_flow::stage_sent_paths(&stage, sent, all_sent, composed)?;
            log_reconcile_timing("staged project write", phase);
            let phase = Instant::now();
            let saved_fields = args.saved_fields.clone();
            let mut pushed = push_staged_project(
                context,
                &stage,
                bridge,
                StagedPushRequest {
                    plan: push_plan,
                    studio: there,
                    prepared_documents,
                    virtual_files,
                    guard: Some(&studio_guard),
                    args,
                    expected_project: Some(&editor),
                    kept_stores: (changes.editor.iter().cloned())
                        .chain(left_out_there.paths.iter().cloned())
                        .chain(left_out.iter().flat_map(|_| {
                            let source = Path::new(&context.source);
                            super::lost_stores::stores_not_there(root, source, &sync_services())
                        }))
                        .collect(),
                    merged: None,
                },
            )?;
            let took = Took::told(false, Some(&mut pushed.summary));
            studio_order::keep_order_taken(&state, order, [&merged, &studio], &took)?;
            crate::editor::sync::finish_committed_saved_fields(
                saved_fields.as_deref(),
                Path::new(&context.root),
                bridge,
                &mut pushed.summary,
            );
            let pending = deferred_fields(&pushed.summary)?;
            let generated = pushed.generated;
            changes.studio.extend(in_files);
            // Studio now holds the project's content for these paths. Record
            // that before anything else can fail, or the next reconcile would
            // mistake Renium's own push for a Studio edit and report a conflict.
            if pending.is_empty() {
                let pushed = left_out_there.pushed([&editor, &merged]);
                record_pushed_baseline(context, &setup.key, &mut record, &changes.studio, pushed)?;
            } else {
                record.studio_checkpoint = None;
                write_record(context, &setup.key, &record)?;
            }
            let generated_paths = generated.entries.keys().cloned().collect::<HashSet<_>>();
            if !generated_paths.is_empty() {
                apply_snapshot_paths(&stage.project_root, &generated_paths, &generated)?;
                let whole = whole.as_mut().map(|(sent, _)| sent);
                let sent = left_out_there.held_by(&merged);
                let written = written_by_push(generated, whole, &mut merged)?;
                changes.studio.extend(written);
                (changes.editor).extend(left_out_there.take_written(&sent, &merged)?);
            }
            log_reconcile_timing("Studio push", phase);
            let phase = Instant::now();
            let adapts =
                (stage.loaded.as_ref()).is_some_and(|loaded| !loaded.project.adapters.is_empty());
            let unverified = super::push_flow::zero_capture_verification_paths(
                context,
                &pushed.summary,
                &pushed.read,
                &changes.studio,
                None,
                None,
                adapts,
                false,
            );
            let unverified = services_for_snapshot_paths(context, &unverified);
            let known = unkept::known_services(root, &setup.key)?;
            let mut services = services_for_snapshot_paths(context, &changes.studio);
            services.retain(|service| {
                unverified.contains(service)
                    || known.contains(service)
                    || (link_enforcement.as_ref())
                        .is_some_and(|e| e.touches_services(std::slice::from_ref(service)))
            });
            // Studio holds the merge: what the capture that guarded the push
            // had, with what was sent. Only what Studio did not verify of that
            // is read back.
            let synced = changes.studio.union(&changes.editor).cloned().collect();
            // A folder that is published has to hold the files, not what was
            // sent beside what is held back.
            let for_files = match whole {
                Some(_) => &synced,
                None => &changes.editor,
            };
            apply_snapshot_paths(&stage.project_root, &beside, &studio)?;
            apply_snapshot_paths(&stage.project_root, for_files, &merged)?;
            let mut readback = studio;
            let mut captured_again = HashSet::new();
            if services.is_empty() {
                overlay_snapshot_paths(&mut readback, &merged, &synced);
            } else {
                let (captured_stage, mut captured) =
                    capture_sent_services(context, bridge, &services, (&synced, &merged))?;
                if let Some(enforcement) = &link_enforcement {
                    pack_read_only_link_scripts_with(enforcement, root, &merged, &mut captured)?;
                }
                let scopes = ScopeSet::new(captured_stage.publish_paths());
                let within = |paths: &HashSet<PathBuf>| {
                    let within = paths.iter().filter(|path| scopes.contains(path));
                    within.cloned().collect::<HashSet<_>>()
                };
                let sent = whole.as_ref();
                let unkept = unkept::verified_push(
                    context,
                    (bridge, &captured_stage),
                    sent.map_or((&readback, &merged), |(sent, there)| (there, sent)),
                    &mut captured,
                    &within(&changes.studio),
                    &pending,
                )?;
                unkept::settle(context, bridge, &mut pushed.summary, unkept)?;
                if let Some((sent, _)) = &mut whole {
                    let mut now = sent.clone();
                    now.entries.retain(|path, _| !scopes.contains(path));
                    now.entries.extend(captured.entries);
                    captured = beside_held([sent, &merged], &now)?;
                    captured.entries.retain(|path, _| scopes.contains(path));
                    *sent = now;
                }
                overlay_snapshot_paths(&mut readback, &merged, &synced);
                let read = within(&synced);
                overlay_snapshot_paths(&mut readback, &captured, &read);
                apply_snapshot_paths(&stage.project_root, &read, &captured)?;
                captured_again = read;
            }
            stage.note_placed(
                (changes.editor.intersection(&changes.studio))
                    .chain(&named)
                    .filter(|path| !captured_again.contains(*path) && keeps_ids(path, &merged)),
            );
            log_reconcile_timing("readback capture", phase);
            let phase = Instant::now();
            if !pending.is_empty() {
                // Preserve the actual Studio baseline so the files' pending
                // values remain changes to retry. When both sides changed a
                // store, publish the reviewed merge, which includes Studio's
                // edits and keeps the requested pending values.
                if !changes.editor.is_empty() {
                    let overlap = changes
                        .editor
                        .intersection(&changes.studio)
                        .cloned()
                        .collect();
                    apply_snapshot_paths(&stage.project_root, &overlap, &merged)?;
                    left_out_there.stage(&stage, &changes.editor, [&merged; 2])?;
                    publish_studio_paths(context, stage, &changes.editor, &editor)?;
                }
                let synchronized = (changes.studio.union(&changes.editor))
                    .filter(|path| !is_left_out(path))
                    .cloned()
                    .collect();
                if record.baseline.is_none() {
                    // A pairing that had no baseline takes the merged project
                    // with Studio as it stands, so the pending values stay
                    // changes of the files.
                    let mut as_it_stands = merged.clone();
                    overlay_snapshot_paths(&mut as_it_stands, &readback, &synchronized);
                    record.baseline = Some(StoredSnapshot::write(
                        Path::new(&context.root),
                        &setup.key,
                        &as_it_stands,
                    )?);
                } else {
                    record_pushed_baseline(
                        context,
                        &setup.key,
                        &mut record,
                        &synchronized,
                        &readback,
                    )?;
                }
                if let Some(mut history) = sync_history.take() {
                    let files = capture_snapshot(Path::new(&context.root), &publish_paths)?;
                    history.commit(&files, &ProjectSnapshot::default())?;
                }
                // The comparison is settled: what it found before is gone, as
                // after any other reconcile that reached Studio.
                record.clear_review();
                record.resolution_required = false;
                setup.resolution_required = false;
                record.studio_checkpoint = None;
                record.note_setup(setup);
                write_record(context, &setup.key, &record)?;
                let files = capture_snapshot(Path::new(&context.root), &publish_paths)?;
                setup.unsynced_paths = (record.baseline.as_ref())
                    .map_or_else(Vec::new, |last_sync| last_sync.moved_paths(&files));
                setup.error = Some(deferred_fields_message(&pending));
                return Ok(());
            }
            if !changes.editor.is_empty() {
                left_out_there.stage(&stage, &changes.editor, [&merged, &readback])?;
                publish_studio_paths(context, stage, &changes.editor, &editor)?;
            }
            log_reconcile_timing("readback verification", phase);
            readback
        };

        let phase = Instant::now();
        overlay_snapshot_paths(&mut merged, &readback, &changes.editor);
        if let Some(stores) = left_out {
            merged.entries.retain(|path, _| !is_store_path(path));
            merged.entries.extend(stores.entries);
        }
        let (baseline, edited) = synchronized_baseline(context, &publish_paths, &merged)?;
        setup.unsynced_paths = edited.0;
        if let Some(mut history) = sync_history {
            // Readback publication can normalize generated settings. Guard undo
            // against those accepted file bytes, not the earlier staged bytes.
            history.keep_replaced(&baseline, &edited.1)?;
            history.commit(&baseline, &ProjectSnapshot::default())?;
        }
        record.baseline = Some(StoredSnapshot::write(
            Path::new(&context.root),
            &setup.key,
            &baseline,
        )?);
        record.clear_review();
        record.resolution_required = false;
        record.note_setup(setup);
        record.studio_checkpoint =
            reconciled_studio_checkpoint(context, bridge, &studio_state, &studio_guard);
        setup.resolution_required = false;
        write_full_record(context, &setup.key, &record, &publish_paths)?;
        learned.keep(context, bridge)?;
        log_reconcile_timing("final baseline write", phase);
        let known = proved
            .filter(|_| before.len() == changes.studio.len())
            .map(|proved| (proved, before));
        let left = || {
            let sent = whole.as_ref().map(|(sent, _)| sent);
            let sides = (held_back.as_ref(), sent, [&merged, &baseline]);
            let (told, tells) = ((&record, &studio_state), (tells_left, sends));
            left_by_start(context, bridge, told, tells, sides)
        };
        let known = known.map_or_else(left, |known| Ok(Some(known)))?;
        keep_known(known, &baseline)
    }

    pub(crate) fn reconcile_current(
        &self,
        context: &BoundContext,
        bridge: &BridgeServer,
    ) -> Result<PairSetup> {
        let mut setup = self.current_setup(context, bridge)?;
        self.reconcile(context, bridge, &mut setup)?;
        Ok(setup)
    }

    pub(crate) fn reconcile_current_with_gate_held(
        &self,
        context: &BoundContext,
        bridge: &BridgeServer,
    ) -> Result<PairSetup> {
        let mut setup = self.current_setup(context, bridge)?;
        self.reconcile_with_gate_held(context, bridge, &mut setup)?;
        Ok(setup)
    }

    pub(crate) fn current_setup(
        &self,
        context: &BoundContext,
        bridge: &BridgeServer,
    ) -> Result<PairSetup> {
        log_global(
            5,
            format_args!("[renium] reconcile current: cx={}", context.id),
        );
        let identity = PairIdentity::from_context(context, bridge)?;
        let key = identity.pair_key();
        let record = load_record(context, &key)?.context("Reconciliation state is missing")?;
        Ok(PairSetup {
            key,
            identity,
            mode: record.mode,
            resolution_preference: None,
            decisions: BTreeMap::new(),
            resolution_required: record.resolution_required,
            error: None,
            conflicts: Arc::default(),
            differences: Vec::new(),
            requires_reconcile: true,
            runtime_id: context.runtime_id.clone(),
            unsynced_paths: Vec::new(),
            note: None,
            moot_decisions: Vec::new(),
            unheld: Vec::new(),
            synced: record.synced_checkpoint().cloned(),
        })
    }

    /// Whether this settled the last open conflict or difference, and the files
    /// that a push left to be sent.
    pub(crate) fn advance_baseline(
        &self,
        context: &BoundContext,
        bridge: &BridgeServer,
        key: &str,
        paths: &[PathBuf],
        side: BaselineSide,
    ) -> Result<(bool, Vec<PathBuf>)> {
        self.advance_baseline_inner((context, bridge), key, paths, side, None)
    }

    /// As `advance_baseline` after a pull of `paths`, where `studio` is what it
    /// took: a file edited since is still to be sent.
    pub(crate) fn advance_pulled_baseline(
        &self,
        context: &BoundContext,
        bridge: &BridgeServer,
        key: &str,
        (paths, studio, conflicts): (Vec<PathBuf>, ProjectSnapshot, Vec<PathBuf>),
    ) -> Result<bool> {
        let side = BaselineSide::Studio;
        let pulled = Some((studio, conflicts));
        self.advance_baseline_inner((context, bridge), key, &paths, side, pulled)
            .map(|(settled, _)| settled)
    }

    fn advance_baseline_inner(
        &self,
        (context, bridge): (&BoundContext, &BridgeServer),
        key: &str,
        paths: &[PathBuf],
        side: BaselineSide,
        pulled: Option<(ProjectSnapshot, Vec<PathBuf>)>,
    ) -> Result<(bool, Vec<PathBuf>)> {
        let is_push = matches!(side, BaselineSide::Pushed);
        if paths.is_empty() && !is_push {
            return Ok((false, Vec::new()));
        }
        let pair_lock = self.pair_lock(key);
        let _pair = pair_lock.lock_recover();
        let mut record = load_record(context, key)?.context("Reconciliation state is missing")?;
        if record.mode != PairMode::Reconcile {
            return Ok((false, Vec::new()));
        }
        let scopes = baseline_scopes(context, paths)?;
        let root = Path::new(&context.root);
        if !matches!(side, BaselineSide::Studio) {
            settle_aside(root, key, &scopes, true)?;
        }
        let mut left = (pulled.as_ref()).map_or_else(Vec::new, |(_, conflicts)| conflicts.clone());
        if is_push && !scopes.is_empty() {
            let current = capture_snapshot(root, &scopes)?;
            let mut none = StoredSnapshot::default();
            let baseline = match record.baseline.as_mut() {
                Some(baseline) => {
                    let previous = baseline.load_scopes(root, key, &scopes)?;
                    validate_editor_package_links(&previous, &current, &scopes)?;
                    baseline
                }
                None => &mut none,
            };
            left = baseline.replace_pushed(root, key, &scopes, &current)?;
        }
        if is_push && let Some(baseline) = record.baseline.as_mut() {
            // A push of named files can have sent all that changed. Live Sync
            // sends what is back since, also as it was.
            left.extend(baseline.catch_up(root, key, super::merge::is_source_path)?);
        }
        // The advanced paths now agree on both sides, so their recorded
        // conflicts are resolved; the others stay for the next `lon`.
        let settled = record.settle_review(|record| {
            Arc::make_mut(&mut record.conflicts).retain(|conflict| {
                !conflict.covered_by_paths(&scopes) || conflict.covered_by_paths(&left)
            });
            record.differences.retain(|line| {
                !conflict_covered_by_paths(line, &scopes) || conflict_covered_by_paths(line, &left)
            });
        });
        // Without a last Live Sync the push or pull that got here recorded
        // what it synced itself.
        let baseline = record.baseline.as_mut().filter(|_| !is_push);
        let Some(baseline) = baseline else {
            write_record(context, key, &record)?;
            return Ok((settled, left));
        };
        if scopes.is_empty() {
            return Ok((settled, left));
        }
        let (current, conflicts) = match pulled {
            Some((mut studio, conflicts)) => {
                let selected = ScopeSet::new(&scopes);
                studio.entries.retain(|path, _| selected.contains(path));
                (studio, conflicts)
            }
            None => (capture_snapshot(root, &scopes)?, Vec::new()),
        };
        if matches!(side, BaselineSide::Editor) {
            let previous = baseline.load_scopes(root, key, &scopes)?;
            validate_editor_package_links(&previous, &current, &scopes)?;
        }
        let taken = take_scopes(context, key, baseline, (&scopes, &current))?;
        write_record(context, key, &record)?;
        settle_aside(root, key, &scopes, false)?;
        if matches!(side, BaselineSide::Studio) {
            let changed = taken.keys().cloned().collect();
            let taken = (taken, changed, [&conflicts[..], &[]]);
            super::open_place::learn_taken(context, bridge, &record.identity, taken)?;
        }
        Ok((settled, left))
    }

    /// The files that hold something else than the last sync recorded, by
    /// what `now` says of a path and its digest.
    pub(crate) fn edited_since_sync<'a>(
        &self,
        context: &BoundContext,
        key: &str,
        now: impl Iterator<Item = &'a Path>,
        holds: impl Fn(&Path, &str) -> bool,
    ) -> Result<Vec<PathBuf>> {
        let pair_lock = self.pair_lock(key);
        let _pair = pair_lock.lock_recover();
        let record = load_record(context, key)?.filter(|record| {
            record.mode == PairMode::Reconcile
                && !record.has_open_review()
                && !record.resolution_required
        });
        let Some(last_sync) = record.and_then(|record| record.baseline) else {
            return Ok(Vec::new());
        };
        let edited =
            (last_sync.file_digests(|_| true)).filter(|(path, digest)| !holds(path, digest));
        let new = now.filter(|path| {
            !last_sync.holds(path) && path.ancestors().skip(1).any(|above| last_sync.holds(above))
        });
        let new = new.map(Path::to_path_buf);
        let moved = (edited.map(|(path, _)| path))
            .chain(new)
            .collect::<Vec<_>>();
        if moved.is_empty() {
            return Ok(moved);
        }
        let root = Path::new(&context.root);
        let previous = last_sync.load_scopes(root, key, &moved)?;
        let current = capture_snapshot(root, &moved)?;
        let edited =
            super::replacement::snapshot_differences_prepared(&previous, &current, None, true)?;
        Ok(edited.into_iter().collect())
    }

    /// Pulls what Studio changed in the live session `key` since its last
    /// sync, by the instances where Studio can say which those are. Answers the
    /// services it read too: what one holds back may stand in another.
    pub(crate) fn pull_live_changes(
        &self,
        pair: (&BoundContext, &str),
        bridge: &BridgeServer,
        info: &crate::studio::bridge::BridgeInfoPayload,
        args: &mut crate::cli::PullArgs,
        changes: &LiveChanges<'_>,
    ) -> Result<(
        crate::snapshot::export::PublishedProjectChanges,
        Vec<String>,
    )> {
        args.guard = args.guard.take().map(PullGuard::reading_together);
        let mut services = changes.services.to_vec();
        loop {
            let changes = LiveChanges {
                services: &services,
                ..*changes
            };
            let error = match self.pull_live_once(pair, bridge, info, args, &changes) {
                Err(error) => error,
                pulled => return pulled,
            };
            let unread = error.downcast_ref::<crate::snapshot::export::CameFromUnread>();
            let unread = unread.iter().flat_map(|unread| &unread.0);
            let unread = unread.filter_map(|store| service_of_store(store));
            let more = unread.filter(|service| !services.contains(service));
            let more = more.collect::<Vec<_>>();
            if more.is_empty() {
                return Err(error);
            }
            services.extend(more);
        }
    }

    fn pull_live_once(
        &self,
        (context, key): (&BoundContext, &str),
        bridge: &BridgeServer,
        info: &crate::studio::bridge::BridgeInfoPayload,
        args: &mut crate::cli::PullArgs,
        changes: &LiveChanges<'_>,
    ) -> Result<(
        crate::snapshot::export::PublishedProjectChanges,
        Vec<String>,
    )> {
        let input = plain_push_input(&automation_push_args(context, &json!({}), false)?)?;
        let mut held = match take_baseline_before_sync(context, bridge, &input) {
            Some(held) => held,
            None => nothing_held(context, bridge, input)?,
        };
        let switches = args.guard.as_ref().and_then(PullGuard::switches);
        let pair_lock = self.pair_lock(key);
        {
            let _pair = pair_lock.lock_recover();
            let record = load_record(context, key)?.context("Reconciliation state is missing")?;
            let last_sync = record.baseline.unwrap_or_default();
            let root = Path::new(&context.root);
            let there = left_beside(&held, switches);
            let is_told = switches.is_none() || there.is_some() || held.held_at_pull().is_some();
            // Where a switch is set that can be Studio's own.
            let last_sync = (&last_sync, None);
            let moved = hold_last_sync_in(&mut held, (root, key), last_sync, there)?;
            if moved == Some(true) && !is_told {
                (held.proof, held.sourcemap, held.pulled) = (Value::Null, None, None);
            }
        }
        let mut services = changes.services.to_vec();
        if let Some(switches) = switches.filter(|_| changes.paths_moved) {
            let state = pull_state_path(Path::new(&context.root), key);
            let moved = services.iter().cloned().collect();
            services.extend(switches.read_together(&state, &moved));
        }
        let changes = &LiveChanges {
            services: &services,
            ..*changes
        };
        if !pull_is_whole(args)? {
            (held.proof, held.sourcemap, held.pulled) = (Value::Null, None, None);
        }
        let published = plan_scoped_pull(
            context,
            bridge,
            &mut Some(held),
            (Some(changes), None),
            None,
        )?
        .context("A live pull has no plan")?
        .run(context, bridge, info, args, &mut |_: &[PathBuf]| Ok(()))?
        .context("A live pull published nothing")?;
        Ok((published, services))
    }

    /// A session with no review open and Studio at its last sync: that sync
    /// becomes the baseline under Studio's proof of now, so what follows reads
    /// Studio again only where it moves after: the session's next pull or,
    /// once `stop` ends its tracking and gives Studio's answer, the commands
    /// after it. Where a switch of Studio's panel may hold something back, `asks`
    /// has Studio tell what no session hears of, which the push that sync ends
    /// with tells where Studio still is as it was `left`.
    pub(crate) fn hold_last_sync(
        &self,
        context: &BoundContext,
        key: &str,
        bridge: &BridgeServer,
        (stop, asks, left): HoldsLastSync<'_, '_>,
    ) -> Result<()> {
        let Some(runtime) = context.runtime_id.as_deref() else {
            return Ok(());
        };
        let input = plain_push_input(&automation_push_args(context, &json!({}), false)?)?;
        let pair_lock = self.pair_lock(key);
        let _pair = pair_lock.lock_recover();
        let record = load_record(context, key)?;
        let Some(synced) = record.as_ref().and_then(synced_alone) else {
            return Ok(());
        };
        let before = take_baseline_before_sync(context, bridge, &input);
        let known = before.is_some();
        let mut held = match before {
            Some(held) => held,
            None => nothing_held(context, bridge, input)?,
        };
        let synced = {
            let _span = crate::app::profile::span("held state: as Live Sync leaves it");
            let pair = (context, key, (bridge, runtime));
            hold_as_synced(&mut held, pair, synced, (stop, asks, left))
        };
        if known || matches!(synced, Ok(true)) {
            hold_again(bridge, runtime, held);
        }
        synced.map(drop)
    }

    /// The stores Studio holds otherwise than the last sync of `key`, for a push
    /// of the files' edits at `paths` beside what its switches hold back; `None`
    /// where a comparison of both sides sends these.
    pub(crate) fn studio_beside_edits(
        &self,
        (context, key): (&BoundContext, &str),
        bridge: &BridgeServer,
        paths: &[PathBuf],
    ) -> Result<Option<StudioBeside>> {
        let root = Path::new(&context.root);
        let (Some(runtime), true) = (
            context.runtime_id.as_deref(),
            studio_order::kept_order(&pull_state_path(root, key))?.is_empty(),
        ) else {
            return Ok(None);
        };
        let input = plain_push_input(&automation_push_args(context, &json!({}), false)?)?;
        let Some(mut held) = take_baseline_before_sync(context, bridge, &input) else {
            return Ok(None);
        };
        let pair_lock = self.pair_lock(key);
        let _pair = pair_lock.lock_recover();
        let there = (|| {
            let _span = crate::app::profile::span("held state: what Studio has beside the edits");
            if held.since().is_null() {
                return Ok(None);
            }
            let record = load_record(context, key)?;
            let studio = (bridge, runtime);
            // What Studio has now is held as it is, so that only what moves from
            // here on is looked for after the push.
            let is_held = stands_as_held(studio, &held)?
                || match record.as_ref().and_then(synced_alone) {
                    Some(synced) => {
                        let pair = (context, key, studio);
                        hold_as_synced(&mut held, pair, synced, (None, true, None))?
                    }
                    None => false,
                };
            let there = match is_held {
                true => Ok(HeldEntries::new()),
                false if held.since().is_null() => return Ok(None),
                false => stores_moved_since(context, studio, &mut held, None)?,
            };
            let mut there = match there {
                Ok(there) => there,
                Err(reason) => {
                    log_global(
                        5,
                        format_args!("[renium] baseline: the edits are compared: {reason}"),
                    );
                    return Ok(None);
                }
            };
            for path in held.left.files.keys().filter(|path| is_store_path(path)) {
                there.or_insert_with(path.clone(), || held.project.entries.get(path).cloned());
            }
            let Some(last_sync) = record.and_then(|record| record.baseline) else {
                return Ok(None);
            };
            let mut edited = PathMap::default();
            for path in paths {
                let path = absolutize_under(root, path);
                let path = path.strip_prefix(root)?;
                if is_source_path(path) && last_sync.holds(path) && root.join(path).is_file() {
                    continue;
                }
                let scope = [path.to_path_buf()];
                let files = held.left.files.get(path);
                let files = files.map_or_else(|| held.project.entries.get(path), Option::as_ref);
                let known = files.filter(|entry| last_sync.holds_entry(path, entry));
                let stored = match known {
                    Some(_) => ProjectSnapshot::default(),
                    None => last_sync.load_scopes(root, key, &scope)?,
                };
                let was = known.or_else(|| stored.entries.get(path));
                let now = capture_snapshot(root, &scope)?;
                let now = now.entries.get(path);
                let sides = [was, now, there.get(path).map_or(was, Option::as_ref)];
                if !is_store_path(path) {
                    return Ok(None);
                }
                let after = edited_in_studio(sides)?;
                let (Some(was), Some(now), Some(after)) = (was, now, after) else {
                    return Ok(None);
                };
                edited.insert(path.to_path_buf(), [was.clone(), now.clone(), after]);
            }
            Ok(Some(StudioBeside {
                stores: there,
                edited,
            }))
        })();
        hold_again(bridge, runtime, held);
        there
    }

    pub(crate) fn record_studio_checkpoint(
        &self,
        context: &BoundContext,
        key: &str,
        (state, differs): (&Value, bool),
    ) -> Result<()> {
        let Some(checkpoint) = StudioCheckpoint::from_state(context, state) else {
            return Ok(());
        };
        let pair_lock = self.pair_lock(key);
        let _pair = pair_lock.lock_recover();
        let mut record = load_record(context, key)?.context("Reconciliation state is missing")?;
        if record.baseline.is_none() || record.has_open_review() {
            return Ok(());
        }
        record.studio_checkpoint = Some(checkpoint);
        record.studio_differs |= differs;
        write_record(context, key, &record)
    }

    pub(crate) fn record_full_editor_push_with_gate_held(
        &self,
        context: &BoundContext,
        key: &str,
        bridge: &BridgeServer,
    ) -> Result<(bool, Vec<PathBuf>)> {
        let pair_lock = self.pair_lock(key);
        let _pair = pair_lock.lock_recover();
        let mut record = load_record(context, key)?.context("Reconciliation state is missing")?;
        if record.mode != PairMode::Reconcile {
            bail!("Live Sync is not allowed to write in verify mode");
        }
        let settled = record.settle_review(PairRecord::clear_review);
        let root = Path::new(&context.root);
        let scopes = project_compared_paths(context)?;
        let current = capture_snapshot(root, &scopes)?;
        let mut baseline = record.baseline.take().unwrap_or_default();
        let left = if baseline.matches(&current) {
            baseline.catch_up(root, key, super::merge::is_source_path)?
        } else {
            baseline.replace_pushed(root, key, &scopes, &current)?
        };
        record.baseline = Some(baseline);
        record.studio_checkpoint = current_studio_checkpoint(context, bridge);
        write_record(context, key, &record)?;
        settle_aside(root, key, &scopes, true)?;
        Ok((settled, left))
    }

    pub(crate) fn validate_editor_changes(
        &self,
        context: &BoundContext,
        key: &str,
        paths: &[PathBuf],
    ) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let pair_lock = self.pair_lock(key);
        let _pair = pair_lock.lock_recover();
        let record = load_record(context, key)?.context("Reconciliation state is missing")?;
        if record.mode != PairMode::Reconcile {
            return Ok(());
        }
        // A scoped push is the documented way to resolve recorded conflicts
        // toward the files, so they do not block it; the baseline advance
        // drops the ones the push covered.
        let baseline = record.baseline.as_ref().context(NO_SHARED_STATE)?;
        let scopes = baseline_scopes(context, paths)?;
        if scopes.is_empty() {
            return Ok(());
        }
        let root = Path::new(&context.root);
        let previous = baseline.load_scopes(root, key, &scopes)?;
        let current = capture_snapshot(root, &scopes)?;
        validate_editor_package_links(&previous, &current, &scopes)
    }

    /// Sends the files' edits since the last sync at `paths`. `there` are the
    /// stores Studio holds otherwise than that sync.
    pub(crate) fn push_editor_changes(
        &self,
        context: &BoundContext,
        key: &str,
        bridge: &BridgeServer,
        paths: &[PathBuf],
        (guard, there): (Option<&StudioChangeGuard>, Option<&StudioBeside>),
    ) -> Result<AppliedEditorChanges> {
        if paths.is_empty() {
            return Ok(AppliedEditorChanges {
                summary: Map::from_iter([
                    ("ok".into(), json!(true)),
                    ("unchanged".into(), json!(true)),
                ]),
                ..AppliedEditorChanges::default()
            });
        }
        let pair_lock = self.pair_lock(key);
        let phase = Instant::now();
        let _pair = pair_lock.lock_recover();
        let _listed = crate::system::listing::ListedOnce::begin();
        log_reconcile_timing("incremental pair lock", phase);
        let phase = Instant::now();
        let mut record = load_record(context, key)?.context("Reconciliation state is missing")?;
        log_reconcile_timing("incremental record load", phase);
        self.push_editor_changes_locked(context, key, bridge, paths, (guard, there), &mut record)
    }

    pub(crate) fn push_editor_changes_locked(
        &self,
        context: &BoundContext,
        key: &str,
        bridge: &BridgeServer,
        paths: &[PathBuf],
        (guard, there): (Option<&StudioChangeGuard>, Option<&StudioBeside>),
        record: &mut PairRecord,
    ) -> Result<AppliedEditorChanges> {
        if record.mode != PairMode::Reconcile {
            bail!("Live Sync is not allowed to write in verify mode");
        }
        if record.has_open_review() {
            bail!("{UNRESOLVED_CHANGES}");
        }
        let baseline = record.baseline.as_ref().context(NO_SHARED_STATE)?;
        let _selection = bound_context::select_for_thread(context);
        let root = Path::new(&context.root);
        let mut paths = std::borrow::Cow::Borrowed(paths);
        // Another file is the script of a folder where its `init` comes or goes.
        let inits = (paths.iter())
            .flat_map(|path| {
                let path = absolutize_under(root, path);
                let (files, _) = init_files(&path);
                files.into_iter().filter(move |file| *file != path)
            })
            .filter(|path| {
                let held = path.strip_prefix(root);
                path.is_file() || held.is_ok_and(|path| baseline.holds(path))
            })
            .collect::<Vec<_>>();
        if !inits.is_empty() {
            (paths.to_mut()).extend(inits);
        }
        let new = (paths.iter().map(|path| absolutize_under(root, path)))
            .filter(|path| {
                !path
                    .strip_prefix(root)
                    .is_ok_and(|path| baseline.holds(path))
            })
            .filter(|path| is_source_path(path) && path.is_file())
            .collect::<Vec<_>>();
        super::moved_files::refuse_twins(root, new.iter())?;
        let sent = paths
            .iter()
            .map(|path| path.strip_prefix(root).unwrap_or(path));
        studio_order::refuse_alike_sent(root, sent, |path| baseline.holds(path))?;
        let saved = (new.into_iter())
            .filter(|path| other_file_form(path).is_some_and(|form| form.is_file()))
            .collect::<Vec<_>>();
        if !saved.is_empty() {
            super::moved_files::join_forms(root, &synced_files(context, bridge)?, saved.iter())?;
        }
        let is_gone = |path: &PathBuf| {
            let path = absolutize_under(root, path);
            !path.exists() || paths.len() > 1 && is_spelled_otherwise(root, &path)
        };
        if paths.iter().any(is_gone) {
            let mut synced = synced_files(context, bridge)?;
            let folders = paths.iter().filter(|path| is_gone(path));
            let folders = folders.map(|path| absolutize_under(root, path));
            let folders = folders.filter_map(|path| Some(path.strip_prefix(root).ok()?.to_owned()));
            synced.folders = folders.filter(|path| baseline.holds_folder(path)).collect();
            let chosen = Chosen::new(root, &paths);
            let followed = follow_moved_files(context, bridge, &synced, Reach::Some(&chosen))?;
            let too = with_moved(context, &synced, followed, &chosen)?;
            (paths.to_mut()).extend(too);
        }
        // A script has one file: the form it was synced as goes with this one.
        let forms = (paths.iter())
            .filter_map(|path| other_file_form(&absolutize_under(root, path)))
            .filter(|form| {
                let form = form.strip_prefix(root);
                form.is_ok_and(|form| baseline.holds(form))
            })
            .collect::<Vec<_>>();
        if !forms.is_empty() {
            (paths.to_mut()).extend(forms);
        }
        let scopes = baseline_scopes(context, &paths)?;
        if scopes.is_empty() {
            return Ok(AppliedEditorChanges {
                summary: Map::from_iter([
                    ("ok".into(), json!(true)),
                    ("unchanged".into(), json!(true)),
                ]),
                ..AppliedEditorChanges::default()
            });
        }
        let baseline = record.baseline.as_mut().context(NO_SHARED_STATE)?;
        let pending = ScopeSet::new(&scopes);
        baseline.catch_up(root, key, |path| pending.contains(path))?;
        let baseline = &*baseline;
        let mut args = automation_push_args(context, &json!({ "yes": true }), false)?;
        // The stores are read as a push from the files reads them to compare
        // (`stores_compared_of`).
        let by_changed = crate::editor::sync::project_pushes_stores_as_held(&args)?;
        let how = (by_changed, there.is_some());
        let mut inputs = incremental_push_inputs(context, baseline, key, &scopes, how)?;
        let mut promoted_services = promote_heavy_deltas_to_replacement(
            context,
            &inputs.current,
            &inputs.previous,
            &mut inputs.changed,
            &mut inputs.prepared,
        )?;
        if !promoted_services.is_empty() {
            if there.is_some() {
                bail!(ComparedInstead);
            }
            // A replacement sends the service's unchanged scripts too and
            // rewrites every reference into it from any service, so it plans
            // against the whole project, not the pending scopes alone.
            let full = project_compared_paths(context)?;
            inputs = incremental_push_inputs(context, baseline, key, &full, (false, false))?;
            promoted_services = promote_heavy_deltas_to_replacement(
                context,
                &inputs.current,
                &inputs.previous,
                &mut inputs.changed,
                &mut inputs.prepared,
            )?;
        }
        let IncrementalPushInputs {
            previous,
            current,
            prepared: mut prepared_settings,
            mut changed,
            files,
            left_out,
        } = inputs;
        let files = files.as_ref().unwrap_or(&current);
        // What Studio holds and what it is to hold, where that is not what the
        // last sync and the files do.
        let mut sides = None;
        if let Some(there) = there.filter(|_| !changed.is_empty()) {
            let (mut studio, mut desired) = (previous.clone(), current.clone());
            for (path, stands) in &there.stores {
                let files = [&previous, &current].map(|side| side.entries.get(path));
                if files == [None; 2] {
                    continue;
                }
                let after = there.with_edits(path, files)?;
                let (Some(there), Some(after)) = (stands.clone(), after) else {
                    bail!(ComparedInstead);
                };
                studio.entries.insert(path.clone(), there);
                desired.entries.insert(path.clone(), after);
            }
            prepared_settings =
                prepare_editor_settings_changes_from(&studio, &desired, &scopes, by_changed)?;
            if !promote_heavy_deltas_to_replacement(
                context,
                &desired,
                &studio,
                &mut changed,
                &mut prepared_settings,
            )?
            .is_empty()
            {
                bail!(ComparedInstead);
            }
            sides = Some((studio, desired));
        }
        let (synced, synced_now) = (&previous, &current);
        let (previous, current) =
            (sides.as_ref()).map_or((synced, synced_now), |(studio, desired)| (studio, desired));
        if changed.is_empty() {
            let baseline = record
                .baseline
                .as_mut()
                .context("Reconciliation baseline is missing")?;
            let mut refreshed = scopes;
            refreshed.sort();
            baseline.replace_scopes(root, key, &refreshed, synced_now)?;
            write_record(context, key, record)?;
            let accepted =
                accepted_editor_entries(root, synced, files, &ProjectSnapshot::default());
            return Ok(AppliedEditorChanges {
                accepted,
                summary: Map::from_iter([
                    ("ok".into(), json!(true)),
                    ("unchanged".into(), json!(true)),
                ]),
                ..AppliedEditorChanges::default()
            });
        }
        let phase = Instant::now();
        let mut patches = Vec::new();
        for path in &changed {
            if let Some(change) = prepared_settings.get(path)
                && reads_more_than(&change.current, SENT_ONE_BY_ONE)
                && let Some(SnapshotEntry::File(bytes)) = current.entries.get(path)
                && let Some(edited) = values_edited(change)
                && let Some((_, patch)) = super::push_flow::edited_values_patch(
                    context,
                    bridge,
                    &args,
                    (path, bytes),
                    &edited,
                    None,
                )?
            {
                patches.push((path, patch));
            }
        }
        let mut in_rows = changed.clone();
        for (path, _) in &patches {
            in_rows.remove(*path);
            if let Some(change) = prepared_settings.remove(*path) {
                drop_settings_documents(change.previous, change.current);
            }
        }
        let state = pull_state_path(root, key);
        let kept = studio_order::kept_order(&state)?;
        let mut plan = incremental_push_plan(
            (previous, current, &scopes),
            &in_rows,
            &mut prepared_settings,
            (!promoted_services.is_empty(), &kept),
        )?;
        let folders = empty_folders_apart(root, &in_rows, (current, previous))?;
        plan.changed_paths.extend(folders);
        plan.unread.retain(|path| root.join(path).is_file());
        if !plan.unread.is_empty() {
            let unread = baseline_scopes(context, &plan.unread)?;
            let seen = ScopeSet::new(&scopes);
            if unread.iter().any(|path| !seen.contains(path)) {
                let paths = [scopes, unread].concat();
                return self.push_editor_changes_locked(
                    context,
                    key,
                    bridge,
                    &paths,
                    (guard, there),
                    record,
                );
            }
        }
        let order = std::mem::take(&mut plan.order);
        let order = plan.placed(context, order);
        plan.order.clone_from(&order);
        let mut beside = kept.clone();
        beside.retain(|path, _| !in_rows.contains(path) && !prepared_settings.is_empty());
        if !beside.is_empty() {
            let paths = beside.keys().cloned().collect::<Vec<_>>();
            let beside = baseline.load_scopes(root, key, &paths)?;
            plan.order
                .extend(studio_order::stores_as_kept(&beside, &kept)?);
        }
        let keep_order = |took: &Took| {
            let order = (order.clone(), &kept);
            let placed = |path: &Path| in_rows.contains(path);
            studio_order::keep_order_pushed(&state, order, [current, previous], placed, took)
        };
        for (path, patch) in patches {
            let paths = patch.iter().map(|_| path.clone());
            plan.bulk_property_paths.extend(paths);
            plan.bulk_property_patches.extend(patch);
        }
        extend_replaced_service_references(
            (current, previous),
            &mut prepared_settings,
            &promoted_services,
            &mut plan,
        )?;
        log_reconcile_timing("incremental push plan", phase);
        if plan.is_empty() {
            keep_order(Took::PUSH)?;
            let baseline = record
                .baseline
                .as_mut()
                .context("Reconciliation baseline is missing")?;
            let mut changed_scopes = changed.iter().cloned().collect::<Vec<_>>();
            changed_scopes.sort();
            baseline.replace_scopes(root, key, &changed_scopes, synced_now)?;
            write_record(context, key, record)?;
            let accepted =
                accepted_editor_entries(root, synced, files, &ProjectSnapshot::default());
            return Ok(AppliedEditorChanges {
                accepted,
                summary: Map::from_iter([
                    ("ok".into(), json!(true)),
                    ("unchanged".into(), json!(true)),
                ]),
                ..AppliedEditorChanges::default()
            });
        }
        let phase = Instant::now();
        args.saved_fields = guard.and_then(|guard| {
            super::push_flow::collect_saved_field_differences(context, guard, &prepared_settings)
        });
        let saved_fields = args.saved_fields.clone();
        let mut prepared_documents = HashMap::with_capacity(prepared_settings.len());
        let mut previous_documents = Vec::with_capacity(prepared_settings.len());
        for (path, change) in prepared_settings {
            let service = settings_service_name(&path, &change.current, &change.previous)?;
            previous_documents.push(change.previous);
            prepared_documents.insert(service, Arc::new(change.current));
        }
        rayon::spawn(move || {
            for document in previous_documents {
                drop_settings_document(document);
            }
        });
        log_reconcile_timing("incremental settings release", phase);
        let phase = Instant::now();
        let services = services_for_snapshot_paths(context, &changed);
        let source = bound_context::source_dir(context)?;
        let folders = [root, Path::new(&context.source)];
        let lost = stores_lost(folders, &services, |store| baseline.holds(store));
        let supporting_scopes = supporting_settings_scopes(context, &changed)?;
        let mut supporting = capture_snapshot(root, &supporting_scopes)?;
        let lost = baseline.load_scopes(root, key, &lost)?.entries;
        let mut kept_stores = lost.keys().cloned().collect::<HashSet<_>>();
        supporting.entries.extend(lost);
        for path in left_out.iter().filter(|path| is_store_path(path)) {
            let sent = current.entries.get(path).cloned();
            (supporting.entries).extend(sent.map(|store| (path.clone(), store)));
            kept_stores.insert(path.clone());
        }
        let supporting_paths = supporting.entries.keys().cloned().collect::<HashSet<_>>();
        log_reconcile_timing("incremental supporting capture", phase);
        let phase = Instant::now();
        let requires_stage = super::push_flow::requires_temporary_stage(root)?;
        let stage = if requires_stage {
            ExportProjectStage::create_to_send(root, &source, &services)?
        } else {
            ExportProjectStage::create_for_comparison(root, &source, &[])?
        };
        log_reconcile_timing("incremental stage", phase);
        let phase = Instant::now();
        apply_snapshot_paths(&stage.project_root, &supporting_paths, &supporting)?;
        let sent = (changed.clone(), &*plan.changed_paths);
        let virtual_files =
            super::push_flow::stage_sent_paths(&stage, sent, current, requires_stage)?;
        log_reconcile_timing("incremental staged write", phase);
        let phase = Instant::now();
        let mut history =
            history::SyncHistory::begin_push(root, &source, synced, &changed, &mut args)?;
        let StagedPushResult {
            mut generated,
            mut summary,
            ..
        } = push_staged_project(
            context,
            &stage,
            bridge,
            StagedPushRequest {
                plan,
                studio: previous,
                prepared_documents,
                virtual_files,
                guard,
                args,
                expected_project: None,
                kept_stores: kept_stores.clone(),
                merged: None,
            },
        )?;
        keep_order(&Took::told(false, Some(&mut summary)))?;
        let left_there = {
            let sent = changed.iter().chain(generated.entries.keys());
            let sent = sent.collect::<BTreeSet<_>>().into_iter();
            LeftByPush::of(&summary, sent, previous, |path| {
                let held = (generated.entries.get(path)).or_else(|| current.entries.get(path));
                held.cloned()
            })
        };
        if sides.is_some() {
            // The files get what the push wrote to a store beside its edits.
            for (path, entry) in &mut generated.entries {
                let sent = [current, synced_now].map(|side| side.entries.get(path));
                if is_store_path(path) && sent[0] != sent[1] {
                    let of_files = edited_in_studio([sent[0], Some(&*entry), sent[1]])?;
                    *entry = of_files.context(ComparedInstead)?;
                }
            }
        }
        let mut written = generated.clone();
        write_beside(root, &left_out, [synced_now, files], &mut written)?;
        // The stores the push writes over stood beside the changed files.
        let mut left = supporting;
        left.entries
            .retain(|path, _| generated.entries.contains_key(path) && !kept_stores.contains(path));
        left.entries.extend(files.entries.clone());
        history.commit_push(&left, &written, &mut summary)?;
        crate::editor::sync::finish_committed_saved_fields(
            saved_fields.as_deref(),
            root,
            bridge,
            &mut summary,
        );
        unkept::settle(context, bridge, &mut summary, Vec::new())?;
        log_reconcile_timing("incremental Studio push", phase);
        let phase = Instant::now();
        drop(stage);
        log_reconcile_timing("incremental stage cleanup", phase);
        let phase = Instant::now();
        let pending = deferred_fields(&summary)?;
        let deferred = if pending.is_empty() {
            let baseline = record
                .baseline
                .as_mut()
                .context("Reconciliation baseline is missing")?;
            let mut changed_scopes = changed.iter().cloned().collect::<Vec<_>>();
            changed_scopes.sort();
            baseline.replace_scopes(root, key, &changed_scopes, synced_now)?;
            if !generated.entries.is_empty() {
                let generated_scopes = generated.entries.keys().cloned().collect::<Vec<_>>();
                baseline.replace_scopes(root, key, &generated_scopes, &generated)?;
            }
            let unproven = made_unproven(context, &summary, (&changed, current));
            let sent = (&changed, &unproven);
            let pair = (context, bridge, key);
            unkept::after_live_push(pair, (previous, current), sent, &mut summary);
            Vec::new()
        } else {
            // No clean restart continues from the last sync before Studio
            // was read back: it lacks what the push committed.
            record.studio_checkpoint = None;
            write_record(context, key, record)?;
            let mut sent = synced_now.clone();
            sent.entries.extend(generated.entries.clone());
            let pushed = (changed.iter().chain(generated.entries.keys()))
                .cloned()
                .collect::<HashSet<_>>();
            record_deferred_push(
                context,
                bridge,
                (key, record),
                &pushed,
                (synced, &sent),
                (&mut summary, &pending),
            )?
        };
        log_reconcile_timing("incremental baseline update", phase);
        let mut accepted = accepted_editor_entries(root, synced, files, &written);
        for path in &deferred {
            accepted.remove(root.join(path));
        }
        let phase = Instant::now();
        if pending.is_empty() {
            record.studio_checkpoint = current_studio_checkpoint(context, bridge);
            write_record(context, key, record)?;
        }
        log_reconcile_timing("incremental record write", phase);
        let left = left_there.filter(|_| pending.is_empty()).map(|mut left| {
            left.synced.clone_from(synced_now);
            left.synced.entries.extend(generated.entries);
            left
        });
        Ok(AppliedEditorChanges {
            accepted,
            summary,
            deferred,
            left,
        })
    }

    pub(crate) fn claim_target(&self, identity: &PairIdentity) -> Option<String> {
        let mut owners = self.owners.lock_recover();
        let target = identity.target_key();
        let pair = identity.pair_key();
        match owners.by_target.get(&target) {
            Some((owner_pair, _)) if owner_pair == &pair => None,
            Some((_, owner_project)) => Some(owner_project.clone()),
            None => {
                owners
                    .by_target
                    .insert(target.clone(), (pair.clone(), identity.project.clone()));
                owners.target_by_pair.insert(pair, target);
                None
            }
        }
    }

    pub(crate) fn release_target(&self, pair: &str) {
        let mut owners = self.owners.lock_recover();
        let Some(target) = owners.target_by_pair.remove(pair) else {
            return;
        };
        if owners
            .by_target
            .get(&target)
            .is_some_and(|(owner_pair, _)| owner_pair == pair)
        {
            owners.by_target.remove(&target);
        }
    }
}

// Files edited while a reconcile ran differ from the state it synchronized.
// Returns those paths and the project as it is now.
fn unsynced_project_paths(
    context: &BoundContext,
    publish_paths: &[PathBuf],
    synchronized: &ProjectSnapshot,
) -> Result<(Vec<PathBuf>, ProjectSnapshot)> {
    let current = capture_snapshot(Path::new(&context.root), publish_paths)?;
    let mut paths =
        super::replacement::snapshot_differences_prepared(synchronized, &current, None, true)?
            .into_iter()
            .collect::<Vec<_>>();
    paths.sort();
    if !paths.is_empty() {
        log_global(
            5,
            format_args!(
                "[renium] reconcile kept pending edits made during it: {}",
                paths
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        );
    }
    Ok((paths, current))
}

// The files hold what the readback published for Studio's paths, which can
// differ from the merge by properties the engine recomputes.
fn overlay_snapshot_paths(
    target: &mut ProjectSnapshot,
    source: &ProjectSnapshot,
    paths: &HashSet<PathBuf>,
) {
    for path in paths {
        match source.entries.get(path) {
            Some(entry) => {
                target.entries.insert(path.clone(), entry.clone());
            }
            None => {
                target.entries.remove(path);
            }
        }
    }
}

// The project as it is now, except that files edited during the reconcile
// keep the content it synchronized, so Live Sync still pushes those edits.
fn synchronized_baseline(
    context: &BoundContext,
    publish_paths: &[PathBuf],
    synchronized: &ProjectSnapshot,
) -> Result<(ProjectSnapshot, (Vec<PathBuf>, ProjectSnapshot))> {
    let (unsynced, mut baseline) = unsynced_project_paths(context, publish_paths, synchronized)?;
    let mut files = ProjectSnapshot::default();
    for path in &unsynced {
        let held = match synchronized.entries.get(path) {
            Some(entry) => baseline.entries.insert(path.clone(), entry.clone()),
            None => baseline.entries.remove(path),
        };
        files
            .entries
            .extend(held.map(|entry| (path.clone(), entry)));
    }
    Ok((baseline, (unsynced, files)))
}

fn record_pushed_baseline(
    context: &BoundContext,
    key: &str,
    record: &mut PairRecord,
    pushed: &HashSet<PathBuf>,
    editor: &ProjectSnapshot,
) -> Result<()> {
    let Some(baseline) = record.baseline.as_mut() else {
        return Ok(());
    };
    if pushed.is_empty() {
        return Ok(());
    }
    let scopes = pushed.iter().cloned().collect::<Vec<_>>();
    let pushed_scopes = ScopeSet::new(&scopes);
    let pushed_content = ProjectSnapshot {
        entries: editor
            .entries
            .iter()
            .filter(|(path, _)| pushed_scopes.contains(path))
            .map(|(path, entry)| (path.clone(), entry.clone()))
            .collect(),
    };
    baseline.replace_scopes(Path::new(&context.root), key, &scopes, &pushed_content)?;
    write_record(context, key, record)
}

struct IncrementalPushInputs {
    previous: ProjectSnapshot,
    current: ProjectSnapshot,
    prepared: HashMap<PathBuf, PreparedEditorSettingsChange>,
    changed: HashSet<PathBuf>,
    /// The files as they are, where `current` holds more (`with_kept_scripts`)
    /// or less of their edits (`LeftOut`).
    files: Option<ProjectSnapshot>,
    /// Where `filters` keep some of those edits out of the push.
    left_out: HashSet<PathBuf>,
}

/// What a push of the files' edits since the last sync goes by. One `beside`
/// what Studio holds of its own prepares the stores with new values alone by
/// that: such an edit takes no script from its store.
fn incremental_push_inputs(
    context: &BoundContext,
    baseline: &StoredSnapshot,
    key: &str,
    scopes: &[PathBuf],
    (by_changed, beside): (bool, bool),
) -> Result<IncrementalPushInputs> {
    let root = Path::new(&context.root);
    let phase = Instant::now();
    let mut previous = baseline.load_scopes(root, key, scopes)?;
    // A pull notes every file, also an `init` that was no script then.
    let was_script = |path: &Path| {
        let (files, own) = init_files(&root.join(path));
        let mut before = files[..own].iter();
        !before.any(|file| (file.strip_prefix(root)).is_ok_and(|file| baseline.holds(file)))
    };
    previous.entries.retain(|path, _| was_script(path));
    log_reconcile_timing("incremental baseline load", phase);
    let phase = Instant::now();
    let current = capture_snapshot(root, scopes)?;
    let mut current = seen_whole(root, scopes, previous.entries.keys(), current)?;
    log_reconcile_timing("incremental project capture", phase);
    let phase = Instant::now();
    let prepare = |current: &ProjectSnapshot| {
        let mut previous = std::borrow::Cow::Borrowed(&previous);
        for (path, now) in current.entries.iter().filter(|_| beside) {
            if let (Some(SnapshotEntry::File(was)), SnapshotEntry::File(bytes)) =
                (previous.entries.get(path), now)
                && is_store_path(path)
                && same_structure_frame(was, bytes)
            {
                (previous.to_mut().entries).insert(path.clone(), now.clone());
            }
        }
        prepare_editor_settings_changes_from(&previous, current, scopes, by_changed)
    };
    let mut prepared = prepare(&current)?;
    let seen = ScopeSet::new(scopes);
    let unseen = std::cell::RefCell::new(Vec::new());
    let has_file = |path: &Path| {
        if !seen.contains(path) {
            unseen.borrow_mut().push(path.to_path_buf());
        }
        current.entries.contains_key(path)
    };
    let whole = super::kept_scripts::with_kept_scripts(&current, &prepared, &has_file)?;
    let mut unseen = unseen.into_inner();
    if !unseen.is_empty() {
        // A script the stores lost goes or stays as its file does, in Studio
        // and in what the push remembers.
        unseen.extend_from_slice(scopes);
        return incremental_push_inputs(context, baseline, key, &unseen, (by_changed, beside));
    }
    let mut files = None;
    if let Some(whole) = whole {
        let whole_on_disk = super::kept_scripts::give_back(root, &current, &whole)?;
        let held = std::mem::replace(&mut current, whole);
        files = (!whole_on_disk).then_some(held);
        prepared = prepare(&current)?;
    }
    log_reconcile_timing("incremental settings preparation", phase);
    let changed_to = |current: &ProjectSnapshot| {
        (previous.entries.beside(&current.entries))
            .filter(|(path, [was, now])| !entries_equivalent(path, *was, *now))
            .map(|(path, _)| path.clone())
            .collect::<HashSet<_>>()
    };
    let mut changed = changed_to(&current);
    let mut left_out = HashSet::new();
    if !changed.is_empty() && keeps_instances_out(root)? {
        // The stores tell what a script is and stands in.
        let services = services_for_snapshot_paths(context, &changed);
        let stores = baseline.file_digests(|path| {
            let target = store_target(path).filter(|_| is_store_path(path));
            target.is_some_and(|it| it.first().is_some_and(|name| services.contains(name)))
        });
        let stores = stores.map(|(path, _)| path);
        let mut more = stores
            .filter(|path| !seen.contains(path))
            .collect::<Vec<_>>();
        if !more.is_empty() {
            more.extend_from_slice(scopes);
            return incremental_push_inputs(context, baseline, key, &more, (by_changed, beside));
        }
        if let Some(left) = LeftOut::of(context, [&previous, &current], &changed)? {
            let held = std::mem::replace(&mut current, left.both);
            files.get_or_insert(held);
            left_out = left.paths;
            prepared = prepare(&current)?;
            changed = changed_to(&current);
        }
    }
    Ok(IncrementalPushInputs {
        previous,
        current,
        prepared,
        changed,
        files,
        left_out,
    })
}

/// Verify only guards the first comparison; once it is clean the session
/// writes like any other.
fn continue_clean_verify(setup: &mut PairSetup, record: &mut PairRecord) {
    if setup.mode == PairMode::Verify {
        setup.mode = PairMode::Reconcile;
        setup.error = None;
    }
    record.mode = setup.mode;
}

/// A changed project or experience manifest (a shared link applied, a place
/// alias added) forces a full comparison but keeps the baseline: the files
/// the configuration change wrote are one-sided edits against it, whereas a
/// comparison without a baseline reports every such value as a conflict
/// between both sides. The Studio checkpoint goes so no service is skipped.
pub(crate) fn note_configuration_change(record: &mut PairRecord) {
    record.studio_checkpoint = None;
    record.clear_review();
    record.resolution_required = false;
}

/// A verify request on a pair whose record already continues in reconcile,
/// with nothing that calls for a new comparison, keeps reconcile: the pair
/// was verified when its session started, and a `lon` re-run or a daemon
/// restart must not turn a running session read-only without a comparison.
/// Forced verify (unproven local file, foreign owner) stays verify.
pub(crate) fn continued_pair_mode(
    requested: PairMode,
    recorded: Option<PairMode>,
    requires_reconcile: bool,
    forced_verify: bool,
) -> PairMode {
    if requested == PairMode::Verify
        && recorded == Some(PairMode::Reconcile)
        && !requires_reconcile
        && !forced_verify
    {
        PairMode::Reconcile
    } else {
        requested
    }
}

/// A session that starts in verify mode continues as reconcile when the first
/// comparison finds nothing; otherwise it records the differing paths, holds
/// pushes and pulls, and reports them.
fn verify_mode_holds(
    context: &BoundContext,
    setup: &mut PairSetup,
    record: &mut PairRecord,
    changes: &MergeChanges,
) -> Result<bool> {
    if setup.mode != PairMode::Verify {
        return Ok(false);
    }
    if changes.studio.is_empty() && changes.editor.is_empty() {
        continue_clean_verify(setup, record);
        return Ok(false);
    }
    record.differences = verify_difference_lines(&changes.studio, &changes.editor);
    record.conflicts = Arc::default();
    record.resolution_required = false;
    setup.error = Some(format!("Sync needs review: {VERIFY_DIFFERENCE_HEADING}"));
    setup.differences = record.differences.clone();
    setup.conflicts = Arc::default();
    record.note_setup(setup);
    write_record(context, &setup.key, record)?;
    setup.resolution_required = false;
    Ok(true)
}

/// Verify mode records what reconcile would do, path by path, so
/// `lst --details` can show it: `push:` paths differ on the project side,
/// `pull:` paths differ on the Studio side.
pub(crate) fn verify_difference_lines(
    push: &HashSet<PathBuf>,
    pull: &HashSet<PathBuf>,
) -> Vec<String> {
    const LIMIT: usize = 60;
    let mut lines = vec![VERIFY_DIFFERENCE_HEADING.to_string()];
    let mut entries = push
        .iter()
        .map(|path| format!("push: {}", path.display()))
        .chain(pull.iter().map(|path| format!("pull: {}", path.display())))
        .collect::<Vec<_>>();
    entries.sort();
    let total = entries.len();
    lines.extend(entries.into_iter().take(LIMIT));
    if total > LIMIT {
        lines.push(format!("{} more paths", total - LIMIT));
    }
    lines
}

/// A comparison that meets no conflict at all has nothing a decision could
/// name: the decisions are stale, and nothing is applied.
fn refuse_unmatched_decisions(decisions: &BTreeMap<String, ConflictSide>) -> Result<()> {
    if decisions.is_empty() {
        return Ok(());
    }
    let ids = decisions.keys().map(String::as_str).collect::<Vec<_>>();
    bail!("{}; nothing was applied", unknown_decisions_message(&ids))
}

/// How this comparison settles conflicts: the decisions by id it was given,
/// and the preference of this run, else the pair's.
fn comparison_decisions(setup: &PairSetup, record: &PairRecord) -> ConflictDecisions {
    ConflictDecisions {
        preference: setup
            .resolution_preference
            .unwrap_or(record.conflict_preference),
        by_id: setup.decisions.clone(),
    }
}

/// Compares the captured sides of a pair: the files first, then Studio,
/// with what differs between them. Decisions that name nothing this
/// comparison meets are refused before anything is applied; otherwise the
/// sides merge by the decisions. `baseline` loads the last sync when the
/// sides differ.
fn compare_sides(
    setup: &PairSetup,
    record: &PairRecord,
    (source, sides): (&Path, [&ProjectSnapshot; 2]),
    side_differences: &HashSet<PathBuf>,
    baseline: impl FnOnce() -> Result<Option<ProjectSnapshot>>,
) -> Result<Comparison> {
    let [editor, studio] = sides;
    let refused = |error: anyhow::Error| Comparison::Refused {
        message: error.to_string(),
        open: Vec::new(),
    };
    if side_differences.is_empty() {
        if let Err(error) = refuse_unmatched_decisions(&setup.decisions) {
            return Ok(refused(error));
        }
        return Ok(Comparison::Same);
    }
    let mut baseline = baseline()?;
    let had = |path: &Path| (baseline.iter()).any(|last| last.entries.contains_key(path));
    let given = with_stores_never_had(
        source,
        &had,
        (editor, studio),
        (side_differences, &[]),
        &|_| true,
    )?;
    let (given, stores) = given.unzip();
    let (editor, stores) = (given.as_ref().unwrap_or(editor), stores.unwrap_or_default());
    if let Some(last) = &mut baseline {
        let held = stores.iter();
        let held = held.map(|store| (store.clone(), studio.entries[store].clone()));
        last.entries.extend(held);
    }
    let decisions = comparison_decisions(setup, record);
    log_global(
        5,
        format_args!(
            "[renium] reconcile merge input: baseline={} preference={:?} resolution={:?} decisions={}",
            baseline.is_some(),
            decisions.preference,
            setup.resolution_preference,
            decisions.by_id.len()
        ),
    );
    let preference = decisions.preference;
    let error = match merge_snapshots_with_changes(
        baseline.as_ref(),
        editor,
        studio,
        decisions,
        Some(side_differences),
    ) {
        Ok((merged, conflicts, mut changes)) => {
            changes.editor.extend(stores);
            return Ok(Comparison::Merged {
                merged,
                conflicts,
                changes: Box::new(changes),
            });
        }
        Err(error) => error,
    };
    let Some(refusal) = error.downcast_ref::<RefusedDecisions>() else {
        return Err(error);
    };
    let (_, open, _) = merge_snapshots_with_changes(
        baseline.as_ref(),
        editor,
        studio,
        preference,
        Some(side_differences),
    )?;
    Ok(Comparison::Refused {
        message: refusal_message(refusal, &record.conflicts, &open),
        open,
    })
}

/// Why decisions were refused. A decision for a listed conflict whose
/// values changed since names it, with the id and record it has now; one
/// for a listed conflict nothing matches any more says so. Those still open as
/// they were listed could not be applied together.
fn refusal_message(refusal: &RefusedDecisions, listed: &[Conflict], open: &[Conflict]) -> String {
    let mut parts = refusal.reasons.clone();
    let (mut unknown, mut apart) = (Vec::new(), Vec::new());
    for id in &refusal.unknown {
        let Some(before) = listed.iter().find(|conflict| conflict.id == *id) else {
            unknown.push(id.as_str());
            continue;
        };
        let now = open
            .iter()
            .filter(|conflict| conflict.same_subject(before))
            .max_by_key(|conflict| {
                conflict
                    .detail
                    .chars()
                    .zip(before.detail.chars())
                    .take_while(|(now, then)| now == then)
                    .count()
            });
        parts.push(match now {
            Some(now) if now.id == *id => {
                apart.push(format!("{id} {}", now.detail));
                continue;
            }
            Some(now) => format!(
                "Conflict {id} changed since it was listed; it is {} now: {}",
                now.id, now.detail
            ),
            None => format!("Conflict {id} is no longer open: {}", before.detail),
        });
    }
    if !apart.is_empty() {
        parts.push(format!(
            "These decisions cannot be applied together, decide another side for one of them: {}",
            apart.join("; ")
        ));
    }
    if !unknown.is_empty() {
        parts.push(unknown_decisions_message(&unknown));
    }
    format!("{}; nothing was applied", parts.join("; "))
}

/// Keeps both sides as they are after refusing decisions: the conflicts
/// open now are recorded and listed, and the refusal is the error.
fn hold_refused(
    context: &BoundContext,
    setup: &mut PairSetup,
    record: &mut PairRecord,
    studio_state: &Value,
    message: String,
    open: Vec<Conflict>,
) -> Result<()> {
    if open.is_empty() {
        setup.mode = PairMode::Verify;
        setup.resolution_required = false;
        setup.conflicts = Arc::default();
        setup.differences.clear();
    } else {
        hold_for_conflicts(context, setup, record, studio_state, open)?;
    }
    setup.error = Some(message);
    Ok(())
}

/// Keeps both sides as they are and records the open conflicts, with the
/// evidence about each, for the caller to decide.
fn hold_for_conflicts(
    context: &BoundContext,
    setup: &mut PairSetup,
    record: &mut PairRecord,
    studio_state: &Value,
    mut conflicts: Vec<Conflict>,
) -> Result<()> {
    attach_conflict_evidence(context, record, studio_state, &mut conflicts);
    record.conflicts = Arc::new(conflicts);
    record.differences.clear();
    record.resolution_required = setup.resolution_preference.is_none()
        && record.conflict_preference == ConflictPreference::None;
    record.note_setup(setup);
    write_record(context, &setup.key, record)?;
    setup.mode = PairMode::Verify;
    setup.resolution_required = record.resolution_required;
    setup.error = Some(conflict_message(&record.conflicts));
    setup.conflicts = record.conflicts.clone();
    setup.differences.clear();
    Ok(())
}

/// Adds what the disk and Studio's change tracker say about each conflict:
/// when its file was last written, and, for a store, whether Studio's
/// service changed since the last sync, when the tracker can tell.
fn attach_conflict_evidence(
    context: &BoundContext,
    record: &PairRecord,
    studio_state: &Value,
    conflicts: &mut [Conflict],
) {
    let root = Path::new(&context.root);
    let changed_services = record
        .studio_checkpoint
        .as_ref()
        .and_then(|checkpoint| checkpoint.changed_services(context, studio_state));
    let evidence_of = |path: &str| {
        let relative = PathBuf::from(path);
        let modified = fs::metadata(root.join(&relative)).and_then(|meta| meta.modified());
        let is_store = relative
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(is_service_settings_file_name);
        let studio_changed = changed_services
            .as_ref()
            .filter(|_| is_store)
            .and_then(|changed| {
                match services_for_snapshot_paths(context, &HashSet::from([relative])).as_slice() {
                    [service] => Some(changed.contains(service)),
                    _ => None,
                }
            });
        (
            modified.ok().map(crate::app::report::utc_stamp),
            studio_changed,
        )
    };
    let mut evidence = HashMap::new();
    for conflict in conflicts {
        if conflict.path.is_empty() {
            continue;
        }
        let (files_changed_at, studio_changed) = evidence
            .entry(conflict.path.clone())
            .or_insert_with_key(|path| evidence_of(path));
        conflict.files_changed_at.clone_from(files_changed_at);
        conflict.studio_changed = *studio_changed;
    }
}

/// Pairs each changed Studio settings document, as the merge aligned it, with
/// the merged document the push must produce. Studio locates the instances a
/// push replaces by the paths they had in its own tree, so those paths have
/// to come from the same pairing that decided which instances changed; a
/// second, independent alignment paired identical same-named siblings across
/// parents and handed Studio colliding previous locations.
fn prepared_studio_settings_changes(
    merged: &ProjectSnapshot,
    changes: &mut MergeChanges,
    read: StoresRead,
) -> Result<HashMap<PathBuf, PreparedEditorSettingsChange>> {
    std::mem::take(&mut changes.aligned_studio)
        .into_iter()
        .filter(|(path, _)| changes.studio.contains(path))
        .map(|(path, mut previous)| {
            let merged = merged.entries.get(&path);
            let current = match read {
                StoresRead::ChangedOfBoth => super::unlike_rows::merged_beside(&previous, merged)?,
                _ => settings_document(merged)?,
            };
            align_equivalent_values(&current, &mut previous);
            Ok((path, PreparedEditorSettingsChange { previous, current }))
        })
        .collect()
}

#[cfg(test)]
mod decision_tests {
    use super::*;

    #[test]
    fn a_clean_first_comparison_has_the_session_write_from_then_on() {
        let (mut setup, mut record) = (setup(&[], None), record(Vec::new(), None));
        setup.mode = PairMode::Verify;
        record.mode = PairMode::Verify;
        setup.error = Some("differs".into());
        continue_clean_verify(&mut setup, &mut record);
        assert!(setup.mode == PairMode::Reconcile && record.mode == PairMode::Reconcile);
        assert_eq!(setup.error, None);
    }

    #[test]
    fn what_a_first_comparison_finds_is_listed_in_order() {
        let set = |names: &[&str]| names.iter().map(PathBuf::from).collect::<HashSet<_>>();
        let names = (0..70).map(|at| format!("{at:02}")).collect::<Vec<_>>();
        let many = names.iter().map(String::as_str).collect::<Vec<_>>();
        let lines = verify_difference_lines(&set(&many), &set(&["b", "a"]));
        let mut expected = vec![
            VERIFY_DIFFERENCE_HEADING.to_string(),
            "pull: a".into(),
            "pull: b".into(),
        ];
        expected.extend(names[..58].iter().map(|name| format!("push: {name}")));
        expected.push("12 more paths".into());
        assert_eq!(lines, expected);
    }

    #[test]
    fn a_refused_decision_says_what_became_of_its_conflict() {
        let conflict = |id: &str, field: &str, detail: &str| -> Conflict {
            let conflict = json!({
                "id": id, "kind": "property", "path": "instances/Workspace.renium",
                "instance": { "id": "door", "path": "Workspace.Door" },
                "field": field, "detail": detail,
            });
            serde_json::from_value(conflict).unwrap()
        };
        let listed = [
            conflict("aa", "Size", "Size of Door: 1 or 2"),
            conflict("bb", "Color", "Color of Door"),
            conflict("cc", "Name", "Name of Door"),
        ];
        let open = [
            conflict("dd", "Size", "Size of Door: 1 or 3"),
            conflict("cc", "Name", "Name of Door"),
        ];
        let refusal = RefusedDecisions {
            reasons: vec!["ee cannot be decided".into()],
            unknown: ["aa", "bb", "cc", "ff"].map(str::to_string).into(),
            open: Vec::new(),
        };
        let unknown = unknown_decisions_message(&["ff"]);
        assert_eq!(
            refusal_message(&refusal, &listed, &open),
            format!(
                "ee cannot be decided; Conflict aa changed since it was listed; it is dd now: Size of Door: 1 or 3; \
                 Conflict bb is no longer open: Color of Door; \
                 These decisions cannot be applied together, decide another side for one of them: cc Name of Door; \
                 {unknown}; nothing was applied"
            )
        );
    }

    fn setup(
        decisions: &[(&str, ConflictSide)],
        resolution: Option<ConflictPreference>,
    ) -> PairSetup {
        PairSetup {
            key: "pair".into(),
            identity: PairIdentity {
                experience: String::new(),
                project: String::new(),
                fingerprint: String::new(),
                game_id: None,
                place_id: None,
                local_file: None,
            },
            mode: PairMode::Reconcile,
            resolution_preference: resolution,
            decisions: decisions
                .iter()
                .map(|(id, side)| ((*id).to_string(), *side))
                .collect(),
            resolution_required: false,
            error: None,
            conflicts: Arc::default(),
            differences: Vec::new(),
            requires_reconcile: true,
            runtime_id: Some("runtime".into()),
            unsynced_paths: Vec::new(),
            note: None,
            moot_decisions: Vec::new(),
            unheld: Vec::new(),
            synced: None,
        }
    }

    fn record(
        conflicts: impl Into<Arc<Vec<Conflict>>>,
        checkpoint: Option<StudioCheckpoint>,
    ) -> PairRecord {
        PairRecord {
            version: RECORD_VERSION,
            identity: setup(&[], None).identity,
            mode: PairMode::Reconcile,
            conflict_preference: ConflictPreference::Editor,
            runtime_settings: Map::new(),
            baseline: None,
            head: None,
            conflicts: conflicts.into(),
            resolution_required: false,
            last_runtime_id: None,
            local_file_stamp: None,
            local_file_digest: None,
            studio_checkpoint: checkpoint,
            differences: Vec::new(),
            studio_differs: false,
        }
    }

    #[test]
    fn held_conflicts_carry_the_evidence_of_the_disk_and_the_change_tracker() {
        let root = crate::tests::support::temp_dir("held-conflicts");
        fs::create_dir_all(root.join("src/ReplicatedStorage")).unwrap();
        fs::write(root.join("src/ReplicatedStorage/A.luau"), b"return 1").unwrap();
        let context = BoundContext {
            id: 1,
            initialized: true,
            project: root
                .join("renium.project.jsonc")
                .to_string_lossy()
                .into_owned(),
            root: root.to_string_lossy().into_owned(),
            experience: String::new(),
            source: root.join("src").to_string_lossy().into_owned(),
            resource_lease: None,
            place_id: None,
            game_id: None,
            selector: String::new(),
            runtime_id: Some("runtime".into()),
            plugin_build: None,
            fingerprint: String::new(),
        };
        let services = sync_services();
        let generations = |changed: &str| {
            services
                .iter()
                .map(|service| {
                    (
                        service.clone(),
                        json!(if service == changed { 2 } else { 1 }),
                    )
                })
                .collect::<Map<_, _>>()
        };
        let checkpoint = StudioCheckpoint {
            runtime_id: "runtime".into(),
            change_tracker_version: 1,
            seq: 1,
            service_generations: services
                .iter()
                .map(|service| (service.clone(), 1))
                .collect(),
        };
        let state = json!({
            "tracking": true,
            "trackedServices": services.len(),
            "runtimeId": "runtime",
            "changeTrackerVersion": 1,
            "seq": 2,
            "dirtyServices": [],
            "fullSyncServices": [],
            "checkpointGenerations": generations("ReplicatedStorage"),
        });
        let script = Conflict::new(
            ConflictKind::Script,
            Path::new("src/ReplicatedStorage/A.luau"),
            "src/ReplicatedStorage/A.luau changed on both sides".into(),
        );
        let store = |service: &str| {
            Conflict::new(
                ConflictKind::Property,
                &Path::new("src").join(service).join("store.renium"),
                format!("{service}/Door: property Transparency"),
            )
        };
        let mut setup = setup(&[], None);
        let mut record = record(Vec::new(), Some(checkpoint));
        hold_for_conflicts(
            &context,
            &mut setup,
            &mut record,
            &state,
            vec![script, store("ReplicatedStorage"), store("Workspace")],
        )
        .unwrap();
        let written = load_record(&context, "pair").unwrap().unwrap();
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(setup.mode, PairMode::Verify);
        assert!(
            setup
                .error
                .as_deref()
                .unwrap()
                .starts_with("Sync needs review: ")
        );
        assert_eq!(written.conflicts.len(), 3);
        let [script, replicated, workspace] = written.conflicts.as_slice() else {
            unreachable!()
        };
        let stamp = script.files_changed_at.as_deref().unwrap();
        assert!(stamp.len() == 20 && stamp.ends_with('Z'), "{stamp}");
        assert_eq!(script.studio_changed, None, "a script file is not a store");
        assert_eq!(replicated.studio_changed, Some(true));
        assert_eq!(workspace.studio_changed, Some(false));
        assert_eq!(replicated.files_changed_at, None, "no store file on disk");
    }

    #[test]
    fn a_decision_with_nothing_open_is_refused_before_a_session_is_touched() {
        let root = crate::tests::support::temp_dir("prepare-decisions");
        let context = BoundContext {
            id: 1,
            initialized: true,
            project: root
                .join("renium.project.jsonc")
                .to_string_lossy()
                .into_owned(),
            root: root.to_string_lossy().into_owned(),
            experience: String::new(),
            source: root.join("src").to_string_lossy().into_owned(),
            resource_lease: None,
            place_id: Some(2),
            game_id: Some(1),
            selector: String::new(),
            runtime_id: Some("runtime".into()),
            plugin_build: None,
            fingerprint: String::new(),
        };
        let identity = PairIdentity {
            game_id: Some(1),
            place_id: Some(2),
            ..setup(&[], None).identity
        };
        let configuration = |decisions: &[(&str, ConflictSide)]| PairConfiguration {
            mode: PairMode::Reconcile,
            conflict_preference: ConflictPreference::None,
            resolution_preference: None,
            decisions: setup(decisions, None).decisions,
            runtime_settings: Map::new(),
        };
        let coordinator = Coordinator::default();
        let decided = configuration(&[("0a1b2c3d", ConflictSide::Studio)]);
        let refused =
            Coordinator::refuse_stale_decisions(&context, &identity.pair_key(), &decided.decisions);
        let prepare = |configuration| {
            coordinator
                .prepare_pair(&context, identity.clone(), configuration)
                .unwrap()
        };
        let first = prepare(configuration(&[]));
        let compared = prepare(decided);
        fs::remove_dir_all(&root).unwrap();
        let error = refused.unwrap_err().to_string();
        assert!(error.contains("0a1b2c3d"), "{error}");
        assert!(first.decisions.is_empty());
        assert!(compared.requires_reconcile && compared.decisions.len() == 1);
    }

    #[test]
    fn decisions_are_refused_where_the_sides_match() {
        let [base, files, _] = door(0.2);
        let same = [base, files.clone(), files];
        let record = undecided_record(Vec::new());
        let decided = setup(&[("0a1b2c3d", ConflictSide::Studio)], None);
        assert!(matches!(
            compare(&setup(&[], None), &record, &same),
            Comparison::Same
        ));
        let Comparison::Refused { message, open } = compare(&decided, &record, &same) else {
            panic!("a decision with nothing to decide was taken");
        };
        assert!(
            message.contains("0a1b2c3d") && message.ends_with("nothing was applied"),
            "{message}"
        );
        assert!(open.is_empty());
    }

    const STORE: &str = "instances/Workspace.renium";

    fn compare(
        setup: &PairSetup,
        record: &PairRecord,
        [base, files, studio]: &[ProjectSnapshot; 3],
    ) -> Comparison {
        let differences = snapshot_differences(files, studio).unwrap();
        let sides = (Path::new("src"), [files, studio]);
        compare_sides(setup, record, sides, &differences, || {
            Ok(Some(base.clone()))
        })
        .unwrap()
    }

    /// The last sync, the files and Studio of a Door whose Transparency was
    /// 0, the files set to 0.5 and Studio to `studio`.
    fn door(studio: f64) -> [ProjectSnapshot; 3] {
        [0.0, 0.5, studio].map(|transparency| {
            let root = SettingsBytecodeInstance::new(
                "ws".into(),
                "Workspace".into(),
                "Workspace".into(),
                None,
            );
            let mut door =
                SettingsBytecodeInstance::new("door".into(), "Door".into(), "Part".into(), Some(0));
            door.properties
                .insert("Transparency".into(), json!(transparency));
            let bytes = encode_settings_bytecode(&SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances: vec![root, door],
            })
            .unwrap();
            ProjectSnapshot {
                entries: PathMap::from([(PathBuf::from(STORE), SnapshotEntry::file(bytes))]),
            }
        })
    }

    fn undecided_record(conflicts: Vec<Conflict>) -> PairRecord {
        let mut record = record(conflicts, None);
        record.conflict_preference = ConflictPreference::None;
        record
    }
}

#[cfg(test)]
mod pushed_alone_tests {
    use super::*;

    #[test]
    fn files_moved_and_studio_moved_preserves_script_store_and_linked_file_edits() -> Result<()> {
        let root = crate::tests::support::temp_dir("reconcile-moved-with-edits");
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = fs::remove_dir_all(&root);
        });
        let ws_dir = root.join("src/Workspace");
        let rs_dir = root.join("src/ReplicatedStorage");
        fs::create_dir_all(&ws_dir)?;
        fs::create_dir_all(&rs_dir)?;
        fs::write(
            root.join("renium-link.json"),
            br#"{"version":1,"links":[],"broken":[]}"#,
        )?;

        let make_store = |service: &str, prop_val: f64| -> Result<Vec<u8>> {
            let mut part = SettingsBytecodeInstance::new(
                format!("{service}-part"),
                "Probe".into(),
                "Part".into(),
                Some(0),
            );
            part.properties
                .insert("Transparency".into(), json!(prop_val));
            let doc = SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances: vec![
                    SettingsBytecodeInstance::new(
                        format!("{service}-root"),
                        service.into(),
                        service.into(),
                        None,
                    ),
                    part,
                ],
            };
            encode_settings_bytecode(&doc)
        };

        let ws_store_rel =
            PathBuf::from("src/Workspace").join(crate::system::files::SERVICE_SETTINGS_FILE_NAME);
        let rs_store_rel = PathBuf::from("src/ReplicatedStorage")
            .join(crate::system::files::SERVICE_SETTINGS_FILE_NAME);
        let ws_script_rel = PathBuf::from("src/Workspace/Script.luau");
        let rs_linked_rel = PathBuf::from("src/ReplicatedStorage/Linked.luau");

        fs::write(root.join(&ws_store_rel), make_store("Workspace", 0.25)?)?;
        fs::write(
            root.join(&rs_store_rel),
            make_store("ReplicatedStorage", 0.1)?,
        )?;
        fs::write(root.join(&ws_script_rel), "return 'v1'\n")?;
        fs::write(root.join(&rs_linked_rel), "return 'linked-v1'\n")?;

        let services = vec!["Workspace".to_string(), "ReplicatedStorage".to_string()];
        let stage = ExportProjectStage::create_selective_background(
            &root,
            Path::new("src"),
            &services,
            &["ReplicatedStorage".to_string()],
            None,
        )?;
        stage.wait_for_copy()?;
        let baseline = capture_snapshot(&root, stage.publish_paths())?;
        let stored_baseline = StoredSnapshot::write(&root, "pair", &baseline)?;

        fs::write(root.join(&ws_script_rel), "return 'v2'\n")?;
        fs::write(root.join(&ws_store_rel), make_store("Workspace", 0.75)?)?;
        fs::write(root.join(&rs_linked_rel), "return 'linked-v2'\n")?;
        let editor = capture_snapshot(&root, stage.publish_paths())?;

        let (bridge, _) = BridgeServer::listen_with_initial_wait("127.0.0.1", &[0], 0.0, false)?;
        let entry = VerifiedFullPush {
            connections: Vec::new(),
            input: json!({}),
            project: baseline.clone(),
            paths: stage.publish_paths().to_vec(),
            proof: json!(1),
            expires: Instant::now() + BASELINE_IDLE,
            sourcemap: Some(Box::default()),
            pulled: None,
            left: LeftAlone::default(),
            held_back: None,
            relay: None,
        };
        let held = HeldFiles {
            entry,
            stage,
            editor: editor.clone(),
            synced: false,
            sent: false,
        };
        let settled = held.settle(
            &bridge,
            ("rt-1", &json!({"pushProofMatches": false, "pushProofMismatch": "ReplicatedStorage changed"})),
            Some(Some(&stored_baseline)),
        );
        let HeldStart::Moved {
            synced,
            editor: settled_editor,
        } = settled
        else {
            panic!("both sides moving must yield HeldStart::Moved");
        };
        assert!(
            !synced,
            "files moved must not mark HeldStart::Moved as synced"
        );
        assert!(settled_editor.0 == editor);

        let selective_stage = ExportProjectStage::create_selective_background(
            &root,
            Path::new("src"),
            &services,
            &["ReplicatedStorage".to_string()],
            None,
        )?;
        selective_stage.wait_for_copy()?;
        assert!(
            selective_stage.project_root.join(&rs_linked_rel).exists(),
            "selective stage with renium-link.json must retain linked files in captured services"
        );
        let studio_rs_store = make_store("ReplicatedStorage", 0.9)?;
        fs::write(
            selective_stage.project_root.join(&rs_store_rel),
            &studio_rs_store,
        )?;
        let mut studio = baseline.clone();
        studio.entries.insert(
            rs_store_rel.clone(),
            SnapshotEntry::file(studio_rs_store.clone()),
        );

        let (merged, conflicts, _) = merge_snapshots_with_changes(
            Some(&baseline),
            &editor,
            &studio,
            ConflictPreference::None,
            None,
        )?;
        assert!(
            conflicts.is_empty(),
            "disjoint file and Studio edits must not conflict"
        );
        assert!(merged.entries.get(&ws_script_rel) == Some(&SnapshotEntry::file(b"return 'v2'\n")));
        assert!(
            merged.entries.get(&rs_linked_rel)
                == Some(&SnapshotEntry::file(b"return 'linked-v2'\n"))
        );
        assert!(merged.entries.get(&ws_store_rel) == editor.entries.get(&ws_store_rel));
        assert!(merged.entries.get(&rs_store_rel) == Some(&SnapshotEntry::file(studio_rs_store)));
        Ok(())
    }

    #[test]
    fn capture_changed_studio_services_with_store_only_stage_preserves_offline_edits() -> Result<()>
    {
        use crate::studio::bridge::routing_tests::{connect, edit_info, fixture};
        use tungstenite::{Message, WebSocket, protocol::Role};

        let root = crate::tests::support::temp_dir("reconcile-selective-store-only");
        let _cleanup = crate::system::files::OnDrop::new(|| {
            let _ = fs::remove_dir_all(&root);
        });
        let ws_dir = root.join("src/Workspace");
        let rs_dir = root.join("src/ReplicatedStorage");
        fs::create_dir_all(&ws_dir)?;
        fs::create_dir_all(&rs_dir)?;

        let make_store = |service: &str, prop_val: f64| -> Result<Vec<u8>> {
            let mut part = SettingsBytecodeInstance::new(
                format!("{service}-part"),
                "Probe".into(),
                "Part".into(),
                Some(0),
            );
            part.properties
                .insert("Transparency".into(), json!(prop_val));
            let doc = SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances: vec![
                    SettingsBytecodeInstance::new(
                        format!("{service}-root"),
                        service.into(),
                        service.into(),
                        None,
                    ),
                    part,
                ],
            };
            encode_settings_bytecode(&doc)
        };

        let ws_store_rel =
            PathBuf::from("src/Workspace").join(crate::system::files::SERVICE_SETTINGS_FILE_NAME);
        let rs_store_rel = PathBuf::from("src/ReplicatedStorage")
            .join(crate::system::files::SERVICE_SETTINGS_FILE_NAME);
        let ws_script_rel = PathBuf::from("src/Workspace/Offline.luau");
        let rs_script_rel = PathBuf::from("src/ReplicatedStorage/StudioScript.luau");

        fs::write(root.join(&ws_store_rel), make_store("Workspace", 0.25)?)?;
        fs::write(
            root.join(&rs_store_rel),
            make_store("ReplicatedStorage", 0.1)?,
        )?;
        fs::write(root.join(&ws_script_rel), "return 'v1'\n")?;
        fs::write(root.join(&rs_script_rel), "return 'rs-v1'\n")?;

        let all_services = sync_services();
        let baseline_stage = ExportProjectStage::create(&root, Path::new("src"), &all_services)?;
        let publish_paths = baseline_stage.publish_paths().to_vec();
        let baseline = capture_snapshot(&root, &publish_paths)?;
        drop(baseline_stage);

        fs::write(root.join(&ws_script_rel), "return 'v2'\n")?;
        fs::write(root.join(&ws_store_rel), make_store("Workspace", 0.75)?)?;
        let offline_editor = capture_snapshot(&root, &publish_paths)?;

        let generations: Map<String, Value> = all_services
            .iter()
            .map(|service| (service.clone(), json!(0)))
            .collect();
        let epoch_state = json!({
            "runtimeId": "rt-selective",
            "tracking": true,
            "trackedServices": all_services.len(),
            "changeTrackerVersion": 1,
            "seq": 3,
            "serviceGenerations": generations,
            "checkpointGenerations": generations,
            "dirtyServices": ["ReplicatedStorage"],
            "fullSyncServices": [],
        });

        let bridge = fixture();
        let stream = connect(&bridge, 0, edit_info("rt-selective", 20));
        let reply_state = epoch_state.clone();
        let plugin = std::thread::spawn(move || {
            let mut socket = WebSocket::from_raw_socket(stream, Role::Client, None);
            while let Ok(message) = socket.read() {
                let Message::Text(text) = message else {
                    if let Message::Ping(bytes) = message {
                        let _ = socket.send(Message::Pong(bytes));
                    }
                    continue;
                };
                let request: Value = serde_json::from_str(&text).unwrap();
                let result = match request["method"].as_str() {
                    Some("getStudioChangeState") => reply_state.clone(),
                    _ => json!({}),
                };
                let reply = json!({ "id": request["id"], "ok": true, "result": result });
                if socket
                    .send(Message::Text(reply.to_string().into()))
                    .is_err()
                {
                    break;
                }
            }
        });

        let context = BoundContext {
            id: 1,
            initialized: true,
            project: "selective-test".into(),
            root: root.to_string_lossy().into_owned(),
            experience: root.to_string_lossy().into_owned(),
            source: root.join("src").to_string_lossy().into_owned(),
            resource_lease: None,
            place_id: None,
            game_id: None,
            selector: String::new(),
            runtime_id: Some("rt-selective".into()),
            plugin_build: None,
            fingerprint: "fp-selective".into(),
        };
        let studio_rs_store = make_store("ReplicatedStorage", 0.9)?;
        let captured_services = vec!["ReplicatedStorage".to_string()];

        for known_editor in [None, Some((offline_editor.clone(), publish_paths.clone()))] {
            let store_bytes = studio_rs_store.clone();
            let rs_store_inner = rs_store_rel.clone();
            let rs_script_inner = rs_script_rel.clone();
            let saw_export = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let saw_flag = Arc::clone(&saw_export);
            crate::snapshot::export::STUDIO_EXPORT.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move |services, stage| {
                    assert_eq!(services, ["ReplicatedStorage"]);
                    assert!(
                        !stage.project_root.join(&rs_script_inner).exists(),
                        "store-only selective stage must not copy scripts into captured service dirs"
                    );
                    saw_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                    fs::write(stage.project_root.join(&rs_store_inner), &store_bytes)?;
                    fs::write(
                        stage.project_root.join(&rs_script_inner),
                        "return 'rs-studio'\n",
                    )?;
                    Ok(())
                }));
            });
            let _reset_hook = crate::system::files::OnDrop::new(|| {
                crate::snapshot::export::STUDIO_EXPORT.with(|slot| {
                    *slot.borrow_mut() = None;
                });
            });

            let (stage, studio, editor) = capture_changed_studio_services(
                &context,
                &bridge,
                &captured_services,
                &baseline,
                &epoch_state,
                known_editor,
            )?
            .context("selective capture must succeed on matching epoch")?;
            assert!(
                saw_export.load(std::sync::atomic::Ordering::SeqCst),
                "selective capture must invoke Studio export"
            );
            assert!(!stage.holds_project_files());
            assert_eq!(
                fs::read(stage.project_root.join(&ws_script_rel))?,
                b"return 'v1'\n"
            );
            assert!(
                editor.entries.get(&ws_script_rel) == Some(&SnapshotEntry::file(b"return 'v2'\n"))
            );
            assert!(
                studio.entries.get(&rs_script_rel)
                    == Some(&SnapshotEntry::file(b"return 'rs-studio'\n"))
            );
            assert!(
                studio.entries.get(&rs_store_rel)
                    == Some(&SnapshotEntry::file(studio_rs_store.clone()))
            );

            let (merged, conflicts, _) = merge_snapshots_with_changes(
                Some(&baseline),
                &editor,
                &studio,
                ConflictPreference::None,
                None,
            )?;
            assert!(conflicts.is_empty(), "{conflicts:?}");
            assert!(
                merged.entries.get(&ws_script_rel) == Some(&SnapshotEntry::file(b"return 'v2'\n"))
            );
            assert!(merged.entries.get(&ws_store_rel) == offline_editor.entries.get(&ws_store_rel));
            assert!(
                merged.entries.get(&rs_script_rel)
                    == Some(&SnapshotEntry::file(b"return 'rs-studio'\n"))
            );
            assert!(
                merged.entries.get(&rs_store_rel)
                    == Some(&SnapshotEntry::file(studio_rs_store.clone()))
            );
        }

        drop(bridge);
        let _ = plugin.join();
        Ok(())
    }

    #[test]
    fn one_sided_v12_store_merge_leaves_the_rest_unread_and_protects_package_links() -> Result<()> {
        let store_path = PathBuf::from("src/Workspace/__roblox_sync_settings.renium");
        let make_store = |transparency: f64, with_package_link: bool| -> Result<Vec<u8>> {
            let mut instances = vec![
                crate::settings::bytecode::SettingsBytecodeInstance {
                    name: "Workspace".into(),
                    class_name: "Workspace".into(),
                    settings_id: "ws-root".into(),
                    parent_index: None,
                    properties: Map::new(),
                    attributes: Map::new(),
                },
                crate::settings::bytecode::SettingsBytecodeInstance {
                    name: "Probe".into(),
                    class_name: "Part".into(),
                    settings_id: "part-probe".into(),
                    parent_index: Some(0),
                    properties: Map::from_iter([("Transparency".into(), json!(transparency))]),
                    attributes: Map::new(),
                },
                crate::settings::bytecode::SettingsBytecodeInstance {
                    name: "Sibling".into(),
                    class_name: "Part".into(),
                    settings_id: "part-sibling".into(),
                    parent_index: Some(0),
                    properties: Map::from_iter([("Transparency".into(), json!(0.5))]),
                    attributes: Map::new(),
                },
            ];
            if with_package_link {
                instances.push(crate::settings::bytecode::SettingsBytecodeInstance {
                    name: "PackageLink".into(),
                    class_name: "PackageLink".into(),
                    settings_id: "pkg-link".into(),
                    parent_index: Some(1),
                    properties: Map::from_iter([("PackageId".into(), json!("rbxassetid://123"))]),
                    attributes: Map::new(),
                });
            }
            let doc = crate::settings::bytecode::SettingsBytecode {
                version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
                instances,
            };
            let temp = crate::tests::support::temp_dir("one-sided-v12");
            let file = temp.join("Workspace.renium");
            doc.write_file(&file)?;
            let bytes = fs::read(&file)?;
            let _ = fs::remove_dir_all(&temp);
            Ok(bytes)
        };
        let snap = |bytes: Vec<u8>| ProjectSnapshot {
            entries: PathMap::from([(store_path.clone(), SnapshotEntry::file(bytes))]),
        };

        let base_bytes = make_store(0.25, false)?;
        let edited_bytes = make_store(0.75, false)?;
        let (merged, conflicts, changes) = merge_snapshots_with_changes(
            Some(&snap(base_bytes.clone())),
            &snap(edited_bytes.clone()),
            &snap(base_bytes.clone()),
            ConflictPreference::None,
            None,
        )?;
        assert!(conflicts.is_empty(), "{conflicts:?}");
        assert!(changes.editor.is_empty());
        assert!(changes.studio.contains(&store_path));
        assert!(
            crate::settings::held::stands_unchanged(
                &changes.aligned_studio[&store_path].instances[2].properties
            ),
            "one-sided v12 store merge must not hold a full aligned_studio document"
        );
        assert!(
            merged.entries.get(&store_path) == Some(&SnapshotEntry::file(edited_bytes.clone()))
        );

        let (merged_studio, conflicts_studio, changes_studio) = merge_snapshots_with_changes(
            Some(&snap(base_bytes.clone())),
            &snap(base_bytes),
            &snap(edited_bytes.clone()),
            ConflictPreference::None,
            None,
        )?;
        assert!(conflicts_studio.is_empty(), "{conflicts_studio:?}");
        assert!(changes_studio.editor.contains(&store_path));
        assert!(changes_studio.studio.is_empty());
        assert!(changes_studio.aligned_studio.is_empty());
        assert!(merged_studio.entries.get(&store_path) == Some(&SnapshotEntry::file(edited_bytes)));

        let pkg_base = make_store(0.25, true)?;
        let pkg_removed = make_store(0.25, false)?;
        let (_, pkg_conflicts, _) = merge_snapshots_with_changes(
            Some(&snap(pkg_base.clone())),
            &snap(pkg_removed),
            &snap(pkg_base),
            ConflictPreference::None,
            None,
        )?;
        assert!(
            !pkg_conflicts.is_empty(),
            "PackageLink removal must still fall back to whole-document protection"
        );
        Ok(())
    }
}

#[cfg(test)]
mod conflict_cover_tests {
    use super::{Conflict, ConflictKind, conflict_covered_by_paths};
    use std::path::PathBuf;

    #[test]
    fn a_push_of_the_conflicting_path_or_its_directory_covers_the_conflict() {
        let script = vec![PathBuf::from("src/ServerScriptService/Battle.luau")];
        let folder = vec![PathBuf::from(r"src\ServerScriptService")];
        let store = vec![PathBuf::from("instances/ServerStorage.renium")];
        for conflict in [
            "src/ServerScriptService/Battle.luau changed on both sides",
            r"pull: src\ServerScriptService\Battle.luau",
            "push: src/ServerScriptService/Battle.luau",
        ] {
            assert!(conflict_covered_by_paths(conflict, &script), "{conflict}");
            assert!(conflict_covered_by_paths(conflict, &folder), "{conflict}");
            assert!(!conflict_covered_by_paths(conflict, &store), "{conflict}");
        }
        let store_conflict =
            r"instances\ServerStorage.renium: ServerStorage/Maps/A: property Value: absent vs 1";
        assert!(conflict_covered_by_paths(store_conflict, &store));
        assert!(!conflict_covered_by_paths(store_conflict, &script));
        assert!(!conflict_covered_by_paths(
            "src/ServerScriptService/Battle.luau.bak changed on both sides",
            &script
        ));
        assert!(!conflict_covered_by_paths("3 more paths", &script));
        let record = Conflict::new(
            ConflictKind::Property,
            std::path::Path::new(r"instances\ServerStorage.renium"),
            "ServerStorage/Maps/A: property Value".to_string(),
        );
        assert!(record.covered_by_paths(&store));
        assert!(!record.covered_by_paths(&script));
        let sentence = Conflict::legacy(store_conflict.to_string());
        assert!(sentence.covered_by_paths(&store));
    }
}

#[cfg(test)]
mod prepared_tests {
    use super::*;

    /// What only a float tells apart is no value to send.
    #[test]
    fn a_change_of_studio_holds_equal_values_as_the_files_do() -> Result<()> {
        let store = |value: f64| {
            let mut pad = crate::tests::support::settings_instance("pad", "Pad", "Part", Some(0));
            pad.properties.insert("Transparency".into(), json!(value));
            let root =
                crate::tests::support::settings_instance("root", "Workspace", "Workspace", None);
            crate::tests::support::settings_document(vec![root, pad])
        };
        let path = PathBuf::from("instances/Workspace.renium");
        let held = SnapshotEntry::file(encode_settings_bytecode(&store(0.7))?);
        let merged = ProjectSnapshot {
            entries: [(path.clone(), held)].into_iter().collect(),
        };
        for is_changed in [true, false] {
            let mut changes = MergeChanges::default();
            changes.studio.extend(is_changed.then(|| path.clone()));
            let there = store(f64::from(0.7f32));
            changes.aligned_studio.insert(path.clone(), there);
            let prepared =
                prepared_studio_settings_changes(&merged, &mut changes, StoresRead::Whole)?;
            assert_eq!(prepared.contains_key(&path), is_changed);
            for change in prepared.values() {
                let was = &change.previous.instances[1].properties["Transparency"];
                assert_eq!(*was, json!(0.7));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod start_tests {
    use super::super::push_flow_tests::Fixture;
    use super::*;
    use crate::tests::support::{settings_document, settings_instance};

    const STORE: &str = "instances/ReplicatedStorage.renium";

    /// A start tells what Studio holds only where the stores say which instance is which:
    /// not where one of Studio's own has an id that the files gave another one.
    #[test]
    fn a_start_tells_nothing_where_an_instance_of_studio_has_an_id_of_the_files() -> Result<()> {
        let store = |rows: &[(&str, &str)]| {
            let service = "ReplicatedStorage";
            let mut all = vec![settings_instance("root", service, service, None)];
            all.extend(
                (rows.iter()).map(|(id, name)| settings_instance(*id, *name, "Part", Some(0))),
            );
            encode_settings_bytecode(&settings_document(all))
        };
        let of = |store: &[u8]| {
            let entry = SnapshotEntry::file(store.to_vec());
            ProjectSnapshot {
                entries: PathMap::from_iter([(PathBuf::from(STORE), entry)]),
            }
        };
        let held = |side: &ProjectSnapshot| -> HeldEntries {
            let entries = side.entries.iter();
            entries
                .map(|(path, entry)| (path.clone(), Some(entry.clone())))
                .collect()
        };
        let (was, files) = (store(&[("old", "Part")])?, store(&[("new", "Part")])?);
        let fixture = Fixture::new()?;
        let (context, bridge) = (&fixture.context, fixture.bridge.as_ref().unwrap());
        let switches = HeldBack::told(&json!({"syncbackProperties": false})).unwrap();
        let (was, files) = (of(&was), of(&files));
        for (own, tells) in [("own", true), ("new", false)] {
            let there = of(&store(&[("old", "Part"), (own, "Own")])?);
            let studio = held(&there);
            let in_stores = HeldAtPull { switches, studio };
            let start = HeldAtStart {
                last: SyncedFiles::default(),
                there: there.clone(),
                in_stores: Some(in_stores.clone()),
            };
            let root = Path::new(&context.root);
            let left = start.left_there(root, &there, [&was, &files])?;
            assert_eq!(left.is_some(), tells, "{own}");
            let known = known_from_start(
                context,
                bridge,
                (json!({"id": 1}), in_stores),
                (&held(&was), &files),
            )?;
            assert_eq!(
                known.err(),
                (!tells).then(|| format!("nothing pairs the instances of {STORE}")),
                "{own}"
            );
        }
        Ok(())
    }

    /// Two copies with the same ids in the same places stand for the same instances, whatever
    /// else tells them apart.
    #[test]
    fn ids_stay_where_two_stores_have_the_same() -> Result<()> {
        let twins = |unique: [&str; 2]| {
            let mut rows = vec![settings_instance(
                "root",
                "ReplicatedStorage",
                "ReplicatedStorage",
                None,
            )];
            for (id, unique) in ["one", "two"].into_iter().zip(unique) {
                let mut part = settings_instance(id, "Part", "Part", Some(0));
                (part.properties).insert(
                    "UniqueId".into(),
                    json!({"_type": "UniqueId", "value": unique}),
                );
                rows.push(part);
            }
            anyhow::Ok(SnapshotEntry::file(encode_settings_bytecode(
                &settings_document(rows),
            )?))
        };
        let ids = [
            "00000000000000000000000000000001",
            "00000000000000000000000000000002",
        ];
        let (files, was) = (twins(ids)?, twins([ids[1], ids[0]])?);
        let mut now = was.clone();
        assert!(take_ids_of(Some(&files), [Some(&mut now), None])?);
        assert!(now == was);
        Ok(())
    }
}
