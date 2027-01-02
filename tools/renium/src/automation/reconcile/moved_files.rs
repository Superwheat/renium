use std::cell::RefCell;

use super::common_state::PlacesTaken;
use super::file_edits::{digests_of, held_at_last_sync};
use super::moves_across::names_to;
use super::*;
use crate::bytecode::add_batch::{apply_store_batch, new_store_document, parse_batch_ops};
use crate::bytecode::target::MappedStores;
use crate::bytecode::{FileIsBack, ScriptFiles, apply_file_mutations, write_store};
use crate::editor::document::{
    EditorDocumentIndex, change_class, ensure_editor_source_target_with_index,
};
use crate::editor::paths::{
    class_in_place, has_own_text, infer_editor_source_path_spec_in_service, kind_in_place,
    name_in_place, named_source_path_spec, packed_link_enforcement, packed_link_scripts, part_key,
    place_key, script_of_folder, script_place, selected_editor_source_paths, with_class_in_place,
};
use crate::editor::twins::{self, Namesakes, Sibling};
use crate::project::package_links::LinkEnforcement;
use crate::project::storage;
use crate::settings::bytecode::property_edit::read_for_structural_edit;
use crate::settings::bytecode::{HeldRows, for_each_reference};
use crate::settings::equivalence::is_as_new;
use crate::settings::tree::{
    editor_child_stems, editor_service_root_index, settings_children_by_parent,
};
use crate::snapshot::export::is_store_path;
use crate::system::files::{
    absolutize_for_daemon, case_folded_path_key, make_folder, normalized_child_stem_key, path_key,
    sanitize_name, unique_child_stem,
};

/// Where an instance stands: the name `Folders` has for the folder of its
/// store and the file names from there to it.
type Place = Vec<String>;

/// The folders whose scripts have a store of their own: that of a service by
/// its name, and one the project maps below a service by its path.
struct Folders<'a> {
    root: &'a Path,
    source: &'a Path,
    named: BTreeMap<String, PathBuf>,
    names: HashMap<String, String>,
    /// What each folder asked for is in.
    inside: RefCell<HashMap<PathBuf, Option<Inside>>>,
}

/// Where a folder is: how far above it the folder of a store is, itself or
/// one it is in, the key that has in `Folders::names`, and how the script files
/// in it are named.
#[derive(Clone)]
struct Inside {
    levels: usize,
    key: String,
    naming: Arc<config::ProjectScriptNaming>,
}

impl<'a> Folders<'a> {
    fn of(root: &'a Path, source: &'a Path) -> Result<Self> {
        let mut folders = Self {
            root,
            source,
            named: BTreeMap::new(),
            names: HashMap::new(),
            inside: RefCell::default(),
        };
        for folder in storage::service_directories(source)? {
            folders.add(&service_settings_path(&folder));
        }
        for (_, store) in storage::mapped_stores(root) {
            folders.add(&store);
        }
        Ok(folders)
    }

    /// Adds the folder of the scripts of `store` and returns its name.
    fn add(&mut self, store: &Path) -> Option<String> {
        let folder = storage::source_directory(store);
        let below = folder.strip_prefix(absolutize_for_daemon(self.root)).ok()?;
        let folder = self.root.join(below);
        let name = match &storage::names_above(store)[..] {
            [] => storage::store_service_name(store)?,
            _ => path_key(&folder),
        };
        self.inside.get_mut().clear();
        let name = self.names.entry(path_key(&folder)).or_insert(name);
        (self.named.entry(name.clone())).or_insert(folder);
        Some(name.clone())
    }

    fn script_files(&self) -> Vec<PathBuf> {
        let outer = self.named.values();
        let outer = outer.filter(|folder| self.above(folder).is_none());
        let outer = outer.cloned().collect::<Vec<_>>();
        crate::automation::tools::script_files_below(self.source, &outer)
    }

    /// Where the folder of `path` is.
    fn inside(&self, path: &Path) -> Option<Inside> {
        let folder = path.parent()?;
        if let Some(found) = self.inside.borrow().get(folder) {
            return found.clone();
        }
        let above = folder.ancestors().take_while(|above| *above != self.root);
        let mut keys = above.map(path_key).enumerate();
        let found = keys.find(|(_, key)| self.names.contains_key(key));
        let found = found.map(|(levels, key)| Inside {
            levels,
            key,
            naming: config::cached_script_naming(folder),
        });
        let mut inside = self.inside.borrow_mut();
        inside.insert(folder.to_path_buf(), found.clone());
        found
    }

    /// The innermost of the folders that `path` is in, and its name.
    fn above<'p>(&self, path: &'p Path) -> Option<(&'p Path, &String)> {
        let Inside { levels, key, .. } = self.inside(path)?;
        Some((path.ancestors().nth(levels + 1)?, &self.names[&key]))
    }

    /// Where the script of the file at `path` stands.
    fn place(&self, path: &Path) -> Option<Place> {
        let Inside {
            levels,
            key,
            naming,
        } = self.inside(path)?;
        let (folder, name) = (path.ancestors().nth(levels + 1)?, &self.names[&key]);
        let spec = named_source_path_spec(&naming, folder, name, path)?;
        let last = spec.place_name();
        let names = std::iter::once(name.clone()).chain(spec.parent_components);
        Some(names.chain([last]).collect())
    }

    /// The folders gone from the disk where the last sync had files, each after
    /// the one it is in: below those the project maps, and with `services` below
    /// those of the services too. `files` are the scripts on disk.
    fn gone_since(
        &self,
        synced: &SyncedFiles,
        files: &[PathBuf],
        services: bool,
    ) -> BTreeSet<PathBuf> {
        let outer = (self.named.iter()).filter(|(name, folder)| {
            if **name == path_key(folder) {
                folder.is_dir()
            } else {
                services
            }
        });
        let outer = outer.map(|(_, folder)| folder).collect::<Vec<_>>();
        if outer.is_empty() {
            return BTreeSet::new();
        }
        let there = files.iter().filter_map(|path| path.parent());
        let there = there.collect::<HashSet<_>>();
        let held = synced.hashes.keys().filter_map(|path| path.parent());
        let held = held.chain(synced.folders.iter().map(PathBuf::as_path));
        (held.collect::<BTreeSet<_>>().into_iter())
            .map(|folder| self.root.join(folder))
            .filter(|folder| !there.contains(&**folder))
            .filter(|folder| outer.iter().any(|outer| folder.starts_with(outer)))
            .flat_map(|folder| {
                let gone = folder.ancestors().take_while(|folder| !folder.exists());
                gone.map(Path::to_path_buf).collect::<Vec<_>>()
            })
            .collect()
    }

    fn list(&self) -> Vec<String> {
        self.named.keys().cloned().collect()
    }

    fn path(&self, place: &[String]) -> PathBuf {
        let names = place[1..].iter().map(|name| name_in_place(name));
        self.named[&place[0]].join(names.collect::<PathBuf>())
    }

    fn store(&self, name: &str) -> PathBuf {
        service_settings_path(&self.named[name])
    }
}

/// The stores the last sync had and the files lost, from the project's root.
fn lost_since<'a>(root: &Path, synced: &'a SyncedFiles) -> impl Iterator<Item = &'a PathBuf> {
    let stores = synced.hashes.keys().filter(|path| is_store_path(path));
    let lost = stores.filter(|store| !root.join(store).exists());
    still_gone(root, lost.collect()).into_iter()
}

fn names_of(path: &Path) -> Place {
    let names = path.components();
    let names = names.map(|name| name.as_os_str().to_string_lossy().into_owned());
    names.collect()
}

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

/// A script file that stands elsewhere than the last sync left it, the store
/// of a service that took instances of another, or that of a folder gone from
/// the disk: the names from the project's root to where it stood and stands,
/// and the stores there. A file that took another name along with what moved or
/// went beside it has no names.
pub(crate) struct Followed {
    from: Place,
    to: Place,
    stores: [PathBuf; 2],
    file: PathBuf,
}

impl Followed {
    /// Whether the last sync had a script where it stands now: Studio then has
    /// that one beside the one it was.
    pub(super) fn stood_there(&self, root: &Path, synced: &SyncedFiles) -> bool {
        (self.file.strip_prefix(root)).is_ok_and(|file| synced.hashes.contains_key(file))
    }

    /// Why a push does not send a script that moved into a service whose
    /// store is gone: Studio's instance would lose what a file does not hold.
    fn refused(&self, root: &Path) -> anyhow::Error {
        let [file, store] =
            [&self.file, &self.stores[1]].map(|path| path.strip_prefix(root).unwrap_or(path));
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
    /// The service whose store is gone that the script left, and its id there.
    was: Option<[String; 2]>,
}

struct Store {
    /// Whether each file of one name is an instance.
    apart: bool,
    folder: PathBuf,
    document: Arc<SettingsBytecode>,
    children: Vec<Vec<usize>>,
    stems: HashMap<usize, HashMap<String, usize>>,
    named: HashMap<usize, Namesakes>,
    /// Where `at` last found what is above a script.
    above: Option<(Place, usize)>,
    rows: Arc<AHashMap<String, usize>>,
}

struct Stores<'a> {
    root: &'a Path,
    folders: Folders<'a>,
    synced: &'a SyncedFiles,
    /// The project is built before it goes to Studio: its stores hold only
    /// what no file says, so a script may have no instance there.
    staged: bool,
    /// The script files found, and those this wrote since.
    on_disk: Vec<PathBuf>,
    /// The folders whose store the files lost: what it held is not known
    /// then, and its scripts stay as they are.
    away: HashSet<String>,
    links: Option<LinkEnforcement>,
    read: HashMap<String, Store>,
    /// What the last batch wrote, for the next to read it.
    written: HashMap<PathBuf, Vec<u8>>,
    last: HashMap<String, Store>,
    followed: &'a mut Vec<Followed>,
    /// The places of the script files, and of those whose instance stood there
    /// before this moved any.
    files: HashSet<String>,
    stood: HashSet<String>,
    /// The instances this moved, from where to where, in order.
    went: Vec<[Place; 2]>,
}

/// The places a push names with its paths, from the project's root: scripts and
/// folders.
#[derive(PartialEq)]
pub(crate) struct Chosen(BTreeSet<String>);

impl Chosen {
    pub(crate) fn new(root: &Path, paths: &[PathBuf]) -> Self {
        let place = |path: &PathBuf| {
            let mut path = absolutize_under(root, path);
            if is_source_path(&path) {
                return script_place(root, &path);
            }
            if is_store_path(&path) {
                path = storage::source_directory(&path);
            }
            path.strip_prefix(root).ok().map(names_of)
        };
        let places = paths.iter().filter_map(place);
        Self(places.map(|place| place_key(&place)).collect())
    }

    fn has(&self, place: &Place) -> bool {
        (0..=place.len()).any(|end| self.0.contains(&place_key(&place[..end])))
    }

    /// Whether the push names the folder at `place` or something in it.
    fn has_folder(&self, place: &Place) -> bool {
        let below = format!("{}\0", place_key(place));
        self.has(place) || self.0.iter().any(|chosen| chosen.starts_with(&below))
    }
}

/// How much of the files a command brings its stores in line with.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Reach<'a> {
    /// The scripts that moved.
    Moves,
    /// Those and what is gone of the places a push of some files names and
    /// takes more than its own file along: folders that went with their
    /// scripts, scripts beside which others of their name take new numbers, and
    /// those that went along with a moved one they were in.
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

/// `follow_moved_files` before a pull. Also answers whether the stores have an
/// instance elsewhere than at the last sync.
pub(crate) fn follow_before_pull(
    context: &BoundContext,
    bridge: &BridgeServer,
    synced: &SyncedFiles,
) -> Result<(Vec<Followed>, bool)> {
    let folders = (Path::new(&context.root), Path::new(&context.source));
    follow_all_moves(folders, synced, Some(bridge), Reach::Moves, &mut Vec::new())
}

/// `follow_moved_files` before the files are compared with Studio as a whole.
/// The stores gain an instance for each script file another tool added too and
/// lose that of each it removed, or have a folder in its place where it holds
/// instances, so all go along with what either side did to the folders above.
/// Answers which files of the last sync were gone, from the project's root.
pub(crate) fn place_script_files(
    context: &BoundContext,
    bridge: &BridgeServer,
    synced: &SyncedFiles,
    replaces: bool,
) -> Result<Vec<PathBuf>> {
    let folders = (Path::new(&context.root), Path::new(&context.source));
    let reach = if replaces {
        Reach::Replacing
    } else {
        Reach::Whole
    };
    let mut gone = Vec::new();
    follow_all_moves(folders, synced, Some(bridge), reach, &mut gone)?;
    Ok(gone)
}

/// What `lock` takes for an edit of the stores at `settings_files`, all of one
/// project, after `follow_moved_files`: the edit would drop the
/// instances whose files are gone. The files are looked at under the locks, so
/// what was listed for that still stands for the edit. Where some may have
/// moved the locks are given back first: what follows them takes its own.
pub(crate) fn locked_in_line<T>(
    settings_files: &[&Path],
    lock: impl Fn() -> Result<T>,
) -> Result<T> {
    let locked = lock()?;
    let Some(settings_file) = settings_files.first() else {
        return Ok(locked);
    };
    let Some(files) = OutOfLine::of(settings_file)? else {
        return Ok(locked);
    };
    drop(locked);
    files.follow(settings_files)?;
    lock()
}

/// A project whose script files may have moved since the last command.
struct OutOfLine {
    root: PathBuf,
    source: PathBuf,
    now: InLine,
}

impl OutOfLine {
    /// None where the files stand as the last command left them, and where the
    /// project was never synced.
    fn of(settings_file: &Path) -> Result<Option<Self>> {
        let Some(loaded) = config::try_load_project(None, settings_file.parent())? else {
            return Ok(None);
        };
        let source = absolutize_under(&loaded.root, &loaded.project.source_root);
        let now = InLine::now(&loaded.root, &source)?;
        if now.is_kept() {
            IN_LINE.set(Some(now));
            return Ok(None);
        }
        let root = loaded.root;
        Ok(latest_record(&root).map(|_| Self { root, source, now }))
    }

    /// Refuses an edit that would drop the instance of a script which waits for
    /// the store of the service it moved to.
    fn follow(self, settings_files: &[&Path]) -> Result<()> {
        let Some(synced) = latest_sync(&self.root)? else {
            return Ok(());
        };
        IN_LINE.set(Some(self.now.clone()));
        // What the running command sends is all that its own entry holds.
        let _command = crate::app::context::run_as("mv");
        let folders = (&*self.root, &*self.source);
        let followed = follow_moves(folders, &synced, None, Reach::Moves)?;
        let key = |path: &Path| path_key(&absolutize_for_daemon(path));
        let edited = settings_files.iter().map(|file| key(file));
        let edited = edited.collect::<HashSet<_>>();
        let lost = lost_since(&self.root, &synced).map(|store| key(&self.root.join(store)));
        let lost = lost.collect::<HashSet<_>>();
        let waits = |moved: &&Followed| {
            edited.contains(&key(&moved.stores[0])) && lost.contains(&key(&moved.stores[1]))
        };
        if let Some(moved) = followed.iter().find(waits) {
            return Err(moved.refused(&self.root));
        }
        IN_LINE.take().unwrap_or(self.now).keep();
        Ok(())
    }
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
        let [root, source] = [root, source].map(absolutize_for_daemon);
        let folders = Folders::of(&root, &source)?;
        let scripts = folders.script_files();
        let mut now = Self {
            state: root.join(".renium").join(RECORD_DIR).join("in-line"),
            scripts: scripts.iter().map(|path| path_key(path)).collect(),
            stores: BTreeMap::new(),
        };
        now.look(folders.named.keys().map(|name| folders.store(name)));
        Ok(now)
    }

    fn look(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        for path in paths {
            let key = path_key(&absolutize_for_daemon(&path));
            if is_source_path(&path) {
                self.scripts.remove(&key);
                self.scripts.extend(path.is_file().then_some(key));
            } else if is_store_path(&path) {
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
        now.look(paths.filter(|path| is_store_path(path)).cloned());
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

/// The files are looked at again where one that was gone is back by the time
/// its instance would go: what copies a folder anew takes it away first.
fn follow_moves(
    folders: (&Path, &Path),
    synced: &SyncedFiles,
    bridge: Option<&BridgeServer>,
    reach: Reach<'_>,
) -> Result<Vec<Followed>> {
    follow_all_moves(folders, synced, bridge, reach, &mut Vec::new()).map(|(followed, _)| followed)
}

fn follow_all_moves(
    folders: (&Path, &Path),
    synced: &SyncedFiles,
    bridge: Option<&BridgeServer>,
    reach: Reach<'_>,
    gone: &mut Vec<PathBuf>,
) -> Result<(Vec<Followed>, bool)> {
    let (mut followed, mut back) = (Vec::new(), Vec::new());
    let mut looks = 0;
    loop {
        looks += 1;
        match follow_as_found(folders, synced, bridge, reach, (&mut followed, gone)) {
            Err(error) if looks < 20 && error.is::<FileIsBack>() => {
                followed.retain(|moved: &Followed| moved.file.exists());
                list_again();
            }
            Err(error) => return Err(error),
            Ok(apart) => {
                // One that is there again is back, or another script took its name.
                let there = gone.extract_if(.., |path| folders.0.join(path).exists());
                let there = there.collect::<Vec<_>>();
                if there.is_empty() || there == back || looks == 20 {
                    let apart = apart || !followed.is_empty();
                    return Ok((followed, apart));
                }
                back = there;
                list_again();
            }
        }
    }
}

fn follow_as_found(
    (root, source): (&Path, &Path),
    synced: &SyncedFiles,
    bridge: Option<&BridgeServer>,
    reach: Reach<'_>,
    (followed, went): (&mut Vec<Followed>, &mut Vec<PathBuf>),
) -> Result<bool> {
    went.clear();
    let new = |path: &PathBuf| {
        (path.strip_prefix(root)).is_ok_and(|path| !synced.hashes.contains_key(path))
    };
    let mut folders = Folders::of(root, source)?;
    let away = lost_since(root, synced).filter_map(|store| folders.add(&root.join(store)));
    let away = away.collect::<HashSet<_>>();
    let mut files = folders.script_files();
    if reach != Reach::Moves {
        refuse_twins(root, files.iter().filter(|path| new(path)))?;
    }
    if join_forms(root, synced, files.iter().filter(|path| new(path)))? {
        list_again();
        files = folders.script_files();
    }
    let missing = |files: &[PathBuf]| {
        let held = files.iter().collect::<HashSet<_>>();
        (synced.hashes.iter())
            .filter(|(path, _)| is_source_path(path) && !held.contains(&root.join(path)))
            .collect::<Vec<_>>()
    };
    let mut gone = missing(&files);
    let paths = gone.iter().map(|(path, _)| path);
    if still_gone(root, paths.collect()).len() < gone.len() {
        list_again();
        files = folders.script_files();
        gone = missing(&files);
    }
    // A store that gives a script another place than the last sync did, such
    // as after a move no sync has sent.
    let hashing = crate::app::profile::span("stores hashed");
    let mut edited = folders.named.keys().cloned().collect::<BTreeSet<_>>();
    let mut changed = (edited.iter())
        .filter(|folder| {
            let store = folders.store(folder);
            let last = (store.strip_prefix(root).ok()).and_then(|path| synced.hashes.get(path));
            contents::sha256(&store).is_ok_and(|(now, _)| Some(&now) != last)
        })
        .cloned()
        .collect::<BTreeSet<_>>();
    if reach != Reach::Replacing {
        edited = (changed.iter())
            .filter(|folder| {
                let store = folders.store(folder);
                let last = (store.strip_prefix(root).ok()).and_then(|path| synced.kept(path));
                !(last.zip(contents::read(&store).ok())).is_some_and(|(last, now)| {
                    crate::settings::bytecode::blocks::same_structure_frame(&last, &now)
                })
            })
            .cloned()
            .collect();
    }
    drop(hashing);
    let apart = !edited.is_empty();
    let (some_gone, some_new) = (!gone.is_empty(), files.iter().any(new));
    let moved = some_gone && some_new;
    let gone_folders = folders.gone_since(synced, &files, reach != Reach::Moves);
    let numbered = reach != Reach::Moves && numbered_beside(root, &gone);
    let mut whole = matches!(reach, Reach::Whole | Reach::Replacing);
    let any = moved || numbered || !gone_folders.is_empty() || whole && (some_gone || some_new);
    if synced.hashes.is_empty() || !any && !apart {
        return Ok(apart);
    }
    let on_disk = files.clone();
    let mut links = None;
    let loaded = config::try_load_project(None, Some(root))?;
    let loaded = match loaded {
        Some(loaded) if config::project_requires_temporary_stage(&loaded)? => Some(loaded),
        _ => None,
    };
    if let Some(loaded) = &loaded {
        if !moved && !numbered && gone_folders.is_empty() {
            return Ok(apart);
        }
        // The build takes on what other tools added and removed.
        whole = false;
        edited.clear();
        changed.clear();
        let mut by_name = Vec::new();
        for path in files {
            let folder = folders.above(&path).map(|(folder, _)| folder);
            if !new(&path) || config::goes_by_its_name(loaded, folder.unwrap_or(root), &path)? {
                by_name.push(path);
            }
        }
        files = by_name;
    } else {
        links = packed_link_enforcement(source)?;
    }
    if whole {
        went.extend(gone.iter().map(|(path, _)| (*path).clone()));
    }
    let mut stores = Stores {
        root,
        folders,
        synced,
        staged: loaded.is_some(),
        on_disk,
        away,
        links,
        read: HashMap::new(),
        written: HashMap::new(),
        last: HashMap::new(),
        followed,
        files: HashSet::new(),
        stood: HashSet::new(),
        went: Vec::new(),
    };
    if matches!(reach, Reach::Some(_)) {
        stores.note_replaced(&files, &edited)?;
    }
    let pairing = crate::app::profile::span("moved scripts paired");
    let (mut moves, left, gone) = stores.moved_scripts(&gone, &files, &edited, whole, bridge)?;
    drop(pairing);
    if whole && reach == Reach::Whole && !stores.away.is_empty() {
        stores.refuse_taken_along(&gone, &changed)?;
    }
    let mut tried = HashSet::new();
    while !moves.is_empty() && stores.follow(&mut moves, &mut tried)? {}
    moves = stores.stayed(&files);
    while !moves.is_empty() && stores.follow(&mut moves, &mut tried)? {}
    let gone = stores.without_taken_along(gone)?;
    let chosen = match reach {
        Reach::Some(chosen) => Some(chosen),
        _ => None,
    };
    if !gone_folders.is_empty() {
        stores.remove_folders(&gone_folders, &gone, chosen)?;
    }
    if numbered {
        stores.remove_numbered(&gone, chosen)?;
    }
    if whole {
        stores.add_and_remove(&left, &gone)?;
        let files = stores.folders.script_files();
        let settles = |path: &&PathBuf| !is_apart(path) && (reach == Reach::Replacing || new(path));
        stores.settle_forms(files.iter().filter(settles))?;
    } else if matches!(reach, Reach::Some(_)) {
        let along =
            |script: &Script| place_key(&stores.gone_to(&script.at)) != place_key(&script.from);
        let along = gone.into_iter().filter(along).collect::<Vec<_>>();
        let new = left.into_iter().filter(|file| stores.is_left(file));
        let new = new.collect::<Vec<_>>();
        stores.add_and_remove(&new, &along)?;
    }
    // Only a push asks which stores go together.
    changed.extend(stores.away.iter().cloned());
    if bridge.is_some() && changed.len() > 1 {
        stores.follow_across(&changed)?;
    }
    Ok(apart)
}

/// What a push of `chosen` sends too: the stores and the file of each script
/// that moved from or to one of those, and of each other that moved in such a
/// store, the files that took another name along, and the files gone from there,
/// each with the other form its script's file has now, but for those gone with a
/// store. A file that is back where a script moved from is a new one's. One that
/// moved to such a service is refused.
pub(crate) fn with_moved(
    context: &BoundContext,
    synced: &SyncedFiles,
    followed: Vec<Followed>,
    chosen: &Chosen,
) -> Result<Vec<PathBuf>> {
    let root = Path::new(&context.root);
    let lost = lost_since(root, synced).collect::<HashSet<_>>();
    let away = script_folders(root, lost.iter().copied());
    let is_lost = |store: &PathBuf| {
        (store.strip_prefix(root)).is_ok_and(|store| lost.contains(&store.to_path_buf()))
    };
    let mut paths = BTreeSet::new();
    let (mut left, mut now) = (HashSet::new(), HashSet::new());
    let (along, mut scripts) =
        (followed.into_iter()).partition::<Vec<_>, _>(|script| script.from.is_empty());
    loop {
        let sent = |script: &mut Followed| {
            let gone = script.from == script.to && chosen.has_folder(&script.from);
            gone || chosen.has(&script.from)
                || chosen.has(&script.to)
                || script.stores.iter().any(|store| paths.contains(store))
        };
        let sent = scripts.extract_if(.., sent).collect::<Vec<_>>();
        if sent.is_empty() {
            break;
        }
        for script in sent {
            if is_lost(&script.stores[1]) {
                return Err(script.refused(root));
            }
            paths.extend(script.stores);
            now.insert(case_folded_path_key(&script.file));
            paths.insert(script.file);
            left.insert(place_key(&script.from));
        }
    }
    let along = (along.into_iter())
        .filter(|script| paths.contains(&script.stores[0]))
        .map(|script| script.file)
        .collect::<Vec<_>>();
    paths.extend(along);
    let _span = crate::app::profile::span("files gone with the moved looked for");
    let scripts = synced.hashes.keys().filter(|path| is_source_path(path));
    let gone = (scripts.collect::<Vec<_>>().into_par_iter())
        .filter(|path| !away.iter().any(|(_, folder)| path.starts_with(folder)))
        .map(|path| root.join(path))
        .filter(|path| {
            script_place(root, path).is_some_and(|place| {
                let left = left.contains(&place_key(&place));
                // Windows and the Mac find a file by its old spelling too.
                (left || chosen.has(&place))
                    && (!path.exists() || left && !now.contains(&case_folded_path_key(path)))
            })
        })
        .flat_map_iter(|path| {
            let now = other_file_form(&path).filter(|now| now.exists());
            std::iter::once(path).chain(now)
        });
    paths.extend(gone.collect::<Vec<_>>());
    Ok(paths.into_iter().collect())
}

/// The files of those of the `followed` scripts that moved to a service whose
/// store is gone, each with the one it was, from the project's root.
pub(crate) fn waiting_for_a_store(
    context: &BoundContext,
    followed: &[Followed],
) -> Vec<[PathBuf; 2]> {
    let waiting = (followed.iter()).filter(|script| !script.stores[1].exists());
    let was = waiting.filter_map(|script| {
        let file = script_file_form(&script.file, false).unwrap_or_else(|| script.file.clone());
        let kind = (file.file_name()?.to_str()?).strip_prefix(script.to.last()?.as_str())?;
        let (name, above) = script.from.split_last()?;
        let was = above
            .iter()
            .collect::<PathBuf>()
            .join(format!("{name}{kind}"));
        let file = script.file.strip_prefix(&context.root).ok()?;
        Some([was, file.to_path_buf()])
    });
    was.collect()
}

/// Whether the script file at `path`, from the project's root, stood where one
/// of those `followed` did before it moved.
pub(super) fn left_by_a_move(root: &Path, path: &Path, followed: &[&Followed]) -> bool {
    let at = (is_source_path(path) && !followed.is_empty())
        .then(|| script_place(root, &root.join(path)))
        .flatten()
        .map(|at| place_key(&at));
    at.is_some_and(|at| followed.iter().any(|moved| place_key(&moved.from) == at))
}

/// The stores of `services` that the files lost and moved scripts of, where the
/// files say what became of all their scripts and the last sync kept them: none
/// where a script changed its service or another store took something of them.
pub(crate) fn lost_stores_moved_in(
    context: &BoundContext,
    synced: &SyncedFiles,
    services: &[String],
    followed: &[Followed],
) -> Vec<PathBuf> {
    let (root, source) = (Path::new(&context.root), Path::new(&context.source));
    if followed.is_empty() || (followed.iter()).any(|moved| moved.stores[0] != moved.stores[1]) {
        return Vec::new();
    }
    let had = |store: &Path| synced.hashes.contains_key(store);
    let mut lost = stores_lost([root, source], services, had);
    lost.retain(|store| {
        let file = root.join(store);
        followed.iter().any(|moved| moved.stores[0] == file) && synced.kept(store).is_some()
    });
    let changed = (synced.hashes.iter())
        .filter(|(path, last)| {
            is_store_path(path)
                && !lost.contains(path)
                && !contents::sha256(&root.join(path)).is_ok_and(|(now, _)| now == **last)
        })
        .map(|(path, _)| path);
    if !lost.is_empty() && took_from(root, synced, &lost, changed) {
        lost.clear();
    }
    lost
}

/// Whether a `changed` store of the files holds something of the `lost` ones.
fn took_from<'a>(
    root: &Path,
    synced: &SyncedFiles,
    lost: &[PathBuf],
    mut changed: impl Iterator<Item = &'a PathBuf>,
) -> bool {
    let ids = |bytes: &[u8]| -> Result<HashSet<String>> {
        let rows = SettingsBytecode::decode_structure(bytes)?.instances;
        let below = rows.into_iter().filter(|row| row.parent_index.is_some());
        Ok(below.map(|row| row.settings_id).collect())
    };
    let mut held = HashSet::new();
    for bytes in lost.iter().filter_map(|store| synced.kept(store)) {
        let Ok(ids) = ids(&bytes) else { return true };
        held.extend(ids);
    }
    changed.any(|path| {
        fs::read(root.join(path))
            .is_ok_and(|now| !ids(&now).is_ok_and(|now| now.is_disjoint(&held)))
    })
}

/// Lists a script that moved among what a pull kept only where it is now.
pub(crate) fn list_where_moved(
    context: &BoundContext,
    followed: &[Followed],
    published: &mut crate::snapshot::export::PublishedProjectChanges,
) {
    let root = Path::new(&context.root);
    let followed = followed.iter().collect::<Vec<_>>();
    let conflicts = &published.conflicts;
    let left = |path: &PathBuf| {
        !root.join(path).exists()
            && !conflicts.contains(path)
            && left_by_a_move(root, path, &followed)
    };
    let kept = std::mem::take(&mut published.preserved);
    let (gone, kept) = kept.into_iter().partition::<Vec<_>, _>(left);
    published.preserved = kept;
    published.gone.extend(gone);
}

/// `follow_moved_files` before a push of the files, with all their scripts in
/// place where it sends a store. A push of chosen files follows where one of
/// them moved, and sends the moved instances too, and the scripts that are
/// gone from a chosen folder, but no other edit of the stores those are in. A
/// merged edit leaves the other scripts as they are. `left` tells that a script
/// moved away from a chosen file that is there. Chosen paths that are nowhere
/// leave the push and are returned; it is refused where no other is left.
pub(crate) fn follow_before_push(
    context: &BoundContext,
    bridge: &BridgeServer,
    args: &mut PushEditorChangesArgs,
    left: bool,
) -> Result<Vec<PathBuf>> {
    if args.verify
        || args.merged_from.is_some()
        || !args.target_settings_ids.is_empty()
        || !args.target_properties.is_empty()
    {
        return Ok(Vec::new());
    }
    let mut synced = synced_files(context, bridge)?;
    synced.folders = super::push_flow::lost_folders(context, bridge);
    let synced = synced;
    let root = Path::new(&context.root);
    let moved = |path: &PathBuf| {
        let path = absolutize_under(root, path);
        !path.exists()
            || (path.strip_prefix(root)).is_ok_and(|path| !synced.hashes.contains_key(path))
    };
    let mut chosen = crate::editor::sync::expand_editor_changed_paths(args)?;
    if chosen.is_empty() {
        args.gone = place_script_files(context, bridge, &synced, args.replace_studio)?;
        return Ok(Vec::new());
    }
    // A service of which the files have only what is mapped into it has none.
    let of_services = (args.services.iter())
        .map(|service| storage::service_store(&root.join(&context.source).join(service)))
        .collect::<Vec<_>>();
    let unknown = |path: &mut PathBuf| {
        let path = absolutize_under(root, path);
        !synced.hashes.is_empty()
            && !path.exists()
            && !of_services.contains(&path)
            && (path.strip_prefix(root)).is_ok_and(|path| held_at_last_sync(&synced, path, None))
    };
    let nowhere = chosen.extract_if(.., unknown).collect::<Vec<_>>();
    let nowhere = (nowhere.iter())
        .map(|path| path.strip_prefix(root).unwrap_or(path).to_path_buf())
        .collect::<Vec<_>>();
    if !nowhere.is_empty() {
        if chosen.is_empty() {
            bail!(
                "Not there, nor at the last sync: {}; nothing was sent. `rbx ps` without paths sends every edit",
                named_paths(&nowhere)
            );
        }
        args.changed_paths.clone_from(&chosen);
        args.changed_paths_files.clear();
    }
    let some = Chosen::new(root, &chosen);
    let sends_store = (chosen.iter()).any(|path| is_store_path(path));
    let reach = match sends_store {
        true if args.replace_studio => Reach::Replacing,
        true => Reach::Whole,
        false if left || chosen.iter().any(moved) => Reach::Some(&some),
        false => return Ok(nowhere),
    };
    let folders = (root, Path::new(&context.source));
    let gone = &mut args.gone;
    let (followed, _) = follow_all_moves(folders, &synced, Some(bridge), reach, gone)?;
    let left_by = (followed.iter().filter(|script| script.from != script.to))
        .map(|script| place_key(&script.from))
        .collect::<HashSet<_>>();
    let too = with_moved(context, &synced, followed, &some)?;
    let (back, left) = (too.iter())
        .filter(|path| script_place(root, path).is_some_and(|at| left_by.contains(&place_key(&at))))
        .filter_map(|path| path.strip_prefix(root).ok())
        .filter(|path| synced.hashes.contains_key(*path))
        .map(Path::to_path_buf)
        .partition::<Vec<_>, _>(|path| root.join(path).exists());
    // A file that came back meanwhile is a new script's, which has no instance.
    if !back.is_empty() {
        follow_all_moves(folders, &synced, Some(bridge), reach, gone)?;
    }
    gone.extend(left);
    args.only_named |= !sends_store && !too.is_empty();
    args.changed_paths.extend(too);
    Ok(nowhere)
}

/// Where the file of a script at `path` belongs instead: `Name/init.luau`
/// where the script holds instances and `Name.luau` where it holds none.
pub(crate) fn script_file_form(path: &Path, holds: bool) -> Option<PathBuf> {
    let (file, folder) = (path.file_name()?.to_str()?, path.parent()?);
    let naming = config::cached_script_naming(folder);
    let Some(name) = crate::editor::paths::infer_source_script(file, &naming)?.1 else {
        let (name, kind) = (folder.file_name()?.to_str()?, file.strip_prefix("init")?);
        return (!holds).then(|| folder.with_file_name(format!("{name}{kind}")));
    };
    let kind = file.strip_prefix(&name)?;
    holds.then(|| folder.join(&name).join(format!("init{kind}")))
}

/// The form of its file that a script does not have.
pub(crate) fn other_file_form(path: &Path) -> Option<PathBuf> {
    (script_file_form(path, true)).or_else(|| script_file_form(path, false))
}

/// Whether each file of one name is an instance in the folder of `file`.
pub(super) fn is_apart(file: &Path) -> bool {
    let folder = file.parent().unwrap_or(file);
    config::cached_script_naming(folder).apart
}

/// Puts each of the new `files` that an editor saved where the file of its
/// script stood before into the one the script has now. Whether any did. Two
/// new ones of one script are refused where they differ. Where each file is an
/// instance, only one that holds much of the other's text is of its script.
pub(super) fn join_forms<'a>(
    root: &Path,
    synced: &SyncedFiles,
    files: impl Iterator<Item = &'a PathBuf>,
) -> Result<bool> {
    let is_like = |path: &Path, form: &Path| -> Result<bool> {
        let texts = [
            reach(path, |at| fs::read(at))?,
            reach(form, |at| fs::read(at))?,
        ];
        let [text, held] = [0, 1].map(|at| String::from_utf8_lossy(&texts[at]));
        Ok(shared_percent(&line_counts(&text), &line_counts(&held)) >= 50)
    };
    let mut joined = false;
    for path in files {
        let Some(form) = other_file_form(path).filter(|form| form.is_file()) else {
            continue;
        };
        let place = form.strip_prefix(root)?;
        if !path.is_file()
            || is_apart(path) && !(synced.hashes.contains_key(place) && is_like(path, &form)?)
        {
            continue;
        }
        if !synced.hashes.contains_key(place) {
            if reach(path, |at| fs::read(at))? != reach(&form, |at| fs::read(at))? {
                bail!(
                    "{} and {} are files of the same script; bring them together in one and remove the other",
                    path.strip_prefix(root)?.display(),
                    place.display()
                );
            }
            continue;
        }
        let unedited = |file: &Path| -> Result<bool> {
            let held = SnapshotEntry::file(reach(file, |at| fs::read(at))?);
            Ok(held_at_last_sync(synced, place, Some(&held)))
        };
        if unedited(&form)? {
            reach(path, |at| fs::rename(at, &form))?;
        } else if unedited(path)? {
            reach(path, crate::system::files::remove_file)?;
        } else {
            bail!(
                "{} and {} are files of the same script, and both were edited; bring them together in one and remove the other",
                path.strip_prefix(root)?.display(),
                place.display()
            );
        }
        joined = true;
    }
    Ok(joined)
}

/// Refuses a script of `files`, new ones, that stands beside another whose
/// name differs in upper and lower case alone, or whose folder does.
pub(super) fn refuse_twins<'a>(
    root: &Path,
    files: impl Iterator<Item = &'a PathBuf>,
) -> Result<()> {
    if let Some([twin, entry]) = twins(root, files)?.first() {
        bail!(
            "{} and {} differ only in upper and lower case, which Windows and the Mac take for one name; rename or remove one of them",
            twin.strip_prefix(root)?.display(),
            entry.strip_prefix(root)?.display()
        );
    }
    Ok(())
}

/// Those of the script files `paths` that no push can send as they stand: one
/// that is no text, and one beside another of the same script or name.
pub(crate) fn files_that_cannot_go(root: &Path, paths: &[PathBuf]) -> BTreeSet<PathBuf> {
    let files = (paths.iter()).filter(|path| is_source_path(path) && path.is_file());
    let files = files.collect::<Vec<_>>();
    let twins = twins(root, files.iter().copied()).unwrap_or_default();
    let twins = twins.into_iter().flatten().collect::<Vec<_>>();
    let cannot = files.into_iter().filter(|file| {
        twins.iter().any(|twin| file.starts_with(twin))
            || !is_apart(file) && other_file_form(file).is_some_and(|form| form.is_file())
            || fs::read(file).is_ok_and(|held| std::str::from_utf8(&held).is_err())
    });
    cannot.cloned().collect()
}

/// Those of `paths` that wait for a data file nobody can read, such as a JSON
/// file that is half written, one of them or one `held` since earlier: it
/// holds back the services it is in, as they are put together whole.
pub(crate) fn files_beside_unreadable<'a>(
    loaded: &config::LoadedProject,
    paths: &'a [PathBuf],
    held: impl Iterator<Item = &'a PathBuf>,
) -> BTreeSet<PathBuf> {
    let services = |path: &PathBuf| config::services_of_source(loaded, path).unwrap_or_default();
    let unreadable = (paths.iter().chain(held)).filter(|path| config::is_unreadable_data(path));
    let within = unreadable.flat_map(services).collect::<BTreeSet<_>>();
    if within.is_empty() {
        return BTreeSet::new();
    }
    let waits = |path: &&PathBuf| {
        config::is_unreadable_data(path) || services(path).iter().any(|it| within.contains(it))
    };
    paths.iter().filter(waits).cloned().collect()
}

/// The entries that `files` are or are in, each after another beside it whose
/// name is the same but for upper and lower case: only Linux keeps them apart.
fn twins<'a>(root: &Path, files: impl Iterator<Item = &'a PathBuf>) -> Result<Vec<[PathBuf; 2]>> {
    let mut twins = Vec::new();
    if !cfg!(target_os = "linux") {
        return Ok(twins);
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
            let listed = reach(folder, |at| unless_gone(fs::read_dir(at)))?
                .into_iter()
                .flatten();
            for path in listed.flatten().map(|listed| listed.path()) {
                names.entry(lower(&path)).or_default().push(path);
            }
            folders.insert(folder, names);
        }
        let mut alike = folders[folder].get(&lower(entry)).into_iter().flatten();
        if let Some(twin) = alike.find(|path| *path != entry) {
            twins.push([twin.clone(), entry.to_path_buf()]);
        }
    }
    Ok(twins)
}

/// Whether files stay that are numbered (`Name_2.luau`) beside one of the
/// scripts `gone` as others of its name.
fn numbered_beside(root: &Path, gone: &[(&PathBuf, &String)]) -> bool {
    let number = |text: &str| text.bytes().take_while(u8::is_ascii_digit).count();
    let mut folders = HashMap::<PathBuf, HashSet<String>>::new();
    for (path, _) in gone {
        let place = script_place(root, &root.join(path));
        let Some((stem, folder)) = place.as_deref().and_then(<[String]>::split_last) else {
            continue;
        };
        let stem = normalized_child_stem_key(name_in_place(stem));
        let numbered = stem.rsplit_once('_');
        let base = numbered.filter(|(_, end)| !end.is_empty() && number(end) == end.len());
        let names = folders.entry(root.join(folder.iter().collect::<PathBuf>()));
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

fn same_ends(left: &[String], right: &[String]) -> (usize, usize) {
    let alike = |(left, right): &(&String, &String)| part_key(left) == part_key(right);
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
    /// Read only where a script is gone, as nothing else is compared.
    texts: Vec<Vec<u8>>,
    file_of: Vec<Option<usize>>,
    /// Whether the store of each script is gone.
    is_away: Vec<bool>,
    taken: Vec<bool>,
}

impl<'a> Paired<'a> {
    fn new(scripts: &'a [Script], files: &'a [NewFile], away: &HashSet<String>) -> Result<Self> {
        let is_away = |script: &Script| away.contains(&script.at[0]);
        let compared = files.par_iter().filter(|_| !scripts.is_empty());
        Ok(Self {
            scripts,
            files,
            texts: compared
                .map(|file| reach(&file.path, |at| fs::read(at)))
                .collect::<Result<_>>()?,
            file_of: vec![None; scripts.len()],
            is_away: scripts.iter().map(is_away).collect(),
            taken: vec![false; files.len()],
        })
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
    /// its path, moved the least and stands as deep as it did.
    fn likest(&mut self, alike: impl Iterator<Item = (usize, usize, usize)>) {
        let mut alike = alike
            .map(|(score, script, file)| {
                let (from, to) = (&self.scripts[script].at, &self.files[file].at);
                let deeper = from.len().abs_diff(to.len());
                let likest = std::cmp::Reverse((score, same_ends(from, to)));
                (likest, deeper, script, file)
            })
            .collect::<Vec<_>>();
        alike.sort_unstable();
        for (_, _, script, file) in alike {
            self.pair(script, file);
        }
    }

    fn by_same_text(&mut self) {
        let mut by_digest = HashMap::<String, Vec<usize>>::new();
        for (file, (new, text)) in self.files.iter().zip(&self.texts).enumerate() {
            for digest in digests_of(&new.path, text).collect::<HashSet<_>>() {
                by_digest.entry(digest).or_default().push(file);
            }
        }
        let scripts = self.scripts.iter().enumerate();
        let same =
            scripts.filter_map(|(script, gone)| Some((script, by_digest.get(&gone.digest)?)));
        let same = same.collect::<Vec<_>>();
        self.likest(self.of_no_known_text(&same).into_iter());
        self.likest(self.edited_beside_copies(&same).into_iter());
        let mut holders = HashMap::<usize, usize>::new();
        for file in same.iter().flat_map(|(_, files)| files.iter()) {
            *holders.entry(*file).or_default() += 1;
        }
        // A text that one script and one file alone have tells which folder
        // moved. Of the others with one text each goes with its own.
        let (sure, alike) = (same.into_iter())
            .partition::<Vec<_>, _>(|(_, files)| files.len() == 1 && holders[&files[0]] == 1);
        self.likest(
            sure.into_iter()
                .map(|(script, files)| (1, script, files[0])),
        );
        if alike.is_empty() {
            return;
        }
        let along = self.along().into_iter().collect::<HashSet<_>>();
        let unknown = (along.iter())
            .filter(|(script, _)| self.scripts[*script].digest.is_empty())
            .map(|(script, file)| (2, *script, *file))
            .collect::<Vec<_>>();
        let alike = alike.into_iter().flat_map(|(script, files)| {
            let score = |file| 1 + usize::from(along.contains(&(script, file)));
            let scored = files.iter().map(|file| (score(*file), script, *file));
            scored.collect::<Vec<_>>()
        });
        self.likest(alike.chain(unknown));
    }

    /// The scripts whose text no sync tells, each with the one of the `same`
    /// files that stands more like it than like each script of that text: a copy
    /// that went along with its folder.
    fn of_no_known_text(&self, same: &[(usize, &Vec<usize>)]) -> Vec<(usize, usize, usize)> {
        let unknown = (self.scripts.iter().enumerate())
            .filter(|(_, script)| script.digest.is_empty())
            .collect::<Vec<_>>();
        if unknown.is_empty() {
            return Vec::new();
        }
        let ends = |script: &Script, file: usize| same_ends(&script.at, &self.files[file].at).0;
        let mut nearest = HashMap::<usize, usize>::new();
        for (script, files) in same {
            for file in files.iter() {
                let near = nearest.entry(*file).or_default();
                *near = (*near).max(ends(&self.scripts[*script], *file));
            }
        }
        let nearer = nearest.into_iter().flat_map(|(file, near)| {
            let unknown = unknown.iter();
            unknown.filter_map(move |(at, script)| {
                let own = ends(script, file);
                (own > near).then_some((own, *at, file))
            })
        });
        nearer.collect()
    }

    /// Of the scripts whose old text the `same` files hold under other names
    /// alone, as copies do, the files of their own name that hold much of it.
    fn edited_beside_copies(&self, same: &[(usize, &Vec<usize>)]) -> Vec<(usize, usize, usize)> {
        let name = |at: &Place| normalized_child_stem_key(name_in_place(&at[at.len() - 1]));
        let named = |script: usize| name(&self.scripts[script].at);
        let mut whole = HashSet::<usize>::new();
        let mut copied = Vec::new();
        for (script, files) in same {
            let own = named(*script);
            let own = files
                .iter()
                .filter(|file| name(&self.files[**file].at) == own);
            let own = own.copied().collect::<Vec<_>>();
            if own.is_empty() {
                copied.push((*script, files[0]));
            }
            whole.extend(own);
        }
        let mut by_name = HashMap::<_, Vec<_>>::new();
        for (file, new) in self.files.iter().enumerate() {
            if !copied.is_empty() && !whole.contains(&file) {
                by_name.entry(name(&new.at)).or_default().push(file);
            }
        }
        let mut edited = Vec::new();
        for (script, copy) in copied {
            let old = String::from_utf8_lossy(&self.texts[copy]);
            let old = line_counts(&old);
            for file in by_name.get(&named(script)).into_iter().flatten() {
                let text = String::from_utf8_lossy(&self.texts[*file]);
                let shared = shared_percent(&old, &line_counts(&text));
                if shared >= 50 {
                    edited.push((shared, script, *file));
                }
            }
        }
        edited
    }

    /// The rest of a folder that moved with one of its scripts.
    fn by_folder(&mut self) {
        for (script, file) in self.along() {
            self.pair(script, file);
        }
    }

    /// The scripts with the files that stand as they did in a folder that moved
    /// with one of its scripts.
    fn along(&self) -> Vec<(usize, usize)> {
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
        let mut along = Vec::new();
        for (script, gone) in self.scripts.iter().enumerate() {
            for (from, to) in &folders {
                // One whose store is gone may have gone with that, not with
                // what it held.
                if let Some(below) = gone.at.strip_prefix(*from)
                    && !(below.is_empty() && self.is_away[script])
                    && let Some(file) = by_place.get(&place_key(&[*to, below].concat()))
                {
                    along.push((script, *file));
                }
            }
        }
        along
    }

    /// Whether each of the scripts `left` in the folder `from`, of which there
    /// are more, has a file left where it would stand in `to`.
    fn goes_whole(
        &self,
        [from, to]: [&[String]; 2],
        left: &[usize],
        files: &HashSet<String>,
    ) -> bool {
        let below = left.iter().map(|script| &self.scripts[*script].at);
        let below = below.filter_map(|at| at.strip_prefix(from));
        let mut places = below.map(|below| place_key(&[to, below].concat()));
        places.clone().nth(1).is_some() && places.all(|place| files.contains(&place))
    }

    /// Scripts that were edited too: `texts` has what Studio holds of those
    /// left, in order. An older save can have less of the text of one than of
    /// another, so where a folder went whole counts for more.
    fn by_like_text(&mut self, texts: &[Option<String>]) {
        let (scripts, files) = self.left();
        let new = (files.iter())
            .map(|file| String::from_utf8_lossy(&self.texts[*file]))
            .collect::<Vec<_>>();
        let new = new.iter().map(|text| line_counts(text));
        let new = new.collect::<Vec<_>>();
        let places = files.iter().map(|file| place_key(&self.files[*file].at));
        let places = places.collect::<HashSet<_>>();
        let (mut alike, mut whole) = (Vec::new(), HashMap::new());
        for (script, text) in scripts.iter().zip(texts) {
            let Some(text) = text else { continue };
            let gone = line_counts(text);
            for (file, new) in files.iter().zip(&new) {
                let shared = shared_percent(&gone, new);
                if shared >= 50 {
                    let (from, to) = (&self.scripts[*script].at, &self.files[*file].at);
                    let (same, _) = same_ends(from, to);
                    let moved = [&from[..from.len() - same], &to[..to.len() - same]];
                    let whole = *(whole.entry(moved))
                        .or_insert_with(|| self.goes_whole(moved, &scripts, &places));
                    alike.push((shared + 100 * usize::from(whole), *script, *file));
                }
            }
        }
        self.likest(alike.into_iter());
    }

    fn by_name(&mut self) {
        let mut named = HashMap::<String, (Vec<usize>, Vec<usize>)>::new();
        let name = |at: &Place| normalized_child_stem_key(name_in_place(&at[at.len() - 1]));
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

/// Whether `place` is `above` or below it.
fn stands_in(place: &Place, above: &Place) -> bool {
    place.len() >= above.len() && place_key(&place[..above.len()]) == place_key(above)
}

/// Makes the `new` instance of a script the one it was in a store that is gone.
fn take_over(new: &mut SettingsBytecodeInstance, from: &SettingsBytecodeInstance) {
    if new.class_name != from.class_name {
        return;
    }
    let is_own = |value: &Value| {
        let mut refers = false;
        for_each_reference(value, &mut |_| refers = true);
        !refers
    };
    new.settings_id.clone_from(&from.settings_id);
    for (held, from) in [
        (&mut new.properties, &from.properties),
        (&mut new.attributes, &from.attributes),
    ] {
        for (key, value) in from.iter().filter(|(_, value)| is_own(value)) {
            held.entry(key.clone()).or_insert_with(|| value.clone());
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
    fn new((document, rows): HeldRows, folder: &Path) -> Self {
        Self {
            apart: config::cached_script_naming(folder).apart,
            folder: folder.to_path_buf(),
            children: settings_children_by_parent(&document),
            stems: HashMap::new(),
            named: HashMap::new(),
            above: None,
            document,
            rows,
        }
    }

    fn at(&mut self, place: &[String]) -> Option<usize> {
        let (part, above) = place.split_last()?;
        if above.is_empty() {
            return editor_service_root_index(&self.document, part);
        }
        // Most scripts stand beside the one that was asked for before.
        let row = match &self.above {
            Some((known, row)) if known == above => *row,
            _ => {
                let row = self.at(above)?;
                self.above = Some((above.to_vec(), row));
                row
            }
        };
        if self.apart {
            if !self.named.contains_key(&row) {
                let named = twins::namesakes_of(&self.document, &self.children[row]);
                self.named.insert(row, named);
            }
            return self.child_apart(&self.named[&row], place);
        }
        let stems = self.stems.entry(row).or_insert_with(|| {
            (editor_child_stems(&self.document, &self.children[row]).into_iter())
                .map(|(row, stem, _)| (normalized_child_stem_key(&stem), row))
                .collect()
        });
        stems.get(&normalized_child_stem_key(part)).copied()
    }

    /// The one of the instances in a folder that the last part of `place` names,
    /// where each file of one name is an instance. The folder there tells whether
    /// a script that holds nothing is its script.
    fn child_apart(&self, namesakes: &Namesakes, place: &[String]) -> Option<usize> {
        let part = place.last()?;
        let name = normalized_child_stem_key(name_in_place(part));
        let named = namesakes.named(&name).iter().map(|(row, _)| *row);
        let rows = named.chain(namesakes.numbered.get(&name).into_iter().flatten().copied());
        let rows = rows.collect::<Vec<_>>();
        let Some((class, context)) = kind_in_place(part) else {
            let class_of = |row: usize| &self.document.instances[row].class_name;
            let holds = |row: &&usize| !self.children[**row].is_empty();
            if let Some(class) = class_in_place(part) {
                let is_own = |row: &&usize| class_of(**row) == class;
                let found = rows.iter().find(|row| holds(row) && is_own(row));
                let found = found.or_else(|| rows.iter().rfind(is_own));
                let others = |row: &&usize| holds(row) || !self.is_script(**row);
                return found.or_else(|| rows.iter().rfind(others)).copied();
            }
            let found = (rows.iter().find(holds))
                .or_else(|| rows.iter().find(|row| class_of(**row) == "Folder"));
            return found.copied().or_else(|| {
                let names = place[1..].iter().map(|part| name_in_place(part));
                let folder = self.folder.join(names.collect::<PathBuf>());
                let class = twins::script_of_folder(&folder);
                let is_described = || folder.join("init.meta.json").is_file();
                rows.into_iter().rfind(|row| match &class {
                    Some(class) => class_of(*row) == class,
                    None => !self.is_script(*row) && is_described(),
                })
            });
        };
        let alike = |row: &&usize| {
            let own = Sibling::of(&self.document, **row, &self.children, None, false);
            let other = own.context.is_some_and(|own| own != context);
            (own.class == class).then_some((other, own.has_children))
        };
        let found = rows.iter().filter(|row| alike(row).is_some());
        found.min_by_key(alike).copied()
    }

    fn id(&self, row: usize) -> &str {
        &self.document.instances[row].settings_id
    }

    /// `at`, but not of an instance that a rename in upper and lower case
    /// alone took there.
    fn at_exactly(&mut self, place: &[String]) -> Option<usize> {
        (2..=place.len()).try_fold(self.at(&place[..1])?, |above, end| {
            let row = self.at(&place[..end])?;
            let stems = editor_child_stems(&self.document, &self.children[above]);
            let name = name_in_place(&place[end - 1]);
            let exact = |(child, stem, _)| {
                child == row
                    && (stem == name
                        || self.apart && sanitize_name(&self.document.instances[row].name) == name)
            };
            stems.into_iter().any(exact).then_some(row)
        })
    }

    /// Whether the instance at `row` holds nothing but those that `leave` too
    /// and, for `any`, folders and scripts.
    fn holds_only(&self, row: usize, leave: &HashSet<usize>, any: bool) -> bool {
        self.children[row].iter().all(|child| {
            let class = &self.document.instances[*child].class_name;
            (leave.contains(child) || any && (class == "Folder" || self.is_script(*child)))
                && self.holds_only(*child, leave, any)
        })
    }

    /// Those in the instance at `row` that `files` of these names made, with all that
    /// they hold.
    fn made_below(&self, row: usize, files: &[String]) -> Vec<usize> {
        let is_made = |child: &&usize| {
            let name = sanitize_name(&self.document.instances[**child].name);
            let mut rest = files.iter().filter_map(|file| file.strip_prefix(&*name));
            rest.any(|rest| rest.starts_with('.'))
        };
        let mut made = (self.children[row].iter().filter(is_made).copied()).collect::<Vec<_>>();
        let mut next = 0;
        while let Some(row) = made.get(next) {
            made.extend_from_slice(&self.children[*row]);
            next += 1;
        }
        made
    }

    fn holds_any(&self, row: usize, of: &HashSet<usize>) -> bool {
        let mut held = self.children[row].iter();
        held.any(|child| of.contains(child) || self.holds_any(*child, of))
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
    fn is_synced(&self, file: &Path) -> bool {
        let file = file.strip_prefix(self.root);
        file.is_ok_and(|file| self.synced.hashes.contains_key(file))
    }

    fn store(&mut self, service: &str) -> Result<&mut Store> {
        if !self.read.contains_key(service) {
            let file = self.folders.store(service);
            let held = match self.written.remove(&file) {
                _ if !file.is_file() => HeldRows::default(),
                Some(bytes) => SettingsBytecode::held_rows(&bytes)?,
                None => SettingsBytecode::read_held_rows_file(&file)?,
            };
            let store = Store::new(held, &self.folders.named[service]);
            self.read.insert(service.to_string(), store);
        }
        Ok(self.read.get_mut(service).expect("the store is read above"))
    }

    /// The store of `service` as the last sync left it, or as the files hold
    /// it where no copy of that is kept.
    fn last(&mut self, service: &str) -> Result<&mut Store> {
        if !self.last.contains_key(service) {
            let file = self.folders.store(service);
            let kept = self.synced.kept(file.strip_prefix(self.root)?);
            let held = match kept {
                Some(bytes) => SettingsBytecode::held_rows(&bytes)?,
                None => {
                    let store = self.store(service)?;
                    (Arc::clone(&store.document), Arc::clone(&store.rows))
                }
            };
            let store = Store::new(held, &self.folders.named[service]);
            self.last.insert(service.to_string(), store);
        }
        Ok(self.last.get_mut(service).expect("the store is read above"))
    }

    /// Where the files hold the scripts the last sync left as `ids` in
    /// `service`: a move the last sync has not sent may have taken one
    /// elsewhere.
    fn now_at(
        &mut self,
        service: &str,
        mut ids: HashSet<String>,
    ) -> Result<HashMap<String, Place>> {
        let others = self.folders.list().into_iter();
        let others = others.filter(|other| other != service);
        let mut places = HashMap::new();
        for service in std::iter::once(service.to_string()).chain(others) {
            if ids.is_empty() {
                break;
            }
            self.store(&service)?;
            let folder = &self.folders.named[&service];
            let store = &self.read[&service];
            let mut rows = (ids.iter())
                .filter_map(|id| store.rows.get(id).copied())
                .filter(|row| store.is_script(*row))
                .collect::<Vec<_>>();
            ids.retain(|id| (store.rows.get(id)).is_none_or(|row| !store.is_script(*row)));
            let packed = store.packed(&service, self.links.as_ref(), &rows);
            rows.retain(|row| !packed.contains(row));
            let paths = selected_editor_source_paths(&store.document, &service, folder, &rows);
            places.extend(rows.into_iter().zip(paths).filter_map(|(row, path)| {
                Some((store.id(row).to_string(), self.folders.place(&path?)?))
            }));
        }
        Ok(places)
    }

    /// Notes the scripts that a store of the `edited` ones has elsewhere than
    /// the last sync, where each has its file and that of a new one stands
    /// where it was.
    fn note_replaced(&mut self, on_disk: &[PathBuf], edited: &BTreeSet<String>) -> Result<()> {
        if edited.is_empty() {
            return Ok(());
        }
        let mut left = BTreeMap::<String, HashMap<String, Place>>::new();
        let synced = on_disk.iter().filter(|path| self.is_synced(path));
        let places = synced.filter_map(|path| self.folders.place(path));
        let places = places.filter(|at| edited.contains(&at[0]));
        for at in places.collect::<Vec<_>>() {
            if self.store(&at[0])?.at(&at).is_some() {
                continue;
            }
            let last = self.last(&at[0])?;
            if let Some(row) = last.at(&at).filter(|row| last.is_script(*row)) {
                let ids = left.entry(at[0].clone()).or_default();
                ids.insert(last.id(row).to_string(), at);
            }
        }
        for (service, left) in left {
            for (id, now) in self.now_at(&service, left.keys().cloned().collect())? {
                let is_its_file = |path: &&PathBuf| {
                    let at = self.folders.place(path);
                    at.is_some_and(|at| place_key(&at) == place_key(&now))
                };
                if let Some(path) = on_disk.iter().find(is_its_file) {
                    self.note(left[&id].clone(), now, path.clone());
                }
            }
        }
        Ok(())
    }

    /// Writes the files of those `scripts` of `service` whose text is in its
    /// store alone, as another tool can add one. Returns which.
    fn give_files(&mut self, service: &str, mut scripts: Vec<usize>) -> Result<Vec<usize>> {
        if scripts.is_empty() {
            return Ok(scripts);
        }
        let (mut document, mut values) = read_for_structural_edit(&self.folders.store(service))?;
        values.materialize(&mut document, &scripts)?;
        scripts.retain(|row| has_own_text(&document.instances[*row]));
        if scripts.is_empty() {
            return Ok(scripts);
        }
        let given = scripts.iter().map(|row| {
            let script = &document.instances[*row];
            json!({
                "op": "set", "service": service, "path": script.settings_id,
                "source": script.properties["Source"],
            })
        });
        self.batch(&given.collect::<Value>())?;
        list_again();
        self.read.remove(service);
        Ok(scripts)
    }

    /// The scripts of `service` whose files are gone from where its store has
    /// them, which the last sync may have left elsewhere.
    fn left_behind(
        &mut self,
        service: &str,
        on_disk: &HashMap<String, &PathBuf>,
    ) -> Result<Vec<Script>> {
        self.store(service)?;
        let (store, folder) = (&self.read[service], &self.folders.named[service]);
        let rows = (0..store.document.instances.len()).filter(|row| store.is_script(*row));
        let rows = rows.collect::<Vec<_>>();
        let paths = selected_editor_source_paths(&store.document, service, folder, &rows);
        let mut left = (rows.into_iter().zip(paths))
            .filter_map(|(row, path)| {
                let path = path?;
                Some((row, self.folders.place(&path)?, path))
            })
            .filter(|(_, at, _)| !on_disk.contains_key(&place_key(at)))
            .collect::<Vec<_>>();
        let rows = left.iter().map(|(row, ..)| *row).collect::<Vec<_>>();
        let packed = store.packed(service, self.links.as_ref(), &rows);
        left.retain(|(row, ..)| !packed.contains(row));
        let unknown = left.iter().filter(|(.., path)| !self.is_synced(path));
        let given = self.give_files(service, unknown.map(|(row, ..)| *row).collect())?;
        left.retain(|(row, ..)| !given.contains(row));
        let (mut scripts, mut files) = (Vec::new(), Vec::new());
        for (row, at, path) in left {
            files.push(path);
            let store = self.store(service)?;
            let id = store.id(row).to_string();
            let holds = !store.children[row].is_empty();
            let mut was = None;
            for service in self.folders.list() {
                let row = self.last(&service)?.rows.get(&id).copied();
                was = was.or(row.map(|row| Row {
                    service,
                    row,
                    now: false,
                }));
            }
            scripts.push(Script {
                was,
                from: at.clone(),
                id,
                at,
                holds,
                digest: String::new(),
            });
        }
        for (service, last) in &self.last {
            let of_it = scripts.iter_mut().filter_map(|script| {
                let was = script.was.as_ref().filter(|was| was.service == *service)?;
                Some((was.row, &mut script.digest))
            });
            let (rows, digests) = of_it.unzip::<_, _, Vec<_>, Vec<_>>();
            let folder = &self.folders.named[service];
            let paths = selected_editor_source_paths(&last.document, service, folder, &rows);
            for (digest, path) in digests.into_iter().zip(paths) {
                let path = (path.as_deref()).and_then(|path| path.strip_prefix(self.root).ok());
                if let Some(held) = path.and_then(|path| self.synced.hashes.get(path)) {
                    digest.clone_from(held);
                }
            }
        }
        // A Studio that opened its place without them left the last sync none.
        let mut unknown = (scripts.iter_mut().zip(files))
            .filter(|(script, _)| script.digest.is_empty())
            .peekable();
        if unknown.peek().is_some() {
            let mut lost = super::open_place::lost_digests(self.root, self.synced);
            for (script, file) in unknown {
                let file = file.strip_prefix(self.root).ok();
                if let Some(digest) = file.and_then(|file| lost.remove(file)) {
                    script.digest = digest;
                }
            }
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
        // A store that gets a new file may lack those of the last sync: Git can
        // bring it back from before them.
        let grown = (on_disk.iter()).filter(|path| !self.is_synced(path));
        let grown = grown.filter_map(|path| Some(self.folders.place(path)?.swap_remove(0)));
        let grown = grown.collect::<HashSet<_>>();
        for path in on_disk {
            let Some(at) = self.folders.place(path) else {
                continue;
            };
            let key = place_key(&at);
            self.files.insert(key.clone());
            let synced = self.is_synced(path);
            let synced_as = || other_file_form(path).is_some_and(|other| self.is_synced(&other));
            if self.away.contains(&at[0]) && (synced || synced_as()) {
                continue;
            }
            if synced && !edited.contains(&at[0]) && !grown.contains(&at[0]) {
                places.insert(key, path);
                continue;
            }
            let store = self.store(&at[0])?;
            let row = store.at(&at);
            if !row.is_some_and(|row| store.is_script(row)) {
                let new = if row.is_some() {
                    &mut over_folders
                } else {
                    &mut files
                };
                new.push(NewFile {
                    path: path.clone(),
                    at,
                    was: None,
                });
            } else {
                places.insert(key, path);
            }
        }
        let mut left = Vec::new();
        let mut left_in = BTreeMap::<String, HashSet<String>>::new();
        for (path, digest) in gone {
            let Some(at) = self.folders.place(&self.root.join(path)) else {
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
            let found = last.or(script(self.store(&at[0])?));
            if let Some((_, id)) = &found {
                left_in.entry(at[0].clone()).or_default().insert(id.clone());
            }
            left.push((at, (*digest).clone(), now, found));
        }
        let mut now_at = HashMap::new();
        for (service, ids) in left_in {
            now_at.insert(service.clone(), self.now_at(&service, ids)?);
        }
        let mut scripts = Vec::new();
        let mut known = HashSet::new();
        let mut unknown = Vec::new();
        let mut respelled = BTreeMap::new();
        // A Studio that opened an older save left the last sync older texts.
        let lost = if left.is_empty() {
            HashMap::new()
        } else {
            let lost = super::open_place::lost_digests(self.root, self.synced).into_iter();
            let placed = lost.filter_map(|(path, digest)| {
                let at = self.folders.place(&self.root.join(path))?;
                Some((place_key(&at), digest))
            });
            placed.collect::<HashMap<_, _>>()
        };
        for (at, digest, now, found) in left {
            let Some((row, id)) = found else {
                // It has a new file to itself all the same.
                if self.staged {
                    scripts.push(Script {
                        was: None,
                        from: at.clone(),
                        id: String::new(),
                        at,
                        holds: false,
                        digest,
                    });
                }
                continue;
            };
            let was = Some(Row {
                service: at[0].clone(),
                row,
                now,
            });
            if known.contains(&id) {
                continue;
            }
            let Some(now) = now_at[&at[0]].get(&id).cloned() else {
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
                    let path = (*path).clone();
                    self.note(at, now, path);
                }
                None => {
                    let digest = lost.get(&place_key(&now)).cloned().unwrap_or(digest);
                    let store = self.store(&now[0])?;
                    let holds = store
                        .at(&now)
                        .is_some_and(|row| !store.children[row].is_empty());
                    known.insert(id.clone());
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
        let named = |script: &Script| (script.id.clone(), script.at[0].clone());
        let mut known = scripts.iter().map(named).collect::<HashSet<_>>();
        for service in edited {
            let mut left = self.left_behind(service, &places)?;
            left.retain(|script| known.insert(named(script)));
            scripts.extend(left);
        }
        self.stood = places.into_keys().collect();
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
        for (script, file) in paired.found().filter(|(script, _)| !script.id.is_empty()) {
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
        // One of a store that is gone may stand in a service that has its own,
        // where its file is a new script's.
        let away = (unknown.into_iter().enumerate())
            .filter(|(script, gone)| away.contains(script) && self.away.contains(&gone.at[0]));
        let away = away.map(|(_, script)| script).collect::<Vec<_>>();
        let copies = if away.is_empty() {
            Vec::new()
        } else {
            self.copies(&mut new, on_disk)?
        };
        let paired = self.paired(&away, &new, bridge)?;
        if whole {
            let file_of = paired.file_of;
            self.note_left(&away, &file_of, &mut new)?;
        } else {
            for (script, file) in paired.found() {
                self.follow_file(script.from.clone(), file, whole)?;
            }
        }
        new.extend(copies);
        new.extend(over_folders);
        Ok((moves, new, gone.collect()))
    }

    /// Takes those of the `new` files out that have the text of a script that
    /// stands where the last sync left it.
    fn copies(&self, new: &mut Vec<NewFile>, on_disk: &[PathBuf]) -> Result<Vec<NewFile>> {
        let standing = (on_disk.iter())
            .filter_map(|path| self.synced.hashes.get(path.strip_prefix(self.root).ok()?))
            .collect::<HashSet<_>>();
        let (mut copies, mut others) = (Vec::new(), Vec::new());
        for file in new.drain(..) {
            let text = reach(&file.path, |at| fs::read(at))?;
            let is_copy = digests_of(&file.path, &text).any(|digest| standing.contains(&digest));
            if is_copy { &mut copies } else { &mut others }.push(file);
        }
        *new = others;
        Ok(copies)
    }

    /// Notes in the `new` files which of the scripts of stores that are gone
    /// each is, but for one that held more there than such scripts: what else
    /// it holds, no store of the files tells.
    fn note_left(
        &mut self,
        away: &[Script],
        file_of: &[Option<usize>],
        new: &mut [NewFile],
    ) -> Result<()> {
        let went = (away.iter().zip(file_of)).filter_map(|(script, file)| Some((script, (*file)?)));
        let went = went.collect::<Vec<_>>();
        let mut rows = BTreeMap::<&String, HashSet<usize>>::new();
        for (script, _) in &went {
            let row = self.last(&script.at[0])?.rows.get(&script.id).copied();
            rows.entry(&script.at[0]).or_default().extend(row);
        }
        for (script, file) in went {
            let (service, id) = (&script.at[0], &script.id);
            let last = self.last(service)?;
            let row = last.rows.get(id).copied();
            if row.is_some_and(|row| last.holds_only(row, &rows[service], false)) {
                new[file].was = Some([service.clone(), id.clone()]);
            }
        }
        Ok(())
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
        let Some(to) = self.folders.place(file) else {
            return Ok(());
        };
        if place_key(from) != place_key(&to) {
            return Ok(());
        }
        let store = self.store(&now[0])?;
        for end in 2..=to.len() {
            let (name, was) = (name_in_place(&to[end - 1]), name_in_place(&from[end - 1]));
            if let Some(row) = store.at(&now[..end]).filter(|_| name != was)
                && store.document.instances[row].name == was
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
        let mut paired = Paired::new(scripts, files, &self.away)?;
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
        paired.by_folder();
        // It can have gone to a service whose files are away as well.
        if self.away.is_empty() {
            paired.by_folder_left(&known);
        }
        Ok(paired)
    }

    /// Notes that the script at `from` moved to `file`, which a push of the
    /// `whole` project refuses where the store there is gone.
    fn follow_file(&mut self, from: Place, file: &NewFile, whole: bool) -> Result<()> {
        self.note(from, file.at.clone(), file.path.clone());
        match self.followed.last() {
            Some(followed) if whole && self.away.contains(&file.at[0]) => {
                Err(followed.refused(self.root))
            }
            _ => Ok(()),
        }
    }

    /// Whether the new `file` stands where a script was before it moved.
    fn is_left(&self, file: &NewFile) -> bool {
        let at = place_key(&self.names_from_root(&file.at));
        let mut moved = self.followed.iter().filter(|moved| moved.from != moved.to);
        !self.staged && moved.any(|moved| place_key(&moved.from) == at)
    }

    fn names_from_root(&self, place: &Place) -> Place {
        let folder = &self.folders.named[&place[0]];
        let above = names_of(folder.strip_prefix(self.root).unwrap_or(folder));
        [&above, &place[1..]].concat()
    }

    fn note(&mut self, from: Place, to: Place, file: PathBuf) {
        let followed = Followed {
            stores: [&from, &to].map(|place| self.folders.store(&place[0])),
            from: self.names_from_root(&from),
            to: self.names_from_root(&to),
            file,
        };
        self.followed.push(followed);
    }

    /// Refuses a push that would take from Studio or the files what a store that
    /// is gone may hold now: an instance no store has that one of the `changed`
    /// had at the last sync, or a script whose file is `gone` or that an edit
    /// since made a folder for that.
    fn refuse_taken_along(&mut self, gone: &[Script], changed: &BTreeSet<String>) -> Result<()> {
        for service in self.folders.list() {
            self.store(&service)?;
        }
        let mut left = gone.first().map(|script| script.from.clone());
        for service in changed {
            self.last(service)?;
            let last = &self.last[service].document;
            let has = |instance: &SettingsBytecodeInstance| {
                let script = is_lua_source_class(&instance.class_name);
                self.read.values().any(|store| {
                    let row = store.rows.get(&instance.settings_id);
                    row.is_some_and(|row| !script || store.is_script(*row))
                })
            };
            let row = (last.instances.iter()).position(|instance| !has(instance));
            left = left.or(row.map(|row| names_to(last, row)));
        }
        let Some(left) = left else {
            return Ok(());
        };
        let away = lost_since(self.root, self.synced).collect::<Vec<_>>();
        bail!(
            "{} was deleted or moved into a service whose store is gone: {}",
            left.join("/"),
            missing_store_message(&away)
        )
    }

    /// The scripts `gone` but for those that a folder took along to where they have
    /// a file, which another one gone could seem to have become.
    fn without_taken_along(&mut self, gone: Vec<Script>) -> Result<Vec<Script>> {
        let mut left = Vec::new();
        for script in gone {
            let now = self.gone_to(&script.at);
            let key = place_key(&now);
            let stands = key != place_key(&script.at) && self.files.contains(&key) && {
                let store = self.store(&now[0])?;
                store.at(&now).is_some_and(|row| store.id(row) == script.id)
            };
            if !stands {
                left.push(script);
            }
        }
        Ok(left)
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

    /// Removes, as `rbx rm` does, the scripts `gone` beside which others of
    /// their name take new numbers: of those that are `chosen`, where some are.
    fn remove_numbered(&mut self, gone: &[Script], chosen: Option<&Chosen>) -> Result<()> {
        let mut ops = Vec::new();
        for (service, scripts) in self.rows_of(gone)? {
            let rows = scripts.iter().map(|(row, _)| *row).collect::<HashSet<_>>();
            let store = &self.read[&service];
            let went = |row: &usize| rows.contains(row) && store.holds_only(*row, &rows, false);
            let mut beside = BTreeMap::<usize, BTreeMap<usize, Option<&Place>>>::new();
            for (row, script) in &scripts {
                let above = |row: &usize| store.above(*row, 1).filter(went);
                let top = std::iter::successors(Some(*row).filter(went), above).last();
                let Some((top, parent)) = top.and_then(|top| Some((top, store.above(top, 1)?)))
                else {
                    continue;
                };
                let named =
                    chosen.is_none_or(|chosen| chosen.has(&self.names_from_root(&script.at)));
                let tops = beside.entry(parent).or_default().entry(top).or_default();
                *tops = tops.or(named.then_some(&script.at));
            }
            let mut removed = Vec::new();
            for (parent, went) in beside {
                let children = &store.children[parent];
                let left = children.iter().filter(|row| !went.contains_key(row));
                let left = editor_child_stems(&store.document, &left.copied().collect::<Vec<_>>());
                let stems = editor_child_stems(&store.document, children).into_iter();
                let stems = stems.map(|(row, stem, _)| (row, stem));
                let stems = stems.collect::<HashMap<_, _>>();
                if went.values().any(Option::is_some)
                    && left.iter().any(|(row, stem, _)| stems[row] != *stem)
                {
                    let went = went.into_iter();
                    removed.extend(went.map(|(row, at)| (store.id(row).to_string(), at)));
                }
            }
            for (id, at) in removed {
                ops.push(json!({ "op": "remove", "service": service, "path": id }));
                if let Some(at) = at {
                    self.note(at.clone(), at.clone(), self.folders.store(&service));
                }
            }
        }
        if !ops.is_empty() {
            let standing = self.standing(gone)?;
            self.batch_beside(&json!(ops), &standing)?;
            self.read.clear();
        }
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
        let standing = self.standing(gone)?;
        self.remove_with_references(&services, &standing)?;
        let (mut left, mut took) = (HashMap::new(), BTreeMap::new());
        for (service, (mut files, gone)) in services {
            files.sort_by_key(|file| file.at.len());
            let store = self.folders.store(&service);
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
            let (mut document, mut values) = read_for_structural_edit(&store)?;
            values.materialize(&mut document, &emptied)?;
            for row in emptied {
                change_class(&mut document.instances[row], "Folder");
            }
            self.restore(&mut document, &service, &files)?;
            let mut index = EditorDocumentIndex::new(&document);
            // Another store may have what went there from this place.
            for other in self.folders.list().iter().filter(|_| !files.is_empty()) {
                if self.away.contains(other) || *other == service {
                    self.last(other)?;
                } else {
                    self.store(other)?;
                }
            }
            let is_known = |id: &str| {
                let mut stores = self.last.values().chain(self.read.values());
                stores.any(|store| store.rows.contains_key(id))
            };
            let folder = &self.folders.named[&service];
            let specs = (files.iter())
                .filter_map(|file| {
                    let path = &file.path;
                    let spec = infer_editor_source_path_spec_in_service(folder, &service, path)?;
                    Some((spec, file.was.as_ref()))
                })
                .collect::<Vec<_>>();
            // In a place opened from its file two services can share an id.
            let any = specs.iter().any(|(_, was)| was.is_some());
            let ids = document.instances.iter().filter(|_| any);
            let ids = ids.map(|row| row.settings_id.clone());
            let ids = ids.collect::<HashSet<_>>();
            let mut came = false;
            for (at, (spec, was)) in specs.iter().enumerate() {
                let is_bare = |row: &usize| !values.holds(*row);
                let held = |spec| index.source_target(&document, spec).filter(is_bare);
                if held(spec).is_some() {
                    let rows = specs[at..].iter().filter_map(|(spec, _)| held(spec));
                    let rows = rows.collect::<Vec<_>>();
                    values.materialize(&mut document, &rows)?;
                }
                ensure_editor_source_target_with_index(&mut document, spec, &is_known, &mut index)?;
                if let Some([service, id]) = was
                    && !ids.contains(id)
                    && let Some(row) = index.source_target(&document, spec)
                {
                    if !left.contains_key(service) {
                        left.insert(service, self.values_left(service)?);
                    }
                    if let Some(from) = left[service].iter().find(|held| held.settings_id == *id) {
                        take_over(&mut document.instances[row], from);
                        came = true;
                    }
                }
            }
            let bytes = values.encode_restructured(&document)?;
            apply_file_mutations(&BTreeMap::from([(store, bytes)]), &[])?;
            if came {
                took.insert(service, document);
            }
        }
        if !took.is_empty() {
            self.refer_to_taken(left.into_keys().cloned().collect(), took)?;
        }
        self.read.clear();
        Ok(())
    }

    /// Has the files' stores name the scripts that the stores `took` from
    /// those `left`, which are gone, by where they stand now.
    fn refer_to_taken(
        &mut self,
        left: HashSet<String>,
        took: BTreeMap<String, SettingsBytecode>,
    ) -> Result<()> {
        let mut apart = Vec::new();
        for service in left {
            self.last(&service)?;
            if let Some(last) = self.last.remove(&service) {
                let gone = SettingsBytecode::default();
                apart.push((
                    self.folders.store(&service),
                    [Arc::unwrap_or_clone(last.document), gone],
                ));
            }
        }
        for (service, now) in took {
            if let Some(before) = self.read.remove(&service) {
                let before = Arc::unwrap_or_clone(before.document);
                apart.push((self.folders.store(&service), [before, now]));
            }
        }
        let places = PlacesTaken::between(apart)?;
        for service in self.folders.list() {
            let store = self.folders.store(&service);
            if places.is_empty() || !store.is_file() {
                continue;
            }
            let _lock = crate::bytecode::acquire_settings_file_lock(&store)?;
            if let Some(named) = places.named_in_store(&contents::read(&store)?)? {
                apply_file_mutations(&BTreeMap::from([(store.clone(), named)]), &[])?;
            }
        }
        Ok(())
    }

    /// The scripts of the store of `service` as the last sync left them.
    fn values_left(&self, service: &str) -> Result<Vec<SettingsBytecodeInstance>> {
        let store = self.folders.store(service);
        let kept = self.synced.kept(store.strip_prefix(self.root)?);
        let store = settings_document(kept.map(SnapshotEntry::file).as_ref())?;
        let scripts = store.instances.into_iter();
        Ok(scripts
            .filter(|instance| is_lua_source_class(&instance.class_name))
            .collect())
    }

    /// The stores that have a script gone from another one too: that one came
    /// back after the script had left it. One gone from both stands in neither.
    fn standing(&mut self, gone: &[Script]) -> Result<HashMap<String, PathBuf>> {
        let of = gone.iter().filter(|script| !script.id.is_empty());
        let of = of.map(|script| (&script.id, self.gone_to(&script.at).swap_remove(0)));
        let mut left = of.collect::<Vec<_>>();
        let goes = left.iter().cloned().collect::<HashSet<_>>();
        let mut standing = HashMap::new();
        for other in self.folders.list() {
            if left.is_empty() || self.away.contains(&other) {
                continue;
            }
            let file = self.folders.store(&other);
            let store = self.store(&other)?;
            left.retain(|(id, service)| {
                let stands = *service != other
                    && !goes.contains(&(*id, other.clone()))
                    && (store.rows.get(*id)).is_some_and(|row| store.is_script(*row));
                if stands {
                    standing.insert((*id).clone(), file.clone());
                }
                !stands
            });
        }
        Ok(standing)
    }

    /// Gives `document` back the scripts that the last sync left at `files`
    /// and no store holds now: Git can bring a store back from before them. A
    /// script or folder it left above one is the folder of that.
    fn restore(
        &mut self,
        document: &mut SettingsBytecode,
        service: &str,
        files: &[&NewFile],
    ) -> Result<()> {
        let last = self.last(service)?;
        let (mut lost, mut above) = (Vec::new(), BTreeMap::new());
        for file in files {
            let row = last.at(&file.at).filter(|row| last.is_script(*row));
            lost.extend(row.map(|row| (row, last.id(row).to_string(), &file.at)));
            for end in 2..file.at.len() {
                let place = &file.at[..end];
                let row = last.at(place).filter(|row| {
                    last.is_script(*row) || last.document.instances[*row].class_name == "Folder"
                });
                above.extend(row.map(|row| (row, (last.id(row).to_string(), place))));
            }
        }
        // The file of an instance that came to its place since is that one's.
        self.store(service)?;
        let held = self.read.get_mut(service).expect("the store is read above");
        let last = &self.last[service];
        lost.retain(|(.., place)| {
            let there = held.at(place);
            there.is_none_or(|row| last.rows.contains_key(held.id(row)))
        });
        let ids = lost.iter().map(|(_, id, _)| id.clone()).collect();
        let now = self.now_at(service, ids)?;
        lost.retain(|(_, id, _)| !now.contains_key(id));
        if !above.is_empty() {
            let held = self.store(service)?;
            above.retain(|_, (_, place)| held.at(place).is_none());
        }
        for other in self.folders.list() {
            if above.is_empty() {
                break;
            }
            let held = self.store(&other)?;
            above.retain(|_, (id, _)| !held.rows.contains_key(id));
        }
        let store = self.folders.store(service);
        let any = !lost.is_empty() || !above.is_empty();
        let kept = any.then(|| store.strip_prefix(self.root));
        let Some(kept) = kept.transpose()?.and_then(|path| self.synced.kept(path)) else {
            return Ok(());
        };
        let last = settings_document(Some(&SnapshotEntry::file(kept)))?;
        let mut rows = (document.instances.iter().enumerate())
            .map(|(row, instance)| (instance.settings_id.clone(), row))
            .collect();
        let rows_of_lost = lost.iter().map(|(row, ..)| *row).collect::<HashSet<_>>();
        for (row, ..) in lost {
            super::kept_scripts::give_instance(document, &last, row, &mut rows);
        }
        for (row, (_, place)) in above {
            let given = super::kept_scripts::give_instance(document, &last, row, &mut rows);
            if !rows_of_lost.contains(&row) && script_of_folder(&self.folders.path(place)).is_none()
            {
                change_class(&mut document.instances[given], "Folder");
            }
        }
        Ok(())
    }

    /// Removes the scripts that hold nothing but such as `rbx rm` does: what
    /// refers to one refers to nothing then, or to where it is `standing`. One
    /// whose folder has a new file stays for that.
    fn remove_with_references(
        &mut self,
        gone: &BTreeMap<String, (Vec<&NewFile>, Vec<String>)>,
        standing: &HashMap<String, PathBuf>,
    ) -> Result<()> {
        let mut ops = Vec::new();
        for (service, (files, gone)) in gone {
            let store = self.store(service)?;
            let mut rows = gone.iter().map(|id| store.rows[id]).collect::<HashSet<_>>();
            for file in files.iter().filter(|_| !gone.is_empty()) {
                for end in 2..file.at.len() {
                    if let Some(row) = store.at(&file.at[..end]) {
                        rows.remove(&row);
                    }
                }
            }
            let goes = |row: usize| rows.contains(&row) && store.holds_only(row, &rows, false);
            let tops = gone.iter().filter(|id| {
                let row = store.rows[*id];
                goes(row) && !store.above(row, 1).is_some_and(goes)
            });
            ops.extend(tops.map(|id| json!({ "op": "remove", "service": service, "path": id })));
        }
        if ops.is_empty() {
            return Ok(());
        }
        self.batch_beside(&json!(ops), standing)?;
        self.read.clear();
        Ok(())
    }

    /// Removes the `folders` gone from the disk and notes them. In a folder the
    /// project maps each is an instance itself and goes with the folders and
    /// scripts it holds. Elsewhere it only leads to scripts: a Folder without
    /// values of its own goes when the scripts `gone` were all it held. One that
    /// a command emptied stays: that took the instances out of the store. Where
    /// some are `chosen`, only those go.
    fn remove_folders(
        &mut self,
        folders: &BTreeSet<PathBuf>,
        gone: &[Script],
        chosen: Option<&Chosen>,
    ) -> Result<()> {
        let mut leaves = HashMap::<String, HashSet<usize>>::new();
        for (service, scripts) in self.rows_of(gone)? {
            leaves.insert(service, scripts.into_iter().map(|(row, _)| row).collect());
        }
        let mut whole = HashMap::<String, SettingsBytecode>::new();
        let mut removed = BTreeMap::<String, BTreeMap<usize, &PathBuf>>::new();
        for folder in folders.iter().rev() {
            let at = names_of(folder.strip_prefix(self.root)?);
            if chosen.is_some_and(|chosen| !chosen.has_folder(&at)) {
                continue;
            }
            let Some((outer, name)) = self.folders.above(folder) else {
                continue;
            };
            let mapped = *name == path_key(outer) || is_apart(folder);
            let place = [vec![name.clone()], self.names_below(outer, folder)?].concat();
            let described = self.is_synced(&folder.join("init.meta.json"));
            // An empty folder that is mapped is an instance too.
            let was_there = |root: &Path| {
                (folder.strip_prefix(root)).is_ok_and(|path| self.synced.folders.contains(path))
            };
            let by_hand =
                described || mapped && was_there(self.root) || self.lost_others(folder, &place)?;
            let file = self.folders.store(name);
            let own = gone
                .iter()
                .find(|script| place_key(&script.from) == place_key(&place));
            let made = self.names_made_in(folder);
            let store = self.store(&place[0])?;
            let leaves = leaves.entry(place[0].clone()).or_default();
            let own = own.and_then(|script| store.rows.get(&script.id).copied());
            let own = own.filter(|row| store.apart && leaves.contains(row));
            let Some(top) = own.or_else(|| store.at_exactly(&place)) else {
                continue;
            };
            leaves.extend(store.made_below(top, &made));
            // A script goes with its folder.
            let is_own = mapped && leaves.contains(&top);
            let is_folder = store.document.instances[top].class_name == "Folder" || is_own;
            if !(described || is_folder)
                || !(by_hand || is_own || store.holds_any(top, leaves))
                || !store.holds_only(top, leaves, mapped)
            {
                continue;
            }
            if !mapped && !whole.contains_key(&place[0]) {
                let (mut document, values) = SettingsBytecode::read_by_rows(&file)?;
                if let Some(mut values) = values {
                    let below = folders
                        .iter()
                        .filter_map(|gone| gone.strip_prefix(outer).ok());
                    let places = below.map(|below| [&place[..1], &names_of(below)].concat());
                    let rows = places.filter_map(|place| store.at_exactly(&place));
                    values.fill(&mut document, &rows.collect::<Vec<_>>())?;
                }
                whole.insert(place[0].clone(), document);
            }
            if mapped || is_as_new(&whole[&place[0]].instances[top]) {
                leaves.insert(top);
                removed
                    .entry(place[0].clone())
                    .or_default()
                    .insert(top, folder);
            }
        }
        let mut ops = Vec::new();
        for (name, rows) in &removed {
            let store = &self.read[name];
            let file = self.folders.store(name);
            for (row, folder) in rows {
                let above = |row: &usize| store.above(*row, 1);
                if std::iter::successors(above(row), above).any(|row| rows.contains_key(&row)) {
                    continue;
                }
                // The folder moved with the one above it, which stays for what
                // it is itself. Of a folder whose own script alone left it that
                // tells nothing.
                if let Some(above) = folder.parent().filter(|above| folders.contains(*above)) {
                    let above = names_of(above.strip_prefix(self.root)?);
                    let own = names_of(folder.strip_prefix(self.root)?);
                    let mut moved = self.followed.iter().filter(|moved| moved.from != moved.to);
                    if moved.any(|moved| {
                        stands_in(&moved.from, &above) && !stands_in(&moved.from, &own)
                    }) {
                        continue;
                    }
                }
                ops.push(json!({ "op": "remove", "service": name, "path": store.id(*row) }));
                let at = names_of(folder.strip_prefix(self.root)?);
                self.followed.push(Followed {
                    from: at.clone(),
                    to: at,
                    stores: [file.clone(), file.clone()],
                    file: file.clone(),
                });
            }
        }
        if !ops.is_empty() {
            let standing = self.standing(gone)?;
            self.batch_beside(&json!(ops), &standing)?;
            self.read.clear();
        }
        Ok(())
    }

    /// The names of the folders from `outer` down to `folder`, with the class that a file
    /// in each gave it at the last sync.
    fn names_below(&self, outer: &Path, folder: &Path) -> Result<Place> {
        let mut at = outer.to_path_buf();
        let mut names = names_of(folder.strip_prefix(outer)?);
        for name in &mut names {
            at.push(&*name);
            let sidecar = at.join("init.meta.json");
            let Ok(path) = sidecar.strip_prefix(self.root) else {
                continue;
            };
            if is_apart(&sidecar)
                && let Some(text) = self.synced.kept(path)
                && let Some(class) = config::class_in_sidecar(&text)
            {
                *name = with_class_in_place(name, &class);
            }
        }
        Ok(names)
    }

    /// The names of the files that stood in the `folder` gone from the disk and made
    /// instances by these, as data and models do.
    fn names_made_in(&self, folder: &Path) -> Vec<String> {
        let folder = folder.strip_prefix(self.root).unwrap_or(folder);
        let files = self
            .synced
            .hashes
            .at_and_below(folder)
            .map(|(path, _)| path);
        let files = files.filter(|path| {
            path.parent() == Some(folder)
                && !is_source_path(path)
                && !is_store_path(path)
                && !config::only_gives_values(path)
        });
        let names = files.filter_map(|path| path.file_name());
        names
            .map(|name| name.to_string_lossy().into_owned())
            .collect()
    }

    /// Whether the `folder` gone from the disk had a script that moved, a project or a
    /// file of another kind, which no command removes.
    fn lost_others(&self, folder: &Path, place: &Place) -> Result<bool> {
        let below = format!("{}\0", place_key(place));
        let mut moved = self.went.iter();
        let folder = folder.strip_prefix(self.root)?;
        let mut files = self.synced.hashes.at_and_below(folder);
        Ok(moved.any(|[from, _]| place_key(from).starts_with(&below))
            || files.any(|(path, _)| {
                config::is_nested_project_path(path)
                    || !is_source_path(path)
                        && !is_store_path(path)
                        && !config::only_gives_values(path)
            }))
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
            let store = self.folders.store(&to);
            self.note(vec![from], vec![to], store);
        }
        Ok(())
    }

    /// Where what stood at `place` stands after the moves.
    fn gone_to(&self, place: &Place) -> Place {
        let mut place = place.clone();
        for [from, to] in &self.went {
            if stands_in(&place, from) {
                place.splice(..from.len(), to.iter().cloned());
            }
        }
        place
    }

    fn batch(&mut self, ops: &Value) -> Result<()> {
        self.batch_beside(ops, &HashMap::new())
    }

    /// `batch` that removes instances which are in the stores `standing` too.
    fn batch_beside(&mut self, ops: &Value, standing: &HashMap<String, PathBuf>) -> Result<()> {
        let resolve = |folder: &str| -> Result<_> {
            let folder = self.folders.named.get(folder);
            let store = service_settings_path(folder.context("No folder has this name")?);
            let name = storage::store_service_name(&store).context("A store has a name")?;
            Ok((store, name))
        };
        let ops = parse_batch_ops(&ops.to_string())?;
        let mapped = MappedStores::default();
        let files = ScriptFiles::Moved(&self.on_disk, standing);
        let done = apply_store_batch(ops, &resolve, files, &mapped, false, true)?;
        self.written = done.stores.into_iter().collect();
        // Where the disk takes no notice of upper and lower case, a file that
        // only that differs in is written to where it stands.
        let spelled = |file: &Path| path_key(file).to_lowercase();
        let known = self.followed.iter().map(|script| spelled(&script.file));
        let known = known.collect::<HashSet<_>>();
        let mut came = Vec::new();
        for file in serde_json::from_value::<Vec<PathBuf>>(done.result["changedPaths"].clone())? {
            let is_script = is_source_path(&file);
            if is_script {
                came.push(file.clone());
            }
            let is_sent = is_script || config::is_described_json(&file);
            let folder =
                (is_sent && !known.contains(&spelled(&file))).then(|| self.folders.above(&file));
            if let Some((_, name)) = folder.flatten() {
                let store = self.folders.store(name);
                self.followed.push(Followed {
                    from: Vec::new(),
                    to: Vec::new(),
                    stores: [store.clone(), store],
                    file,
                });
            }
        }
        // A new file that went along with its folder is looked at again.
        let went = (self.on_disk.iter())
            .filter(|path| !came.is_empty() && !self.is_synced(path) && !path.exists());
        for file in went.cloned().collect::<Vec<_>>() {
            let Some(at) = self.folders.place(&file) else {
                continue;
            };
            if self.store(&at[0])?.at(&at).is_none() {
                return Err(FileIsBack(file).into());
            }
        }
        self.on_disk.extend(came);
        Ok(())
    }

    fn settle_forms<'a>(&mut self, files: impl Iterator<Item = &'a PathBuf>) -> Result<()> {
        for path in files {
            let Some(at) = self.folders.place(path) else {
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
                make_folder(form.parent().context("A script file has a folder")?)?;
            }
            list_again();
            reach(path, |at| fs::rename(at, &form))?;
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
            let file = self.folders.store(service);
            let store = if *now {
                self.store(service)?
            } else {
                self.last(service)?
            };
            let mut paths =
                build_editor_instance_paths_for_indices(&store.document, service, &[*row]);
            let mut path = paths.remove(row).context("A script has no path")?;
            path.put_below(&storage::names_above(&file));
            selected.push((path.path_segments[0].clone(), path));
        }
        let mut texts = crate::editor::sync::live_source_texts(bridge, selected)?.into_iter();
        let text = |script: &&Script| script.was.as_ref().and_then(|_| texts.next().flatten());
        Ok(scripts.iter().map(text).collect())
    }

    /// Moves the folders that went as a whole and the other scripts, those
    /// first whose place no other move makes. Whether anything moved.
    fn follow(&mut self, moves: &mut Vec<Move>, tried: &mut HashSet<[String; 3]>) -> Result<bool> {
        let mut ways = BTreeMap::<[String; 2], (usize, Step)>::new();
        for moving in std::mem::take(moves) {
            let from = self.gone_to(&moving.at);
            if self.store(&moving.to[0])?.at(&moving.to).is_some() {
                // One above it can still take it along from there.
                if place_key(&from) == place_key(&moving.to) {
                    moves.push(moving);
                }
                continue;
            }
            let store = self.store(&from[0])?;
            let Some(row) = store.at(&from) else {
                continue;
            };
            let id = store.id(row).to_string();
            let step = match self.moved_folder(row, [&moving.at, &from, &moving.to])? {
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
        let (mut leaving, mut to) = (HashSet::new(), HashSet::new());
        let mut steps = ways.into_iter().map(|(_, step)| step).collect::<Vec<_>>();
        steps.retain(|step| {
            let ends = (place_key(&step.from), place_key(&step.to));
            !leaving.contains(&ends.0) && !to.contains(&ends.1) && {
                leaving.insert(ends.0);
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
        // What goes below a place that another leaves waits until it has left.
        let waits = |step: &Step| {
            let own = place_key(&step.from);
            let mut above = (1..step.to.len()).map(|end| place_key(&step.to[..end]));
            above.any(|place| place != own && leaving.contains(&place))
        };
        if !steps.iter().all(waits) {
            steps.retain(|step| !waits(step));
        }
        self.apply(steps, tried)
    }

    /// The scripts below one that moved whose own files stayed: they go back.
    fn stayed(&self, files: &[PathBuf]) -> Vec<Move> {
        let mut left = Vec::new();
        for (step, [from, to]) in self.went.iter().enumerate() {
            // A folder of its name is another instance than such a script.
            let is_file = kind_in_place(&from[from.len() - 1]).is_some();
            if is_file || !self.folders.path(from).is_dir() {
                continue;
            }
            left.push((self.folders.path(from), from.len(), from));
            // They went along where what was above them moved in its store.
            let mut was = from.clone();
            for [before, now] in self.went[..step].iter().rev() {
                if from[0] != to[0] && before[0] == now[0] && stands_in(&was, now) {
                    was.splice(..now.len(), before.iter().cloned());
                }
            }
            if was != *from {
                left.insert(0, (self.folders.path(&was), was.len(), from));
            }
        }
        let stayed = files.iter().filter_map(|file| {
            let (_, depth, from) = left.iter().find(|(folder, ..)| file.starts_with(folder))?;
            let at = self.folders.place(file)?;
            if !self.is_synced(file) && !self.stood.contains(&place_key(&at)) {
                return None;
            }
            let to = [from, at.get(*depth..)?].concat();
            Some(Move { at, to })
        });
        stayed.collect()
    }

    /// The highest folder above the script at `row` that went as a whole:
    /// its directory is gone, nothing stands at its new place, where no script
    /// has its file either, and the names below are the same. Where the script
    /// `was` by its file counts too: what is above it may have moved without its
    /// directory.
    fn moved_folder(&mut self, row: usize, [was, from, to]: [&Place; 3]) -> Result<Option<Step>> {
        let most = same_ends(from, to).0.min(from.len().min(to.len()) - 2);
        let along = same_ends(was, from).0.min(was.len() - 2);
        for levels in (1..=most).rev() {
            let (from, to) = (&from[..from.len() - levels], &to[..to.len() - levels]);
            let stayed = levels <= along && {
                let old = &was[..was.len() - levels];
                place_key(old) != place_key(to)
                    && (self.folders.path(old).is_dir() || stands_in(was, &to.to_vec()))
            };
            if stayed
                || self.folders.path(from).is_dir()
                || self.files.contains(&place_key(to))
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

    /// Gives what a number (`Name_2`) tells from others of its name the file
    /// name it has beside those where it goes, and has the files looked at
    /// again then.
    fn renumber(&mut self, steps: &[Step]) -> Result<()> {
        let mut back = None;
        for Step { id, from, to } in steps {
            let (above, name) = (&to[..to.len() - 1], name_in_place(&to[to.len() - 1]));
            let stays = place_key(above) == place_key(&from[..from.len() - 1]);
            if stays || place_key(&to[to.len() - 1..]) != place_key(&from[from.len() - 1..]) {
                continue;
            }
            let store = self.store(&from[0])?;
            let instance = &store.document.instances[store.rows[id]];
            let (own, class) = (instance.name.clone(), instance.class_name.clone());
            if normalized_child_stem_key(&own) == normalized_child_stem_key(name) {
                continue;
            }
            let store = self.store(&above[0])?;
            let beside = store.at(above).map(|row| &store.children[row][..]);
            let beside = editor_child_stems(&store.document, beside.unwrap_or_default());
            let beside = beside.into_iter().map(|(_, stem, _)| stem);
            let files = self
                .on_disk
                .iter()
                .filter_map(|path| self.folders.place(path));
            let files = files.filter(|at| at.len() > above.len() && stands_in(at, &above.to_vec()));
            let mut used = (beside.chain(files.map(|mut at| at.swap_remove(above.len()))))
                .map(|stem| normalized_child_stem_key(&stem))
                .filter(|stem| *stem != normalized_child_stem_key(name))
                .collect();
            let stem = unique_child_stem(&own, &class, &mut used, &mut AHashMap::new());
            if normalized_child_stem_key(&stem) == normalized_child_stem_key(name) {
                continue;
            }
            let folder = self.folders.path(to);
            let file = (self.on_disk.iter())
                .find(|path| (self.folders.place(path)).is_some_and(|at| at == *to))
                .filter(|path| !path.starts_with(&folder));
            let (path, now) = match file {
                Some(file) => {
                    let kind = file.file_name().and_then(|file| file.to_str());
                    let kind = kind.and_then(|file| file.strip_prefix(name));
                    let kind = kind.context("A script file has the name of its script")?;
                    (file.clone(), format!("{stem}{kind}"))
                }
                None => (folder, stem),
            };
            let now = path.with_file_name(now);
            if !now.exists() {
                retry_denied(|| fs::rename(&path, &now)).with_context(|| {
                    let [path, now] = [&path, &now].map(|path| path.display());
                    format!("{path} is to be {now}, where no other has its name")
                })?;
                back = Some(now);
            }
        }
        back.map_or(Ok(()), |path| Err(FileIsBack(path).into()))
    }

    fn apply(&mut self, steps: Vec<Step>, tried: &mut HashSet<[String; 3]>) -> Result<bool> {
        self.renumber(&steps)?;
        let mut ops = Vec::new();
        let mut made = HashMap::new();
        for Step { id, from, to } in steps {
            let (service, name) = (&to[0], name_in_place(&to[to.len() - 1]));
            let folder = &to[..to.len() - 1];
            let stays = place_key(folder) == place_key(&from[..from.len() - 1]);
            let first = |what: &str, tried: &mut HashSet<_>| {
                tried.insert([what.to_string(), id.clone(), place_key(&to)])
            };
            let mut now = from[from.len() - 1].clone();
            if normalized_child_stem_key(name) != normalized_child_stem_key(name_in_place(&now))
                && first("rename", tried)
            {
                now = to[to.len() - 1].clone();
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
            let to = [folder, &[now]].concat();
            let held = folder
                .get(from.len())
                .filter(|_| stands_in(&folder.to_vec(), &from));
            let held = held.map(|name| [&to[..], std::slice::from_ref(name)].concat());
            let back = held.map(|held| [held, folder[..=from.len()].to_vec()]);
            self.went.push([from, to]);
            self.went.extend(back);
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
    /// instance by its service and id. What that holds on the way goes into the
    /// folder that takes its place.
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
            let id = store.id(row).to_string();
            let mut above = std::iter::successors(store.above(row, 1), |row| store.above(*row, 1));
            let levels = above.position(|row| [&place[0], store.id(row)] == moving);
            if let Some(levels) = levels {
                let parent = self.folder(&place[..place.len() - 1], moving, made, ops)?;
                if levels == 0 {
                    ops.push(json!({
                        "op": "move",
                        "service": place[0],
                        "path": id,
                        "into": place[0],
                        "parent": parent,
                    }));
                }
                made.insert(place_key(place), id.clone());
            }
            return Ok(id);
        }
        let [above @ .., name] = place else {
            bail!("A place names its service");
        };
        if above.is_empty() {
            let file = self.folders.store(name);
            write_store(&file, &new_store_document(&file, "")?)?;
            self.read.remove(name);
            return self.folder(place, moving, made, ops);
        }
        let parent = self.folder(above, moving, made, ops)?;
        let reference = format!("folder{}", made.len());
        ops.push(json!({
            "op": "add",
            "service": place[0],
            "parent": parent,
            "name": name_in_place(name),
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
    use crate::system::files::sha256_hex;
    use crate::tests::support::{project_dir, settings_instance, temp_dir};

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
            hashes: Arc::new(PathMap::from([(place.clone(), sha256_hex(b"return 1"))])),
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
        Ok(())
    }

    /// The store of a service is gone and a script of it moved. Nothing says so
    /// where another store took something of it.
    #[test]
    fn a_lost_store_takes_the_moves_in_it_unless_another_store_has_of_it() -> Result<()> {
        let root = project_dir("lost-store-with-moves");
        let source = root.join("src");
        let held = |service: &str, ids: &[&str]| {
            let mut rows = vec![settings_instance("root", service, service, None)];
            rows.extend((ids.iter()).map(|id| settings_instance(*id, *id, "Folder", Some(0))));
            crate::settings::bytecode::encode_settings_bytecode(
                &crate::tests::support::settings_document(rows),
            )
        };
        let services = ["ReplicatedStorage", "ServerStorage", "Workspace"];
        let stores = services.map(|service| PathBuf::from(format!("instances/{service}.renium")));
        let script = PathBuf::from("src/ServerStorage/Main.luau");
        let mut synced = SyncedFiles {
            path: root.join("state.pull.rmp"),
            ..Default::default()
        };
        let mut hashes = PathMap::from([(script.clone(), sha256_hex(b"return 1"))]);
        for (service, store) in services.iter().zip(&stores) {
            // The one in the last is the same in both and was there before.
            let ids = [&["a", "b"][..], &["c"], &["a"]];
            let at = stores.iter().position(|one| one == store).unwrap();
            let bytes = held(service, ids[at])?;
            if at > 0 {
                crate::system::files::atomic_write_file(&root.join(store), &bytes)?;
            }
            hashes.insert(store.clone(), synced.keep(store, bytes)?);
        }
        synced.hashes = Arc::new(hashes);
        crate::system::files::atomic_write_file(&root.join(&script), b"return 2")?;
        let context = BoundContext {
            id: 1,
            initialized: true,
            project: String::new(),
            root: root.to_string_lossy().into_owned(),
            experience: String::new(),
            source: source.to_string_lossy().into_owned(),
            resource_lease: None,
            place_id: None,
            game_id: None,
            selector: String::new(),
            runtime_id: None,
            plugin_build: None,
            fingerprint: String::new(),
        };
        let moved = |from: usize, to: usize| Followed {
            from: vec!["ReplicatedStorage".into(), "Old".into()],
            to: vec!["ReplicatedStorage".into(), "New".into()],
            stores: [&stores[from], &stores[to]].map(|store| root.join(store)),
            file: source.join("ReplicatedStorage/New.luau"),
        };
        let asked = services.map(String::from);
        let lost =
            |followed: &[Followed]| lost_stores_moved_in(&context, &synced, &asked, followed);
        let gone = vec![stores[0].clone()];
        assert_eq!(lost(&[moved(0, 0)]), gone);
        assert!(lost(&[moved(0, 1)]).is_empty());
        let other = root.join(&stores[1]);
        crate::system::files::atomic_write_file(&other, &held("ServerStorage", &["c", "d"])?)?;
        assert_eq!(lost(&[moved(0, 0)]), gone);
        crate::system::files::atomic_write_file(&other, &held("ServerStorage", &["c", "b"])?)?;
        assert!(lost(&[moved(0, 0)]).is_empty());
        Ok(())
    }

    /// Each service of a place opened from its file numbers what it holds on
    /// its own: a script from a lost store does not take a number that another
    /// instance has where it went.
    #[test]
    fn a_script_from_a_lost_store_takes_no_id_that_stands_there() -> Result<()> {
        for (beside, own) in [("3", false), ("2", true)] {
            let root = project_dir("lost-store-with-shared-ids");
            let held = |service: &str, row: [&str; 3]| {
                let [id, name, class] = row;
                crate::settings::bytecode::encode_settings_bytecode(
                    &crate::tests::support::settings_document(vec![
                        settings_instance("1", service, service, None),
                        settings_instance(id, name, class, Some(0)),
                    ]),
                )
            };
            let mut synced = SyncedFiles {
                path: root.join("state.pull.rmp"),
                ..Default::default()
            };
            let script = PathBuf::from("src/ReplicatedStorage/Tool.luau");
            let mut hashes = PathMap::from([(script, sha256_hex(b"return 1"))]);
            let [lost, store] = ["ReplicatedStorage", "ServerStorage"]
                .map(|service| PathBuf::from(format!("instances/{service}.renium")));
            let bytes = held("ReplicatedStorage", ["3", "Tool", "ModuleScript"])?;
            hashes.insert(lost.clone(), synced.keep(&lost, bytes)?);
            let bytes = held("ServerStorage", [beside, "Hall", "Folder"])?;
            crate::system::files::atomic_write_file(&root.join(&store), &bytes)?;
            hashes.insert(store.clone(), synced.keep(&store, bytes)?);
            synced.hashes = Arc::new(hashes);
            let file = root.join("src/ServerStorage/Tool.luau");
            crate::system::files::atomic_write_file(&file, b"return 1")?;
            follow_moves((&root, &root.join("src")), &synced, None, Reach::Whole)?;
            let held = SettingsBytecode::read_file(&root.join(&store))?;
            let ids = held.instances.iter().map(|row| &*row.settings_id);
            let ids = ids.collect::<Vec<_>>();
            assert_eq!(ids[..2], ["1", beside]);
            assert!(
                ids.len() == 3 && ids[2] != beside && (ids[2] == "3") == own,
                "{ids:?}"
            );
        }
        Ok(())
    }

    /// The text of a script in a read-only package is in the store alone.
    #[test]
    fn a_script_of_a_read_only_package_gets_no_file_and_stays() -> Result<()> {
        let root = temp_dir("packed-is-not-gone");
        let folder = crate::tests::support::write_packed_link_project(&root);
        config::try_load_project(None, Some(&root))?;
        let store = root.join("instances/ReplicatedStorage.renium");
        let before = fs::read(&store)?;
        for (last, reach) in [(&before[..], Reach::Moves), (b"older", Reach::Whole)] {
            let synced = SyncedFiles {
                hashes: Arc::new(PathMap::from([(
                    PathBuf::from("instances/ReplicatedStorage.renium"),
                    sha256_hex(last),
                )])),
                ..Default::default()
            };
            follow_moves((&root, &root.join("src")), &synced, None, reach)?;
            assert!(!folder.join("Shared").exists());
            assert!(fs::read(&store)? == before);
        }
        Ok(())
    }

    /// A store of a folder the project maps holds what no file says: not each
    /// script, and also what a file of another kind makes. A folder deleted on
    /// disk goes from there, but not with a part or where Studio made it.
    #[test]
    fn a_script_moved_in_mapped_folders_keeps_its_instance() -> Result<()> {
        let root = project_dir("moves-in-mapped-folders");
        let write = |path: &str, text: &str| {
            crate::system::files::atomic_write_file(&root.join(path), text.as_bytes())
        };
        write(
            "renium.project.jsonc",
            r#"{ "schemaVersion": 1, "sourceRoot": "src", "globIgnorePaths": ["**/*.spec.luau"],
  "tree": {
    "ReplicatedStorage": { "Shared": { "$path": "src/shared" } },
    "ServerScriptService": { "Server": { "$path": "src/server" } }
  } }"#,
        )?;
        config::try_load_project(None, Some(&root))?;
        let [shared, server] = ["src/shared", "src/server"].map(|path| root.join(path));
        type Rows<'a> = &'a [(&'a str, &'a str, usize)];
        let rows: [(&Path, Rows); 2] = [
            (
                &shared,
                &[
                    ("Util", "ModuleScript", 0),
                    ("Data", "ModuleScript", 0),
                    ("Box", "Folder", 0),
                    ("Deep", "ModuleScript", 3),
                    ("Texts", "Folder", 0),
                    ("De", "Folder", 5),
                    ("Mixed", "Folder", 0),
                    ("Part", "Part", 7),
                    ("Mine", "Folder", 0),
                    ("Old", "Folder", 0),
                    ("One", "ModuleScript", 10),
                    ("Rules", "Configuration", 0),
                    ("Emptied", "Folder", 0),
                ],
            ),
            (&server, &[]),
        ];
        for (folder, rows) in rows {
            fs::create_dir_all(folder)?;
            let store = service_settings_path(folder);
            let mut document = new_store_document(&store, "")?;
            let rows = rows.iter();
            let rows = rows.map(|(name, class, parent)| {
                settings_instance(*name, *name, *class, Some(*parent))
            });
            document.instances.extend(rows);
            write_store(&store, &document)?;
        }
        write("src/shared/Data.json", "[1]")?;
        let files = [
            ("Util", "src/shared/Util2.luau"),
            ("Box/Deep", "src/server/new/Deep2.luau"),
            ("Plain", "src/shared/Plain2.luau"),
            ("Old/One", "src/shared/old/One.luau"),
        ];
        let mut hashes = PathMap::new();
        for (stood, now) in files {
            let text = format!("return '{stood}'");
            write(now, &text)?;
            let stood = PathBuf::from(format!("src/shared/{stood}.luau"));
            hashes.insert(stood, sha256_hex(text.as_bytes()));
        }
        for gone in [
            "Texts/De/Shop.json",
            "Mixed/Shop.json",
            "Rules/init.meta.json",
        ] {
            let gone = Path::new("src/shared").join(gone);
            hashes.insert(gone, sha256_hex(b"[2]"));
        }
        let by_command = Path::new("src/shared/Emptied/Gone.luau");
        hashes.insert(by_command.into(), sha256_hex(b"return 2"));
        write("src/shared/Util.spec.luau", "return 'Util'")?;
        let synced = SyncedFiles {
            hashes: Arc::new(hashes),
            ..Default::default()
        };
        let followed = follow_moves((&root, &root.join("src")), &synced, None, Reach::Whole)?;
        let went = followed
            .iter()
            .map(|script| (script.from.join("/"), script.to.join("/")));
        let went = went.collect::<Vec<_>>();
        let expected = [
            ("src/shared/Old/One", "src/shared/Old/One"),
            ("src/shared/Box/Deep", "src/server/new/Deep2"),
            ("src/shared/Util", "src/shared/Util2"),
            ("src/shared/Box", "src/shared/Box"),
            ("src/shared/Texts", "src/shared/Texts"),
            ("src/shared/Rules", "src/shared/Rules"),
        ];
        assert_eq!(went, expected.map(|(from, to)| (from.into(), to.into())));
        let held = |folder: &Path| -> Result<Vec<String>> {
            let document = SettingsBytecode::read_file(&service_settings_path(folder))?;
            let rows = document.instances.iter();
            Ok(rows
                .map(|row| format!("{} {}", row.settings_id, row.name))
                .skip(1)
                .collect())
        };
        let left = "Util Util2, Data Data, Mixed Mixed, Part Part, Mine Mine, Old old, One One, Emptied Emptied";
        assert_eq!(held(&shared)?.join(", "), left);
        let server = held(&server)?;
        assert!(
            server.len() == 2 && server[0].ends_with(" new"),
            "{server:?}"
        );
        assert_eq!(server[1], "Deep Deep2");
        Ok(())
    }

    /// Where Rojo reads the project too, a folder beside a script of its name
    /// is another instance: it stays where the script goes, and the other way.
    #[test]
    fn a_file_beside_others_of_its_name_goes_alone() -> Result<()> {
        type Rows<'a> = &'a [(&'a str, &'a str, &'a str, usize)];
        type Case<'a> = (Rows<'a>, &'a [(&'a str, &'a str)], &'a str, &'a [&'a str]);
        let cases: [Case; 6] = [
            (
                &[
                    ("own", "T.x", "ModuleScript", 0),
                    ("file", "T.x", "ModuleScript", 0),
                    ("box", "In", "Folder", 1),
                    ("in", "In", "ModuleScript", 3),
                ],
                &[
                    ("T.x/init.luau", "T.x/init.luau"),
                    ("T.x.lua", "T.x.lua"),
                    ("T.x/In/In.luau", ""),
                ],
                "T.x/In",
                &["own T.x", "file T.x"],
            ),
            (
                &[
                    ("run", "T.x", "LocalScript", 0),
                    ("box", "T", "Folder", 0),
                    ("in", "In", "ModuleScript", 2),
                ],
                &[
                    ("T.x.client.luau", "T.x.client.luau"),
                    ("T/In.luau", "T.x/In.luau"),
                ],
                "T.x/In.luau",
                &["run T.x", "box T.x", "in In"],
            ),
            (
                &[
                    ("run", "T", "Script", 0),
                    ("box", "T", "Folder", 0),
                    ("in", "In", "ModuleScript", 2),
                ],
                &[
                    ("T.server.luau", "U.server.luau"),
                    ("T/In.luau", "T/In.luau"),
                ],
                "U.server.luau",
                &["run U", "box T", "in In"],
            ),
            (
                &[
                    ("file", "T.x", "ModuleScript", 0),
                    ("run", "T.x", "LocalScript", 0),
                    ("own", "T.x", "ModuleScript", 0),
                ],
                &[
                    ("T.x.luau", "T.x.luau"),
                    ("T.x.client.luau", "T.x.client.luau"),
                    ("T.x/init.luau", ""),
                ],
                "T.x",
                &["file T.x", "run T.x"],
            ),
            (
                &[("own", "T", "ModuleScript", 0), ("run", "T", "Script", 0)],
                &[("T/init.luau", ""), ("T.server.luau", "T.server.luau")],
                "T",
                &["run T"],
            ),
            (
                &[("own", "V", "ModuleScript", 0)],
                &[("V/init.lua", "")],
                "V",
                &[],
            ),
        ];
        for (rows, files, sent, left) in cases {
            let root = temp_dir("moves-beside-a-namesake");
            let write = |path: &Path, text: &str| {
                crate::system::files::atomic_write_file(&root.join(path), text.as_bytes())
            };
            write(
                Path::new("default.project.json"),
                r#"{ "name": "Game", "tree": { "$className": "DataModel",
  "ReplicatedStorage": { "Shared": { "$path": "src/shared" } } } }"#,
            )?;
            let shared = root.join("src/shared");
            fs::create_dir_all(&shared)?;
            fs::create_dir_all(config::remembered_files(&root))?;
            config::try_load_project(None, Some(&root))?;
            let store = service_settings_path(&shared);
            let mut document = new_store_document(&store, "")?;
            let rows = rows.iter();
            let rows = rows.map(|(id, name, class, above)| {
                settings_instance(*id, *name, *class, Some(*above))
            });
            document.instances.extend(rows);
            write_store(&store, &document)?;
            let place = |file: &str| Path::new("src/shared").join(file);
            let mut hashes = PathMap::new();
            for (stood, now) in files {
                hashes.insert(place(stood), sha256_hex(stood.as_bytes()));
                if !now.is_empty() {
                    write(&place(now), stood)?;
                }
            }
            let synced = SyncedFiles {
                hashes: Arc::new(hashes),
                ..Default::default()
            };
            let chosen = Chosen::new(&root, &[place(sent)]);
            let folders = (&*root, &*root.join("src"));
            follow_moves(folders, &synced, None, Reach::Some(&chosen))?;
            let document = SettingsBytecode::read_file(&store)?;
            let held = document.instances[1..].iter();
            let held = held.map(|row| format!("{} {}", row.settings_id, row.name));
            assert_eq!(held.collect::<Vec<_>>(), left);
            for (stood, now) in files.iter().filter(|(_, now)| !now.is_empty()) {
                assert_eq!(fs::read_to_string(root.join(place(now)))?, *stood);
            }
        }
        Ok(())
    }

    #[test]
    fn both_forms_of_a_script_file_stand_at_one_place() {
        let root = project_dir("script-file-forms");
        let folder = root.join("src/ReplicatedStorage/Kit");
        for name in ["init", "Kit", "Kit.spec", "init.spec", "init.server_2"] {
            for kind in ["luau", "lua", "server.luau", "client.luau", "plugin.luau"] {
                let file = folder.join(format!("{name}.{kind}"));
                let other = other_file_form(&file).unwrap();
                let places = [&file, &other].map(|file| script_place(&root, file).unwrap());
                assert_eq!(places[0], places[1], "{}", file.display());
                assert_eq!(other_file_form(&other), Some(file));
            }
        }
    }

    /// `Kit/init.spec.luau` is the file of a script in Kit, not of Kit.
    #[test]
    fn a_script_whose_name_starts_with_init_keeps_its_file() -> Result<()> {
        let scripts = [
            ("Kit/init.luau", "Kit", "ModuleScript", 0),
            ("Kit.spec.luau", "Kit.spec", "ModuleScript", 0),
            ("Kit/init.spec.luau", "init.spec", "ModuleScript", 1),
            ("Kit/init.story.server.luau", "init.story", "Script", 1),
            ("Kit/init.test.client.luau", "init.test", "LocalScript", 1),
            ("Kit/init.server_2.luau", "init.server_2", "ModuleScript", 1),
        ];
        for (reach, known, held) in [
            (Reach::Replacing, 6, 6),
            (Reach::Replacing, 2, 6),
            (Reach::Whole, 2, 6),
            (Reach::Moves, 2, 2),
        ] {
            let root = project_dir("scripts-named-init");
            let source = root.join("src");
            let store = service_settings_path(&source.join("ReplicatedStorage"));
            write_store(&store, &new_store_document(&store, "ReplicatedStorage")?)?;
            let mut document = SettingsBytecode::read_file(&store)?;
            for (_, name, class, parent) in &scripts[..known] {
                (document.instances).push(settings_instance(*name, *name, *class, Some(*parent)));
            }
            write_store(&store, &document)?;
            let file = |name: &str| Path::new("src/ReplicatedStorage").join(name);
            for (name, ..) in scripts {
                crate::system::files::atomic_write_file(&root.join(file(name)), name.as_bytes())?;
            }
            let synced = scripts[..known].iter();
            let synced = synced.map(|(name, ..)| (file(name), sha256_hex(name.as_bytes())));
            let synced = SyncedFiles {
                hashes: Arc::new(synced.collect()),
                ..Default::default()
            };
            follow_moves((&root, &source), &synced, None, reach)?;
            for (name, ..) in scripts {
                assert_eq!(fs::read_to_string(root.join(file(name)))?, name);
            }
            let files = crate::automation::tools::script_files(&source);
            assert_eq!(files.len(), scripts.len(), "{files:?}");
            let document = SettingsBytecode::read_file(&store)?;
            let mut names = document.instances[1..]
                .iter()
                .map(|row| (&*row.name, row.parent_index));
            let mut wanted = scripts[..held]
                .iter()
                .map(|(_, name, _, parent)| (*name, Some(*parent)));
            assert_eq!(
                names.by_ref().collect::<BTreeSet<_>>(),
                wanted.by_ref().collect()
            );
        }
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
            let mut hashes = PathMap::new();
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
            let chosen = chosen.map(|path| Chosen::new(&root, std::slice::from_ref(path)));
            let reach = chosen.as_ref().map_or(Reach::Whole, Reach::Some);
            follow_moves(folders, &synced, None, reach)?;
            let document = SettingsBytecode::read_file(&store)?;
            let ids = document.instances[1..].iter().map(|row| &*row.settings_id);
            assert_eq!(ids.collect::<Vec<_>>(), rows);
            let names = crate::automation::tools::script_files(&source).len();
            assert_eq!(names, files.len());
            for (file, id) in files.iter().zip(["Q2", "Q4", "A", "B"]) {
                let text = fs::read_to_string(root.join(format!("{service}/{file}.luau")))?;
                assert_eq!(text, id, "{file}");
            }
        }
        Ok(())
    }

    #[test]
    fn two_files_of_one_script_become_one_only_where_nothing_is_lost() -> Result<()> {
        for (synced, form, joined, left) in [
            (None, "return 1", false, [true, true]),
            (Some("return 1"), "return 2", true, [false, true]),
        ] {
            let root = project_dir("two-files-of-one-script");
            let [new, held] = ["Two.luau", "Two/init.luau"]
                .map(|name| Path::new("src/ReplicatedStorage").join(name));
            for (path, text) in [(&new, "return 1"), (&held, form)] {
                crate::system::files::atomic_write_file(&root.join(path), text.as_bytes())?;
            }
            let hashes = synced.map(|text: &str| (held.clone(), sha256_hex(text.as_bytes())));
            let synced = SyncedFiles {
                hashes: Arc::new(hashes.into_iter().collect()),
                ..Default::default()
            };
            let files = [root.join(&new)];
            assert_eq!(join_forms(&root, &synced, files.iter())?, joined);
            assert_eq!([&new, &held].map(|path| root.join(path).exists()), left);
            assert_eq!(fs::read_to_string(root.join(&held))?, form);
        }
        Ok(())
    }

    #[test]
    fn only_a_file_that_no_push_can_send_is_told_apart() -> Result<()> {
        let root = project_dir("files-that-cannot-go");
        let folder = root.join("src/ReplicatedStorage");
        let files = [
            ("Good.luau", &b"return 1"[..]),
            ("Box/Good.luau", b"return 2"),
            ("Bad.luau", b"return '\xff'"),
            ("Two.luau", b"return 3"),
            ("Two/init.luau", b"return 4"),
        ];
        let paths = files.map(|(name, _)| folder.join(name));
        for (path, (_, text)) in paths.iter().zip(files) {
            crate::system::files::atomic_write_file(path, text)?;
        }
        let cannot = files_that_cannot_go(&root, &paths);
        assert_eq!(cannot, BTreeSet::from_iter(paths[2..].iter().cloned()));
        let refused = join_forms(&root, &SyncedFiles::default(), paths[3..4].iter()).unwrap_err();
        assert!(refused.to_string().contains("files of the same script"));
        Ok(())
    }

    #[test]
    fn a_half_written_data_file_holds_back_only_its_services() -> Result<()> {
        let root = project_dir("half-written");
        let project = root.join("renium.project.jsonc");
        let tree = r#"{"schemaVersion": 1, "tree": {
            "ReplicatedStorage": {"Shared": {"$path": "shared"}},
            "ServerScriptService": {"Server": {"$path": "server"}}
        }}"#;
        fs::write(&project, tree)?;
        let [half, beside, apart] =
            ["shared/Half.json", "shared/A.luau", "server/B.luau"].map(|file| root.join(file));
        for (path, text) in [(&half, r#"{"speed": 16,"#), (&beside, ""), (&apart, "")] {
            crate::system::files::atomic_write_file(path, text.as_bytes())?;
        }
        let loaded = config::load_project(Some(&project), None)?;
        let paths = [half.clone(), beside.clone(), apart.clone()];
        let waits = files_beside_unreadable(&loaded, &paths, [].iter());
        assert_eq!(waits, BTreeSet::from([half.clone(), beside.clone()]));
        let waits = files_beside_unreadable(&loaded, &paths[1..], [&half].into_iter());
        assert_eq!(waits, BTreeSet::from([beside]));
        fs::write(&half, r#"{"speed": 16}"#)?;
        assert!(files_beside_unreadable(&loaded, &paths, [].iter()).is_empty());
        Ok(())
    }

    /// Where the disk finds a file by another spelling of its name, one that
    /// was renamed in upper and lower case alone is sent by its new name only.
    #[cfg(not(target_os = "linux"))]
    #[test]
    fn a_file_renamed_in_case_alone_is_sent_once() -> Result<()> {
        let root = project_dir("sent-once");
        let file = root.join("src/ReplicatedStorage/shop.luau");
        crate::system::files::atomic_write_file(&file, b"return 1")?;
        let old = PathBuf::from("src/ReplicatedStorage/Shop.luau");
        let synced = SyncedFiles {
            hashes: Arc::new(PathMap::from([(old, sha256_hex(b"return 1"))])),
            ..Default::default()
        };
        let store = service_settings_path(&root.join("src/ReplicatedStorage"));
        let to = script_place(&root, &file).context("no script has the file")?;
        let mut from = to.clone();
        *from.last_mut().unwrap() = "Shop".into();
        let moved = Followed {
            from,
            to,
            stores: [store.clone(), store.clone()],
            file: file.clone(),
        };
        let context = crate::tests::support::bound_to(&root);
        let chosen = Chosen::new(&root, std::slice::from_ref(&file));
        let sent = with_moved(&context, &synced, vec![moved], &chosen)?;
        assert_eq!(
            sent.into_iter().collect::<BTreeSet<_>>(),
            [store, file].into()
        );
        Ok(())
    }

    /// `cp -r` brings back what `rm -r` took a moment before.
    #[test]
    fn a_script_file_that_is_back_keeps_its_instance() -> Result<()> {
        let root = project_dir("files-that-are-back");
        let folder = root.join("src/ReplicatedStorage");
        let store = service_settings_path(&folder);
        let mut document = new_store_document(&store, "ReplicatedStorage")?;
        for (name, class, parent) in [("Kit", "Folder", 0), ("A", "ModuleScript", 1)] {
            (document.instances).push(settings_instance(name, name, class, Some(parent)));
        }
        write_store(&store, &document)?;
        let held = fs::read(&store)?;
        let [file, moved] = ["Kit/A.luau", "Kit/B.luau"].map(|name| folder.join(name));
        crate::system::files::atomic_write_file(&file, b"return 1")?;
        crate::system::files::atomic_write_file(&moved, b"return 2")?;
        let resolve = |_: &str| Ok((store.clone(), "ReplicatedStorage".into()));
        for op in [
            json!({ "op": "remove", "service": "ReplicatedStorage", "path": "Kit" }),
            json!({ "op": "rename", "service": "ReplicatedStorage", "path": "A", "name": "B" }),
        ] {
            let ops = parse_batch_ops(&json!([op]).to_string())?;
            let mapped = MappedStores::default();
            let files = ScriptFiles::Moved(std::slice::from_ref(&moved), &HashMap::new());
            let done = apply_store_batch(ops, &resolve, files, &mapped, false, true);
            assert!(
                done.err().is_some_and(|error| error.is::<FileIsBack>()),
                "{op}"
            );
            assert_eq!(fs::read(&store)?, held);
            assert_eq!(
                [&file, &moved].map(|file| fs::read(file).unwrap()),
                [b"return 1", b"return 2"]
            );
        }
        Ok(())
    }

    /// What was in a script goes with it, and what is gone leaves no folder.
    #[test]
    fn a_script_gone_from_one_that_moved_or_went_goes_unless_it_holds_more() -> Result<()> {
        let rows = [
            ("Shop", "ModuleScript", 0),
            ("Sub", "ModuleScript", 1),
            ("Low", "ModuleScript", 2),
            ("Held", "ModuleScript", 1),
            ("Value", "StringValue", 4),
            ("Gone", "ModuleScript", 0),
            ("Under", "ModuleScript", 6),
        ];
        let files = ["Shop", "Shop/Sub", "Shop/Held", "Gone"].map(|path| format!("{path}/init"));
        let files = (files.iter().map(String::as_str)).chain(["Shop/Sub/Low", "Gone/Under"]);
        let files = files.collect::<Vec<_>>();
        let moved = [
            "Held Folder",
            "New Folder",
            "Shop ModuleScript",
            "Value StringValue",
        ];
        let named = ["Gone ModuleScript", "Under ModuleScript"];
        for (whole, mut left) in [
            (true, moved.to_vec()),
            (false, [&moved[..], &named].concat()),
        ] {
            let root = project_dir("scripts-in-a-moved-one");
            let folder = root.join("src/ReplicatedStorage");
            let store = service_settings_path(&folder);
            let mut document = new_store_document(&store, "ReplicatedStorage")?;
            (document.instances).extend(
                rows.map(|(name, class, parent)| {
                    settings_instance(name, name, class, Some(parent))
                }),
            );
            write_store(&store, &document)?;
            let now = folder.join("New/Shop.luau");
            crate::system::files::atomic_write_file(&now, b"return 'Shop/init'")?;
            let hashes = files.iter().map(|file| {
                let path = format!("src/ReplicatedStorage/{file}.luau").into();
                (path, sha256_hex(format!("return '{file}'").as_bytes()))
            });
            let synced = SyncedFiles {
                hashes: Arc::new(hashes.collect()),
                ..Default::default()
            };
            let chosen = Chosen::new(&root, &[now]);
            let reach = if whole {
                Reach::Whole
            } else {
                Reach::Some(&chosen)
            };
            follow_moves((&root, &root.join("src")), &synced, None, reach)?;
            let document = SettingsBytecode::read_file(&store)?;
            let held = document.instances[1..].iter();
            let mut held = held
                .map(|row| format!("{} {}", row.name, row.class_name))
                .collect::<Vec<_>>();
            held.sort();
            left.sort_unstable();
            assert_eq!(held, left);
        }
        Ok(())
    }

    #[test]
    fn a_script_in_the_place_of_a_folder_keeps_what_that_holds() -> Result<()> {
        let root = project_dir("script-for-a-folder");
        let folder = root.join("src/ServerScriptService");
        let store = service_settings_path(&folder);
        let mut document = new_store_document(&store, "ServerScriptService")?;
        for (name, class, parent) in [
            ("Shop", "Folder", 0),
            ("Stock", "Folder", 1),
            ("Price", "NumberValue", 0),
        ] {
            let mut instance = settings_instance(name, name, class, Some(parent));
            instance.attributes.insert("Of".into(), json!(name));
            document.instances.push(instance);
        }
        write_store(&store, &document)?;
        let (now, _) = contents::sha256(&store)?;
        let synced = SyncedFiles {
            hashes: Arc::new([(store.strip_prefix(&root)?.to_path_buf(), now)].into()),
            ..Default::default()
        };
        for file in [
            "New.client.luau",
            "Shop/Stock.server.luau",
            "Shop/init.server.luau",
        ] {
            let file = folder.join(file);
            crate::system::files::atomic_write_file(&file, b"return 1")?;
            let spec =
                infer_editor_source_path_spec_in_service(&folder, "ServerScriptService", &file);
            let spec = spec.context("A script file has a place")?;
            crate::editor::document::ensure_editor_source_target_in_bytecode(&mut document, &spec)?;
        }
        follow_moves((&root, &root.join("src")), &synced, None, Reach::Whole)?;
        let held = SettingsBytecode::read_file(&store)?;
        write_store(&store, &document)?;
        assert_eq!(held, SettingsBytecode::read_file(&store)?);
        assert_eq!(held.instances[1].attributes["Of"], json!("Shop"));
        assert_eq!(held.instances[2].class_name, "Script");
        Ok(())
    }

    /// What the store holds below ReplicatedStorage once the scripts of `rows`,
    /// which stood in `files`, stand where the second of each says.
    fn after_moves(rows: &[(&str, &str, usize)], files: &[[&str; 2]]) -> Result<Vec<String>> {
        let root = project_dir("where-scripts-go");
        let folder = root.join("src/ReplicatedStorage");
        let store = service_settings_path(&folder);
        let mut document = new_store_document(&store, "ReplicatedStorage")?;
        (document.instances).extend(
            rows.iter().map(|(name, class, parent)| {
                settings_instance(*name, *name, *class, Some(*parent))
            }),
        );
        write_store(&store, &document)?;
        let mut hashes = PathMap::new();
        for [stood, stands] in files {
            let text = format!("return '{stood}'");
            let now = folder.join(format!("{stands}.luau"));
            crate::system::files::atomic_write_file(&now, text.as_bytes())?;
            let stood = format!("src/ReplicatedStorage/{stood}.luau").into();
            hashes.insert(stood, sha256_hex(text.as_bytes()));
        }
        let synced = SyncedFiles {
            hashes: Arc::new(hashes),
            ..Default::default()
        };
        follow_moves((&root, &root.join("src")), &synced, None, Reach::Whole)?;
        let document = SettingsBytecode::read_file(&store)?;
        let mut held = (1..document.instances.len())
            .map(|row| {
                let id = &document.instances[row].settings_id;
                format!("{}: {id}", names_to(&document, row)[1..].join("/"))
            })
            .collect::<Vec<_>>();
        held.sort();
        fs::remove_dir_all(root)?;
        Ok(held)
    }

    #[test]
    fn a_script_waits_for_the_one_that_leaves_its_new_folder() -> Result<()> {
        let rows = [
            ("Box", "Folder", 0),
            ("Inner", "ModuleScript", 1),
            ("Tool", "ModuleScript", 0),
            ("Sword", "ModuleScript", 0),
        ];
        for (folder, main) in [("Case", "Case/Main"), ("Box", "Tool/Main")] {
            let inner = format!("{folder}/Inner");
            let files = [
                ["Box/Inner", &inner],
                ["Tool", main],
                ["Sword", "Tool/Sword"],
            ];
            let mut held = after_moves(&rows, &files)?;
            let new = held.iter().position(|row| row.starts_with("Tool: "));
            held.remove(new.context("the new folder")?);
            let mut stand = [
                format!("{inner}: Inner"),
                format!("{main}: Tool"),
                format!("{folder}: Box"),
                "Tool/Sword: Sword".into(),
            ];
            stand.sort();
            assert_eq!(held, stand);
        }
        Ok(())
    }

    /// The text of the file there can be that of a script gone from another place.
    #[test]
    fn a_script_that_went_along_with_its_folder_keeps_its_file() -> Result<()> {
        let rows = [
            ("Kit", "ModuleScript", 0),
            ("New", "ModuleScript", 1),
            ("Tool", "ModuleScript", 0),
        ];
        let files = [
            ["Kit/init", "Case/init"],
            ["Kit/New", "Case/New"],
            ["Tool", "Case/New"],
        ];
        let held = after_moves(&rows, &files)?;
        assert!(held.contains(&"Case: Kit".into()), "{held:?}");
        assert!(held.contains(&"Case/New: New".into()), "{held:?}");
        Ok(())
    }

    #[test]
    fn a_script_moves_below_what_it_holds() -> Result<()> {
        let rows = [
            ("Box", "Folder", 0),
            ("Tool", "ModuleScript", 1),
            ("Kid", "Folder", 2),
            ("Deep", "ModuleScript", 3),
            ("Low", "ModuleScript", 4),
            ("Value", "StringValue", 3),
            ("Own", "StringValue", 2),
            ("Beside", "ModuleScript", 2),
        ];
        for to in [
            "Case/Tool/Kid/Main",
            "Case/Tool/Kid/Tool",
            "Case/Tool/Kid/Deep/Main",
            "Case/Tool/Kid/New/Main",
        ] {
            let files = [
                ["Box/Tool/init", to],
                ["Box/Tool/Kid/Deep/init", "Case/Tool/Kid/Deep/init"],
                ["Box/Tool/Kid/Deep/Low", "Case/Tool/Kid/Deep/Low"],
                ["Box/Tool/Beside", "Case/Tool/Beside"],
            ];
            let held = after_moves(&rows, &files)?.into_iter();
            let new = ["Case/Tool: ", "Case/Tool/Kid/New: "];
            let held = held.filter(|row| !new.iter().any(|folder| row.starts_with(folder)));
            let mut stand = vec![
                "Case: Box".to_string(),
                "Case/Tool/Beside: Beside".into(),
                "Case/Tool/Kid: Kid".into(),
                "Case/Tool/Kid/Deep: Deep".into(),
                "Case/Tool/Kid/Deep/Low: Low".into(),
                "Case/Tool/Kid/Value: Value".into(),
                format!("{to}: Tool"),
                format!("{to}/Own: Own"),
            ];
            stand.sort();
            assert_eq!(held.collect::<Vec<_>>(), stand, "{to}");
        }
        Ok(())
    }

    #[test]
    fn a_folder_that_went_with_its_scripts_goes_unless_it_holds_more() -> Result<()> {
        let left = [
            "Holder", "Value", "D", "Tagged", "C", "Open", "E", "Emptied", "G",
        ];
        let all = Chosen::new(Path::new(""), &["src/ReplicatedStorage".into()]);
        for (reach, left) in [
            (Reach::Some(&all), &left[..]),
            (
                Reach::Whole,
                &["Holder", "Value", "Tagged", "Open", "Emptied", "G"],
            ),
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
                ("Emptied", "Folder", 0),
                ("Outer", "Folder", 0),
                ("Middle", "ModuleScript", 13),
                ("Inner", "Folder", 14),
                ("Low", "ModuleScript", 15),
                ("Nested", "Folder", 8),
                ("F", "ModuleScript", 17),
                ("Apart", "Folder", 0),
                ("G", "ModuleScript", 19),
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
            let gone = [
                "Bare/Deep/A",
                "Bare/B",
                "Holder/D",
                "Tagged/C",
                "Tagged/Nested/F",
                "Open/E",
                "Emptied/F",
                "Outer/Middle/init",
                "Outer/Middle/Inner/Low",
            ];
            let gone = gone.map(|script| format!("src/ReplicatedStorage/{script}.luau").into());
            let mut hashes = Vec::from(gone.map(|path| (path, sha256_hex(b"return 1"))));
            // Another script moved somewhere else at the same time.
            fs::write(source.join("ReplicatedStorage/G.luau"), "return 2")?;
            let from = "src/ReplicatedStorage/Apart/G.luau".into();
            hashes.push((from, sha256_hex(b"return 2")));
            let synced = SyncedFiles {
                hashes: Arc::new(hashes.into_iter().collect()),
                ..Default::default()
            };
            follow_moves((&root, &source), &synced, None, reach)?;
            let document = SettingsBytecode::read_file(&store)?;
            let names = document.instances[1..].iter().map(|row| &*row.name);
            assert_eq!(names.collect::<Vec<_>>(), left);
        }
        Ok(())
    }

    #[test]
    fn what_a_gone_folder_held_goes_only_where_its_files_made_it() -> Result<()> {
        type Rows<'a> = &'a [(&'a str, &'a str, usize)];
        let tool = ("Tool", "ModuleScript", 1);
        let value = |name| (name, "StringValue", 1);
        let data: Rows = &[
            tool,
            ("Data", "ModuleScript", 1),
            ("Inner", "Folder", 3),
            ("Deep", "StringValue", 4),
        ];
        let cases: [(Rows, &[&str], bool); 9] = [
            (data, &["Tool.luau", "Data.json"], true),
            (&[tool, value("Dat")], &["Tool.luau", "Data.json"], false),
            (
                &[tool, value("Extra")],
                &["Tool.luau", "Sub/Extra.json"],
                false,
            ),
            (&[tool, value("Own")], &["Tool.luau", "Own.luau"], false),
            (
                &[tool, value("Note")],
                &["Tool.luau", "Note.meta.json"],
                false,
            ),
            (&[value("Old")], &["Old.renium"], false),
            (&[], &["Note.meta.json"], false),
            (&[], &["Old.renium"], false),
            (&[], &["init.meta.json"], true),
        ];
        for (rows, files, goes) in cases {
            let root = project_dir("what-a-gone-folder-held");
            let source = root.join("src");
            let store = service_settings_path(&source.join("ReplicatedStorage"));
            write_store(&store, &new_store_document(&store, "ReplicatedStorage")?)?;
            let mut document = SettingsBytecode::read_file(&store)?;
            for (name, class, parent) in [&[("Kit", "Folder", 0)], rows].concat() {
                (document.instances).push(settings_instance(name, name, class, Some(parent)));
            }
            write_store(&store, &document)?;
            let mut synced = SyncedFiles {
                path: root.join("state.pull.rmp"),
                ..Default::default()
            };
            let mut hashes = PathMap::new();
            for file in files {
                let path = Path::new("src/ReplicatedStorage/Kit").join(file);
                let held = synced.keep(&path, br#"{ "className": "Model" }"#.to_vec())?;
                hashes.insert(path, held);
            }
            synced.hashes = Arc::new(hashes);
            follow_moves((&root, &source), &synced, None, Reach::Whole)?;
            let left = SettingsBytecode::read_file(&store)?;
            let left = left.instances.iter().any(|row| row.name == "Kit");
            assert_eq!(left, !goes, "{files:?}");
        }
        Ok(())
    }

    #[test]
    fn a_folder_goes_from_the_one_of_two_alike_that_its_files_describe() -> Result<()> {
        let classes = ["Model", "Configuration"];
        for (own, other) in [[0, 1], [1, 0]].map(|[own, other]| (classes[own], classes[other])) {
            let root = project_dir("gone-below-one-of-two");
            let write = |path: &str, text: &str| {
                crate::system::files::atomic_write_file(&root.join(path), text.as_bytes())
            };
            write(
                "default.project.json",
                r#"{ "name": "g", "tree": { "$className": "DataModel",
    "ReplicatedStorage": { "Shared": { "$path": "src/shared" } } } }"#,
            )?;
            write(
                "renium.project.jsonc",
                r#"{ "schemaVersion": 1, "rojoProject": "default.project.json" }"#,
            )?;
            config::try_load_project(None, Some(&root))?;
            let hold = "src/shared/Hold/init.meta.json";
            let text = format!(r#"{{ "className": "{own}" }}"#);
            write(hold, &text)?;
            let store = service_settings_path(&root.join("src/shared"));
            let mut document = new_store_document(&store, "")?;
            for class in classes {
                let row = document.instances.len();
                (document.instances).push(settings_instance(class, "Hold", class, Some(0)));
                let kit = format!("Kit of {class}");
                (document.instances).push(settings_instance(kit, "Kit", "Folder", Some(row)));
            }
            write_store(&store, &document)?;
            let mut synced = SyncedFiles {
                path: root.join("state.pull.rmp"),
                ..Default::default()
            };
            let held = synced.keep(Path::new(hold), text.into_bytes())?;
            let gone = "src/shared/Hold/Kit/Shop.json".into();
            let hashes = [(hold.into(), held), (gone, sha256_hex(b"[2]"))];
            synced.hashes = Arc::new(hashes.into_iter().collect());
            follow_moves((&root, &root.join("src")), &synced, None, Reach::Whole)?;
            let left = SettingsBytecode::read_file(&store)?.instances;
            let left = left.iter().filter(|row| row.name == "Kit");
            let left = left.map(|row| &*row.settings_id).collect::<Vec<_>>();
            assert_eq!(left, [format!("Kit of {other}")], "{own}");
        }
        Ok(())
    }
}
