use super::file_edits::{digests_of, held_at_last_sync};
use super::lost_stores::stores_not_there;
use super::moves_across::names_to;
use super::*;
use crate::bytecode::add_batch::{apply_store_batch, new_store_document, parse_batch_ops};
use crate::bytecode::target::MappedStores;
use crate::bytecode::{ScriptFiles, write_store};
use crate::editor::document::{
    EditorDocumentIndex, change_class, ensure_editor_source_target_with_index,
};
use crate::editor::paths::{
    infer_editor_source_path_spec, packed_link_enforcement, packed_link_scripts, place_key,
    rows_that_went, script_place, selected_editor_source_paths,
};
use crate::project::package_links::LinkEnforcement;
use crate::settings::tree::{
    editor_child_stems, editor_service_root_index, settings_children_by_parent,
};
use crate::system::files::{
    absolutize_for_daemon, normalized_child_stem_key, path_key, sha256_hex,
};

/// Where an instance stands: its service and the file names from there to it.
type Place = Vec<String>;

/// A script whose file moved: where its instance stood before anything was
/// moved, and the place of the file.
struct Move {
    at: Place,
    to: Place,
}

/// A script whose file is gone: where the last sync left it, as a row of
/// the store it left or, for `now`, of the files' store and as a place, and
/// where its instance stands in the files now and whether that has children.
struct Script {
    was: Option<Row>,
    from: Place,
    id: String,
    at: Place,
    holds: bool,
    digest: String,
}

/// A script file that stands elsewhere than the last sync left it, or the
/// store of a service that took instances of another. From a service to itself
/// is a file that took another name along with what moved or went beside it.
pub(crate) struct Followed {
    from: Place,
    to: Place,
    file: PathBuf,
}

impl Followed {
    /// Why a push does not send a script that moved into a service whose
    /// store is gone: Studio's instance would lose what a file does not hold.
    fn refused(&self, (root, source): (&Path, &Path)) -> anyhow::Error {
        let store = service_settings_path(&source.join(&self.to[0]));
        let [file, store] =
            [&self.file, &store].map(|path| path.strip_prefix(root).unwrap_or(path));
        anyhow::anyhow!(
            "{} moved into a service whose store is gone: {}",
            conflict_path(file),
            missing_store_message(&[store])
        )
    }
}

#[derive(Clone)]
struct Row {
    service: String,
    row: usize,
    now: bool,
}

struct NewFile {
    path: PathBuf,
    at: Place,
    bytes: Vec<u8>,
}

struct Store {
    document: SettingsBytecode,
    children: Vec<Vec<usize>>,
    stems: HashMap<usize, HashMap<String, usize>>,
    rows: HashMap<String, usize>,
}

struct Stores<'a> {
    root: &'a Path,
    source: &'a Path,
    synced: &'a SyncedFiles,
    /// The services whose store the files lost: what it held is not known
    /// then, and its scripts stay as they are.
    away: HashSet<String>,
    links: Option<LinkEnforcement>,
    read: HashMap<String, Store>,
    last: HashMap<String, Store>,
    followed: Vec<Followed>,
    /// The instances this moved, from where to where, in order.
    went: Vec<[Place; 2]>,
}

/// The places a push names with its paths: scripts, folders and services.
#[derive(PartialEq)]
pub(crate) struct Chosen(HashSet<String>);

impl Chosen {
    pub(crate) fn new((root, source): (&Path, &Path), paths: &[PathBuf]) -> Self {
        let place = |path: &PathBuf| {
            let path = absolutize_under(root, path);
            if crate::snapshot::export::is_store_path(&path) {
                return crate::project::storage::store_service_name(&path).map(|name| vec![name]);
            }
            if is_source_path(&path) {
                return script_place(source, &path);
            }
            let parts = path.strip_prefix(source).ok()?.components();
            Some(
                parts
                    .map(|part| part.as_os_str().to_string_lossy().into_owned())
                    .collect(),
            )
        };
        let places = paths.iter().filter_map(place);
        Self(places.map(|place| place_key(&place)).collect())
    }

    fn has(&self, place: &Place) -> bool {
        (0..=place.len()).any(|end| self.0.contains(&place_key(&place[..end])))
    }
}

/// How much of the files a command brings its stores in line with.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Reach<'a> {
    /// The scripts that moved.
    Moves,
    /// Those and what is gone of the places a push of some files names and
    /// takes more than its own file along: folders that went with their
    /// scripts, and scripts beside which others of their name take new numbers.
    Some(&'a Chosen),
    /// Each script file, for a merge with Studio.
    Whole,
    /// Each script file, for a push that takes nothing of Studio's.
    Replacing,
}

/// Moves the instances of the script files that were moved or renamed on
/// disk since the last sync to where those are now, as `rbx mv` and `rbx rn`
/// do. Returns which.
pub(crate) fn follow_moved_files(
    context: &BoundContext,
    bridge: &BridgeServer,
    synced: &SyncedFiles,
    reach: Reach<'_>,
) -> Result<Vec<Followed>> {
    let folders = (Path::new(&context.root), Path::new(&context.source));
    follow_moves(folders, synced, Some(bridge), reach)
}

/// `follow_moved_files` before the files are compared with Studio as a whole.
/// The stores gain an instance for each script file another tool added too and
/// lose that of each it removed, or have a folder in its place where it holds
/// instances, so all go along with what either side did to the folders above.
pub(crate) fn place_script_files(
    context: &BoundContext,
    bridge: &BridgeServer,
    synced: &SyncedFiles,
    replaces: bool,
) -> Result<()> {
    let folders = (Path::new(&context.root), Path::new(&context.source));
    let reach = if replaces {
        Reach::Replacing
    } else {
        Reach::Whole
    };
    follow_moves(folders, synced, Some(bridge), reach).map(drop)
}

/// `follow_moved_files` before a command edits a store, `settings_file` or
/// another of its project: the edit would drop the instances whose files are
/// gone.
pub(crate) fn follow_moves_offline(settings_file: &Path) -> Result<()> {
    let Some(loaded) = config::try_load_project(None, settings_file.parent())? else {
        return Ok(());
    };
    let source = absolutize_under(&loaded.root, &loaded.project.source_root);
    let (staged, now) = std::thread::scope(|scope| {
        let staged = scope.spawn(|| config::project_requires_temporary_stage(&loaded));
        let now = InLine::now(&loaded.root, &source);
        (staged.join(), now)
    });
    if staged.unwrap_or_else(|panic| std::panic::resume_unwind(panic))? {
        return Ok(());
    }
    let now = now?;
    if now.is_kept() {
        IN_LINE.set(Some(now));
        return Ok(());
    }
    if let Some(synced) = latest_sync(&loaded.root)? {
        IN_LINE.set(Some(now.clone()));
        // What the running command sends is all that its own entry holds.
        let _command = crate::app::context::run_as("mv");
        follow_moves((&loaded.root, &source), &synced, None, Reach::Moves)?;
        IN_LINE.take().unwrap_or(now).keep();
    }
    Ok(())
}

/// The script files and the stores of a project after a check for moved
/// files, and after each write of a command since. While they stand so, no
/// file moved and the next command need not read the stores to know.
#[derive(Clone)]
pub(crate) struct InLine {
    state: PathBuf,
    scripts: BTreeSet<String>,
    stores: BTreeMap<String, LocalFileStamp>,
}

thread_local! {
    static IN_LINE: std::cell::RefCell<Option<InLine>> = const { std::cell::RefCell::new(None) };
}

impl InLine {
    fn now(root: &Path, source: &Path) -> Result<Self> {
        let source = absolutize_for_daemon(source);
        let folders = crate::project::storage::service_directories(&source)?;
        let scripts = crate::automation::tools::script_files_below(&folders);
        let mut now = Self {
            state: root.join(".renium").join(RECORD_DIR).join("in-line"),
            scripts: scripts.iter().map(|path| path_key(path)).collect(),
            stores: BTreeMap::new(),
        };
        now.look(folders.iter().map(|folder| service_settings_path(folder)));
        Ok(now)
    }

    fn look(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        for path in paths {
            let key = path_key(&absolutize_for_daemon(&path));
            if is_source_path(&path) {
                self.scripts.remove(&key);
                self.scripts.extend(path.is_file().then_some(key));
            } else if crate::snapshot::export::is_store_path(&path) {
                self.stores.remove(&key);
                self.stores.extend(stamp(&path).map(|stamp| (key, stamp)));
            }
        }
    }

    fn digest(&self) -> String {
        let hashed = ahash::RandomState::with_seeds(0, 0, 0, 0);
        hashed.hash_one((&self.scripts, &self.stores)).to_string()
    }

    fn is_kept(&self) -> bool {
        fs::read_to_string(&self.state).is_ok_and(|kept| kept == self.digest())
    }

    fn keep(self) {
        let _ = fs::write(&self.state, self.digest());
        IN_LINE.set(Some(self));
    }

    /// Before a command writes or removes files: None where another program
    /// changed one of those stores since the check.
    pub(crate) fn before_write<'a>(paths: impl Iterator<Item = &'a PathBuf>) -> Option<Self> {
        let held = IN_LINE.take()?;
        let mut now = held.clone();
        now.look(
            paths
                .filter(|path| crate::snapshot::export::is_store_path(path))
                .cloned(),
        );
        (now.stores == held.stores).then_some(held)
    }

    pub(crate) fn after_write<'a>(mut self, paths: impl Iterator<Item = &'a PathBuf>) {
        self.look(paths.cloned());
        self.keep();
    }
}

fn stamp(path: &Path) -> Option<LocalFileStamp> {
    local_file_stamp(path.to_str()).ok().flatten()
}

fn follow_moves(
    (root, source): (&Path, &Path),
    synced: &SyncedFiles,
    bridge: Option<&BridgeServer>,
    reach: Reach<'_>,
) -> Result<Vec<Followed>> {
    let whole = matches!(reach, Reach::Whole | Reach::Replacing);
    let new = |path: &PathBuf| {
        (path.strip_prefix(root)).is_ok_and(|path| !synced.hashes.contains_key(path))
    };
    let mut files = script_files(source)?;
    if whole {
        refuse_twins(root, files.iter().filter(|path| new(path)))?;
    }
    if join_forms(root, synced, files.iter().filter(|path| new(path)))? {
        files = script_files(source)?;
    }
    let held = files.iter().collect::<HashSet<_>>();
    let gone = (synced.hashes.iter())
        .filter(|(path, _)| is_source_path(path) && !held.contains(&root.join(path)))
        .collect::<Vec<_>>();
    // A store that gives a script another place than the last sync did, such
    // as after a move no sync has sent.
    let mut edited = services(source)?.into_iter().collect::<BTreeSet<_>>();
    let changed = (edited.iter())
        .filter(|service| {
            let store = service_settings_path(&source.join(service));
            let last = (store.strip_prefix(root).ok()).and_then(|path| synced.hashes.get(path));
            fs::read(&store).is_ok_and(|bytes| Some(&sha256_hex(&bytes)) != last)
        })
        .cloned()
        .collect::<BTreeSet<_>>();
    if reach != Reach::Replacing {
        edited = (changed.iter())
            .filter(|service| {
                let store = service_settings_path(&source.join(service));
                let last = (store.strip_prefix(root).ok()).and_then(|path| synced.kept(path));
                !(last.zip(fs::read(&store).ok())).is_some_and(|(last, now)| {
                    crate::settings::bytecode::blocks::same_structure_frame(&last, &now)
                })
            })
            .cloned()
            .collect();
    }
    let (some_gone, some_new) = (!gone.is_empty(), files.iter().any(new));
    let folder_gone = |path: &Path| {
        path.parent()
            .is_some_and(|folder| !root.join(folder).is_dir())
    };
    let moved = match reach {
        Reach::Whole | Reach::Replacing => some_gone || some_new,
        Reach::Some(_)
            if gone.iter().any(|(path, _)| folder_gone(path))
                || numbered_beside((root, source), &gone) =>
        {
            true
        }
        Reach::Some(_) | Reach::Moves => some_gone && some_new,
    };
    if synced.hashes.is_empty()
        || !moved && edited.is_empty()
        || config::try_load_project(None, Some(root))?
            .as_ref()
            .map(config::project_requires_temporary_stage)
            .transpose()?
            .unwrap_or(false)
    {
        return Ok(Vec::new());
    }
    let mut stores = Stores {
        root,
        source,
        synced,
        away: services_without_store((root, source), synced),
        links: packed_link_enforcement(source)?,
        read: HashMap::new(),
        last: HashMap::new(),
        followed: Vec::new(),
        went: Vec::new(),
    };
    let (mut moves, left, gone) = stores.moved_scripts(&gone, &files, &edited, whole, bridge)?;
    if reach == Reach::Whole && !stores.away.is_empty() {
        stores.refuse_taken_along(&gone, &changed)?;
    }
    let mut tried = HashSet::new();
    while !moves.is_empty() && stores.follow(&mut moves, &mut tried)? {}
    if reach != Reach::Moves {
        let chosen = match reach {
            Reach::Some(chosen) => Some(chosen),
            _ => None,
        };
        stores.remove_gone(&gone, chosen)?;
    }
    if whole {
        stores.add_and_remove(&left, &gone)?;
        let files = script_files(source)?;
        let settles = |path: &&PathBuf| reach == Reach::Replacing || new(path);
        stores.settle_forms(files.iter().filter(settles))?;
    }
    // Only a push asks which stores go together.
    if bridge.is_some() && changed.len() > 1 {
        stores.follow_across(&changed)?;
    }
    Ok(stores.followed)
}

/// What a push of `chosen` sends too: the stores and the file of each script
/// that moved from or to one of those, and the files gone from there, each
/// with the other form its script's file has now, but for those gone with a
/// store. One that moved to such a service is refused.
pub(crate) fn with_moved(
    context: &BoundContext,
    synced: &SyncedFiles,
    followed: Vec<Followed>,
    chosen: &Chosen,
) -> Result<Vec<PathBuf>> {
    let (root, source) = (Path::new(&context.root), Path::new(&context.source));
    let away = services_without_store((root, source), synced);
    let store = |service: &String| service_settings_path(&source.join(service));
    let mut paths = BTreeSet::new();
    let (along, scripts) =
        (followed.into_iter()).partition::<Vec<_>, _>(|script| script.from == script.to);
    for script in scripts {
        if !chosen.has(&script.from) && !chosen.has(&script.to) {
            continue;
        }
        if away.contains(&script.to[0]) {
            return Err(script.refused((root, source)));
        }
        let left = Some(&script.from[0]).filter(|service| !away.contains(*service));
        paths.extend(left.map(store));
        paths.extend([store(&script.to[0]), script.file]);
    }
    let along = along
        .into_iter()
        .filter(|script| paths.contains(&store(&script.to[0])));
    let along = along.map(|script| script.file).collect::<Vec<_>>();
    paths.extend(along);
    let gone = (synced.hashes.keys())
        .filter(|path| is_source_path(path))
        .map(|path| root.join(path))
        .filter(|path| {
            let place = script_place(source, path);
            place.is_some_and(|place| chosen.has(&place) && !away.contains(&place[0]))
        })
        .filter(|path| !path.exists())
        .flat_map(|path| {
            let now = other_file_form(&path).filter(|now| now.exists());
            std::iter::once(path).chain(now)
        });
    paths.extend(gone);
    Ok(paths.into_iter().collect())
}

/// Whether the script file at `path`, from the project's root, stood where one
/// of those `followed` did before it moved.
pub(super) fn left_by_a_move(
    (root, source): (&Path, &Path),
    path: &Path,
    followed: &[Followed],
) -> bool {
    let at = (is_source_path(path) && !followed.is_empty())
        .then(|| script_place(source, &root.join(path)))
        .flatten()
        .map(|at| place_key(&at));
    at.is_some_and(|at| followed.iter().any(|moved| place_key(&moved.from) == at))
}

/// Lists a script that moved among what a pull kept only where it is now.
pub(crate) fn list_where_moved(
    context: &BoundContext,
    followed: &[Followed],
    published: &mut crate::snapshot::export::PublishedProjectChanges,
) {
    let (root, source) = (Path::new(&context.root), Path::new(&context.source));
    let conflicts = &published.conflicts;
    let left = |path: &PathBuf| {
        !root.join(path).exists()
            && !conflicts.contains(path)
            && left_by_a_move((root, source), path, followed)
    };
    let kept = std::mem::take(&mut published.preserved);
    let (gone, kept) = kept.into_iter().partition::<Vec<_>, _>(left);
    published.preserved = kept;
    published.gone.extend(gone);
}

/// `follow_moved_files` before a push of the files, with all their scripts in
/// place where it sends a store. A push of chosen files follows where one of
/// them moved, and sends the moved instances too, and the scripts that are
/// gone from a chosen folder.
pub(crate) fn follow_before_push(
    context: &BoundContext,
    bridge: &BridgeServer,
    args: &mut PushEditorChangesArgs,
) -> Result<()> {
    if args.verify || !args.target_settings_ids.is_empty() || !args.target_properties.is_empty() {
        return Ok(());
    }
    let synced = synced_files(context, bridge)?;
    let root = Path::new(&context.root);
    let moved = |path: &PathBuf| {
        let path = absolutize_under(root, path);
        !path.exists()
            || (path.strip_prefix(root)).is_ok_and(|path| !synced.hashes.contains_key(path))
    };
    let chosen = crate::editor::sync::expand_editor_changed_paths(args)?;
    if chosen.is_empty() {
        return place_script_files(context, bridge, &synced, args.replace_studio);
    }
    let unknown = |path: &&PathBuf| {
        let path = absolutize_under(root, path);
        !path.exists()
            && (path.strip_prefix(root)).is_ok_and(|path| held_at_last_sync(&synced, path, None))
    };
    if let Some(path) = (chosen.iter().filter(|_| !synced.hashes.is_empty())).find(unknown) {
        bail!(
            "`{}` is not there, nor was it at the last sync; nothing was sent. `rbx ps` without paths sends every edit",
            conflict_path(path.strip_prefix(root).unwrap_or(path))
        );
    }
    let sends_store = (chosen.iter()).any(|path| crate::snapshot::export::is_store_path(path));
    let folders = (root, Path::new(&context.source));
    let some = Chosen::new(folders, &chosen);
    let reach = match sends_store {
        true if args.replace_studio => Reach::Replacing,
        true => Reach::Whole,
        false if chosen.iter().any(moved) => Reach::Some(&some),
        false => return Ok(()),
    };
    let followed = follow_moves(folders, &synced, Some(bridge), reach)?;
    let too = with_moved(context, &synced, followed, &some)?;
    args.changed_paths.extend(too);
    Ok(())
}

/// Where the file of a script at `path` belongs instead: `Name/init.luau`
/// where the script holds instances and `Name.luau` where it holds none.
pub(crate) fn script_file_form(path: &Path, holds: bool) -> Option<PathBuf> {
    let (file, folder) = (path.file_name()?.to_str()?, path.parent()?);
    if let Some(kind) = file.strip_prefix("init.") {
        let name = folder.file_name()?.to_str()?;
        return (!holds).then(|| folder.with_file_name(format!("{name}.{kind}")));
    }
    let naming = config::cached_script_naming(folder);
    let name = crate::editor::paths::infer_source_script(file, &naming)?.1?;
    let kind = file.strip_prefix(&name)?;
    holds.then(|| folder.join(&name).join(format!("init{kind}")))
}

/// The form of its file that a script does not have.
pub(crate) fn other_file_form(path: &Path) -> Option<PathBuf> {
    (script_file_form(path, true)).or_else(|| script_file_form(path, false))
}

/// Puts each of the new `files` that an editor saved where the file of its
/// script stood before into the one the script has now. Whether any did.
pub(super) fn join_forms<'a>(
    root: &Path,
    synced: &SyncedFiles,
    files: impl Iterator<Item = &'a PathBuf>,
) -> Result<bool> {
    let mut joined = false;
    for path in files {
        let Some(form) = other_file_form(path).filter(|form| form.is_file()) else {
            continue;
        };
        let place = form.strip_prefix(root)?;
        if !synced.hashes.contains_key(place) || !path.is_file() {
            continue;
        }
        let held = SnapshotEntry::File(fs::read(&form)?);
        if !held_at_last_sync(synced, place, Some(&held)) {
            bail!(
                "{} and {} are files of the same script, and both were edited; bring them together in one and remove the other",
                path.strip_prefix(root)?.display(),
                place.display()
            );
        }
        fs::rename(path, &form)?;
        joined = true;
    }
    Ok(joined)
}

/// Refuses a script of `files`, new ones, that stands beside another whose
/// name differs in upper and lower case alone, or whose folder does: only
/// Linux keeps the two apart.
pub(super) fn refuse_twins<'a>(
    root: &Path,
    files: impl Iterator<Item = &'a PathBuf>,
) -> Result<()> {
    if !cfg!(target_os = "linux") {
        return Ok(());
    }
    let lower = |path: &Path| path_key(path).to_lowercase();
    let mut folders = HashMap::new();
    let entries = files.flat_map(|file| file.ancestors()).filter(|entry| {
        let folder = entry.parent();
        folder.is_some_and(|folder| folder != root && folder.starts_with(root))
    });
    for entry in entries.collect::<HashSet<_>>() {
        let Some(folder) = entry.parent() else {
            continue;
        };
        if !folders.contains_key(folder) {
            let mut names = HashMap::<_, Vec<_>>::new();
            let listed = unless_gone(fs::read_dir(folder))?.into_iter().flatten();
            for path in listed.flatten().map(|listed| listed.path()) {
                names.entry(lower(&path)).or_default().push(path);
            }
            folders.insert(folder, names);
        }
        let mut alike = folders[folder].get(&lower(entry)).into_iter().flatten();
        if let Some(twin) = alike.find(|path| *path != entry) {
            bail!(
                "{} and {} differ only in upper and lower case, which Windows and the Mac take for one name; rename or remove one of them",
                twin.strip_prefix(root)?.display(),
                entry.strip_prefix(root)?.display()
            );
        }
    }
    Ok(())
}

/// Whether files stay that are numbered (`Name_2.luau`) beside one of the
/// scripts `gone` as others of its name.
fn numbered_beside((root, source): (&Path, &Path), gone: &[(&PathBuf, &String)]) -> bool {
    let number = |text: &str| text.bytes().take_while(u8::is_ascii_digit).count();
    let mut folders = HashMap::<PathBuf, HashSet<String>>::new();
    for (path, _) in gone {
        let place = script_place(source, &root.join(path));
        let Some((stem, folder)) = place.as_deref().and_then(<[String]>::split_last) else {
            continue;
        };
        let stem = normalized_child_stem_key(stem);
        let numbered = stem.rsplit_once('_');
        let base = numbered.filter(|(_, end)| !end.is_empty() && number(end) == end.len());
        let names = folders.entry(source.join(folder.iter().collect::<PathBuf>()));
        let names = names.or_default();
        names.extend(base.map(|(base, _)| base.to_string()));
        names.insert(stem);
    }
    folders.iter().any(|(folder, names)| {
        let held = fs::read_dir(folder).into_iter().flatten().flatten();
        let mut held =
            held.map(|entry| normalized_child_stem_key(&entry.file_name().to_string_lossy()));
        held.any(|name| {
            name.match_indices('_').any(|(at, _)| {
                let end = &name[at + 1..];
                let after = &end[number(end)..];
                after.len() < end.len()
                    && (after.is_empty() || after.starts_with('.'))
                    && names.contains(&name[..at])
            })
        })
    })
}

fn script_files(source: &Path) -> Result<Vec<PathBuf>> {
    let services = crate::project::storage::service_directories(source)?;
    Ok(crate::automation::tools::script_files_below(&services))
}

fn services(source: &Path) -> Result<Vec<String>> {
    let services = crate::project::storage::service_directories(source)?;
    Ok(services
        .iter()
        .filter_map(|folder| Some(folder.file_name()?.to_str()?.to_string()))
        .collect())
}

fn same_ends(left: &[String], right: &[String]) -> (usize, usize) {
    let alike = |(left, right): &(&String, &String)| {
        normalized_child_stem_key(left) == normalized_child_stem_key(right)
    };
    (
        (left.iter().rev().zip(right.iter().rev()))
            .take_while(alike)
            .count(),
        left.iter().zip(right).take_while(alike).count(),
    )
}

/// Which file each script's own became.
struct Paired<'a> {
    scripts: &'a [Script],
    files: &'a [NewFile],
    file_of: Vec<Option<usize>>,
    taken: Vec<bool>,
}

impl<'a> Paired<'a> {
    fn new(scripts: &'a [Script], files: &'a [NewFile]) -> Self {
        Self {
            scripts,
            files,
            file_of: vec![None; scripts.len()],
            taken: vec![false; files.len()],
        }
    }

    fn pair(&mut self, script: usize, file: usize) {
        let (from, to) = (&self.scripts[script].at, &self.files[file].at);
        let below = self.scripts[script].holds
            && to.len() > from.len()
            && place_key(&to[..from.len()]) == place_key(from);
        if self.file_of[script].is_none() && !self.taken[file] && !below {
            self.file_of[script] = Some(file);
            self.taken[file] = true;
        }
    }

    fn found(&self) -> impl Iterator<Item = (&'a Script, &'a NewFile)> {
        let found = self.scripts.iter().zip(&self.file_of);
        found.filter_map(|(script, file)| Some((script, &self.files[(*file)?])))
    }

    fn left(&self) -> (Vec<usize>, Vec<usize>) {
        let scripts = (0..self.scripts.len()).filter(|script| self.file_of[*script].is_none());
        let files = (0..self.files.len()).filter(|file| !self.taken[*file]);
        (scripts.collect(), files.collect())
    }

    /// The likest first, and of those as like the one that kept the most of
    /// its path and moved the least.
    fn likest(&mut self, alike: impl Iterator<Item = (usize, usize, usize)>) {
        let mut alike = alike
            .map(|(score, script, file)| {
                let ends = same_ends(&self.scripts[script].at, &self.files[file].at);
                (std::cmp::Reverse((score, ends)), script, file)
            })
            .collect::<Vec<_>>();
        alike.sort_unstable();
        for (_, script, file) in alike {
            self.pair(script, file);
        }
    }

    fn by_same_text(&mut self) {
        let mut by_digest = HashMap::<String, Vec<usize>>::new();
        for (file, new) in self.files.iter().enumerate() {
            for digest in digests_of(&new.path, &new.bytes) {
                by_digest.entry(digest).or_default().push(file);
            }
        }
        let scripts = self.scripts;
        self.likest(scripts.iter().enumerate().flat_map(|(script, gone)| {
            let same = by_digest.get(&gone.digest).into_iter().flatten();
            same.map(move |file| (1, script, *file))
        }));
    }

    /// The rest of a folder that moved with one of its scripts.
    fn by_folder(&mut self) {
        let folders = (self.found())
            .map(|(script, file)| {
                let (same, _) = same_ends(&script.at, &file.at);
                let (from, to) = (&script.at, &file.at);
                (&from[..from.len() - same], &to[..to.len() - same])
            })
            .collect::<BTreeSet<_>>();
        let by_place = (self.files.iter().enumerate())
            .map(|(file, new)| (place_key(&new.at), file))
            .collect::<HashMap<_, _>>();
        for (script, gone) in self.scripts.iter().enumerate() {
            for (from, to) in &folders {
                if let Some(below) = gone.at.strip_prefix(*from)
                    && let Some(file) = by_place.get(&place_key(&[*to, below].concat()))
                {
                    self.pair(script, *file);
                }
            }
        }
    }

    /// Scripts that were edited too: `texts` has what Studio holds of those
    /// left, in order.
    fn by_like_text(&mut self, texts: &[Option<String>]) {
        let (scripts, files) = self.left();
        let new = (files.iter())
            .map(|file| String::from_utf8_lossy(&self.files[*file].bytes))
            .collect::<Vec<_>>();
        let new = new.iter().map(|text| line_counts(text));
        let new = new.collect::<Vec<_>>();
        let mut alike = Vec::new();
        for (script, text) in scripts.into_iter().zip(texts) {
            let Some(text) = text else { continue };
            let gone = line_counts(text);
            for (file, new) in files.iter().zip(&new) {
                let shared = shared_percent(&gone, new);
                if shared >= 50 {
                    alike.push((shared, script, *file));
                }
            }
        }
        self.likest(alike.into_iter());
    }

    fn by_name(&mut self) {
        let mut named = HashMap::<String, (Vec<usize>, Vec<usize>)>::new();
        let name = |at: &Place| place_key(&at[at.len() - 1..]);
        let (scripts, files) = self.left();
        for script in scripts {
            let at = &self.scripts[script].at;
            named.entry(name(at)).or_default().0.push(script);
        }
        for file in files {
            let at = &self.files[file].at;
            named.entry(name(at)).or_default().1.push(file);
        }
        for (scripts, files) in named.into_values() {
            if let ([script], [file]) = (&scripts[..], &files[..]) {
                self.pair(*script, *file);
            }
        }
    }

    /// The only script and the only file left, where both are of one folder
    /// and the script's text is not `known` to be another.
    fn by_folder_left(&mut self, known: &HashSet<usize>) {
        let folder = |at: &Place| place_key(&at[..at.len() - 1]);
        if let ([script], [file]) = (&self.left().0[..], &self.left().1[..])
            && folder(&self.scripts[*script].at) == folder(&self.files[*file].at)
            && !known.contains(script)
        {
            self.pair(*script, *file);
        }
    }
}

fn line_counts(text: &str) -> HashMap<&str, usize> {
    let mut counts = HashMap::new();
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        *counts.entry(line).or_default() += 1;
    }
    counts
}

fn shared_percent(left: &HashMap<&str, usize>, right: &HashMap<&str, usize>) -> usize {
    let shared = left
        .iter()
        .map(|(line, count)| count.min(right.get(line).unwrap_or(&0)));
    let lines = left.values().chain(right.values()).sum::<usize>();
    200 * shared.sum::<usize>() / lines.max(1)
}

impl Store {
    fn new(document: SettingsBytecode) -> Self {
        let rows = document.instances.iter().enumerate();
        Self {
            rows: rows
                .map(|(row, instance)| (instance.settings_id.clone(), row))
                .collect(),
            children: settings_children_by_parent(&document),
            stems: HashMap::new(),
            document,
        }
    }

    fn at(&mut self, place: &[String]) -> Option<usize> {
        let mut row = editor_service_root_index(&self.document, place.first()?)?;
        for stem in &place[1..] {
            let stems = self.stems.entry(row).or_insert_with(|| {
                (editor_child_stems(&self.document, &self.children[row]).into_iter())
                    .map(|(row, stem, _)| (normalized_child_stem_key(&stem), row))
                    .collect()
            });
            row = *stems.get(&normalized_child_stem_key(stem))?;
        }
        Some(row)
    }

    fn id(&self, row: usize) -> &str {
        &self.document.instances[row].settings_id
    }

    fn is_script(&self, row: usize) -> bool {
        is_lua_source_class(&self.document.instances[row].class_name)
    }

    /// The scripts of `rows` that have no file: a link keeps their text.
    fn packed(
        &self,
        service: &str,
        links: Option<&LinkEnforcement>,
        rows: &[usize],
    ) -> HashSet<usize> {
        packed_link_scripts(&self.document, service, links, rows)
    }

    fn above(&self, row: usize, levels: usize) -> Option<usize> {
        (0..levels).try_fold(row, |row, _| self.document.instances[row].parent_index)
    }
}

/// One instance to move: from where it stands to its new place.
struct Step {
    id: String,
    from: Place,
    to: Place,
}

impl Stores<'_> {
    fn file(&self, service: &str) -> PathBuf {
        service_settings_path(&self.source.join(service))
    }

    fn is_synced(&self, file: &Path) -> bool {
        let file = file.strip_prefix(self.root);
        file.is_ok_and(|file| self.synced.hashes.contains_key(file))
    }

    fn store(&mut self, service: &str) -> Result<&mut Store> {
        if !self.read.contains_key(service) {
            let file = self.file(service);
            let document = if file.is_file() {
                SettingsBytecode::read_structure_file(&file)?
            } else {
                SettingsBytecode {
                    version: SETTINGS_BINARY_VERSION,
                    instances: Vec::new(),
                }
            };
            self.read.insert(service.to_string(), Store::new(document));
        }
        Ok(self.read.get_mut(service).expect("the store is read above"))
    }

    /// The store of `service` as the last sync left it, or as the files hold
    /// it where no copy of that is kept.
    fn last(&mut self, service: &str) -> Result<&mut Store> {
        if !self.last.contains_key(service) {
            let file = self.file(service);
            let kept = self.synced.kept(file.strip_prefix(self.root)?);
            let document = match kept {
                Some(bytes) => SettingsBytecode::decode_structure(&bytes)?,
                None => self.store(service)?.document.clone(),
            };
            self.last.insert(service.to_string(), Store::new(document));
        }
        Ok(self.last.get_mut(service).expect("the store is read above"))
    }

    /// Where the files hold the script the last sync left as `id` in
    /// `service`: a move the last sync has not sent may have taken it
    /// elsewhere.
    fn now_at(&mut self, service: &str, id: &str) -> Result<Option<Place>> {
        let others = services(self.source)?;
        let others = others.into_iter().filter(|other| other != service);
        for service in std::iter::once(service.to_string()).chain(others) {
            let folder = self.source.join(&service);
            self.store(&service)?;
            let store = &self.read[&service];
            let Some(&row) = store.rows.get(id).filter(|row| store.is_script(**row)) else {
                continue;
            };
            if store
                .packed(&service, self.links.as_ref(), &[row])
                .contains(&row)
            {
                return Ok(None);
            }
            let path = selected_editor_source_paths(&store.document, &service, &folder, &[row]);
            let path = path.into_iter().flatten().next();
            return Ok(path.and_then(|path| script_place(self.source, &path)));
        }
        Ok(None)
    }

    /// The scripts of `service` whose files are gone from where its store has
    /// them, which the last sync may have left elsewhere.
    fn left_behind(
        &mut self,
        service: &str,
        on_disk: &HashMap<String, &PathBuf>,
    ) -> Result<Vec<Script>> {
        let folder = self.source.join(service);
        self.store(service)?;
        let store = &self.read[service];
        let rows = (0..store.document.instances.len()).filter(|row| store.is_script(*row));
        let rows = rows.collect::<Vec<_>>();
        let paths = selected_editor_source_paths(&store.document, service, &folder, &rows);
        let mut left = (rows.into_iter().zip(paths))
            .filter_map(|(row, path)| Some((row, script_place(self.source, &path?)?)))
            .filter(|(_, at)| !on_disk.contains_key(&place_key(at)))
            .collect::<Vec<_>>();
        let rows = left.iter().map(|(row, _)| *row).collect::<Vec<_>>();
        let packed = store.packed(service, self.links.as_ref(), &rows);
        left.retain(|(row, _)| !packed.contains(row));
        let mut scripts = Vec::new();
        for (row, at) in left {
            let store = self.store(service)?;
            let id = store.id(row).to_string();
            let holds = !store.children[row].is_empty();
            let mut was = None;
            for service in services(self.source)? {
                let row = self.last(&service)?.rows.get(&id).copied();
                was = was.or(row.map(|row| Row {
                    service,
                    row,
                    now: false,
                }));
            }
            let digest = match &was {
                Some(Row { service, row, .. }) => {
                    let folder = self.source.join(service);
                    let last = &self.last(service)?.document;
                    let path = selected_editor_source_paths(last, service, &folder, &[*row]);
                    let path = path.into_iter().flatten().next();
                    let path = path
                        .as_deref()
                        .and_then(|path| path.strip_prefix(self.root).ok());
                    path.and_then(|path| self.synced.hashes.get(path)).cloned()
                }
                None => None,
            };
            scripts.push(Script {
                was,
                from: at.clone(),
                id,
                at,
                holds,
                digest: digest.unwrap_or_default(),
            });
        }
        Ok(scripts)
    }

    fn moved_scripts(
        &mut self,
        gone: &[(&PathBuf, &String)],
        on_disk: &[PathBuf],
        edited: &BTreeSet<String>,
        whole: bool,
        bridge: Option<&BridgeServer>,
    ) -> Result<(Vec<Move>, Vec<NewFile>, Vec<Script>)> {
        let mut places = HashMap::new();
        let mut files = Vec::new();
        // A script file where the store has a folder, as a move of what is
        // below it made one: that becomes the script.
        let mut over_folders = Vec::new();
        for path in on_disk {
            let Some(at) = script_place(self.source, path) else {
                continue;
            };
            let synced = self.is_synced(path);
            let synced_as = || other_file_form(path).is_some_and(|other| self.is_synced(&other));
            if self.away.contains(&at[0]) && (synced || synced_as()) {
                continue;
            }
            let store = self.store(&at[0])?;
            let row = store.at(&at);
            let script = row.is_some_and(|row| store.is_script(row));
            if (!synced || edited.contains(&at[0])) && !script {
                let new = if row.is_some() {
                    &mut over_folders
                } else {
                    &mut files
                };
                new.push(NewFile {
                    path: path.clone(),
                    at,
                    bytes: fs::read(path)?,
                });
            } else {
                places.insert(place_key(&at), path);
            }
        }
        let mut scripts = Vec::new();
        let mut unknown = Vec::new();
        let mut respelled = BTreeMap::new();
        for (path, digest) in gone {
            let Some(at) = script_place(self.source, &self.root.join(path)) else {
                continue;
            };
            let script = |store: &mut Store| {
                let row = store.at(&at).filter(|row| store.is_script(*row))?;
                Some((row, store.id(row).to_string()))
            };
            let last = script(self.last(&at[0])?);
            // A push that met a conflict sends a script to its new place and
            // leaves the copy of the store as it was.
            let now = last.is_none();
            let Some((row, id)) = last.or(script(self.store(&at[0])?)) else {
                continue;
            };
            let was = Some(Row {
                service: at[0].clone(),
                row,
                now,
            });
            let digest = (*digest).clone();
            if scripts.iter().any(|known: &Script| known.id == id) {
                continue;
            }
            let Some(now) = self.now_at(&at[0], &id)? else {
                unknown.push(Script {
                    was,
                    from: at.clone(),
                    id,
                    at,
                    holds: false,
                    digest,
                });
                continue;
            };
            match places.get(&place_key(&now)) {
                Some(path) => {
                    self.respell(&at, &now, path, &mut respelled)?;
                    self.followed.push(Followed {
                        from: at,
                        to: now,
                        file: (*path).clone(),
                    });
                }
                None => {
                    let store = self.store(&now[0])?;
                    let holds = store
                        .at(&now)
                        .is_some_and(|row| !store.children[row].is_empty());
                    scripts.push(Script {
                        was,
                        from: at,
                        id,
                        at: now,
                        holds,
                        digest,
                    });
                }
            }
        }
        if !respelled.is_empty() {
            self.batch(&json!(respelled.into_values().collect::<Vec<_>>()))?;
            self.read.clear();
        }
        for service in edited {
            for script in self.left_behind(service, &places)? {
                let same =
                    |known: &Script| (&known.id, &known.at[0]) == (&script.id, &script.at[0]);
                if !scripts.iter().any(same) {
                    scripts.push(script);
                }
            }
        }
        // A store that is gone may hold those that no other does.
        let (held, mut files) =
            (files.into_iter()).partition::<Vec<_>, _>(|file| self.away.contains(&file.at[0]));
        let paired = self.paired(&unknown, &held, bridge)?;
        for (script, file) in paired.found() {
            self.follow_file(script.from.clone(), file, whole)?;
        }
        let away = paired.left().0.into_iter().collect::<HashSet<_>>();
        let taken = paired.taken;
        let held = held.into_iter().zip(taken).filter(|(_, taken)| !taken);
        files.extend(held.map(|(file, _)| file));
        let paired = self.paired(&scripts, &files, bridge)?;
        let mut moves = Vec::new();
        for (script, file) in paired.found() {
            self.follow_file(script.from.clone(), file, whole)?;
            if self.away.contains(&file.at[0]) {
                continue;
            }
            moves.push(Move {
                at: script.at.clone(),
                to: file.at.clone(),
            });
        }
        let (gone, new) = paired.left();
        let gone = gone.into_iter().collect::<HashSet<_>>();
        let new = new.into_iter().collect::<HashSet<_>>();
        let gone = (scripts.into_iter().enumerate())
            .filter(|(script, _)| gone.contains(script))
            .map(|(_, script)| script);
        let new = (files.into_iter().enumerate())
            .filter(|(file, _)| new.contains(file))
            .map(|(_, file)| file);
        let mut new = new.collect::<Vec<_>>();
        if !whole {
            // One of a store that is gone may stand in a service that has its
            // own, where its file is a new script's.
            let away = (unknown.into_iter().enumerate())
                .filter(|(script, gone)| away.contains(script) && self.away.contains(&gone.at[0]));
            let away = away.map(|(_, script)| script).collect::<Vec<_>>();
            for (script, file) in self.paired(&away, &new, bridge)?.found() {
                self.follow_file(script.from.clone(), file, whole)?;
            }
        }
        new.extend(over_folders);
        Ok((moves, new, gone.collect()))
    }

    /// Notes the renames of the script that stood at `from`, and of what it is
    /// in, that changed no more than upper and lower case.
    fn respell(
        &mut self,
        from: &Place,
        now: &Place,
        file: &Path,
        renames: &mut BTreeMap<String, Value>,
    ) -> Result<()> {
        let Some(to) = script_place(self.source, file) else {
            return Ok(());
        };
        if place_key(from) != place_key(&to) {
            return Ok(());
        }
        let store = self.store(&now[0])?;
        for end in 2..=to.len() {
            let name = &to[end - 1];
            if let Some(row) = store.at(&now[..end]).filter(|_| *name != from[end - 1])
                && store.document.instances[row].name == from[end - 1]
            {
                let id = store.id(row).to_string();
                let rename = json!({ "op": "rename", "service": now[0], "path": id, "name": name });
                renames.insert(id, rename);
            }
        }
        Ok(())
    }

    /// Which of the new `files` each of the `scripts` whose file is gone became.
    fn paired<'a>(
        &mut self,
        scripts: &'a [Script],
        files: &'a [NewFile],
        bridge: Option<&BridgeServer>,
    ) -> Result<Paired<'a>> {
        let mut paired = Paired::new(scripts, files);
        paired.by_same_text();
        paired.by_folder();
        let (left, new) = paired.left();
        let mut known = HashSet::new();
        if let Some(bridge) = bridge.filter(|_| !left.is_empty() && !new.is_empty()) {
            let gone = left.iter().map(|script| &scripts[*script]);
            let texts = self.live_texts(bridge, &gone.collect::<Vec<_>>())?;
            paired.by_like_text(&texts);
            let texts = left.into_iter().zip(texts);
            known.extend(texts.filter_map(|(script, text)| text.map(|_| script)));
        }
        paired.by_name();
        paired.by_folder_left(&known);
        Ok(paired)
    }

    /// Notes that the script at `from` moved to `file`, which a push of the
    /// `whole` project refuses where the store there is gone.
    fn follow_file(&mut self, from: Place, file: &NewFile, whole: bool) -> Result<()> {
        let followed = Followed {
            from,
            to: file.at.clone(),
            file: file.path.clone(),
        };
        if whole && self.away.contains(&file.at[0]) {
            return Err(followed.refused((self.root, self.source)));
        }
        self.followed.push(followed);
        Ok(())
    }

    /// Refuses a push that would take from Studio what a store that is gone may
    /// hold now: an instance no store has that one of the `changed` had at the
    /// last sync, or a script whose file is `gone`.
    fn refuse_taken_along(&mut self, gone: &[Script], changed: &BTreeSet<String>) -> Result<()> {
        for service in services(self.source)? {
            self.store(&service)?;
        }
        let sent = gone.iter().find(|script| script.was.is_some());
        let mut left = sent.map(|script| script.from.clone());
        for service in changed {
            self.last(service)?;
            let last = &self.last[service].document;
            let has = |id| self.read.values().any(|store| store.rows.contains_key(id));
            let row = (last.instances.iter()).position(|row| !has(&row.settings_id));
            left = left.or(row.map(|row| names_to(last, row)));
        }
        let Some(left) = left else {
            return Ok(());
        };
        let away = self.away.iter().cloned().collect::<Vec<_>>();
        bail!(
            "{} was deleted or moved into a service whose store is gone: {}",
            left.join("/"),
            missing_store_message(&stores_not_there(self.root, self.source, &away))
        )
    }

    /// Where the files' stores have each of the scripts `gone`: a removal beside
    /// one can have given its folder another name.
    fn rows_of<'a>(
        &mut self,
        gone: &'a [Script],
    ) -> Result<BTreeMap<String, Vec<(usize, &'a Script)>>> {
        let mut services = BTreeMap::<String, Vec<_>>::new();
        for script in gone {
            let service = self.gone_to(&script.at).swap_remove(0);
            let store = self.store(&service)?;
            let row = store.rows.get(&script.id).copied();
            if let Some(row) = row.filter(|row| store.is_script(*row)) {
                services.entry(service).or_default().push((row, script));
            }
        }
        Ok(services)
    }

    /// Removes, as `rbx rm` does, the Folders whose folder went with the
    /// scripts `gone`, but for those that hold something else, and the scripts
    /// beside which others of their name take new numbers: of those that are
    /// `chosen`, where some are.
    fn remove_gone(&mut self, gone: &[Script], chosen: Option<&Chosen>) -> Result<()> {
        let mut ops = Vec::new();
        for (service, scripts) in self.rows_of(gone)? {
            let file = self.file(&service);
            let document = SettingsBytecode::read_file(&file)?;
            let rows = scripts.iter().map(|(row, _)| *row).collect::<Vec<_>>();
            let (went, _) = rows_that_went(&document, &service, &self.source.join(&service), &rows);
            let above = |row: usize| document.instances[row].parent_index;
            let topmost = |row: usize| {
                let above = std::iter::successors(Some(row), |row| above(*row));
                above.take_while(|row| went.contains(row)).last()
            };
            let mut beside = BTreeMap::<usize, BTreeMap<usize, bool>>::new();
            for (row, script) in scripts {
                let Some((top, parent)) = topmost(row).and_then(|top| Some((top, above(top)?)))
                else {
                    continue;
                };
                let named = chosen.is_none_or(|chosen| chosen.has(&script.at));
                *beside.entry(parent).or_default().entry(top).or_default() |= named;
                self.followed.push(Followed {
                    from: vec![service.clone()],
                    to: script.at.clone(),
                    file: file.clone(),
                });
            }
            let children = settings_children_by_parent(&document);
            for (parent, went) in beside {
                let stems = editor_child_stems(&document, &children[parent]).into_iter();
                let stems = stems
                    .map(|(row, stem, _)| (row, stem))
                    .collect::<HashMap<_, _>>();
                let left = children[parent]
                    .iter()
                    .filter(|row| !went.contains_key(row));
                let left = editor_child_stems(&document, &left.copied().collect::<Vec<_>>());
                let numbered = went.values().any(|named| *named)
                    && left.iter().any(|(row, stem, _)| stems[row] != *stem);
                let is_folder =
                    |row: usize| !is_lua_source_class(&document.instances[row].class_name);
                let went = went.into_iter();
                let went = went.filter(|(row, named)| numbered || *named && is_folder(*row));
                ops.extend(went.map(|(row, _)| {
                    let id = &document.instances[row].settings_id;
                    json!({ "op": "remove", "service": service, "path": id })
                }));
            }
        }
        if ops.is_empty() {
            return Ok(());
        }
        self.batch(&json!(ops))?;
        self.read.clear();
        Ok(())
    }

    fn add_and_remove(&mut self, new: &[NewFile], gone: &[Script]) -> Result<()> {
        let mut services = BTreeMap::<String, (Vec<&NewFile>, Vec<String>)>::new();
        for file in new {
            services.entry(file.at[0].clone()).or_default().0.push(file);
        }
        for (service, gone) in self.rows_of(gone)? {
            let ids = gone.into_iter().map(|(_, script)| script.id.clone());
            services.entry(service).or_default().1.extend(ids);
        }
        self.remove_with_references(&services)?;
        for (service, (files, gone)) in services {
            let store = self.file(&service);
            if !store.is_file() {
                continue;
            }
            let held = self.store(&service)?;
            let emptied = gone.iter().filter_map(|id| held.rows.get(id).copied());
            let emptied = emptied.collect::<Vec<_>>();
            if files.is_empty() && emptied.is_empty() {
                continue;
            }
            let _lock = crate::bytecode::acquire_settings_file_lock(&store)?;
            let mut document = SettingsBytecode::read_file(&store)?;
            for row in emptied {
                change_class(&mut document.instances[row], "Folder");
            }
            self.restore(&mut document, &service, &files)?;
            let mut index = EditorDocumentIndex::new(&document);
            let reserved = self.last(&service)?.rows.keys().cloned().collect();
            for file in files {
                if let Some(spec) = infer_editor_source_path_spec(self.source, &service, &file.path)
                {
                    ensure_editor_source_target_with_index(
                        &mut document,
                        &spec,
                        &reserved,
                        &mut index,
                    )?;
                }
            }
            write_store(&store, &document)?;
        }
        self.read.clear();
        Ok(())
    }

    /// Gives `document` back the scripts that the last sync left at `files`
    /// and no store holds now: Git can bring a store back from before them.
    fn restore(
        &mut self,
        document: &mut SettingsBytecode,
        service: &str,
        files: &[&NewFile],
    ) -> Result<()> {
        let mut lost = Vec::new();
        for file in files {
            let last = self.last(service)?;
            if let Some(row) = last.at(&file.at).filter(|row| last.is_script(*row)) {
                let id = last.id(row).to_string();
                if self.now_at(service, &id)?.is_none() {
                    lost.push(row);
                }
            }
        }
        let store = self.file(service);
        let kept = (!lost.is_empty()).then(|| store.strip_prefix(self.root));
        let Some(kept) = kept.transpose()?.and_then(|path| self.synced.kept(path)) else {
            return Ok(());
        };
        let last = settings_document(Some(&SnapshotEntry::File(kept)))?;
        let mut rows = (document.instances.iter().enumerate())
            .map(|(row, instance)| (instance.settings_id.clone(), row))
            .collect();
        for row in lost {
            super::kept_scripts::give_instance(document, &last, row, &mut rows);
        }
        Ok(())
    }

    /// Removes the scripts that hold nothing as `rbx rm` does: what refers to
    /// one refers to nothing then.
    fn remove_with_references(
        &mut self,
        gone: &BTreeMap<String, (Vec<&NewFile>, Vec<String>)>,
    ) -> Result<()> {
        let mut ops = Vec::new();
        for (service, (_, gone)) in gone {
            let store = self.store(service)?;
            let empty = |id: &&String| store.children[store.rows[*id]].is_empty();
            let empty = gone.iter().filter(empty);
            ops.extend(empty.map(|id| json!({ "op": "remove", "service": service, "path": id })));
        }
        if ops.is_empty() {
            return Ok(());
        }
        self.batch(&json!(ops))?;
        self.read.clear();
        Ok(())
    }

    /// Notes which of the `changed` stores took instances of another.
    fn follow_across(&mut self, changed: &BTreeSet<String>) -> Result<()> {
        for service in changed {
            self.last(service)?;
            self.store(service)?;
        }
        let documents = |stores: &mut HashMap<String, Store>| {
            (stores.drain())
                .filter(|(service, _)| changed.contains(service))
                .map(|(service, store)| (service, store.document))
                .collect()
        };
        let (last, now) = (documents(&mut self.last), documents(&mut self.read));
        for [from, to] in super::moves_across::crossed(&last, &now) {
            self.followed.push(Followed {
                file: self.file(&to),
                from: vec![from],
                to: vec![to],
            });
        }
        Ok(())
    }

    /// Where what stood at `place` stands after the moves.
    fn gone_to(&self, place: &Place) -> Place {
        let mut place = place.clone();
        for [from, to] in &self.went {
            if place.len() >= from.len() && place_key(&place[..from.len()]) == place_key(from) {
                place.splice(..from.len(), to.iter().cloned());
            }
        }
        place
    }

    fn batch(&mut self, ops: &Value) -> Result<()> {
        let resolve =
            |service: &str| -> Result<_> { Ok((self.file(service), service.to_string())) };
        let ops = parse_batch_ops(&ops.to_string())?;
        let mapped = MappedStores::default();
        let done = apply_store_batch(ops, &resolve, ScriptFiles::Moved, &mapped, false, true)?;
        for path in serde_json::from_value::<Vec<PathBuf>>(done.result["changedPaths"].clone())? {
            if let Some(mut at) = script_place(self.source, &path) {
                at.truncate(1);
                self.followed.push(Followed {
                    from: at.clone(),
                    to: at,
                    file: path,
                });
            }
        }
        Ok(())
    }

    fn settle_forms<'a>(&mut self, files: impl Iterator<Item = &'a PathBuf>) -> Result<()> {
        for path in files {
            let Some(at) = script_place(self.source, path) else {
                continue;
            };
            if self.away.contains(&at[0]) {
                continue;
            }
            let store = self.store(&at[0])?;
            let Some(row) = store.at(&at).filter(|row| store.is_script(*row)) else {
                continue;
            };
            let holds = !store.children[row].is_empty();
            let Some(form) = script_file_form(path, holds).filter(|form| !form.exists()) else {
                continue;
            };
            if holds {
                fs::create_dir_all(form.parent().context("A script file has a folder")?)?;
            }
            fs::rename(path, &form)?;
            if !holds {
                let _ = fs::remove_dir(path.parent().context("A script file has a folder")?);
            }
        }
        Ok(())
    }

    fn live_texts(
        &mut self,
        bridge: &BridgeServer,
        scripts: &[&Script],
    ) -> Result<Vec<Option<String>>> {
        let mut selected = Vec::new();
        for Row { service, row, now } in scripts.iter().filter_map(|script| script.was.as_ref()) {
            let store = if *now {
                self.store(service)?
            } else {
                self.last(service)?
            };
            let mut paths =
                build_editor_instance_paths_for_indices(&store.document, service, &[*row]);
            selected.push((
                service.clone(),
                paths.remove(row).context("A script has no path")?,
            ));
        }
        let mut texts = crate::editor::sync::live_source_texts(bridge, selected)?.into_iter();
        let text = |script: &&Script| script.was.as_ref().and_then(|_| texts.next().flatten());
        Ok(scripts.iter().map(text).collect())
    }

    /// Moves the folders that went as a whole and the other scripts, those
    /// first whose place no other move makes. Whether anything moved.
    fn follow(&mut self, moves: &mut Vec<Move>, tried: &mut HashSet<[String; 3]>) -> Result<bool> {
        let mut ways = BTreeMap::<[String; 2], (usize, Step)>::new();
        let scripts = (moves.iter().map(|moving| place_key(&moving.to))).collect::<HashSet<_>>();
        for moving in std::mem::take(moves) {
            let from = self.gone_to(&moving.at);
            let store = self.store(&from[0])?;
            let Some(row) = store.at(&from) else {
                continue;
            };
            let id = store.id(row).to_string();
            if self.store(&moving.to[0])?.at(&moving.to).is_some() {
                continue;
            }
            let step = match self.moved_folder(row, (&from, &moving.to), &scripts)? {
                Some(folder) => folder,
                None => Step {
                    id,
                    from,
                    to: moving.to.clone(),
                },
            };
            let ends = [&step.from, &step.to].map(|place| place_key(place));
            ways.entry(ends).or_insert((0, step)).0 += 1;
            moves.push(moving);
        }
        // A folder goes where most of its scripts went, and one folder there.
        let mut ways = ways.into_values().collect::<Vec<_>>();
        ways.sort_by_key(|(scripts, _)| std::cmp::Reverse(*scripts));
        let (mut from, mut to) = (HashSet::new(), HashSet::new());
        let mut steps = ways.into_iter().map(|(_, step)| step).collect::<Vec<_>>();
        steps.retain(|step| {
            let ends = (place_key(&step.from), place_key(&step.to));
            !from.contains(&ends.0) && !to.contains(&ends.1) && {
                from.insert(ends.0);
                to.insert(ends.1)
            }
        });
        let below = |place: &Place, others: &HashSet<String>| {
            (1..place.len()).any(|end| others.contains(&place_key(&place[..end])))
        };
        steps.retain(|step| !below(&step.to, &to));
        let from = steps.iter().map(|step| place_key(&step.from));
        let from = from.collect::<HashSet<_>>();
        steps.retain(|step| !below(&step.from, &from));
        self.apply(steps, tried)
    }

    /// The highest folder above the script at `row` that went as a whole:
    /// its directory is gone, nothing stands at its new place and the names
    /// below are the same.
    fn moved_folder(
        &mut self,
        row: usize,
        (from, to): (&Place, &Place),
        scripts: &HashSet<String>,
    ) -> Result<Option<Step>> {
        let most = same_ends(from, to).0.min(from.len().min(to.len()) - 2);
        for levels in (1..=most).rev() {
            let (from, to) = (&from[..from.len() - levels], &to[..to.len() - levels]);
            if self.source.join(from.iter().collect::<PathBuf>()).is_dir()
                || scripts.contains(&place_key(to))
                || self.store(&to[0])?.at(to).is_some()
            {
                continue;
            }
            let store = self.store(&from[0])?;
            let Some(folder) = store.above(row, levels) else {
                continue;
            };
            if !store.is_script(folder) {
                return Ok(Some(Step {
                    id: store.id(folder).to_string(),
                    from: from.to_vec(),
                    to: to.to_vec(),
                }));
            }
        }
        Ok(None)
    }

    fn apply(&mut self, steps: Vec<Step>, tried: &mut HashSet<[String; 3]>) -> Result<bool> {
        let mut ops = Vec::new();
        let mut made = HashMap::new();
        for Step { id, from, to } in steps {
            let (service, name) = (&to[0], &to[to.len() - 1]);
            let folder = &to[..to.len() - 1];
            let stays = place_key(folder) == place_key(&from[..from.len() - 1]);
            let first = |what: &str, tried: &mut HashSet<_>| {
                tried.insert([what.to_string(), id.clone(), place_key(&to)])
            };
            let mut now = from[from.len() - 1].clone();
            if normalized_child_stem_key(name) != place_key(&from[from.len() - 1..])
                && first("rename", tried)
            {
                now.clone_from(name);
                ops.push(json!({ "op": "rename", "service": from[0], "path": id, "name": name }));
            }
            if stays || !first("move", tried) {
                let stands = [&from[..from.len() - 1], &[now]].concat();
                self.went.push([from, stands]);
                continue;
            }
            let parent = self.folder(folder, [&from[0], &id], &mut made, &mut ops)?;
            ops.push(json!({
                "op": "move",
                "service": from[0],
                "path": id,
                "into": service,
                "parent": parent,
            }));
            self.went.push([from.clone(), [folder, &[now]].concat()]);
        }
        if ops.is_empty() {
            return Ok(false);
        }
        self.batch(&json!(ops))?;
        self.read.clear();
        Ok(true)
    }

    /// The folder at `place` as an op names it; `ops` gains the folders that
    /// are missing on the way to it, as is one where `moving` stands, an
    /// instance by its service and id.
    fn folder(
        &mut self,
        place: &[String],
        moving: [&str; 2],
        made: &mut HashMap<String, String>,
        ops: &mut Vec<Value>,
    ) -> Result<String> {
        if let Some(reference) = made.get(&place_key(place)) {
            return Ok(reference.clone());
        }
        let store = self.store(&place[0])?;
        if let Some(row) = (store.at(place)).filter(|row| [&place[0], store.id(*row)] != moving) {
            return Ok(store.id(row).to_string());
        }
        let [above @ .., name] = place else {
            bail!("A place names its service");
        };
        if above.is_empty() {
            let file = self.file(name);
            write_store(&file, &new_store_document(&file, name)?)?;
            self.read.remove(name);
            return self.folder(place, moving, made, ops);
        }
        let parent = self.folder(above, moving, made, ops)?;
        let reference = format!("folder{}", made.len());
        ops.push(json!({
            "op": "add",
            "service": place[0],
            "parent": parent,
            "name": name,
            "class": "Folder",
            "ref": reference,
        }));
        let reference = format!("#{reference}");
        made.insert(place_key(place), reference.clone());
        Ok(reference)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::support::{project_dir, settings_instance};

    #[test]
    fn a_rename_in_upper_and_lower_case_alone_renames_the_instances() -> Result<()> {
        let root = project_dir("case-only-moves");
        let source = root.join("src");
        let store = service_settings_path(&source.join("ReplicatedStorage"));
        write_store(&store, &new_store_document(&store, "ReplicatedStorage")?)?;
        let mut document = SettingsBytecode::read_file(&store)?;
        for (name, class, parent) in [("Box", "Folder", 0), ("Shop", "ModuleScript", 1)] {
            (document.instances).push(settings_instance(name, name, class, Some(parent)));
        }
        write_store(&store, &document)?;
        let file = source.join("ReplicatedStorage/box/shop.luau");
        crate::system::files::atomic_write_file(&file, b"return 1")?;
        let place = PathBuf::from("src/ReplicatedStorage/Box/Shop.luau");
        let synced = SyncedFiles {
            hashes: Arc::new(BTreeMap::from([(place.clone(), sha256_hex(b"return 1"))])),
            ..Default::default()
        };
        follow_moves((&root, &source), &synced, None, Reach::Moves)?;
        let document = SettingsBytecode::read_file(&store)?;
        let names = document.instances[1..]
            .iter()
            .map(|row| (&*row.settings_id, &*row.name));
        assert_eq!(
            names.collect::<Vec<_>>(),
            [("Box", "box"), ("Shop", "shop")]
        );

        #[cfg(target_os = "linux")]
        for twin in [
            "src/ReplicatedStorage/box/Shop.luau",
            "src/ReplicatedStorage/Box/A.luau",
        ] {
            refuse_twins(&root, [file.clone()].iter())?;
            let twin = root.join(twin);
            crate::system::files::atomic_write_file(&twin, b"return 1")?;
            for path in [&twin, &file] {
                let refused = refuse_twins(&root, [path.clone()].iter()).unwrap_err();
                assert!(refused.to_string().contains("only in upper and lower case"));
            }
            refuse_twins(&root, [source.join("ReplicatedStorage/Beside.luau")].iter())?;
            fs::remove_file(&twin)?;
            let _ = fs::remove_dir(source.join("ReplicatedStorage/Box"));
        }
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn files_beside_a_deleted_one_of_their_name_take_the_numbers_of_their_scripts() -> Result<()> {
        let service = "src/ReplicatedStorage";
        let [first, other] = ["Q.luau", "Other.luau"].map(|name| PathBuf::from(service).join(name));
        let all = ["Q1", "Q2", "Q3", "Q4", "D1", "A", "D2", "B"];
        for (chosen, rows, files) in [
            (Some(&other), &all[..], ["Q_2", "Q_4", "D/A", "D_2/B"]),
            (
                Some(&first),
                &["Q2", "Q4", "D1", "A", "D2", "B"],
                ["Q", "Q_2", "D/A", "D_2/B"],
            ),
            (
                None,
                &["Q2", "Q4", "D1", "A", "D2", "B"],
                ["Q", "Q_2", "D/A", "D_2/B"],
            ),
        ] {
            let root = project_dir("numbered-files");
            let source = root.join("src");
            let store = service_settings_path(&source.join("ReplicatedStorage"));
            write_store(&store, &new_store_document(&store, "ReplicatedStorage")?)?;
            let mut document = SettingsBytecode::read_file(&store)?;
            for id in all {
                let (name, class, parent) = match id {
                    "A" => (id, "ModuleScript", 5),
                    "B" => (id, "ModuleScript", 7),
                    _ if id.starts_with('D') => ("D", "Folder", 0),
                    _ => ("Q", "ModuleScript", 0),
                };
                (document.instances).push(settings_instance(id, name, class, Some(parent)));
            }
            write_store(&store, &document)?;
            let held = [("Q_2", "Q2"), ("Q_4", "Q4"), ("D/A", "A"), ("D_2/B", "B")];
            let mut hashes = BTreeMap::new();
            for (file, id) in held.into_iter().chain([("Q", "Q1"), ("Q_3", "Q3")]) {
                let file = PathBuf::from(format!("{service}/{file}.luau"));
                if !["Q1", "Q3"].contains(&id) {
                    crate::system::files::atomic_write_file(&root.join(&file), id.as_bytes())?;
                }
                hashes.insert(file, sha256_hex(id.as_bytes()));
            }
            let synced = SyncedFiles {
                hashes: Arc::new(hashes),
                ..Default::default()
            };
            let folders = (&*root, &*source);
            let chosen = chosen.map(|path| Chosen::new(folders, std::slice::from_ref(path)));
            let reach = chosen.as_ref().map_or(Reach::Whole, Reach::Some);
            follow_moves(folders, &synced, None, reach)?;
            let document = SettingsBytecode::read_file(&store)?;
            let ids = document.instances[1..].iter().map(|row| &*row.settings_id);
            assert_eq!(ids.collect::<Vec<_>>(), rows);
            let names = script_files(&source)?.len();
            assert_eq!(names, files.len());
            for (file, id) in files.iter().zip(["Q2", "Q4", "A", "B"]) {
                let text = fs::read_to_string(root.join(format!("{service}/{file}.luau")))?;
                assert_eq!(text, id, "{file}");
            }
            fs::remove_dir_all(root)?;
        }
        Ok(())
    }

    #[test]
    fn a_folder_that_went_with_its_scripts_goes_unless_it_holds_more() -> Result<()> {
        let left = ["Holder", "Value", "D", "Tagged", "C", "Open", "E"];
        let service = PathBuf::from("src/ReplicatedStorage");
        let all = Chosen::new((Path::new(""), Path::new("src")), &[service]);
        for (reach, left) in [
            (Reach::Some(&all), &left[..]),
            (Reach::Whole, &["Holder", "Value", "Tagged", "Open"]),
        ] {
            let root = project_dir("folders-that-went");
            let source = root.join("src");
            let store = service_settings_path(&source.join("ReplicatedStorage"));
            write_store(&store, &new_store_document(&store, "ReplicatedStorage")?)?;
            let mut document = SettingsBytecode::read_file(&store)?;
            for (name, class, parent) in [
                ("Bare", "Folder", 0),
                ("Deep", "Folder", 1),
                ("A", "ModuleScript", 2),
                ("B", "ModuleScript", 1),
                ("Holder", "Folder", 0),
                ("Value", "StringValue", 5),
                ("D", "ModuleScript", 5),
                ("Tagged", "Folder", 0),
                ("C", "ModuleScript", 8),
                ("Open", "Folder", 0),
                ("E", "ModuleScript", 10),
            ] {
                (document.instances).push(settings_instance(name, name, class, Some(parent)));
            }
            document.instances[1].properties.insert(
                "ExplorerIconContent".into(),
                json!({ "_type": "Content", "value": "" }),
            );
            document.instances[8]
                .attributes
                .insert("Owner".into(), json!("Ann"));
            write_store(&store, &document)?;
            fs::create_dir_all(source.join("ReplicatedStorage/Open"))?;
            let gone = ["Bare/Deep/A", "Bare/B", "Holder/D", "Tagged/C", "Open/E"];
            let gone = gone.map(|script| format!("src/ReplicatedStorage/{script}.luau").into());
            let synced = SyncedFiles {
                hashes: Arc::new(gone.map(|path| (path, sha256_hex(b"return 1"))).into()),
                ..Default::default()
            };
            follow_moves((&root, &source), &synced, None, reach)?;
            let document = SettingsBytecode::read_file(&store)?;
            let names = document.instances[1..].iter().map(|row| &*row.name);
            assert_eq!(names.collect::<Vec<_>>(), left);
            fs::remove_dir_all(root)?;
        }
        Ok(())
    }
}
