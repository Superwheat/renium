//! Seeded simulation of working days: both sides edit, script files and
//! folders move on disk, and the commands of a session run between the edits
//! in any order, through the code they run, against a model of Studio.
//!
//! Every edit leaves a mark nothing else writes: a name, a value, an
//! attribute, a line of source. A command may drop a mark from both sides
//! only where an edit dropped it before or a decision chose against it, may
//! give back none an edit dropped, and names what it leaves on one side.
//!
//! Git takes the store of a service away for a while, also with scripts, and
//! Studio saves its place now and then and opens it again without what came
//! after.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use super::super::open_place::{OpenStudio, follow_studio, remember_place};
use super::super::sim::{
    FOLDER_ONLY, Node, Op, Side, Tree, add_second_service, edit_freely, first_tree, valued,
};
use super::*;
use crate::editor::types::{BulkColumnKind, BulkPropertyValues, EditorBulkPropertyPatch};
use crate::tests::support::{SimRng as Rng, run_seeds_and, told};

mod beside_git;
mod panel_switches;
#[cfg(windows)]
mod scanned;

type Marks = BTreeMap<String, usize>;

thread_local! {
    /// How many captures of whole services the pulls of this thread took.
    static EXPORTS: Cell<usize> = const { Cell::new(0) };
    /// How many captures this thread had asked for as its last push imported.
    static IMPORTED: Cell<Option<usize>> = const { Cell::new(None) };
    /// The stores as the last push of this thread found them in its stage.
    static STAGED: RefCell<ProjectSnapshot> = RefCell::default();
}
/// How often a pull took no capture of a service: beside unsent edits, with
/// none, and with something of Studio's; and how often an import read none back.
static WITHOUT_A_CAPTURE: [std::sync::atomic::AtomicUsize; 4] =
    [const { std::sync::atomic::AtomicUsize::new(0) }; 4];

const STEPS: usize = 14;
const PLAIN: &str = "-- same";

struct Away {
    store: Vec<u8>,
    scripts: PathMap<String>,
    /// The scripts whose file has its other form since all below them went.
    above: Vec<PathBuf>,
}

struct Day<'a> {
    context: &'a BoundContext,
    bridge: &'a BridgeServer,
    root: PathBuf,
    coordinator: Coordinator,
    scopes: Rc<BTreeMap<String, [PathBuf; 2]>>,
    paths: Vec<PathBuf>,
    studio: Rc<RefCell<Tree>>,
    rng: Rng,
    counter: u64,
    /// The marks both sides held at once.
    synced: BTreeSet<String>,
    /// The marks an edit of each side dropped, files first.
    dropped: [BTreeSet<String>; 2],
    /// The marks a move or removal on disk dropped that a row still holds.
    leaving: BTreeSet<String>,
    /// The names of those whose references the last command's decisions empty.
    cleared: HashSet<String>,
    /// The marks two instances held at once, so that no edit drops them.
    copied: BTreeSet<String>,
    /// The marks that may come back: such as the names a file put into a folder
    /// gave back to the folders above it.
    revived: BTreeSet<String>,
    /// The marks that pulls of one service took out of the files since the last
    /// save or sync of all: Studio may have what had them in another service.
    taken_out: BTreeSet<String>,
    /// What moved on disk since the last command, from where and to where.
    moved: Vec<[PathBuf; 2]>,
    /// The scripts deleted on disk since.
    deleted: Vec<PathBuf>,
    sent: Rc<Cell<bool>>,
    tracker: Arc<Mutex<super::Tracker>>,
    /// What Git took away of a service.
    away: BTreeMap<String, Away>,
    /// The references of the stores it brought back, with their holders, whose
    /// targets the files had moved meanwhile.
    outdated: Vec<(String, Value)>,
    identity: PairIdentity,
    place: PathBuf,
    /// The seconds the place file was saved and Studio was started at.
    clock: u64,
    /// What the place file holds, and of its marks those Studio had dropped,
    /// those no sync had seen, and all that were on Studio's side alone.
    saved: Tree,
    saved_dropped: BTreeSet<String>,
    saved_own: BTreeSet<String>,
    saved_alone: BTreeSet<String>,
    /// Whether both sides also copy what they have.
    copies: bool,
    /// Whether Git also switches the files as a whole to another state of
    /// them, which `branches` holds.
    switches: bool,
    branches: Vec<ProjectSnapshot>,
}

/// The instances that hold a mark in a value, an attribute or their source, by
/// it, and all there are.
#[derive(Default)]
struct Holders {
    of: BTreeMap<String, BTreeSet<String>>,
    all: HashSet<String>,
    /// Whether a store is away, which alone says what its scripts belong to.
    lacks: bool,
}

impl Holders {
    fn add(&mut self, id: &str, marks: Marks) {
        let id = id.split('~').next().unwrap_or(id);
        self.all.insert(id.into());
        for mark in marks.into_keys() {
            self.of.entry(mark).or_default().insert(id.into());
        }
    }
}

/// What a command answered, and the side it was told to give way.
struct Answer {
    /// Whether it was `lon`, after which both sides hold the same.
    live: bool,
    text: String,
    held: bool,
    yields: [bool; 2],
    /// Whether that is for all conflicts, of which no word is said then.
    prefers: bool,
    /// The only service the command was for.
    one: Option<&'static str>,
    /// It sent the files alone that Studio opened without.
    lost: bool,
}

fn count(marks: &mut Marks, mark: impl Into<String>) {
    *marks.entry(mark.into()).or_default() += 1;
}

fn count_lines(marks: &mut Marks, source: &str) {
    for line in source.lines().filter(|line| !matches!(*line, "" | PLAIN)) {
        count(marks, line);
    }
}

fn count_row(marks: &mut Marks, row: &SettingsBytecodeInstance) {
    let values = row.properties.values().chain(row.attributes.values());
    for mark in values.filter_map(text).chain([row.name.as_str()]) {
        count(marks, mark);
    }
}

/// The names a script file's path gives its instance and the folders above.
fn names_of(file: &Path) -> Vec<String> {
    let mut names = file
        .components()
        .filter_map(|part| part.as_os_str().to_str())
        .map(|part| part.split(['.', '_']).next().unwrap_or(part).to_string())
        .collect::<Vec<_>>();
    names.retain(|name| name != "init");
    names
}

/// Whether a script of the name of the folder `path` stands beside it, or the
/// other way around: both would be one name in Studio.
fn other_form_stands(path: &Path) -> bool {
    let stem = |path: &Path| names_of(Path::new(path.file_name().unwrap_or_default()));
    (fs::read_dir(path.parent().unwrap())
        .into_iter()
        .flatten()
        .flatten())
    .any(|entry| {
        entry.path().is_dir() == path.extension().is_some() && stem(&entry.path()) == stem(path)
    })
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().or_else(|| value.get("value")?.as_str())
}

fn studio_marks(tree: &Tree) -> Marks {
    let mut marks = Marks::new();
    for node in tree.nodes.values().filter(|node| node.parent.is_some()) {
        count(&mut marks, &node.name);
        if node.class == "StringValue" {
            count(&mut marks, node.value.as_deref().unwrap_or_default());
        }
        for value in node.attributes.values() {
            count(&mut marks, value);
        }
        count_lines(&mut marks, node.source.as_deref().unwrap_or_default());
    }
    marks
}

/// A script of enough lines of its own to be known again after an edit.
fn long_source(counter: &mut u64) -> String {
    let mut line = || {
        *counter += 1;
        format!("-- s{counter}\n")
    };
    let plain = format!("{PLAIN}\n{PLAIN}\n");
    [
        line(),
        line(),
        plain.clone(),
        line(),
        line(),
        plain,
        line(),
        line(),
    ]
    .concat()
}

/// `source` as one program or two leave it: at times all of its lines or the
/// first half end as on Windows.
fn with_line_ends(source: &str, fresh: u64) -> String {
    let lines = source.split_inclusive('\n');
    let windows = match fresh % 8 {
        0 => usize::MAX,
        1 | 2 => lines.clone().count() / 2,
        _ => 0,
    };
    let ended = |(at, line): (usize, &str)| match at < windows {
        true => line.replace('\n', "\r\n"),
        false => line.into(),
    };
    lines.enumerate().map(ended).collect()
}

/// The instance `path` names from its service down.
fn instance_at<'a>(tree: &'a Tree, path: &[String]) -> Option<&'a String> {
    let mut nodes = tree.nodes.iter();
    let (id, _) = nodes.find(|(_, node)| names_above(tree, node) == path)?;
    Some(id)
}

/// The names from the service down to `node`.
fn names_above(tree: &Tree, node: &Node) -> Vec<String> {
    let mut names = vec![node.name.clone()];
    let mut above = node.parent.as_ref();
    while let Some(parent) = above.and_then(|parent| tree.nodes.get(parent)) {
        names.push(parent.name.clone());
        above = parent.parent.as_ref();
    }
    names.reverse();
    names
}

/// Studio as `context`'s project lays it out, over the files: the paths of
/// `services`, or of every one where none is named.
fn captured(
    context: &BoundContext,
    scopes: &BTreeMap<String, [PathBuf; 2]>,
    studio: &Tree,
    services: &[String],
) -> Result<(ProjectSnapshot, HashSet<PathBuf>)> {
    let paths = (scopes.iter())
        .filter(|(service, _)| services.is_empty() || services.contains(service))
        .flat_map(|(_, paths)| paths.clone())
        .collect::<Vec<_>>();
    let files = capture_snapshot(Path::new(&context.root), &paths)?;
    let scope = ScopeSet::new(&paths);
    let mut studio = laid_out(context, &studio.snapshot(None))?;
    studio.entries.retain(|path, _| scope.contains(path));
    let mut captured = super::super::sim::pulled_over(&files, &studio)?;
    // A capture leaves a folder that holds nothing where it stands.
    for (path, entry) in &files.entries {
        let empty = matches!(entry, SnapshotEntry::Directory)
            && !(files.entries.below(path))
                .any(|(_, entry)| !matches!(entry, SnapshotEntry::Directory));
        for above in path.ancestors().filter(|_| empty) {
            if files.entries.contains_key(above) {
                (captured.entries).or_insert(above.into(), SnapshotEntry::Directory);
            }
        }
    }
    let staged = (captured.entries.keys().chain(files.entries.keys()))
        .cloned()
        .collect();
    Ok((captured, staged))
}

thread_local! {
    /// The UniqueId of the instance that each id of a read of the day names.
    static READ_AS: std::cell::RefCell<Vec<(String, Option<Value>)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Gives the instances of a capture ids that no other read of Studio gave them.
fn renumber(captured: &mut ProjectSnapshot) -> Result<()> {
    let mut stores = Vec::new();
    for (path, entry) in &captured.entries {
        if crate::snapshot::export::is_store_path(path)
            && let SnapshotEntry::File(bytes) = entry
        {
            stores.push((path.clone(), decode_settings_bytecode(bytes)?));
        }
    }
    let rows = stores.iter().flat_map(|(_, store)| &store.instances);
    let own = |row: &SettingsBytecodeInstance| {
        let own = row.properties.get("UniqueId").cloned();
        (row.settings_id.clone(), own)
    };
    let (ids, own): (Vec<_>, Vec<_>) = rows.map(own).unzip();
    let first = 1000 + READ_AS.with_borrow(Vec::len);
    let anew = |id: &str| {
        let at = ids.iter().position(|known| known == id)?;
        Some(format!("debug:7_{}", first + at))
    };
    let named = ids
        .iter()
        .zip(own)
        .filter_map(|(id, own)| Some((anew(id)?, own)));
    READ_AS.with_borrow_mut(|read| read.extend(named.collect::<Vec<_>>()));
    for (path, mut store) in stores {
        for row in store
            .instances
            .iter_mut()
            .filter(|row| row.parent_index.is_some())
        {
            row.settings_id = anew(&row.settings_id).context("an id")?;
        }
        for row in &mut store.instances {
            for value in row.properties.values_mut() {
                if value["_type"] == "Ref"
                    && let Some(id) = value["settingsId"].as_str().and_then(anew)
                {
                    value["settingsId"] = json!(id);
                }
            }
        }
        let bytes = crate::settings::bytecode::encode_settings_bytecode(&store)?;
        captured.entries.insert(path, SnapshotEntry::file(bytes));
    }
    Ok(())
}

/// Studio changes to `now`.
fn note_studio(tracker: &Mutex<super::Tracker>, now: &Tree) {
    let mut tracker = tracker.lock_recover();
    if tracker.studio.last() != Some(now) {
        tracker.studio.push(now.clone());
    }
}

/// What Studio `moved` as it tells by instance: the stores and scripts of the
/// services whose script files stay the same ones, unless one moved as a whole.
/// The stores that pushes `sent` something of are read where Studio is back at
/// what it held before them too.
fn touched(
    (context, scopes): (&BoundContext, &BTreeMap<String, [PathBuf; 2]>),
    (files, studio): (&ProjectSnapshot, &Tree),
    (moved, sent): (&StudioMoved, &BTreeSet<&PathBuf>),
) -> Result<TouchedStores> {
    let studio = laid_out(context, &studio.snapshot(None))?;
    let mut taken = TouchedStores::none(BTreeSet::new());
    for service in moved.captured() {
        if matches!(moved.touched.get(&service), Some(None)) {
            taken.whole.insert(service);
            continue;
        }
        let scope = ScopeSet::new(&scopes[&service]);
        let [was, now] = [files, &studio].map(|side| {
            let mut side = side.clone();
            side.entries.retain(|path, _| scope.contains(path));
            side
        });
        let now = super::super::sim::pulled_over(&was, &now)?;
        if !was.entries.keys().eq(now.entries.keys()) {
            taken.whole.insert(service);
            continue;
        }
        for (path, now) in now.entries {
            let (SnapshotEntry::File(was), SnapshotEntry::File(now)) = (&was.entries[&path], now)
            else {
                continue;
            };
            if *was != now || sent.contains(&path) {
                let held = (crate::snapshot::export::is_store_path(&path))
                    .then(|| crate::settings::bytecode::decode_settings_bytecode(&now))
                    .transpose()?;
                let refers_out = (held.iter().flat_map(|held| &held.instances))
                    .any(super::super::structure_pull::refers_out);
                let restructured = held.filter(|_| {
                    !crate::settings::bytecode::blocks::same_structure_frame(was, &now)
                });
                taken.stores.push(TouchedStore {
                    service: service.clone(),
                    restructured,
                    refers_out,
                    path,
                    now: Some(now),
                });
            }
        }
    }
    Ok(taken)
}

/// Where a sourcemap has the instances below the one that stands at `place`.
fn places_below(node: &Value, place: &str) -> BTreeSet<String> {
    let mut places = BTreeSet::new();
    for child in node["children"].as_array().into_iter().flatten() {
        let place = format!("{place}/{}", child["name"].as_str().unwrap_or_default());
        places.append(&mut places_below(child, &place));
        places.insert(place);
    }
    places
}

/// Gives the siblings of a sourcemap an order that both sides share.
fn sort_by_name(node: &mut Value) {
    if let Some(children) = node.get_mut("children").and_then(Value::as_array_mut) {
        children.iter_mut().for_each(sort_by_name);
        children.sort_by_cached_key(|child| child["name"].to_string());
    }
}

/// Whether `left` has every service as `made` does or as Studio, which has its
/// instances at the places `there`, but for those whose store is in `wrote`.
fn is_of_either(left: &Value, made: &Value, there: &BTreeSet<String>, wrote: &Value) -> bool {
    let services = |map: &Value| map["children"].as_array().cloned().unwrap_or_default();
    let (left, made) = (services(left), services(made));
    let wrote = |name| {
        let store = json!(format!("instances/{name}.renium"));
        wrote.as_array().is_some_and(|wrote| wrote.contains(&store))
    };
    left.len() == made.len()
        && (left.iter().zip(&made)).all(|(left, made)| {
            let name = left["name"].as_str().unwrap_or_default();
            let within = format!("{name}/");
            let there = there.iter().filter(|place| place.starts_with(&within));
            left == made
                || left["name"] == made["name"]
                    && (wrote(name) || places_below(left, name).iter().eq(there))
        })
}

/// The place of an instance, and of each it is in, among its namesakes.
fn numbers_down_to(store: &SettingsBytecode, row: usize) -> Vec<u64> {
    let above = |row: &usize| store.instances[*row].parent_index;
    let numbers = std::iter::successors(Some(row), above).map(|row| {
        let of = |row: usize| {
            let instance = &store.instances[row];
            (instance.parent_index, &instance.name)
        };
        (0..=row).filter(|other| of(*other) == of(row)).count() as u64
    });
    let mut numbers = numbers.collect::<Vec<_>>();
    numbers.reverse();
    numbers
}

/// The names from the service of `document` down to the instance at `row`.
fn names_down_to(document: &SettingsBytecode, row: usize) -> Vec<String> {
    let above = |row: &usize| document.instances[*row].parent_index;
    let mut path = std::iter::successors(Some(row), above)
        .map(|row| document.instances[row].name.clone())
        .collect::<Vec<_>>();
    path.reverse();
    path
}

/// `project` where a reference to an instance no store holds names none, as
/// Studio has it once that is gone.
/// Takes those scripts out of the stores of `studio` that hold nothing but
/// their text, where the store of the `files` has no row for theirs: another
/// branch has none, and a pull leaves that so.
fn leave_rows_of_plain_scripts(
    files: &ProjectSnapshot,
    studio: &mut ProjectSnapshot,
) -> Result<()> {
    for (path, entry) in &mut studio.entries {
        let Some(held) = files.entries.get(path) else {
            continue;
        };
        if !crate::snapshot::export::is_store_path(path) || held == entry {
            continue;
        }
        let (held, mut store) = (
            settings_document(Some(held))?,
            settings_document(Some(entry))?,
        );
        let known = (0..held.instances.len()).map(|row| names_down_to(&held, row));
        let known = known.collect::<HashSet<_>>();
        let above = store.instances.iter().filter_map(|row| row.parent_index);
        let above = above.collect::<HashSet<_>>();
        let paths = source_paths_by_settings_index(&store, path)?;
        let plain = |row: &usize| {
            let instance = &store.instances[*row];
            let mut values = instance.properties.keys();
            !known.contains(&names_down_to(&store, *row))
                && !above.contains(row)
                && instance.attributes.is_empty()
                && values.all(|name| name == "UniqueId" || name == "Source")
                && (paths[*row].as_ref()).is_some_and(|path| files.entries.contains_key(path))
        };
        let plain = (0..store.instances.len()).filter(plain).collect::<Vec<_>>();
        if !plain.is_empty() {
            crate::settings::instance::remove_instances_at_indices(&mut store, &plain, true)?;
            *entry = SnapshotEntry::file(encode_settings_bytecode(&store)?);
        }
    }
    Ok(())
}

fn without_dangling_references(mut project: ProjectSnapshot) -> Result<ProjectSnapshot> {
    let mut stores = Vec::new();
    let mut held = HashSet::new();
    let mut paths = HashSet::new();
    for (path, entry) in &project.entries {
        if crate::snapshot::export::is_store_path(path) {
            let document = settings_document(Some(entry))?;
            held.extend(document.instances.iter().map(|row| row.settings_id.clone()));
            paths.extend((0..document.instances.len()).map(|row| names_down_to(&document, row)));
            stores.push((path.clone(), document));
        }
    }
    for (path, mut document) in stores {
        let mut dangling = false;
        for row in &mut document.instances {
            row.properties.retain(|_, value| {
                let id = value.get("settingsId").and_then(Value::as_str);
                let path = value.get("pathSegments").and_then(Value::as_array);
                let path = path.map(|path| path.iter().filter_map(text).map(str::to_string));
                let named = path.map(|path| paths.contains(&path.collect::<Vec<_>>()));
                let stays = match id {
                    Some(id) => held.contains(id) || named == Some(true),
                    None => named != Some(false),
                };
                dangling |= !stays;
                stays
            });
        }
        if dangling {
            let bytes = encode_settings_bytecode(&document)?;
            project.entries.insert(path, SnapshotEntry::file(bytes));
        }
    }
    Ok(project)
}

/// The id of an instance of `service` that another service holds too.
fn twin(id: &str, service: &str) -> String {
    format!("{id}~{service}")
}

/// The id the model gives the instance the files know as `id` in `service`.
fn held_in(studio: &Tree, service: &str, id: &str) -> Option<String> {
    if id == super::super::sim::SERVICE_ID {
        let mut services = (studio.nodes.iter()).filter(|(_, node)| node.parent.is_none());
        let found = services.find(|(_, node)| node.name == service);
        return found.map(|(id, _)| id.clone());
    }
    [id.to_string(), twin(id, service)]
        .into_iter()
        .find(|id| studio.nodes.contains_key(id) && studio.service_of(id) == Some(service))
}

/// `held_in` for an id of a read of Studio too, by which the plugin finds the
/// instance as long as the session lasts.
fn instance_of(studio: &Tree, service: &str, id: &str) -> Option<String> {
    held_in(studio, service, id).or_else(|| {
        READ_AS.with_borrow(|read| {
            let (_, own) = read.iter().find(|(named, _)| named == id)?;
            let is_it = |id: &&String| {
                Some(super::super::sim::unique_id(id)) == *own
                    && studio.service_of(id) == Some(service)
            };
            studio.nodes.keys().find(is_it).cloned()
        })
    })
}

/// The instance at `row` as a push describes it, with the reference into
/// another service that it `told`.
fn sent_node(document: &SettingsBytecode, row: usize, service: &str, told: Option<&Value>) -> Node {
    let instance = &document.instances[row];
    let shape = instance.properties.get("MeshData2").and_then(|shape| {
        let shape = crate::settings::held::resolve(shape);
        String::from_utf8(base64::decode(shape.get("base64")?.as_str()?).ok()?).ok()
    });
    let context = instance.properties.get("RunContext");
    let context = context.and_then(|value| value.get("name")?.as_str());
    let value = instance.properties.get("Value").and_then(|value| {
        let leads_out = |value: &&Value| {
            let path = value.get("pathSegments");
            path.is_some_and(|path| path[0].as_str() != Some(service))
        };
        let value = told.filter(leads_out).unwrap_or(value);
        let own = value.get("instanceIndex").and_then(Value::as_u64);
        let own = own.map(|row| document.instances[row as usize - 1].settings_id.as_str());
        let target = own.or_else(|| value.get("settingsId")?.as_str());
        let holder = value.get("pathSegments").and_then(|path| path[0].as_str());
        let target = target.map(|id| twin(id, holder.unwrap_or(service)));
        let names = value.get("pathSegments").and_then(Value::as_array);
        let path = names.map(|names| {
            let names = names.iter().filter_map(Value::as_str).enumerate();
            let number = |at: usize| value["pathOrdinals"][at].as_u64().unwrap_or(1);
            let steps = names.map(|(at, name)| format!("/{name}:{}", number(at)));
            steps.collect::<String>()
        });
        let session = value.get("debugId").and_then(Value::as_str);
        let session = session.map(|id| format!("|{id}"));
        let target = [target, path, session].into_iter().flatten();
        let target = target.collect::<String>();
        (text(value).map(str::to_string)).or(Some(target).filter(|target| !target.is_empty()))
    });
    Node {
        name: instance.name.clone(),
        class: instance.class_name.clone(),
        parent: None,
        value: shape.or(value).or(context.map(str::to_string)),
        attributes: (instance.attributes.iter())
            .map(|(key, value)| (key.clone(), text(value).unwrap_or("?").to_string()))
            .collect(),
        source: is_lua_source_class(&instance.class_name).then(String::new),
    }
}

/// The attribute for which Studio keeps another value than a push sends.
const LIMITED: &str = "Limited";

fn keep_limits(studio: &mut Tree) {
    let held = studio.nodes.values_mut();
    for value in held.filter_map(|node| node.attributes.get_mut(LIMITED)) {
        *value = "most".into();
    }
}

/// Clears the references of `studio` to instances it holds no more.
fn clear_dangling_references(studio: &mut Tree) {
    let held = studio.nodes.keys().cloned().collect::<HashSet<_>>();
    for node in studio
        .nodes
        .values_mut()
        .filter(|node| node.class == "ObjectValue")
    {
        node.value = node.value.take().filter(|target| held.contains(target));
    }
}

/// Writes the values that a push sends as patches, as the plugin does.
fn take_patches(studio: &mut Tree, patches: &[EditorBulkPropertyPatch]) -> Result<()> {
    for patch in patches {
        let service =
            |(_, node): &(&String, &Node)| node.parent.is_none() && node.name == patch.service;
        let service = studio.nodes.iter().find(service);
        let mut ids = vec![service.context("no such service")?.0.clone()];
        for row in &patch.nodes {
            let name = &patch.strings[row.name_idx as usize];
            let named = (studio.children(&ids[row.parent as usize]).into_iter())
                .filter(|id| studio.nodes[id].name == *name)
                .nth(row.ordinal as usize - 1);
            ids.push(named.with_context(|| format!("Studio has no {name}"))?);
        }
        for column in &patch.columns {
            let BulkPropertyValues::Indexed { palette, indices } = &column.values else {
                bail!("a patch of {}", column.property_name);
            };
            for (row, value) in column.rows.iter().zip(indices) {
                let value = &palette[*value as usize];
                let node = studio.nodes.get_mut(&ids[*row as usize]).unwrap();
                let name = column.property_name.clone();
                match column.kind {
                    BulkColumnKind::Property if name == "Value" => {
                        node.value = text(value).map(str::to_string);
                    }
                    BulkColumnKind::Property if name == "RunContext" => {
                        node.value = value["name"].as_str().map(str::to_string);
                    }
                    BulkColumnKind::Attribute => match text(value) {
                        Some(value) => drop(node.attributes.insert(name, value.into())),
                        None => drop(node.attributes.remove(&name)),
                    },
                    BulkColumnKind::AttributesReplace => {
                        node.attributes = (value.as_object().into_iter().flatten())
                            .map(|(key, value)| (key.clone(), text(value).unwrap_or("?").into()))
                            .collect();
                    }
                    kind => bail!("a patch of {name}, {kind:?}"),
                }
            }
        }
    }
    Ok(())
}

/// Leaves in Studio what it had `before` and `is_left` there, and nothing below
/// an instance that is gone.
fn leave_unnamed(studio: &mut Tree, before: &Tree, is_left: impl Fn(&String) -> bool) {
    for (id, node) in &before.nodes {
        let above = (node.parent.as_ref()).is_some_and(|above| before.nodes.contains_key(above));
        if above && is_left(id) && !studio.nodes.contains_key(id) {
            studio.nodes.insert(id.clone(), node.clone());
        }
    }
    let there = studio.nodes.keys().cloned().collect::<HashSet<_>>();
    let stands = |node: &Node| (node.parent.as_ref()).is_none_or(|above| there.contains(above));
    studio.nodes.retain(|_, node| stands(node));
}

/// Has the instance `held` go by `id`.
fn give_id(studio: &mut Tree, held: &str, id: &str) {
    studio.go_by(held, id);
    for node in studio.nodes.values_mut() {
        let refers = node.class == "ObjectValue";
        let value = node.value.as_mut().filter(|_| refers);
        for name in node.parent.as_mut().into_iter().chain(value) {
            if name == held {
                *name = id.to_string();
            }
        }
    }
}

/// The ids that the instances of a push have in Studio. One there can stand for
/// another one of the files than the one that has its id, which the push makes
/// then: it goes by the id of the files from here on.
fn with_their_ids(
    studio: &mut Tree,
    plan: &ReconcilePushPlan,
) -> HashMap<(String, String), String> {
    let mut identities = plan.previous_identities.clone();
    for ((service, id), there) in &mut identities {
        if id != there
            && plan.recreates(service, there)
            && !studio.nodes.contains_key(id)
            && let Some(held) = instance_of(studio, service, there)
        {
            give_id(studio, &held, id);
            there.clone_from(id);
        }
    }
    identities
}

/// Takes a push into Studio as the plugin does: the instances its plan names in
/// the stores it sends whole, and else those it creates, replaces and deletes,
/// and the sources. `not_taken` gets the references it lacks a target for, as
/// the plugin tells of them.
fn take_push(
    scopes: &BTreeMap<String, [PathBuf; 2]>,
    studio: &mut Tree,
    input: &mut MutationInput<'_>,
    not_taken: &mut Vec<Value>,
) -> Result<(ProjectSnapshot, HashSet<PathBuf>)> {
    take_patches(studio, &input.plan.bulk_property_patches)?;
    let stage = &input.args.project.project_root;
    let selects =
        !input.args.changed_paths.is_empty() || !input.args.target_settings_ids.is_empty();
    let mut changes = if selects {
        input.collected()?
    } else {
        Default::default()
    };
    let mut written = BTreeMap::new();
    for write in &changes.settings_writes {
        written.insert(
            write.path.clone(),
            decode_settings_bytecode(write.store_bytes()?)?,
        );
    }
    let sources = (changes.source_changes.iter())
        .filter_map(|change| {
            let at = (change.service.clone(), change.settings_id.clone()?);
            // Studio has one way to end a line.
            let source = change.source.as_ref()?.replace("\r\n", "\n");
            Some((at, (source, &change.path_segments)))
        })
        .collect::<HashMap<_, _>>();
    let references = (changes.property_changes.iter())
        .filter_map(|change| {
            let at = (change.service.clone(), change.settings_id.clone()?);
            Some((at, change.properties.get("Value")?.clone()))
        })
        .collect::<HashMap<_, _>>();
    let lost = (references.iter())
        .filter(|(_, value)| value["lost"] == true)
        .map(|((service, id), _)| twin(id, service))
        .collect::<HashSet<_>>();
    let mut writes = (changes.property_changes.iter())
        .filter_map(|change| {
            let value = change.properties.get("Value")?;
            let id = twin(change.settings_id.as_ref()?, &change.service);
            let leads_out = value["pathSegments"].is_array() && value["lost"] != true;
            let row = json!({
                "kind": "property", "service": change.service, "settingsId": change.settings_id,
                "pathSegments": change.path_segments, "pathOrdinals": change.path_ordinals,
                "className": change.class_name, "name": "Value", "value": value,
                "missing": true, "notKept": "Studio does not have it",
            });
            leads_out.then_some((id, row))
        })
        .collect::<HashMap<_, _>>();
    let deleted = (input.plan.instance_deletes.iter())
        .chain(&changes.instance_changes)
        .filter(|change| change.mode == "deleteInstances")
        .flat_map(|change| (change.instances.iter()).map(|row| (&change.service, row)))
        .collect::<Vec<_>>();
    let identities = with_their_ids(studio, input.plan);
    let before = studio.clone();
    let named = (input.plan.target_settings_ids.iter().cloned())
        .chain(
            (input.plan.property_removals.iter())
                .chain(&input.plan.extra_property_changes)
                .filter_map(|change| {
                    Some(format!(
                        "{}/{}",
                        change.service,
                        change.settings_id.as_ref()?
                    ))
                }),
        )
        .collect::<HashSet<_>>();
    let mut gone = HashSet::new();
    for (service, row) in deleted {
        let held = held_in(studio, service, &row.settings_id);
        let is_it = |id: &&String| {
            studio.name_path(id) == row.path_segments && studio.number_path(id) == row.path_ordinals
        };
        let there = || studio.nodes.keys().find(is_it).cloned();
        if let Some(id) = held.or_else(there) {
            for id in studio.subtree(&id) {
                studio.nodes.remove(&id);
                gone.insert(id);
            }
        }
    }
    let whole = |service: &str, store: &PathBuf| {
        input.plan.initial_native_services.contains(service)
            || input.plan.changed_paths.contains(store)
            || (changes.instance_changes.iter())
                .any(|change| change.service == service && change.mode == "reconcileService")
    };
    // Of a store that changed, Studio makes and takes away only what the push
    // names; of a service sent whole it keeps nothing else.
    let by_rows = |service: &str| {
        !input.plan.initial_native_services.contains(service)
            && !(changes.instance_changes.iter())
                .any(|change| change.service == service && change.mode == "reconcileService")
    };
    let made = (changes.instance_changes.iter())
        .filter(|change| change.mode != "deleteInstances")
        .flat_map(|change| {
            let rows = change.instances.iter().filter(|row| !row.anchor_only);
            rows.map(|row| (change.service.as_str(), row.settings_id.as_str()))
        })
        .collect::<HashSet<_>>();
    let replaced = |id: &String| {
        let service = before.service_of(id).unwrap_or_default();
        (scopes.get(service)).is_some_and(|[store, _]| whole(service, store))
    };
    studio.nodes.retain(|id, _| !replaced(id));
    let mut found_by_place = HashMap::new();
    let mut remade = HashSet::new();
    let mut order = Vec::new();
    for (service, [store, folder]) in scopes {
        let path = stage.join(store);
        let prepared = (input.prepared.get(service))
            .filter(|document| !crate::settings::equivalence::holds_unread_instances(document));
        let held = (input.virtual_files.as_ref()).and_then(|files| files.file_bytes(&path));
        let document = match (written.get(&path), prepared, held) {
            (Some(document), ..) => document.clone(),
            (_, Some(document), _) => (**document).clone(),
            (.., Some(bytes)) => decode_settings_bytecode(bytes)?,
            _ if path.is_file() => SettingsBytecode::read_file(&path)?,
            _ => continue,
        };
        let refused = (document.instances.iter())
            .find(|row| row.class_name != "Folder" && row.properties.contains_key(FOLDER_ONLY));
        if let Some(row) = refused {
            bail!("{FOLDER_ONLY} is not a property of {}", row.class_name);
        }
        let is_whole = whole(service, store);
        // The plugin finds one that moved by the id Studio has for it.
        let id_there = |id: &String| {
            let there = identities.get(&(service.clone(), id.clone()));
            there.unwrap_or(id).clone()
        };
        // It finds one by the place the push says it had before too.
        let was_at = |id: &String| {
            let was = (input.plan.previous_paths).get(&(service.clone(), id.clone()))?;
            instance_at(&before, &was.path_segments).filter(|id| !gone.contains(*id))
        };
        // What stood in one that is made anew went with the one before.
        let mut lost = HashSet::new();
        let mut place = |row: usize| {
            let instance = &document.instances[row];
            let id = &instance.settings_id;
            let is_made = input.plan.recreates(service, id);
            let went = instance_of(&before, service, id).filter(|id| gone.contains(id));
            let above = (instance.parent_index).is_some_and(|above| lost.contains(&above));
            let is_named = named.contains(&format!("{service}/{id}"));
            if let Some(went) = went.filter(|_| is_made || above && !is_named) {
                lost.insert(row);
                remade.insert(went);
                if !is_made {
                    return;
                }
            }
            let told = references.get(&(service.clone(), id.clone()));
            let mut node = sent_node(&document, row, service, told);
            node.parent = (instance.parent_index)
                .map(|parent| &document.instances[parent].settings_id)
                .map(|parent| {
                    instance_of(studio, service, &id_there(parent))
                        .or_else(|| instance_of(studio, service, parent))
                        .unwrap_or_else(|| parent.clone())
                });
            if node.source.is_some() {
                let path = names_down_to(&document, row);
                let held = instance_of(&before, service, id);
                let sent = sources.get(&(service.clone(), id.clone()));
                node.source = (sent.map(|(source, _)| source.clone()))
                    .or_else(|| lost.contains(&row).then(String::new))
                    .or_else(|| before.nodes.get(&held?)?.source.clone())
                    .or_else(|| before.nodes[instance_at(&before, &path)?].source.clone())
                    .or_else(|| before.nodes.get(id)?.source.clone())
                    .or(node.source);
            }
            let there = id_there(id);
            let known = instance_of(studio, service, &there).or_else(|| {
                instance_of(&before, service, &there).filter(|id| !studio.nodes.contains_key(id))
            });
            // One that the push makes anew under the id of another that it
            // leaves in Studio is not that one, which the plugin tells apart.
            let known = known.filter(|known| known == id || !input.plan.recreates(service, known));
            let is_other = |known: &&String| ![id, &twin(id, service)].contains(known);
            if let Some(known) = known.as_ref().filter(is_other) {
                found_by_place.insert(id.clone(), known.clone());
            }
            // The plugin knows an instance by its place too, unless the push
            // says that Studio has none there.
            let is_found = known.is_none() && is_whole && !input.plan.recreates(service, id);
            // Or below its parent, which the push may have given another name.
            let below = || {
                let above = &document.instances[instance.parent_index?].settings_id;
                let above = instance_of(&before, service, &id_there(above));
                let is_it = |node: &Node| node.parent == above && node.name == instance.name;
                let mut nodes = before.nodes.iter().filter(|(_, node)| is_it(node));
                nodes.next().map(|(id, _)| id)
            };
            let at = || instance_at(&before, &names_down_to(&document, row)).or_else(below);
            let there = (is_found.then(|| was_at(id).or_else(at)))
                .flatten()
                .filter(|at| before.nodes[*at].class == instance.class_name)
                .filter(|at| document.instances.iter().all(|row| row.settings_id != **at));
            // What a push makes has the UniqueId of no row that moved here.
            let id = known.unwrap_or_else(|| {
                let own = super::super::sim::unique_id(id);
                let taken = studio.nodes.contains_key(id)
                    || (document.instances.iter().enumerate()).any(|(at, other)| {
                        at != row && other.properties.get("UniqueId") == Some(&own)
                    });
                (if taken { twin(id, service) } else { id.clone() }).to_string()
            });
            if let Some(there) = there {
                found_by_place.insert(there.clone(), id.clone());
            }
            let is_named = !is_whole
                || input.plan.initial_native_services.contains(service)
                || named.contains(&format!("{service}/{}", instance.settings_id));
            if let Some(held) = before.nodes.get(&id).filter(|_| !is_named) {
                node.value.clone_from(&held.value);
                node.attributes.clone_from(&held.attributes);
            }
            order.push(id.clone());
            studio.nodes.insert(id, node);
        };
        if is_whole {
            let mut left_out = HashSet::new();
            for (row, instance) in document.instances.iter().enumerate() {
                let is_known = || {
                    instance_of(&before, service, &id_there(&instance.settings_id)).is_some()
                        || instance_at(&before, &names_down_to(&document, row)).is_some()
                        || was_at(&instance.settings_id).is_some()
                };
                let above = (instance.parent_index).is_some_and(|above| left_out.contains(&above));
                let is_named = made.contains(&(service.as_str(), instance.settings_id.as_str()))
                    || sources.contains_key(&(service.clone(), instance.settings_id.clone()));
                if by_rows(service) && !is_named && (above || !is_known()) {
                    left_out.insert(row);
                    continue;
                }
                place(row);
            }
            continue;
        }
        let within = ScopeSet::new([folder]);
        if !(input.plan.changed_paths.iter()).any(|path| within.contains(path)) {
            continue;
        }
        let rows = (document.instances.iter().enumerate())
            .map(|(row, instance)| (&instance.settings_id, row))
            .collect::<HashMap<_, _>>();
        for change in (changes.instance_changes.iter()).filter(|change| change.service == *service)
        {
            for instance in &change.instances {
                let held = instance_of(&before, service, &instance.settings_id).is_some();
                let is_made = input.plan.recreates(service, &instance.settings_id);
                if let Some(row) = rows.get(&instance.settings_id)
                    && (!held || is_made || change.mode == "replaceInstances")
                {
                    place(*row);
                }
            }
        }
    }
    leave_unnamed(studio, &before, |id| {
        replaced(id)
            && by_rows(before.service_of(id).unwrap_or_default())
            && !gone.contains(id)
            && !found_by_place.contains_key(id)
    });
    studio.note_came(&before, order.iter());
    // What leads to one that was destroyed does not find the one made for it.
    for (id, node) in studio.nodes.clone() {
        let service = studio.service_of(&id).unwrap_or_default();
        let id_there = id.split('~').next().unwrap_or(&id);
        let is_named = named.contains(&format!("{service}/{id_there}"));
        if node.class == "ObjectValue"
            && !is_named
            && (node.value.as_ref()).is_some_and(|target| remade.contains(target))
        {
            studio.nodes.get_mut(&id).unwrap().value = None;
        }
    }
    let placed = studio.clone();
    for (at, node) in &mut studio.nodes {
        let Some(value) = node.value.as_mut() else {
            continue;
        };
        let (value_of, session) = value.split_once('|').unwrap_or((value, ""));
        let (id, path) = value_of.split_once('/').unwrap_or((value_of, ""));
        let own = id.split('~').next().unwrap_or(id);
        let known = [id, own]
            .into_iter()
            .find(|id| placed.nodes.contains_key(*id));
        let (path, numbers): (Vec<_>, Vec<_>) = (path.split('/'))
            .map(|step| step.split_once(':').unwrap_or((step, "1")))
            .map(|(name, number)| (name.to_string(), number.parse().unwrap_or(1)))
            .unzip();
        let there = || {
            let is_it =
                |id: &&String| placed.name_path(id) == path && placed.number_path(id) == numbers;
            placed.nodes.keys().find(is_it).map(String::as_str)
        };
        let session = session.strip_suffix(placed.session.as_str());
        let own = if own.is_empty() {
            session.unwrap_or_default()
        } else {
            own
        };
        // The plugin tells instances of one name apart by the session's id.
        let named = session.filter(|id| {
            let node = placed.nodes.get(*id);
            node.is_some_and(|node| names_above(&placed, node) == path)
        });
        let target = known.or(named).or_else(there).unwrap_or(own);
        // One that the push sent names the service its target stands in.
        let sent = id.split_once('~').filter(|_| known != Some(id));
        let stands = sent.is_some_and(|(_, service)| placed.service_of(target) == Some(service))
            || value_of.starts_with('/') && there() == Some(target);
        let target =
            (found_by_place.get(target).filter(|_| !stands)).map_or(target, String::as_str);
        // The plugin leaves a reference as it is where its new target is missing,
        // unless the files lack it too.
        let held = before.nodes.get(at).and_then(|node| node.value.as_deref());
        let lacks_target = node.class == "ObjectValue" && !placed.nodes.contains_key(target);
        let own = at.split('~').next().unwrap_or(at);
        let own = twin(own, placed.service_of(at).unwrap_or_default());
        let held = held.filter(|_| lacks_target && !lost.contains(&own));
        if let Some(mut row) = writes.remove(&own).filter(|_| lacks_target) {
            if held.is_some_and(|held| placed.nodes.contains_key(held)) {
                row["stays"] = true.into();
            }
            not_taken.push(row);
        }
        *value = held.unwrap_or(target).to_string();
    }
    for ((service, id), (source, path)) in sources {
        let held = held_in(studio, &service, &id);
        let held = held.or_else(|| instance_at(studio, path).cloned());
        if let Some(node) = held.and_then(|id| studio.nodes.get_mut(&id)) {
            node.source = Some(source);
        }
    }
    clear_dangling_references(studio);
    keep_limits(studio);
    input.written(&mut changes)
}

impl<'a> Day<'a> {
    fn begin(fixture: &'a Fixture, seed: u64) -> Result<Self> {
        let context = &fixture.context;
        let mut rng = Rng(seed);
        let mut counter = 0;
        let mut tree = first_tree(&mut rng, &mut counter);
        add_second_service(&mut tree, &mut rng, &mut counter);
        tree.session = "#0".into();
        for node in tree.nodes.values_mut().filter(|node| node.source.is_some()) {
            node.source = Some(long_source(&mut counter));
        }
        let paths = project_comparison_stage(context, &sync_services())?
            .publish_paths()
            .to_vec();
        let place = day_place(context)?;
        let identity = PairIdentity {
            local_file: Some(canonical_string(&place)?),
            ..PairIdentity::from_context(context, fixture.bridge.as_ref().unwrap())?
        };
        write_record(context, &identity.pair_key(), &no_record(&identity))?;
        let mut day = Self {
            context,
            bridge: fixture.bridge.as_ref().unwrap(),
            root: PathBuf::from(&context.root),
            coordinator: Coordinator::default(),
            scopes: Rc::new(service_scopes(context)?),
            paths,
            studio: Rc::new(RefCell::new(tree.clone())),
            saved: tree,
            saved_dropped: BTreeSet::new(),
            saved_own: BTreeSet::new(),
            saved_alone: BTreeSet::new(),
            away: BTreeMap::new(),
            outdated: Vec::new(),
            identity,
            place,
            clock: 1_000,
            rng,
            counter,
            synced: BTreeSet::new(),
            dropped: Default::default(),
            leaving: BTreeSet::new(),
            cleared: HashSet::new(),
            copied: BTreeSet::new(),
            revived: BTreeSet::new(),
            taken_out: BTreeSet::new(),
            moved: Vec::new(),
            deleted: Vec::new(),
            sent: Rc::default(),
            tracker: fixture.tracker.clone(),
            copies: false,
            switches: false,
            branches: Vec::new(),
        };
        day.bridge.remember_team_create("push-fixture", false);
        fs::remove_file(day.root.join("instances/ReplicatedStorage.renium"))?;
        day.save()?;
        day.open()?;
        Ok(day)
    }

    fn save(&mut self) -> Result<()> {
        self.clock += 100;
        let mut place = place_bytes(&self.studio.borrow())?;
        place.extend(self.clock.to_string().into_bytes());
        fs::write(&self.place, place)?;
        fs::OpenOptions::new()
            .append(true)
            .open(&self.place)?
            .set_modified(UNIX_EPOCH + Duration::from_secs(self.clock))?;
        self.saved = self.studio.borrow().clone();
        self.taken_out.clear();
        self.saved_dropped.clone_from(&self.dropped[1]);
        self.saved_alone = (studio_marks(&self.saved).into_keys())
            .filter(|mark| !self.synced.contains(mark))
            .collect();
        self.saved_own = (self.saved_alone.difference(&self.dropped[0]))
            .cloned()
            .collect();
        Ok(())
    }

    fn open(&mut self) -> Result<()> {
        self.clock += 100;
        let studio = OpenStudio {
            runtime_id: self.clock.to_string(),
            pid: 7,
            started: self.clock,
        };
        // The first request to a Studio that opened has no project selected yet.
        let (context, identity) = (self.context, &self.identity);
        let follow = || follow_studio(context, identity, Some(studio)).map(drop);
        std::thread::scope(|scope| scope.spawn(follow).join().expect("it panicked"))
    }

    /// Studio opens its place again: what came after the save is gone there,
    /// and what the files have of it is to be sent again.
    fn reopen(&mut self) -> Result<()> {
        let [mut files, before] = self.marks()?;
        *self.studio.borrow_mut() = self.saved.clone();
        self.studio.borrow_mut().session = format!("#{}", self.clock);
        self.bridge.verified_full_pushes.lock_recover().clear();
        let after = studio_marks(&self.studio.borrow());
        // Studio gave these to the files without them, and does so again.
        let away = self.away_marks(true)?;
        let given = (away.keys()).filter(|mark| {
            after.contains_key(*mark) && !before.contains_key(*mark) && !files.contains_key(*mark)
        });
        let given = given.cloned().collect::<Vec<_>>();
        files.extend(away);
        let [gone, back] = [(&before, &after), (&after, &before)].map(|(had, has)| {
            let marks = had.keys().filter(|mark| !has.contains_key(*mark));
            let marks = marks.filter(|mark| !files.contains_key(*mark));
            marks.cloned().collect::<Vec<_>>()
        });
        let dropped = &self.saved_dropped;
        self.dropped[1].retain(|mark| !files.contains_key(mark) || dropped.contains(mark));
        self.dropped[1].extend(gone);
        let dropped = dropped.iter().filter(|mark| !after.contains_key(*mark));
        self.dropped[1].extend(dropped.cloned());
        self.dropped[0].extend(back.into_iter().chain(given));
        for dropped in &mut self.dropped {
            dropped.retain(|mark| !self.saved_own.contains(mark) || !after.contains_key(mark));
        }
        self.synced
            .retain(|mark| after.contains_key(mark) && files.contains_key(mark));
        // The sync that place goes back to knows nothing of these, and what
        // stands above a script of the files is theirs again.
        self.revived.extend(self.saved_alone.iter().cloned());
        self.revived.append(&mut self.taken_out);
        for script in self.scripts()? {
            let place = names_of(script.strip_prefix("src")?);
            let studio = self.studio.borrow();
            let above = (2..=place.len()).filter_map(|end| instance_at(&studio, &place[..end]));
            for node in above.map(|id| &studio.nodes[id]) {
                self.revived.extend(node.attributes.values().cloned());
                let value = node.value.as_ref().filter(|_| node.class == "StringValue");
                self.revived.extend(value.cloned());
            }
        }
        self.open()
    }

    /// Git takes the store of `service` away, or brings it back.
    fn take_store(&mut self, service: &str) -> Result<String> {
        let store = self.root.join(&self.scopes[service][0]);
        if let Some(away) = self.away.remove(service) {
            if !store.is_file() {
                fs::write(&store, &away.store)?;
                self.note_outdated(&decode_settings_bytecode(&away.store)?)?;
                for script in away.above {
                    let script = self.root.join(script);
                    let plain = script_file_form(&script, false).context("a script above")?;
                    fs::create_dir_all(script.parent().context("a script has a folder")?)?;
                    fs::rename(plain, script)?;
                }
                for (script, text) in away.scripts {
                    crate::system::files::atomic_write_file(
                        &self.root.join(script),
                        text.as_bytes(),
                    )?;
                }
                self.leave_fileless()?;
                let back = self.file_marks(None)?;
                let leaving = &self.leaving;
                self.dropped[0].retain(|mark| !back.contains_key(mark) || leaving.contains(mark));
                let twice = self.held_twice(service)?;
                self.dropped[1].retain(|mark| !twice.contains_key(mark));
            }
            return Ok(format!("Git: {service} is back"));
        }
        if store.is_file() {
            let mut away = Away {
                store: fs::read(&store)?,
                scripts: PathMap::new(),
                above: Vec::new(),
            };
            fs::remove_file(&store)?;
            let folder = self.scopes[service][1].clone();
            match self.rng.below(4) {
                0 | 2 => self.take_scripts_below(&folder, &mut away)?,
                3 => self.take_scripts(&folder, &mut away)?,
                _ => {}
            }
            self.away.insert(service.to_string(), away);
        }
        Ok(format!("Git: {service} is away"))
    }

    /// Git takes the files as they are for one of its states, or has them as
    /// another of these is.
    fn switch_branch(&mut self) -> Result<String> {
        if !self.away.is_empty() || !self.moved.is_empty() || !self.leaving.is_empty() {
            return Ok("Git: nothing to switch".into());
        }
        let (now, before) = (self.files()?, self.file_marks(None)?);
        self.branches.push(now.clone());
        let to = self.rng.below(self.branches.len());
        let there = self.branches[to].clone();
        let paths = now.entries.keys().chain(there.entries.keys());
        apply_snapshot_paths(&self.root, &paths.cloned().collect(), &there)?;
        for [_, folder] in self.scopes.values() {
            remove_empty_below(&self.root.join(folder))?;
        }
        let after = self.file_marks(None)?;
        let known = before.keys().chain(&self.synced);
        let gone = known.filter(|mark| !after.contains_key(*mark));
        self.dropped[0].extend(gone.cloned());
        for mark in after.keys().filter(|mark| !before.contains_key(*mark)) {
            self.dropped[0].remove(mark);
            self.synced.remove(mark);
            self.revived.insert(mark.clone());
        }
        // A script whose file stays gets its row back where the store there is
        // of before it, with the values of the last sync.
        for [store, _] in self.scopes.values() {
            let paths = |side: &ProjectSnapshot| {
                super::super::merge::script_paths_by_settings_id(&side.entries, store)
            };
            let named = paths(&there)?.into_values().collect::<HashSet<_>>();
            let stays = |path: &PathBuf| there.entries.contains_key(path) && !named.contains(path);
            let held = paths(&now)?.into_iter().filter(|(_, path)| {
                stays(path) || other_file_form(path).is_some_and(|other| stays(&other))
            });
            let held = held.map(|(id, _)| id).collect::<HashSet<_>>();
            let rows = settings_document(now.entries.get(store))?.instances;
            for row in rows.iter().filter(|row| held.contains(&row.settings_id)) {
                for mark in row.attributes.values().filter_map(text) {
                    self.dropped[0].remove(mark);
                    self.revived.insert(mark.to_string());
                }
            }
        }
        self.leave_fileless()?;
        Ok(format!(
            "Git: {} is switched to {to}",
            self.branches.len() - 1
        ))
    }

    fn note_outdated(&mut self, back: &SettingsBytecode) -> Result<()> {
        let mut places = HashSet::new();
        for [store, _] in self.scopes.values() {
            if self.root.join(store).is_file() {
                let store = SettingsBytecode::read_file(&self.root.join(store))?;
                places.extend((0..store.instances.len()).map(|row| names_down_to(&store, row)));
            }
        }
        for row in &back.instances {
            let Some(value) = row.properties.get("Value") else {
                continue;
            };
            let path = value.get("pathSegments").and_then(Value::as_array);
            let path = path.map(|path| path.iter().filter_map(text).map(str::to_string));
            if path.is_some_and(|path| !places.contains(&path.collect::<Vec<_>>())) {
                (self.outdated).push((row.settings_id.clone(), value.clone()));
            }
        }
        Ok(())
    }

    /// Lets the values that a push named as not kept stand as the files' in
    /// `studio`, as the next pull has them.
    fn stand_in(&self, files: &ProjectSnapshot, studio: &mut ProjectSnapshot) -> Result<()> {
        let key = self.identity.pair_key();
        let mut known = KnownUnkept::read(unkept_path(&self.root, &key))?;
        for (path, held) in &mut studio.entries {
            if let (Some(SnapshotEntry::File(wanted)), SnapshotEntry::File(bytes)) =
                (files.entries.get(path), &*held)
                && let Some(given) =
                    known.stand_in(path, || Ok(wanted.to_vec()), || Ok(bytes.to_vec()))?
            {
                *held = SnapshotEntry::file(given);
            }
        }
        Ok(())
    }

    /// Why the next pull or push of everything would still change something.
    fn unsettled(&self) -> Result<Option<String>> {
        let mut studio = laid_out(self.context, &self.studio.borrow().snapshot(None))?;
        let files = self.found_by_session(&studio)?;
        self.stand_in(&files, &mut studio)?;
        if self.switches {
            leave_rows_of_plain_scripts(&files, &mut studio)?;
        }
        // One that Studio did not take for want of its target stands in there.
        let mut files = without_dangling_references(files)?;
        studio = without_dangling_references(studio)?;
        if self.switches {
            // Another branch has them of another session of Studio.
            without_session_ids(&mut files)?;
            without_session_ids(&mut studio)?;
        }
        super::super::sim::unsettled(&files, &studio)
    }

    /// The files with Studio's places in those references, which only the
    /// session finds and the next pull writes.
    fn found_by_session(&self, studio: &ProjectSnapshot) -> Result<ProjectSnapshot> {
        let mut files = self.files()?;
        for (path, entry) in &mut files.entries {
            if !crate::snapshot::export::is_store_path(path) || self.outdated.is_empty() {
                continue;
            }
            let there = studio.entries.get(path);
            let there = there
                .map(|there| settings_document(Some(there)))
                .transpose()?;
            let mut document = settings_document(Some(entry))?;
            let mut found = false;
            for row in &mut document.instances {
                let there = there.iter().flat_map(|there| &there.instances);
                let mut there = there.filter(|other| other.settings_id == row.settings_id);
                let there = there.find_map(|other| other.properties.get("Value"));
                let Some((value, there)) = row.properties.get_mut("Value").zip(there) else {
                    continue;
                };
                let outdated = (self.outdated.iter())
                    .any(|(holder, held)| *holder == row.settings_id && held == value);
                // An earlier session gave the same instance another number,
                // and a push that followed a move its id in the files.
                let [held, stands] = [&*value, there].map(|side| {
                    let id = side.get("debugId").or_else(|| side.get("settingsId"));
                    let id = id.and_then(Value::as_str);
                    id.and_then(|id| id.split('#').next())
                });
                if outdated && held == stands {
                    value.clone_from(there);
                    found = true;
                }
            }
            if found {
                *entry = SnapshotEntry::file(encode_settings_bytecode(&document)?);
            }
        }
        Ok(files)
    }

    /// The next command takes the scripts whose files Git took out of the
    /// stores.
    fn leave_fileless(&mut self) -> Result<()> {
        self.leaving.extend(self.fileless_marks()?);
        self.dropped[0].extend(self.leaving.iter().cloned());
        Ok(())
    }

    fn take_scripts_below(&self, folder: &Path, away: &mut Away) -> Result<()> {
        let mut scripts = self.scripts()?;
        scripts.retain(|script| script.starts_with(folder));
        let above = scripts.iter().filter_map(|script| {
            let plain = script_file_form(&self.root.join(script), false)?;
            (!plain.exists()).then(|| (script.clone(), plain))
        });
        let mut above = above.collect::<Vec<_>>();
        above.sort_by_key(|(script, _)| script.components().count());
        for (script, plain) in above {
            let folder = script.parent().context("a script has a folder")?;
            if away
                .above
                .iter()
                .filter_map(|above| above.parent())
                .any(|above| folder.starts_with(above))
            {
                continue;
            }
            for below in scripts
                .iter()
                .filter(|below| below.starts_with(folder) && **below != script)
            {
                let text = fs::read_to_string(self.root.join(below))?;
                away.scripts.insert(below.clone(), text);
            }
            fs::rename(self.root.join(&script), plain)?;
            fs::remove_dir_all(self.root.join(folder))?;
            away.above.push(script);
        }
        Ok(())
    }

    /// Git takes all scripts of the service too, or those it does not hold, and
    /// leaves no folder empty.
    fn take_scripts(&mut self, folder: &Path, away: &mut Away) -> Result<()> {
        let all = self.rng.below(2) == 0;
        for script in self.scripts()? {
            if script.starts_with(folder)
                && (all || !script.ends_with("init.luau") && self.rng.below(2) == 0)
            {
                let file = self.root.join(&script);
                away.scripts.insert(script, fs::read_to_string(&file)?);
                fs::remove_file(file)?;
            }
        }
        for folder in self.folders(folder).iter().rev() {
            let _ = fs::remove_dir(self.root.join(folder));
        }
        Ok(())
    }

    /// The scripts that a store a command wrote again has and none of the files,
    /// though no edit dropped them.
    fn left_away(&self, files: &Marks) -> Result<Vec<String>> {
        let mut left = Vec::new();
        for [store, _] in self.away.keys().map(|service| &self.scopes[service]) {
            if !self.root.join(store).is_file() {
                continue;
            }
            let document = SettingsBytecode::read_file(&self.root.join(store))?;
            for row in self.fileless(&document, store)? {
                let id = &document.instances[row].settings_id;
                let studio = self.studio.borrow();
                let source = studio.nodes.get(id).and_then(|node| node.source.as_deref());
                let mut marks = Marks::new();
                count_lines(&mut marks, source.unwrap_or_default());
                let dropped = |mark: &String| self.dropped[0].contains(mark);
                if !marks.keys().any(|mark| files.contains_key(mark)) && !marks.keys().all(dropped)
                {
                    left.push(format!("{id} stayed away though its store is back"));
                }
            }
        }
        Ok(left)
    }

    fn fresh(&mut self) -> u64 {
        self.counter += 1;
        self.counter
    }

    fn arm(&self) {
        let unsaved = *self.studio.borrow() != self.saved;
        self.tracker.lock_recover().changed_at = Some(unsaved.into());
        note_studio(&self.tracker, &self.studio.borrow());
        let (held, by_service, context) = (
            self.studio.clone(),
            self.scopes.clone(),
            self.context.clone(),
        );
        let in_parts = !self.counter.is_multiple_of(3);
        super::TOUCHED.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |files, moved, sent| match in_parts {
                true => touched(
                    (&context, &by_service),
                    (files, &held.borrow()),
                    (moved, sent),
                ),
                false => Ok(TouchedStores::none(moved.captured())),
            }));
        });
        let (scopes, studio) = (self.scopes.clone(), self.studio.clone());
        let renumbers = self.tracker.lock_recover().renumbers;
        CAPTURES.with(|slot| {
            let mut captures = slot.borrow_mut();
            captures.clear();
            for _ in 0..12 {
                let (scopes, studio, context) =
                    (scopes.clone(), studio.clone(), self.context.clone());
                captures.push_back(Box::new(move |_| {
                    let (services, stage) = last_requested();
                    let (mut captured, staged) =
                        captured(&context, &scopes, &studio.borrow(), &services)?;
                    if renumbers {
                        renumber(&mut captured)?;
                    }
                    apply_snapshot_paths(&stage, &staged, &captured)?;
                    Ok(captured)
                }));
            }
        });
        let (held, by_service, context) = (studio.clone(), scopes.clone(), self.context.clone());
        crate::snapshot::export::STUDIO_EXPORT.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |services, stage| {
                let (captured, staged) = captured(&context, &by_service, &held.borrow(), services)?;
                EXPORTS.with(|exports| exports.set(exports.get() + 1));
                apply_snapshot_paths(&stage.import_project_root, &staged, &captured)
            }));
        });
        let held = studio.clone();
        crate::editor::sync::LIVE_TEXTS.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |scripts| {
                let held = held.borrow();
                let at = |path: &[String]| held.nodes[instance_at(&held, path)?].source.clone();
                (scripts.iter())
                    .map(|(_, path)| at(&path.path_segments))
                    .collect()
            }));
        });
        self.sent.set(false);
        IMPORTED.set(None);
        let (sent, tracker) = (self.sent.clone(), self.tracker.clone());
        let proved = !self.counter.is_multiple_of(4);
        let receipts = self.counter.is_multiple_of(2);
        let releases = !self.counter.is_multiple_of(3);
        MUTATION.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |_, mut input| {
                sent.set(true);
                {
                    let mut tracker = tracker.lock_recover();
                    if tracker.proves {
                        tracker.retired = tracker.studio.len();
                    }
                }
                let imports = !input.plan.initial_native_services.is_empty();
                IMPORTED.set(imports.then(capture_requests));
                let stores = scopes.values().map(|[store, _]| store.clone());
                let staged = &input.args.project.project_root;
                STAGED.set(capture_snapshot(staged, &stores.collect::<Vec<_>>())?);
                let mut not_taken = Vec::new();
                let mut there = studio.borrow_mut();
                let (generated, read) = take_push(&scopes, &mut there, &mut input, &mut not_taken)?;
                drop(there);
                note_studio(&tracker, &studio.borrow());
                {
                    let mut tracker = tracker.lock_recover();
                    if tracker.proves && tracker.retired == tracker.studio.len() {
                        tracker.studio.push(studio.borrow().clone());
                    }
                }
                let mut summary = summary(false);
                let took_all = not_taken.is_empty();
                let ends = releases && took_all;
                summary.insert("protectedWrites".into(), not_taken.into());
                crate::editor::sync::take_unretained_writes(&mut summary, true)?;
                summary.remove("protectedWrites");
                let proves = {
                    let tracker = tracker.lock_recover();
                    tracker.proves || proved && tracker.switches == [false; 2]
                };
                if proves {
                    let version = tracker.lock_recover().studio.len();
                    summary.insert("verifiedPushProof".into(), json!({"version": version}));
                }
                let release = input.args.inline_release_tracking.as_ref();
                if let Some(mut release) = release.filter(|_| ends).cloned() {
                    let proof = summary.get("verifiedPushProof").cloned();
                    release["retainPushProof"] = proof.unwrap_or_default();
                    let told = tracker_reply(&tracker.lock_recover(), &release, "push-fixture");
                    summary.insert("_inlineReleaseResult".into(), told);
                }
                if receipts && took_all {
                    let studio = studio.borrow();
                    let limited = (studio.nodes.iter())
                        .filter(|(_, node)| node.attributes.contains_key(LIMITED))
                        .filter_map(|(id, _)| studio.service_of(id))
                        .collect::<HashSet<_>>();
                    let services = scopes.keys().map(String::as_str);
                    let services = services.filter(|service| !limited.contains(service));
                    let services = services.collect::<Vec<_>>();
                    summary.insert("fieldVerifiedServices".into(), json!(services));
                }
                Ok(StagedPushResult {
                    generated,
                    read,
                    summary,
                })
            }));
        });
    }

    fn dump(&self) -> Result<String> {
        use std::fmt::Write;
        let mut out = String::new();
        for script in self.scripts()? {
            let text = fs::read_to_string(self.root.join(&script))?
                .replace("-- ", "")
                .replace('\n', " ");
            writeln!(out, "    F {} {text}", script.display())?;
        }
        for [store, _] in self.scopes.values() {
            if !self.root.join(store).is_file() {
                writeln!(out, "    no {}", store.display())?;
                continue;
            }
            let document = SettingsBytecode::read_file(&self.root.join(store))?;
            for row in 0..document.instances.len() {
                let i = &document.instances[row];
                writeln!(
                    out,
                    "    R {} {} {:?} {:?}",
                    i.settings_id,
                    names_down_to(&document, row).join("/"),
                    i.properties.get("Value"),
                    i.attributes
                )?;
            }
        }
        let studio = self.studio.borrow();
        for (id, node) in &studio.nodes {
            writeln!(
                out,
                "    S {id} {} in {:?} {:?} {:?} {:?}",
                node.name,
                node.parent,
                node.value,
                node.attributes,
                node.source
                    .as_deref()
                    .map(|s| s.replace("-- ", "").replace('\n', " "))
            )?;
        }
        Ok(out)
    }

    fn files(&self) -> Result<ProjectSnapshot> {
        capture_snapshot(&self.root, &self.paths)
    }

    fn scripts(&self) -> Result<Vec<PathBuf>> {
        Ok((self.files()?.entries.into_iter())
            .filter(|(path, entry)| matches!(entry, SnapshotEntry::File(_)) && is_source_path(path))
            .map(|(path, _)| path)
            .collect())
    }

    /// Which of the stores of its services are there.
    fn stores(&self) -> Result<BTreeSet<PathBuf>> {
        let mut found = BTreeSet::new();
        for folder in (self.scopes.values()).filter_map(|[store, _]| store.parent()) {
            if found.contains(folder) {
                continue;
            }
            found.insert(folder.to_path_buf());
            let Ok(entries) = fs::read_dir(self.root.join(folder)) else {
                continue;
            };
            for entry in entries {
                found.insert(folder.join(entry?.file_name()));
            }
        }
        Ok(found)
    }

    fn file_marks(&self, one: Option<&str>) -> Result<Marks> {
        let there = self.stores()?;
        let mut marks = Marks::new();
        let mut names = BTreeSet::new();
        let scopes = self.scopes.iter();
        let scopes = scopes.filter(|(service, _)| one.is_none_or(|one| one == *service));
        for [store, folder] in scopes.map(|(_, scope)| scope) {
            if there.contains(store) {
                let document = SettingsBytecode::read_file(&self.root.join(store))?;
                for instance in document
                    .instances
                    .iter()
                    .filter(|row| row.parent_index.is_some())
                {
                    names.insert(instance.name.clone());
                    if instance.class_name == "StringValue" {
                        let value = instance.properties.get("Value").and_then(text);
                        count(&mut marks, value.unwrap_or_default());
                    }
                    for value in instance.attributes.values() {
                        count(&mut marks, text(value).unwrap_or("?"));
                    }
                }
            }
            for file in self
                .scripts()?
                .iter()
                .filter(|file| file.starts_with(folder))
            {
                names.extend(names_of(file.strip_prefix(folder)?));
                count_lines(&mut marks, &fs::read_to_string(self.root.join(file))?);
            }
        }
        for name in names {
            count(&mut marks, name);
        }
        Ok(marks)
    }

    /// What the rows hold that a script of the files stands below.
    fn marks_above_scripts(&self) -> Result<BTreeSet<String>> {
        let mut marks = Marks::new();
        let scripts = self.scripts()?;
        for (service, [store, folder]) in self.scopes.iter() {
            if !self.root.join(store).is_file() {
                continue;
            }
            let document = SettingsBytecode::read_file(&self.root.join(store))?;
            let mut above = HashSet::new();
            for file in scripts.iter().filter(|file| file.starts_with(folder)) {
                let names = names_of(file.strip_prefix(folder)?);
                above.extend((1..names.len()).map(|end| {
                    let names = names[..end].iter().map(String::as_str);
                    std::iter::once(&**service)
                        .chain(names)
                        .collect::<Vec<_>>()
                        .join("/")
                }));
            }
            for row in 0..document.instances.len() {
                let place =
                    std::iter::successors(Some(row), |row| document.instances[*row].parent_index);
                let mut place =
                    (place.map(|row| &*document.instances[row].name)).collect::<Vec<_>>();
                place.reverse();
                if above.contains(&place.join("/")) {
                    count_row(&mut marks, &document.instances[row]);
                }
            }
        }
        Ok(marks.into_keys().collect())
    }

    /// Where a command wrote a store again that Git took away, the files lost
    /// what that alone held and Studio has not: such as what moved into it is
    /// still where it stood there.
    fn note_written_again(&mut self, answer: &Answer) -> Result<()> {
        let (held, rows) = (self.away_marks(true)?, self.away_marks(false)?);
        let (root, scopes) = (self.root.clone(), self.scopes.clone());
        (self.away).retain(|service, _| !root.join(&scopes[service][0]).is_file());
        let ([files, studio], away) = (self.marks()?, self.away_marks(true)?);
        let lost = (held.into_keys())
            .filter(|mark| !files.contains_key(mark) && !away.contains_key(mark))
            .filter(|mark| !self.copied.contains(mark))
            .collect::<BTreeSet<_>>();
        // What Studio has under that name may be one that the files renamed.
        let mut renamed = HashSet::new();
        for store in scopes.values().map(|[store, _]| root.join(store)) {
            if store.is_file() {
                let studio = self.studio.borrow();
                for row in SettingsBytecode::read_file(&store)?.instances {
                    let there = studio.nodes.get(&row.settings_id);
                    let there = there.filter(|there| there.name != row.name);
                    renamed.extend(there.map(|there| there.name.clone()));
                }
            }
        }
        // A pull of one service leaves what moved to another in Studio: a later
        // command may bring it from there, or take it out there too.
        if let Some(one) = answer.one {
            let mut others = self.studio.borrow().clone();
            let stays = |id: &String| self.studio.borrow().service_of(id) != Some(one);
            others.nodes.retain(|id, _| stays(id));
            let others = studio_marks(&others);
            let there = lost.iter().filter(|mark| others.contains_key(*mark));
            self.revived.extend(there.cloned());
        }
        let (left, lost) = (lost.into_iter())
            .filter(|mark| !self.dropped[0].contains(mark))
            .partition::<BTreeSet<_>, _>(|mark| {
                rows.contains_key(mark) && studio.contains_key(mark) && !renamed.contains(mark)
            });
        self.dropped[0].extend(lost);
        if !self.away.is_empty() {
            // It came from another store that is still away, which does not have
            // it either once it is back.
            self.dropped[0].extend(left);
        } else if let Some(mark) = left.first()
            // A pull of one service leaves what moved to another in Studio.
            && answer.one.is_none()
            && !answer.text.contains("conflict")
        {
            bail!("{mark} is in Studio alone since its store was written again");
        }
        Ok(())
    }

    /// What the store of `service` has of instances that another one took: once
    /// Git brings it back they are there twice.
    fn held_twice(&self, service: &str) -> Result<Marks> {
        let (mut own, mut others) = (Vec::new(), BTreeSet::new());
        for (name, [store, _]) in self.scopes.iter() {
            let store = self.root.join(store);
            if name == service {
                own = SettingsBytecode::read_file(&store)?.instances;
            } else if store.is_file() {
                let rows = SettingsBytecode::read_file(&store)?.instances;
                let below = rows.into_iter().filter(|row| row.parent_index.is_some());
                others.extend(below.map(|row| row.settings_id));
            }
        }
        let mut marks = Marks::new();
        for row in own.iter().filter(|row| others.contains(&row.settings_id)) {
            count_row(&mut marks, row);
        }
        Ok(marks)
    }

    /// What only the stores hold that Git took away, with the `scripts` it took
    /// along.
    fn away_marks(&self, scripts: bool) -> Result<Marks> {
        let mut marks = Marks::new();
        for away in self.away.values() {
            for (script, source) in away.scripts.iter().filter(|_| scripts) {
                count_lines(&mut marks, source);
                for name in names_of(script) {
                    count(&mut marks, name);
                }
            }
            for row in &decode_settings_bytecode(&away.store)?.instances {
                count_row(&mut marks, row);
            }
        }
        Ok(marks)
    }

    fn marks(&self) -> Result<[Marks; 2]> {
        let mut marks = [self.file_marks(None)?, studio_marks(&self.studio.borrow())];
        // A folder numbered for a sibling that left gives its instance that
        // name, which is none the day gave.
        for marks in &mut marks {
            marks.retain(|mark, _| !mark.contains('_'));
        }
        Ok(marks)
    }

    fn note_dropped(&mut self, side: Side, before: &Marks) -> Result<()> {
        let after = &self.marks()?[side as usize];
        let gone = before.keys().filter(|mark| !after.contains_key(*mark));
        self.dropped[side as usize].extend(gone.cloned());
        Ok(())
    }

    fn edited_source(&mut self, source: &str) -> String {
        let fresh = self.fresh();
        let mut lines = source.lines().map(str::to_string).collect::<Vec<_>>();
        match self.rng.below(4) {
            0 if !lines.is_empty() => lines[0] = format!("-- s{fresh}"),
            1 => lines.insert(0, format!("-- s{fresh}")),
            2 => lines.push(format!("-- s{fresh}")),
            _ => lines.insert(lines.len() / 2, format!("-- s{fresh}")),
        }
        lines.join("\n") + "\n"
    }

    fn edit_studio(&mut self) -> Result<String> {
        let before = studio_marks(&self.studio.borrow());
        if self.copies && self.rng.below(5) == 0 {
            return Ok(self.copy_in_studio());
        }
        let mut tree = self.studio.borrow().clone();
        let held = tree.clone();
        let op = edit_freely(&mut tree, &mut self.rng, &mut self.counter, Side::Studio);
        match &op {
            Some(Op::Source(id, _)) => {
                let source = held.nodes[id].source.clone().unwrap_or_default();
                let source = self.edited_source(&source);
                tree.nodes.get_mut(id).unwrap().source = Some(source);
            }
            Some(Op::Add(id, node)) if node.source.is_some() => {
                let source = long_source(&mut self.counter);
                tree.nodes.get_mut(id).unwrap().source = Some(source);
            }
            _ => {}
        }
        clear_dangling_references(&mut tree);
        tree.note_came(&held, tree.nodes.clone().keys());
        *self.studio.borrow_mut() = tree;
        self.note_dropped(Side::Studio, &before)?;
        Ok(format!("Studio: {op:?}"))
    }

    /// Studio clones an instance with all below it, often beside one of its
    /// name.
    fn copy_in_studio(&mut self) -> String {
        let mut tree = self.studio.borrow().clone();
        let ids = tree.nodes.keys().cloned().collect::<Vec<_>>();
        let (Some(id), Some(into)) = (self.rng.pick(&ids), self.rng.pick(&ids)) else {
            return "Studio: nothing to copy".into();
        };
        let subtree = tree.subtree(&id);
        if tree.nodes[&id].parent.is_none() || subtree.contains(&into) || subtree.len() > 8 {
            return "Studio: no copy".into();
        }
        let (fresh, same_name) = (self.fresh(), self.rng.below(2) == 0);
        let named = |id: &String| format!("c{fresh}{id}");
        let mut copied = Tree::default();
        for old in &subtree {
            let mut node = tree.nodes[old].clone();
            if *old == id {
                node.parent = Some(into.clone());
                let beside = tree.children(&into);
                let named = beside.iter().any(|id| tree.nodes[id].name == node.name);
                if named && !same_name {
                    node.name = format!("N{fresh}");
                }
            } else {
                node.parent = node.parent.as_ref().map(named);
            }
            if node.class == "ObjectValue" {
                let own = |target: String| match subtree.contains(&target) {
                    true => named(&target),
                    false => target,
                };
                node.value = node.value.map(own);
            }
            copied.nodes.insert(named(old), node);
        }
        self.note_copied(studio_marks(&copied));
        let held = tree.clone();
        tree.nodes.extend(copied.nodes);
        tree.note_came(&held, tree.nodes.clone().keys());
        *self.studio.borrow_mut() = tree;
        format!("Studio: copies {id} into {into} as {fresh}")
    }

    fn note_copied(&mut self, marks: Marks) {
        self.copied.extend(marks.keys().cloned());
        self.revived.extend(marks.into_keys());
    }

    /// `cp` of a script file or of a folder with scripts, under its name where
    /// nothing stands beside it.
    fn copy_in_files(&mut self) -> Result<String> {
        if !self.away.is_empty() {
            return Ok("files: nothing is copied while a store is away".into());
        }
        let (scripts, fresh) = (self.scripts()?, self.fresh());
        let folders = ["ReplicatedStorage", "ServerStorage"].map(|it| self.scopes[it][1].clone());
        let mut from = scripts.clone();
        from.retain(|path| !path.ends_with("init.luau"));
        let mut into = folders.to_vec();
        for service in &folders {
            let below = self.folders(service).into_iter();
            let below = below.filter(|folder| folder != service);
            for folder in below {
                if scripts.iter().any(|script| script.starts_with(&folder)) {
                    from.push(folder.clone());
                }
                into.push(folder);
            }
        }
        let (Some(from), Some(into)) = (self.rng.pick(&from), self.rng.pick(&into)) else {
            return Ok("files: nothing to copy".into());
        };
        let name = from.file_name().unwrap().to_owned();
        let mut to = into.join(name);
        if self.root.join(&to).exists() || other_form_stands(&self.root.join(&to)) {
            to = into.join(match from.extension() {
                Some(_) => format!("N{fresh}.luau"),
                None => format!("N{fresh}"),
            });
        }
        let below = scripts.iter().filter(|script| script.starts_with(&from));
        let below = below.cloned().collect::<Vec<_>>();
        if into.starts_with(&from) || below.len() > 6 {
            return Ok("files: no copy".into());
        }
        for script in below {
            let place = match script.strip_prefix(&from) {
                Ok(rest) if !rest.as_os_str().is_empty() => to.join(rest),
                _ => to.clone(),
            };
            let text = fs::read_to_string(self.root.join(&script))?;
            crate::system::files::atomic_write_file(&self.root.join(&place), text.as_bytes())?;
            let mut marks = Marks::new();
            count_lines(&mut marks, &text);
            self.note_copied(marks);
            self.back_in_use(&place)?;
        }
        Ok(format!("files: cp {} {}", from.display(), to.display()))
    }

    /// Who holds what in the files and in Studio.
    fn holders(&self) -> Result<[Holders; 2]> {
        let mut files = Holders {
            lacks: !self.away.is_empty(),
            ..Holders::default()
        };
        let moved = |file: &Path| (self.moved.iter()).any(|[from, _]| file.starts_with(from));
        for [store, _] in self.scopes.values() {
            if !self.root.join(store).is_file() {
                continue;
            }
            let document = SettingsBytecode::read_file(&self.root.join(store))?;
            let paths = source_paths_by_settings_index(&document, store)?;
            for (row, path) in document.instances.iter().zip(paths) {
                let mut marks = Marks::new();
                let value = row.properties.get("Value").and_then(text);
                let values = value
                    .into_iter()
                    .chain(row.attributes.values().filter_map(text));
                values.for_each(|mark| count(&mut marks, mark));
                let forms = path.iter().flat_map(|path| {
                    [Some(path.clone()), other_file_form(path)]
                        .into_iter()
                        .flatten()
                });
                for form in forms.filter(|form| !moved(form)) {
                    if let Ok(source) = fs::read_to_string(self.root.join(form)) {
                        count_lines(&mut marks, &source);
                    }
                }
                files.add(&row.settings_id, marks);
            }
        }
        let mut studio = Holders::default();
        for (id, node) in &self.studio.borrow().nodes {
            let mut marks = Marks::new();
            if node.class == "StringValue" {
                node.value.iter().for_each(|mark| count(&mut marks, mark));
            }
            node.attributes
                .values()
                .for_each(|mark| count(&mut marks, mark));
            count_lines(&mut marks, node.source.as_deref().unwrap_or_default());
            studio.add(id, marks);
        }
        Ok([files, studio])
    }

    /// What one instance alone held before a command stays with it on each side
    /// that has it afterwards.
    fn check_holders(&self, before: &[Holders; 2], answer: &Answer) -> Result<()> {
        if before[0].lacks {
            return Ok(());
        }
        let after = self.holders()?;
        let marks = before.iter().flat_map(|side| side.of.keys());
        for mark in marks.collect::<BTreeSet<_>>() {
            let held = before.iter().filter_map(|side| side.of.get(mark)).flatten();
            let held = held.collect::<BTreeSet<_>>();
            let [holder] = held.into_iter().collect::<Vec<_>>()[..] else {
                continue;
            };
            // An edit that one side alone made took it from the instance.
            let without = |side: &Holders| {
                let holders = side.of.get(mark);
                side.all.contains(holder) && !holders.is_some_and(|of| of.contains(holder))
            };
            if before.iter().any(without) {
                continue;
            }
            for (side, there) in after.iter().zip(["the files", "Studio"]) {
                let now = side.of.get(mark).filter(|_| side.all.contains(holder));
                anyhow::ensure!(
                    now.is_none_or(|now| now.contains(holder)),
                    "{mark} went from {holder} to {now:?} in {there}; it answered {}",
                    answer.text
                );
            }
        }
        Ok(())
    }

    /// The marks only the row of the script or folder at `path` holds, which
    /// go with it: its own name and, where `whole`, its attributes.
    fn drop_row_marks(&mut self, path: &Path, whole: bool) -> Result<()> {
        let mut place = path.to_path_buf();
        for [from, to] in self.moved.iter().rev() {
            if let Ok(below) = place.strip_prefix(to) {
                place = from.components().chain(below.components()).collect();
            }
        }
        // One that is back where its store still has it stands at neither move.
        for place in [names_of(&place), names_of(path)] {
            let mut found = false;
            for [store, _] in self.scopes.clone().values() {
                if !self.root.join(store).is_file() {
                    continue;
                }
                let document = SettingsBytecode::read_file(&self.root.join(store))?;
                let paths = source_paths_by_settings_index(&document, store)?;
                for (instance, _) in (document.instances.iter().zip(&paths))
                    .filter(|(_, held)| held.as_deref().is_some_and(|held| names_of(held) == place))
                {
                    found = true;
                    self.leaving.insert(instance.name.clone());
                    if whole {
                        let attributes = instance.attributes.values().filter_map(text);
                        self.leaving.extend(attributes.map(str::to_string));
                    }
                }
            }
            if found {
                break;
            }
        }
        Ok(())
    }

    /// The marks of the scripts whose file is gone and whose row a pull wrote
    /// again: the next push still removes those.
    fn fileless_marks(&self) -> Result<BTreeSet<String>> {
        let mut marks = BTreeSet::new();
        for [store, _] in self.scopes.values() {
            if !self.root.join(store).is_file() {
                continue;
            }
            let document = SettingsBytecode::read_file(&self.root.join(store))?;
            for row in self.fileless(&document, store)? {
                let instance = &document.instances[row];
                let gone = self.folders_gone(&document, row).into_iter();
                marks.extend(gone.map(|row| document.instances[row].name.clone()));
                marks.insert(instance.name.clone());
                let values = instance.attributes.values().filter_map(text);
                marks.extend(values.map(str::to_string));
            }
        }
        Ok(marks)
    }

    /// What stands above such a script and has no other.
    fn folders_emptied(&self) -> Result<BTreeSet<String>> {
        let scripts = self.scripts()?;
        let mut emptied = BTreeSet::new();
        for [store, folder] in self.scopes.values() {
            if !self.root.join(store).is_file() {
                continue;
            }
            let document = SettingsBytecode::read_file(&self.root.join(store))?;
            for row in self.fileless(&document, store)? {
                let names = names_down_to(&document, row);
                for end in 2..names.len() {
                    let place = folder.join(names[1..end].join("/"));
                    if !scripts.iter().any(|script| script.starts_with(&place)) {
                        emptied.insert(names[end - 1].clone());
                    }
                }
            }
        }
        Ok(emptied)
    }

    /// What stands above such a script without its folder.
    fn folders_gone(&self, document: &SettingsBytecode, row: usize) -> Vec<usize> {
        let above = |row: &usize| document.instances[*row].parent_index;
        let mut rows = std::iter::successors(above(&row), above).collect::<Vec<_>>();
        rows.reverse();
        let mut folder = self.root.join("src");
        rows.retain(|row| {
            folder.push(&document.instances[*row].name);
            !folder.is_dir()
        });
        rows
    }

    fn fileless(&self, document: &SettingsBytecode, store: &Path) -> Result<HashSet<usize>> {
        let gone = |path: PathBuf| {
            let other = [true, false].map(|holds| script_file_form(&path, holds));
            (other.into_iter().flatten().chain([path])).all(|path| !self.root.join(path).is_file())
        };
        let paths = source_paths_by_settings_index(document, store)?;
        Ok((paths.into_iter().enumerate())
            .filter(|(_, path)| path.clone().is_some_and(gone))
            .map(|(row, _)| row)
            .collect())
    }

    /// A file put into a folder that was left behind brings that back. Below
    /// a script whose own file went elsewhere it can go there with the script.
    fn back_in_use(&mut self, file: &Path) -> Result<()> {
        let mut moving = HashSet::new();
        for [store, _] in self.scopes.values() {
            if self.root.join(store).is_file() {
                let document = SettingsBytecode::read_file(&self.root.join(store))?;
                let rows = self.fileless(&document, store)?.into_iter();
                moving.extend(rows.map(|row| names_down_to(&document, row)));
            }
        }
        let place = names_of(file.strip_prefix("src")?);
        for (at, name) in place.iter().enumerate() {
            let name = name.clone();
            if moving.contains(&place[..=at]) {
                self.revived.insert(name);
                continue;
            }
            self.leaving.remove(&name);
            if self.dropped[0].remove(&name) || self.dropped[1].contains(&name) {
                self.synced.remove(&name);
            }
            self.revived.insert(name);
        }
        Ok(())
    }

    /// A folder that moved goes with the last script it has: nothing says
    /// that it stands empty.
    fn note_emptied(&mut self, from: &Path, scripts: &[PathBuf]) {
        for folder in from.ancestors().skip(1) {
            let moved = self.moved.iter().any(|[_, to]| folder.starts_with(to));
            let mut left = scripts.iter().filter(|script| !script.starts_with(from));
            if moved && !left.any(|script| script.starts_with(folder)) {
                self.leaving.extend(names_of(folder).pop());
            }
        }
    }

    fn folders(&self, service: &Path) -> Vec<PathBuf> {
        WalkDir::new(self.root.join(service))
            .sort_by_file_name()
            .into_iter()
            .flatten()
            .filter(|entry| entry.file_type().is_dir())
            .filter_map(|entry| Some(entry.path().strip_prefix(&self.root).ok()?.to_path_buf()))
            .collect()
    }

    /// Whether the store says `folder` is a value, with scripts below it.
    fn of_a_value(&self, folder: &Path) -> Result<bool> {
        let name = names_of(folder).pop();
        let mut known = false;
        for [store, _] in self.scopes.values() {
            if self.root.join(store).is_file() {
                let document = SettingsBytecode::read_file(&self.root.join(store))?;
                let named = document.instances.iter();
                for row in named.filter(|row| Some(&row.name) == name.as_ref()) {
                    if row.class_name.ends_with("Value") {
                        return Ok(true);
                    }
                    known = true;
                }
            }
        }
        Ok(!known)
    }

    /// Edits the files: a script's text; a script added, also to a folder that
    /// is there, removed, renamed or moved with what is under it; a folder
    /// renamed or moved; and a store's values, attributes and rows.
    fn edit_files(&mut self) -> Result<String> {
        if self.copies && self.rng.below(5) == 0 {
            return self.copy_in_files();
        }
        let before = self.file_marks(None)?;
        let kind = self.rng.below(12);
        if !self.away.is_empty() && matches!(kind, 3..=8) {
            return Ok("files: nothing moves while a store is away".into());
        }
        let scripts = self.scripts()?;
        let fresh = self.fresh();
        let service = ["ReplicatedStorage", "ServerStorage"][self.rng.below(2)];
        let [store, folder] = self.scopes[service].clone();
        let what = match kind {
            0..=2 => {
                let Some(script) = self.rng.pick(&scripts) else {
                    return Ok("files: no script".into());
                };
                let source = fs::read_to_string(self.root.join(&script))?;
                let source = with_line_ends(&self.edited_source(&source), fresh);
                fs::write(self.root.join(&script), source)?;
                format!("files: edit {}", script.display())
            }
            3 => {
                let Some(script) = self.rng.pick(&scripts) else {
                    return Ok("files: no script".into());
                };
                self.drop_row_marks(&script, true)?;
                self.note_emptied(&script, &scripts);
                fs::remove_file(self.root.join(&script))?;
                self.deleted.push(script.clone());
                format!("files: rm {}", script.display())
            }
            4 => {
                let within = self
                    .rng
                    .pick(&self.folders(&folder))
                    .unwrap_or(folder.clone());
                let init = within.join("init.luau");
                let of_folder = within != folder
                    && !self.root.join(&init).exists()
                    && !other_form_stands(&self.root.join(&within))
                    && scripts.iter().any(|script| script.starts_with(&within))
                    && !(self.moved.iter()).any(|[_, to]| within.starts_with(to))
                    && !self.of_a_value(&within)?;
                let script = match self.rng.below(3) {
                    0 if of_folder => init,
                    _ => within.join(format!("N{fresh}.luau")),
                };
                fs::create_dir_all(self.root.join(&within))?;
                let source = with_line_ends(&long_source(&mut self.counter), fresh);
                fs::write(self.root.join(&script), source)?;
                self.back_in_use(&script)?;
                format!("files: add {}", script.display())
            }
            5..=8 => {
                let mut movable = scripts.clone();
                movable.retain(|path| !path.ends_with("init.luau"));
                for [_, folder] in self.scopes.values() {
                    let holds_a_script =
                        |dir: &PathBuf| scripts.iter().any(|script| script.starts_with(dir));
                    let folders = self.folders(folder).into_iter();
                    movable.extend(folders.filter(|dir| dir != folder && holds_a_script(dir)));
                }
                let Some(from) = self.rng.pick(&movable) else {
                    return Ok("files: nothing to move".into());
                };
                let into = match self.rng.below(2) {
                    0 => from.parent().unwrap().to_path_buf(),
                    _ => self.rng.pick(&self.folders(&folder)).unwrap_or(folder),
                };
                let name = from.file_name().unwrap().to_owned();
                let to = into.join(match self.rng.below(2) {
                    0 if from.parent() != Some(&into) => name,
                    _ if from.extension().is_some() => format!("N{fresh}.luau").into(),
                    _ => format!("N{fresh}").into(),
                });
                if into.starts_with(&from)
                    || self.root.join(&to).exists()
                    || other_form_stands(&self.root.join(&to))
                {
                    return Ok("files: no move".into());
                }
                // Out of a folder that moved before: which of the folders
                // above got the new name nothing says.
                let below = self
                    .moved
                    .iter()
                    .filter_map(|[_, to]| from.strip_prefix(to).ok());
                for folder in below.filter_map(Path::parent) {
                    self.leaving.extend(names_of(folder));
                }
                self.note_emptied(&from, &scripts);
                // A folder in it that was left without a script before.
                let moved = self.moved.iter().map(|[gone, _]| gone);
                for gone in moved.chain(&self.deleted) {
                    let within = gone.ancestors().skip(1);
                    for folder in within.take_while(|dir| dir.starts_with(&from) && *dir != from) {
                        if !scripts.iter().any(|script| script.starts_with(folder)) {
                            self.leaving.extend(names_of(folder).pop());
                        }
                    }
                }
                let old = names_of(Path::new(from.file_name().unwrap()));
                fs::create_dir_all(self.root.join(&into))?;
                fs::rename(self.root.join(&from), self.root.join(&to))?;
                let new = names_of(Path::new(to.file_name().unwrap()));
                if old != new {
                    self.leaving.extend(old);
                }
                self.back_in_use(&to)?;
                self.moved.push([from.clone(), to.clone()]);
                let mut left = from.parent().unwrap().to_path_buf();
                while self.rng.below(2) == 0
                    && !self.scopes.values().any(|[_, folder]| *folder == left)
                    && fs::remove_dir(self.root.join(&left)).is_ok()
                {
                    self.leaving
                        .extend(names_of(Path::new(left.file_name().unwrap())));
                    left = left.parent().unwrap().to_path_buf();
                }
                format!("files: mv {} {}", from.display(), to.display())
            }
            _ => {
                let path = self.root.join(&store);
                if !path.is_file() {
                    return Ok("files: no store".into());
                }
                if self.rng.below(2) == 0 {
                    return self.edit_by_command(service, &path, fresh);
                }
                let mut document = SettingsBytecode::read_file(&path)?;
                let rows = (1..document.instances.len()).collect::<Vec<_>>();
                let Some(row) = self.rng.pick(&rows) else {
                    return Ok("files: empty store".into());
                };
                let what = format!("{} {}", kind, document.instances[row].name);
                let children = crate::settings::tree::settings_children_by_parent(&document);
                let mut subtree = Vec::new();
                crate::bytecode::edit::collect_settings_subtree_preorder(
                    &children,
                    row,
                    &mut subtree,
                );
                let instance = &mut document.instances[row];
                match kind {
                    9 if instance.class_name == "StringValue" => {
                        let value = json!(format!("v{fresh}"));
                        instance.properties.insert("Value".into(), value);
                    }
                    10 => {
                        if (subtree.iter())
                            .any(|row| is_lua_source_class(&document.instances[*row].class_name))
                        {
                            return Ok("files: the row holds a script".into());
                        }
                        let ids = subtree
                            .iter()
                            .map(|row| &document.instances[*row].settings_id);
                        if self.referred_to(&ids.collect::<Vec<_>>())? {
                            return Ok("files: something refers to the row".into());
                        }
                        let parent = document.instances[row].parent_index.unwrap_or_default();
                        // Only a command gives the folder of the other its name back.
                        let name = &document.instances[row].name;
                        let named = |other: &&usize| document.instances[**other].name == *name;
                        if children[parent].iter().filter(named).count() > 1 {
                            return Ok("files: another has its name".into());
                        }
                        if children[parent].len() == 1
                            && let Some(file) =
                                &source_paths_by_settings_index(&document, &store)?[parent]
                            && self.root.join(file).is_file()
                            && let Some(form) = script_file_form(&self.root.join(file), false)
                        {
                            fs::rename(self.root.join(file), form)?;
                            let _ = fs::remove_dir(self.root.join(file).parent().unwrap());
                        }
                        crate::settings::instance::remove_instances_at_indices(
                            &mut document,
                            &[row],
                            true,
                        )?;
                    }
                    _ => {
                        let key = format!("K{}", self.rng.below(2));
                        instance.attributes.insert(key, json!(format!("a{fresh}")));
                    }
                }
                document.write_file(&path)?;
                self.leaving.extend(self.fileless_marks()?);
                format!("files: store {what}")
            }
        };
        self.dropped[0].extend(self.leaving.iter().cloned());
        self.note_dropped(Side::Editor, &before)?;
        Ok(what)
    }

    /// The instances of the files and of Studio, by id with the id each refers
    /// to, but for those two services hold.
    fn references(&self) -> Result<[BTreeMap<String, Option<String>>; 2]> {
        let studio = self.studio.borrow();
        let twins = studio.nodes.keys().filter_map(|id| id.split_once('~'));
        let twins = twins.map(|(id, _)| id).collect::<HashSet<_>>();
        let alone = |id: &String| !id.contains('~') && !twins.contains(id.as_str());
        let mut stores = Vec::new();
        for [store, _] in self.scopes.values() {
            if self.root.join(store).is_file() {
                stores.push(SettingsBytecode::read_file(&self.root.join(store))?);
            }
        }
        let rows = || {
            (stores.iter()).flat_map(|store| {
                (0..store.instances.len()).map(move |row| (store, row, &store.instances[row]))
            })
        };
        let places = rows()
            .map(|(store, row, instance)| {
                let place = (names_down_to(store, row), numbers_down_to(store, row));
                (place, &instance.settings_id)
            })
            .collect::<HashMap<_, _>>();
        let ids = places.values().copied().collect::<HashSet<_>>();
        let target = |store: &SettingsBytecode, value: &Value| {
            let index = value.get("instanceIndex").and_then(Value::as_u64);
            if let Some(index) = index {
                return Some(store.instances[index as usize - 1].settings_id.clone());
            }
            if let Some(id) = value.get("settingsId").and_then(Value::as_str) {
                return ids.get(&id.to_string()).map(|id| (*id).clone());
            }
            let path = value.get("pathSegments").and_then(Value::as_array)?;
            let path = path.iter().filter_map(text).map(str::to_string);
            let path = path.collect::<Vec<_>>();
            let numbers = value.get("pathOrdinals").and_then(Value::as_array);
            let numbers = numbers.map_or_else(
                || vec![1; path.len()],
                |numbers| numbers.iter().filter_map(Value::as_u64).collect(),
            );
            let session = value.get("debugId").and_then(Value::as_str);
            let session = session.and_then(|id| id.strip_suffix(studio.session.as_str()));
            (places.get(&(path, numbers)).copied().cloned()).or(session.map(str::to_string))
        };
        let files = rows().filter(|(_, _, row)| row.class_name == "ObjectValue");
        let files = files.map(|(store, _, row)| {
            let value = row.properties.get("Value");
            let target = value.and_then(|value| target(store, value));
            (row.settings_id.clone(), target)
        });
        let mut files = files.collect::<BTreeMap<_, _>>();
        files.extend(
            (rows().filter(|(_, _, row)| row.class_name != "ObjectValue"))
                .map(|(_, _, row)| (row.settings_id.clone(), None)),
        );
        let mut there = (studio.nodes.iter())
            .map(|(id, node)| {
                let refers = node.value.clone().filter(|_| node.class == "ObjectValue");
                (id.clone(), refers)
            })
            .collect::<BTreeMap<_, _>>();
        for side in [&mut files, &mut there] {
            side.retain(|id, _| alone(id));
        }
        Ok([files, there])
    }

    /// A reference that both sides had, or one side of an instance the other
    /// lacked, leads to the same instance where both have that afterwards.
    fn check_references(
        &self,
        before: &[BTreeMap<String, Option<String>>; 2],
        answer: &Answer,
    ) -> Result<()> {
        let after = self.references()?;
        for side in 0..2 {
            for (holder, target) in &before[side] {
                let Some(target) = target else { continue };
                let other = before[1 - side].get(holder);
                let agreed = other.is_some_and(|other| other.as_ref() == Some(target));
                let alone = other.is_none() && answer.live && !answer.held;
                let held = |id: &String| after.iter().all(|side| side.contains_key(id));
                if !(agreed || alone) || !held(holder) || !held(target) {
                    continue;
                }
                let name = &self.studio.borrow().nodes[holder].name;
                if self.cleared.contains(name) {
                    continue;
                }
                for (there, after) in ["the files", "Studio"].iter().zip(&after) {
                    let now = after[holder].as_ref();
                    // One that Git brought back is settled by the next sync of both
                    // sides, though a push made another where its target stood.
                    if *there == "the files" && !answer.live && self.meant(holder)? == *target {
                        continue;
                    }
                    anyhow::ensure!(
                        now == Some(target),
                        "{holder} refers to {now:?} in {there}, not to {target} as before; it answered {}",
                        answer.text
                    );
                }
            }
        }
        Ok(())
    }

    /// What `holder` refers to in the files by the number Studio's session gave
    /// that.
    fn meant(&self, holder: &String) -> Result<String> {
        for [store, _] in self.scopes.values() {
            if self.root.join(store).is_file() {
                let document = SettingsBytecode::read_file(&self.root.join(store))?;
                let mut rows = document.instances.iter();
                let row = rows.find(|row| row.settings_id == *holder);
                let value = row.and_then(|row| row.properties.get("Value")?.get("debugId"));
                let session = &self.studio.borrow().session;
                if let Some(id) = value.and_then(Value::as_str) {
                    return Ok(id.strip_suffix(session.as_str()).unwrap_or(id).to_string());
                }
            }
        }
        Ok(String::new())
    }

    fn referred_to(&self, ids: &[&String]) -> Result<bool> {
        let mut found = false;
        for [store, _] in self.scopes.values() {
            if self.root.join(store).is_file() {
                let document = SettingsBytecode::read_file(&self.root.join(store))?;
                let mut values = document
                    .instances
                    .iter()
                    .flat_map(|row| row.properties.values());
                found |= values.any(|value| {
                    let named = value.get("settingsId").or_else(|| value.get("debugId"));
                    let named = named.and_then(Value::as_str);
                    let named = named.and_then(|named| named.split('#').next());
                    named.is_some_and(|named| ids.iter().any(|id| *id == named))
                });
            }
        }
        Ok(found)
    }

    /// `rbx se`, `mv`, `rn` or `rm` on the row, which drops what it says and
    /// nothing that moved on disk before.
    fn edit_by_command(&mut self, service: &str, store: &Path, fresh: u64) -> Result<String> {
        let before = self.file_marks(None)?;
        let emptied = self.folders_emptied()?;
        match crate::automation::reconcile::locked_in_line(&[store], || Ok(())) {
            Err(error) if self.refuses_a_move(&error) => {
                return Ok("files: a command waits for a store".into());
            }
            locked => locked?,
        }
        self.moved.clear();
        self.deleted.clear();
        if !store.is_file() {
            return Ok("files: the moves left no store".into());
        }
        let document = SettingsBytecode::read_file(store)?;
        let mut gone = self.fileless(&document, &self.scopes[service][0])?;
        let folders = (gone.iter()).flat_map(|row| self.folders_gone(&document, *row));
        gone.extend(folders.collect::<Vec<_>>());
        let mut rows = (0..document.instances.len()).collect::<Vec<_>>();
        rows.retain(|row| !gone.contains(row));
        let Some(row) = self.rng.pick(rows.get(1..).unwrap_or_default()) else {
            return Ok("files: empty store".into());
        };
        let children = crate::settings::tree::settings_children_by_parent(&document);
        let mut subtree = Vec::new();
        crate::bytecode::edit::collect_settings_subtree_preorder(&children, row, &mut subtree);
        let instance = &document.instances[row];
        let mut op = json!({"service": service, "path": instance.settings_id});
        // A folder goes once its last script moved out of it.
        let mut drops = self.fileless_marks()?;
        drops.extend(emptied);
        let script = |row: &usize| is_lua_source_class(&document.instances[*row].class_name);
        match self.rng.below(4) {
            0 => {
                let key = format!("K{}", self.rng.below(2));
                let held = instance.attributes.get(&key).and_then(text);
                drops.extend(held.map(str::to_string));
                op["op"] = json!("set");
                op["attrs"] = json!({key: format!("a{fresh}")});
            }
            1 => {
                drops.insert(instance.name.clone());
                op["op"] = json!("rename");
                op["name"] = json!(format!("N{fresh}"));
            }
            2 if !subtree.iter().any(script) => {
                for instance in subtree.iter().map(|row| &document.instances[*row]) {
                    drops.insert(instance.name.clone());
                    let value = instance.properties.get("Value").into_iter();
                    let values = value.chain(instance.attributes.values()).filter_map(text);
                    drops.extend(values.map(str::to_string));
                }
                // The scripts added under it since go with it too.
                let above = |row: &usize| document.instances[*row].parent_index;
                let mut names = std::iter::successors(above(&row).map(|_| row), above)
                    .map(|row| document.instances[row].name.as_str())
                    .collect::<Vec<_>>();
                names.pop();
                names.reverse();
                let folder = names
                    .iter()
                    .fold(self.scopes[service][1].clone(), |at, name| at.join(name));
                for file in self
                    .scripts()?
                    .iter()
                    .filter(|file| file.starts_with(&folder))
                {
                    drops.extend(names_of(file));
                    let source = fs::read_to_string(self.root.join(file))?;
                    drops.extend(source.lines().map(str::to_string));
                }
                op["op"] = json!("remove");
            }
            _ => {
                // This Studio has siblings by their ids, not as they came.
                let beside = |into: &usize| {
                    let mut others = children[*into].iter().filter(|other| **other != row);
                    others.any(|other| document.instances[*other].name == instance.name)
                };
                rows.retain(|row| !subtree.contains(row) && !beside(row));
                let Some(into) = self.rng.pick(&rows) else {
                    return Ok("files: each place has one of its name".into());
                };
                op["op"] = json!("move");
                op["parent"] = json!(document.instances[into].settings_id);
            }
        }
        let resolve = |service: &str| -> Result<_> {
            let [store, _] = self.scopes.get(service).context("no such service")?;
            Ok((self.root.join(store), service.to_string()))
        };
        crate::bytecode::add_batch::apply_store_batch(
            crate::bytecode::add_batch::parse_batch_ops(&json!([op]).to_string())?,
            &resolve,
            crate::bytecode::ScriptFiles::TakenIn,
            &crate::bytecode::target::MappedStores::default(),
            false,
            false,
        )
        .with_context(|| op.to_string())?;
        let after = self.file_marks(None)?;
        for gone in before.into_keys().filter(|mark| !after.contains_key(mark)) {
            if !drops.contains(&gone) && !self.dropped[0].contains(&gone) {
                bail!("{op} dropped {gone}");
            }
            self.dropped[0].insert(gone);
        }
        Ok(format!("files: rbx {op}"))
    }

    /// A script that was moved and edited and that Studio removed is a new
    /// one: nothing holds the text it had. So is one that moved out of a
    /// service whose store Git took away.
    fn note_rewritten(&mut self) -> Result<()> {
        let synced = synced_files(self.context, self.bridge)?;
        let stores = self.scopes.values();
        let gone = stores.filter(|[store, _]| !self.root.join(store).is_file());
        let gone = ScopeSet::new(gone.map(|[_, folder]| folder));
        for path in self.scripts()? {
            let source = fs::read(self.root.join(&path))?;
            let known = |digest: String| {
                let mut held = synced
                    .hashes
                    .iter()
                    .filter(|(path, _)| !gone.contains(path));
                held.any(|(_, held)| *held == digest)
            };
            if !synced.hashes.contains_key(&path)
                && !super::super::file_edits::digests_of(&path, &source).any(known)
            {
                self.revived.extend(names_of(&path));
                let source = String::from_utf8(source)?;
                self.revived.extend(source.lines().map(str::to_string));
                self.drop_row_marks(&path, true)?;
            }
        }
        self.dropped[0].extend(self.leaving.iter().cloned());
        Ok(())
    }

    fn command(&mut self, log: &mut Vec<String>) -> Result<Answer> {
        self.arm();
        self.cleared.clear();
        self.note_rewritten()?;
        let _lease = self.bridge.activate_request_lease(Arc::new(
            crate::studio::bridge::BridgeRequestLease::new("push-fixture".into()),
        ))?;
        let kind = self.rng.below(12);
        let one = (self.rng.below(4) == 0)
            .then(|| ["ReplicatedStorage", "ServerStorage"][self.rng.below(2)]);
        let of_one = one.map_or(String::new(), |service| format!(" -s {service}"));
        let lost = super::super::open_place::lost_work(self.context, self.bridge)?;
        match kind {
            0..=5 if !lost.paths.is_empty() => {
                let mut args = automation_push_args(self.context, &json!({}), false)?;
                // Scripts alone go by the route of single files; the push of
                // everything sends them again too.
                let by_store = lost
                    .paths
                    .iter()
                    .any(|path| crate::snapshot::export::is_store_path(path));
                let paths = lost.paths.iter().filter(|_| by_store);
                args.changed_paths = paths.map(|path| self.root.join(path)).collect();
                log.push(format!("lost work {:?}", lost.paths));
                self.push(args, None, true)
            }
            0..=3 => {
                let mut args = automation_push_args(self.context, &json!({}), false)?;
                args.changed_paths =
                    one.map_or_else(Vec::new, |service| self.scopes[service].to_vec());
                let synced = synced_files(self.context, self.bridge)?;
                (args.changed_paths).retain(|path| {
                    self.root.join(path).exists()
                        || synced.hashes.keys().any(|file| file.starts_with(path))
                });
                let one = one.filter(|_| !args.changed_paths.is_empty());
                args.replace_studio = kind == 3 && one.is_none() && self.rng.below(3) == 0;
                let replaces = args.replace_studio;
                log.push(format!(
                    "ps{of_one}{}",
                    if replaces { " --replace-studio" } else { "" }
                ));
                self.push(args, one, false)
            }
            4..=7 => {
                let replaces = kind == 7 && one.is_none() && self.rng.below(3) == 0;
                log.push(format!(
                    "pl{of_one}{}",
                    if replaces { " --replace-local" } else { "" }
                ));
                let sourcemap = self.root.join("sourcemap.json");
                let anew = self.rng.below(2) == 0;
                if anew {
                    // Another program makes it anew, or knows nothing of the files.
                    crate::project::sourcemap::generate_project_sourcemap(&self.root)?;
                    let mut made: Value = serde_json::from_slice(&fs::read(&sourcemap)?)?;
                    if kind.is_multiple_of(2) {
                        // Not one that was there at an earlier pull: a capture of
                        // this model brings no sourcemap and leaves that one.
                        let other = format!("Other{}", log.len());
                        made["children"] = json!([{"name": other, "className": "Folder"}]);
                    }
                    let made = serde_json::to_string_pretty(&made)?;
                    reach(&sourcemap, |at| fs::write(at, &made))?;
                }
                let (exports, captures) = (EXPORTS.with(Cell::get), capture_requests());
                let (answer, _) = crate::automation::runtime::pull_into_files(
                    self.context,
                    &json!({"replaceLocal": replaces, "services": one.into_iter().collect::<Vec<_>>()}),
                    self.bridge,
                    false,
                )
                .context("pl")?;
                if exports == EXPORTS.with(Cell::get) {
                    let unsent = answer["keptFiles"].is_array();
                    let wrote = answer["changedPaths"].is_array();
                    // A capture of this model brings no sourcemap, and one that
                    // Studio's side was merged under is the daemon's to follow.
                    if anew && captures == capture_requests() && !(unsent && wrote) {
                        let left = fs::read(&sourcemap)?;
                        let made = crate::project::sourcemap::follow_the_files(&self.root)?;
                        let made = made.context("the files make no sourcemap")?;
                        let [left, made] = [left, made].map(|map| {
                            let mut map = serde_json::from_slice(&map).unwrap_or_default();
                            // A moved script stands elsewhere among its siblings
                            // until its store is written, and a store that has
                            // them in another order than Studio is left so.
                            sort_by_name(&mut map);
                            map
                        });
                        // A service as Studio has it tells of no edit beside it, and
                        // one that the pull merged is made anew by the daemon.
                        let there = unsent.then(|| self.places_there());
                        let either = there.is_some_and(|there| {
                            is_of_either(&left, &made, &there, &answer["changedPaths"])
                        });
                        anyhow::ensure!(
                            left == made || either,
                            "pl left another sourcemap: {left}\nand not {made}"
                        );
                    }
                    for (count, reached) in WITHOUT_A_CAPTURE.iter().zip([unsent, !unsent, wrote]) {
                        count.fetch_add(reached.into(), std::sync::atomic::Ordering::Relaxed);
                    }
                    log.push(format!(
                        "  without a capture, unsent {unsent}, wrote {wrote}"
                    ));
                }
                Ok(Answer {
                    text: answer.to_string(),
                    held: false,
                    yields: [replaces, false],
                    prefers: false,
                    live: false,
                    one,
                    lost: false,
                })
            }
            _ => self.live(log),
        }
    }

    fn push(
        &mut self,
        mut args: PushEditorChangesArgs,
        one: Option<&'static str>,
        lost: bool,
    ) -> Result<Answer> {
        let replaces = args.replace_studio;
        let followed = follow_before_push(self.context, self.bridge, &mut args, false);
        let answer = followed.and_then(|_| {
            let services = selected_push_delta_services(self.context, &args)?;
            match services {
                Some(services) => {
                    push_project_delta(self.context, self.bridge, &services, args, None)
                }
                None => push_project_replacement(self.context, self.bridge, &sync_services(), args),
            }
        });
        let (held, text) = match answer {
            Ok(mut answer) => {
                note_sent_again(self.context, self.bridge, &mut answer)?;
                let held = answer["ok"] == false;
                let alone = IMPORTED.get() == Some(capture_requests());
                WITHOUT_A_CAPTURE[3].fetch_add(
                    (alone && !held).into(),
                    std::sync::atomic::Ordering::Relaxed,
                );
                (held, Value::Object(answer).to_string())
            }
            Err(error) if self.refuses_a_move(&error) => (true, format!("{error:#}")),
            Err(error) => return Err(error.context("ps")),
        };
        Ok(Answer {
            held,
            text,
            yields: [false, replaces],
            prefers: false,
            live: false,
            one,
            lost,
        })
    }

    /// Whether a script moved into a service before Git took its store away.
    fn refuses_a_move(&self, error: &anyhow::Error) -> bool {
        let refused = "moved into a service whose store is gone";
        !self.away.is_empty() && format!("{error:#}").contains(refused)
    }

    fn start(&self, configuration: PairConfiguration) -> Result<PairSetup> {
        let mut setup = self
            .coordinator
            .prepare(self.context, self.bridge, configuration)?;
        self.coordinator
            .reconcile_with_gate_held(self.context, self.bridge, &mut setup)?;
        Ok(setup)
    }

    /// Starts Live Sync, for a side now and then, and decides the conflicts
    /// it holds by their ids, all for one side or each for either.
    fn live(&mut self, log: &mut Vec<String>) -> Result<Answer> {
        let mut yields = [false; 2];
        let mut prefers = false;
        let mut configuration = writing_pair();
        if self.rng.below(4) == 0 {
            let side = self.rng.below(2);
            configuration.resolution_preference =
                Some([ConflictPreference::Editor, ConflictPreference::Studio][side]);
            yields[1 - side] = true;
            prefers = true;
        }
        log.push(format!("lon {:?}", configuration.resolution_preference));
        let refused = |error: &anyhow::Error| Answer {
            text: format!("{error:#}"),
            held: true,
            yields: [false; 2],
            prefers: false,
            live: true,
            one: None,
            lost: false,
        };
        let mut setup = match self.start(configuration) {
            Err(error) if self.refuses_a_move(&error) => return Ok(refused(&error)),
            setup => setup.context("lon")?,
        };
        if setup.error.is_some() && !setup.conflicts.is_empty() && self.rng.below(2) == 0 {
            let all = self.rng.below(3);
            let mut decisions = BTreeMap::new();
            for conflict in setup.conflicts.iter() {
                let side = match conflict.only {
                    Some(side) => side,
                    None if all == 0 || all == 1 && self.rng.below(2) == 0 => ConflictSide::Editor,
                    None => ConflictSide::Studio,
                };
                yields[usize::from(side == ConflictSide::Editor)] = true;
                decisions.insert(conflict.id.clone(), side);
            }
            for conflict in setup.conflicts.iter() {
                log.push(format!("  {} {}", conflict.id, conflict.detail));
                let removes = conflict.detail.contains("deciding studio removes it");
                let decided = decisions[&conflict.id];
                let shown = conflict.detail.split(": ").next().unwrap_or_default();
                if removes && decided == ConflictSide::Studio {
                    self.drop_texts_below(&names_of(Path::new(shown)))?;
                }
                let side = ["studio", "editor"][usize::from(decided == ConflictSide::Editor)];
                let name = names_of(Path::new(shown)).pop();
                if conflict.detail.contains(&format!("deciding {side} clears")) {
                    self.cleared.extend(name);
                } else if conflict
                    .detail
                    .ends_with(&format!("deciding {side} removes it"))
                {
                    self.dropped[0].extend(name);
                }
            }
            log.push(format!("lon --resolve {decisions:?}"));
            self.arm();
            let mut configuration = writing_pair();
            configuration.decisions = decisions;
            setup = match self.start(configuration) {
                Err(error) if self.refuses_a_move(&error) => return Ok(refused(&error)),
                setup => setup.context("lon --resolve")?,
            };
        }
        let held = setup.error.is_some();
        if held && setup.conflicts.is_empty() {
            bail!("lon: {:?}", setup.error);
        }
        Ok(Answer {
            text: format!(
                "{:?} {:?}",
                setup.error,
                (setup.conflicts.iter())
                    .map(|conflict| &conflict.detail)
                    .collect::<Vec<_>>()
            ),
            held,
            yields,
            prefers,
            live: true,
            one: None,
            lost: false,
        })
    }

    /// The files lose the texts of the scripts from the instance at `place`
    /// down: those a file that moved took along stand nowhere else.
    fn drop_texts_below(&mut self, place: &[String]) -> Result<()> {
        for script in self.scripts()? {
            if names_of(script.strip_prefix("src")?).starts_with(place) {
                let mut marks = Marks::new();
                count_lines(&mut marks, &fs::read_to_string(self.root.join(&script))?);
                self.dropped[0].extend(marks.into_keys());
            }
        }
        Ok(())
    }

    /// The marks of instances that stand in two services, as a move between
    /// them leaves those Studio changed.
    fn twin_marks(&self) -> BTreeSet<String> {
        let mut twins = self.studio.borrow().clone();
        twins.nodes.retain(|id, _| id.contains('~'));
        studio_marks(&twins).into_keys().collect()
    }

    /// What the saved place has in the services of a pull without a conflict,
    /// or of a push that the files decide.
    fn saved_of_pull(&self, answer: &Answer) -> Marks {
        let pulled = answer.yields[1] && !answer.held
            || answer.text.contains("\"services\":") && !answer.text.contains("\"conflicts\":");
        let mut saved = self.saved.clone();
        (saved.nodes).retain(|id, _| {
            let within = |one| self.saved.service_of(id) == Some(one);
            pulled && answer.one.is_none_or(within)
        });
        studio_marks(&saved)
    }

    /// What Studio gave up to the files, or was without in a sync or a pull,
    /// stays gone when it opens its place.
    fn note_given_up(&mut self, after: &[Marks; 2], answer: &Answer) {
        let synced = answer.live && !answer.held;
        let pulled = self.saved_of_pull(answer);
        // Both sides have the value Studio gave it later.
        let studio = self.studio.borrow();
        let replaced = (self.saved.nodes.iter())
            .filter(|(id, node)| {
                let now = studio.nodes.get(*id).and_then(|node| node.value.as_ref());
                now != node.value.as_ref()
                    && now.is_some_and(|now| after.iter().all(|side| side.contains_key(now)))
            })
            .filter_map(|(_, node)| node.value.as_ref())
            .collect::<BTreeSet<_>>();
        let gone = self.saved_own.iter().filter(|mark| {
            !after.iter().any(|side| side.contains_key(*mark))
                && (synced || pulled.contains_key(*mark) || replaced.contains(mark))
        });
        for mark in gone.cloned().collect::<Vec<_>>() {
            self.saved_own.remove(&mark);
            self.dropped[0].insert(mark);
        }
        (self.saved_own).retain(|mark| !after.iter().all(|side| side.contains_key(mark)));
    }

    /// A push names once what Studio has otherwise in a script since it opened a
    /// place without what it had taken.
    fn note_named_once(&mut self, studio: &Marks, answer: &Answer) -> Result<()> {
        let named = answer.text.split("this push left alone (").nth(1);
        let named = named
            .filter(|_| answer.lost)
            .and_then(|text| text.split(')').next());
        for script in self.scripts()? {
            if named.is_some_and(|named| named.contains(&conflict_path(&script))) {
                let mut marks = Marks::new();
                count_lines(&mut marks, &fs::read_to_string(self.root.join(&script))?);
                let own = marks.into_keys().filter(|mark| !studio.contains_key(mark));
                self.dropped[1].extend(own);
            }
        }
        Ok(())
    }

    /// What the sides may have again after a command: `was` in the files before
    /// it, and what the `files` and `studio` have now.
    fn note_coming_back(
        &mut self,
        [was, files, studio]: [&Marks; 3],
        answer: &Answer,
    ) -> Result<()> {
        // A pull that names what it keeps says of what Studio removed that
        // the files still have it.
        if !answer.live {
            let kept = files.keys().filter(|mark| self.dropped[1].contains(*mark));
            for mark in kept.cloned().collect::<Vec<_>>() {
                if self.names(&mark, &answer.text)? {
                    self.revived.insert(mark);
                }
            }
        }
        // A removal that a command for one service took is over: what the files
        // had moved to another service is new there.
        if let Some(one) = answer.one {
            let there = self.file_marks(Some(one))?;
            let elsewhere = files.keys().filter(|mark| !there.contains_key(*mark));
            for mark in elsewhere {
                if !studio.contains_key(mark) {
                    self.synced.remove(mark);
                }
                self.revived.insert(mark.clone());
            }
        }
        let pulled = answer.text.contains("\"services\":");
        if let Some(service) = answer.one.filter(|_| pulled) {
            let gone = was.keys().filter(|mark| !files.contains_key(*mark));
            self.taken_out.extend(gone.cloned());
            // The place may have them by the names and values of its save.
            let mut saved = self.saved.clone();
            let studio = self.studio.borrow();
            saved.nodes.retain(|id, _| !studio.nodes.contains_key(id));
            self.taken_out.extend(studio_marks(&saved).into_keys());
            drop(studio);
            // A target may have another name in the store of its service.
            let store = self.root.join(&self.scopes[service][0]);
            if store.is_file() {
                self.note_outdated(&SettingsBytecode::read_file(&store)?)?;
            }
        } else if answer.one.is_none() && (pulled || answer.live && !answer.held) {
            self.taken_out.clear();
        }
        // What a place has again when it opens, a push leaves in Studio while a
        // store that may have held it is away.
        if answer.lost && !self.away.is_empty() {
            let left = studio.keys().filter(|mark| self.dropped[0].contains(*mark));
            self.revived.extend(left.cloned());
        }
        // A script without its text may have moved on into a store that is away: a
        // push names it and leaves it, and a later command writes the text back.
        let left = answer.text.split("this push left alone (").nth(1);
        let left = left.and_then(|text| text.split(')').next());
        if let Some(left) = left.filter(|_| !self.away.is_empty()) {
            let mut marks = Marks::new();
            for node in self.studio.borrow().nodes.values() {
                let files = ["", "/init"].map(|form| format!("/{}{form}.luau", node.name));
                if let Some(source) = node.source.as_ref()
                    && files.iter().any(|file| left.contains(file))
                {
                    count_lines(&mut marks, source);
                }
            }
            let back = marks.into_keys();
            self.revived
                .extend(back.filter(|mark| self.dropped[0].contains(mark)));
        }
        Ok(())
    }

    /// Whether each instance of Studio that held the line or value `mark` is one
    /// that the files have with another, so that only its copy is away.
    fn has_new_text(&self, stood: &Tree, mark: &str) -> Result<bool> {
        let [files, studio] = self.references()?;
        let holds = |node: &Node| {
            let mut lines = node.source.iter().flat_map(|text| text.lines());
            lines.any(|line| line == mark)
                || node.value.as_deref() == Some(mark)
                || node.attributes.values().any(|value| value == mark)
        };
        let held = stood.nodes.iter().filter(|(_, node)| holds(node));
        let mut held = held.map(|(id, _)| id).peekable();
        Ok(held.peek().is_some()
            && held.all(|id| files.contains_key(id) && studio.contains_key(id)))
    }

    fn check(&mut self, before: &[Marks; 2], stood: &Tree, answer: &Answer) -> Result<()> {
        let live = answer.live;
        let after = self.marks()?;
        // Another one of that name may be away.
        let named_anew = (stood.nodes.iter())
            .filter(|(id, node)| {
                let studio = self.studio.borrow();
                (studio.nodes.get(*id)).is_some_and(|now| now.name != node.name)
            })
            .map(|(_, node)| node.name.clone())
            .collect::<BTreeSet<_>>();
        let on = |marks: &[Marks; 2], mark: &str| [0, 1].map(|side| marks[side].contains_key(mark));
        let named =
            answer.held || answer.yields.contains(&true) || answer.text.contains("conflict");
        let (twins, away) = (self.twin_marks(), self.away_marks(true)?);
        let sent = self.file_marks(answer.one)?;
        let kept_files = answer.text.split("\"keptFileCount\":").nth(1);
        let kept_files = kept_files.and_then(|count| count.split([',', '}']).next());
        let lists_only_some =
            kept_files.is_some_and(|count| count.parse().is_ok_and(|n: usize| n > 20));
        let mut failures = self.left_away(&after[0])?;
        for (mark, _) in before.iter().flatten() {
            let (was, is) = (on(before, mark), on(&after, mark));
            let dropped = [0, 1].map(|side| self.dropped[side].contains(mark));
            let synced = self.synced.contains(mark);
            if is == [false; 2]
                && !dropped.contains(&true)
                && !away.contains_key(mark)
                && !self.copied.contains(mark)
                && !((!synced || answer.prefers)
                    && (0..2).any(|side| was[side] && answer.yields[side]))
            {
                failures.push(format!("{mark} is lost, it was on {was:?}"));
            }
            if was[1]
                && !is[1]
                && !dropped.contains(&true)
                && away.contains_key(mark)
                && !named_anew.contains(mark)
                && answer.yields == [false; 2]
                && !self.has_new_text(stood, mark)?
            {
                failures.push(format!("{mark} left Studio while it is away"));
            }
            for side in 0..2 {
                if is[side]
                    && !was[side]
                    && dropped[side]
                    && !self.revived.contains(mark)
                    // What a script had in a store that is away goes with its file.
                    && !(side == 0 && was[1] && away.contains_key(mark))
                    // A store that is away does not say any more what the files took
                    // out of it, and a conflict names it.
                    && !(side == 0 && was[1] && named && !self.away.is_empty())
                    && !(side == 1 && (named || !self.away.is_empty()) && twins.contains(mark))
                    // A push of the service the files moved it to alone.
                    && !(side == 1 && was[0] && answer.one.is_some())
                    && answer.yields == [false; 2]
                    && !(!live && side == 0 && answer.text.contains("changedPaths"))
                {
                    failures.push(format!("{mark} came back on side {side}"));
                }
                if !live
                    && !answer.held
                    && !answer.lost
                    && is[side]
                    && !is[1 - side]
                    && !synced
                    && side == 0
                    && !dropped[1]
                    && sent.contains_key(mark)
                    && !lists_only_some
                    && !self.names(mark, &answer.text)?
                {
                    failures.push(format!("{mark} stayed in the files without a word"));
                }
            }
        }
        let copied = after[1].iter().filter(|(_, times)| **times > 1);
        self.copied.extend(copied.map(|(mark, _)| mark.clone()));
        // The removed script a decision for Studio kept stands beside the
        // file its text moved to, and a folder as often as the files have it.
        let kept = (self.studio.borrow().nodes.iter())
            .filter(|(id, node)| {
                let removed = "Studio changed it and the files removed it";
                let referred = format!("(id={id}), which the files removed");
                ["", ".luau", "/init.luau"].iter().any(|file| {
                    let removal = format!("/{}{file}: {removed}", node.name);
                    answer.text.contains(&removal)
                }) || answer.text.contains(&referred)
            })
            .filter_map(|(_, node)| node.source.clone())
            .collect::<String>();
        let places = self.places()?;
        let in_files = |mark: &String| {
            (places.iter())
                .filter(|place| place.last() == Some(mark))
                .count()
        };
        // A command for one service says nothing of what the other holds too.
        let mut sent_to = self.studio.borrow().clone();
        if let Some(one) = answer.one {
            let studio = self.studio.borrow();
            sent_to
                .nodes
                .retain(|id, _| studio.service_of(id) == Some(one));
        }
        for (mark, times) in &studio_marks(&sent_to) {
            let had = |side: usize| before[side].get(mark).copied().unwrap_or_default();
            let told = answer.prefers
                || !self.away.is_empty()
                || twins.contains(mark) && named
                || answer.lost
                || self.revived.contains(mark)
                || kept.lines().any(|line| line == mark);
            if !told && *times > had(1).max(1).max(in_files(mark)).max(had(0)) {
                failures.push(format!("{mark} is in Studio {times} times"));
            }
        }
        if answer.held {
            let stay = |marks: &Marks| {
                let mut marks = marks.clone();
                marks.retain(|mark, _| !self.leaving.contains(mark) && !away.contains_key(mark));
                marks
            };
            let stood_in_studio = &before[1];
            let above = self.marks_above_scripts()?;
            for (stands_in_files, after, before) in [
                (true, stay(&after[0]), stay(&before[0])),
                (false, after[1].clone(), before[1].clone()),
            ] {
                let marks = before.iter().chain(&after);
                let changed = marks.filter(|(mark, _)| before.get(*mark) != after.get(*mark));
                let changed = changed.filter(|(mark, times)| {
                    // A script that its store lacks gets its row, as both had it,
                    // and so does what it stands in.
                    let studio = self.studio.borrow();
                    let mut held = studio
                        .nodes
                        .values()
                        .filter(|node| (node.attributes.values()).any(|value| value == *mark));
                    let known = self.synced.contains(*mark) && above.contains(*mark);
                    // Studio can have deleted one that another branch has again.
                    let is_back =
                        self.revived.contains(*mark) && !stood_in_studio.contains_key(*mark);
                    if stands_in_files && !before.contains_key(*mark) && (known || is_back) {
                        return false;
                    }
                    before.contains_key(*mark)
                        || !stands_in_files
                        || stood_in_studio.get(*mark) != Some(*times)
                        || !held.all(|node| node.source.is_some())
                });
                failures.extend(changed.map(|(mark, _)| {
                    let times = [before.get(mark), after.get(mark)];
                    format!(
                        "{mark} changed though it holds: {times:?} {:?}",
                        self.scripts()
                    )
                }));
            }
        }
        if live && !answer.held || !live && answer.yields.contains(&true) && self.away.is_empty() {
            if let Some(mark) =
                (after[0].keys().chain(after[1].keys())).find(|mark| on(&after, mark) != [true; 2])
            {
                failures.push(format!(
                    "{mark} is on one side after it: {:?}",
                    on(&after, mark)
                ));
            }
            if twins.is_empty()
                && let Some(unsettled) = self.unsettled()?
            {
                failures.push(unsettled);
            }
        }
        for script in self.scripts()? {
            if other_file_form(&self.root.join(&script)).is_some_and(|other| other.is_file()) {
                failures.push(format!("{} has two files", script.display()));
            }
        }
        failures.sort();
        failures.dedup();
        if !failures.is_empty() {
            failures.truncate(6);
            bail!("{}; it answered {}", failures.join("; "), answer.text);
        }
        if !answer.held && answer.one.is_none() && self.away.is_empty() {
            self.leaving.clear();
        }
        self.note_coming_back([&before[0], &after[0], &after[1]], answer)?;
        self.leaving.extend(self.fileless_marks()?);
        self.leaving
            .retain(|mark| after[0].contains_key(mark) || away.contains_key(mark));
        self.dropped[0].extend(self.leaving.iter().cloned());
        self.note_given_up(&after, answer);
        self.note_named_once(&after[1], answer)?;
        // One that left Studio is work of the files alone once Git brings it back.
        (self.synced).retain(|mark| after[1].contains_key(mark) || !away.contains_key(mark));
        for mark in after[0]
            .keys()
            .filter(|mark| after[1].contains_key(*mark) && !self.leaving.contains(*mark))
        {
            self.synced.insert(mark.clone());
            self.saved_dropped.remove(mark);
            self.saved_alone.remove(mark);
            for dropped in &mut self.dropped {
                dropped.remove(mark);
            }
        }
        Ok(())
    }

    /// Where the files have an instance: a row of a store or a folder above a
    /// script.
    fn places(&self) -> Result<BTreeSet<Vec<String>>> {
        let mut places = BTreeSet::new();
        for (service, [store, folder]) in self.scopes.iter() {
            for file in self
                .scripts()?
                .iter()
                .filter(|file| file.starts_with(folder))
            {
                let names = names_of(file.strip_prefix(folder)?);
                for end in 1..=names.len() {
                    places.insert([std::slice::from_ref(service), &names[..end]].concat());
                }
            }
            if self.root.join(store).is_file() {
                let document = SettingsBytecode::read_file(&self.root.join(store))?;
                for row in 0..document.instances.len() {
                    let above = |row: &usize| document.instances[*row].parent_index;
                    let mut place = std::iter::successors(Some(row), above)
                        .map(|row| document.instances[row].name.clone())
                        .collect::<Vec<_>>();
                    place.reverse();
                    places.insert(place);
                }
            }
        }
        Ok(places)
    }

    /// Whether an answer names the file or the instance that holds `mark`.
    fn names(&self, mark: &str, answer: &str) -> Result<bool> {
        let answer = answer.replace("\\\\", "/").replace("\\\"", "\"");
        if answer.contains(&format!("the files have \"{mark}\"")) {
            return Ok(true);
        }
        for path in self.scripts()? {
            let shown = conflict_path(&path);
            let held = names_of(&path).iter().any(|name| name == mark)
                || fs::read_to_string(self.root.join(&path))?
                    .lines()
                    .any(|line| line == mark);
            let instance = names_of(&path).pop().unwrap_or_default();
            if held && (answer.contains(&shown) || answer.contains(&format!("/{instance}: "))) {
                return Ok(true);
            }
        }
        for [store, _] in self.scopes.values() {
            if !self.root.join(store).is_file() {
                continue;
            }
            let listed = answer.contains(&conflict_path(store));
            let document = SettingsBytecode::read_file(&self.root.join(store))?;
            for instance in &document.instances {
                let values = (instance.properties.values()).chain(instance.attributes.values());
                if (listed || answer.contains(&format!("/{}: ", instance.name)))
                    && (instance.name == mark || values.filter_map(text).any(|held| held == mark))
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}

/// What Studio saves of `studio`.
fn place_bytes(studio: &Tree) -> Result<Vec<u8>> {
    let root = crate::tests::support::temp_dir("day-place");
    let _cleanup = OnDrop::new(|| {
        let _ = fs::remove_dir_all(&root);
    });
    let stores = studio.snapshot(None);
    apply_snapshot_paths(&root, &stores.entries.keys().cloned().collect(), &stores)?;
    let services = (studio.nodes.values().filter(|node| node.parent.is_none()))
        .map(|node| node.name.clone())
        .collect();
    let build =
        crate::rbx::model::build_rbx_place(&root.join("src"), services, None, true, false, true)?;
    let mut bytes = Vec::new();
    let roots = build.service_roots.iter().map(|(_, root)| *root);
    rbx_binary::to_writer(&mut bytes, &build.dom, &roots.collect::<Vec<_>>())?;
    Ok(bytes)
}

/// The place file the project's Studio opened, which no server has.
fn day_place(context: &BoundContext) -> Result<PathBuf> {
    let place = Path::new(&context.root).join("Day.rbxl");
    fs::write(&place, b"")?;
    Ok(place)
}

pub(super) fn no_record(identity: &PairIdentity) -> PairRecord {
    PairRecord {
        version: RECORD_VERSION,
        identity: identity.clone(),
        mode: PairMode::Reconcile,
        conflict_preference: ConflictPreference::None,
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
    }
}

fn day_fixture() -> Result<Fixture> {
    READ_AS.take();
    let mut fixture = Fixture::new()?;
    fixture.context.experience.clone_from(&fixture.context.root);
    (fixture.context.place_id, fixture.context.game_id) = (None, None);
    crate::studio::bridge::routing_tests::take_patches(fixture.bridge.as_ref().unwrap());
    Ok(fixture)
}

/// A value the files have and Studio limits is named until one of them changes
/// it, whatever else a pull brings of its instance.
#[test]
fn a_limited_value_stays_named_when_studio_changes_something_else() -> Result<()> {
    let mut wrong = Vec::new();
    for before in ["", KNOWN] {
        for command in ["pl", "pl ReplicatedStorage", "lon"] {
            for change in ["another value", "the name", "elsewhere"] {
                let fixture = day_fixture()?;
                let below = [
                    ("lamp", "Lamp", "Folder", "root"),
                    ("door", "Door", "Folder", "root"),
                ];
                let mut day = day_of(&fixture, &below)?;
                day.edit_row(json!({
                    "op": "set", "service": "ReplicatedStorage", "path": "lamp",
                    "attrs": { LIMITED: "more" },
                }))?;
                day.run("ps")?;
                let key = day.identity.pair_key();
                let noted = || unkept_note(&day.root, &key);
                let first = noted()?;
                if !before.is_empty() {
                    day.run(before)?;
                }
                {
                    let mut studio = day.studio.borrow_mut();
                    let id = ["lamp", "door"][usize::from(change == "elsewhere")];
                    let node = studio.nodes.get_mut(id).context("no such instance")?;
                    if change == "the name" {
                        node.name = "Torch".into();
                    } else {
                        node.attributes.insert("Other".into(), "new".into());
                    }
                }
                day.run_next(command)?;
                let after = unkept_note(&day.root, &key)?;
                let name = ["Lamp", "Torch"][usize::from(change == "the name")];
                let names = |note: &Option<String>, name: &str| {
                    note.as_ref().is_some_and(|note| note.contains(name))
                };
                if !names(&first, "Lamp") || !names(&after, name) {
                    wrong.push(format!(
                        "{before:?} {command}, {change}: {first:?}, {after:?}"
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}

/// Studio limits each value the files give an instance, and what it holds
/// instead is no edit of Studio's, whichever command sent the one before.
#[test]
fn a_limited_value_edited_again_is_no_conflict() -> Result<()> {
    let mut wrong = Vec::new();
    for commands in [["ps", "lon"], ["lon", "lon"], ["lon", "pl"], ["lon", "ps"]] {
        let fixture = day_fixture()?;
        let below = [
            ("lamp", "Lamp", "Folder", "root"),
            ("door", "Door", "Folder", "root"),
        ];
        let mut day = day_of(&fixture, &below)?;
        for (command, value) in commands.into_iter().zip(["more", "over"]) {
            day.edit_row(json!({
                "op": "set", "service": "ReplicatedStorage", "path": "lamp",
                "attrs": { LIMITED: value },
            }))?;
            let mut studio = day.studio.borrow_mut();
            let door = studio.nodes.get_mut("door").context("no such instance")?;
            door.attributes.insert("Other".into(), value.into());
            drop(studio);
            if let Err(error) = day.run(command) {
                wrong.push(format!("{commands:?} {command}: {error:#}"));
                break;
            }
            let held = ["Lamp", "Door"].map(|name| row_in_files(&day, "ReplicatedStorage", name));
            let [lamp, door] = held.map(|row| row.map(|row| row.map(|(_, held, _)| held)));
            let (lamp, door) = (lamp?.context("no lamp")?, door?.context("no door")?);
            if lamp[LIMITED] != value || command != "ps" && door["Other"] != value {
                wrong.push(format!("{commands:?} {command}: {lamp} {door}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}

/// A start that sends nothing gives the files what Studio changed, and not what Studio
/// made of a value it does not keep.
#[test]
fn a_start_that_only_takes_leaves_values_studio_does_not_keep() -> Result<()> {
    for (known, switches) in [
        (false, [false; 2]),
        (true, [false; 2]),
        (false, [true, false]),
        (true, [true, false]),
    ] {
        let fixture = day_fixture()?;
        let below = [
            ("lamp", "Lamp", "Folder", "root"),
            ("door", "Door", "Folder", "root"),
        ];
        let mut day = day_of(&fixture, &below)?;
        day.edit_row(json!({
            "op": "set", "service": "ReplicatedStorage", "path": "lamp",
            "attrs": { LIMITED: "more" },
        }))?;
        day.run("ps")?;
        day.tracker.lock_recover().switches = switches;
        if !known {
            day.bridge.verified_full_pushes.lock_recover().clear();
        }
        for command in ["lon", "pl"] {
            let mut studio = day.studio.borrow_mut();
            assert_eq!(studio.nodes["lamp"].attributes[LIMITED], "most");
            let mut new = studio.nodes["door"].clone();
            new.name = format!("After {command}");
            studio.nodes.insert(command.into(), new);
            drop(studio);
            day.run(command)?;
            let what = format!("{command}, known {known}, {switches:?}");
            let (_, lamp, _) =
                row_in_files(&day, "ReplicatedStorage", "Lamp")?.context("no lamp")?;
            assert_eq!(lamp[LIMITED], "more", "{what}");
            let new = format!("After {command}");
            assert!(
                row_in_files(&day, "ReplicatedStorage", &new)?.is_some(),
                "{what}"
            );
        }
    }
    Ok(())
}

#[test]
fn a_script_edited_after_its_save_is_missed_when_the_place_opens_again() -> Result<()> {
    let fixture = day_fixture()?;
    let mut day = Day::begin(&fixture, 1)?;
    let edit = |day: &Day, text: &str| {
        let shop = Node {
            name: "Shop".into(),
            class: "ModuleScript".into(),
            parent: Some("root".into()),
            source: Some(text.into()),
            value: None,
            attributes: BTreeMap::new(),
        };
        day.studio.borrow_mut().nodes.insert("shop".into(), shop);
    };
    edit(&day, "return 'saved'\n");
    day.save()?;
    edit(&day, "return 'pulled'\n");
    day.arm();
    crate::automation::runtime::pull_into_files(day.context, &json!({}), day.bridge, false)?;
    day.reopen()?;
    let shop = PathBuf::from("src/ReplicatedStorage/Shop.luau");
    let held = &synced_files(day.context, day.bridge)?.hashes;
    let saved = crate::system::files::sha256_hex(b"return 'saved'\n");
    assert_eq!(held.get(&shop), Some(&saved));
    let lost = super::super::open_place::lost_work(day.context, day.bridge)?;
    assert!(
        lost.as_synced && lost.paths.contains(&shop),
        "{:?}",
        lost.paths
    );
    for opened_it in [false, true] {
        let state = crate::automation::State::default();
        if opened_it {
            // The command that opened the place tells what it could not send.
            let sent = crate::automation::runtime::push_lost_work(
                day.context,
                &state,
                day.bridge,
                0.1,
                false,
            );
            let sent = sent.unwrap_or_else(|failure| panic!("{}", failure.0.m));
            assert_eq!(
                (&sent["ok"], &sent["note"]),
                (&json!(false), &json!(lost.told()))
            );
        }
        let notices = crate::daemon::fixture_request_notices(Default::default());
        for _ in 0..2 {
            crate::automation::runtime::tell_lost_work(day.context, &state, day.bridge)?;
        }
        let told = notices().into_iter().filter(|line| *line == lost.told());
        assert_eq!(told.count(), usize::from(!opened_it));
    }
    Ok(())
}

/// A place that Renium built opened without the latest work. The meshes load
/// while Studio still has them where the place was built with them.
#[test]
fn the_meshes_of_a_built_place_load_before_lost_work_is_sent_again() -> Result<()> {
    let fixture = day_fixture()?;
    let mut day = day_of(
        &fixture,
        &[
            ("rock", "Rock", "MeshPart", "root"),
            ("tool", "Tool", "ModuleScript", "root"),
        ],
    )?;
    day.edit_row(json!({
        "op": "set", "service": "ReplicatedStorage", "path": "rock",
        "props": { "MeshId": "rbxassetid://1" },
    }))?;
    day.save()?;
    let built = ["src", "instances"].map(PathBuf::from);
    let files = crate::snapshot::export::collect_publish_hashes(&day.root, &built)?;
    remember_place(&day.root, &day.place, &built, &files)?;
    day.reopen()?;
    fs::write(
        day.root.join("src/ReplicatedStorage/Tool.luau"),
        "return 'later'\n",
    )?;
    day.run("ps")?;
    day.reopen()?;
    let lost = super::super::open_place::lost_work(day.context, day.bridge)?;
    assert!(!lost.paths.is_empty());
    // A command waits for both channels of Studio.
    super::fixture_runtime(day.bridge, ("push-fixture", 1), day.tracker.clone());
    let _lease = day.bridge.activate_request_lease(Arc::new(
        crate::studio::bridge::BridgeRequestLease::new("push-fixture".into()),
    ))?;
    day.arm();
    {
        let mut tracker = day.tracker.lock_recover();
        tracker.asked.clear();
        // It takes an edit then.
        tracker.script = Some("");
    }
    let (tracker, loaded) = (day.tracker.clone(), std::rc::Rc::new(Cell::new(None)));
    let at_push = std::rc::Rc::clone(&loaded);
    super::MUTATION.with(|slot| {
        let mut slot = slot.borrow_mut();
        let send = slot.take().expect("the day takes pushes");
        *slot = Some(Box::new(move |bridge, request| {
            let asked = tracker.lock_recover().asked.clone();
            let loads = |step: &&String| step.starts_with("beginEditorTransaction");
            at_push.set(Some(asked.iter().filter(loads).count()));
            send(bridge, request)
        }));
    });
    // Nothing else stands in for what writes a mesh into a running Studio.
    crate::editor::native_roots::RECORDED_WRITES.set(Some(Vec::new()));
    let sent = crate::automation::runtime::automation_dispatch_managed(
        crate::automation::op::PUSH_LOST,
        day.context,
        &json!({}),
        &crate::automation::State::default(),
        day.bridge,
        0.1,
        false,
    );
    crate::editor::native_roots::RECORDED_WRITES.set(None);
    let sent = sent.unwrap_or_else(|failure| panic!("{}", failure.0.m));
    assert_eq!(loaded.get(), Some(1), "{sent}");
    Ok(())
}

/// A day whose files and Studio have these instances alone, a script with its
/// id as its text.
fn day_of<'a>(fixture: &'a Fixture, below: &[(&str, &str, &str, &str)]) -> Result<Day<'a>> {
    let day = Day::begin(fixture, 1)?;
    let mut nodes = day.studio.borrow().nodes.clone();
    nodes.retain(|_, node| node.parent.is_none());
    for (id, name, class, parent) in below {
        let node = Node {
            name: (*name).into(),
            class: (*class).into(),
            parent: Some((*parent).into()),
            source: (*class == "ModuleScript").then(|| format!("return '{id}'\n")),
            value: None,
            attributes: BTreeMap::new(),
        };
        nodes.insert((*id).into(), node);
    }
    day.studio.borrow_mut().nodes = nodes;
    day.pull(&[])?;
    Ok(day)
}

impl Day<'_> {
    /// Has the stores be as Renium wrote them before it cut them in blocks,
    /// which a project keeps until something in them changes.
    fn write_older_stores(&self) -> Result<()> {
        let stores = self.scopes.values().map(|[store, _]| self.root.join(store));
        for path in stores.filter(|path| path.is_file()) {
            let document = decode_settings_bytecode(&fs::read(&path)?)?;
            let older = crate::settings::bytecode::encode_settings_bytecode_v11(&document)?;
            fs::write(&path, older)?;
        }
        Ok(())
    }

    fn pull(&self, services: &[&str]) -> Result<String> {
        self.arm();
        let (answer, _) = crate::automation::runtime::pull_into_files(
            self.context,
            &json!({"services": services}),
            self.bridge,
            false,
        )?;
        Ok(answer.to_string())
    }

    /// Runs `pl` with the services it names, `ps` with the paths it names or
    /// `--replace-studio`, or `lon`, which takes Studio's side where only that
    /// may stand.
    fn run(&mut self, command: &str) -> Result<String> {
        if command == KNOWN {
            let mut tracker = self.tracker.lock_recover();
            (tracker.proves, tracker.checkpoint) = (true, true);
            return Ok(String::new());
        }
        if !self.tracker.lock_recover().proves {
            self.bridge.verified_full_pushes.lock_recover().clear();
        }
        self.run_next(command)
    }

    /// `run` of a command that finds what the one before it knows of Studio.
    fn run_next(&mut self, command: &str) -> Result<String> {
        let _lease = self.bridge.activate_request_lease(Arc::new(
            crate::studio::bridge::BridgeRequestLease::new("push-fixture".into()),
        ))?;
        self.arm();
        let mut words = command.split(' ');
        match words.next().unwrap_or_default() {
            "pl" => self.pull(&words.collect::<Vec<_>>()),
            "ps" => {
                let words = words.collect::<Vec<_>>();
                let (named, words) = match &words[..] {
                    ["-s", service] => (json!({ "services": [service] }), &[][..]),
                    words => (json!({}), words),
                };
                let mut args = automation_push_args(self.context, &named, false)?;
                let words = words.iter().copied();
                let (options, paths) = words.partition::<Vec<_>, _>(|word| word.starts_with("--"));
                args.replace_studio = options == ["--replace-studio"];
                args.changed_paths = paths.iter().map(|path| self.root.join(path)).collect();
                Ok(self.push(args, None, false)?.text)
            }
            _ => {
                let mut setup = self.start(writing_pair())?;
                if setup.error.is_some() {
                    let mut configuration = writing_pair();
                    let sides = setup.conflicts.iter();
                    let sides = sides.map(|conflict| Some((conflict.id.clone(), conflict.only?)));
                    configuration.decisions = sides.collect::<Option<_>>().context("a choice")?;
                    self.arm();
                    setup = self.start(configuration)?;
                }
                assert_eq!(setup.error, None);
                Ok(String::new())
            }
        }
    }

    /// Starts Live Sync, with `side` for all there is to decide.
    fn start_deciding(&mut self, side: ConflictSide) -> Result<()> {
        self.bridge.verified_full_pushes.lock_recover().clear();
        self.arm();
        let mut setup = self.start(writing_pair())?;
        if setup.error.is_some() {
            let mut configuration = writing_pair();
            let ids = setup.conflicts.iter().map(|conflict| conflict.id.clone());
            configuration.decisions = ids.map(|id| (id, side)).collect();
            self.arm();
            setup = self.start(configuration)?;
        }
        anyhow::ensure!(setup.error.is_none(), "{:?}", setup.error);
        Ok(())
    }

    /// Moves an instance in the files as `rbx mv` does.
    fn move_row(&self, id: &str, [from, into]: [&str; 2], parent: &str) -> Result<()> {
        self.edit_row(json!({
            "op": "move", "service": from, "path": id, "into": into, "parent": parent,
        }))
    }

    /// Edits the files as `rbx ba` does.
    fn edit_row(&self, mut op: Value) -> Result<()> {
        for name in ["path", "parent"] {
            if op[name]
                .as_str()
                .is_some_and(|id| ["root", "root2"].contains(&id))
            {
                op[name] = json!(super::super::sim::SERVICE_ID);
            }
        }
        let resolve = |service: &str| -> Result<_> {
            let [store, _] = self.scopes.get(service).context("no such service")?;
            Ok((self.root.join(store), service.to_string()))
        };
        crate::bytecode::add_batch::apply_store_batch(
            crate::bytecode::add_batch::parse_batch_ops(&json!([op]).to_string())?,
            &resolve,
            crate::bytecode::ScriptFiles::TakenIn,
            &crate::bytecode::target::MappedStores::default(),
            false,
            false,
        )?;
        Ok(())
    }

    /// Where the files and Studio have an instance below a service.
    fn stand(&self) -> Result<[BTreeSet<String>; 2]> {
        let files = self.places()?.into_iter();
        let files = files.filter(|place| place.len() > 1);
        Ok([
            files.map(|place| place.join("/")).collect(),
            self.places_there(),
        ])
    }

    /// Where Studio has them.
    fn places_there(&self) -> BTreeSet<String> {
        let studio = self.studio.borrow();
        let below = (studio.nodes.iter()).filter(|(_, node)| node.parent.is_some());
        below.map(|(id, _)| self.names_of_node(id)).collect()
    }

    fn names_of_node(&self, id: &String) -> String {
        let studio = self.studio.borrow();
        let above = |id: &&String| studio.nodes[*id].parent.as_ref();
        let names = std::iter::successors(Some(id), above);
        let mut names = names.map(|id| &*studio.nodes[id].name).collect::<Vec<_>>();
        names.reverse();
        names.join("/")
    }
}

#[test]
fn a_store_overwritten_in_place_is_merged_with_what_the_last_sync_left() -> Result<()> {
    for command in ["ps", "lon"] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("price", "Price", "StringValue", "root"),
                ("level", "Level", "StringValue", "root"),
            ],
        )?;
        let store = day.root.join(&day.scopes["ReplicatedStorage"][0]);
        let mut document = decode_settings_bytecode(&fs::read(&store)?)?;
        let price = (document.instances.iter_mut()).find(|row| row.settings_id == "price");
        (price.unwrap().properties).insert("Value".into(), json!("files"));
        // As a copy of the file over it does, which keeps the file itself.
        fs::write(&store, encode_settings_bytecode(&document)?)?;
        let edited = Some("studio".to_string());
        (day.studio.borrow_mut().nodes.get_mut("level").unwrap()).value = edited.clone();
        let told = day.run(command).map_err(|error| format!("{error:#}"));
        let studio = day.studio.borrow();
        let values = ["price", "level"].map(|id| studio.nodes[id].value.clone());
        assert_eq!(
            values,
            [Some("files".into()), edited],
            "{command}: {told:?}"
        );
    }
    Ok(())
}

#[test]
fn what_moved_out_of_a_lost_store_stays_where_it_is() -> Result<()> {
    for commands in [&["pl", "ps"][..], &["ps"], &["lon"]] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("shop", "Shop", "ModuleScript", "root"),
                ("price", "Price", "StringValue", "shop"),
                ("box", "Box", "Folder", "root2"),
            ],
        )?;
        let services = ["ReplicatedStorage", "ServerStorage"];
        day.move_row("shop", services, "box")?;
        fs::remove_file(day.root.join(&day.scopes[services[0]][0]))?;
        for command in commands {
            day.run(command)?;
        }
        let there = ["", "/Shop", "/Shop/Price"].map(|below| format!("ServerStorage/Box{below}"));
        let there = BTreeSet::from(there);
        assert_eq!(day.stand()?, [there.clone(), there], "{commands:?}");
    }
    Ok(())
}

/// Its last text is in the store that is gone alone, and no copy has it.
#[test]
fn a_script_both_sides_edited_is_a_conflict_where_the_files_moved_it_from_a_lost_store()
-> Result<()> {
    for command in ["pl", "ps"] {
        let fixture = day_fixture()?;
        let below = [
            ("shop", "Shop", "ModuleScript", "root"),
            ("price", "Price", "StringValue", "shop"),
            ("box", "Box", "Folder", "root2"),
        ];
        let mut day = day_of(&fixture, &below)?;
        let services = ["ReplicatedStorage", "ServerStorage"];
        day.move_row("shop", services, "box")?;
        let script = day.root.join("src/ServerStorage/Box/Shop/init.luau");
        fs::write(&script, "return 'file'\n")?;
        let text = Some("local a = 'studio'\nprint(a)\n".to_string());
        day.studio
            .borrow_mut()
            .nodes
            .get_mut("shop")
            .unwrap()
            .source = text;
        fs::remove_file(day.root.join(&day.scopes[services[0]][0]))?;
        let answer = day.run(command)?;
        let answer = serde_json::from_str::<Value>(&answer)?;
        let conflicts = answer["conflicts"].as_array().context("no conflict")?;
        let named = conflicts
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>();
        assert_eq!(named.len(), 1, "{command}: {answer}");
        assert!(
            named[0].contains("src/ServerStorage/Box/Shop/init.luau"),
            "{command}: {answer}"
        );
        let there = ["", "/Shop", "/Shop/Price"].map(|below| format!("ServerStorage/Box{below}"));
        assert_eq!(day.stand()?[0], BTreeSet::from(there), "{command}");
        assert_eq!(fs::read_to_string(&script)?, "return 'file'\n");
    }
    Ok(())
}

#[test]
fn a_reference_leads_to_what_changed_its_place_after_the_save_that_opens() -> Result<()> {
    let mut checks = Cases::default();
    for change in ["rename", "move", "across"] {
        for (side, after) in [("pl", "ps"), ("pl", "lon"), ("ps", "ps"), ("ps", "lon")] {
            checks.add(move |_| {
                let fixture = day_fixture()?;
                let below = [
                    ("thing", "Thing", "Folder", "root"),
                    ("box", "Box", "Folder", "root"),
                    ("box2", "Box", "Folder", "root2"),
                    ("refer", "Refer", "ObjectValue", "root2"),
                ];
                let mut day = day_of(&fixture, &below)?;
                let node = |day: &Day, id: &str, change: &dyn Fn(&mut Node)| {
                    change(day.studio.borrow_mut().nodes.get_mut(id).unwrap());
                };
                node(&day, "refer", &|refer| refer.value = Some("thing".into()));
                day.pull(&[])?;
                day.save()?;
                let [here, there] = ["ReplicatedStorage", "ServerStorage"];
                let (into, parent) = match change {
                    "across" => (there, "box2"),
                    _ => (here, "box"),
                };
                match (change, side) {
                    ("rename", "pl") => node(&day, "thing", &|thing| thing.name = "Named".into()),
                    ("rename", _) => day.edit_row(json!({
                        "op": "rename", "service": here, "path": "thing", "name": "Named",
                    }))?,
                    (_, "pl") => node(&day, "thing", &|thing| thing.parent = Some(parent.into())),
                    _ => day.move_row("thing", [here, into], parent)?,
                }
                day.run(side)?;
                let stood = day.stand()?;
                day.reopen()?;
                day.run(after)?;
                let said = format!("{change} {side} {after}");
                assert_eq!(day.stand()?, stood, "{said}");
                for side in day.references()? {
                    assert_eq!(side["refer"].as_deref(), Some("thing"), "{said}");
                }
                Ok(())
            });
        }
    }
    checks.run()
}

/// The path by which `holder` in ServerStorage refers to something.
fn path_of_reference(day: &Day<'_>, holder: &str) -> Result<Vec<String>> {
    let store = SettingsBytecode::read_file(&day.root.join(&day.scopes["ServerStorage"][0]))?;
    let mut rows = store.instances.iter();
    let row = rows.find(|row| row.name == holder).context("no holder")?;
    let path = row.properties["Value"]["pathSegments"].as_array();
    let path = path.context("no path")?.iter().filter_map(text);
    Ok(path.map(str::to_string).collect())
}

#[test]
fn a_store_that_came_back_from_studio_gives_references_its_places() -> Result<()> {
    for command in ["pl", "lon"] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("tool", "Tool", "Folder", "root"),
                ("box", "Box", "Folder", "root"),
                ("early", "Early", "ObjectValue", "root2"),
            ],
        )?;
        if let Some(early) = day.studio.borrow_mut().nodes.get_mut("early") {
            early.value = Some("tool".into());
        }
        day.pull(&[])?;
        let own = "ReplicatedStorage";
        day.move_row("tool", [own, own], "box")?;
        assert_eq!(path_of_reference(&day, "Early")?, [own, "Box", "Tool"]);
        fs::remove_file(day.root.join(&day.scopes[own][0]))?;
        day.run(command)?;
        assert_eq!(
            path_of_reference(&day, "Early")?,
            [own, "Tool"],
            "{command}"
        );
        assert_eq!(day.references()?[1]["early"].as_deref(), Some("tool"));
    }
    Ok(())
}

#[test]
fn a_reference_follows_what_studio_renamed_while_its_store_was_gone() -> Result<()> {
    // Another instance takes the old place in Studio, or none does.
    for taken in [true, false] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("top", "Top", "Folder", "root"),
                ("tool", "Tool", "Folder", "top"),
                ("early", "Early", "ObjectValue", "root2"),
            ],
        )?;
        (day.studio.borrow_mut().nodes.get_mut("early").unwrap()).value = Some("tool".into());
        day.pull(&[])?;
        {
            let mut studio = day.studio.borrow_mut();
            let [top, mut tool] = ["top", "tool"].map(|id| studio.nodes[id].clone());
            studio.nodes.get_mut("top").unwrap().name = "Now".into();
            if taken {
                tool.parent = Some("other".into());
                studio.nodes.insert("other".into(), top);
                studio.nodes.insert("another".into(), tool);
            }
        }
        fs::remove_file(day.root.join(&day.scopes["ReplicatedStorage"][0]))?;
        day.run("pl ReplicatedStorage")?;
        let place = path_of_reference(&day, "Early")?;
        assert_eq!(place, ["ReplicatedStorage", "Now", "Tool"], "{taken}");
    }
    Ok(())
}

#[test]
fn a_script_that_moved_to_a_service_without_its_store_keeps_its_references() -> Result<()> {
    for pull in ["pl", "pl ServerStorage"] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("some", "Some", "Folder", "root"),
                ("fold", "Fold", "Folder", "root2"),
                ("refer", "Refer", "ObjectValue", "root2"),
            ],
        )?;
        // Studio crashes with the script unsaved.
        let code = Node {
            name: "Code".into(),
            class: "ModuleScript".into(),
            parent: Some("fold".into()),
            value: None,
            attributes: BTreeMap::new(),
            source: Some("return 1\n".into()),
        };
        day.studio.borrow_mut().nodes.insert("code".into(), code);
        (day.studio.borrow_mut().nodes.get_mut("refer").unwrap()).value = Some("code".into());
        day.pull(&[])?;
        let store = day.root.join(&day.scopes["ReplicatedStorage"][0]);
        let held = fs::read(&store)?;
        fs::remove_file(&store)?;
        let source = day.root.join("src");
        fs::create_dir_all(source.join("ReplicatedStorage"))?;
        let was = source.join("ServerStorage/Fold");
        fs::rename(&was, source.join("ReplicatedStorage/Now"))?;
        day.reopen()?;
        day.run_next(pull)?;
        assert!(!was.exists(), "{pull}");
        if !store.is_file() {
            fs::write(&store, held)?;
        }
        day.run_next("lon")?;
        let place = path_of_reference(&day, "Refer")?;
        assert_eq!(place, ["ReplicatedStorage", "Now", "Code"], "{pull}");
        let studio = day.studio.borrow();
        assert_eq!(
            studio.nodes["refer"].value.as_deref(),
            Some("code"),
            "{pull}"
        );
    }
    Ok(())
}

#[test]
fn of_two_scripts_alike_in_a_renamed_folder_the_deleted_one_goes() -> Result<()> {
    for (above, command) in [("Folder", "ps"), ("ModuleScript", "ps"), ("Folder", "lon")] {
        let fixture = day_fixture()?;
        let rows = [
            ("b1", "Twin", above, "root"),
            ("b2", "Twin", above, "b1"),
            ("b3", "Zero", "ModuleScript", "b1"),
            ("b4", "Zero", "ModuleScript", "b2"),
        ];
        let mut day = day_of(&fixture, &rows)?;
        for (id, like) in [("b2", "b1"), ("b4", "b3")] {
            let nodes = &mut day.studio.borrow_mut().nodes;
            let source = nodes[like].source.clone();
            nodes.get_mut(id).unwrap().source = source;
        }
        day.pull(&[])?;
        let src = day.root.join("src/ReplicatedStorage");
        fs::remove_file(src.join("Twin/Twin/Zero.luau"))?;
        fs::rename(src.join("Twin"), src.join("Zoo"))?;
        day.run_next(command)?;
        let nodes = &day.studio.borrow().nodes;
        assert!(nodes.contains_key("b3"), "{above}, {command}");
        assert!(!nodes.contains_key("b4"), "{above}, {command}");
        assert!(src.join("Zoo/Zero.luau").exists(), "{above}, {command}");
    }
    Ok(())
}

/// The files removed a value that Studio refers to anew. Where the decisions
/// keep that reference the value comes back, with what it refers to itself.
#[test]
fn what_comes_back_for_a_reference_keeps_its_own() -> Result<()> {
    let mut wrong = Vec::new();
    let pulls: [Option<&[&str]>; 3] = [None, Some(&[]), Some(&["ReplicatedStorage"])];
    for (case, pulled) in (0..16).flat_map(|case| pulls.map(|pulled| (case, pulled))) {
        let [studio_renames, files_rename, edited, other] = [1, 2, 4, 8].map(|bit| case & bit != 0);
        let fixture = day_fixture()?;
        let day = day_of(
            &fixture,
            &[
                ("home", "Home", "Folder", "root"),
                ("tool", "Tool", "ModuleScript", "home"),
                ("link", "Link", "ObjectValue", "root2"),
                ("ring", "Ring", "ObjectValue", "home"),
                ("stay", "Stay", "ObjectValue", "root2"),
            ],
        )?;
        let refer = |day: &Day<'_>, holder: &str, to: &str| {
            let mut studio = day.studio.borrow_mut();
            studio.nodes.get_mut(holder).unwrap().value = Some(to.into());
        };
        refer(&day, "link", "tool");
        refer(&day, "stay", "tool");
        day.pull(&[])?;
        day.edit_row(json!({ "op": "remove", "service": "ServerStorage", "path": "link" }))?;
        refer(&day, "ring", "link");
        if studio_renames {
            day.studio.borrow_mut().nodes.get_mut("home").unwrap().name = "Yard".into();
        }
        if files_rename {
            day.edit_row(json!({ "op": "rename", "service": "ReplicatedStorage", "path": "tool", "name": "Axe" }))?;
        }
        if edited {
            let mut studio = day.studio.borrow_mut();
            studio
                .nodes
                .get_mut("link")
                .unwrap()
                .attributes
                .insert("K1".into(), "a1".into());
        }
        if let Some(services) = pulled {
            day.pull(services)?;
        }
        day.bridge.verified_full_pushes.lock_recover().clear();
        day.arm();
        let asked = day.start(writing_pair())?;
        let mut configuration = writing_pair();
        let side = |conflict: &Conflict| match conflict.detail.contains("Value refers to") || other
        {
            true => ConflictSide::Studio,
            false => ConflictSide::Editor,
        };
        configuration.decisions = asked
            .conflicts
            .iter()
            .map(|one| (one.id.clone(), side(one)))
            .collect();
        day.arm();
        let end = day.start(configuration)?.error;
        let held = ["Link", "Stay"]
            .map(|name| path_of_reference(&day, name).map_err(|error| error.to_string()));
        let tool = [
            ["Home", "Tool"],
            ["Yard", "Tool"],
            ["Home", "Axe"],
            ["Yard", "Axe"],
        ][case & 3];
        let expected = vec![
            "ReplicatedStorage".to_string(),
            tool[0].into(),
            tool[1].into(),
        ];
        let there = ["link", "stay"].map(|id| {
            let studio = day.studio.borrow();
            studio.nodes.get(id).and_then(|node| node.value.clone())
        });
        if held
            .iter()
            .any(|held| held.as_ref().ok() != Some(&expected))
            || there.iter().any(|there| there.as_deref() != Some("tool"))
            || asked.conflicts.len() > 2
            || end.is_some()
        {
            wrong.push(format!("{case} pulled {pulled:?} studio {studio_renames} files {files_rename} edited {edited} other {other}: {end:?} files {held:?} Studio {there:?}, asked {:?}", asked.conflicts.iter().map(|one| one.detail.clone()).collect::<Vec<_>>()));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}

/// The files moved a script out of a service, then its text went, and with it
/// the store of that service. Nothing tells whether the text was deleted: a push
/// leaves the script in Studio and names it, and its text comes back.
#[test]
fn a_text_that_went_beside_a_lost_store_is_named_and_comes_back() -> Result<()> {
    for pulled in [false, true] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("tool", "Tool", "ModuleScript", "root"),
                ("part", "Part", "Folder", "tool"),
            ],
        )?;
        day.pull(&[])?;
        day.move_row("tool", ["ReplicatedStorage", "ServerStorage"], "root2")?;
        if pulled {
            day.pull(&[])?;
        }
        let script = day.root.join("src/ServerStorage/Tool/init.luau");
        let text = fs::read_to_string(&script)?;
        fs::remove_file(&script)?;
        fs::remove_file(day.root.join(&day.scopes["ReplicatedStorage"][0]))?;
        let told = day.run("ps --replace-studio")?;
        let left = told.split("this push left alone (").nth(1);
        let left = left.and_then(|told| told.split(')').next());
        assert!(
            left.is_some_and(|left| left.contains("src/ServerStorage/Tool/init.luau")),
            "pulled {pulled}: {told}"
        );
        assert!(day.studio.borrow().nodes["tool"].source.is_some());
        day.run("pl ReplicatedStorage")?;
        day.run("lon")?;
        assert_eq!(fs::read_to_string(&script)?, text, "pulled {pulled}");
        assert!(day.studio.borrow().nodes["tool"].source.is_some());
    }
    Ok(())
}

/// The files moved a script into the service whose value refers to it while the
/// store it came from was gone, and a pull brought that one back. The value
/// names the script where it stands after a push.
#[test]
fn a_reference_follows_a_script_that_left_a_store_that_was_gone() -> Result<()> {
    let mut wrong = Vec::new();
    for case in 0..32 {
        let [started, renamed, above, pulled, replaces] =
            [1, 2, 4, 8, 16].map(|bit| case & bit != 0);
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("home", "Home", "ModuleScript", "root"),
                ("tool", "Tool", "ModuleScript", "home"),
                ("link", "Link", "ObjectValue", "root2"),
            ],
        )?;
        day.studio.borrow_mut().nodes.get_mut("link").unwrap().value = Some("tool".into());
        day.pull(&[])?;
        let src = day.root.join("src");
        fs::create_dir_all(src.join("ServerStorage"))?;
        fs::rename(
            src.join("ReplicatedStorage/Home/Tool.luau"),
            src.join("ServerStorage/Tool.luau"),
        )?;
        fs::remove_file(day.root.join(&day.scopes["ReplicatedStorage"][0]))?;
        if started {
            day.bridge.verified_full_pushes.lock_recover().clear();
            day.arm();
            day.start(writing_pair())?;
        }
        day.run("pl ReplicatedStorage")?;
        if above {
            for form in ["", ".luau"] {
                let [from, to] =
                    ["Home", "Yard"].map(|it| src.join(format!("ReplicatedStorage/{it}{form}")));
                if from.exists() {
                    fs::rename(from, to)?;
                }
            }
        }
        let name = if renamed { "Axe" } else { "Tool" };
        if renamed {
            fs::rename(
                src.join("ServerStorage/Tool.luau"),
                src.join("ServerStorage/Axe.luau"),
            )?;
        }
        if pulled {
            day.run("pl")?;
        }
        let sent = day.run(if replaces {
            "ps --replace-studio"
        } else {
            "ps"
        });
        let store = day.root.join(&day.scopes["ServerStorage"][0]);
        let store = SettingsBytecode::read_file(&store)?;
        let row = |name: &str| store.instances.iter().position(|row| row.name == name);
        let value = &store.instances[row("Link").context("no holder")?].properties["Value"];
        let own = row(name).context("no tool")? + 1;
        let leads = value["instanceIndex"] == own;
        let studio = day.studio.borrow();
        let tool = (studio.nodes.get("tool")).map(|node| (node.parent.clone(), node.name.clone()));
        let refers = studio.nodes["link"].value.clone();
        if !leads || refers.as_deref() != Some("tool") {
            wrong.push(format!("WRONG started {started} renamed {renamed} above {above} pulled {pulled} replaces {replaces}: {value} {own} Studio {refers:?} {tool:?} {}", sent.unwrap_or_else(|e| format!("{e:#}")).chars().take(500).collect::<String>()));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}

#[test]
fn a_script_that_a_decision_keeps_keeps_its_references() -> Result<()> {
    // Studio edited the script the files removed, or refers to it anew.
    for edited in [true, false] {
        let fixture = day_fixture()?;
        let day = day_of(
            &fixture,
            &[
                ("tool", "Tool", "ModuleScript", "root"),
                ("near", "Near", "ObjectValue", "root"),
                ("early", "Early", "ObjectValue", "root2"),
                ("late", "Late", "ObjectValue", "root2"),
            ],
        )?;
        let refer = |holder: &str| {
            let mut studio = day.studio.borrow_mut();
            studio.nodes.get_mut(holder).unwrap().value = Some("tool".into());
        };
        refer("near");
        refer("early");
        day.pull(&[])?;
        fs::remove_file(day.root.join("src/ReplicatedStorage/Tool.luau"))?;
        if edited {
            let mut studio = day.studio.borrow_mut();
            studio.nodes.get_mut("tool").unwrap().source = Some("return 2\n".into());
        } else {
            refer("late");
        }
        let before = day.studio.borrow().clone();
        day.arm();
        let asked = day.start(writing_pair())?;
        let mut configuration = writing_pair();
        let ids = asked.conflicts.iter().map(|conflict| conflict.id.clone());
        configuration.decisions = ids.map(|id| (id, ConflictSide::Studio)).collect();
        assert!(!configuration.decisions.is_empty());
        day.arm();
        assert_eq!(day.start(configuration)?.error, None);
        assert_eq!(*day.studio.borrow(), before, "edited: {edited}");
        let held = path_of_reference(&day, "Early")?;
        assert_eq!(held, ["ReplicatedStorage", "Tool"], "edited: {edited}");
        let store = day.root.join(&day.scopes["ReplicatedStorage"][0]);
        let store = SettingsBytecode::read_file(&store)?;
        let near = store.instances.iter().find(|row| row.name == "Near");
        let value = &near.context("no Near")?.properties["Value"];
        assert!(value.get("instanceIndex").is_some(), "{edited}: {value}");
    }
    Ok(())
}

#[test]
fn a_script_with_another_name_on_each_side_keeps_its_references_by_a_decision() -> Result<()> {
    let mut lost = Vec::new();
    for [again, renames] in [[false, false], [false, true], [true, false], [true, true]] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("tool", "Tool", "ModuleScript", "root"),
                ("early", "Early", "ObjectValue", "root2"),
            ],
        )?;
        let scripts = day.root.join("src/ReplicatedStorage");
        fs::rename(scripts.join("Tool.luau"), scripts.join("Other.luau"))?;
        let mut studio = day.studio.borrow_mut();
        studio.nodes.get_mut("tool").unwrap().name = "Named".into();
        studio.nodes.get_mut("early").unwrap().value = Some("tool".into());
        drop(studio);
        let mut answers = vec![day.run("pl")?];
        fs::remove_file(scripts.join("Other.luau"))?;
        if renames {
            day.edit_row(json!({
                "op": "rename", "service": "ServerStorage", "path": "early", "name": "Late",
            }))?;
        }
        if again {
            answers.push(day.run("pl")?);
        }
        day.start_deciding(ConflictSide::Studio)?;
        let held = day.studio.borrow().nodes["early"].value.clone();
        let refers = day.references()?;
        if held.as_deref() != Some("tool") {
            lost.push(format!("{again} {renames}: {refers:?} {answers:?}"));
        }
    }
    assert!(lost.is_empty(), "{}", lost.join("\n"));
    Ok(())
}

#[test]
fn a_reference_that_a_push_left_as_it_is_follows_what_studio_renamed() -> Result<()> {
    for command in ["pl", "lon"] {
        let own = "ReplicatedStorage";
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("tool", "Tool", "Folder", "root"),
                ("early", "Early", "ObjectValue", "root2"),
            ],
        )?;
        (day.studio.borrow_mut().nodes.get_mut("early").unwrap()).value = Some("tool".into());
        day.pull(&[])?;
        assert_eq!(path_of_reference(&day, "Early")?, [own, "Tool"]);
        (day.studio.borrow_mut().nodes.get_mut("tool").unwrap()).name = "Kit".into();
        fs::remove_file(day.root.join(&day.scopes[own][0]))?;
        day.run("ps --replace-studio")?;
        day.run(command)?;
        assert_eq!(path_of_reference(&day, "Early")?, [own, "Kit"], "{command}");
        let studio = day.studio.borrow();
        assert_eq!(studio.nodes["early"].value.as_deref(), Some("tool"));
    }
    Ok(())
}

#[test]
fn a_reference_whose_target_both_sides_renamed_is_no_conflict() -> Result<()> {
    for (command, holder) in [
        ("pl", "Early"),
        ("pl", "Late"),
        ("lon", "Early"),
        ("lon", "Late"),
    ] {
        let own = "ReplicatedStorage";
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("shop", "Shop", "Folder", "root"),
                ("tool", "Tool", "Folder", "shop"),
                ("early", "Early", "ObjectValue", "root2"),
            ],
        )?;
        (day.studio.borrow_mut().nodes.get_mut("early").unwrap()).value = Some("tool".into());
        day.pull(&[])?;
        day.edit_row(json!({"op": "rename", "service": own, "path": "shop", "name": "Store"}))?;
        let late =
            json!({"op": "rename", "service": "ServerStorage", "path": "early", "name": holder});
        if holder == "Late" {
            day.edit_row(late)?;
        }
        assert_eq!(path_of_reference(&day, holder)?, [own, "Store", "Tool"]);
        (day.studio.borrow_mut().nodes.get_mut("tool").unwrap()).name = "Kit".into();
        let answer = day.run(command)?;
        let path = path_of_reference(&day, holder)?;
        assert_eq!(path, [own, "Store", "Kit"], "{command} {holder}: {answer}");
        let answer = day.run_next("ps")?;
        assert_eq!(path_of_reference(&day, holder)?, path, "{answer}");
        let studio = day.studio.borrow();
        assert_eq!(studio.nodes["early"].value.as_deref(), Some("tool"));
        assert_eq!(
            studio.nodes["shop"].name, "Store",
            "{command} {holder}: {answer}"
        );
    }
    Ok(())
}

#[test]
fn what_a_number_tells_from_its_namesake_keeps_its_name_when_its_file_moves() -> Result<()> {
    let mut checks = Cases::default();
    for (class, holds) in [
        ("Folder", true),
        ("ModuleScript", true),
        ("ModuleScript", false),
    ] {
        // What stands where it goes comes before it, after it, or is not there.
        for (into, there) in [
            ("ServerStorage", None),
            ("ReplicatedStorage/Pack", None),
            ("ReplicatedStorage/Pack", Some("a")),
            ("ReplicatedStorage/Pack", Some("z")),
        ] {
            for commands in [&["ps"][..], &["lon"], &["pl", "ps"]] {
                checks.add(move |wrong| {
                    let fixture = day_fixture()?;
                    let mut below = vec![
                        ("pack", "Pack", "Folder", "root"),
                        ("one", "Box", class, "root"),
                        ("two", "Box", class, "root"),
                    ];
                    if holds {
                        below.push(("first", "Tool", "ModuleScript", "one"));
                        below.push(("second", "Tool", "ModuleScript", "two"));
                        below.push(("mark", "Mark", "Folder", "two"));
                    }
                    if let Some(there) = there {
                        below.push((there, "Box", class, "pack"));
                        below.push(("held", "Tool", "ModuleScript", there));
                    }
                    let mut day = day_of(&fixture, &below)?;
                    let kind = if class == "Folder" || holds {
                        ""
                    } else {
                        ".luau"
                    };
                    let own = day.root.join("src/ReplicatedStorage");
                    let into = day.root.join("src").join(into);
                    fs::create_dir_all(&into)?;
                    let name = format!("Box_2{kind}");
                    fs::rename(own.join(&name), into.join(&name))?;
                    let mut wanted = day.studio.borrow().nodes.clone();
                    let parent = if into.ends_with("Pack") {
                        "pack"
                    } else {
                        "root2"
                    };
                    wanted.get_mut("two").context("no such row")?.parent = Some(parent.into());
                    let mut answers = Vec::new();
                    for command in commands {
                        answers.push(format!("{:?}", day.run(command)));
                    }
                    let is_there = day.studio.borrow().nodes == wanted;
                    let [files, studio] = day.stand()?;
                    let texts = day.scripts()?;
                    let texts = texts
                        .iter()
                        .map(|path| fs::read_to_string(day.root.join(path)));
                    let texts = texts.collect::<io::Result<BTreeSet<_>>>()?;
                    let own = wanted.values().filter_map(|node| node.source.clone());
                    if !is_there || files != studio || texts != own.collect() {
                        let nodes = &day.studio.borrow().nodes;
                        let rows = nodes.iter().filter_map(|(id, node)| {
                            Some(format!("{id}={} in {}", node.name, node.parent.as_deref()?))
                        });
                        let rows = rows.collect::<Vec<_>>();
                        wrong.push(format!(
                            "{class} {holds} {parent} {there:?} {commands:?}: {rows:?} {:?} {files:?} {answers:?}",
                            day.scripts()?
                        ));
                    }
                    Ok(())
                });
            }
        }
    }
    checks.run()
}

#[test]
fn a_new_reference_of_studio_follows_what_the_files_moved_to_its_service() -> Result<()> {
    for by_folder in [true, false] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("kit", "Kit", "ModuleScript", "root"),
                ("tool", "Tool", "Folder", "kit"),
                ("late", "Late", "ObjectValue", "root2"),
            ],
        )?;
        day.pull(&[])?;
        if by_folder {
            let [from, into] = ["ReplicatedStorage", "ServerStorage"]
                .map(|service| day.root.join("src").join(service).join("Kit"));
            fs::create_dir_all(into.parent().context("a script has a folder")?)?;
            fs::rename(from, into)?;
        } else {
            day.move_row("kit", ["ReplicatedStorage", "ServerStorage"], "root2")?;
        }
        (day.studio.borrow_mut().nodes.get_mut("late").unwrap()).value = Some("tool".into());
        let answer = day.run("lon")?;
        for side in day.references()? {
            let target = side["late"].as_deref();
            assert_eq!(target, Some("tool"), "by folder: {by_folder}: {answer}");
        }
    }
    Ok(())
}

/// The files move a folder to another service, where a new folder in it stands
/// before one of its name that Studio has already. Their ids are in that order, as
/// this Studio has its siblings in the order of their ids.
#[test]
fn a_script_in_a_namesake_goes_along_to_another_service() -> Result<()> {
    let mut checks = Cases::default();
    for command in ["ps", "lon"] {
        for is_script in [false, true] {
            for goes_to in [None, Some("held"), Some("root2"), Some("kit"), Some("tool")] {
                for changed in ["held", "note"] {
                    checks.add(move |_| {
                    let fixture = day_fixture()?;
                    let class = ["Folder", "ModuleScript"][usize::from(is_script)];
                    let below = [
                        ("far", "Far", "ObjectValue", "root"),
                        ("near", "Near", "ObjectValue", "root2"),
                        ("note", "Note", "StringValue", "root"),
                        ("kit", "Kit", class, "root"),
                        ("held", "Part", "StringValue", "kit"),
                        ("late", "Late", "ModuleScript", "held"),
                    ];
                    let held = 5 + usize::from(goes_to.is_some());
                    let mut day = day_of(&fixture, &below[..held])?;
                    for id in ["far", "near"] {
                        let mut studio = day.studio.borrow_mut();
                        studio.nodes.get_mut(id).context("a new day has it")?.value = Some("held".into());
                    }
                    day.pull(&[])?;
                    day.move_row("kit", ["ReplicatedStorage", "ServerStorage"], "root2")?;
                    let own = "ServerStorage";
                    for op in [
                        json!({ "op": "add", "service": own, "parent": "kit", "name": "Part", "class": "Folder", "id": "first" }),
                        json!({ "op": "add", "service": own, "parent": "first", "name": "Tool", "class": "ModuleScript", "id": "tool" }),
                    ] {
                        day.edit_row(op)?;
                    }
                    for parent in ["root2", "kit"] {
                        day.move_row("held", [own, own], parent)?;
                    }
                    if let Some(parent) = goes_to {
                        day.move_row("late", [own, own], parent)?;
                    }
                    let mut studio = day.studio.borrow_mut();
                    let node = studio.nodes.get_mut(changed).context("Studio has it")?;
                    node.value = Some("5".into());
                    drop(studio);
                    let files = day.scripts()?;
                    for file in &files {
                        fs::write(day.root.join(file), format!("return '{}'\n", file.display()))?;
                    }
                    let case = format!("{command}, {is_script}, {goes_to:?}, {changed}");
                    let answer = day.run_next(command).with_context(|| case.clone())?;
                    assert_eq!(day.scripts()?, files, "{case}: {answer}");
                    for file in &files {
                        let text = fs::read_to_string(day.root.join(file))?;
                        assert_eq!(text, format!("return '{}'\n", file.display()), "{case}");
                    }
                    let studio = day.studio.borrow();
                    let texts = studio.nodes.values().filter_map(|node| node.source.clone());
                    let texts = texts.collect::<BTreeSet<_>>();
                    let sent = files.iter().map(|file| format!("return '{}'\n", file.display()));
                    assert_eq!(texts, sent.collect(), "{case}: {answer}");
                    drop(studio);
                    for side in day.references()? {
                        for id in ["far", "near"] {
                            assert_eq!(side[id].as_deref(), Some("held"), "{case}, {id}: {answer}");
                        }
                    }
                    Ok(())
                });
                }
            }
        }
    }
    checks.run()
}

#[test]
fn a_new_reference_of_the_files_follows_what_studio_moved() -> Result<()> {
    let fixture = day_fixture()?;
    let mut day = day_of(
        &fixture,
        &[
            ("tool", "Tool", "Folder", "root"),
            ("box", "Box", "Folder", "root"),
            ("near", "Near", "Folder", "root2"),
        ],
    )?;
    let own = "ReplicatedStorage";
    let store = day.root.join(&day.scopes["ServerStorage"][0]);
    let mut document = SettingsBytecode::read_file(&store)?;
    let mut late =
        SettingsBytecodeInstance::new("late".into(), "Late".into(), "ObjectValue".into(), Some(0));
    let tool = json!({
        "_type": "Ref", "settingsId": "tool", "pathOrdinals": [1, 1], "pathSegments": [own, "Tool"],
    });
    late.properties.insert("Value".into(), tool);
    document.instances.push(late);
    document.write_file(&store)?;
    if let Some(tool) = day.studio.borrow_mut().nodes.get_mut("tool") {
        tool.parent = Some("box".into());
    }
    day.run("lon")?;
    assert_eq!(path_of_reference(&day, "Late")?, [own, "Box", "Tool"]);
    let studio = day.studio.borrow();
    let late = studio.nodes.values().find(|node| node.name == "Late");
    assert_eq!(late.context("no Late")?.value.as_deref(), Some("tool"));
    Ok(())
}

#[test]
fn a_script_that_lost_its_children_empties_no_lost_store() -> Result<()> {
    for command in ["ps", "lon"] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("tool", "Tool", "ModuleScript", "root"),
                ("parts", "Parts", "Folder", "tool"),
                ("grip", "Grip", "ModuleScript", "parts"),
                ("rest", "Rest", "Folder", "root"),
                ("box", "Box", "Folder", "root2"),
            ],
        )?;
        day.move_row("parts", ["ReplicatedStorage", "ServerStorage"], "box")?;
        let scripts = day.root.join("src/ReplicatedStorage");
        fs::create_dir_all(scripts.join("Tool"))?;
        fs::rename(scripts.join("Tool.luau"), scripts.join("Tool/init.luau"))?;
        fs::remove_file(day.root.join(&day.scopes["ReplicatedStorage"][0]))?;
        day.run(command)?;
        let there = [
            "ReplicatedStorage/Rest",
            "ReplicatedStorage/Tool",
            "ServerStorage/Box",
            "ServerStorage/Box/Parts",
            "ServerStorage/Box/Parts/Grip",
        ];
        let [_, studio] = day.stand()?;
        assert_eq!(studio, there.map(str::to_string).into(), "{command}");
    }
    Ok(())
}

#[test]
fn what_may_have_moved_into_a_lost_store_is_kept() -> Result<()> {
    let fixture = day_fixture()?;
    let mut day = day_of(
        &fixture,
        &[
            ("tool", "Tool", "ModuleScript", "root2"),
            ("level", "Level", "StringValue", "tool"),
        ],
    )?;
    day.move_row("tool", ["ServerStorage", "ReplicatedStorage"], "root")?;
    fs::remove_file(day.root.join(&day.scopes["ReplicatedStorage"][0]))?;
    let answer = day.run("pl")?;
    assert!(
        answer.contains("Back in the files") && answer.contains("ServerStorage/Tool"),
        "{answer}"
    );
    day.run("ps")?;
    for side in day.stand()? {
        let tool = side.iter().filter(|place| place.ends_with("Storage/Tool"));
        assert_eq!(tool.count(), 1, "{side:?}");
        assert!(
            side.iter()
                .any(|place| place.ends_with("Storage/Tool/Level"))
        );
    }
    Ok(())
}

/// The push is for the other service alone, so the script that left is all it takes from
/// this one.
#[test]
fn what_went_with_a_lost_store_stays_when_a_script_leaves_its_service() -> Result<()> {
    let of_one = "ps instances/ServerStorage.renium src/ServerStorage";
    let commands = [
        of_one,
        "ps -s ServerStorage",
        "ps src/ServerStorage",
        "ps",
        "lon",
    ];
    // A push that knows what Studio holds looks at every service.
    let commands = commands.map(|command| [false, true].map(|known| (command, known)));
    for (command, known) in commands.into_iter().flatten() {
        for gone in [&["Shop.luau"][..], &["Shop.luau", "Box/Bag/init.luau"], &[]] {
            let fixture = day_fixture()?;
            let mut day = day_of(
                &fixture,
                &[
                    ("shop", "Shop", "ModuleScript", "root"),
                    ("box", "Box", "Folder", "root"),
                    ("tool", "Tool", "ModuleScript", "box"),
                    ("bag", "Bag", "ModuleScript", "box"),
                    ("coin", "Coin", "ModuleScript", "bag"),
                    ("level", "Level", "StringValue", "root"),
                    ("sign", "Sign", "ObjectValue", "root2"),
                ],
            )?;
            (day.studio.borrow_mut().nodes.get_mut("sign").unwrap()).value = Some("bag".into());
            if known {
                day.run(KNOWN)?;
            }
            day.run("pl")?;
            let texts = |day: &Day<'_>| {
                let studio = day.studio.borrow();
                ["shop", "bag", "coin"].map(|id| studio.nodes.get(id).map(|it| it.source.clone()))
            };
            let before = texts(&day);
            let source = day.root.join("src/ReplicatedStorage");
            fs::create_dir_all(day.root.join("src/ServerStorage"))?;
            fs::rename(
                source.join("Box/Tool.luau"),
                day.root.join("src/ServerStorage/Tool.luau"),
            )?;
            fs::remove_file(day.root.join(&day.scopes["ReplicatedStorage"][0]))?;
            for file in gone {
                fs::remove_file(source.join(file))?;
            }
            for (round, command) in [command, "ps", of_one].into_iter().enumerate() {
                let what = format!("{command} {known} {gone:?} {round}");
                if round > 0 {
                    let tool = day.root.join("src/ServerStorage/Tool.luau");
                    fs::write(tool, format!("return {round}\n"))?;
                }
                day.run(command).context(what.clone())?;
                let [_, studio] = day.stand()?;
                assert!(studio.contains("ServerStorage/Tool"), "{what}: {studio:?}");
                assert!(
                    studio.contains("ReplicatedStorage/Level"),
                    "{what}: {studio:?}"
                );
                assert_eq!(texts(&day), before, "{what}: {studio:?}");
            }
        }
    }
    Ok(())
}

/// The files move a script to another service, where its namesake stands behind it
/// by now and goes by another file than in Studio.
#[test]
fn a_script_moved_before_its_namesake_leaves_that_its_text() -> Result<()> {
    for command in ["ps", "lon"] {
        let (script, folder) = ("ModuleScript", "Folder");
        for (is_new, class, parent) in [
            (false, script, "root2"),
            (true, script, "root2"),
            (false, script, "box"),
            (false, folder, "root2"),
        ] {
            let fixture = day_fixture()?;
            let rows = [
                ("moved", "Main", class, "root"),
                ("its part", "Part", script, "moved"),
                ("note", "Note", "StringValue", "root"),
                ("box", "Box", "Folder", "root2"),
                ("sign", "Sign", "StringValue", "root2"),
                ("own", "Main", class, parent),
                ("part", "Part", script, "own"),
            ];
            let mut day = day_of(&fixture, &rows[..rows.len() - 2 * usize::from(is_new)])?;
            day.pull(&[])?;
            day.move_row("moved", ["ReplicatedStorage", "ServerStorage"], parent)?;
            day.edit_row(match is_new {
                true => json!({
                    "op": "add", "service": "ServerStorage", "parent": parent,
                    "name": "Main", "class": class, "id": "own",
                }),
                false => json!({
                    "op": "move", "service": "ServerStorage", "path": "own", "parent": parent,
                }),
            })?;
            for id in ["note", "sign"] {
                let mut studio = day.studio.borrow_mut();
                let node = studio.nodes.get_mut(id).context("Studio has it")?;
                node.value = Some("5".into());
            }
            let text = |file: &str| format!("return '{file}'\n");
            let files = day.scripts()?;
            for file in &files {
                fs::write(day.root.join(file), text(&file.display().to_string()))?;
            }
            let case = format!("{command}, {is_new}, {class}, {parent}");
            let answer = day.run_next(command).with_context(|| case.clone())?;
            assert_eq!(day.scripts()?, files, "{case}: {answer}");
            for file in &files {
                let held = fs::read_to_string(day.root.join(file))?;
                assert_eq!(held, text(&file.display().to_string()), "{case}");
            }
            let studio = day.studio.borrow();
            let texts = studio.nodes.values().filter_map(|node| node.source.clone());
            let sent = files.iter().map(|file| text(&file.display().to_string()));
            assert_eq!(
                texts.collect::<BTreeSet<_>>(),
                sent.collect(),
                "{case}: {answer}"
            );
        }
    }
    Ok(())
}

/// The files moved scripts to a service whose store is away, and only the store
/// they left still tells what they are.
#[test]
fn an_edit_waits_for_the_store_that_scripts_moved_to() -> Result<()> {
    for command in ["ps", "lon"] {
        let fixture = day_fixture()?;
        let rows = [
            ("box", "Box", "Folder", "root"),
            ("tool", "Tool", "ModuleScript", "box"),
            ("part", "Part", "ModuleScript", "tool"),
            ("note", "Note", "StringValue", "root"),
            ("sign", "Sign", "StringValue", "root2"),
        ];
        let mut day = day_of(&fixture, &rows)?;
        let price = BTreeMap::from([("Price".to_string(), "5".to_string())]);
        let give = |day: &Day<'_>| {
            let mut studio = day.studio.borrow_mut();
            let tool = studio.nodes.get_mut("tool").context("Studio has it")?;
            tool.attributes.clone_from(&price);
            anyhow::Ok(())
        };
        give(&day)?;
        day.pull(&[])?;
        let [left, store] = ["ReplicatedStorage", "ServerStorage"]
            .map(|service| day.root.join(&day.scopes[service][0]));
        fs::create_dir_all(day.root.join("src/ServerStorage"))?;
        fs::rename(
            day.root.join("src/ReplicatedStorage/Box"),
            day.root.join("src/ServerStorage/Box"),
        )?;
        let away = fs::read(&store)?;
        fs::remove_file(&store)?;
        day.studio.borrow_mut().nodes.remove("part");

        let rename = json!({
            "op": "rename", "service": "ReplicatedStorage", "path": "note", "name": "Other",
        });
        let held = fs::read(&left)?;
        let refused = day.edit_row(rename.clone()).unwrap_err();
        let refused = format!("{refused:#}");
        assert!(
            refused.contains("moved into a service whose store is gone"),
            "{refused}"
        );
        assert!(refused.contains("ServerStorage.renium"), "{refused}");
        assert_eq!(fs::read(&left)?, held);
        let other = left.with_file_name("Workspace.renium");
        crate::automation::reconcile::locked_in_line(&[&other], || Ok(()))?;

        fs::write(&store, away)?;
        day.edit_row(rename)?;
        let answer = day.run_next(command).context(command)?;
        let studio = day.studio.borrow();
        let named = |name: &str| studio.nodes.values().find(|node| node.name == name);
        assert!(named("Part").is_none(), "{command}: {answer}");
        assert!(named("Other").is_some(), "{command}: {answer}");
        let tool = named("Tool").context("Studio keeps the script")?;
        assert_eq!(tool.attributes, price, "{command}: {answer}");
    }
    Ok(())
}

#[test]
fn a_push_of_one_script_makes_no_new_store_where_its_own_is_lost() -> Result<()> {
    for script in ["Shop", "New"] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("shop", "Shop", "ModuleScript", "root"),
                ("level", "Level", "StringValue", "root"),
            ],
        )?;
        let store = day.root.join(&day.scopes["ReplicatedStorage"][0]);
        fs::remove_file(&store)?;
        let file = format!("src/ReplicatedStorage/{script}.luau");
        fs::write(day.root.join(&file), "return 5\n")?;
        day.run(&format!("ps {file}"))?;
        assert!(!store.exists(), "{script}");
        {
            let studio = day.studio.borrow();
            let mut scripts = studio.nodes.values().filter(|node| node.name == script);
            assert!(
                scripts.all(|node| node.source.as_deref() == Some("return 5\n")),
                "{script}"
            );
        }
        day.run("ps")?;
        let [_, studio] = day.stand()?;
        for place in ["Level", script] {
            let place = format!("ReplicatedStorage/{place}");
            assert!(studio.contains(&place), "{script}: {studio:?}");
        }
    }
    Ok(())
}

#[test]
fn what_a_lost_store_had_below_one_that_moved_out_of_it_stays_in_studio() -> Result<()> {
    for command in ["ps", "lon"] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("box", "Box", "Folder", "root"),
                ("tool", "Tool", "ModuleScript", "box"),
                ("level", "Level", "StringValue", "tool"),
                ("shelf", "Shelf", "Folder", "root2"),
            ],
        )?;
        let text = day.studio.borrow().nodes["tool"].source.clone();
        day.move_row("tool", ["ReplicatedStorage"; 2], "root")?;
        day.move_row("box", ["ReplicatedStorage", "ServerStorage"], "shelf")?;
        fs::remove_file(day.root.join(&day.scopes["ReplicatedStorage"][0]))?;
        fs::remove_dir_all(day.root.join("src/ReplicatedStorage"))?;
        day.run(command)?;
        let [_, studio] = day.stand()?;
        assert!(
            studio.contains("ServerStorage/Shelf/Box")
                && studio.iter().any(|place| place.ends_with("/Tool/Level")),
            "{command}: {studio:?}"
        );
        let studio = day.studio.borrow();
        assert_eq!(studio.nodes["tool"].source, text, "{command}");
    }
    Ok(())
}

#[test]
fn what_studio_put_into_a_folder_the_files_moved_stands_once() -> Result<()> {
    for command in ["ps", "lon"] {
        for (pulls, renames) in [(false, false), (true, false), (true, true)] {
            let fixture = day_fixture()?;
            let mut day = day_of(
                &fixture,
                &[
                    ("box", "Box", "Folder", "root2"),
                    ("held", "Held", "Folder", "root2"),
                    ("tool", "Tool", "ModuleScript", "root2"),
                    ("grip", "Grip", "ModuleScript", "tool"),
                ],
            )?;
            day.move_row("held", ["ServerStorage"; 2], "box")?;
            if pulls {
                day.run("pl")?;
            }
            let scripts = day.root.join("src/ServerStorage");
            if renames {
                fs::rename(scripts.join("Tool"), scripts.join("Kit"))?;
            }
            let mut new = day.studio.borrow().nodes["grip"].clone();
            for parent in ["held", "tool"] {
                (new.name, new.parent) = (format!("New {parent}"), Some(parent.into()));
                (day.studio.borrow_mut().nodes).insert(format!("new {parent}"), new.clone());
            }
            let answer = day.run_next(command)?;
            let studio = day.studio.borrow();
            let mut stand = studio
                .nodes
                .values()
                .map(|node| (&*node.name, node.parent.as_deref()));
            let new = stand.clone().filter(|(name, _)| name.starts_with("New"));
            assert_eq!(
                (
                    new.collect::<BTreeSet<_>>(),
                    stand.clone().count(),
                    stand.find(|(name, _)| *name == "Held")
                ),
                (
                    BTreeSet::from([("New held", Some("held")), ("New tool", Some("tool"))]),
                    8,
                    Some(("Held", Some("box")))
                ),
                "{command}, pulls {pulls}, renames {renames}: {answer}"
            );
        }
    }
    Ok(())
}

/// Puts each of `moves` below its second in Studio.
fn studio_moves(day: &Day<'_>, moves: &[[&str; 2]]) {
    let mut studio = day.studio.borrow_mut();
    for [id, parent] in moves {
        studio.nodes.get_mut(*id).unwrap().parent = Some(parent.to_string());
    }
}

#[test]
fn what_goes_back_to_its_service_goes_above_what_it_holds_now() -> Result<()> {
    let below = [
        ("kit", "Kit", "Folder", "root"),
        ("bag", "Bag", "Folder", "kit"),
        ("box", "Box", "Folder", "bag"),
        ("shelf", "Shelf", "Folder", "root2"),
    ];
    for side in [None, Some(ConflictSide::Studio), Some(ConflictSide::Editor)] {
        let fixture = day_fixture()?;
        let mut day = day_of(&fixture, &below)?;
        studio_moves(&day, &[["box", "shelf"], ["kit", "box"]]);
        day.edit_row(json!({ "op": "remove", "service": "ServerStorage", "path": "shelf" }))?;
        let Some(side) = side else {
            let answer = day.run("pl")?;
            assert!(answer.contains(r#""ok":true"#), "{answer}");
            continue;
        };
        let answer = day.run("ps")?;
        assert!(answer.contains("puts it back under"), "{answer}");
        day.start_deciding(side)?;
        let [files, studio] = day.stand()?;
        assert_eq!(files, studio, "{side:?}");
        for name in ["/Kit", "/Bag", "/Box"] {
            let stands = files.iter().filter(|place| place.ends_with(name));
            assert_eq!(stands.count(), 1, "{side:?}: {files:?}");
        }
    }
    Ok(())
}

/// The files rename a folder, or move one into it, while Studio moves that
/// folder to another service: both stand, and no side is asked.
#[test]
fn what_studio_moved_to_another_service_takes_the_files_edits_along() -> Result<()> {
    let below = [
        ("home", "Home", "Folder", "root"),
        ("door", "Door", "Folder", "home"),
        ("lamp", "Lamp", "Folder", "home"),
        ("hall", "Hall", "Folder", "root2"),
        ("pin", "Pin", "ModuleScript", "hall"),
    ];
    let mut wrong = Vec::new();
    for command in ["ps", "lon"] {
        for case in ["renamed", "renamed below", "moved into it"] {
            let fixture = day_fixture()?;
            let mut day = day_of(&fixture, &below)?;
            let service = "ReplicatedStorage";
            let rename =
                |id: &str| json!({ "op": "rename", "service": service, "path": id, "name": "New" });
            let places = match case {
                "renamed" => {
                    day.edit_row(rename("home"))?;
                    ["Hall/New", "Hall/New/Door", "Hall/New/Lamp", "Hall/Pin"]
                }
                "renamed below" => {
                    day.edit_row(rename("door"))?;
                    ["Hall/Home", "Hall/Home/New", "Hall/Home/Lamp", "Hall/Pin"]
                }
                _ => {
                    day.move_row("pin", ["ServerStorage", service], "door")?;
                    [
                        "Hall/Home",
                        "Hall/Home/Door",
                        "Hall/Home/Lamp",
                        "Hall/Home/Door/Pin",
                    ]
                }
            };
            studio_moves(&day, &[["home", "hall"]]);
            let mut answer = day.run_next(command)?;
            if command == "ps" {
                // A push leaves to the next pull what Studio did.
                answer = day.run_next("pl")?;
            }
            let places = places.iter().chain(["Hall"].iter());
            let expected = places
                .map(|place| format!("ServerStorage/{place}"))
                .collect::<BTreeSet<_>>();
            let [files, studio] = day.stand()?;
            let stands = |side: &BTreeSet<String>| *side == expected;
            if !stands(&files) || !stands(&studio) {
                wrong.push(format!(
                    "{command}, {case}: {files:?}, {studio:?}, {answer}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}

#[test]
fn what_both_sides_moved_into_one_another_by_another_service_is_asked_about() -> Result<()> {
    let below = [
        ("home", "Home", "Folder", "root"),
        ("door", "Door", "Folder", "home"),
        ("room", "Room", "Folder", "root"),
        ("pin", "Pin", "Folder", "root"),
        ("hall", "Hall", "Folder", "root2"),
        ("wall", "Wall", "Folder", "hall"),
        ("junk", "Junk", "Folder", "root2"),
    ];
    let services = ["ReplicatedStorage", "ServerStorage"];
    for other in [ConflictSide::Studio, ConflictSide::Editor] {
        for command in ["pl", "ps"] {
            let fixture = day_fixture()?;
            let mut day = day_of(&fixture, &below)?;
            match other {
                ConflictSide::Studio => {
                    studio_moves(&day, &[["room", "door"]]);
                    day.move_row("door", services, "wall")?;
                    day.move_row("hall", [services[1], services[0]], "room")?;
                }
                ConflictSide::Editor => {
                    studio_moves(&day, &[["door", "wall"], ["hall", "room"], ["pin", "junk"]]);
                    day.move_row("room", [services[0]; 2], "door")?;
                    day.edit_row(
                        json!({ "op": "remove", "service": services[1], "path": "junk" }),
                    )?;
                }
            }
            if command == "pl" {
                let answer = day.run(command)?;
                assert!(answer.contains(r#""ok":true"#), "{answer}");
                continue;
            }
            let before = day.stand()?;
            let answer = day.run(command)?;
            assert!(answer.contains("cannot be chosen"), "{other:?}: {answer}");
            assert_eq!(day.stand()?, before, "{other:?}");
            day.start_deciding(other)?;
            let [files, studio] = day.stand()?;
            assert_eq!(files, studio, "{other:?}");
            for name in ["/Home", "/Door", "/Room", "/Hall", "/Wall"] {
                let stands = files.iter().filter(|place| place.ends_with(name));
                assert_eq!(stands.count(), 1, "{other:?}: {files:?}");
            }
        }
    }
    Ok(())
}

/// The files and Studio each moved something into the same folder of another
/// service, which the files moved into what Studio put there.
#[test]
fn what_both_sides_moved_to_one_place_is_settled_by_the_decisions() -> Result<()> {
    let below = [
        ("home", "Home", "Folder", "root"),
        ("door", "Door", "Folder", "home"),
        ("lamp", "Lamp", "Folder", "home"),
        ("hall", "Hall", "Folder", "root2"),
        ("junk", "Junk", "Folder", "root2"),
    ];
    let services = ["ReplicatedStorage", "ServerStorage"];
    for both_moved_lamp in [false, true] {
        let fixture = day_fixture()?;
        let mut day = day_of(&fixture, &below)?;
        day.move_row("door", services, "hall")?;
        if both_moved_lamp {
            day.move_row("lamp", [services[0]; 2], "root")?;
            studio_moves(&day, &[["lamp", "junk"]]);
        }
        day.move_row("hall", [services[1], services[0]], "home")?;
        studio_moves(&day, &[["home", "hall"]]);
        let [edited, _] = day.stand()?;
        let answer = day.run("ps")?;
        assert!(answer.contains("cannot be chosen"), "{answer}");
        day.start_deciding(ConflictSide::Editor)?;
        assert_eq!(day.stand()?, [edited.clone(), edited], "{both_moved_lamp}");
    }
    Ok(())
}

/// One side moved a folder into one of another service, and the other side
/// moved that one. Nothing is asked about, so a preference changes nothing.
#[test]
fn a_preference_leaves_moves_that_nothing_contradicts() -> Result<()> {
    let below = [
        ("home", "Home", "Folder", "root"),
        ("lamp", "Lamp", "Folder", "home"),
        ("hall", "Hall", "Folder", "root2"),
    ];
    let [own, other] = ["ReplicatedStorage", "ServerStorage"];
    let sides = [ConflictPreference::Editor, ConflictPreference::Studio];
    for by_files in [true, false] {
        for preference in [None].into_iter().chain(sides.map(Some)) {
            let fixture = day_fixture()?;
            let day = day_of(&fixture, &below)?;
            if by_files {
                day.move_row("lamp", [own, other], "hall")?;
                studio_moves(&day, &[["hall", "home"]]);
            } else {
                day.move_row("hall", [other, own], "home")?;
                studio_moves(&day, &[["lamp", "hall"]]);
            }
            let mut configuration = writing_pair();
            configuration.resolution_preference = preference;
            day.bridge.verified_full_pushes.lock_recover().clear();
            day.arm();
            let setup = day.start(configuration)?;
            let case = format!("{by_files} {preference:?}");
            assert!(setup.error.is_none(), "{case}: {:?}", setup.error);
            let stand = ["Home", "Home/Hall", "Home/Hall/Lamp"];
            let stand = BTreeSet::from(stand.map(|place| format!("{own}/{place}")));
            assert_eq!(day.stand()?, [stand.clone(), stand], "{case}");
        }
    }
    Ok(())
}

/// The files put a folder into another one and that one into another service,
/// where Studio moved the folder itself: it is asked about, and stands once.
#[test]
fn what_both_sides_moved_to_another_service_stands_once() -> Result<()> {
    let below = [
        ("home", "Home", "Folder", "root"),
        ("hall", "Hall", "Folder", "root2"),
        ("room", "Room", "Folder", "hall"),
        ("door", "Door", "Folder", "root2"),
        ("pin", "Pin", "ModuleScript", "door"),
    ];
    let services = ["ReplicatedStorage", "ServerStorage"];
    let sides = [ConflictSide::Studio, ConflictSide::Editor];
    for case in 0..8 {
        let (by_files, renamed, side) = (case & 1 == 0, case & 2 == 0, sides[case >> 2]);
        let fixture = day_fixture()?;
        let mut day = day_of(&fixture, &below)?;
        if by_files {
            day.move_row("door", [services[1]; 2], "room")?;
            day.move_row("hall", [services[1], services[0]], "home")?;
            studio_moves(&day, &[["door", "root"]]);
        } else {
            day.move_row("door", [services[1], services[0]], "root")?;
            studio_moves(&day, &[["door", "room"], ["hall", "home"]]);
        }
        let name = if renamed { "New" } else { "Door" };
        if renamed {
            let service = services[0];
            let rename =
                json!({ "op": "rename", "service": service, "path": "door", "name": name });
            day.edit_row(rename)?;
        }
        let answer = day.run("ps")?;
        assert!(
            answer.contains("parent: Studio has"),
            "{by_files} {renamed}: {answer}"
        );
        assert_eq!(
            answer.contains("name: Studio has"),
            renamed,
            "{by_files}: {answer}"
        );
        day.start_deciding(side)?;
        let is_of_files = side == ConflictSide::Editor;
        let name = if is_of_files { name } else { "Door" };
        let place = match by_files == is_of_files {
            true => format!("ReplicatedStorage/Home/Hall/Room/{name}"),
            false => format!("ReplicatedStorage/{name}"),
        };
        let pin = format!("{place}/Pin");
        let expected = [
            "ReplicatedStorage/Home",
            "ReplicatedStorage/Home/Hall",
            "ReplicatedStorage/Home/Hall/Room",
            &place,
            &pin,
        ];
        let expected = BTreeSet::from(expected.map(str::to_string));
        assert_eq!(
            day.stand()?,
            [expected.clone(), expected],
            "{by_files} {renamed} {side:?}"
        );
    }
    Ok(())
}

/// Both sides move and remove folders between two services at once: with every
/// conflict decided for the one side, each instance stands once.
#[test]
fn what_both_sides_move_between_services_stands_once_by_the_decisions() -> Result<()> {
    let below = [
        ("home", "Home", "Folder", "root"),
        ("hall", "Hall", "Folder", "root2"),
        ("room", "Room", "Folder", "hall"),
        ("lamp", "Lamp", "Folder", "hall"),
        ("door", "Door", "ModuleScript", "room"),
        ("desk", "Desk", "Folder", "home"),
        ("book", "Book", "ModuleScript", "desk"),
    ];
    const GONE: &str = "";
    type Moves<'a> = &'a [[&'a str; 2]];
    let cases: [(Moves<'_>, Moves<'_>, &[&str]); 5] = [
        (
            &[["door", "lamp"], ["hall", "root"]],
            &[["room", "home"], ["lamp", "root"]],
            &[
                "Home",
                "Home/Desk",
                "Home/Desk/Book",
                "Home/Room",
                "Hall",
                "Lamp",
                "Lamp/Door",
            ],
        ),
        (
            &[["home", GONE]],
            &[["hall", "root"], ["door", "home"]],
            &["Hall", "Hall/Lamp", "Hall/Room", "Hall/Room/Door"],
        ),
        (
            &[["desk", "root2"], ["book", "root2"]],
            &[["desk", "root2"]],
            &[
                "Home",
                ">Desk",
                ">Book",
                ">Hall",
                ">Hall/Lamp",
                ">Hall/Room",
                ">Hall/Room/Door",
            ],
        ),
        (
            &[["hall", "root"], ["lamp", "root2"]],
            &[["hall", "home"], ["door", "lamp"], ["lamp", GONE]],
            &[
                "Home",
                "Home/Desk",
                "Home/Desk/Book",
                "Hall",
                "Hall/Room",
                "Hall/Room/Door",
                ">Lamp",
            ],
        ),
        (
            &[["home", "root2"], ["hall", GONE]],
            &[["desk", "hall"]],
            &[">Home", ">Home/Desk", ">Home/Desk/Book"],
        ),
    ];
    let mut wrong = Vec::new();
    for (case, (own, others, expected)) in cases.into_iter().enumerate() {
        for side in [ConflictSide::Editor, ConflictSide::Studio] {
            let fixture = day_fixture()?;
            let mut day = day_of(&fixture, &below)?;
            let (files, studio) = match side {
                ConflictSide::Editor => (own, others),
                ConflictSide::Studio => (others, own),
            };
            let mut parents = BTreeMap::from(below.map(|(id, _, _, parent)| (id, parent)));
            for &[id, parent] in files {
                let service = |mut id: &str| {
                    while let Some(above) = parents.get(id) {
                        id = above;
                    }
                    ["ReplicatedStorage", "ServerStorage"][usize::from(id == "root2")]
                };
                if parent == GONE {
                    day.edit_row(json!({ "op": "remove", "service": service(id), "path": id }))?;
                } else {
                    day.move_row(id, [service(id), service(parent)], parent)?;
                    parents.insert(id, parent);
                }
            }
            for &[id, parent] in studio {
                if parent != GONE {
                    studio_moves(&day, &[[id, parent]]);
                    continue;
                }
                let nodes = &mut day.studio.borrow_mut().nodes;
                let mut left = vec![id.to_string()];
                while let Some(id) = left.pop() {
                    nodes.remove(&id);
                    let held = nodes
                        .iter()
                        .filter(|(_, node)| node.parent.as_ref() == Some(&id));
                    left.extend(held.map(|(id, _)| id.clone()));
                }
            }
            let answer = day.start_deciding(side).map_err(|error| error.to_string());
            let expected = (expected.iter())
                .map(|place| match place.strip_prefix('>') {
                    Some(place) => format!("ServerStorage/{place}"),
                    None => format!("ReplicatedStorage/{place}"),
                })
                .collect::<BTreeSet<_>>();
            let stand = day.stand()?;
            if answer.is_err() || stand != [expected.clone(), expected] {
                wrong.push(format!("{case} {side:?}: {answer:?} {stand:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}

/// The decisions for the files' moves would put a folder into itself by what
/// Studio moved, which is told, and the other decision goes through.
#[test]
fn decisions_that_cannot_be_applied_together_are_told_as_such() -> Result<()> {
    let below = [
        ("home", "Home", "ModuleScript", "root"),
        ("hall", "Hall", "ModuleScript", "root2"),
        ("yard", "Yard", "Folder", "root2"),
        ("room", "Room", "Folder", "home"),
        ("door", "Door", "Folder", "root"),
        ("lamp", "Lamp", "Folder", "door"),
    ];
    let services = ["ReplicatedStorage", "ServerStorage"];
    let fixture = day_fixture()?;
    let mut day = day_of(&fixture, &below)?;
    day.move_row("door", [services[0]; 2], "room")?;
    day.move_row("home", services, "hall")?;
    day.move_row("hall", [services[1]; 2], "yard")?;
    studio_moves(&day, &[["yard", "lamp"], ["hall", "room"]]);
    day.run("ps")?;
    let before = day.stand()?;
    let refused = day.start_deciding(ConflictSide::Editor).unwrap_err();
    let refused = refused.to_string();
    assert!(refused.contains("cannot be applied together"), "{refused}");
    assert!(!refused.contains("changed since"), "{refused}");
    assert_eq!(day.stand()?, before);
    let mut for_files = writing_pair();
    for_files.conflict_preference = ConflictPreference::Editor;
    day.arm();
    let refused = day.start(for_files).err().unwrap().to_string();
    assert!(
        refused.contains("stand twice, nowhere or in itself"),
        "{refused}"
    );
    assert_eq!(day.stand()?, before);
    let mut configuration = writing_pair();
    let asked = day.start(writing_pair())?;
    let side = |conflict: &Conflict| conflict.only.unwrap_or(ConflictSide::Studio);
    let sides = (asked.conflicts.iter()).map(|conflict| (conflict.id.clone(), side(conflict)));
    configuration.decisions = sides.collect();
    day.arm();
    assert_eq!(day.start(configuration)?.error, None);
    let [files, studio] = day.stand()?;
    assert_eq!(files, studio);
    assert_eq!(files.len(), below.len(), "{files:?}");
    Ok(())
}

#[test]
fn what_studio_put_into_a_script_goes_with_it_to_another_service() -> Result<()> {
    let mut checks = Cases::default();
    for command in ["ps", "lon"] {
        for kind in 0..16 {
            checks.add(move |wrong| {
                let [by_file, holds, refers, came] = [1, 2, 4, 8].map(|bit| kind & bit != 0);
                let fixture = day_fixture()?;
                let below = [
                    ("tool", "Tool", "ModuleScript", "root2"),
                    ("grip", "Grip", "ModuleScript", "tool"),
                ];
                let mut day = day_of(&fixture, &below[..1 + usize::from(holds)])?;
                if came {
                    let nodes = day.studio.borrow().nodes.clone();
                    day = day_of(&fixture, &[])?;
                    day.studio.borrow_mut().nodes = nodes;
                    day.run_next("lon")?;
                }
                let new = Node {
                    name: "Late".into(),
                    class: ["Folder", "ObjectValue"][usize::from(refers)].into(),
                    parent: Some("tool".into()),
                    source: None,
                    value: refers.then(|| "tool".into()),
                    attributes: BTreeMap::new(),
                };
                (day.studio.borrow_mut().nodes).insert("late".into(), new);
                if by_file {
                    let name = ["Tool.luau", "Tool"][usize::from(holds)];
                    let into = day.root.join("src/ReplicatedStorage");
                    fs::create_dir_all(&into)?;
                    fs::rename(
                        day.root.join("src/ServerStorage").join(name),
                        into.join(name),
                    )?;
                } else {
                    day.move_row("tool", ["ServerStorage", "ReplicatedStorage"], "root")?;
                }
                let answer = day.run_next(command)?;
                let there = day.places_there();
                let tool = "ReplicatedStorage/Tool";
                let mut expected = BTreeSet::from([tool.to_string(), format!("{tool}/Late")]);
                expected.extend(holds.then(|| format!("{tool}/Grip")));
                if there != expected {
                    wrong.push(format!(
                        "{command}, by file: {by_file}, holds: {holds}, refers: {refers}, came: {came}: {there:?}: {answer}"
                    ));
                }
                Ok(())
            });
        }
    }
    checks.run()
}

#[test]
fn moves_of_both_sides_that_put_two_instances_into_each_other_wait_for_a_decision() -> Result<()> {
    for (older, waits) in [(false, false), (true, false), (false, true), (true, true)] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("box", "Box", "Folder", "root"),
                ("lid", "Lid", "Folder", "box"),
                ("tool", "Tool", "Folder", "root"),
            ],
        )?;
        if older {
            day.write_older_stores()?;
        }
        if let Some(tool) = day.studio.borrow_mut().nodes.get_mut("tool") {
            tool.parent = Some("lid".into());
        }
        if waits {
            day.run("ps")?;
        }
        day.move_row("box", ["ReplicatedStorage"; 2], "tool")?;
        let before = day.stand()?;
        let answer = day.run_next("ps");
        let answer = answer.with_context(|| format!("older {older}, waits {waits}"))?;
        assert!(
            answer.contains("cycle among"),
            "older {older}, waits {waits}: {answer}"
        );
        assert_eq!(day.stand()?, before, "older {older}");
        day.run("ps --replace-studio")?;
        let [files, studio] = day.stand()?;
        assert_eq!(files, before[0], "older {older}");
        assert_eq!(files, studio, "older {older}");
    }
    Ok(())
}

#[test]
fn a_script_stays_in_its_moved_folder_beside_a_deleted_one_of_its_text() -> Result<()> {
    for command in ["ps", "lon"] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("twin", "Grip", "ModuleScript", "root2"),
                ("kit", "Kit", "ModuleScript", "root"),
                ("grip", "Grip", "ModuleScript", "kit"),
            ],
        )?;
        for id in ["twin", "grip"] {
            let mut studio = day.studio.borrow_mut();
            let script = studio.nodes.get_mut(id).context("a script")?;
            script.source = Some("return 1\n".into());
        }
        day.run("pl")?;
        let scripts = day.root.join("src");
        fs::remove_file(scripts.join("ServerStorage/Grip.luau"))?;
        fs::rename(
            scripts.join("ReplicatedStorage/Kit"),
            scripts.join("ServerStorage/Box"),
        )?;
        let answer = day.run(command)?;
        assert!(scripts.join("ServerStorage/Box/Grip.luau").is_file());
        let kit = ["ServerStorage/Box", "ServerStorage/Box/Grip"].map(String::from);
        for side in day.stand()? {
            assert_eq!(side, BTreeSet::from(kit.clone()), "{command}: {answer}");
        }
    }
    Ok(())
}

#[test]
fn a_reference_out_of_the_service_that_is_pulled_keeps_the_name_the_files_have() -> Result<()> {
    for later in ["pl", "pl ReplicatedStorage", "ps --replace-studio"] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("tool", "Tool", "Folder", "root"),
                ("kit", "Kit", "Folder", "tool"),
                ("early", "Early", "ObjectValue", "root2"),
                ("late", "Late", "StringValue", "root2"),
            ],
        )?;
        let mut studio = day.studio.borrow_mut();
        studio.nodes.get_mut("early").unwrap().value = Some("kit".into());
        drop(studio);
        day.run("pl")?;
        let mut studio = day.studio.borrow_mut();
        studio.nodes.get_mut("tool").unwrap().name = "Named".into();
        studio.nodes.get_mut("late").unwrap().value = Some("new".into());
        drop(studio);
        let answer = day.run("pl ServerStorage")?;
        let old = ["ReplicatedStorage", "Tool", "Kit"];
        assert_eq!(path_of_reference(&day, "Early")?, old, "{answer}");
        let answer = day.run(later)?;
        let name = day.studio.borrow().nodes["tool"].name.clone();
        assert_eq!(name == "Tool", later.starts_with("ps"), "{later}: {answer}");
        let now = ["ReplicatedStorage", &name, "Kit"];
        assert_eq!(path_of_reference(&day, "Early")?, now, "{later}: {answer}");
        let studio = day.studio.borrow();
        let value = studio.nodes["early"].value.as_deref();
        assert_eq!(value, Some("kit"), "{later}: {answer}");
    }
    Ok(())
}

#[test]
fn what_studio_moved_into_a_folder_the_files_removed_stays_until_it_is_decided() -> Result<()> {
    let mut checks = Cases::default();
    let by_service = "ps instances/ReplicatedStorage.renium src/ReplicatedStorage";
    for counter in 0..12 {
        for (first, edited) in ["", by_service, "ps", "pl"]
            .into_iter()
            .flat_map(|first| [false, true].map(|edited| (first, edited)))
        {
            checks.add(move |wrong| {
                let fixture = day_fixture()?;
                let mut day = day_of(
                    &fixture,
                    &[
                        ("tool", "Tool", "StringValue", "root"),
                        ("shelf", "Shelf", "StringValue", "root"),
                        ("box", "Box", "Folder", "shelf"),
                        ("early", "Early", "ObjectValue", "box"),
                    ],
                )?;
                day.run_next("ps")?;
                day.counter = counter;
                day.edit_row(
                    json!({"op": "remove", "service": "ReplicatedStorage", "path": "box"}),
                )?;
                let mut studio = day.studio.borrow_mut();
                studio.nodes.get_mut("tool").unwrap().parent = Some("box".into());
                drop(studio);
                let mut answers = Vec::new();
                if !first.is_empty() {
                    answers.push(day.run_next(first)?);
                }
                if edited {
                    let mut studio = day.studio.borrow_mut();
                    studio.nodes.get_mut("shelf").unwrap().value = Some("v1".into());
                }
                answers.push(day.run_next("ps")?);
                if !day.studio.borrow().nodes.contains_key("tool") {
                    wrong.push(format!("{counter} {first:?} {edited}: {answers:?}"));
                }
                Ok(())
            });
        }
    }
    checks.run()
}

#[test]
fn what_the_files_moved_out_of_what_studio_removed_stays_whole_until_it_is_decided() -> Result<()> {
    for side in [ConflictSide::Editor, ConflictSide::Studio] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("shelf", "Shelf", "Folder", "root"),
                ("box", "Box", "Folder", "shelf"),
                ("pin", "Pin", "StringValue", "box"),
            ],
        )?;
        day.run_next("ps")?;
        let service = "ReplicatedStorage";
        day.edit_row(json!({"op": "move", "service": service, "path": "box", "parent": "root"}))?;
        let mut studio = day.studio.borrow_mut();
        for id in ["shelf", "box", "pin"] {
            studio.nodes.remove(id);
        }
        drop(studio);
        let answer = day.pull(&[])?;
        let both = ["Box", "Box/Pin"].map(|place| format!("{service}/{place}"));
        let [files, _] = day.stand()?;
        assert_eq!(files, BTreeSet::from(both.clone()), "{answer}");
        day.start_deciding(side)?;
        let left = match side {
            ConflictSide::Editor => BTreeSet::from(both),
            ConflictSide::Studio => BTreeSet::new(),
        };
        assert_eq!(day.stand()?, [left.clone(), left], "{side:?}: {answer}");
    }
    Ok(())
}

#[test]
fn a_reference_stays_where_its_target_has_another_name_in_a_service_that_is_not_sent() -> Result<()>
{
    let named = "ps instances/ServerStorage.renium src/ServerStorage";
    let mut checks = Cases::default();
    for (command, by_id, swapped, is_new) in ["ps -s ServerStorage", named]
        .into_iter()
        .flat_map(|command| [false, true].map(|by_id| (command, by_id)))
        .flat_map(|(command, by_id)| [false, true].map(|swapped| (command, by_id, swapped)))
        .flat_map(|(command, by_id, swapped)| {
            [false, true].map(|is_new| (command, by_id, swapped, is_new))
        })
    {
        checks.add(move |_| {
            let fixture = day_fixture()?;
            let mut day = day_of(
                &fixture,
                &[
                    ("tool", "Tool", "Folder", "root"),
                    ("kit", "Kit", "Folder", "tool"),
                    ("shelf", "Shelf", "Folder", "root"),
                    ("other", "Kit", "Folder", "shelf"),
                    ("early", "Early", "ObjectValue", "root2"),
                ],
            )?;
            (day.studio.borrow_mut().nodes.get_mut("early").unwrap()).value =
                (!is_new).then(|| "kit".into());
            day.run("pl")?;
            let rename = |path: &str, name: &str| {
                day.edit_row(json!({
                    "op": "rename", "service": "ReplicatedStorage", "path": path, "name": name,
                }))
            };
            let name = if swapped { "Shelf" } else { "Named" };
            if swapped {
                rename("shelf", "Bench")?;
            }
            rename("tool", name)?;
            let file = day.root.join(&day.scopes["ServerStorage"][0]);
            let mut store = SettingsBytecode::read_file(&file)?;
            let early = store.instances.iter_mut().find(|row| row.name == "Early");
            let path = json!({
                "_type": "Ref", "pathSegments": ["ReplicatedStorage", "Tool", "Kit"],
                "pathOrdinals": [1, 1, 1],
            });
            let value = &mut early.unwrap().properties;
            let value = value.entry("Value").or_insert(path);
            value["pathSegments"][1] = json!(name);
            value.as_object_mut().unwrap().remove("debugId");
            if by_id {
                value["settingsId"] = json!("kit");
            }
            fs::write(&file, encode_settings_bytecode(&store)?)?;
            for command in [command, "ps"] {
                let answer = day.run(command)?;
                let value = day.studio.borrow().nodes["early"].value.clone();
                let what = format!("{command}, {by_id}, {swapped}, {is_new}: {answer}");
                assert_eq!(value.as_deref(), Some("kit"), "{what}");
            }
            assert_eq!(day.studio.borrow().nodes["tool"].name, name);
            Ok(())
        });
    }
    checks.run()
}

/// An undo gives Studio a folder back that Git gives the files as the script it
/// was before. The last sync knows neither.
#[test]
fn a_script_that_studio_has_as_a_folder_keeps_its_file() -> Result<()> {
    let mut wrong = Vec::new();
    for command in ["pl", "pl ReplicatedStorage", "lon editor", "lon studio"] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("box", "Box", "Folder", "root"),
                ("tool", "Tool", "ModuleScript", "box"),
                ("kit", "Kit", "StringValue", "tool"),
            ],
        )?;
        let [store, scripts] = day.scopes["ReplicatedStorage"].clone();
        let store = day.root.join(store);
        let folder = day.root.join(scripts).join("Box");
        let file = folder.join("Tool/init.luau");
        let (before, text) = (fs::read(&store)?, fs::read(&file)?);
        let mut studio = day.studio.borrow_mut();
        let taken = ["tool", "kit"].map(|id| (id.to_string(), studio.nodes.remove(id).unwrap()));
        drop(studio);
        day.run("pl")?;
        let mut studio = day.studio.borrow_mut();
        studio.nodes.extend(taken);
        let tool = studio.nodes.get_mut("tool").unwrap();
        (tool.class, tool.source) = ("Folder".into(), None);
        drop(studio);
        fs::write(&store, &before)?;
        fs::create_dir_all(folder.join("Tool"))?;
        crate::system::files::atomic_write_file(&file, &text)?;
        let answer = match command {
            "lon editor" => (day.start_deciding(ConflictSide::Editor))
                .map_or_else(|error| format!("{error:#}"), |()| String::new()),
            "lon studio" => (day.start_deciding(ConflictSide::Studio))
                .map_or_else(|error| format!("{error:#}"), |()| String::new()),
            _ => day.run(command)?,
        };
        let rows = SettingsBytecode::read_structure_file(&store)?.instances;
        let tools = (rows.iter().filter(|row| row.name == "Tool"))
            .map(|row| (row.settings_id.clone(), row.class_name.clone()))
            .collect::<Vec<_>>();
        let kits = rows.iter().filter(|row| row.name == "Kit").count();
        let has_file = file.is_file();
        if has_file != (command != "lon studio") || tools.len() != 1 || kits != 1 {
            wrong.push(format!("{command}: {has_file} {tools:?} {kits} {answer}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}

/// A script whose file says another kind is the same one in Studio and in the
/// store, also where the push brings or leaves another value beside it.
#[test]
fn a_script_gets_another_kind_in_its_place_beside_another_value() -> Result<()> {
    let forms = [
        ("Tool.luau", "ModuleScript"),
        ("Tool.server.luau", "Script"),
        ("Tool.client.luau", "LocalScript"),
    ];
    let mut wrong = Vec::new();
    for known in ["", KNOWN] {
        for beside in ["Note", LIMITED] {
            for is_whole in [true, false] {
                let fixture = day_fixture()?;
                let below = [
                    ("lamp", "Lamp", "Folder", "root"),
                    ("tool", "Tool", "ModuleScript", "root"),
                ];
                let mut day = day_of(&fixture, &below)?;
                let [store, scripts] = day.scopes["ReplicatedStorage"].clone();
                let store = day.root.join(store);
                let file = |form: usize| day.root.join(&scripts).join(forms[form].0);
                let files = [0, 1, 2].map(file);
                for (from, into) in [(0, 1), (1, 2), (2, 0)] {
                    if known == KNOWN {
                        day.run(known)?;
                    }
                    day.edit_row(json!({
                        "op": "set", "service": "ReplicatedStorage", "path": "lamp",
                        "attrs": { beside: format!("{into}") },
                    }))?;
                    fs::rename(&files[from], &files[into])?;
                    let answer = match is_whole {
                        true => day.run_next("ps src")?,
                        false => {
                            let named = [from, into].map(|form| files[form].display().to_string());
                            day.run_next(&format!("ps {}", named.join(" ")))?
                        }
                    };
                    let studio = day.studio.borrow();
                    let of_studio = (studio.nodes.iter())
                        .filter(|(_, node)| node.name == "Tool")
                        .map(|(id, node)| (id.clone(), node.class.clone()));
                    let rows = SettingsBytecode::read_structure_file(&store)?.instances;
                    let of_store = (rows.iter().filter(|row| row.name == "Tool"))
                        .map(|row| (row.settings_id.clone(), row.class_name.clone()));
                    let wanted = vec![("tool".to_string(), forms[into].1.to_string())];
                    let held = [of_studio.collect::<Vec<_>>(), of_store.collect()];
                    if held != [wanted.clone(), wanted] {
                        wrong.push(format!(
                            "{known:?} {beside} {is_whole} {from}->{into}: {held:?} {answer}"
                        ));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}

/// Git goes back to where a script held an instance, and a push sends its text
/// while the store is away.
#[test]
fn a_pull_takes_a_studio_edit_of_a_script_whose_file_has_its_other_form() -> Result<()> {
    let fixture = day_fixture()?;
    let mut day = day_of(
        &fixture,
        &[
            ("box", "Box", "Folder", "root"),
            ("tool", "Tool", "ModuleScript", "box"),
            ("kit", "Kit", "StringValue", "tool"),
        ],
    )?;
    let [store, scripts] = day.scopes["ReplicatedStorage"].clone();
    let store = day.root.join(store);
    let folder = day.root.join(scripts).join("Box");
    let (before, file) = (fs::read(&store)?, folder.join("Tool/init.luau"));
    let text = fs::read(&file)?;
    let edit = |day: &Day, text: &str| {
        let mut studio = day.studio.borrow_mut();
        studio.nodes.get_mut("tool").unwrap().source = Some(text.into());
    };
    day.studio.borrow_mut().nodes.remove("kit");
    edit(&day, "return 'between'\n");
    day.run("pl")?;
    fs::remove_file(folder.join("Tool.luau"))?;
    crate::system::files::atomic_write_file(&file, &text)?;
    fs::remove_file(&store)?;
    day.run("ps -s ReplicatedStorage")?;
    fs::write(&store, &before)?;
    day.run("pl")?;
    edit(&day, "return 'studio'\n");
    let answer = day.run("pl")?;
    let texts = (day.scripts()?.iter())
        .map(|path| Ok(fs::read_to_string(day.root.join(path))?))
        .collect::<Result<Vec<_>>>()?;
    assert_eq!(texts, ["return 'studio'\n"], "{answer}");
    Ok(())
}

#[test]
fn a_folder_that_became_a_script_comes_back_with_its_store_gone_and_an_older_studio() -> Result<()>
{
    let mut checks = Cases::default();
    let mut cases = Vec::new();
    for kit in [false, true] {
        for edited in [false, true] {
            for again in [false, true] {
                for last in ["lon editor", "lon studio", "ps"] {
                    cases.push((kit, edited, again, last));
                }
            }
        }
    }
    for case in cases {
        checks.add(move |wrong| {
            let (kit, edited, again, last) = case;
            let fixture = day_fixture()?;
            let mut day = day_of(
                &fixture,
                &[
                    ("box", "Box", "Folder", "root"),
                    ("part", "Part", "ModuleScript", "box"),
                ],
            )?;
            day.save()?;
            let [store, scripts] = day.scopes["ReplicatedStorage"].clone();
            let folder = day.root.join(scripts).join("Box");
            fs::write(folder.join("init.luau"), "return 'box'\n")?;
            if edited {
                fs::write(folder.join("Part.luau"), "return 'new'\n")?;
            }
            day.run("ps")?;
            if kit {
                let kit = Node {
                    name: "Kit".into(),
                    class: "StringValue".into(),
                    parent: Some("part".into()),
                    value: None,
                    attributes: BTreeMap::new(),
                    source: None,
                };
                day.studio.borrow_mut().nodes.insert("kit".into(), kit);
            }
            day.run("pl")?;
            fs::remove_file(day.root.join(store))?;
            day.reopen()?;
            let mut answers = vec![day.run("pl")?];
            if again {
                day.reopen()?;
            }
            let failed = match last {
                "lon editor" => day.start_deciding(ConflictSide::Editor).err(),
                "lon studio" => day.start_deciding(ConflictSide::Studio).err(),
                _ => day.run(last).map(|answer| answers.push(answer)).err(),
            };
            let files = day.scripts()?;
            if failed.is_some() || files.len() != 2 {
                wrong.push(format!("{case:?}: {files:?} {failed:?} {answers:?}"));
            }
            Ok(())
        });
    }
    checks.run()
}

/// As Git has it that goes back to where a script was new, without a sync yet.
#[test]
fn an_older_script_that_studio_renamed_since_stays_in_the_files() -> Result<()> {
    let mut checks = Cases::default();
    let mut cases = Vec::new();
    for by_store in [false, true] {
        for older in [false, true] {
            for change in ["name", "source", "parent"] {
                for command in ["pl", "pl ReplicatedStorage", "ps", "lon"] {
                    cases.push((by_store, older, change, command));
                }
            }
        }
    }
    for case in cases {
        checks.add(move |wrong| {
            let (by_store, older, change, command) = case;
            let fixture = day_fixture()?;
            let mut day = day_of(&fixture, &[("box", "Box", "Folder", "root")])?;
            let [store, scripts] = day.scopes["ReplicatedStorage"].clone();
            let (store, script) = (
                day.root.join(store),
                day.root.join(scripts).join("Tool.luau"),
            );
            let before = fs::read(&store)?;
            fs::write(&script, "return 'one'\n")?;
            day.run("ps")?;
            day.run("pl")?;
            if older {
                fs::write(&script, "return 'two'\n")?;
                day.run("ps")?;
            }
            let mut studio = day.studio.borrow_mut();
            let tool = studio.nodes.values_mut().find(|node| node.name == "Tool");
            let tool = tool.context("the script is not in Studio")?;
            match change {
                "name" => tool.name = "Named".into(),
                "source" => tool.source = Some("return 'studio'\n".into()),
                _ => tool.parent = Some("box".into()),
            }
            drop(studio);
            fs::write(&script, "return 'one'\n")?;
            if !by_store {
                fs::write(&store, before)?;
            }
            let mut answers = Vec::new();
            match command {
                "lon" => day.start_deciding(ConflictSide::Studio)?,
                _ => answers.push(day.run(command)?),
            }
            let files = day.scripts()?;
            let studio = day.studio.borrow();
            let there = studio.nodes.values().any(|node| node.source.is_some());
            if files.is_empty() || !there {
                wrong.push(format!("{case:?}: {files:?} {there} {answers:?}"));
            }
            Ok(())
        });
    }
    checks.run()
}

/// As Git does that brings the old place of a folder back beside the new one,
/// or as somebody does who makes another folder of that name there.
#[test]
fn a_folder_that_is_back_where_it_moved_from_stands_once_at_each_place() -> Result<()> {
    let mut checks = Cases::default();
    let backs = [
        ("Tool/Kit/init.luau", "return 'kit'\n"),
        ("Tool/Kit.luau", "return 'kit'\n"),
        ("Tool/Kit.luau", "return 'another'\n"),
        ("Tool/New.luau", "return 'new'\n"),
    ];
    let edits = ["", "attribute", "name", "source"];
    let betweens = ["", "pl", "pl ReplicatedStorage", "pl ServerStorage"];
    let mut cases = Vec::new();
    for class in ["Folder", "StringValue"] {
        for back in backs {
            for edited in edits {
                for between in betweens {
                    cases.extend(["lon", "ps"].map(|last| (class, back, edited, between, last)));
                }
            }
        }
    }
    for case in cases {
        checks.add(move |wrong| {
            let (class, (back, text), edited, between, last) = case;
            let fixture = day_fixture()?;
            let mut day = day_of(
                &fixture,
                &[
                    ("tool", "Tool", class, "root"),
                    ("kit", "Kit", "ModuleScript", "tool"),
                    ("ring", "Ring", "Folder", "kit"),
                ],
            )?;
            let [from, to] = ["ReplicatedStorage", "ServerStorage"]
                .map(|service| day.root.join(&day.scopes[service][1]));
            fs::create_dir_all(&to)?;
            fs::rename(from.join("Tool"), to.join("Tool"))?;
            let mut studio = day.studio.borrow_mut();
            let tool = studio.nodes.get_mut("tool").unwrap();
            match edited {
                "attribute" => drop(tool.attributes.insert("K0".into(), "a1".into())),
                "name" => tool.name = "Named".into(),
                "source" => {
                    studio.nodes.get_mut("kit").unwrap().source = Some("return 'studio'\n".into());
                }
                _ => {}
            }
            drop(studio);
            let mut answers = Vec::new();
            if !between.is_empty() {
                answers.push(day.run(between)?);
            }
            crate::system::files::atomic_write_file(&from.join(back), text.as_bytes())?;
            match last {
                "lon" => day.start_deciding(ConflictSide::Studio)?,
                _ => answers.push(day.run(last)?),
            }
            let mut there = BTreeMap::<_, usize>::new();
            for id in day.studio.borrow().nodes.keys() {
                *there.entry(day.names_of_node(id)).or_default() += 1;
            }
            let (files, [held, studio]) = (day.scripts()?, day.stand()?);
            let numbered = files
                .iter()
                .any(|file| file.to_string_lossy().contains('_'));
            let twice = there.into_values().any(|times| times > 1);
            if twice || numbered || last == "lon" && held != studio {
                let nodes = day.studio.borrow();
                let nodes = nodes.nodes.keys().map(|id| {
                    let node = &nodes.nodes[id];
                    format!("{id} {} in {:?}", node.class, node.parent)
                });
                let nodes = nodes.collect::<Vec<_>>();
                wrong.push(format!(
                    "{case:?}: files {files:?}, held {held:?}, Studio {studio:?} {nodes:?}, {answers:?}"
                ));
            }
            Ok(())
        });
    }
    checks.run()
}

#[test]
fn a_reference_of_an_older_store_leads_to_its_target() -> Result<()> {
    for pushes in [false, true] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("tool", "Tool", "Folder", "root"),
                ("early", "Early", "ObjectValue", "root2"),
            ],
        )?;
        (day.studio.borrow_mut().nodes.get_mut("early").unwrap()).value = Some("tool".into());
        day.pull(&[])?;
        let store = day.root.join(&day.scopes["ServerStorage"][0]);
        let older = fs::read(&store)?;
        (day.studio.borrow_mut().nodes.get_mut("tool").unwrap()).name = "Kit".into();
        day.run("pl")?;
        let kit = ["ReplicatedStorage", "Kit"];
        assert_eq!(path_of_reference(&day, "Early")?, kit);
        fs::write(&store, older)?;
        if pushes {
            day.run("ps")?;
        }
        let answer = day.run("lon")?;
        assert_eq!(path_of_reference(&day, "Early")?, kit, "{pushes}: {answer}");
        let studio = day.studio.borrow();
        assert_eq!(
            studio.nodes["early"].value.as_deref(),
            Some("tool"),
            "{pushes}"
        );
    }
    Ok(())
}

/// Git brought the store with the reference back from before Studio renamed the
/// target, and a file that was not sent yet stands in a folder of the old name.
#[test]
fn a_reference_of_an_older_store_leads_to_no_other_of_the_old_name() -> Result<()> {
    for commands in [&["lon"][..], &["ps", "pl"], &["ps", "lon"]] {
        for pull in ["pl", "pl ReplicatedStorage"] {
            let what = format!("{commands:?}, {pull}");
            let fixture = day_fixture()?;
            let below = [
                ("kit", "Kit", "Folder", "root"),
                ("tool", "Tool", "ModuleScript", "kit"),
                ("link", "Link", "ObjectValue", "root2"),
            ];
            let mut day = day_of(&fixture, &below)?;
            (day.studio.borrow_mut().nodes.get_mut("link").unwrap()).value = Some("kit".into());
            day.run("lon")?;
            let store = day.root.join(&day.scopes["ServerStorage"][0]);
            let older = fs::read(&store)?;
            let new = day.root.join("src/ReplicatedStorage/Kit/New.luau");
            fs::write(&new, "return 'new'\n")?;
            (day.studio.borrow_mut().nodes.get_mut("kit").unwrap()).name = "Box".into();
            day.run(pull)?;
            assert!(new.is_file(), "{what}");
            fs::write(&store, older)?;
            for command in commands {
                day.run(command)?;
            }
            let path = path_of_reference(&day, "Link")?;
            assert_eq!(path, ["ReplicatedStorage", "Box"], "{what}");
            let value = day.studio.borrow().nodes["link"].value.clone();
            assert_eq!(value.as_deref(), Some("kit"), "{what}");
        }
    }
    Ok(())
}

/// Two scripts with one text, of which the save has one alone: that was edited
/// in Studio since and both were renamed on disk.
#[test]
fn a_script_sent_after_the_save_keeps_its_file_beside_an_edited_one_of_its_text() -> Result<()> {
    for command in ["ps", "lon"] {
        let fixture = day_fixture()?;
        let below = [
            ("kit", "Kit", "ModuleScript", "root"),
            ("base", "Base", "Folder", "root2"),
        ];
        let mut day = day_of(&fixture, &below)?;
        day.run("lon")?;
        day.save()?;
        let source = day.root.join("src");
        let [kit, copy, far] = [
            "ReplicatedStorage/Kit.luau",
            "ServerStorage/Copy.luau",
            "ReplicatedStorage/Far.luau",
        ]
        .map(|place| source.join(place));
        fs::create_dir_all(source.join("ServerStorage"))?;
        fs::copy(&kit, &copy)?;
        day.run("ps")?;
        let id = {
            let studio = day.studio.borrow();
            let mut nodes = studio.nodes.iter();
            let found = nodes.find(|(_, node)| node.name == "Copy");
            found.context("no copy")?.0.clone()
        };
        let set = json!({
            "op": "set", "service": "ServerStorage", "path": id, "attrs": {"K1": "a63"},
        });
        day.edit_row(set)?;
        fs::rename(&kit, &far)?;
        day.run("ps")?;
        (day.studio.borrow_mut().nodes.get_mut("kit").unwrap()).source = Some("return 65\n".into());
        day.run("pl")?;
        fs::rename(&copy, source.join("ServerStorage/New.luau"))?;
        fs::rename(&far, source.join("ReplicatedStorage/Other.luau"))?;
        day.reopen()?;
        day.run(command)?;
        let studio = day.studio.borrow();
        assert_eq!(studio.nodes["kit"].name, "Other", "{command}");
        let copy = studio.nodes.values().find(|node| node.name == "New");
        let values = copy.context("no copy")?.attributes.values();
        assert_eq!(values.collect::<Vec<_>>(), ["a63"], "{command}");
    }
    Ok(())
}

/// A branch of Git without a service takes nothing out of that in Studio.
#[test]
fn a_copied_script_is_none_of_a_service_that_is_away() -> Result<()> {
    for command in ["ps", "lon"] {
        for class in ["Folder", "ModuleScript"] {
            let what = format!("{command}, {class}");
            let fixture = day_fixture()?;
            let below = [
                ("box", "Box", class, "root"),
                ("code", "Code", "ModuleScript", "box"),
                ("far", "Far", "Folder", "root2"),
            ];
            let mut day = day_of(&fixture, &below)?;
            day.run("lon")?;
            let source = day.root.join("src");
            let [from, far, to] = [
                "ReplicatedStorage/Box",
                "ServerStorage/Far",
                "ReplicatedStorage/Copy",
            ]
            .map(|place| source.join(place));
            fs::create_dir_all(&far)?;
            fs::copy(from.join("Code.luau"), far.join("Code.luau"))?;
            day.run("ps")?;
            fs::remove_file(day.root.join(&day.scopes["ServerStorage"][0]))?;
            fs::remove_dir_all(source.join("ServerStorage"))?;
            fs::create_dir_all(&to)?;
            for file in fs::read_dir(&from)? {
                let file = file?;
                fs::copy(file.path(), to.join(file.file_name()))?;
            }
            day.run(command)?;
            for place in ["ServerStorage/Far/Code", "ReplicatedStorage/Copy/Code"] {
                assert!(day.places_there().contains(place), "{what}: {place}");
            }
        }
    }
    Ok(())
}

/// A pull of one service writes the name that the target of a reference has in
/// Studio, and a push of the files gives the target its older name again.
#[test]
fn a_reference_of_a_pull_of_one_service_finds_its_target_again() -> Result<()> {
    let mut checks = Cases::default();
    for after in [
        &["pl"][..],
        &["lon"],
        &["ps", "pl"],
        &["ps --replace-studio", "lon"],
    ] {
        for (away, new, taken) in (0..8).map(|bits| (bits & 1 != 0, bits & 2 != 0, bits & 4 != 0)) {
            checks.add(move |wrong| {
                let fixture = day_fixture()?;
                let mut day = day_of(
                    &fixture,
                    &[
                        ("kit", "Kit", "Folder", "root"),
                        ("other", "Other", "Folder", "root"),
                        ("link", "Link", "ObjectValue", "root2"),
                    ],
                )?;
                let refer = |day: &Day<'_>| {
                    let mut studio = day.studio.borrow_mut();
                    studio.nodes.get_mut("link").unwrap().value = Some("kit".into());
                };
                if !new {
                    refer(&day);
                }
                day.run("pl")?;
                refer(&day);
                let store = day.root.join(&day.scopes["ReplicatedStorage"][0]);
                let held = fs::read(&store)?;
                if away {
                    fs::remove_file(&store)?;
                }
                day.studio.borrow_mut().nodes.get_mut("kit").unwrap().name = "Two".into();
                day.run_next("pl ServerStorage")?;
                fs::write(&store, held)?;
                if taken {
                    day.edit_row(json!({
                        "op": "rename", "service": "ReplicatedStorage", "path": "other", "name": "Two",
                    }))?;
                }
                let mut answers = vec![day.run_next("ps --replace-studio")?];
                for command in after {
                    answers.push(day.run_next(command)?);
                }
                let path = path_of_reference(&day, "Link");
                let studio = day.studio.borrow();
                let value = studio.nodes["link"].value.as_deref();
                let good = path.as_ref().is_ok_and(|path| path[1..] == ["Kit"]);
                if !good || value != Some("kit") || studio.nodes["kit"].name != "Kit" {
                    wrong.push(format!(
                        "{after:?}, away {away}, new {new}, taken {taken}: {path:?}, {value:?}, {answers:?}"
                    ));
                }
                Ok(())
            });
        }
    }
    checks.run()
}

/// The files moved a folder and removed what its script held, and the store it
/// left is away, which gives that back to the script.
#[test]
fn a_moved_script_keeps_one_file_when_what_it_held_comes_back() -> Result<()> {
    for edited in [false, true] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("kit", "Kit", "Folder", "root"),
                ("code", "Code", "ModuleScript", "kit"),
                ("low", "Low", "ModuleScript", "code"),
            ],
        )?;
        day.run("ps")?;
        day.move_row("kit", ["ReplicatedStorage", "ServerStorage"], "root2")?;
        day.edit_row(json!({"op": "remove", "service": "ServerStorage", "path": "low"}))?;
        let kit = Path::new("src/ServerStorage/Kit");
        if edited {
            fs::write(day.root.join(kit).join("Code.luau"), "return 'files'\n")?;
        }
        let text = "return 'studio'\n";
        day.studio
            .borrow_mut()
            .nodes
            .get_mut("code")
            .unwrap()
            .source = Some(text.into());
        fs::remove_file(day.root.join("instances/ReplicatedStorage.renium"))?;
        day.start_deciding(ConflictSide::Studio)?;
        let files = ["Code/Low.luau", "Code/init.luau"].map(|file| kit.join(file));
        assert_eq!(day.scripts()?, files, "{edited}");
        assert_eq!(
            fs::read_to_string(day.root.join(&files[1]))?,
            text,
            "{edited}"
        );
        let studio = day.studio.borrow();
        assert_eq!(
            studio.nodes["code"].source.as_deref(),
            Some(text),
            "{edited}"
        );
        assert_eq!(studio.nodes["kit"].parent.as_deref(), Some("root2"));
    }
    Ok(())
}

/// A push sent the script while its store was away, Git brings that back from
/// before it, and the script holds a new one.
#[test]
fn a_new_script_below_one_that_no_store_has_leaves_that_a_script() -> Result<()> {
    // The sync after the one that took the new script in moves the other's file.
    for commands in [
        &["lon", "lon"][..],
        &["ps", "pl", "lon"],
        &["pl", "lon", "lon"],
    ] {
        let fixture = day_fixture()?;
        let mut day = day_of(&fixture, &[("one", "One", "ModuleScript", "root")])?;
        day.run("pl")?;
        let store = day.root.join("instances/ReplicatedStorage.renium");
        let held = fs::read(&store)?;
        let folder = Path::new("src/ReplicatedStorage/Two");
        let files = ["Low/Deep.luau", "init.luau"].map(|file| folder.join(file));
        fs::create_dir_all(day.root.join(folder).join("Low"))?;
        fs::write(day.root.join(&files[1]), "return 'two'\n")?;
        fs::remove_file(&store)?;
        day.run_next("ps")?;
        fs::write(&store, held)?;
        fs::write(day.root.join(&files[0]), "return 'deep'\n")?;
        for command in commands {
            let answer = day.run_next(command)?;
            assert!(!answer.contains("conflict"), "{command}: {answer}");
        }
        assert_eq!(day.scripts()?[1..], files, "{commands:?}");
        let studio = day.studio.borrow();
        let class = |name: &str| {
            let mut nodes = studio.nodes.values().filter(|node| node.name == name);
            let class = nodes.next().map(|node| node.class.as_str());
            class.filter(|_| nodes.next().is_none())
        };
        assert_eq!(
            ["Two", "Low", "Deep"].map(class),
            ["ModuleScript", "Folder", "ModuleScript"].map(Some)
        );
    }
    Ok(())
}

#[test]
fn a_built_place_tells_which_scripts_went_where_no_store_is() -> Result<()> {
    let mut wrong = Vec::new();
    for (edit, command) in [
        ("deleted", "lon"),
        ("deleted", "ps"),
        ("given a child", "lon"),
        ("given a child", "ps"),
    ] {
        let fixture = day_fixture()?;
        let mut day = day_of(&fixture, &[("one", "One", "ModuleScript", "root")])?;
        day.run("pl")?;
        let folder = day.root.join("src/ServerStorage");
        let two = folder.join("Two.luau");
        fs::create_dir_all(folder.join("Two"))?;
        fs::write(&two, "return 'two'\n")?;
        fs::write(folder.join("Three.luau"), "return 'three'\n")?;
        day.run("ps")?;
        let store = day.root.join("instances/ServerStorage.renium");
        if store.is_file() {
            fs::remove_file(store)?;
        }
        for node in day.studio.borrow_mut().nodes.values_mut() {
            if node.name == "Two" {
                node.attributes.insert("Kept".into(), "yes".into());
            }
        }
        day.save()?;
        let key = day.identity.pair_key();
        remove_path(&pull_state_path(&day.root, &key))?;
        write_record(day.context, &key, &no_record(&day.identity))?;
        let built = ["src", "instances"].map(PathBuf::from);
        let files = crate::snapshot::export::collect_publish_hashes(&day.root, &built)?;
        remember_place(&day.root, &day.place, &built, &files)?;
        day.reopen()?;
        let mut expected = vec!["ReplicatedStorage/One", "ServerStorage/Three"];
        if edit == "deleted" {
            fs::remove_file(&two)?;
        } else {
            fs::rename(&two, folder.join("Two/init.luau"))?;
            fs::write(folder.join("Two/Child.luau"), "return 'child'\n")?;
            expected.extend(["ServerStorage/Two", "ServerStorage/Two/Child"]);
        }
        day.run_next(command)?;
        let is_kept = (day.studio.borrow().nodes.values())
            .any(|node| node.name == "Two" && node.attributes.contains_key("Kept"));
        let expected = expected
            .into_iter()
            .map(String::from)
            .collect::<BTreeSet<_>>();
        let stand = day.stand()?;
        if stand != [expected.clone(), expected] || is_kept != (edit != "deleted") {
            wrong.push(format!("{edit}, {command}: {stand:?}, kept {is_kept}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    Ok(())
}

#[test]
fn a_script_stays_where_it_moved_when_the_folder_it_left_comes_back() -> Result<()> {
    for (valued, commands) in [
        (false, ["lon", "pl ReplicatedStorage", "lon"]),
        (false, ["ps", "pl ReplicatedStorage", "ps"]),
        (true, ["lon", "pl ReplicatedStorage", "lon"]),
    ] {
        let fixture = day_fixture()?;
        let below = [
            ("outer", "Outer", "Folder", "root"),
            ("inner", "Inner", "Folder", "outer"),
            ("one", "One", "ModuleScript", "inner"),
            ("low", "Low", "ModuleScript", "one"),
            ("two", "Two", "ModuleScript", "root2"),
        ];
        let mut day = day_of(&fixture, &below)?;
        if valued {
            let mut studio = day.studio.borrow_mut();
            let inner = studio.nodes.get_mut("inner").context("no folder")?;
            inner.attributes.insert("Kept".into(), "yes".into());
        }
        day.run("pl")?;
        day.save()?;
        let source = day.root.join("src");
        fs::rename(
            source.join("ReplicatedStorage/Outer/Inner/One"),
            source.join("ServerStorage/Moved"),
        )?;
        day.run_next(commands[0])?;
        day.studio.borrow_mut().nodes.remove("inner");
        day.run_next(commands[1])?;
        day.reopen()?;
        if valued {
            // It may have been moved in Studio, so that is asked.
            day.arm();
            let setup = day.start(writing_pair())?;
            assert!(!setup.conflicts.is_empty(), "{:?}", setup.error);
            continue;
        }
        day.run_next(commands[2])?;
        let expected = [
            "ReplicatedStorage/Outer",
            "ServerStorage/Moved",
            "ServerStorage/Moved/Low",
            "ServerStorage/Two",
        ];
        let expected = expected
            .map(String::from)
            .into_iter()
            .collect::<BTreeSet<_>>();
        assert_eq!(day.stand()?, [expected.clone(), expected], "{commands:?}");
    }
    Ok(())
}

#[test]
fn an_instance_no_pull_read_stays_in_a_place_opened_again() -> Result<()> {
    for command in ["lon", "ps"] {
        let fixture = day_fixture()?;
        let below = [
            ("one", "One", "Folder", "root"),
            ("two", "Two", "Folder", "root"),
            ("value", "Value", "ObjectValue", "root2"),
        ];
        let mut day = day_of(&fixture, &below)?;
        (day.studio.borrow_mut().nodes.get_mut("value"))
            .context("no value")?
            .value = Some("one".into());
        day.run("pl")?;
        {
            let nodes = &mut day.studio.borrow_mut().nodes;
            let mut own = nodes["two"].clone();
            own.name = "Own".into();
            own.parent = Some("root2".into());
            nodes.insert("own".into(), own);
        }
        day.save()?;
        (day.studio.borrow_mut().nodes.get_mut("one"))
            .context("no folder")?
            .parent = Some("two".into());
        // Writes the way to One in the store of the other service.
        day.run_next("pl ReplicatedStorage")?;
        day.reopen()?;
        day.run_next(command)?;
        let [_, studio] = day.stand()?;
        assert!(studio.contains("ServerStorage/Own"), "{command}");
        assert!(studio.contains("ReplicatedStorage/Two/One"), "{command}");
    }
    Ok(())
}

#[test]
fn a_script_missing_in_a_returned_store_stays_beside_a_new_one() -> Result<()> {
    for last in ["lon", "ps"] {
        let fixture = day_fixture()?;
        let below = [
            ("one", "One", "ModuleScript", "root"),
            ("two", "Two", "ModuleScript", "root2"),
        ];
        let mut day = day_of(&fixture, &below)?;
        day.run("pl")?;
        let store = day.root.join("instances/ServerStorage.renium");
        let held = fs::read(&store)?;
        let folder = day.root.join("src/ServerStorage");
        fs::write(folder.join("Three.luau"), "return 'three'\n")?;
        day.run_next("ps")?;
        fs::write(&store, held)?;
        day.run_next("pl")?;
        fs::write(folder.join("Four.luau"), "return 'four'\n")?;
        day.run_next(last)?;
        let expected = [
            "ReplicatedStorage/One",
            "ServerStorage/Four",
            "ServerStorage/Three",
            "ServerStorage/Two",
        ];
        let expected = expected
            .map(String::from)
            .into_iter()
            .collect::<BTreeSet<_>>();
        assert_eq!(day.stand()?, [expected.clone(), expected], "{last}");
    }
    Ok(())
}

#[test]
fn a_new_reference_follows_its_target_where_its_holder_moves_beside_it() -> Result<()> {
    for command in ["lon", "ps"] {
        let fixture = day_fixture()?;
        let below = [
            ("held", "Held", "Folder", "root"),
            ("one", "One", "ModuleScript", "held"),
            ("target", "Target", "Folder", "root2"),
            ("two", "Two", "ModuleScript", "root2"),
        ];
        let mut day = day_of(&fixture, &below)?;
        day.run("pl")?;
        day.edit_row(json!({
            "op": "rename", "service": "ServerStorage", "path": "target", "name": "Renamed",
        }))?;
        let source = day.root.join("src");
        fs::rename(
            source.join("ReplicatedStorage/Held"),
            source.join("ServerStorage/Held"),
        )?;
        let link = Node {
            name: "Link".into(),
            class: "ObjectValue".into(),
            parent: Some("held".into()),
            value: Some("target".into()),
            attributes: BTreeMap::new(),
            source: None,
        };
        (day.studio.borrow_mut().nodes).insert("link".into(), link);
        day.run_next(command)?;
        if command == "ps" {
            day.run_next("pl")?;
        }
        let store = fs::read(day.root.join("instances/ServerStorage.renium"))?;
        let rows = decode_settings_bytecode(&store)?.instances;
        let place = |name: &str| rows.iter().position(|row| row.name == name);
        let link = place("Link").context("no reference")?;
        assert_eq!(
            rows[link].properties["Value"]["instanceIndex"].as_u64(),
            place("Renamed").map(|row| row as u64 + 1),
            "{command}: {:?}",
            rows[link].properties
        );
    }
    Ok(())
}

#[test]
fn a_removed_instance_is_asked_about_when_what_held_it_is_gone_too() -> Result<()> {
    for command in ["pl", "pl ReplicatedStorage"] {
        let fixture = day_fixture()?;
        let below = [
            ("old", "Old", "Folder", "root"),
            ("tool", "Tool", "Folder", "old"),
            ("part", "Part", "Folder", "tool"),
            ("two", "Two", "ModuleScript", "root"),
        ];
        let mut day = day_of(&fixture, &below)?;
        day.run("pl")?;
        {
            let mut studio = day.studio.borrow_mut();
            let tool = studio.nodes.get_mut("tool").context("no tool")?;
            tool.parent = Some("two".into());
            tool.attributes.insert("Kept".into(), "yes".into());
        }
        day.edit_row(json!({"op": "remove", "service": "ReplicatedStorage", "path": "tool"}))?;
        day.studio.borrow_mut().nodes.remove("old");
        day.run_next(command)?;
        day.arm();
        let setup = day.start(writing_pair())?;
        let asked = setup.conflicts.iter().map(|conflict| &conflict.detail);
        let asked = asked.cloned().collect::<Vec<_>>();
        assert!(
            asked.iter().any(|asked| asked.contains("Two/Tool")),
            "{command}: {asked:?} {:?}",
            setup.error
        );
        let [files, studio] = day.stand()?;
        let has = |stand: &BTreeSet<String>| stand.iter().any(|place| place.contains("Tool"));
        assert!(
            !has(&files) && has(&studio),
            "{command}: {files:?} {studio:?}"
        );
    }
    Ok(())
}

#[test]
fn a_script_taken_beside_a_conflict_stays_deleted_when_its_save_opens() -> Result<()> {
    for side in [ConflictSide::Editor, ConflictSide::Studio] {
        let fixture = day_fixture()?;
        let below = [
            ("held", "Held", "Folder", "root"),
            ("two", "Two", "ModuleScript", "root2"),
        ];
        let mut day = day_of(&fixture, &below)?;
        day.run("pl")?;
        let new = Node {
            name: "New".into(),
            class: "ModuleScript".into(),
            parent: Some("root".into()),
            source: Some("return 'new'\n".into()),
            value: None,
            attributes: BTreeMap::new(),
        };
        day.studio.borrow_mut().nodes.insert("new".into(), new);
        day.save()?;
        {
            let mut studio = day.studio.borrow_mut();
            let held = studio.nodes.get_mut("held").context("no folder")?;
            held.attributes.insert("Of".into(), "studio".into());
        }
        day.edit_row(json!({
            "op": "set", "service": "ReplicatedStorage", "path": "held", "attrs": {"Of": "files"},
        }))?;
        day.run_next("pl")?;
        fs::remove_file(day.root.join("src/ReplicatedStorage/New.luau"))?;
        day.reopen()?;
        day.start_deciding(side)?;
        let expected = ["ReplicatedStorage/Held", "ServerStorage/Two"];
        let expected = expected
            .map(String::from)
            .into_iter()
            .collect::<BTreeSet<_>>();
        assert_eq!(day.stand()?, [expected.clone(), expected]);
    }
    Ok(())
}

#[test]
fn a_script_gone_with_its_store_is_not_what_took_its_folder() -> Result<()> {
    for command in ["pl", "pl ReplicatedStorage"] {
        let fixture = day_fixture()?;
        let below = [
            ("held", "Held", "ModuleScript", "root"),
            ("kit", "Kit", "Folder", "held"),
            ("tool", "Tool", "ModuleScript", "kit"),
            ("part", "Part", "Folder", "root2"),
        ];
        let mut day = day_of(&fixture, &below)?;
        day.run("pl")?;
        let source = day.root.join("src");
        let taken = source.join("ServerStorage/Kit/Tool");
        fs::create_dir_all(taken.join("Kit"))?;
        let tool = source.join("ReplicatedStorage/Held/Kit/Tool.luau");
        fs::copy(&tool, taken.join("init.luau"))?;
        fs::rename(&tool, taken.join("Kit/Tool.luau"))?;
        fs::remove_file(day.root.join("instances/ReplicatedStorage.renium"))?;
        fs::remove_dir_all(source.join("ReplicatedStorage"))?;
        day.run_next(command)?;
        day.run_next("ps")?;
        let stand = day.stand()?;
        assert!(
            stand
                .iter()
                .all(|side| side.contains("ReplicatedStorage/Held")),
            "{command}: {stand:?}"
        );
    }
    Ok(())
}

#[test]
fn a_copy_keeps_its_file_when_its_folder_moves_and_an_older_save_opens() -> Result<()> {
    for command in ["ps", "lon"] {
        let fixture = day_fixture()?;
        let below = [
            ("outer", "Outer", "ModuleScript", "root"),
            ("inner", "Inner", "Folder", "outer"),
            ("held", "Held", "Folder", "root"),
            ("tool", "Tool", "ModuleScript", "held"),
        ];
        let mut day = day_of(&fixture, &below)?;
        day.run("pl")?;
        day.save()?;
        let source = day.root.join("src/ReplicatedStorage");
        let held = source.join("Held");
        fs::copy(held.join("Tool.luau"), held.join("Copy.luau"))?;
        {
            let mut studio = day.studio.borrow_mut();
            let held = studio.nodes.get_mut("held").context("no folder")?;
            held.parent = Some("inner".into());
        }
        day.run_next("lon")?;
        fs::remove_file(source.join("Outer/Inner/Held/Tool.luau"))?;
        fs::rename(source.join("Outer"), source.join("Moved"))?;
        day.reopen()?;
        day.run_next(command)?;
        let place = "ReplicatedStorage/Moved/Inner/Held";
        let (copy, tool) = (format!("{place}/Copy"), format!("{place}/Tool"));
        for side in day.stand()? {
            assert!(
                side.contains(&copy) && !side.contains(&tool),
                "{command}: {side:?}"
            );
        }
        let copy = source.join("Moved/Inner/Held/Copy.luau");
        assert!(copy.is_file(), "{command}");
    }
    Ok(())
}

/// `git clean` takes the record of the last sync between two commands.
#[test]
fn edits_after_the_record_went_are_sent_in_every_service() -> Result<()> {
    let fixture = day_fixture()?;
    let below = [
        ("one", "One", "ModuleScript", "root"),
        ("two", "Two", "ModuleScript", "root2"),
    ];
    let mut day = day_of(&fixture, &below)?;
    day.run_next("ps")?;
    reach(day.root.join(".renium"), |at| fs::remove_dir_all(at))?;
    let key = day.identity.pair_key();
    write_record(day.context, &key, &no_record(&day.identity))?;
    for (id, name) in [("one", "One"), ("two", "Two")] {
        let file = (day.scripts()?.into_iter())
            .find(|path| path.file_stem().is_some_and(|stem| stem == name))
            .context("no script")?;
        fs::write(day.root.join(file), "return 'edited'\n")?;
        day.run_next("ps")?;
        let text = day.studio.borrow().nodes[id].source.clone();
        assert_eq!(text.as_deref(), Some("return 'edited'\n"), "{name}");
    }
    Ok(())
}

#[test]
fn edited_copies_keep_their_files_when_their_folder_moves_and_an_older_save_opens() -> Result<()> {
    let fixture = day_fixture()?;
    let below = [
        ("one", "One", "ModuleScript", "root"),
        ("in", "In", "Folder", "one"),
        ("tool", "Tool", "ModuleScript", "in"),
        ("far", "Far", "Folder", "root"),
    ];
    let mut day = day_of(&fixture, &below)?;
    let text = "-- a\n-- b\n-- c\n-- d\n";
    let own = "-- p\n-- q\n-- r\n-- s\n";
    for (id, text) in [("one", own), ("tool", text)] {
        let mut studio = day.studio.borrow_mut();
        let node = studio.nodes.get_mut(id).context("no script")?;
        node.source = Some(text.into());
    }
    day.run("pl")?;
    day.save()?;
    let source = day.root.join("src/ReplicatedStorage");
    let [late, copy] = [format!("-- e\n-- f\n{text}"), format!("{text}-- g\n")];
    fs::rename(
        source.join("One/In/Tool.luau"),
        source.join("One/In/Late.luau"),
    )?;
    day.run_next("ps")?;
    fs::create_dir(source.join("One/In/In"))?;
    fs::write(source.join("One/In/In/Tool.luau"), text)?;
    fs::write(source.join("One/In/Late.luau"), &late)?;
    fs::write(source.join("One/init.luau"), format!("{own}-- t\n"))?;
    day.run_next("ps")?;
    fs::write(source.join("One/In/In/Tool.luau"), &copy)?;
    day.run_next("ps")?;
    fs::create_dir_all(source.join("Far"))?;
    fs::rename(source.join("One"), source.join("Far/Moved"))?;
    day.reopen()?;
    day.run_next("ps")?;
    let folder = source.join("Far/Moved/In");
    assert_eq!(fs::read_to_string(folder.join("Late.luau"))?, late);
    assert_eq!(fs::read_to_string(folder.join("In/Tool.luau"))?, copy);
    Ok(())
}

#[test]
fn a_script_and_its_namesake_in_studio_keep_their_texts_when_their_folder_is_renamed() -> Result<()>
{
    // Studio has the copy ahead of the script or behind it, as their ids sort.
    for copy in ["a", "z"] {
        let fixture = day_fixture()?;
        let below = [
            ("outer", "Outer", "Folder", "root"),
            ("m", "Tool", "ModuleScript", "outer"),
        ];
        let mut day = day_of(&fixture, &below)?;
        let text = |day: &Day, id: &str| day.studio.borrow().nodes[id].source.clone();
        let own = Some("return 'copy'\n".to_owned());
        let of_files = text(&day, "m");
        {
            let mut studio = day.studio.borrow_mut();
            let mut node = studio.nodes["m"].clone();
            node.source.clone_from(&own);
            studio.nodes.insert(copy.into(), node);
        }
        day.run_next("ps")?;
        let source = day.root.join("src/ReplicatedStorage");
        fs::rename(source.join("Outer"), source.join("Moved"))?;
        day.run_next("ps")?;
        assert_eq!(
            [text(&day, "m"), text(&day, copy)],
            [of_files, own],
            "{copy}"
        );
    }
    Ok(())
}

#[test]
fn a_moved_script_keeps_its_references_when_a_copy_took_its_place() -> Result<()> {
    let fixture = day_fixture()?;
    let below = [
        ("tool", "Tool", "ModuleScript", "root"),
        ("part", "Part", "Folder", "tool"),
        ("leads", "Leads", "ObjectValue", "root2"),
    ];
    let mut day = day_of(&fixture, &below)?;
    {
        let mut studio = day.studio.borrow_mut();
        let leads = studio.nodes.get_mut("leads").context("no value")?;
        leads.value = Some("tool".into());
    }
    day.run("pl")?;
    day.save()?;
    let source = day.root.join("src");
    let moved = source.join("ServerStorage/Tool");
    fs::rename(source.join("ReplicatedStorage/Tool"), &moved)?;
    day.run_next("lon")?;
    let copy = source.join("ReplicatedStorage/Tool.luau");
    fs::create_dir_all(source.join("ReplicatedStorage"))?;
    fs::copy(moved.join("init.luau"), copy)?;
    day.run_next("lon")?;
    day.reopen()?;
    day.run_next("pl")?;
    {
        let mut studio = day.studio.borrow_mut();
        let mut again = studio.nodes["leads"].clone();
        again.parent = Some("root".into());
        studio.nodes.insert("again".into(), again);
    }
    day.run_next("lon")?;
    for side in day.references()? {
        for id in ["leads", "again"] {
            assert_eq!(side[id].as_deref(), Some("tool"), "{id}: {side:?}");
        }
    }
    Ok(())
}

#[test]
fn a_folder_that_loses_its_number_takes_its_new_scripts_along() -> Result<()> {
    let cases = ["lon", "ps"].into_iter().flat_map(|command| {
        [false, true]
            .into_iter()
            .flat_map(move |goes| ["Last", "New", "In/New"].map(|new| (command, goes, new)))
    });
    let mut checks = Cases::default();
    for (command, goes, new) in cases {
        checks.add(move |_| {
            let fixture = day_fixture()?;
            let mut day = day_of(
                &fixture,
                &[
                    ("kit", "Kit", "Folder", "root"),
                    ("one", "One", "ModuleScript", "kit"),
                    ("twin", "Kit", "Folder", "root"),
                    ("two", "Two", "ModuleScript", "twin"),
                    ("in", "In", "Folder", "twin"),
                    ("deep", "Deep", "ModuleScript", "in"),
                ],
            )?;
            for id in ["one", "two", "deep"] {
                let mut studio = day.studio.borrow_mut();
                studio.nodes.get_mut(id).unwrap().source = Some(format!("return '{id}'\n"));
            }
            day.run("pl")?;
            let scripts = day.root.join("src/ReplicatedStorage");
            if goes {
                fs::remove_dir_all(scripts.join("Kit"))?;
            } else {
                fs::rename(scripts.join("Kit"), scripts.join("Box"))?;
            }
            let file = scripts.join(format!("Kit_2/{new}.luau"));
            if new == "Last" {
                fs::rename(scripts.join("Kit_2/Two.luau"), file)?;
            } else {
                fs::write(file, "return 'new'\n")?;
            }
            day.run(command)?;
            let mut stand = ["Kit", "Kit/In", "Kit/In/Deep"].map(String::from).to_vec();
            stand.push(format!("Kit/{new}"));
            if new != "Last" {
                stand.push("Kit/Two".into());
            }
            if !goes {
                stand.extend(["Box", "Box/One"].map(String::from));
            }
            let stand = stand.iter().map(|path| format!("ReplicatedStorage/{path}"));
            let stand = stand.collect::<BTreeSet<_>>();
            let what = format!("{command}, {goes}, {new}");
            assert_eq!(day.stand()?, [stand.clone(), stand], "{what}");
            assert!(!scripts.join("Kit_2").exists(), "{what}");
            Ok(())
        });
    }
    checks.run()
}

#[test]
fn a_script_back_at_its_first_place_keeps_what_studio_gave_it() -> Result<()> {
    for command in ["ps", "lon"] {
        let fixture = day_fixture()?;
        let nodes = [
            ("kit", "Kit", "Folder", "root"),
            ("base", "Base", "ModuleScript", "kit"),
            ("stay", "Stay", "ModuleScript", "root2"),
        ];
        let mut day = day_of(&fixture, &nodes)?;
        day.run("pl")?;
        let [first, second] = ["ReplicatedStorage/Kit", "ServerStorage"]
            .map(|at| day.root.join("src").join(at).join("Code.luau"));
        fs::write(&first, "return 'code'\n")?;
        day.run("lon")?;
        fs::rename(&first, &second)?;
        day.run("lon")?;
        let codes = |day: &Day<'_>| {
            let studio = day.studio.borrow();
            let codes = studio.nodes.iter().filter(|(_, node)| node.name == "Code");
            codes.map(|(id, _)| id.clone()).collect::<Vec<_>>()
        };
        let id = codes(&day)[0].clone();
        let marked = BTreeMap::from([("K1".to_string(), "a66".to_string())]);
        (day.studio.borrow_mut().nodes.get_mut(&id).unwrap())
            .attributes
            .clone_from(&marked);
        day.run("pl")?;
        fs::remove_file(day.root.join(&day.scopes["ServerStorage"][0]))?;
        fs::rename(&second, &first)?;
        day.run(command)?;
        assert_eq!(codes(&day), std::slice::from_ref(&id), "{command}");
        let studio = day.studio.borrow();
        let held = &studio.nodes[&id];
        assert_eq!(held.parent.as_deref(), Some("kit"), "{command}");
        assert_eq!(held.attributes, marked, "{command}");
    }
    Ok(())
}

#[test]
fn a_push_of_one_file_that_makes_something_anew_leaves_the_others_alone() -> Result<()> {
    for (class, other) in ["UnionOperation", "Model"]
        .into_iter()
        .flat_map(|class| ["as it was", "edited", "gone"].map(|other| (class, other)))
    {
        let what = format!("{class}, the other store {other}");
        let fixture = day_fixture()?;
        let nodes = [
            ("box", "Box", "Folder", "root"),
            ("lens", "Lens", "UnionOperation", "box"),
            ("bend", "Bend", "StringValue", "lens"),
            ("far", "Far", "ObjectValue", "root2"),
            ("price", "Price", "StringValue", "root2"),
            ("tool", "Tool", "ModuleScript", "root2"),
        ];
        let mut day = day_of(&fixture, &nodes)?;
        for (id, value) in [("lens", "flat"), ("far", "lens"), ("price", "one")] {
            let mut studio = day.studio.borrow_mut();
            studio.nodes.get_mut(id).unwrap().value = Some(value.into());
        }
        day.run("pl")?;
        let stores = ["ReplicatedStorage", "ServerStorage"];
        let [store, beside] = stores.map(|service| day.root.join(&day.scopes[service][0]));
        let mut held = SettingsBytecode::read_file(&store)?;
        let lens = held.instances.iter_mut().find(|row| row.name == "Lens");
        let lens = lens.unwrap();
        lens.class_name = class.into();
        let (name, shape) = valued("UnionOperation", "bent");
        lens.properties.remove(name);
        if class == "UnionOperation" {
            lens.properties.insert(name.into(), shape);
        }
        fs::write(&store, encode_settings_bytecode(&held)?)?;
        match other {
            "edited" => {
                let mut held = SettingsBytecode::read_file(&beside)?;
                let price = held.instances.iter_mut().find(|row| row.name == "Price");
                (price.unwrap().properties).insert("Value".into(), json!("two"));
                fs::write(&beside, encode_settings_bytecode(&held)?)?;
            }
            "gone" => fs::remove_file(&beside)?,
            _ => {}
        }
        let files = fs::read(&beside).ok();
        let before = day.places_there();
        day.run("ps instances/ReplicatedStorage.renium")
            .with_context(|| what.clone())?;
        assert_eq!(day.places_there(), before, "{what}");
        assert_eq!(fs::read(&beside).ok(), files, "{what}");
        let studio = day.studio.borrow().nodes.clone();
        let named = |name: &str| studio.values().find(|node| node.name == name).unwrap();
        assert_eq!(named("Lens").class, class, "{what}");
        assert_eq!(named("Price").value.as_deref(), Some("one"), "{what}");
        let far = named("Far").value.as_ref().map(|id| day.names_of_node(id));
        assert_eq!(far.as_deref(), Some("ReplicatedStorage/Box/Lens"), "{what}");
        assert_eq!(
            named("Tool").source.as_deref(),
            Some("return 'tool'\n"),
            "{what}"
        );
    }
    Ok(())
}

#[test]
fn what_stands_in_a_union_stays_when_its_shape_changes() -> Result<()> {
    let one_file = "ps instances/ReplicatedStorage.renium";
    let runs = ["ps", one_file, "lon"].into_iter().flat_map(|command| {
        let own = [false, true].map(move |own| [(command, false, own), (command, true, own)]);
        own.into_iter().flatten()
    });
    let mut checks = Cases::default();
    for (command, saved, has_own) in runs {
        checks.add(move |_| {
            let what = format!("{command}, saved before: {saved}, more in Studio: {has_own}");
            let fixture = day_fixture()?;
            let nodes = [
                ("box", "Box", "Folder", "root"),
                ("lens", "Lens", "UnionOperation", "box"),
                ("bend", "Bend", "StringValue", "lens"),
                ("deep", "Deep", "Folder", "bend"),
                ("code", "Code", "ModuleScript", "lens"),
                ("at", "At", "ObjectValue", "box"),
                ("far", "Far", "ObjectValue", "root2"),
                ("away", "Away", "ObjectValue", "lens"),
            ];
            let mut day = day_of(&fixture, &nodes)?;
            let give = |day: &Day<'_>, values: &[(&str, &str)]| {
                let mut studio = day.studio.borrow_mut();
                for (id, value) in values {
                    studio.nodes.get_mut(*id).unwrap().value = Some((*value).into());
                }
            };
            let values = [
                ("lens", "flat"),
                ("bend", "b"),
                ("at", "bend"),
                ("far", "lens"),
                ("away", "box"),
            ];
            give(&day, &values);
            day.run("pl")?;
            if saved {
                day.save()?;
                let mut studio = day.studio.borrow_mut();
                for id in studio.subtree("lens") {
                    let mut node = studio.nodes.remove(&id).unwrap();
                    node.parent = node.parent.map(|above| match above.as_str() {
                        "box" => above,
                        _ => format!("{above}2"),
                    });
                    studio.nodes.insert(format!("{id}2"), node);
                }
                drop(studio);
                give(
                    &day,
                    &[("lens2", "bent"), ("at", "bend2"), ("far", "lens2")],
                );
                day.run("pl")?;
                day.reopen()?;
            } else {
                let store = day.root.join(&day.scopes["ReplicatedStorage"][0]);
                let mut held = SettingsBytecode::read_file(&store)?;
                let lens = held.instances.iter_mut().find(|row| row.name == "Lens");
                let (name, shape) = valued("UnionOperation", "bent");
                lens.unwrap().properties.insert(name.into(), shape);
                fs::write(&store, encode_settings_bytecode(&held)?)?;
            }
            let mut stands = vec![
                "ReplicatedStorage/Box/At = ReplicatedStorage/Box/Lens/Bend",
                "ReplicatedStorage/Box/Lens = bent",
                "ReplicatedStorage/Box/Lens/Away = ReplicatedStorage/Box",
                "ReplicatedStorage/Box/Lens/Bend = b",
                "ReplicatedStorage/Box/Lens/Code = return 'code'\n",
                "ServerStorage/Far = ReplicatedStorage/Box/Lens",
            ];
            if has_own {
                let own = [
                    ("own", "Own", "StringValue", "lens", Some("o")),
                    ("mine", "Mine", "ModuleScript", "bend", None),
                    ("to", "To", "ObjectValue", "root2", Some("own")),
                    ("in", "In", "ObjectValue", "bend", Some("code")),
                ];
                let mut studio = day.studio.borrow_mut();
                for (id, name, class, parent, value) in own {
                    let node = Node {
                        name: name.into(),
                        class: class.into(),
                        parent: Some(parent.into()),
                        source: (class == "ModuleScript").then(|| "return 'mine'\n".into()),
                        value: value.map(str::to_string),
                        attributes: BTreeMap::new(),
                    };
                    studio.nodes.insert(id.into(), node);
                }
                stands.extend([
                    "ReplicatedStorage/Box/Lens/Bend/In = ReplicatedStorage/Box/Lens/Code",
                    "ReplicatedStorage/Box/Lens/Bend/Mine = return 'mine'\n",
                    "ReplicatedStorage/Box/Lens/Own = o",
                    "ServerStorage/To = ReplicatedStorage/Box/Lens/Own",
                ]);
                stands.sort_unstable();
            }
            let held = |day: &Day<'_>| {
                let nodes = day.studio.borrow().nodes.clone();
                let held = nodes.iter().filter_map(|(id, node)| {
                    let value = match (&node.value, node.class.as_str()) {
                        (Some(target), "ObjectValue") => day.names_of_node(target),
                        (value, _) => value.clone().or_else(|| node.source.clone())?,
                    };
                    Some(format!("{} = {value}", day.names_of_node(id)))
                });
                let mut held = held.collect::<Vec<_>>();
                held.sort_unstable();
                held
            };
            for command in [command, "lon"] {
                day.run(command).with_context(|| what.clone())?;
                assert_eq!(held(&day), stands, "{what}");
            }
            let [files, studio] = day.stand()?;
            assert_eq!(files, studio, "{what}");
            assert_eq!(day.unsettled()?, None, "{what}");
            let code = day.root.join("src/ReplicatedStorage/Box/Lens/Code.luau");
            assert_eq!(fs::read_to_string(code)?, "return 'code'\n", "{what}");
            Ok(())
        });
    }
    checks.run()
}

#[test]
fn a_script_that_leaves_a_store_that_is_gone_stays_the_same() -> Result<()> {
    for command in ["ps", "lon"] {
        for from_file in [false, true] {
            let fixture = day_fixture()?;
            let nodes = [
                ("kit", "Kit", "Folder", "root"),
                ("base", "Base", "ModuleScript", "kit"),
                ("stay", "Stay", "ModuleScript", "root2"),
                ("link", "Link", "ObjectValue", "root2"),
                ("code", "Code", "ModuleScript", "root2"),
            ];
            let mut day = day_of(&fixture, &nodes[..if from_file { 4 } else { 5 }])?;
            day.run("pl")?;
            let folder = day.root.join("src");
            let [new, old] = ["ReplicatedStorage/Kit", "ServerStorage"]
                .map(|at| folder.join(at).join("Code.luau"));
            if from_file {
                fs::write(&new, "return 'code'\n")?;
                day.run("lon")?;
                fs::rename(&new, &old)?;
                day.run("lon")?;
            }
            let code = |day: &Day<'_>| {
                let studio = day.studio.borrow();
                let codes = studio.nodes.iter().filter(|(_, node)| node.name == "Code");
                codes
                    .map(|(id, node)| (id.clone(), node.clone()))
                    .collect::<Vec<_>>()
            };
            let id = code(&day)[0].0.clone();
            (day.studio.borrow_mut().nodes.get_mut("link").unwrap()).value = Some(id.clone());
            let marked = [("K1".to_string(), "a66".to_string())];
            (day.studio.borrow_mut().nodes.get_mut(&id).unwrap()).attributes =
                marked.clone().into();
            day.run("pl")?;
            let store = day.root.join(&day.scopes["ServerStorage"][0]);
            let held = fs::read(&store)?;
            fs::remove_file(&store)?;
            fs::rename(&old, &new)?;
            for back in [false, true] {
                if back {
                    fs::write(&store, &held)?;
                }
                day.run(if back { "lon" } else { command })?;
                let what = format!("{command}, {from_file}, {back}");
                let [(now, node)] = &code(&day)[..] else {
                    panic!("{what}: {:?}", code(&day));
                };
                assert_eq!((now, node.parent.as_deref()), (&id, Some("kit")), "{what}");
                assert_eq!(node.attributes, marked.clone().into(), "{what}");
                let studio = day.studio.borrow();
                assert_eq!(studio.nodes["link"].value.as_ref(), Some(&id), "{what}");
            }
            let path = path_of_reference(&day, "Link")?;
            assert_eq!(path, ["ReplicatedStorage", "Kit", "Code"], "{command}");
        }
    }
    Ok(())
}

#[test]
fn a_script_that_left_a_store_that_is_gone_can_come_back_with_it() -> Result<()> {
    let mut checks = Cases::default();
    for (command, back) in [("ps", "pl"), ("ps", "lon"), ("lon", "pl"), ("lon", "lon")] {
        for stays in [false, true] {
            checks.add(move |_| {
                let fixture = day_fixture()?;
                let nodes = [
                    ("kit", "Kit", "Folder", "root"),
                    ("base", "Base", "ModuleScript", "kit"),
                    ("own", "Own", "Folder", "root2"),
                    ("code", "Code", "ModuleScript", "own"),
                    ("link", "Link", "ObjectValue", "root"),
                ];
                let mut day = day_of(&fixture, &nodes)?;
                {
                    let mut studio = day.studio.borrow_mut();
                    studio.nodes.get_mut("link").unwrap().value = Some("code".into());
                    let code = studio.nodes.get_mut("code").unwrap();
                    code.attributes.insert("K1".into(), "a66".into());
                }
                day.run("lon")?;
                let store = day.root.join(&day.scopes["ServerStorage"][0]);
                let held = fs::read(&store)?;
                let [first, second] = ["ServerStorage/Own", "ReplicatedStorage/Kit/Own"]
                    .map(|folder| day.root.join("src").join(folder));
                fs::remove_file(&store)?;
                fs::rename(&first, &second)?;
                day.run(command)?;
                fs::write(&store, &held)?;
                if stays {
                    fs::create_dir_all(&first)?;
                    fs::copy(second.join("Code.luau"), first.join("Code.luau"))?;
                } else {
                    fs::rename(&second, &first)?;
                }
                for next in [back, "lon"] {
                    day.run(next)?;
                }
                let what = format!("{command}, {back}, {stays}");
                let studio = day.studio.borrow();
                let codes = studio.nodes.iter().filter(|(_, node)| node.name == "Code");
                let codes = codes.collect::<Vec<_>>();
                assert_eq!(codes.len(), 1 + usize::from(stays), "{what}");
                let link = studio.nodes["link"].value.as_ref();
                let target = codes.iter().find(|(id, _)| Some(*id) == link);
                let (_, target) = target.with_context(|| format!("{what}: it leads nowhere"))?;
                assert_eq!(target.attributes["K1"], "a66", "{what}");
                drop(studio);
                assert_eq!(day.unsettled()?, None, "{what}");
                Ok(())
            });
        }
    }
    checks.run()
}

#[test]
fn a_new_script_where_another_was_gets_an_id_of_its_own() -> Result<()> {
    for command in ["lon", "ps"] {
        let fixture = day_fixture()?;
        let nodes = [
            ("kit", "Kit", "Folder", "root"),
            ("base", "Base", "ModuleScript", "kit"),
            ("stay", "Stay", "ModuleScript", "root2"),
        ];
        let mut day = day_of(&fixture, &nodes)?;
        day.run("pl")?;
        let [first, second] = ["ReplicatedStorage/Kit", "ServerStorage"]
            .map(|at| day.root.join("src").join(at).join("Code.luau"));
        fs::write(&first, "return 'code'\n")?;
        day.run("lon")?;
        fs::rename(&first, &second)?;
        day.run("lon")?;
        fs::copy(&second, &first)?;
        day.run(command)?;
        let mut ids = Vec::new();
        for service in ["ReplicatedStorage", "ServerStorage"] {
            let store = SettingsBytecode::read_file(&day.root.join(&day.scopes[service][0]))?;
            let codes = store.instances.into_iter().filter(|row| row.name == "Code");
            ids.extend(codes.map(|row| row.settings_id));
        }
        assert_eq!(ids.len(), 2, "{command}");
        assert_ne!(ids[0], ids[1], "{command}");
    }
    Ok(())
}

#[test]
fn what_a_pull_took_out_half_moved_stays_one_when_the_files_get_it_back() -> Result<()> {
    let mut checks = Cases::default();
    for class in ["StringValue", "Folder", "ModuleScript"] {
        for edited in [false, true] {
            for command in ["ps", "lon", "pl"] {
                checks.add(move |_| {
                    let what = format!("{class}, edited {edited}, {command}");
                    let fixture = day_fixture()?;
                    let mut day = day_of(
                        &fixture,
                        &[
                            ("kit", "Kit", "Folder", "root"),
                            ("gone", "Gone", class, "kit"),
                            ("in", "In", "StringValue", "gone"),
                            ("to", "To", "ObjectValue", "kit"),
                            ("bag", "Bag", "Folder", "root2"),
                        ],
                    )?;
                    for (id, value) in [("in", "i"), ("to", "gone")] {
                        day.studio.borrow_mut().nodes.get_mut(id).unwrap().value =
                            Some(value.into());
                    }
                    day.run("pl")?;
                    let before = day.files()?;
                    {
                        let nodes = &mut day.studio.borrow_mut().nodes;
                        nodes.get_mut("gone").unwrap().parent = Some("bag".into());
                        if edited {
                            nodes.get_mut("in").unwrap().value = Some("mine".into());
                        }
                    }
                    day.run("pl ReplicatedStorage")?;
                    let after = day.files()?;
                    let paths = (after.entries.keys().chain(before.entries.keys())).cloned();
                    apply_snapshot_paths(&day.root, &paths.collect(), &before)?;
                    for command in [command, "lon", "pl"] {
                        day.run(command).with_context(|| what.clone())?;
                    }
                    for side in day.stand()? {
                        let held = side.iter().filter(|path| path.contains("Gone"));
                        let held = held.map(String::as_str).collect::<Vec<_>>();
                        let there = ["ServerStorage/Bag/Gone", "ServerStorage/Bag/Gone/In"];
                        assert_eq!(held, there, "{what}");
                    }
                    let studio = day.studio.borrow();
                    let value = |id: &str| studio.nodes[id].value.clone().unwrap_or_default();
                    let mine = if edited { "mine" } else { "i" };
                    assert_eq!([value("in"), value("to")], [mine, "gone"], "{what}");
                    Ok(())
                });
            }
        }
    }
    checks.run()
}

#[test]
fn what_studio_deleted_comes_back_when_the_files_get_it_back() -> Result<()> {
    for class in ["Folder", "ModuleScript"] {
        for command in ["ps", "lon"] {
            let fixture = day_fixture()?;
            let mut day = day_of(
                &fixture,
                &[
                    ("kit", "Kit", "Folder", "root"),
                    ("gone", "Gone", class, "kit"),
                    ("bag", "Bag", "Folder", "root2"),
                ],
            )?;
            let before = day.files()?;
            {
                let nodes = &mut day.studio.borrow_mut().nodes;
                nodes.remove("gone");
                let mut new = nodes["bag"].clone();
                (new.name, new.parent) = ("Gone".into(), Some("bag".into()));
                nodes.insert("other".into(), new);
            }
            day.run("pl ReplicatedStorage")?;
            let after = day.files()?;
            let paths = (after.entries.keys().chain(before.entries.keys())).cloned();
            apply_snapshot_paths(&day.root, &paths.collect(), &before)?;
            day.run(command)?;
            for side in day.stand()? {
                assert!(
                    side.contains("ReplicatedStorage/Kit/Gone"),
                    "{class}, {command}"
                );
            }
        }
    }
    Ok(())
}

/// The files got a new script in the folder of a script or folder they removed,
/// which a decision for what Studio made below it brings back.
#[test]
fn a_new_script_goes_below_the_removed_one_that_a_decision_brings_back() -> Result<()> {
    let below = [
        ("tool", "Tool", "Folder", "root"),
        ("grip", "Grip", "ModuleScript", "tool"),
    ];
    for (rows, files, pulls) in [
        (
            &[("tool", "Tool", "ModuleScript", "root")][..],
            "Tool.luau",
            false,
        ),
        (
            &[("tool", "Tool", "ModuleScript", "root")],
            "Tool.luau",
            true,
        ),
        (&below, "Tool/Grip.luau", false),
        (&below, "Tool/Grip.luau", true),
    ] {
        let what = format!("{files}, {pulls}");
        let fixture = day_fixture()?;
        let mut day = day_of(&fixture, rows)?;
        let own = Node {
            name: "Own".into(),
            parent: Some("tool".into()),
            ..day.studio.borrow().nodes[rows[rows.len() - 1].0].clone()
        };
        day.studio.borrow_mut().nodes.insert("own".into(), own);
        let folder = day.root.join("src/ReplicatedStorage");
        fs::remove_file(folder.join(files))?;
        if folder.join("Tool").is_dir() {
            fs::remove_dir(folder.join("Tool"))?;
        }
        if pulls {
            day.run("pl")?;
        }
        fs::create_dir_all(folder.join("Tool"))?;
        fs::write(folder.join("Tool/Gear.luau"), "return 'gear'\n")?;
        day.start_deciding(ConflictSide::Studio)?;
        let wanted = ["Tool", "Tool/Gear", "Tool/Own"].map(|at| format!("ReplicatedStorage/{at}"));
        for side in day.stand()? {
            assert_eq!(Vec::from_iter(side), wanted, "{what}");
        }
        assert_eq!(day.studio.borrow().nodes.len(), 5, "{what}");
    }
    Ok(())
}

/// The files remove a script and put another one into its folder, which is the
/// instance the script was: what refers to that goes on to do so.
#[test]
fn a_reference_stays_on_the_folder_that_a_removed_script_leaves() -> Result<()> {
    for command in ["ps", "lon"] {
        for (is_synced, pulls) in [(true, false), (true, true), (false, true)] {
            let what = format!("{command}, {is_synced}, {pulls}");
            let fixture = day_fixture()?;
            let below = [
                ("tool", "Tool", "ModuleScript", "root"),
                ("link", "Link", "ObjectValue", "root2"),
            ];
            let mut day = day_of(&fixture, &below)?;
            let refer = |day: &Day<'_>| {
                let mut studio = day.studio.borrow_mut();
                studio.nodes.get_mut("link").unwrap().value = Some("tool".into());
            };
            if is_synced {
                refer(&day);
            }
            day.run("lon")?;
            let folder = day.root.join("src/ReplicatedStorage");
            fs::remove_file(folder.join("Tool.luau"))?;
            fs::create_dir_all(folder.join("Tool"))?;
            fs::write(folder.join("Tool/Gear.luau"), "return 'gear'\n")?;
            if !is_synced {
                refer(&day);
            }
            if pulls {
                day.run("pl")?;
            }
            day.run(command)?;
            let studio = day.studio.borrow();
            assert_eq!(studio.nodes["tool"].class, "Folder", "{what}");
            let target = studio.nodes["link"].value.as_deref();
            assert_eq!(target, Some("tool"), "{what}");
            drop(studio);
            let path = path_of_reference(&day, "Link")?;
            assert_eq!(path, ["ReplicatedStorage", "Tool"], "{what}");
        }
    }
    Ok(())
}

/// The folder a script stands in is a script's on the other branch, whose store
/// has no row of the first one yet.
#[test]
fn a_script_goes_into_the_script_that_has_the_place_of_its_folder() -> Result<()> {
    for command in ["lon", "ps"] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("tool", "Tool", "ModuleScript", "root"),
                ("grip", "Grip", "ModuleScript", "tool"),
            ],
        )?;
        let folder = day.root.join("src/ReplicatedStorage/Tool");
        fs::write(folder.join("Gear.luau"), "return 'gear'\n")?;
        let before = day.files()?;
        let there = day.root.join("src/ServerStorage/Tool");
        fs::create_dir_all(&there)?;
        for file in ["init.luau", "Grip.luau"] {
            fs::rename(folder.join(file), there.join(file))?;
        }
        day.run("lon")?;
        let after = day.files()?;
        assert!(day.stand()?[1].contains("ReplicatedStorage/Tool/Gear"));
        let paths = (after.entries.keys().chain(before.entries.keys())).cloned();
        apply_snapshot_paths(&day.root, &paths.collect(), &before)?;
        day.run(command)?;
        let wanted = ["Tool", "Tool/Gear", "Tool/Grip"].map(|at| format!("ReplicatedStorage/{at}"));
        for side in day.stand()? {
            assert_eq!(Vec::from_iter(side), wanted, "{command}");
        }
        assert_eq!(day.studio.borrow().nodes.len(), 5, "{command}");
    }
    Ok(())
}

#[test]
fn a_folder_both_sides_renamed_stays_one_where_its_store_is_gone() -> Result<()> {
    let folder = "src/ReplicatedStorage";
    let mut checks = Cases::default();
    for (above, first, beside) in [
        ("Top", "pl", ""),
        ("Above", "pl", ""),
        ("Top", "lon", ""),
        ("Above", "ps", ""),
        ("Above", "pl", "edited"),
        ("Above", "pl", "away"),
    ] {
        for side in [ConflictSide::Studio, ConflictSide::Editor] {
            checks.add(move |_| {
                let what = format!("{above}, {first}, {beside}, {side:?}");
                let fixture = day_fixture()?;
                let mut day = day_of(
                    &fixture,
                    &[
                        ("top", "Top", "Folder", "root"),
                        ("fold", "Fold", "Folder", "top"),
                        ("mid", "Mid", "StringValue", "fold"),
                        ("code", "Code", "ModuleScript", "mid"),
                        ("other", "Other", "Folder", "root2"),
                    ],
                )?;
                if beside == "edited" {
                    day.edit_row(
                        json!({"op": "set", "path": "ServerStorage.Other", "attrs": {"K": 1}}),
                    )?;
                } else if beside == "away" {
                    fs::remove_file(day.root.join(&day.scopes["ServerStorage"][0]))?;
                }
                let source = day.root.join(folder);
                fs::rename(source.join("Top/Fold"), source.join("Top/Mine"))?;
                (day.studio.borrow_mut().nodes.get_mut("fold").unwrap()).name = "Theirs".into();
                fs::remove_file(day.root.join(&day.scopes["ReplicatedStorage"][0]))?;
                if first != "pl" {
                    assert!(day.run(first).is_err(), "{what}");
                }
                day.run("pl").with_context(|| what.clone())?;
                if above != "Top" {
                    fs::rename(source.join("Top"), source.join(above))?;
                }
                assert!(day.run("lon").is_err(), "{what}");
                day.start_deciding(side).with_context(|| what.clone())?;
                day.run("pl")?;
                let name = ["Theirs", "Mine"][usize::from(side == ConflictSide::Editor)];
                for side in day.stand()? {
                    let held = side.iter().filter(|path| path.ends_with("/Code"));
                    let there = format!("ReplicatedStorage/{above}/{name}/Mid/Code");
                    assert_eq!(held.collect::<Vec<_>>(), [&there], "{what}");
                }
                Ok(())
            });
        }
    }
    checks.run()
}

/// What the files have of the instance `name` of `service`: its number, its
/// attributes and the instance it stands in.
fn row_in_files(
    day: &Day<'_>,
    service: &str,
    name: &str,
) -> Result<Option<(Value, Value, String)>> {
    let store = SettingsBytecode::read_file(&day.root.join(&day.scopes[service][0]))?;
    let row = store.instances.iter().find(|row| row.name == name);
    Ok(row.map(|row| {
        let above = row.parent_index.map(|at| store.instances[at].name.clone());
        let value = row.properties.get("Value").cloned().unwrap_or_default();
        (value, json!(row.attributes), above.unwrap_or_default())
    }))
}

/// A day whose two services hold a script each, and one a `Mark` and a box of
/// it too, with Studio's switches set and `edit` made there.
fn day_held_back<'a>(
    fixture: &'a Fixture,
    switches: [bool; 2],
    edit: impl Fn(&mut BTreeMap<String, Node>),
) -> Result<Day<'a>> {
    let day = day_of(
        fixture,
        &[
            ("kit", "Kit", "Folder", "root"),
            ("code", "Code", "ModuleScript", "kit"),
            ("box", "Box", "Folder", "root"),
            ("mark", "Mark", "StringValue", "box"),
            ("other", "Other", "ModuleScript", "root2"),
        ],
    )?;
    let mut tracker = day.tracker.lock_recover();
    (tracker.switches, tracker.renumbers) = (switches, true);
    drop(tracker);
    let mut studio = day.studio.borrow_mut();
    edit(&mut studio.nodes);
    for script in ["code", "other"] {
        studio.nodes.get_mut(script).unwrap().source = Some(format!("return '{script} new'\n"));
    }
    drop(studio);
    Ok(day)
}

/// Has Studio give proofs, and each command go by what the one before it knows.
const KNOWN: &str = "known";

const TAKES: [&[&str]; 11] = [
    &["pl"],
    &["pl ReplicatedStorage", "pl ServerStorage"],
    &["lon"],
    &["ps", "pl"],
    &["ps", "lon", "pl"],
    &[KNOWN, "pl", "pl"],
    &[KNOWN, "pl", "ps", "pl", "ps"],
    &[KNOWN, "pl", "lon", "pl", "lon"],
    &[KNOWN, "ps", "pl", "lon", "pl"],
    &[KNOWN, "lon", "ps", "lon", "pl"],
    &[
        KNOWN,
        "pl",
        "pl ReplicatedStorage",
        "pl ServerStorage",
        "ps",
    ],
];

#[test]
fn what_a_switch_of_the_panel_holds_back_stays_in_studio_until_it_is_changed() -> Result<()> {
    let held = |nodes: &mut BTreeMap<String, Node>| {
        let mark = nodes.get_mut("mark").unwrap();
        mark.value = Some("studio".into());
        mark.attributes.insert("Own".into(), "studio".into());
    };
    let mut checks = Cases::default();
    for switches in [[true, false], [false, true], [true, true]] {
        for takes in TAKES {
            checks.add(move |_| {
                let what = format!("{switches:?} {takes:?}");
                let fixture = day_fixture()?;
                let mut day = day_held_back(&fixture, switches, held)?;
                let before = row_in_files(&day, "ReplicatedStorage", "Mark")?;
                for command in takes {
                    let told = day.run(command).with_context(|| what.clone())?;
                    let now = row_in_files(&day, "ReplicatedStorage", "Mark")?;
                    assert_eq!(now, before, "{what}: {command}");
                    if ["pl", "pl ReplicatedStorage"].contains(command) {
                        assert!(
                            told.contains("Studio's Renium panel"),
                            "{what}: {command}: {told}"
                        );
                    }
                }
                for (script, path) in [
                    ("code", "src/ReplicatedStorage/Kit/Code.luau"),
                    ("other", "src/ServerStorage/Other.luau"),
                ] {
                    let text = fs::read_to_string(day.root.join(path))?;
                    assert_eq!(text, format!("return '{script} new'\n"), "{what}");
                }
                let mark = day.studio.borrow().nodes["mark"].clone();
                assert_eq!(mark.value.as_deref(), Some("studio"), "{what}");
                day.tracker.lock_recover().switches = [false; 2];
                day.run(["pl", "lon"][usize::from(takes == ["lon"])])
                    .with_context(|| what.clone())?;
                let (value, attributes, _) =
                    row_in_files(&day, "ReplicatedStorage", "Mark")?.unwrap();
                assert_eq!(value, json!("studio"), "{what}");
                assert_eq!(attributes, json!({"Own": "studio"}), "{what}");
                Ok(())
            });
        }
    }
    checks.run()
}

#[test]
fn a_running_live_sync_leaves_out_what_a_switch_of_the_panel_holds_back() -> Result<()> {
    for switches in [[true, false], [false, true]] {
        let fixture = day_fixture()?;
        let mut day = day_held_back(&fixture, [false; 2], |_| {})?;
        day.run("lon")?;
        let setup = day.start(writing_pair())?;
        let before = row_in_files(&day, "ReplicatedStorage", "Mark")?;
        for round in 0..4 {
            let holds = round < 3;
            let told = json!({
                "syncbackProperties": !(switches[0] && holds),
                "onlyCodeMode": switches[1] && holds,
            });
            day.tracker.lock_recover().switches = switches.map(|held| held && holds);
            let source = format!("return {round}\n");
            let mut studio = day.studio.borrow_mut();
            studio.nodes.get_mut("mark").unwrap().value = Some(format!("studio {round}"));
            studio.nodes.get_mut("code").unwrap().source = Some(source.clone());
            drop(studio);
            day.arm();
            let services = ["ReplicatedStorage".to_string()];
            let mut args = automation_pull_args(day.context, &json!({}))?;
            let last = pair_state(day.context, day.bridge)?;
            let held = Arc::new(std::sync::OnceLock::from(HeldBack::told(&told)));
            let guard = PullGuard::new(|_, _| true);
            args.guard = Some(guard.holding_back(held, last.state.clone()));
            args.pair_state = Some(last);
            let info = day
                .bridge
                .cached_bridge_info_for_target(BridgeTarget::Edit)?;
            let changes = LiveChanges {
                services: &services,
                paths_moved: false,
            };
            let session = (day.context, setup.key.as_str());
            let mut published = day
                .coordinator
                .pull_live_changes(session, day.bridge, &info, &mut args, &changes)?
                .0;
            let pulled = published.take_pulled();
            day.coordinator
                .advance_pulled_baseline(day.context, day.bridge, &setup.key, pulled)?;
            let text = fs::read_to_string(day.root.join("src/ReplicatedStorage/Kit/Code.luau"))?;
            assert_eq!(text, source, "{switches:?}");
            let now = row_in_files(&day, "ReplicatedStorage", "Mark")?;
            match holds {
                true => assert_eq!(now, before, "{switches:?}, round {round}"),
                false => assert_eq!(now.unwrap().0, json!("studio 3"), "{switches:?}"),
            }
        }
    }
    Ok(())
}

/// What a push writes into a store of its stage counts as what Studio has, so
/// it finds each there as Studio has it.
#[test]
fn a_push_finds_what_a_switch_of_the_panel_holds_back_in_its_stage() -> Result<()> {
    for switches in [[true, false], [false, true], [true, true]] {
        let fixture = day_fixture()?;
        let mut day = day_held_back(&fixture, switches, |nodes| {
            nodes.get_mut("mark").unwrap().value = Some("studio".into());
        })?;
        day.tracker.lock_recover().renumbers = false;
        fs::write(day.root.join("src/ServerStorage/New.luau"), "return 1")?;
        day.run("lon")?;
        let staged = STAGED.take();
        let store = staged
            .entries
            .get(Path::new("instances/ReplicatedStorage.renium"));
        let Some(SnapshotEntry::File(store)) = store else {
            panic!("{switches:?}: the store is not staged");
        };
        let rows = decode_settings_bytecode(store)?.instances;
        let mark = rows.iter().find(|row| row.name == "Mark").unwrap();
        assert_eq!(
            mark.properties.get("Value"),
            Some(&json!("studio")),
            "{switches:?}"
        );
    }
    Ok(())
}

#[test]
fn a_push_leaves_studio_what_a_switch_of_the_panel_holds_back() -> Result<()> {
    let store = "instances/ReplicatedStorage.renium";
    let ways: [&[&str]; 11] = [
        &[KNOWN, "pl", "ps"],
        &[KNOWN, "pl", "ps", "pl", "ps"],
        &[KNOWN, "pl", "ps -s ReplicatedStorage", "pl"],
        &[KNOWN, "pl", "lon", "pl"],
        &[KNOWN, "lon", "ps", "lon"],
        &["ps"],
        &["ps -s ReplicatedStorage"],
        &["lon"],
        &["lon", "lon"],
        &["ps", "lon"],
        &["pl", "ps"],
    ];
    let mut checks = Cases::default();
    for switches in [[true, false], [false, true]] {
        for edited in ["mark", "box", "kit", "code"] {
            for way in ways {
                for turn in 0..2 {
                    checks.add(move |wrong| {
                        let what = format!("{switches:?} {edited} {way:?} {turn}");
                        let fixture = day_fixture()?;
                        let mut day = day_held_back(&fixture, switches, |nodes| {
                            nodes.get_mut("mark").unwrap().value = Some("studio".into());
                        })?;
                        assert!(
                            day.scopes["ReplicatedStorage"][0]
                                .ends_with(Path::new(store).file_name().unwrap())
                        );
                        day.counter = turn;
                        match edited {
                            "code" => fs::write(
                                day.root.join("src/ReplicatedStorage/Kit/Code.luau"),
                                "return 'files'\n",
                            )?,
                            id => day.edit_row(json!({
                                "op": "set", "service": "ReplicatedStorage", "path": id,
                                "attributes": {"Mine": "files"},
                            }))?,
                        }
                        if edited == "code" {
                            let mut studio = day.studio.borrow_mut();
                            let node = studio.nodes.get_mut("code").unwrap();
                            node.source = Some("return 'code'\n".into());
                        }
                        for round in 0..2 {
                            for command in way {
                                if let Err(error) = day.run(command) {
                                    wrong.push(format!("{what}: {command}: {error:#}"));
                                }
                            }
                            let (value, ..) =
                                row_in_files(&day, "ReplicatedStorage", "Mark")?.unwrap();
                            let studio = day.studio.borrow();
                            let there = studio.nodes["mark"].value.as_deref();
                            let mine = match edited {
                                "code" => {
                                    studio.nodes["code"].source.as_deref()
                                        == Some("return 'files'\n")
                                }
                                id => studio.nodes[id].attributes.contains_key("Mine"),
                            };
                            if (value != Value::Null, there, mine) != (false, Some("studio"), true)
                            {
                                wrong.push(format!(
                                    "{what}, round {round}: files {value}, \
                                     Studio {there:?}, sent {mine}"
                                ));
                            }
                        }
                        day.tracker.lock_recover().switches = [false; 2];
                        day.run("pl")?;
                        let (value, ..) = row_in_files(&day, "ReplicatedStorage", "Mark")?.unwrap();
                        if value != json!("studio") {
                            wrong.push(format!("{what}: then the files have {value}"));
                        }
                        Ok(())
                    });
                }
            }
        }
    }
    checks.run()
}

#[test]
fn a_push_goes_to_its_instance_where_only_code_mode_holds_back_its_move() -> Result<()> {
    type Edit<'a> = &'a (dyn Fn(&mut BTreeMap<String, Node>) + Sync);
    let edits: [(&str, Edit<'_>); 4] = [
        ("renamed", &|nodes| {
            nodes.get_mut("box").unwrap().name = "Chest".into();
        }),
        ("moved", &|nodes| {
            nodes.get_mut("mark").unwrap().parent = Some("kit".into());
        }),
        ("added", &|nodes| {
            let mut node = nodes["box"].clone();
            (node.name, node.parent) = ("Fresh".into(), Some("box".into()));
            nodes.insert("fresh".into(), node);
        }),
        ("removed", &|nodes| {
            nodes.remove("mark");
        }),
    ];
    let mut checks = Cases::default();
    for (made, make) in edits {
        for edited in ["mark", "box", "kit", "code"] {
            if (made, edited) == ("removed", "mark") {
                continue;
            }
            for way in [
                &["ps"][..],
                &["lon"],
                &["lon", "lon"],
                &["ps", "lon"],
                &[KNOWN, "pl", "ps", "pl"],
                &[KNOWN, "pl", "lon", "pl"],
                &[KNOWN, "ps", "lon", "ps"],
            ] {
                for turn in 0..2 {
                    checks.add(move |wrong| {
                        let what = format!("{made}, {edited} edited, {way:?} {turn}");
                        let fixture = day_fixture()?;
                        let mut day = day_held_back(&fixture, [false, true], make)?;
                        day.counter = turn;
                        day.edit_row(json!({
                            "op": "set", "service": "ReplicatedStorage", "path": edited,
                            "attributes": {"Mine": "files"},
                        }))?;
                        let before = day.stand()?;
                        for command in way {
                            if let Err(error) = day.run(command) {
                                wrong.push(format!("{what}: {command}: {error:#}"));
                            }
                        }
                        let now = day.stand()?;
                        if now != before {
                            wrong.push(format!("{what}: {now:?} was {before:?}"));
                        }
                        let studio = day.studio.borrow().nodes[edited].clone();
                        if !studio.attributes.contains_key("Mine") {
                            wrong.push(format!("{what}: not sent"));
                        }
                        day.tracker.lock_recover().switches = [false; 2];
                        day.run("pl")?;
                        let [files, studio] = day.stand()?;
                        if files != studio || studio != before[1] {
                            wrong.push(format!("{what}: at last {files:?}, Studio {studio:?}"));
                        }
                        Ok(())
                    });
                }
            }
        }
    }
    checks.run()
}

#[test]
fn what_both_sides_changed_beside_a_switch_of_the_panel_is_asked_about() -> Result<()> {
    for switches in [[true, false], [false, true]] {
        for side in [ConflictSide::Studio, ConflictSide::Editor] {
            let what = format!("{switches:?} {side:?}");
            let fixture = day_fixture()?;
            let mut day = day_held_back(&fixture, switches, |nodes| {
                nodes.get_mut("mark").unwrap().value = Some("studio".into());
            })?;
            day.edit_row(json!({
                "op": "set", "service": "ReplicatedStorage", "path": "mark",
                "properties": {"Value": "files"},
            }))?;
            assert!(day.run("lon").is_err(), "{what}");
            day.start_deciding(side).with_context(|| what.clone())?;
            let decided = ["studio", "files"][usize::from(side == ConflictSide::Editor)];
            let (value, ..) = row_in_files(&day, "ReplicatedStorage", "Mark")?.unwrap();
            assert_eq!(value, json!(decided), "{what}");
            let studio = day.studio.borrow().nodes["mark"].value.clone();
            assert_eq!(studio.as_deref(), Some(decided), "{what}");
        }
    }
    Ok(())
}

#[test]
fn a_pull_takes_back_what_was_sent_beside_what_a_switch_of_the_panel_holds_back() -> Result<()> {
    for live in [false, true] {
        for turn in 0..2 {
            let what = format!("live {live}, {turn}");
            let fixture = day_fixture()?;
            let mut day = day_held_back(&fixture, [false, true], |nodes| {
                nodes.get_mut("mark").unwrap().value = Some("studio".into());
            })?;
            day.counter = turn;
            day.run(KNOWN)?;
            day.run("pl")?;
            day.edit_row(json!({
                "op": "set", "service": "ReplicatedStorage", "path": "kit",
                "attributes": {"Mine": "files"},
            }))?;
            if live {
                let key = (day.coordinator).pair_key(day.context, day.bridge)?;
                let store = PathBuf::from(&day.scopes["ReplicatedStorage"][0]);
                assert_eq!(push_live(&day, &key, &[store])?, None, "{what}");
            } else {
                day.run("ps")?;
            }
            let taken = (day.studio.borrow_mut().nodes.get_mut("kit").unwrap())
                .attributes
                .remove("Mine");
            assert!(taken.is_some(), "{what}");
            day.run("pl")?;
            let (_, attributes, _) = row_in_files(&day, "ReplicatedStorage", "Kit")?.unwrap();
            assert_eq!(attributes, json!({}), "{what}");
            let (value, ..) = row_in_files(&day, "ReplicatedStorage", "Mark")?.unwrap();
            assert_ne!(value, json!("studio"), "{what}");
        }
    }
    Ok(())
}

#[test]
fn a_start_that_read_some_services_forgets_nothing_a_switch_of_the_panel_held_back() -> Result<()> {
    let mut checks = Cases::default();
    for switches in [[true, false], [false, true], [true, true]] {
        for way in [
            &["lon"][..],
            &["ps"],
            &["pl", "ps"],
            &["lon", "lon"],
            &["pl", "lon"],
        ] {
            checks.add(move |wrong| {
                let what = format!("{switches:?}, {way:?}");
                let fixture = day_fixture()?;
                let mut day = day_held_back(&fixture, switches, |nodes| {
                    nodes.get_mut("mark").unwrap().value = Some("studio".into());
                })?;
                day.run(KNOWN)?;
                day.run("lon")?;
                // Renium starts anew beside the same Studio.
                day.bridge.verified_full_pushes.lock_recover().clear();
                let edit = |day: &Day<'_>, service: &str, id: &str| {
                    day.edit_row(json!({
                        "op": "set", "service": service, "path": id, "attributes": {"Mine": "files"},
                    }))
                };
                edit(&day, "ServerStorage", "other")?;
                day.run("lon")?;
                edit(&day, "ReplicatedStorage", "mark")?;
                for command in way {
                    if let Err(error) = day.run(command) {
                        wrong.push(format!("{what}: {command}: {error:#}"));
                    }
                }
                let (value, attributes, _) =
                    row_in_files(&day, "ReplicatedStorage", "Mark")?.context("no mark")?;
                let studio = day.studio.borrow().nodes["mark"].clone();
                let there = studio.value.as_deref();
                let sent = studio.attributes.contains_key("Mine");
                if (value != json!("studio"), there, sent) != (true, Some("studio"), true) {
                    wrong.push(format!(
                        "{what}: the files have {value} {attributes}, Studio {there:?}, sent {sent}"
                    ));
                }
                Ok(())
            });
        }
    }
    checks.run()
}

#[test]
fn a_pull_knows_when_studio_has_no_longer_what_a_switch_of_the_panel_held_back() -> Result<()> {
    for switches in [[true, false], [false, true], [true, true]] {
        let what = format!("{switches:?}");
        let fixture = day_fixture()?;
        let mut day = day_held_back(&fixture, switches, |_| ())?;
        day.run(KNOWN)?;
        day.run("pl")?;
        let set = |day: &Day<'_>, value: Option<String>| {
            let mut studio = day.studio.borrow_mut();
            std::mem::replace(&mut studio.nodes.get_mut("mark").unwrap().value, value)
        };
        let was = set(&day, Some("studio".into()));
        day.run("pl")?;
        set(&day, was);
        day.run("pl")?;
        day.edit_row(json!({
            "op": "set", "service": "ReplicatedStorage", "path": "mark",
            "properties": {"Value": "files"},
        }))?;
        let told = day.run("ps")?;
        let there = day.studio.borrow().nodes["mark"].value.clone();
        assert_eq!(there.as_deref(), Some("files"), "{what}: {told}");
    }
    Ok(())
}

#[test]
fn a_pull_after_a_push_knows_what_a_switch_of_the_panel_holds_back() -> Result<()> {
    let mut checks = Cases::default();
    for switches in [[false; 2], [true, false], [false, true], [true, true]] {
        for edited in ["store", "script"] {
            checks.add(move |_| {
                let what = format!("{switches:?}, {edited}");
                let fixture = day_fixture()?;
                let mut day = day_held_back(&fixture, switches, |nodes| {
                    nodes.get_mut("mark").unwrap().value = Some("studio".into());
                })?;
                day.run(KNOWN)?;
                day.run("pl")?;
                for round in 0..2 {
                    day.counter = 2;
                    match edited {
                        "store" => day.edit_row(json!({
                            "op": "set", "service": "ReplicatedStorage", "path": "mark",
                            "attributes": {"Mine": format!("files {round}")},
                        }))?,
                        _ => {
                            let code = day.root.join("src/ReplicatedStorage/Kit/Code.luau");
                            fs::write(code, format!("return {round}\n"))?;
                        }
                    }
                    day.run("ps")?;
                    let files = day.files()?;
                    super::CAPTURED_TOUCHED.set(0);
                    day.run("pl")?;
                    // As without a switch: this Studio does not say that a script
                    // ends as its file does.
                    let anew = usize::from(edited == "script");
                    assert_eq!(super::CAPTURED_TOUCHED.get(), anew, "{what}");
                    assert!(day.files()? == files, "{what}");
                }
                day.studio
                    .borrow_mut()
                    .nodes
                    .get_mut("code")
                    .unwrap()
                    .source = Some("return 'studio'\n".into());
                day.run("pl")?;
                let text =
                    fs::read_to_string(day.root.join("src/ReplicatedStorage/Kit/Code.luau"))?;
                assert_eq!(text, "return 'studio'\n", "{what}");
                day.tracker.lock_recover().switches = [false; 2];
                day.run("pl")?;
                let (value, ..) = row_in_files(&day, "ReplicatedStorage", "Mark")?.unwrap();
                assert_eq!(value, json!("studio"), "{what}");
                Ok(())
            });
        }
    }
    checks.run()
}

/// Sends the files' edits at these paths as a running Live Sync does.
fn push_live(day: &Day<'_>, key: &str, paths: &[PathBuf]) -> Result<Option<String>> {
    day.arm();
    let state = read_studio_change_state(day.context, day.bridge)?;
    if HeldBack::told(&state).is_some() && more_than_texts(paths, |path| path.is_file()) {
        let pair = (day.context, key);
        if let Some(there) = (day.coordinator).studio_beside_edits(pair, day.bridge, paths)? {
            let push = (day.context, key, day.bridge, paths, (None, Some(&there)));
            let applied =
                (day.coordinator).push_editor_changes(push.0, push.1, push.2, push.3, push.4)?;
            day.arm();
            let how = (None, true, applied.left.as_ref());
            (day.coordinator).hold_last_sync(day.context, key, day.bridge, how)?;
            return Ok(None);
        }
        let setup = (day.coordinator).reconcile_current_with_gate_held(day.context, day.bridge)?;
        return Ok(setup.error);
    }
    (day.coordinator).push_editor_changes(day.context, key, day.bridge, paths, (None, None))?;
    Ok(None)
}

#[test]
fn live_sync_sends_an_edit_beside_what_a_switch_of_the_panel_holds_back() -> Result<()> {
    type Edit<'a> = &'a (dyn Fn(&mut BTreeMap<String, Node>) + Sync);
    let edits: [(&str, Edit<'_>); 4] = [
        ("values", &|_| {}),
        ("renamed", &|nodes| {
            nodes.get_mut("mark").unwrap().name = "Stamp".into();
        }),
        ("renamed as another", &|nodes| {
            nodes.get_mut("mark").unwrap().name = "Twin".into();
        }),
        ("moved", &|nodes| {
            nodes.get_mut("mark").unwrap().parent = Some("kit".into());
        }),
    ];
    let mut checks = Cases::default();
    for (made, make) in edits {
        for switches in [[true, false], [false, true], [true, true]] {
            // `anew`: nothing is known before the session starts.
            for (runs, knows, proves, anew) in [
                (true, false, false, false),
                (true, true, false, false),
                (false, false, false, false),
                (false, true, false, false),
                (true, false, true, false),
                (true, true, true, false),
                (true, true, true, true),
                (false, false, true, false),
                (false, true, true, false),
                (false, true, true, true),
            ] {
                for edited in ["mark", "box", "twin"] {
                    if made != "values" && !switches[1] {
                        continue;
                    }
                    checks.add(move |wrong| {
                        let known = (knows, proves, anew);
                        let what = format!(
                            "{made}, {switches:?}, {edited} edited, running {runs} {known:?}"
                        );
                        let fixture = day_fixture()?;
                        let mut day = day_of(
                            &fixture,
                            &[
                                ("kit", "Kit", "Folder", "root"),
                                ("code", "Code", "ModuleScript", "kit"),
                                ("box", "Box", "Folder", "root"),
                                ("mark", "Mark", "StringValue", "box"),
                                ("twin", "Twin", "StringValue", "box"),
                            ],
                        )?;
                        let mark = |day: &Day<'_>, value: &str| {
                            let mut studio = day.studio.borrow_mut();
                            let mark = studio.nodes.get_mut("mark").unwrap();
                            mark.value = Some(value.into());
                            mark.attributes = [("Level".into(), value.into())].into();
                            mark.attributes.insert(format!("Of{value}"), value.into());
                        };
                        day.tracker.lock_recover().renumbers = true;
                        mark(&day, "both");
                        day.run("lon")?;
                        day.tracker.lock_recover().switches = switches;
                        if proves {
                            day.run(KNOWN)?;
                            day.run("pl")?;
                        }
                        mark(&day, "studio");
                        let names = [("mark", "Mark"), ("box", "Box"), ("twin", "Twin")];
                        let names = BTreeMap::from(names);
                        make(&mut day.studio.borrow_mut().nodes);
                        day.tracker.lock_recover().checkpoint = knows;
                        day.run("lon")?;
                        if anew {
                            day.bridge.verified_full_pushes.lock_recover().clear();
                        }
                        let setup = day.start(writing_pair())?;
                        let there = day.studio.borrow().nodes.clone();
                        super::COMPARED.set(0);
                        super::SENT_TO.take();
                        let mut captured = 0;
                        // The start's own push is read once after it.
                        let from = 1 + usize::from(anew);
                        for round in 0..5 {
                            if round == from {
                                super::CAPTURED_TOUCHED.set(0);
                            }
                            if round == from + 2 {
                                captured = super::CAPTURED_TOUCHED.get();
                            }
                            day.edit_row(json!({
                                "op": "set", "service": "ReplicatedStorage", "path": edited,
                                "attributes": {"Mine": format!("files {round}")},
                            }))?;
                            let store = day.root.join(&day.scopes["ReplicatedStorage"][0]);
                            if runs && knows && round > from {
                                day.tracker.lock_recover().dirty = vec!["ServerStorage"];
                            }
                            let sent = match runs {
                                true => push_live(&day, &setup.key, &[store]),
                                false => day.run("lon").and_then(|_| {
                                    day.arm();
                                    let pair = (day.context, &*setup.key);
                                    let how = (None, true, None);
                                    (day.coordinator)
                                        .hold_last_sync(pair.0, pair.1, day.bridge, how)?;
                                    Ok(None)
                                }),
                            };
                            if !matches!(sent, Ok(None)) {
                                wrong.push(format!("{what}, round {round}: {sent:?}"));
                                break;
                            }
                            let mut now = day.studio.borrow().nodes.clone();
                            let mine = now.get_mut(edited).unwrap().attributes.remove("Mine");
                            if mine != Some(format!("files {round}")) {
                                wrong.push(format!("{what}, round {round}: sent {mine:?}"));
                            }
                            if now != there {
                                wrong.push(format!(
                                    "{what}, round {round}: {now:?}\n  was {there:?}"
                                ));
                                break;
                            }
                        }
                        // What a push left is known without a look at it.
                        if runs && knows && proves && made == "values" && captured > 0 {
                            wrong
                                .push(format!("{what}: {captured} captures of what the push sent"));
                        }
                        let sent_to = super::SENT_TO.take();
                        let named = [&*there[edited].name, names[edited]];
                        if (sent_to.iter()).any(|name| !named.contains(&&**name)) {
                            wrong.push(format!("{what}: taken as sent to {sent_to:?}"));
                        }
                        // Studio gave the edited instance another place itself.
                        let is_apart = made == "values" || edited != "mark";
                        // A clean restart reads nothing, and Studio changed something
                        // since the pull before a start: the first edit does.
                        let first = usize::from(anew || !runs);
                        if knows && proves && is_apart && super::COMPARED.get() > first {
                            wrong.push(format!("{what}: {} compared", super::COMPARED.get()));
                        }
                        let (value, _, above) =
                            row_in_files(&day, "ReplicatedStorage", "Mark")?.unwrap();
                        if (value.as_str(), &*above) != (Some("both"), "Box") {
                            wrong.push(format!("{what}: the files have {value} in {above}"));
                        }
                        Ok(())
                    });
                }
            }
        }
    }
    checks.run()
}

/// Siblings of other names may stand in another order in the files, and an
/// instance under another id there than at the last sync, or in one record of
/// that sync where Studio made it anew under an edit of the files.
#[test]
fn live_sync_knows_what_the_start_that_sent_edits_read() -> Result<()> {
    let switches = [[true, false], [false, true], [true, true]];
    let ways = ["in place", "renumbered", "made anew", "made anew since"];
    let mut checks = Cases::default();
    for (switches, way) in switches
        .into_iter()
        .flat_map(|at| ways.map(|way| (at, way)))
    {
        checks.add(move |_| {
            let fixture = day_fixture()?;
            let mut day = day_of(
                &fixture,
                &[
                    ("kit", "Kit", "Folder", "root"),
                    ("code", "Code", "ModuleScript", "kit"),
                    ("box", "Box", "Folder", "root"),
                    ("mark", "Mark", "StringValue", "box"),
                    ("next", "Next", "StringValue", "box"),
                ],
            )?;
            day.tracker.lock_recover().renumbers = true;
            day.run("lon")?;
            day.run(KNOWN)?;
            let store = day.root.join(&day.scopes["ReplicatedStorage"][0]);
            let rows = || anyhow::Ok(decode_settings_bytecode(&fs::read(&store)?)?);
            let place = |rows: &SettingsBytecode, name: &str| {
                rows.instances
                    .iter()
                    .position(|row| row.name == name)
                    .unwrap()
            };
            let mut turned = rows()?;
            let (mark, next) = (place(&turned, "Mark"), place(&turned, "Next"));
            turned.instances.swap(mark, next);
            fs::write(&store, encode_settings_bytecode(&turned)?)?;
            day.run("lon")?;
            assert_eq!(
                (place(&rows()?, "Mark"), place(&rows()?, "Next")),
                (next, mark)
            );

            let set = |day: &Day<'_>, value: &str| {
                let mark = place(&rows()?, "Mark");
                let id = rows()?.instances[mark].settings_id.clone();
                day.edit_row(json!({
                    "op": "set", "service": "ReplicatedStorage", "path": id,
                    "attributes": {"Mine": value},
                }))
            };
            set(&day, "start")?;
            if way.starts_with("made anew") {
                let mut studio = day.studio.borrow_mut();
                let mark = studio.nodes.remove("mark").context("no mark")?;
                studio.nodes.insert("again".into(), mark);
                drop(studio);
                if way == "made anew" {
                    day.run("pl")?;
                }
            }
            day.tracker.lock_recover().switches = switches;
            for node in day.studio.borrow_mut().nodes.values_mut() {
                if node.name == "Mark" {
                    node.value = Some("studio".into());
                }
            }
            if way == "renumbered" {
                let mut other = rows()?;
                let mark = place(&other, "Mark");
                other.instances[mark].settings_id = "other".into();
                fs::write(&store, encode_settings_bytecode(&other)?)?;
            }
            day.bridge.verified_full_pushes.lock_recover().clear();
            day.tracker.lock_recover().checkpoint = false;
            let setup = day.start(writing_pair())?;
            super::COMPARED.set(0);
            for value in ["one", "two"] {
                set(&day, value)?;
                // Studio tells what it touched by the instances.
                day.counter = 1;
                let sent = push_live(&day, &setup.key, std::slice::from_ref(&store))?;
                assert!(sent.is_none(), "{switches:?}: {sent:?}");
                let studio = day.studio.borrow();
                let mark = studio.nodes.values().find(|node| node.name == "Mark");
                let mark = mark.context("no Mark")?;
                let mine = mark.attributes.get("Mine");
                assert_eq!(
                    mine.map(String::as_str),
                    Some(value),
                    "{switches:?}, {way}: {:?}",
                    studio.nodes
                );
                assert_eq!(mark.value.as_deref(), Some("studio"), "{switches:?}");
            }
            // The start's push makes an instance that a pull took anew once more.
            let known = usize::from(way == "made anew");
            let compared = super::COMPARED.get();
            assert_eq!(compared, known, "{switches:?}, {way}");
            Ok(())
        });
    }
    checks.run()
}

#[test]
fn a_start_that_takes_changes_of_studio_knows_what_it_leaves_there() -> Result<()> {
    let ways = [false, true].map(|known| [false, true].map(|sends| (known, sends)));
    let mut checks = Cases::default();
    for switches in [[true, false], [false, true], [true, true]] {
        for (known, sends) in ways.into_iter().flatten() {
            checks.add(move |_| {
                let what = format!("{switches:?}, known {known}, sends {sends}");
                let fixture = day_fixture()?;
                let mut day = day_of(
                    &fixture,
                    &[
                        ("kit", "Kit", "Folder", "root"),
                        ("code", "Code", "ModuleScript", "kit"),
                        ("mark", "Mark", "StringValue", "root"),
                        ("other", "Other", "ModuleScript", "root2"),
                    ],
                )?;
                day.run("lon")?;
                day.run(KNOWN)?;
                day.tracker.lock_recover().switches = switches;
                let edit = |day: &Day<'_>, value: &str| {
                    let mut studio = day.studio.borrow_mut();
                    studio.nodes.get_mut("mark").unwrap().value = Some(format!("own {value}"));
                    studio.nodes.get_mut("code").unwrap().source =
                        Some(format!("return '{value}'\n"));
                };
                edit(&day, "one");
                let kit = |tree: &mut Tree| {
                    tree.nodes.get_mut("kit").unwrap().parent = Some("root2".into())
                };
                kit(&mut day.studio.borrow_mut());
                if sends {
                    for (service, path) in
                        [("ServerStorage", "other"), ("ReplicatedStorage", "mark")]
                    {
                        day.edit_row(json!({
                            "op": "set", "service": service, "path": path,
                            "attributes": {"Mine": "files"},
                        }))?;
                    }
                }
                if !known {
                    day.bridge.verified_full_pushes.lock_recover().clear();
                }
                day.run("lon")?;
                for value in ["one", "two"] {
                    edit(&day, value);
                    // Studio tells what it touched by the instances.
                    day.counter = 1;
                    EXPORTS.set(0);
                    day.run("pl")?;
                    assert_eq!(EXPORTS.get(), 0, "{what}, {value}: read whole services");
                    let text = format!("return '{value}'\n");
                    let has_text = |path: &PathBuf| {
                        fs::read_to_string(day.root.join(path)).ok() == Some(text.clone())
                    };
                    assert!(day.scripts()?.iter().any(has_text), "{what}, {value}");
                    let (held, mine, _) = row_in_files(&day, "ReplicatedStorage", "Mark")?.unwrap();
                    assert_ne!(held, json!(format!("own {value}")), "{what}, {value}");
                    assert_eq!(
                        mine,
                        if sends {
                            json!({"Mine": "files"})
                        } else {
                            json!({})
                        },
                        "{what}"
                    );
                    let [files, studio] = day.stand()?;
                    assert_eq!(files, studio, "{what}, {value}");
                }
                let studio = day.studio.borrow();
                let mark = &studio.nodes["mark"];
                assert_eq!(mark.value.as_deref(), Some("own two"), "{what}");
                assert_eq!(mark.attributes.contains_key("Mine"), sends, "{what}");
                Ok(())
            });
        }
    }
    checks.run()
}

#[test]
fn only_code_mode_takes_no_change_beside_the_scripts() -> Result<()> {
    let node = |name: &str, class: &str, parent: &str| Node {
        name: name.into(),
        class: class.into(),
        parent: Some(parent.into()),
        source: (class == "ModuleScript").then(|| format!("return '{name}'\n")),
        value: None,
        attributes: BTreeMap::new(),
    };
    type Edit<'a> = &'a (dyn Fn(&mut BTreeMap<String, Node>) + Sync);
    let edits: [(&str, Edit<'_>); 7] = [
        ("added", &|nodes| {
            nodes.insert("fresh".into(), node("Fresh", "Folder", "box"));
        }),
        ("added below a script", &|nodes| {
            nodes.insert("fresh".into(), node("Fresh", "Folder", "code"));
        }),
        ("removed", &|nodes| {
            nodes.remove("mark");
        }),
        ("removed with its box", &|nodes| {
            nodes.remove("mark");
            nodes.remove("box");
        }),
        ("renamed", &|nodes| {
            nodes.get_mut("box").unwrap().name = "Chest".into();
        }),
        ("moved", &|nodes| {
            nodes.get_mut("mark").unwrap().parent = Some("kit".into());
        }),
        ("moved to the other service", &|nodes| {
            nodes.get_mut("mark").unwrap().parent = Some("root2".into());
        }),
    ];
    let mut checks = Cases::default();
    for (edit, make) in edits {
        for takes in TAKES {
            checks.add(move |_| {
                let what = format!("{edit} {takes:?}");
                let fixture = day_fixture()?;
                let mut day = day_held_back(&fixture, [false, true], make)?;
                let before = day.stand()?[0].clone();
                for command in takes {
                    day.run(command).with_context(|| what.clone())?;
                    assert_eq!(day.stand()?[0], before, "{what}: {command}");
                }
                let text =
                    fs::read_to_string(day.root.join("src/ReplicatedStorage/Kit/Code.luau"))?;
                assert_eq!(text, "return 'code new'\n", "{what}");
                day.tracker.lock_recover().switches = [false; 2];
                day.run("pl").with_context(|| what.clone())?;
                let [files, studio] = day.stand()?;
                assert_eq!(files, studio, "{what}");
                Ok(())
            });
        }
    }
    checks.run()
}

#[test]
fn only_code_mode_takes_new_code_with_all_it_stands_in() -> Result<()> {
    let mut checks = Cases::default();
    for takes in TAKES {
        checks.add(move |_| {
            let fixture = day_fixture()?;
            let mut day = day_held_back(&fixture, [false, true], |nodes| {
                let mut add = |id: &str, name: &str, parent: &str| {
                    let mut node = nodes["box"].clone();
                    (node.name, node.parent) = (name.into(), Some(parent.into()));
                    nodes.insert(id.into(), node);
                };
                add("tool", "Tool", "root2");
                add("grip", "Grip", "tool");
                add("alone", "Alone", "root2");
                let mut code = nodes["code"].clone();
                code.parent = Some("tool".into());
                nodes.insert("fresh".into(), code);
                nodes.get_mut("mark").unwrap().parent = Some("tool".into());
            })?;
            for command in takes {
                day.run(command).with_context(|| format!("{takes:?}"))?;
            }
            let [files, mut studio] = day.stand()?;
            assert!(studio.remove("ServerStorage/Alone"));
            assert!(studio.remove("ServerStorage/Tool/Mark"));
            studio.insert("ReplicatedStorage/Box/Mark".into());
            assert_eq!(files, studio, "{takes:?}");
            day.tracker.lock_recover().switches = [false; 2];
            day.run("pl")?;
            let [files, studio] = day.stand()?;
            assert_eq!(files, studio, "{takes:?}");
            Ok(())
        });
    }
    checks.run()
}

#[test]
fn a_store_that_was_away_while_its_target_moved_names_the_new_place() -> Result<()> {
    let after = [
        &["pl"][..],
        &["lon"],
        &["pl", "lon"],
        &["ps", "lon"],
        &["ps", "pl"],
    ];
    let cases = ["ps", "ps --replace-studio", "lon"]
        .into_iter()
        .flat_map(|push| after.map(|back| [(push, back, false), (push, back, true)]));
    let mut checks = Cases::default();
    for (push, back, added) in cases.flatten() {
        checks.add(move |wrong| {
            let fixture = day_fixture()?;
            let mut day = day_of(
                &fixture,
                &[
                    ("kit", "Kit", "Folder", "root"),
                    ("code", "Code", "ModuleScript", "kit"),
                    ("link", "Link", "ObjectValue", "root2"),
                ],
            )?;
            (day.studio.borrow_mut().nodes.get_mut("link").unwrap()).value = Some("kit".into());
            day.run("pl")?;
            day.edit_row(
                json!({"op": "rename", "service": "ReplicatedStorage", "path": "kit", "name": "Two"}),
            )?;
            let scripts = day.root.join("src/ReplicatedStorage");
            fs::rename(scripts.join("Two"), scripts.join("Three"))?;
            let store = day.root.join(&day.scopes["ServerStorage"][0]);
            let held = fs::read(&store)?;
            fs::remove_file(&store)?;
            day.run(push)?;
            if added {
                let mut studio = day.studio.borrow_mut();
                let part = Node {
                    name: "New".into(),
                    parent: Some("root2".into()),
                    source: None,
                    ..studio.nodes["kit"].clone()
                };
                studio.nodes.insert("new".into(), part);
            }
            if !store.is_file() {
                fs::write(&store, held)?;
            }
            for command in back {
                day.run(command)?;
            }
            let path = path_of_reference(&day, "Link")?;
            if path != ["ReplicatedStorage", "Three"] {
                wrong.push(format!("{push}, {back:?}, {added}: {path:?}"));
            }
            let studio = day.studio.borrow();
            assert_eq!(studio.nodes["link"].value.as_deref(), Some("kit"));
            assert_eq!(studio.nodes["kit"].name, "Three", "{push}, {back:?}");
            Ok(())
        });
    }
    checks.run()
}

#[test]
fn a_store_that_comes_back_names_what_moved_in_the_files_too() -> Result<()> {
    let cases = [["lon"].as_slice(), &["pl"], &["pl", "lon"], &["ps", "pl"]]
        .into_iter()
        .flat_map(|back| [(back, false), (back, true)]);
    let mut checks = Cases::default();
    for (back, reopened) in cases {
        checks.add(move |wrong| {
            let fixture = day_fixture()?;
            let mut day = day_of(
                &fixture,
                &[
                    ("kit", "Kit", "Folder", "root"),
                    ("code", "Code", "ModuleScript", "kit"),
                    ("part", "Part", "Folder", "code"),
                    ("link", "Link", "ObjectValue", "root2"),
                ],
            )?;
            (day.studio.borrow_mut().nodes.get_mut("link").unwrap()).value = Some("part".into());
            day.run("pl")?;
            let store = day.root.join(&day.scopes["ServerStorage"][0]);
            let held = fs::read(&store)?;
            if reopened {
                day.save()?;
                day.reopen()?;
                day.run("lon")?;
            }
            let scripts = day.root.join("src/ReplicatedStorage");
            let own = day.root.join("src/ServerStorage/Own.luau");
            fs::rename(scripts.join("Kit"), scripts.join("Two"))?;
            fs::remove_file(&store)?;
            day.run("ps")?;
            fs::create_dir_all(own.parent().unwrap())?;
            fs::write(&own, "return 1\n")?;
            fs::write(&store, held)?;
            let mut last = "Code";
            if back == ["lon"] {
                fs::rename(scripts.join("Two/Code"), scripts.join("Two/Last"))?;
                last = "Last";
            }
            for command in back {
                day.run(command)?;
            }
            let path = path_of_reference(&day, "Link")?;
            if path != ["ReplicatedStorage", "Two", last, "Part"] {
                wrong.push(format!("{back:?}, {reopened}: {path:?}"));
            }
            let studio = day.studio.borrow();
            if studio.nodes["link"].value.as_deref() != Some("part") {
                wrong.push(format!("{back:?}, {reopened}: Studio's leads nowhere"));
            }
            Ok(())
        });
    }
    checks.run()
}

#[test]
fn a_value_studio_saved_stays_when_a_move_is_sent_again() -> Result<()> {
    for command in ["ps", "lon", "pl"] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("part", "Part", "StringValue", "root"),
                ("rest", "Rest", "StringValue", "root"),
                ("box", "Box", "Folder", "root2"),
            ],
        )?;
        day.move_row("part", ["ReplicatedStorage", "ServerStorage"], "box")?;
        for (id, value) in [("part", "v76"), ("rest", "v75")] {
            let mut studio = day.studio.borrow_mut();
            studio.nodes.get_mut(id).unwrap().value = Some(value.to_string());
        }
        day.save()?;
        day.run("ps")?;
        day.run("pl ReplicatedStorage")?;
        day.reopen()?;
        let answer = day.run(command)?;
        let studio = day.studio.borrow();
        let parts = studio.nodes.values().filter(|node| node.name == "Part");
        let values = parts.map(|node| node.value.as_deref());
        assert_eq!(
            values.collect::<Vec<_>>(),
            [Some("v76")],
            "{command}: {answer}"
        );
    }
    Ok(())
}

#[test]
fn an_edit_pulled_beside_what_left_is_no_edit_of_studio_when_its_save_opens() -> Result<()> {
    for (moved, command) in [(false, "pl ReplicatedStorage"), (true, "pl"), (true, "lon")] {
        let fixture = day_fixture()?;
        let below = [
            ("b1", "Kept", "StringValue", "root"),
            ("b2", "Left", "StringValue", "root"),
        ];
        let mut day = day_of(&fixture, &below)?;
        let edit = |day: &Day<'_>, value: &str| {
            for id in ["b1", "b2"] {
                let mut studio = day.studio.borrow_mut();
                studio.nodes.get_mut(id).unwrap().value = Some(value.into());
            }
        };
        edit(&day, "old");
        day.run("lon")?;
        let before = day.files()?;
        edit(&day, "new");
        day.save()?;
        if moved {
            let mut studio = day.studio.borrow_mut();
            studio.nodes.get_mut("b2").unwrap().parent = Some("root2".into());
        } else {
            day.studio.borrow_mut().nodes.remove("b2");
        }
        day.run(command)?;
        let after = day.files()?;
        let paths = after.entries.keys().chain(before.entries.keys());
        apply_snapshot_paths(&day.root, &paths.cloned().collect(), &before)?;
        day.run("lon")?;
        day.reopen()?;
        day.run("lon")?;
        let studio = day.studio.borrow();
        assert_eq!(
            studio.nodes["b1"].value.as_deref(),
            Some("old"),
            "{command}"
        );
        if moved {
            assert_eq!(
                studio.nodes["b2"].value.as_deref(),
                Some("old"),
                "{command}"
            );
        }
        assert_eq!(day.unsettled()?, None);
    }
    Ok(())
}

#[test]
fn a_reference_stays_where_another_decision_brings_its_target_back() -> Result<()> {
    for kept in ["First", "Second"] {
        let fixture = day_fixture()?;
        let below = [
            ("kit", "Kit", "Folder", "root"),
            ("mark", "Mark", "Folder", "kit"),
            ("first", "First", "ObjectValue", "root2"),
            ("second", "Second", "ObjectValue", "root2"),
        ];
        let mut day = day_of(&fixture, &below)?;
        day.run("lon")?;
        let targets = [("first", "mark"), ("second", "mark")];
        for (id, target) in targets {
            (day.studio.borrow_mut().nodes.get_mut(id).unwrap()).value = Some(target.into());
        }
        day.edit_row(json!({"op": "remove", "service": "ReplicatedStorage", "path": "kit"}))?;
        day.bridge.verified_full_pushes.lock_recover().clear();
        let _lease = day.bridge.activate_request_lease(Arc::new(
            crate::studio::bridge::BridgeRequestLease::new("push-fixture".into()),
        ))?;
        day.arm();
        let setup = day.start(writing_pair())?;
        let mut configuration = writing_pair();
        for conflict in setup.conflicts.iter() {
            let side = match conflict.detail.contains(&format!("/{kept}: ")) {
                true => ConflictSide::Studio,
                false => ConflictSide::Editor,
            };
            configuration.decisions.insert(conflict.id.clone(), side);
        }
        assert_eq!(configuration.decisions.len(), 2, "{:?}", setup.conflicts);
        day.arm();
        assert_eq!(day.start(configuration)?.error, None);
        for (id, target) in targets {
            let studio = day.studio.borrow();
            assert_eq!(
                studio.nodes[id].value.as_deref(),
                Some(target),
                "{kept}, {id}"
            );
        }
        assert_eq!(day.unsettled()?, None, "{kept}");
    }
    Ok(())
}

/// A script moved in the files since, whose store Studio never saved with the
/// edit before that.
#[test]
fn an_edit_sent_after_the_save_is_sent_again_below_a_script_that_moved() -> Result<()> {
    let mut checks = Cases::default();
    for sent in ["value", "attribute", "reference"] {
        for commands in [&["ps"][..], &["lon"], &["pl", "ps"], &["lon", "pl", "ps"]] {
            checks.add(move |wrong| {
                let fixture = day_fixture()?;
                let class = match sent {
                    "reference" => "ObjectValue",
                    _ => "StringValue",
                };
                let below = [
                    ("tool", "Tool", "ModuleScript", "root"),
                    ("inner", "Inner", class, "tool"),
                    ("mark", "Mark", "Folder", "root"),
                    ("other", "Other", "StringValue", "root"),
                ];
                let mut day = day_of(&fixture, &below)?;
                day.run("lon")?;
                day.save()?;
                let edit = |day: &Day<'_>, id: &str, value: &str, attribute: bool| {
                    let mut studio = day.studio.borrow_mut();
                    let node = studio.nodes.get_mut(id).unwrap();
                    match attribute {
                        true => drop(node.attributes.insert("Sent".into(), value.into())),
                        false => node.value = Some(value.into()),
                    }
                };
                let value = if sent == "reference" { "mark" } else { "sent" };
                fs::create_dir_all(day.root.join("src/ServerStorage"))?;
                let folder = |service: &str| day.root.join("src").join(service).join("Tool");
                fs::rename(folder("ReplicatedStorage"), folder("ServerStorage"))?;
                edit(&day, "inner", value, sent == "attribute");
                day.run("pl")?;
                for (at, command) in commands.iter().enumerate() {
                    day.run(command)?;
                    edit(&day, "other", &format!("own {at}"), false);
                }
                day.run("pl")?;
                day.reopen()?;
                day.run("ps")?;
                day.run("pl")?;
                let studio = day.studio.borrow();
                let node = &studio.nodes["inner"];
                let held = match sent {
                    "attribute" => node.attributes.get("Sent"),
                    _ => node.value.as_ref(),
                };
                if held.map(String::as_str) != Some(value) {
                    wrong.push(format!("{sent}, {commands:?}: {held:?}"));
                }
                drop(studio);
                assert_eq!(day.unsettled()?, None, "{sent}, {commands:?}");
                Ok(())
            });
        }
    }
    checks.run()
}

#[test]
fn a_script_sent_after_the_save_stays_when_its_folder_moves() -> Result<()> {
    for command in ["ps", "lon"] {
        let fixture = day_fixture()?;
        let below = [
            ("kit", "Kit", "ModuleScript", "root"),
            ("in", "In", "Folder", "kit"),
            ("box", "Box", "Folder", "root2"),
            ("far", "Far", "Folder", "root2"),
            ("code", "Code", "ModuleScript", "box"),
        ];
        let mut day = day_of(&fixture, &below)?;
        day.run("lon")?;
        day.save()?;
        let [kit, two, from, to] = [
            "ReplicatedStorage/Kit",
            "ReplicatedStorage/Two",
            "ServerStorage/Box",
            "ServerStorage/Far",
        ]
        .map(|place| day.root.join("src").join(place));
        fs::create_dir_all(kit.join("Box"))?;
        fs::copy(from.join("Code.luau"), kit.join("Box/Code.luau"))?;
        day.run("ps")?;
        fs::create_dir_all(&to)?;
        fs::rename(from.join("Code.luau"), to.join("Code.luau"))?;
        fs::copy(to.join("Code.luau"), kit.with_file_name("Code.luau"))?;
        fs::rename(&kit, &two)?;
        day.reopen()?;
        day.run(command)?;
        assert!(two.join("Box/Code.luau").is_file(), "{command}");
        assert!(to.join("Code.luau").is_file(), "{command}");
        assert_eq!(
            day.names_of_node(&"code".into()),
            "ServerStorage/Far/Code",
            "{command}"
        );
        let [files, studio] = day.stand()?;
        assert_eq!(files, studio, "{command}");
    }
    Ok(())
}

/// Git brought the store back that a script had left, and its file went.
#[test]
fn a_script_that_two_stores_have_goes_from_both_with_its_file() -> Result<()> {
    for command in ["ps", "lon"] {
        for pulls in [false, true] {
            let what = format!("{command}, {pulls}");
            let fixture = day_fixture()?;
            let mut day = day_of(&fixture, &[("tool", "Tool", "ModuleScript", "root")])?;
            day.run("lon")?;
            let store = day.root.join(&day.scopes["ReplicatedStorage"][0]);
            let before = fs::read(&store)?;
            let there = day.root.join("src/ServerStorage");
            fs::create_dir_all(&there)?;
            fs::rename(
                day.root.join("src/ReplicatedStorage/Tool.luau"),
                there.join("Tool.luau"),
            )?;
            day.run("pl")?;
            fs::write(&store, before)?;
            if pulls {
                day.run("pl ReplicatedStorage")?;
            }
            fs::remove_file(there.join("Tool.luau"))?;
            day.run(command)?;
            assert_eq!(day.stand()?, [const { BTreeSet::new() }; 2], "{what}");
        }
    }
    Ok(())
}

/// The files moved the target and made another instance where Studio has it.
#[test]
fn a_reference_stays_with_its_target_when_another_takes_the_place_of_that() -> Result<()> {
    for command in ["ps", "lon"] {
        for pulls in [false, true] {
            let what = format!("{command}, {pulls}");
            let fixture = day_fixture()?;
            let below = [
                ("kit", "Kit", "Folder", "root"),
                ("part", "Part", "StringValue", "kit"),
                ("grip", "Grip", "ModuleScript", "part"),
                ("link", "Link", "ObjectValue", "root2"),
            ];
            let mut day = day_of(&fixture, &below)?;
            (day.studio.borrow_mut().nodes.get_mut("link").unwrap()).value = Some("part".into());
            day.run("lon")?;
            let folder = day.root.join("src/ReplicatedStorage");
            fs::rename(folder.join("Kit/Part"), folder.join("Moved"))?;
            if pulls {
                day.run("pl")?;
            }
            (day.studio.borrow_mut().nodes.get_mut("kit").unwrap()).name = "Box".into();
            day.run("pl")?;
            fs::create_dir_all(folder.join("Box/Part"))?;
            fs::write(folder.join("Box/Part/New.luau"), "return 'new'\n")?;
            day.run(command)?;
            let studio = day.studio.borrow();
            assert_eq!(studio.nodes["part"].name, "Moved", "{what}");
            assert_eq!(
                studio.nodes["link"].value.as_deref(),
                Some("part"),
                "{what}"
            );
            drop(studio);
            let path = path_of_reference(&day, "Link")?;
            assert_eq!(path, ["ReplicatedStorage", "Moved"], "{what}");
        }
    }
    Ok(())
}

/// The files moved the script that holds the reference to another service.
#[test]
fn a_moved_script_refers_to_its_target_by_the_name_a_pull_takes() -> Result<()> {
    for (counter, knows, again) in [
        (1, true, false),
        (1, true, true),
        (3, true, false),
        (3, true, true),
        (1, false, false),
        (1, false, true),
    ] {
        let fixture = day_fixture()?;
        let below = [
            ("part", "Part", "Folder", "root"),
            ("tool", "Tool", "ModuleScript", "root"),
            ("link", "Link", "ObjectValue", "tool"),
        ];
        let mut day = day_of(&fixture, &below)?;
        (day.studio.borrow_mut().nodes.get_mut("link").unwrap()).value = Some("part".into());
        day.run("lon")?;
        let [from, to] = ["ReplicatedStorage", "ServerStorage"]
            .map(|service| day.root.join("src").join(service).join("Tool"));
        fs::create_dir_all(to.parent().unwrap())?;
        fs::rename(from, to)?;
        if again {
            day.run("pl")?;
        }
        (day.studio.borrow_mut().nodes.get_mut("part").unwrap()).name = "Two".into();
        day.counter = counter;
        match knows {
            true => drop(day.run_next("pl")?),
            false => drop(day.run("pl")?),
        }
        let path = path_of_reference(&day, "Link")?;
        assert_eq!(
            path,
            ["ReplicatedStorage", "Two"],
            "{counter}, {knows}, {again}"
        );
    }
    Ok(())
}

#[test]
fn what_a_pull_keeps_refers_to_its_target_by_the_new_name() -> Result<()> {
    for away in [false, true] {
        let fixture = day_fixture()?;
        let below = [
            ("kit", "Kit", "Folder", "root"),
            ("part", "Part", "Folder", "kit"),
            ("link", "Link", "ObjectValue", "root2"),
        ];
        let mut day = day_of(&fixture, &below)?;
        (day.studio.borrow_mut().nodes.get_mut("link").unwrap()).value = Some("part".into());
        day.run("lon")?;
        if away {
            fs::remove_file(day.root.join(&day.scopes["ReplicatedStorage"][0]))?;
        }
        let store = day.root.join(&day.scopes["ServerStorage"][0]);
        let mut held = SettingsBytecode::read_file(&store)?;
        let link = held.instances.iter_mut().find(|row| row.name == "Link");
        (link.unwrap().attributes).insert("Own".into(), json!("files"));
        held.write_file(&store)?;
        {
            let mut studio = day.studio.borrow_mut();
            studio.nodes.get_mut("kit").unwrap().name = "Two".into();
            studio.nodes.remove("link");
        }
        for command in ["pl", "lon"] {
            match command {
                "pl" => drop(day.run(command)?),
                _ => day.start_deciding(ConflictSide::Editor)?,
            }
            let path = path_of_reference(&day, "Link")?;
            let place = ["ReplicatedStorage", "Two", "Part"];
            assert_eq!(path, place, "{away}, {command}");
        }
        let studio = day.studio.borrow();
        assert_eq!(studio.nodes["link"].value.as_deref(), Some("part"));
    }
    Ok(())
}

#[test]
fn a_script_whose_file_went_with_a_lost_store_keeps_its_text_in_studio() -> Result<()> {
    for moved in ["holder", "tool"] {
        for commands in [&["ps instances/ServerStorage.renium"][..], &["pl", "ps"]] {
            let fixture = day_fixture()?;
            let mut day = day_of(
                &fixture,
                &[
                    ("holder", "Holder", "Folder", "root"),
                    ("tool", "Tool", "ModuleScript", "holder"),
                    ("level", "Level", "StringValue", "tool"),
                    ("grip", "Grip", "ModuleScript", "tool"),
                    ("box", "Box", "Folder", "root2"),
                    ("shelf", "Shelf", "Folder", "root2"),
                ],
            )?;
            let texts = |day: &Day| {
                let studio = day.studio.borrow();
                let texts = studio.nodes.values().filter_map(|node| node.source.clone());
                texts.collect::<BTreeSet<_>>()
            };
            let had = texts(&day);
            day.move_row(moved, ["ReplicatedStorage", "ServerStorage"], "box")?;
            fs::remove_dir_all(day.root.join("src/ServerStorage/Box"))?;
            day.move_row("shelf", ["ServerStorage"; 2], "box")?;
            fs::remove_file(day.root.join(&day.scopes["ReplicatedStorage"][0]))?;
            for command in commands {
                day.run(command)?;
            }
            assert_eq!(texts(&day), had, "{moved}, {commands:?}");
            let [_, studio] = day.stand()?;
            let tool = |below: &str| {
                let tools = studio.iter().filter(|place| place.ends_with(below));
                tools.count()
            };
            let there = ["/Tool", "/Tool/Level", "/Tool/Grip"].map(tool);
            assert_eq!(there, [1; 3], "{moved}, {commands:?}: {studio:?}");
        }
    }
    Ok(())
}

#[test]
fn a_pull_leaves_no_old_file_of_a_script_that_studio_moved_from_a_lost_store() -> Result<()> {
    for edit in ["", "return 'edited'\n"] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("box", "Box", "Folder", "root"),
                ("tool", "Tool", "ModuleScript", "box"),
                ("part", "Part", "ModuleScript", "tool"),
            ],
        )?;
        fs::remove_file(day.root.join(&day.scopes["ReplicatedStorage"][0]))?;
        let folder = day.root.join("src/ReplicatedStorage/Box");
        let text = fs::read_to_string(folder.join("Tool/init.luau"))? + edit;
        fs::remove_dir_all(folder.join("Tool"))?;
        fs::write(folder.join("Tool.luau"), &text)?;
        day.studio.borrow_mut().nodes.get_mut("box").unwrap().name = "Crate".into();
        let answer = day.run("pl")?;
        let scripts = ["init", "Part"].map(|name| {
            let file = format!("src/ReplicatedStorage/Crate/Tool/{name}.luau");
            PathBuf::from(file)
        });
        let has = fs::read_to_string(day.root.join(&scripts[0]))?;
        assert_eq!(
            BTreeSet::from_iter(day.scripts()?),
            BTreeSet::from(scripts),
            "{answer}"
        );
        assert_eq!(has, text, "{answer}");
    }
    Ok(())
}

#[test]
fn a_pull_names_what_the_files_moved_by_its_place_there() -> Result<()> {
    let crate_there = ["ReplicatedStorage", "Rest", "Crate"];
    for (pull, target, place) in [
        // A store names its own instances by their rows.
        ("pl ServerStorage", "tool", Value::Null),
        ("pl ServerStorage", "crate", json!(crate_there)),
        ("pl", "grip", json!([&crate_there[..], &["Grip"]].concat())),
    ] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("tool", "Tool", "ModuleScript", "root"),
                ("crate", "Crate", "Folder", "root"),
                ("rest", "Rest", "Folder", "root"),
                ("holder", "Holder", "ObjectValue", "root2"),
            ],
        )?;
        let [from, to] = ["ReplicatedStorage", "ServerStorage"]
            .map(|service| day.root.join("src").join(service).join("Tool.luau"));
        fs::create_dir_all(to.parent().unwrap())?;
        fs::rename(from, to)?;
        day.move_row("crate", ["ReplicatedStorage"; 2], "rest")?;
        {
            let nodes = &mut day.studio.borrow_mut().nodes;
            let grip = Node {
                name: "Grip".into(),
                parent: Some("crate".into()),
                ..nodes["rest"].clone()
            };
            nodes.insert("grip".into(), grip);
            nodes.get_mut("holder").unwrap().value = Some(target.into());
        }
        let answer = day.run(pull)?;
        let store = fs::read(day.root.join(&day.scopes["ServerStorage"][0]))?;
        let rows = decode_settings_bytecode(&store)?.instances;
        let holder = rows.iter().find(|row| row.name == "Holder").unwrap();
        let named = &holder.properties["Value"]["pathSegments"];
        assert_eq!(named, &place, "{pull}, {target}: {answer}");
        day.run("lon")?;
        let studio = laid_out(day.context, &day.studio.borrow().snapshot(None))?;
        let unsettled = super::super::sim::unsettled(&day.files()?, &studio)?;
        assert_eq!(unsettled, None, "{pull}, {target}");
    }
    Ok(())
}

#[test]
fn stores_of_an_older_renium_go_through_every_command() -> Result<()> {
    let known = ["pl", "ps", "lon"].map(|command| (command, true));
    for (command, known) in known.into_iter().chain([("pl", false), ("ps", false)]) {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("tool", "Tool", "ModuleScript", "root"),
                ("rest", "Rest", "Folder", "root2"),
            ],
        )?;
        day.write_older_stores()?;
        match known {
            true => _ = day.pull(&[])?,
            false => {
                // A pull deletes its stage in there in the background.
                crate::system::files::wait_for_discards();
                reach(day.root.join(".renium"), |at| fs::remove_dir_all(at))?;
            }
        }
        let mut added = day.studio.borrow().nodes["rest"].clone();
        added.name = "Added".into();
        (day.studio.borrow_mut().nodes).insert("added".into(), added);
        day.run(command)
            .with_context(|| format!("{command}, known {known}"))?;
    }
    Ok(())
}

#[test]
fn what_studio_deletes_from_a_store_that_a_pull_wrote_again_stays_deleted() -> Result<()> {
    for command in ["lon", "ps"] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("tool", "Tool", "ModuleScript", "root"),
                ("holder", "Holder", "ObjectValue", "root2"),
                ("rest", "Rest", "Folder", "root2"),
            ],
        )?;
        let tool = day.root.join("src/ReplicatedStorage/Tool.luau");
        fs::rename(&tool, tool.with_file_name("Moved.luau"))?;
        fs::remove_file(day.root.join(&day.scopes["ServerStorage"][0]))?;
        let named = Some("tool".to_string());
        (day.studio.borrow_mut().nodes.get_mut("holder").unwrap()).value = named;
        day.run("pl")?;
        day.studio.borrow_mut().nodes.remove("rest");
        let answer = day.run(command)?;
        assert!(!day.studio.borrow().nodes.contains_key("rest"), "{answer}");
    }
    Ok(())
}

#[test]
fn a_script_the_store_does_not_have_stays_one_file_when_studio_puts_something_below_it()
-> Result<()> {
    for edit in ["", "return 'edited'\n"] {
        let fixture = day_fixture()?;
        let mut day = day_of(&fixture, &[("box", "Box", "Folder", "root2")])?;
        let [store, folder] = day.scopes["ServerStorage"].clone();
        let store = day.root.join(store);
        let had = fs::read(&store)?;
        let file = day.root.join(&folder).join("Tool.luau");
        crate::system::files::atomic_write_file(&file, b"return 1\n")?;
        fs::remove_file(&store)?;
        day.run("ps")?;
        fs::write(&store, had)?;
        let text = format!("return 1\n{edit}");
        fs::write(&file, &text)?;
        let tool = {
            let studio = day.studio.borrow();
            let mut tools = studio.nodes.iter().filter(|(_, node)| node.name == "Tool");
            tools.next().context("Studio has the script")?.0.clone()
        };
        let below = Node {
            name: "Below".into(),
            class: "Folder".into(),
            parent: Some(tool.clone()),
            source: None,
            value: None,
            attributes: BTreeMap::new(),
        };
        day.studio.borrow_mut().nodes.insert("below".into(), below);
        day.run("lon")?;
        let script = folder.join("Tool/init.luau");
        assert_eq!(day.scripts()?, std::slice::from_ref(&script), "{edit:?}");
        assert_eq!(fs::read_to_string(day.root.join(script))?, text);
        let studio = day.studio.borrow();
        let sources = studio.nodes.values().filter_map(|node| node.source.clone());
        assert_eq!(sources.collect::<Vec<_>>(), [text]);
    }
    Ok(())
}

#[test]
fn a_pull_keeps_studios_edit_of_a_script_sent_while_its_store_was_gone() -> Result<()> {
    let folder_or_script = [
        ("Folder", None),
        ("ModuleScript", None),
        ("Folder", Some("lon")),
        ("Folder", Some("ps")),
    ];
    for (class, both_edit_then) in folder_or_script {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("rest", "Rest", class, "root"),
                ("tool", "Tool", "ModuleScript", "rest"),
            ],
        )?;
        let [store, folder] = &day.scopes["ReplicatedStorage"];
        let below = day.root.join(folder).join("Rest");
        let file = below.with_extension("luau");
        fs::remove_file(day.root.join(store))?;
        fs::remove_dir_all(&below)?;
        fs::write(&file, "return 1\n")?;
        day.run("ps")?;
        let edited = Some("return 2\n".to_string());
        (day.studio.borrow_mut().nodes.get_mut("rest").unwrap()).source = edited.clone();
        if both_edit_then.is_some() {
            fs::write(&file, "return 3\n")?;
        }
        let answer = day.run("pl")?;
        let Some(command) = both_edit_then else {
            let text = fs::read_to_string(below.join("init.luau"))?;
            assert_eq!(Some(text), edited, "{class}: {answer}");
            continue;
        };
        let told = day.run(command);
        let source = day.studio.borrow().nodes["rest"].source.clone();
        assert_eq!(source, edited, "{command}: {answer}, {told:?}");
    }
    Ok(())
}

#[test]
fn a_script_both_sides_deleted_stays_away_when_the_store_it_came_from_goes() -> Result<()> {
    let fixture = day_fixture()?;
    let mut day = day_of(
        &fixture,
        &[
            ("tool", "Tool", "ModuleScript", "root"),
            ("grip", "Grip", "Folder", "tool"),
            ("crate", "Crate", "Folder", "root2"),
        ],
    )?;
    day.save()?;
    day.move_row("tool", ["ReplicatedStorage", "ServerStorage"], "crate")?;
    day.run("ps")?;
    fs::remove_file(day.root.join("src/ServerStorage/Crate/Tool/init.luau"))?;
    day.reopen()?;
    let kept = |id: &str| id != "tool" && id != "grip";
    day.studio.borrow_mut().nodes.retain(|id, _| kept(id));
    let asked = day.run("lon").unwrap_err();
    assert_eq!(asked.to_string(), "a choice");
    fs::remove_file(day.root.join(&day.scopes["ReplicatedStorage"][0]))?;
    let told = day.run("pl")?;
    assert_eq!(day.scripts()?, [] as [PathBuf; 0], "{told}");
    Ok(())
}

#[test]
fn a_script_the_files_deleted_stays_away_when_the_place_studio_saved_it_in_opens_again()
-> Result<()> {
    for (command, below) in [
        ("lon", true),
        ("ps --replace-studio", true),
        ("ps --replace-studio", false),
    ] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("tool", "Tool", "ModuleScript", "root"),
                ("grip", "Grip", "ModuleScript", "root"),
            ],
        )?;
        fs::remove_file(day.root.join("src/ReplicatedStorage/Tool.luau"))?;
        let edit = |id: &str, change: fn(&mut Node)| {
            change(day.studio.borrow_mut().nodes.get_mut(id).unwrap());
        };
        match below {
            true => edit("grip", |grip| grip.parent = Some("tool".into())),
            false => edit("tool", |tool| tool.source = Some("return 2\n".into())),
        }
        day.save()?;
        day.run("pl")?;
        day.run(command)?;
        let grip = [
            "src/ReplicatedStorage/Grip.luau",
            "src/ReplicatedStorage/Tool/Grip.luau",
        ];
        let grip = [PathBuf::from(grip[usize::from(below)])];
        assert_eq!(day.scripts()?, grip, "{command}, {below}");
        day.reopen()?;
        day.run("lon")?;
        assert_eq!(day.scripts()?, grip, "{command}, {below}, opened again");
        let class = (day.studio.borrow().nodes.get("tool")).map(|tool| tool.class.clone());
        assert_eq!(class.as_deref(), below.then_some("Folder"));
    }
    Ok(())
}

#[test]
fn a_new_script_whose_file_goes_before_any_sync_is_deleted() -> Result<()> {
    for command in ["lon", "ps", "pl"] {
        for [known, holds] in [[true, false], [false, false], [false, true]] {
            let fixture = day_fixture()?;
            let mut day = day_of(&fixture, &[("tool", "Tool", "ModuleScript", "root")])?;
            if !known {
                crate::system::files::wait_for_discards();
                reach(day.root.join(".renium"), |at| fs::remove_dir_all(at))?;
                let key = day.identity.pair_key();
                write_record(day.context, &key, &no_record(&day.identity))?;
                day.open()?;
            }
            let add = |parent: &str, name: &str, class: &str| {
                day.edit_row(json!({
                    "op": "add", "parent": parent, "name": name, "class": class,
                }))
            };
            add("ReplicatedStorage", "Made", "ModuleScript")?;
            let mut file = "src/ReplicatedStorage/Made.luau";
            if holds {
                add("ReplicatedStorage.Made", "Below", "Folder")?;
                file = "src/ReplicatedStorage/Made/init.luau";
            }
            fs::remove_file(day.root.join(file))?;
            let case = format!("{command}, known {known}, holds {holds}");
            day.run(command).with_context(|| case.clone())?;
            day.run("lon").with_context(|| case.clone())?;
            let left = [PathBuf::from("src/ReplicatedStorage/Tool.luau")];
            assert_eq!(day.scripts()?, left, "{case}");
            let studio = day.studio.borrow();
            let made = studio.nodes.values().find(|node| node.name == "Made");
            let class = made.map(|made| made.class.as_str());
            assert_eq!(class, holds.then_some("Folder"), "{case}");
        }
    }
    Ok(())
}

#[test]
fn a_deleted_instance_stays_away_that_studio_got_while_its_store_was_gone() -> Result<()> {
    for class in ["Folder", "ModuleScript"] {
        let fixture = day_fixture()?;
        let mut day = day_of(&fixture, &[("tool", "Tool", "ModuleScript", "root")])?;
        let store = day.root.join(&day.scopes["ReplicatedStorage"][0]);
        let had = fs::read(&store)?;
        fs::remove_file(&store)?;
        let source = Some("return 2\n".to_string());
        let grip = Node {
            name: "Grip".into(),
            class: class.into(),
            parent: Some("root".into()),
            source: source.clone().filter(|_| class == "ModuleScript"),
            value: None,
            attributes: BTreeMap::new(),
        };
        {
            let nodes = &mut day.studio.borrow_mut().nodes;
            nodes.insert("grip".into(), grip);
            nodes.get_mut("tool").unwrap().source = source;
        }
        day.save()?;
        day.run("ps --replace-studio")?;
        fs::write(&store, had)?;
        day.run("lon")?;
        day.studio.borrow_mut().nodes.remove("grip");
        day.run("pl")?;
        day.reopen()?;
        day.run("lon")?;
        let grip = |names: &Vec<String>| names.last().is_some_and(|name| name == "Grip");
        assert!(!day.places()?.iter().any(grip), "{class}");
        assert!(!day.studio.borrow().nodes.contains_key("grip"), "{class}");
    }
    Ok(())
}

#[test]
fn a_contested_script_in_a_folder_from_another_service_stays_contested() -> Result<()> {
    for command in ["ps", "lon"] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("box", "Box", "Folder", "root"),
                ("part", "Part", "ModuleScript", "box"),
                ("tool", "Tool", "ModuleScript", "root2"),
            ],
        )?;
        day.move_row("box", ["ReplicatedStorage", "ServerStorage"], "root2")?;
        day.move_row("tool", ["ServerStorage"; 2], "box")?;
        let file = "src/ServerStorage/Box/Tool.luau";
        fs::write(day.root.join(file), "return 1\n")?;
        let edited = Some("return 2\n".to_string());
        (day.studio.borrow_mut().nodes.get_mut("tool").unwrap()).source = edited.clone();
        let answer = day.run("pl")?;
        assert!(
            answer.contains(&format!("\"conflicts\":[\"{file}\"]")),
            "{answer}"
        );
        let told = day.run(command);
        let source = day.studio.borrow().nodes["tool"].source.clone();
        assert_eq!(source, edited, "{command}: {told:?}");
        assert_eq!(fs::read_to_string(day.root.join(file))?, "return 1\n");
    }
    Ok(())
}

#[test]
fn a_second_pull_keeps_a_rename_below_what_studio_took_out_of_a_moved_script() -> Result<()> {
    for group in [false, true] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("moved", "Moved", "ModuleScript", "root"),
                ("kept", "Kept", "ModuleScript", "moved"),
                ("named", "Named", "ModuleScript", "kept"),
                ("both", "Both", "ModuleScript", "root"),
            ],
        )?;
        let [here, there] = ["ReplicatedStorage", "ServerStorage"]
            .map(|service| day.root.join(&day.scopes[service][1]));
        let named = here.join("Moved/Kept/Named.luau");
        fs::rename(&named, named.with_file_name("Renamed.luau"))?;
        fs::create_dir_all(&there)?;
        fs::rename(here.join("Moved"), there.join("Moved"))?;
        fs::write(here.join("Both.luau"), "return 1\n")?;
        let mut studio = day.studio.borrow_mut();
        let into = if group { "group" } else { "root" };
        if group {
            let mut folder = studio.nodes["kept"].clone();
            folder.name = "Group".into();
            folder.class = "Folder".into();
            folder.parent = Some("root".into());
            folder.source = None;
            studio.nodes.insert("group".into(), folder);
        }
        studio.nodes.get_mut("kept").unwrap().parent = Some(into.into());
        studio.nodes.get_mut("both").unwrap().source = Some("return 2\n".into());
        drop(studio);
        let renamed = here.join(if group { "Group/Kept" } else { "Kept" });
        for _ in 0..2 {
            let answer = day.run("pl")?;
            assert!(renamed.join("Renamed.luau").is_file(), "{into}: {answer}");
        }
    }
    Ok(())
}

#[test]
fn a_folder_without_its_script_stays_when_the_folder_of_what_holds_it_moves() -> Result<()> {
    for command in ["ps", "lon"] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("value", "Value", "StringValue", "root"),
                ("folder", "Folder", "Folder", "value"),
                ("gone", "Gone", "ModuleScript", "folder"),
                ("other", "Other", "ModuleScript", "value"),
            ],
        )?;
        let [here, there] = ["ReplicatedStorage", "ServerStorage"]
            .map(|service| day.root.join(&day.scopes[service][1]));
        fs::remove_file(here.join("Value/Folder/Gone.luau"))?;
        fs::create_dir_all(&there)?;
        fs::rename(here.join("Value"), there.join("Moved"))?;
        let answer = day.run(command)?;
        let studio = day.studio.borrow();
        assert!(!studio.nodes.contains_key("gone"), "{command}: {answer}");
        assert!(studio.nodes.contains_key("folder"), "{command}: {answer}");
    }
    Ok(())
}

#[test]
fn a_folder_stays_when_all_scripts_leave_the_renamed_folder_above_it() -> Result<()> {
    for command in ["ps", "lon"] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("value", "Value", "StringValue", "root"),
                ("other", "Other", "ModuleScript", "value"),
                ("folder", "Folder", "Folder", "value"),
                ("part", "Part", "ModuleScript", "folder"),
            ],
        )?;
        let scripts = day.root.join(&day.scopes["ReplicatedStorage"][1]);
        let renamed = scripts.join("Renamed");
        fs::rename(scripts.join("Value"), &renamed)?;
        fs::rename(renamed.join("Folder/Part.luau"), scripts.join("Part.luau"))?;
        fs::rename(renamed.join("Other.luau"), scripts.join("Other.luau"))?;
        let answer = day.run(command)?;
        let left = ["Value", "Value/Folder", "Part", "Other"];
        let left = BTreeSet::from(left.map(|name| format!("ReplicatedStorage/{name}")));
        assert_eq!(day.stand()?, [left.clone(), left], "{command}: {answer}");
    }
    Ok(())
}

/// A script that moved out of a folder does not say that the folder moved: it
/// goes with the script above it, which was deleted.
#[test]
fn a_deleted_script_goes_with_the_folder_a_script_moved_out_of() -> Result<()> {
    for command in ["ps", "lon"] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("top", "Top", "Folder", "root"),
                ("tool", "Tool", "ModuleScript", "top"),
                ("box", "Box", "Folder", "tool"),
                ("part", "Part", "ModuleScript", "box"),
            ],
        )?;
        let scripts = day.root.join(&day.scopes["ReplicatedStorage"][1]);
        fs::rename(
            scripts.join("Top/Tool/Box/Part.luau"),
            scripts.join("Part.luau"),
        )?;
        fs::remove_dir_all(scripts.join("Top/Tool"))?;
        let answer = day.run(command)?;
        let left = ["Top", "Part"].map(|name| format!("ReplicatedStorage/{name}"));
        for side in day.stand()? {
            assert_eq!(side, BTreeSet::from(left.clone()), "{command}: {answer}");
        }
        assert_eq!(day.studio.borrow().nodes["part"].name, "Part");
    }
    Ok(())
}

#[test]
fn a_renamed_script_stays_itself_with_all_its_scripts_edited_and_one_deleted() -> Result<()> {
    for command in ["ps", "lon"] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("tool", "Tool", "ModuleScript", "root"),
                ("grip", "Grip", "ModuleScript", "tool"),
                ("value", "Value", "StringValue", "tool"),
                ("box", "Box", "Folder", "value"),
                ("part", "Part", "ModuleScript", "box"),
            ],
        )?;
        let scripts = day.root.join(&day.scopes["ReplicatedStorage"][1]);
        fs::write(scripts.join("Tool/init.luau"), "return 'new tool'\n")?;
        fs::write(scripts.join("Tool/Grip.luau"), "return 'new grip'\n")?;
        fs::remove_file(scripts.join("Tool/Value/Box/Part.luau"))?;
        fs::rename(scripts.join("Tool"), scripts.join("Named"))?;
        let answer = day.run(command)?;
        let named = ["Named", "Named/Grip", "Named/Value", "Named/Value/Box"];
        let named = named.map(|name| format!("ReplicatedStorage/{name}"));
        for side in day.stand()? {
            assert_eq!(side, BTreeSet::from(named.clone()), "{command}: {answer}");
        }
        assert_eq!(day.studio.borrow().nodes["tool"].name, "Named");
    }
    Ok(())
}

#[test]
fn a_folder_keeps_its_place_when_its_script_leaves_and_the_one_above_takes_another_name()
-> Result<()> {
    for (command, emptied) in [("ps", false), ("ps", true), ("lon", false), ("lon", true)] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("tool", "Tool", "ModuleScript", "root"),
                ("value", "Value", "StringValue", "tool"),
                ("box", "Box", "Folder", "value"),
                ("part", "Part", "ModuleScript", "box"),
            ],
        )?;
        let scripts = day.root.join(&day.scopes["ReplicatedStorage"][1]);
        let tool = scripts.join("Tool");
        fs::rename(tool.join("Value/Box/Part.luau"), tool.join("Part.luau"))?;
        if emptied {
            fs::remove_dir_all(tool.join("Value"))?;
        }
        fs::rename(tool.join("init.luau"), scripts.join("Named.luau"))?;
        let answer = day.run(command)?;
        let studio = day.studio.borrow();
        let held = studio.nodes.get("box");
        let held = held.map(|node| (node.name.as_str(), node.parent.as_deref()));
        let what = format!("{command}, emptied: {emptied}: {answer}");
        assert_eq!(held, Some(("Box", Some("value"))), "{what}");
    }
    Ok(())
}

#[test]
fn a_renamed_script_the_files_removed_stays_away_when_the_place_opens_again() -> Result<()> {
    let fixture = day_fixture()?;
    let mut day = day_of(
        &fixture,
        &[
            ("tool", "Tool", "ModuleScript", "root"),
            ("part", "Part", "ModuleScript", "tool"),
        ],
    )?;
    let scripts = day.root.join(&day.scopes["ReplicatedStorage"][1]);
    fs::remove_file(scripts.join("Tool/init.luau"))?;
    let mut studio = day.studio.borrow_mut();
    let tool = studio.nodes.get_mut("tool").unwrap();
    tool.name = "Named".into();
    tool.source = Some("return 1\n".into());
    drop(studio);
    day.save()?;
    let lease = day.bridge.activate_request_lease(Arc::new(
        crate::studio::bridge::BridgeRequestLease::new("push-fixture".into()),
    ))?;
    day.arm();
    let asked = day.start(writing_pair())?;
    let mut configuration = writing_pair();
    let ids = asked.conflicts.iter().map(|conflict| conflict.id.clone());
    configuration.decisions = ids.map(|id| (id, ConflictSide::Editor)).collect();
    assert!(!configuration.decisions.is_empty());
    day.arm();
    assert_eq!(day.start(configuration)?.error, None);
    drop(lease);
    day.reopen()?;
    day.run("lon")?;
    assert_eq!(day.studio.borrow().nodes["tool"].source, None);
    assert!(!scripts.join("Named/init.luau").exists());
    Ok(())
}

#[test]
fn a_script_edited_beside_its_copy_keeps_its_file_as_their_folder_is_renamed() -> Result<()> {
    for (edited, stays) in [
        ("return 'grip'\nreturn 1\n", true),
        ("local new = 1\n", false),
    ] {
        for command in ["ps", "lon"] {
            let fixture = day_fixture()?;
            let mut day = day_of(
                &fixture,
                &[
                    ("box", "Box", "Folder", "root"),
                    ("grip", "Grip", "ModuleScript", "box"),
                    ("tool", "Tool", "ModuleScript", "box"),
                    ("part", "Part", "ModuleScript", "tool"),
                ],
            )?;
            let folder = day.root.join("src/ReplicatedStorage");
            let old = fs::read_to_string(folder.join("Box/Grip.luau"))?;
            fs::write(folder.join("Box/Tool/Copy.luau"), &old)?;
            fs::write(folder.join("Box/Grip.luau"), edited)?;
            fs::rename(folder.join("Box"), folder.join("Crate"))?;
            let told = day.run(command).map_err(|error| format!("{error:#}"));
            let texts = [("Grip.luau", edited), ("Tool/Copy.luau", &old)];
            for (file, text) in texts {
                let held = fs::read_to_string(folder.join("Crate").join(file)).ok();
                assert_eq!(held.as_deref(), Some(text), "{command}, {file}: {told:?}");
                let name = names_of(Path::new(file)).pop();
                let studio = day.studio.borrow();
                let nodes = studio
                    .nodes
                    .values()
                    .filter(|node| Some(&node.name) == name.as_ref());
                let sources = nodes.map(|node| node.source.as_deref()).collect::<Vec<_>>();
                assert_eq!(sources, [Some(text)], "{command}, {file}: {told:?}");
            }
            let studio = day.studio.borrow();
            assert_eq!(studio.nodes["grip"].name == "Grip", stays, "{command}");
        }
    }
    Ok(())
}

#[test]
fn a_script_studio_edited_and_renamed_stays_contested_in_a_renamed_folder() -> Result<()> {
    let fixture = day_fixture()?;
    let mut day = day_of(
        &fixture,
        &[
            ("box", "Box", "Folder", "root"),
            ("tool", "Tool", "ModuleScript", "box"),
            ("level", "Level", "StringValue", "tool"),
        ],
    )?;
    let folder = day.root.join("src/ReplicatedStorage");
    fs::remove_file(folder.join("Box/Tool/init.luau"))?;
    let edited = Some("return 1\n".to_string());
    (day.studio.borrow_mut().nodes.get_mut("tool").unwrap()).source = edited.clone();
    let told = day.run("ps")?;
    assert!(
        told.contains("Studio changed it and the files removed it"),
        "{told}"
    );
    fs::create_dir_all(folder.join("Crate/Tool"))?;
    let store = day.root.join(&day.scopes["ReplicatedStorage"][0]);
    let mut document = SettingsBytecode::read_file(&store)?;
    let named = document
        .instances
        .iter_mut()
        .find(|row| row.settings_id == "box");
    named.unwrap().name = "Crate".into();
    crate::system::files::atomic_write_file(&store, &encode_settings_bytecode(&document)?)?;
    (day.studio.borrow_mut().nodes.get_mut("tool").unwrap()).name = "Hammer".into();
    for _ in 0..2 {
        let told = day.run("pl")?;
        let contested = "\"conflicts\":[\"src/ReplicatedStorage/Crate/Hammer/init.luau\"]";
        assert!(told.contains(contested), "{told}");
    }
    let told = day.run("ps")?;
    let source = day.studio.borrow().nodes["tool"].source.clone();
    assert_eq!(source, edited, "{told}");
    Ok(())
}

#[test]
fn a_script_studio_edited_stays_while_its_store_is_gone_and_the_files_renamed_it() -> Result<()> {
    let fixture = day_fixture()?;
    let mut day = day_of(
        &fixture,
        &[
            ("box", "Box", "Folder", "root"),
            ("far", "Far", "Folder", "root"),
            ("tool", "Tool", "ModuleScript", "far"),
            ("level", "Level", "StringValue", "tool"),
        ],
    )?;
    day.move_row("tool", ["ReplicatedStorage"; 2], "box")?;
    day.move_row("box", ["ReplicatedStorage", "ServerStorage"], "root2")?;
    let folder = day.root.join("src/ServerStorage/Box");
    fs::rename(folder.join("Tool"), folder.join("Hammer"))?;
    day.run("pl")?;
    fs::remove_file(folder.join("Hammer/init.luau"))?;
    let edited = Some("return 1\n".to_string());
    (day.studio.borrow_mut().nodes.get_mut("tool").unwrap()).source = edited.clone();
    let [store, scripts] = day.scopes["ServerStorage"].clone();
    let told = day.run(&format!("ps {} {}", store.display(), scripts.display()))?;
    assert!(
        told.contains("Studio changed it and the files removed it"),
        "{told}"
    );
    fs::remove_file(day.root.join(&day.scopes["ReplicatedStorage"][0]))?;
    let told = day.run("ps")?;
    let source = day.studio.borrow().nodes["tool"].source.clone();
    assert_eq!(source, edited, "{told}");
    Ok(())
}

#[test]
fn a_folder_that_took_the_place_of_a_script_stays_one_while_a_store_is_gone() -> Result<()> {
    let fixture = day_fixture()?;
    let mut day = day_of(
        &fixture,
        &[
            ("tool", "Tool", "ModuleScript", "root"),
            ("part", "Part", "ModuleScript", "tool"),
        ],
    )?;
    day.move_row("tool", ["ReplicatedStorage", "ServerStorage"], "root2")?;
    fs::remove_file(day.root.join("src/ServerStorage/Tool/init.luau"))?;
    (day.studio.borrow_mut().nodes).retain(|id, _| id != "tool" && id != "part");
    fs::remove_file(day.root.join(&day.scopes["ReplicatedStorage"][0]))?;
    for command in ["ps --replace-studio", "lon"] {
        let told = day.run(command)?;
        let source = day.studio.borrow().nodes["tool"].source.clone();
        assert_eq!(source, None, "{command}: {told}");
    }
    Ok(())
}

#[test]
fn a_script_with_a_child_brought_back_is_written_where_its_store_was_gone() -> Result<()> {
    let fixture = day_fixture()?;
    let mut day = day_of(
        &fixture,
        &[
            ("tool", "Tool", "ModuleScript", "root"),
            ("level", "Level", "ModuleScript", "tool"),
            ("pointer", "Pointer", "ObjectValue", "root2"),
        ],
    )?;
    day.save()?;
    (day.studio.borrow_mut().nodes.get_mut("pointer").unwrap()).value = Some("level".into());
    day.run("pl")?;
    day.reopen()?;
    day.studio.borrow_mut().nodes.remove("level");
    fs::remove_file(day.root.join(&day.scopes["ReplicatedStorage"][0]))?;
    fs::remove_dir_all(day.root.join("src/ReplicatedStorage"))?;
    let _lease = day.bridge.activate_request_lease(Arc::new(
        crate::studio::bridge::BridgeRequestLease::new("push-fixture".into()),
    ))?;
    day.arm();
    let setup = day.start(writing_pair())?;
    let mut configuration = writing_pair();
    let sides = (setup.conflicts.iter())
        .map(|found| (found.id.clone(), found.only.unwrap_or(ConflictSide::Editor)));
    configuration.decisions = sides.collect();
    day.arm();
    let setup = day.start(configuration)?;
    assert!(setup.error.is_none(), "{:?}", setup.error);
    assert!(day.studio.borrow().nodes.contains_key("level"));
    let files = ["Tool/Level.luau", "Tool/init.luau"];
    let files = files.map(|file| Path::new("src/ReplicatedStorage").join(file));
    assert_eq!(day.scripts()?, files);
    assert_eq!(
        fs::read_to_string(day.root.join(&files[1]))?,
        "return 'tool'\n"
    );
    Ok(())
}

#[test]
fn a_script_that_a_push_moved_out_of_a_lost_store_does_not_come_back_with_it() -> Result<()> {
    let fixture = day_fixture()?;
    let mut day = day_of(
        &fixture,
        &[
            ("box", "Box", "Folder", "root"),
            ("tool", "Tool", "ModuleScript", "box"),
            ("other", "Other", "ModuleScript", "box"),
            ("part", "Part", "ModuleScript", "root"),
            ("level", "Level", "ModuleScript", "part"),
            ("crate", "Crate", "Folder", "root2"),
        ],
    )?;
    day.move_row("tool", ["ReplicatedStorage", "ServerStorage"], "crate")?;
    fs::remove_file(day.root.join(&day.scopes["ReplicatedStorage"][0]))?;
    let scripts = day.root.join("src/ReplicatedStorage");
    fs::remove_dir_all(&scripts)?;
    day.run("ps")?;
    fs::create_dir_all(&scripts)?;
    fs::write(scripts.join("Part.luau"), "return 'files'\n")?;
    day.run("pl")?;
    fs::rename(
        scripts.join("Box"),
        day.root.join("src/ServerStorage/Crate/Box"),
    )?;
    day.run("ps")?;
    day.run("lon")?;
    let tool = day.root.join("src/ServerStorage/Crate/Tool.luau");
    assert_eq!(fs::read_to_string(tool)?, "return 'tool'\n");
    assert!(day.studio.borrow().nodes.contains_key("tool"));
    Ok(())
}

#[test]
fn a_contested_edit_in_another_service_stays_when_its_place_opens_again() -> Result<()> {
    let fixture = day_fixture()?;
    let mut day = day_of(
        &fixture,
        &[
            ("far", "Far", "Folder", "root"),
            ("box", "Box", "Folder", "root"),
            ("tool", "Tool", "ModuleScript", "box"),
            ("level", "Level", "Folder", "tool"),
        ],
    )?;
    fs::remove_file(day.root.join("src/ReplicatedStorage/Box/Tool/init.luau"))?;
    let edited = Some("return 1\n".to_string());
    (day.studio.borrow_mut().nodes.get_mut("tool").unwrap()).source = edited.clone();
    day.save()?;
    day.move_row("far", ["ReplicatedStorage", "ServerStorage"], "root2")?;
    (day.studio.borrow_mut().nodes.get_mut("box").unwrap()).parent = Some("far".into());
    day.run("pl")?;
    day.reopen()?;
    let asked = day.run("ps")?;
    assert!(asked.contains("Tool"), "{asked}");
    assert_eq!(day.studio.borrow().nodes["tool"].source, edited);
    Ok(())
}

#[test]
fn what_the_files_never_had_stays_when_its_place_opens_again() -> Result<()> {
    let fixture = day_fixture()?;
    let mut day = day_of(
        &fixture,
        &[
            ("box", "Box", "Folder", "root"),
            ("tool", "Tool", "ModuleScript", "box"),
            ("part", "Part", "StringValue", "root"),
        ],
    )?;
    let level = Node {
        name: "Level".into(),
        class: "ModuleScript".into(),
        parent: Some("tool".into()),
        source: Some("return 'level'\n".into()),
        value: None,
        attributes: BTreeMap::new(),
    };
    let mark = Node {
        name: "Mark".into(),
        class: "StringValue".into(),
        source: None,
        value: Some("v1".into()),
        ..level.clone()
    };
    (day.studio.borrow_mut().nodes).extend([("level".into(), level), ("mark".into(), mark)]);
    day.save()?;
    day.move_row("tool", ["ReplicatedStorage", "ServerStorage"], "root2")?;
    day.run("ps")?;
    (day.studio.borrow_mut().nodes.get_mut("part").unwrap()).value = Some("v2".into());
    day.run("pl ReplicatedStorage")?;
    day.reopen()?;
    let lost = super::super::open_place::lost_work(day.context, day.bridge)?;
    assert!(!lost.paths.is_empty());
    let mut args = automation_push_args(day.context, &json!({}), false)?;
    args.changed_paths = (lost.paths.iter())
        .map(|path| day.root.join(path))
        .collect();
    day.push(args, None, true)?;
    let studio = day.studio.borrow();
    assert_eq!(studio.nodes["tool"].parent.as_deref(), Some("root2"));
    for own in ["level", "mark"] {
        assert!(studio.nodes.contains_key(own), "{own}: {:?}", lost.paths);
    }
    Ok(())
}

#[test]
fn a_script_deleted_before_the_first_pull_stays_away_when_its_place_opens_again() -> Result<()> {
    let fixture = day_fixture()?;
    let mut day = Day::begin(&fixture, 1)?;
    let mut nodes = day.studio.borrow().nodes.clone();
    nodes.retain(|_, node| node.parent.is_none());
    let tool = Node {
        name: "Tool".into(),
        class: "ModuleScript".into(),
        parent: Some("root".into()),
        source: Some("return 'tool'\n".into()),
        value: None,
        attributes: BTreeMap::new(),
    };
    day.studio.borrow_mut().nodes = nodes.clone();
    day.studio.borrow_mut().nodes.insert("tool".into(), tool);
    day.save()?;
    day.studio.borrow_mut().nodes = nodes;
    day.run("pl")?;
    day.reopen()?;
    assert!(day.studio.borrow().nodes.contains_key("tool"));
    day.run("lon")?;
    assert!(day.scripts()?.is_empty());
    assert!(!day.studio.borrow().nodes.contains_key("tool"));
    Ok(())
}

#[test]
fn what_a_pull_of_one_service_took_out_stays_when_its_place_opens_again() -> Result<()> {
    let below = [
        ("box", "Box", "Folder", "root2"),
        ("tool", "Tool", "ModuleScript", "box"),
        ("level", "Level", "Folder", "tool"),
    ];
    let services = ["ServerStorage", "ReplicatedStorage"];
    for (command, moves) in [("ps", false), ("lon", false), ("ps", true), ("lon", true)] {
        let fixture = day_fixture()?;
        let mut day = day_of(&fixture, &below)?;
        day.save()?;
        if moves {
            day.move_row("box", services, "root")?;
        }
        let into = ["root", "root2"][usize::from(moves)];
        (day.studio.borrow_mut().nodes.get_mut("tool").unwrap()).parent = Some(into.into());
        if moves {
            day.run("ps")?;
        }
        let service = services[usize::from(moves)];
        day.run(&format!("pl {service}"))?;
        day.reopen()?;
        let answer = day.run(command)?;
        let is_there = day.studio.borrow().nodes.contains_key("level");
        assert!(is_there, "{command}, moves {moves}: {answer}");
        day.run("pl")?;
        let [files, studio] = day.stand()?;
        let place = format!("{service}/Box/Tool/Level");
        assert!(files.contains(&place), "{command}, moves {moves}");
        assert_eq!(files, studio, "{command}, moves {moves}");
    }
    // What a sync of all services has not found either was deleted, and so was
    // what a pull took that knew all of Studio's changes.
    for (command, knows) in [("pl", false), ("lon", false), ("pl", true), ("lon", true)] {
        let fixture = day_fixture()?;
        let part = ("part", "Part", "ModuleScript", "root");
        let mut day = day_of(&fixture, &[&below[..], &[part]].concat())?;
        day.save()?;
        (day.studio.borrow_mut().nodes).retain(|id, _| !["tool", "level"].contains(&&**id));
        for command in ["pl ServerStorage", command] {
            match knows {
                true => day.run_next(command)?,
                false => day.run(command)?,
            };
            let edited = day.root.join("src/ReplicatedStorage/Part.luau");
            fs::write(edited, "return 'edited'\n")?;
        }
        day.reopen()?;
        day.run("ps")?;
        let [files, studio] = day.stand()?;
        let left = ["ReplicatedStorage/Part", "ServerStorage/Box"];
        assert_eq!(files, left.map(String::from).into());
        assert_eq!(files, studio, "{command}, knows {knows}");
    }
    Ok(())
}

/// Studio's copy of a store that the files lost is what it held before a push.
#[test]
fn a_script_sent_where_its_store_was_gone_is_known_to_the_next_push() -> Result<()> {
    let fixture = day_fixture()?;
    let mut day = day_of(
        &fixture,
        &[
            ("solo", "Solo", "StringValue", "root"),
            ("own", "Own", "Folder", "root2"),
        ],
    )?;
    let store = day.root.join(&day.scopes["ServerStorage"][0]);
    fs::remove_file(&store)?;
    let folder = day.root.join("src/ServerStorage");
    fs::create_dir_all(&folder)?;
    fs::write(folder.join("Tool.luau"), "return 'tool'\n")?;
    day.run_next("ps --replace-studio")?;
    day.run_next("lon")?;
    assert!(store.is_file());
    let mut document = SettingsBytecode::read_file(&store)?;
    let own = (document.instances.iter_mut()).find(|row| row.name == "Own");
    let own = own.context("the store has no such row")?;
    own.attributes.insert("Kind".into(), json!("files"));
    document.write_file(&store)?;
    (day.studio.borrow_mut().nodes.get_mut("solo").unwrap()).value = Some("studio".into());
    day.run_next("ps")?;
    let studio = day.studio.borrow().clone();
    assert_eq!(studio.nodes["own"].attributes["Kind"], "files");
    assert!((studio.nodes.values()).any(|node| node.name == "Tool"));
    assert!(folder.join("Tool.luau").is_file());
    Ok(())
}

/// The last save has the scripts in the other form of their files, one with the
/// text that its file still has.
#[test]
fn a_script_whose_first_child_was_not_saved_keeps_one_file() -> Result<()> {
    for command in ["lon", "ps"] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("tool", "Tool", "ModuleScript", "root"),
                ("other", "Other", "ModuleScript", "root"),
            ],
        )?;
        day.save()?;
        for (id, parent) in [("level", "tool"), ("part", "other")] {
            let child = Node {
                name: id.into(),
                class: "Folder".into(),
                parent: Some(parent.into()),
                source: None,
                value: None,
                attributes: BTreeMap::new(),
            };
            day.studio.borrow_mut().nodes.insert(id.into(), child);
        }
        (day.studio.borrow_mut().nodes.get_mut("other").unwrap()).source =
            Some("return 'edited'\n".into());
        day.run("pl")?;
        day.reopen()?;
        let answer = day.run(command)?;
        let files = ["Other/init.luau", "Tool/init.luau"];
        let files = files.map(|file| Path::new("src/ReplicatedStorage").join(file));
        assert_eq!(day.scripts()?, files, "{command}: {answer}");
        let [files, studio] = day.stand()?;
        assert!(files.contains("ReplicatedStorage/Tool/level"), "{command}");
        assert_eq!(files, studio, "{command}: {answer}");
    }
    Ok(())
}

/// The files have another text of it since, which may end its lines otherwise.
#[test]
fn a_saved_place_keeps_what_a_sync_took_from_no_file() -> Result<()> {
    let fixture = day_fixture()?;
    let mut day = Day::begin(&fixture, 1)?;
    day.save()?;
    day.arm();
    let data = PathBuf::from("src/ReplicatedStorage/Data.json");
    let [studio, files] = ["[1]", "[2]"].map(|text| ProjectSnapshot {
        entries: [(data.clone(), SnapshotEntry::file(text.as_bytes().to_vec()))].into(),
    });
    let changes = MergeChanges {
        studio: [data.clone()].into(),
        ..Default::default()
    };
    let scopes = [data.clone()];
    let compared = Some((&scopes[..], &changes));
    super::super::open_place::learn_studio(day.context, day.bridge, (&studio, &files), compared)?
        .keep(day.context, day.bridge)?;
    day.reopen()?;
    let held = synced_files(day.context, day.bridge)?;
    assert_eq!(&*held.kept(&data).context("The text is not kept")?, b"[1]");
    Ok(())
}

/// Live Sync keeps the last sync in its own record.
#[test]
fn a_pull_that_finds_nothing_after_live_sync_keeps_what_is_known_of_the_place() -> Result<()> {
    let fixture = day_fixture()?;
    let mut day = day_of(
        &fixture,
        &[
            ("box", "Box", "Folder", "root"),
            ("tool", "Tool", "ModuleScript", "box"),
            ("own", "Own", "StringValue", "root2"),
        ],
    )?;
    day.run_next("lon")?;
    (day.studio.borrow_mut().nodes.get_mut("own").unwrap()).name = "Named".into();
    day.save()?;
    let answer = day.run_next("pl ReplicatedStorage")?;
    assert!(!answer.contains("changedPaths"), "{answer}");
    day.reopen()?;
    let lost = super::super::open_place::lost_work(day.context, day.bridge)?;
    assert!(lost.paths.is_empty(), "{:?}", lost.paths);
    let answer = day.run("pl")?;
    assert!(!answer.contains("conflict"), "{answer}");
    let [files, studio] = day.stand()?;
    assert!(files.contains("ServerStorage/Named"), "{files:?}");
    assert_eq!(files, studio);
    Ok(())
}

/// A pull of one service has no name for what the files moved to another, so it
/// leaves the reference that Studio's new instance has to it empty.
#[test]
fn what_a_pull_took_with_an_empty_reference_stays_deleted() -> Result<()> {
    for command in ["ps", "lon"] {
        let fixture = day_fixture()?;
        let below = [
            ("tool", "Tool", "ModuleScript", "root"),
            ("level", "Level", "Folder", "tool"),
        ];
        let mut day = day_of(&fixture, &below)?;
        let source = day.root.join("src");
        fs::create_dir_all(source.join("ServerStorage"))?;
        fs::rename(
            source.join("ReplicatedStorage/Tool"),
            source.join("ServerStorage/Tool"),
        )?;
        let refers = Node {
            name: "Refers".into(),
            class: "ObjectValue".into(),
            parent: Some("root".into()),
            value: Some("level".into()),
            attributes: BTreeMap::new(),
            source: None,
        };
        (day.studio.borrow_mut().nodes).insert("refers".into(), refers);
        day.run("pl ReplicatedStorage")?;
        day.studio.borrow_mut().nodes.remove("refers");
        day.run(command)?;
        let [files, studio] = day.stand()?;
        assert!(studio.contains("ServerStorage/Tool/Level"), "{command}");
        assert!(!studio.contains("ReplicatedStorage/Refers"), "{command}");
        assert!(command == "ps" || files == studio, "{files:?}");
    }
    Ok(())
}

#[test]
fn a_script_left_below_one_that_moved_goes_with_what_was_above_them() -> Result<()> {
    for command in ["ps", "lon"] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("outer", "Outer", "ModuleScript", "root"),
                ("inner", "Inner", "ModuleScript", "outer"),
                ("below", "Below", "ModuleScript", "inner"),
            ],
        )?;
        for (from, to) in [
            ("ReplicatedStorage/Outer/Inner", "ServerStorage/Inner"),
            ("ReplicatedStorage/Outer", "ReplicatedStorage/Renamed"),
        ] {
            let source = day.root.join("src");
            fs::create_dir_all(source.join(to).parent().unwrap())?;
            let to = source.join(to).with_extension("luau");
            fs::rename(source.join(from).join("init.luau"), to)?;
        }
        day.run(command)?;
        let there = BTreeSet::from(
            [
                "ReplicatedStorage/Renamed",
                "ReplicatedStorage/Renamed/Inner",
                "ReplicatedStorage/Renamed/Inner/Below",
                "ServerStorage/Inner",
            ]
            .map(str::to_string),
        );
        assert_eq!(day.stand()?, [there.clone(), there], "{command}");
    }
    Ok(())
}

/// A value goes along with what moves in its service, also while Studio has a
/// change of its own that no pull took.
#[test]
fn a_value_goes_beside_a_move_while_studio_has_a_change_of_its_own() -> Result<()> {
    let fixture = day_fixture()?;
    let mut day = day_of(
        &fixture,
        &[
            ("solo", "Solo", "StringValue", "root"),
            ("lamps", "Lamps", "Folder", "root"),
            ("cones", "Cones", "Folder", "root"),
            ("cone", "Cone", "Folder", "cones"),
            ("own", "Own", "StringValue", "root2"),
        ],
    )?;
    let value = |day: &Day<'_>, id: &str| day.studio.borrow().nodes[id].value.clone();
    (day.studio.borrow_mut().nodes.get_mut("own").unwrap()).value = Some("studio".into());
    let store = day.root.join(&day.scopes["ReplicatedStorage"][0]);
    for (sent, from, parent) in [("v1", "Cones.Cone", "Lamps"), ("v2", "Lamps.Cone", "Cones")] {
        let ops = json!([
            {"op": "set", "service": "ReplicatedStorage", "path": "Solo", "props": {"Value": sent}},
            {"op": "move", "service": "ReplicatedStorage", "path": from, "parent": parent},
        ]);
        crate::bytecode::add_batch::apply_store_batch(
            crate::bytecode::add_batch::parse_batch_ops(&ops.to_string())?,
            &|service: &str| -> Result<_> { Ok((store.clone(), service.to_string())) },
            crate::bytecode::ScriptFiles::TakenIn,
            &crate::bytecode::target::MappedStores::default(),
            false,
            false,
        )?;
        let answer = day.run_next("ps")?;
        assert_eq!(value(&day, "solo").as_deref(), Some(sent), "{answer}");
        assert_eq!(value(&day, "own").as_deref(), Some("studio"), "{answer}");
        let place = format!("ReplicatedStorage/{parent}/Cone");
        assert!(day.stand()?[1].contains(&place), "{answer}");
    }
    Ok(())
}

/// A pull of one service goes by what is known of Studio, tells of the edits
/// in that service alone and leaves what Studio changed in others to a later
/// command.
#[test]
fn a_pull_of_one_service_goes_by_the_last_sync_and_leaves_the_others_to_later() -> Result<()> {
    for after in ["pl", "pl ServerStorage", "ps"] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("solo", "Solo", "StringValue", "root"),
                ("shop", "Shop", "ModuleScript", "root"),
                ("own", "Own", "StringValue", "root2"),
                ("tool", "Tool", "ModuleScript", "root2"),
            ],
        )?;
        day.counter = 1;
        for (id, value) in [("solo", "chosen"), ("own", "beside")] {
            let mut studio = day.studio.borrow_mut();
            studio.nodes.get_mut(id).unwrap().value = Some(value.into());
        }
        let tool = day.root.join("src/ServerStorage/Tool.luau");
        fs::write(&tool, "return 'edited'\n")?;
        let captures = || (EXPORTS.with(Cell::get), capture_requests());
        let before = captures();
        let answer = day.run_next("pl ReplicatedStorage")?;
        let files = &day.marks()?[0];
        assert!(files.contains_key("chosen") && !files.contains_key("beside"));
        assert!(!answer.contains("Tool"), "{answer}");
        let answer = day.run_next("pl ReplicatedStorage")?;
        assert!(!answer.contains("changedPaths"), "{answer}");
        assert_eq!(captures(), before);
        let answer = day.run_next(after)?;
        assert_eq!(after == "ps", !answer.contains("Tool"), "{after}: {answer}");
        if after != "ps" {
            assert_eq!(captures(), before, "{after}");
        }
        day.run_next("ps")?;
        day.run_next("pl")?;
        let [files, studio] = day.marks()?;
        assert_eq!(files, studio, "{after}");
        for mark in ["chosen", "beside", "return 'edited'"] {
            assert!(files.contains_key(mark), "{after}: {mark} of {files:?}");
        }
    }
    Ok(())
}

/// A day whose first pull finds Studio as it saved its place, or `ahead` of
/// it, and whose stores are at times those of an `older` Renium.
fn without_session_ids(project: &mut ProjectSnapshot) -> Result<()> {
    for (path, entry) in &mut project.entries {
        if !crate::snapshot::export::is_store_path(path) {
            continue;
        }
        let mut document = settings_document(Some(entry))?;
        for row in &mut document.instances {
            for value in row.properties.values_mut() {
                if let Some(reference) = value.as_object_mut() {
                    reference.remove("debugId");
                }
            }
        }
        *entry = SnapshotEntry::file(encode_settings_bytecode(&document)?);
    }
    Ok(())
}

fn remove_empty_below(folder: &Path) -> Result<()> {
    let mut holds = false;
    for entry in fs::read_dir(folder).into_iter().flatten() {
        let path = entry?.path();
        if path.is_dir() {
            remove_empty_below(&path)?;
        }
        holds |= path.exists();
    }
    if !holds && folder.is_dir() {
        fs::remove_dir(folder)?;
    }
    Ok(())
}

fn run_day(
    seed: u64,
    [ahead, older, copies, switches]: [bool; 4],
    log: &mut Vec<String>,
) -> Result<()> {
    let fixture = day_fixture()?;
    let mut day = Day::begin(&fixture, seed)?;
    for _ in 0..if ahead { 6 } else { 0 } {
        let what = day.edit_studio()?;
        log.push(format!("before the first pull: {what}"));
    }
    day.arm();
    crate::automation::runtime::pull_into_files(day.context, &json!({}), day.bridge, false)?;
    let start = day.marks()?;
    anyhow::ensure!(start[0] == start[1], "the first pull: {start:?}");
    day.synced = start[0].keys().cloned().collect();
    // That pull took the place whole, what Studio had dropped with it.
    day.saved_alone.clear();
    let edited = |mark: &String| day.dropped[1].contains(mark);
    (day.saved_own).retain(|mark| !day.synced.contains(mark) && !edited(mark));
    for (id, node) in &day.studio.borrow().nodes {
        log.push(format!("{id}: {node:?}"));
    }
    if older {
        day.write_older_stores()?;
        day.pull(&[])?;
    }
    (day.copies, day.switches) = (copies, switches);
    for _ in 0..STEPS {
        for _ in 0..day.rng.below(3) {
            let what = day.edit_files()?;
            log.push(what);
        }
        for _ in 0..day.rng.below(3) {
            let what = day.edit_studio()?;
            log.push(what);
        }
        match day.rng.below(12) {
            0 => {
                day.save()?;
                log.push("Studio saves".into());
            }
            1 => {
                day.reopen()?;
                log.push("Studio opens its place again".into());
            }
            2..=4 => {
                let service = ["ReplicatedStorage", "ServerStorage"][day.rng.below(2)];
                let what = day.take_store(service)?;
                log.push(what);
            }
            _ => {}
        }
        if switches && day.rng.below(3) == 0 {
            let what = day.switch_branch()?;
            log.push(what);
        }
        let (before, stood) = (day.marks()?, day.studio.borrow().clone());
        let references = day.references()?;
        let holders = copies.then(|| day.holders()).transpose()?;
        #[cfg(windows)]
        let scan = scanned::scan_of(&day.root)?;
        let answer = day.command(log)?;
        #[cfg(windows)]
        drop(scan);
        day.moved.clear();
        day.deleted.clear();
        log.push(format!("  answered {}", answer.text));
        if std::env::var_os("RENIUM_SIM_DUMP").is_some() {
            log.push(day.dump()?);
            log.push(format!(
                "dropped {:?}, synced {:?}",
                day.dropped, day.synced
            ));
        }
        day.check(&before, &stood, &answer)?;
        day.check_references(&references, &answer)?;
        if let Some(holders) = holders {
            day.check_holders(&holders, &answer)?;
        }
        day.note_written_again(&answer)?;
    }
    Ok(())
}

/// The files move a script to another service while a save of the place has
/// values that Studio changed beside it and below it.
#[test]
fn a_place_that_opens_again_tells_what_the_files_replaced_beside_a_moved_script() -> Result<()> {
    let mut checks = Cases::default();
    let by_hand = "by hand in Studio too, which saves it";
    for (moved, replaced) in [("ps", false), ("ps", true), ("", true), (by_hand, true)] {
        for (again, unsaved) in [(false, false), (false, true), (true, false), (true, true)] {
            checks.add(move |_| {
                let fixture = day_fixture()?;
                let mut day = day_of(
                    &fixture,
                    &[
                        ("level", "Level", "StringValue", "root"),
                        ("tool", "Tool", "ModuleScript", "root"),
                        ("price", "Price", "StringValue", "tool"),
                    ],
                )?;
                let set = |day: &Day, id: &str, value: &str| {
                    day.studio.borrow_mut().nodes.get_mut(id).unwrap().value = Some(value.into());
                };
                set(&day, "level", "first");
                set(&day, "price", "first");
                day.pull(&[])?;
                day.run("lon")?;
                let there = day.root.join("src/ServerStorage");
                fs::create_dir_all(&there)?;
                fs::rename(
                    day.root.join("src/ReplicatedStorage/Tool"),
                    there.join("Tool"),
                )?;
                set(&day, "level", "studio");
                set(&day, "price", "studio");
                day.save()?;
                if moved == by_hand {
                    let parent = Some("root2".into());
                    (day.studio.borrow_mut().nodes.get_mut("tool").unwrap()).parent = parent;
                    day.save()?;
                } else if !moved.is_empty() {
                    day.run(moved)?;
                }
                if unsaved {
                    let folder = Node {
                        name: "Box".into(),
                        class: "Folder".into(),
                        parent: Some("root".into()),
                        value: None,
                        attributes: BTreeMap::new(),
                        source: None,
                    };
                    day.studio.borrow_mut().nodes.insert("box".into(), folder);
                }
                if replaced {
                    day.run("ps --replace-studio")?;
                }
                day.reopen()?;
                if again {
                    let lost = super::super::open_place::lost_work(day.context, day.bridge)?.paths;
                    let lost = lost.iter().map(|path| path.display().to_string());
                    day.run(&format!("ps {}", lost.collect::<Vec<_>>().join(" ")))?;
                }
                day.run("lon")?;
                let wanted = ["studio", "first"][usize::from(replaced)];
                let files = day.file_marks(None)?;
                for id in ["level", "price"] {
                    let held = day.studio.borrow().nodes[id].value.clone();
                    assert_eq!(
                        held.as_deref(),
                        Some(wanted),
                        "{id}, {moved}, {replaced}, {again}, {unsaved}"
                    );
                }
                assert_eq!(
                    files.get(wanted),
                    Some(&2),
                    "{replaced}, {again}, {unsaved}: {files:?}"
                );
                Ok(())
            });
        }
    }
    checks.run()
}

/// Studio deleted what the files changed since.
#[test]
fn a_pull_keeps_what_the_files_changed_in_an_instance_that_studio_deleted() -> Result<()> {
    let mut checks = Cases::default();
    for flags in 0..64 {
        let [gone, edited, moved, child, script, left] =
            [1, 2, 4, 8, 16, 32].map(|flag| flags & flag != 0);
        if left && !script {
            continue;
        }
        for pull in ["pl", "pl ReplicatedStorage"] {
            checks.add(move |wrong| {
                let fixture = day_fixture()?;
                let mut day = day_of(
                    &fixture,
                    &[
                        ("top", "Top", "ModuleScript", "root"),
                        (
                            "part",
                            "Part",
                            if script { "ModuleScript" } else { "Folder" },
                            "top",
                        ),
                        ("deep", "Deep", "Folder", "part"),
                        ("other", "Other", "ModuleScript", "root"),
                    ],
                )?;
                let [store, scripts] = day.scopes["ReplicatedStorage"].clone();
                day.edit_row(json!({
                    "op": "set", "service": "ReplicatedStorage", "path": "part", "attrs": {"K": "v"},
                }))?;
                if gone {
                    fs::remove_file(day.root.join(&scripts).join("Top/init.luau"))?;
                }
                if left {
                    fs::remove_file(day.root.join(&scripts).join("Top/Part/init.luau"))?;
                }
                let mut studio = day.studio.borrow_mut();
                studio.nodes.remove("part");
                if moved {
                    studio.nodes.get_mut("deep").unwrap().parent = Some("top".into());
                } else {
                    studio.nodes.remove("deep");
                }
                if edited {
                    studio.nodes.get_mut("top").unwrap().source = Some("return 'studio'\n".into());
                }
                if child {
                    let link = Node {
                        name: "Link".into(),
                        class: "ObjectValue".into(),
                        parent: Some("top".into()),
                        value: Some("other".into()),
                        attributes: BTreeMap::new(),
                        source: None,
                    };
                    studio.nodes.insert("link".into(), link);
                }
                drop(studio);
                let answer = day.run(pull)?;
                let rows = SettingsBytecode::read_file(&day.root.join(store))?.instances;
                let keeps = (rows.iter()).any(|row| row.name == "Part" && !row.attributes.is_empty());
                if !keeps {
                    let flags = (gone, edited, moved, child, script, left);
                    wrong.push(format!(
                        "(gone, edited, moved, child, script, left) {flags:?} {pull}: {answer}"
                    ));
                }
                for side in [ConflictSide::Editor, ConflictSide::Studio] {
                    day.start_deciding(side)?;
                    let flags = (gone, edited, moved, child, script, left);
                    let ends = day.run("lon").and_then(|_| day.run("lon"));
                    if let Err(error) = ends {
                        wrong.push(format!("{flags:?} {pull} deciding {side:?}: {error:#}"));
                    }
                }
                Ok(())
            });
        }
    }
    checks.run()
}

/// Its file moves where Studio has it no more, as its place was not saved.
#[test]
fn a_moved_script_keeps_its_attributes_that_the_open_place_lacks() -> Result<()> {
    let mut checks = Cases::default();
    for flags in 0..32 {
        let [twin, away, pulls, across, other] = [1, 2, 4, 8, 16].map(|flag| flags & flag != 0);
        for last in ["ps", "lon"] {
            checks.add(move |wrong| {
                let fixture = day_fixture()?;
                let mut day = day_of(
                    &fixture,
                    &[
                        ("box", "Box", "Folder", "root"),
                        ("tool", "Tool", "ModuleScript", "box"),
                        ("last", "Last", "ModuleScript", "box"),
                    ],
                )?;
                let [_, here] = day.scopes["ReplicatedStorage"].clone();
                let [_, there] = day.scopes["ServerStorage"].clone();
                let (here, there) = (day.root.join(here), day.root.join(there));
                day.save()?;
                let text = match twin {
                    true => fs::read_to_string(here.join("Box/Tool.luau"))?,
                    false => "return 'own', 'text', 'here'\n".to_string(),
                };
                fs::write(here.join("Box/Copy.luau"), text)?;
                day.run("lon")?;
                let store =
                    SettingsBytecode::read_file(&day.root.join(&day.scopes["ReplicatedStorage"][0]))?;
                let copy = store
                    .instances
                    .iter()
                    .find(|row| row.name == "Copy")
                    .unwrap();
                day.edit_row(json!({
                    "op": "set", "service": "ReplicatedStorage", "path": copy.settings_id, "attrs": {"K": "v"},
                }))?;
                day.run("lon")?;
                if away {
                    day.reopen()?;
                }
                if pulls {
                    day.run("pl")?;
                }
                let into = if across { there } else { here.clone() };
                fs::create_dir_all(&into)?;
                fs::rename(here.join("Box/Copy.luau"), into.join("New.luau"))?;
                if other {
                    fs::rename(here.join("Box/Last.luau"), here.join("Box/Later.luau"))?;
                }
                let answer = day.run(last).unwrap_or_else(|error| format!("{error:#}"));
                let mut keeps = false;
                for [store, _] in day.scopes.values() {
                    let rows = SettingsBytecode::read_file(&day.root.join(store));
                    keeps |= rows.is_ok_and(|rows| {
                        (rows.instances.iter())
                            .any(|row| row.name == "New" && !row.attributes.is_empty())
                    });
                }
                let studio = day.studio.borrow();
                let in_studio = (studio.nodes.values())
                    .any(|node| node.name == "New" && !node.attributes.is_empty());
                if !keeps || !in_studio {
                    wrong.push(format!("(twin, away, pulls, across, other) {:?} {last} files {keeps} studio {in_studio}: {answer}", (twin, away, pulls, across, other)));
                }
                Ok(())
            });
        }
    }
    checks.run()
}

/// A store another tool wrote can hold the text of a script itself.
#[test]
fn a_script_whose_text_is_in_the_store_alone_reaches_studio_and_gets_its_file() -> Result<()> {
    for steps in [
        &["ps"][..],
        &["lon"],
        &["ps", "pl"],
        &["pl", "ps"],
        &["ps", "lon", "pl"],
    ] {
        let fixture = day_fixture()?;
        let mut day = day_of(&fixture, &[("box", "Box", "Folder", "root")])?;
        let store = day.root.join(&day.scopes["ReplicatedStorage"][0]);
        let mut document = SettingsBytecode::read_file(&store)?;
        let above = document.instances.iter().position(|row| row.name == "Box");
        let [id, name, class] = ["text1", "Text", "ModuleScript"].map(String::from);
        let mut row = SettingsBytecodeInstance::new(id, name, class, above);
        row.properties
            .insert("Source".into(), json!("return 'text'\n"));
        document.instances.push(row);
        fs::write(&store, encode_settings_bytecode(&document)?)?;
        let texts = |day: &Day| {
            let studio = day.studio.borrow();
            let named = studio.nodes.values().filter(|node| node.name == "Text");
            named.map(|node| node.source.clone()).collect::<Vec<_>>()
        };
        for step in steps {
            day.run(step)
                .with_context(|| format!("{steps:?}: {step}"))?;
        }
        assert_eq!(texts(&day), [Some("return 'text'\n".into())], "{steps:?}");
        let file = day.root.join("src/ReplicatedStorage/Box/Text.luau");
        assert_eq!(fs::read_to_string(&file)?, "return 'text'\n", "{steps:?}");
        let rows = SettingsBytecode::read_file(&store)?.instances;
        let row = rows.iter().find(|row| row.name == "Text");
        let row = row.context("The script lost its row")?;
        assert!(!crate::editor::paths::has_own_text(row), "{steps:?}");
        fs::remove_file(&file)?;
        day.run("ps")?;
        assert_eq!(texts(&day), [], "{steps:?}");
        assert!(!file.exists(), "{steps:?}");
    }
    Ok(())
}

#[test]
fn a_replacing_push_finds_the_scripts_of_a_lost_store_where_studio_moved_them() -> Result<()> {
    for renamed in ["box", "tool"] {
        for next in ["lon", "pl"] {
            let fixture = day_fixture()?;
            let mut day = day_of(
                &fixture,
                &[
                    ("box", "Box", "Folder", "root"),
                    ("level", "Level", "StringValue", "box"),
                    ("tool", "Tool", "ModuleScript", "level"),
                ],
            )?;
            let name = |day: &Day, id: &str| day.studio.borrow().nodes[id].name.clone();
            let count = day.studio.borrow().nodes.len();
            (day.studio.borrow_mut().nodes.get_mut(renamed).unwrap()).name = "Other".into();
            let file = day.root.join("src/ReplicatedStorage/Box/Level/Tool.luau");
            fs::write(&file, "return 'files'\n")?;
            let store = day.root.join(&day.scopes["ReplicatedStorage"][0]);
            let held = fs::read(&store)?;
            fs::remove_file(&store)?;
            day.run("ps --replace-studio")?;
            assert_eq!(day.studio.borrow().nodes.len(), count, "{renamed}");
            let source = day.studio.borrow().nodes["tool"].source.clone();
            assert_eq!(source.as_deref(), Some("return 'files'\n"), "{renamed}");
            fs::write(&store, held)?;
            day.run(next)?;
            assert_eq!(day.studio.borrow().nodes.len(), count, "{renamed}, {next}");
            assert_eq!(name(&day, renamed), "Other", "{next}");
            assert!(!file.exists(), "{renamed}, {next}");
            let texts = day.scripts()?;
            assert_eq!(texts.len(), 1, "{renamed}, {next}: {texts:?}");
            let text = fs::read_to_string(day.root.join(&texts[0]))?;
            assert_eq!(text, "return 'files'\n", "{renamed}, {next}");
        }
    }
    Ok(())
}

/// Two scripts of one name, the first with an instance inside: once Studio
/// takes that away, the second has the file the first had, in its other form.
#[test]
fn a_script_keeps_its_text_when_studio_takes_the_first_of_its_name_away() -> Result<()> {
    let texts = ["return 'one'\n", "return 'two'\n"];
    let mut checks = Cases::default();
    for (child, what) in [
        (true, "move"),
        (true, "rename"),
        (true, "delete"),
        (false, "move"),
    ] {
        for edited in [[false; 2], [true, false], [false, true], [true; 2]] {
            for last in ["lon", "ps", "pl"] {
                checks.add(move |_| {
                    let fixture = day_fixture()?;
                    let mut all = vec![
                        ("first", "Tool", "ModuleScript", "root"),
                        ("second", "Tool", "ModuleScript", "root"),
                        ("box", "Box", "Folder", "root"),
                    ];
                    all.extend(child.then_some(("level", "Level", "StringValue", "first")));
                    let mut day = day_of(&fixture, &all)?;
                    for (id, text) in ["first", "second"].into_iter().zip(texts) {
                        let mut studio = day.studio.borrow_mut();
                        studio.nodes.get_mut(id).unwrap().source = Some(text.into());
                    }
                    day.run("pl")?;
                    let mut kept = Vec::new();
                    for path in day.scripts()? {
                        let path = day.root.join(path);
                        let text = fs::read_to_string(&path)?;
                        if edited[usize::from(text == texts[1])] {
                            kept.push(format!("{text}-- edited\n"));
                            fs::write(path, kept.last().unwrap())?;
                        } else if text == texts[1] {
                            kept.push(text);
                        }
                    }
                    {
                        let mut studio = day.studio.borrow_mut();
                        let first = studio.nodes.get_mut("first").unwrap();
                        match what {
                            "move" => first.parent = Some("box".into()),
                            "rename" => first.name = "Other".into(),
                            _ => {
                                studio.nodes.remove("first");
                                studio.nodes.remove("level");
                            }
                        }
                    }
                    let answer = day.run(last);
                    let case =
                        format!("{what}, child {child}, edited {edited:?}, {last}: {answer:?}");
                    let files = (day.scripts()?.iter())
                        .map(|path| fs::read_to_string(day.root.join(path)))
                        .collect::<std::io::Result<Vec<_>>>()?;
                    for text in kept {
                        assert!(files.contains(&text), "{text:?} left the files, {case}");
                    }
                    let studio = day.studio.borrow();
                    for (id, text) in ["first", "second"].into_iter().zip(texts) {
                        if let Some(node) = studio.nodes.get(id) {
                            let source = node.source.as_deref().unwrap_or_default();
                            assert!(source.starts_with(text), "{id} holds {source:?}, {case}");
                        }
                    }
                    Ok(())
                });
            }
        }
    }
    checks.run()
}

/// The files moved both scripts of one name and edited them, and Studio
/// deleted them: the one that stays gets the file of the other.
#[test]
fn an_edited_script_keeps_its_text_in_the_file_of_one_that_studio_deleted() -> Result<()> {
    for gone in [&["inner", "first", "second"][..], &["first", "second"]] {
        for edited in [[true, false], [false, true], [true; 2]] {
            let fixture = day_fixture()?;
            let all = [
                ("outer", "Outer", "Folder", "root"),
                ("inner", "Inner", "Folder", "outer"),
                ("first", "Tool", "ModuleScript", "inner"),
                ("second", "Tool", "ModuleScript", "inner"),
            ];
            let mut day = day_of(&fixture, &all)?;
            let texts = ["return 'one'\n", "return 'two'\n"];
            for (id, text) in ["first", "second"].into_iter().zip(texts) {
                let mut studio = day.studio.borrow_mut();
                studio.nodes.get_mut(id).unwrap().source = Some(text.into());
            }
            day.run("pl")?;
            let folder = day.root.join("src/ReplicatedStorage");
            fs::rename(folder.join("Outer"), folder.join("New"))?;
            let mut kept = Vec::new();
            for path in day.scripts()? {
                let path = day.root.join(path);
                let text = fs::read_to_string(&path)?;
                if edited[usize::from(text == texts[1])] {
                    kept.push(format!("{text}-- edited\n"));
                    fs::write(path, kept.last().unwrap())?;
                }
            }
            for id in gone {
                day.studio.borrow_mut().nodes.remove(*id);
            }
            let answer = day.run("pl")?;
            let files = (day.scripts()?.iter())
                .map(|path| fs::read_to_string(day.root.join(path)))
                .collect::<std::io::Result<Vec<_>>>()?;
            for text in kept {
                assert!(
                    files.contains(&text),
                    "{text:?} left the files, {gone:?} edited {edited:?}: {files:?} {answer}"
                );
            }
        }
    }
    Ok(())
}

/// The files move a script to where Studio has just put a copy of it: what
/// refers into it names what stands there now, and Studio has to be told.
#[test]
fn a_reference_follows_a_script_moved_onto_the_copy_that_studio_made() -> Result<()> {
    let cases = ["lon", "ps"].into_iter().flat_map(|command| {
        [
            ("root2", false),
            ("root2", true),
            ("root", false),
            ("root", true),
        ]
        .into_iter()
        .flat_map(move |(link_in, edited)| {
            ["ReplicatedStorage", "ServerStorage/Box"].map(|to| (command, link_in, edited, to))
        })
    });
    let mut checks = Cases::default();
    for (command, link_in, edited, to) in cases {
        checks.add(move |wrong| {
            let fixture = day_fixture()?;
            let mut day = day_of(
                &fixture,
                &[
                    ("box", "Box", "Folder", "root2"),
                    ("tool", "Tool", "ModuleScript", "root2"),
                    ("part", "Part", "Folder", "tool"),
                    ("link", "Link", "ObjectValue", link_in),
                ],
            )?;
            let refer = Some("part".to_string());
            (day.studio.borrow_mut().nodes.get_mut("link").unwrap()).value = refer;
            day.run("pl")?;
            {
                let nodes = &mut day.studio.borrow_mut().nodes;
                let (mut tool, mut part) = (nodes["tool"].clone(), nodes["part"].clone());
                let above = if to == "ReplicatedStorage" {
                    "root"
                } else {
                    "box"
                };
                tool.parent = Some(above.into());
                part.parent = Some("tool copied".into());
                nodes.insert("tool copied".into(), tool);
                nodes.insert("part copied".into(), part);
            }
            let to_folder = day.root.join("src").join(to);
            fs::create_dir_all(&to_folder)?;
            fs::rename(
                day.root.join("src/ServerStorage/Tool"),
                to_folder.join("Tool"),
            )?;
            if edited {
                let service = if link_in == "root" {
                    "Replicated"
                } else {
                    "Server"
                };
                let store = day.root.join(format!("instances/{service}Storage.renium"));
                let mut document = SettingsBytecode::read_file(&store)?;
                let link = (document.instances.iter_mut()).find(|row| row.name == "Link");
                link.unwrap().attributes.insert("K1".into(), json!("a1"));
                document.write_file(&store)?;
            }
            day.run(command)?;
            let studio = day.studio.borrow();
            let link = &studio.nodes["link"];
            let target = link.value.as_ref().and_then(|id| studio.nodes.get(id));
            let leads_to = target.map(|target| names_above(&studio, target).join("/"));
            let is_sent = edited != link.attributes.is_empty();
            if leads_to != Some(format!("{to}/Tool/Part")) || !is_sent {
                let case = format!("{command}, link in {link_in}, edited {edited}, to {to}");
                wrong.push(format!("{case}: leads to {leads_to:?}, sent {is_sent}"));
            }
            Ok(())
        });
    }
    checks.run()
}

/// A script goes from the files where a copy of it stands, and what is below it
/// stays: the copy takes its instance, but nothing that has a file there yet.
#[test]
fn what_stays_below_a_script_whose_copy_takes_its_place_stays_there() -> Result<()> {
    let mut wrong = Vec::new();
    for (command, had_child) in ["lon", "ps", "pl"]
        .into_iter()
        .flat_map(|command| [(command, false), (command, true)])
    {
        let fixture = day_fixture()?;
        let mut tree = vec![
            ("kit", "Kit", "Folder", "root"),
            ("tool", "Tool", "ModuleScript", "kit"),
            ("item", "Item", "ModuleScript", "tool"),
        ];
        tree.extend(had_child.then_some(("old", "Old", "ModuleScript", "item")));
        let mut day = day_of(&fixture, &tree)?;
        let source = day.root.join("src/ReplicatedStorage");
        let files = || {
            let files = walkdir::WalkDir::new(&source).into_iter().flatten();
            let files = files.filter(|file| file.file_type().is_file());
            let files = files.map(|file| file.path().strip_prefix(&source).unwrap().to_path_buf());
            files.collect::<BTreeSet<_>>()
        };
        for file in files() {
            let copy = source.join("Other").join(&file);
            fs::create_dir_all(copy.parent().unwrap())?;
            fs::copy(source.join(&file), copy)?;
        }
        let mut child = day.studio.borrow().nodes["item"].clone();
        (child.name, child.parent) = ("Child".into(), Some("item".into()));
        (day.studio.borrow_mut().nodes).insert("child".into(), child);
        day.run("pl")?;
        fs::remove_file(source.join("Kit/Tool/init.luau"))?;
        let before = files();
        let of_file = |file: &PathBuf| {
            let name = file.with_extension("").to_string_lossy().replace('\\', "/");
            (name.strip_suffix("/init")).map_or(name.clone(), str::to_string)
        };
        let places = before.iter().map(of_file).collect::<BTreeSet<_>>();
        let answer = day.run(command)?;
        // A pull takes no new file in, so a script it is in can look childless.
        if command == "pl" {
            if files().iter().map(of_file).collect::<BTreeSet<_>>() != places {
                wrong.push(format!("{command}, {had_child}: {:?} {answer}", files()));
            }
            day.run("ps")?;
        }
        if files() != before {
            wrong.push(format!("{command}, {had_child}: {:?} {answer}", files()));
        }
        let studio = day.studio.borrow();
        let scripts = studio.nodes.values().filter(|node| node.source.is_some());
        let held = scripts.map(|node| names_above(&studio, node)[1..].join("/"));
        let held = held.collect::<BTreeSet<_>>();
        if held != places {
            wrong.push(format!("{command}, {had_child}: Studio has {held:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}

/// Studio's file was saved before the decision, so it still holds what that took
/// back. The decision stands: nothing of it comes back, goes, or is asked again.
#[test]
fn a_decision_for_the_files_stands_when_studio_opens_an_older_save() -> Result<()> {
    let last = [
        &["lon"][..],
        &["ps", "lon"],
        &["pl", "ps"],
        &["pl ReplicatedStorage", "ps", "lon"],
    ];
    let cases = last.map(|commands| [(false, commands), (true, commands)]);
    let mut checks = Cases::default();
    for (moved, commands) in cases.into_iter().flatten() {
        checks.add(move |_| {
            let fixture = day_fixture()?;
            let mut day = day_of(
                &fixture,
                &[
                    ("box", "Box", "Folder", "root"),
                    ("code", "Code", "ModuleScript", "root"),
                    ("out", "Out", "Folder", "root"),
                    ("mid", "Mid", "StringValue", "out"),
                    ("deep", "Deep", "ModuleScript", "mid"),
                ],
            )?;
            let source = day.root.join("src/ReplicatedStorage");
            fs::remove_file(source.join("Code.luau"))?;
            fs::write(source.join("Out/Mid/Deep.luau"), "return 'own'\n")?;
            {
                let mut studio = day.studio.borrow_mut();
                studio.nodes.get_mut("code").unwrap().parent = Some("box".into());
                for id in ["out", "mid", "deep"] {
                    studio.nodes.remove(id);
                }
            }
            day.save()?;
            day.start_deciding(ConflictSide::Editor)?;
            let decided = day.stand()?;
            assert_eq!(decided[0], decided[1]);
            assert!(!decided[1].iter().any(|place| place.ends_with("Code")));
            assert!(decided[1].contains("ReplicatedStorage/Out/Mid/Deep"));
            if moved {
                day.move_row("box", ["ReplicatedStorage", "ServerStorage"], "root2")?;
            }
            day.reopen()?;
            for command in commands {
                let answer = day.run(command)?;
                assert!(
                    !answer.contains("onflict"),
                    "{moved} {commands:?}: {answer}"
                );
            }
            let there = (decided[0].iter())
                .map(|place| match moved {
                    true => place.replace("ReplicatedStorage/Box", "ServerStorage/Box"),
                    false => place.clone(),
                })
                .collect::<BTreeSet<_>>();
            assert_eq!(day.stand()?, [there.clone(), there], "{moved} {commands:?}");
            Ok(())
        });
    }
    checks.run()
}

/// The pull tells of the conflict by the file in the folder's old name, and it
/// writes the one in the new name. Where the files moved the script to another
/// service it tells of it there, and Studio has it where it was.
#[test]
fn a_contested_script_in_a_folder_studio_renamed_stays_so_when_an_older_save_opens() -> Result<()> {
    for (moved, command) in [
        (false, "ps"),
        (false, "ps src/ReplicatedStorage/Three/Tool.luau"),
        (true, "ps"),
        (true, "lon"),
    ] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("two", "Two", "Folder", "root"),
                ("tool", "Tool", "ModuleScript", "two"),
                ("side", "Side", "ModuleScript", "two"),
                ("hall", "Hall", "Folder", "root2"),
            ],
        )?;
        day.pull(&[])?;
        let source = |day: &Day<'_>, id: &str, text: &str| {
            let mut studio = day.studio.borrow_mut();
            studio.nodes.get_mut(id).unwrap().source = Some(text.into());
        };
        source(&day, "tool", "return 'Studio'\n");
        let src = day.root.join("src");
        let old = src.join("ReplicatedStorage/Two/Tool.luau");
        let now = src.join("ReplicatedStorage/Three/Tool.luau");
        (day.studio.borrow_mut().nodes.get_mut("two").unwrap()).name = "Three".into();
        day.save()?;
        source(&day, "side", "return 'later'\n");
        fs::write(&old, "return 'files'\n")?;
        day.run("pl")?;
        assert_eq!(fs::read_to_string(&now)?, "return 'files'\n", "{command}");
        if moved {
            day.move_row("tool", ["ReplicatedStorage", "ServerStorage"], "root2")?;
            day.run("pl")?;
            (day.studio.borrow_mut().nodes.get_mut("side").unwrap()).name = "Other".into();
            day.run("pl")?;
        }
        day.reopen()?;
        let said = day.run(command);
        let studio = day.studio.borrow().nodes["tool"].source.clone();
        assert_eq!(
            studio.as_deref(),
            Some("return 'Studio'\n"),
            "{command} moved {moved}: {said:?}"
        );
    }
    Ok(())
}

/// The conflict is told of in the service the files moved the instance to, and
/// the place file has it in the other one.
#[test]
fn a_contested_attribute_of_what_the_files_moved_stays_so_when_an_older_save_opens() -> Result<()> {
    for command in ["ps", "lon"] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("box", "Box", "Folder", "root"),
                ("side", "Side", "Folder", "root"),
                ("hall", "Hall", "Folder", "root2"),
            ],
        )?;
        day.pull(&[])?;
        let set = |day: &Day<'_>, value: &str| {
            let mut studio = day.studio.borrow_mut();
            let attributes = &mut studio.nodes.get_mut("box").unwrap().attributes;
            attributes.insert("Kind".into(), value.into());
        };
        set(&day, "Studio");
        day.save()?;
        let rename = |day: &Day<'_>, name: &str| {
            let mut studio = day.studio.borrow_mut();
            studio.nodes.get_mut("side").unwrap().name = name.into();
        };
        rename(&day, "Later");
        day.edit_row(json!({
            "op": "set", "service": "ReplicatedStorage", "path": "box",
            "attrs": {"Kind": "files"},
        }))?;
        let answer = day.run("pl")?;
        assert!(answer.contains("\"conflictCount\":1"), "{answer}");
        day.move_row("box", ["ReplicatedStorage", "ServerStorage"], "root2")?;
        day.run("pl")?;
        rename(&day, "Latest");
        let answer = day.run("pl")?;
        assert!(answer.contains("\"conflictCount\":1"), "{answer}");
        day.reopen()?;
        let said = day.run(command);
        let kind = day.studio.borrow().nodes["box"].attributes["Kind"].clone();
        assert_eq!(kind, "Studio", "{command}: {said:?}");
    }
    Ok(())
}

/// A pull beside a change of Studio keeps a script that is new where the files
/// had another one before, and a push makes it beside that one.
#[test]
fn a_new_script_where_a_renamed_one_was_stays_in_the_files() -> Result<()> {
    for leaf in [true, false] {
        let fixture = day_fixture()?;
        let nodes = [
            ("shop", "Shop", "ModuleScript", "root"),
            ("part", "Part", "ModuleScript", "root"),
            ("tool", "Tool", "ModuleScript", "shop"),
        ];
        let mut day = day_of(&fixture, &nodes[..if leaf { 2 } else { 3 }])?;
        day.pull(&[])?;
        let src = day.root.join("src/ReplicatedStorage");
        let (from, to, file) = match leaf {
            true => ("Shop.luau", "Store.luau", "Shop.luau"),
            false => ("Shop", "Store", "Shop/init.luau"),
        };
        fs::rename(src.join(from), src.join(to))?;
        day.run("pl")?;
        let new = "return 'new'\n";
        fs::create_dir_all(src.join(file).parent().unwrap())?;
        fs::write(src.join(file), new)?;
        let edited = "return 'Studio'\n";
        (day.studio.borrow_mut().nodes.get_mut("part").unwrap()).source = Some(edited.into());
        let answer = day.run("pl")?;
        assert_eq!(
            fs::read_to_string(src.join("Part.luau"))?,
            edited,
            "{answer}"
        );
        let kept = fs::read_to_string(src.join(file));
        assert_eq!(kept.ok().as_deref(), Some(new), "{leaf}: {answer}");
        day.run("ps")?;
        let studio = day.studio.borrow();
        assert_eq!(studio.nodes["shop"].name, "Store");
        let made = (studio.nodes.values()).filter(|node| node.source.as_deref() == Some(new));
        let made = made.map(|node| node.name.as_str()).collect::<Vec<_>>();
        assert_eq!(made, ["Shop"], "{leaf}");
    }
    Ok(())
}

/// A pull of one service cannot say whether Studio moved to another what it no
/// longer has there. What the files had removed too did not move.
#[test]
fn what_both_sides_removed_stays_so_when_studio_opens_an_older_save() -> Result<()> {
    for (row, command) in [(false, "lon"), (false, "ps"), (true, "lon"), (true, "ps")] {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("box", "Box", "Folder", "root"),
                ("code", "Code", "ModuleScript", "box"),
                ("rest", "Rest", "ModuleScript", "root"),
            ],
        )?;
        day.save()?;
        match row {
            true => day.edit_row(
                json!({"op": "remove", "service": "ReplicatedStorage", "path": "code"}),
            )?,
            false => fs::remove_file(day.root.join("src/ReplicatedStorage/Box/Code.luau"))?,
        }
        day.studio.borrow_mut().nodes.remove("code");
        day.run("pl ReplicatedStorage")?;
        day.reopen()?;
        day.run(command)?;
        let left = ["Box", "Rest"].map(|name| format!("ReplicatedStorage/{name}"));
        let left = BTreeSet::from(left);
        assert_eq!(day.stand()?, [left.clone(), left], "{row} {command}");
    }
    Ok(())
}

/// Studio moved the script that the files removed into a folder that they moved
/// to another service. A pull leaves that to be decided, and so do those after.
#[test]
fn a_pull_leaves_a_removed_script_that_studio_moved_to_be_decided() -> Result<()> {
    let fixture = day_fixture()?;
    let mut day = day_of(
        &fixture,
        &[
            ("box", "Box", "Folder", "root"),
            ("code", "Code", "ModuleScript", "root"),
            ("rest", "Rest", "ModuleScript", "root"),
        ],
    )?;
    fs::remove_file(day.root.join("src/ReplicatedStorage/Code.luau"))?;
    let into = Some("box".into());
    (day.studio.borrow_mut().nodes.get_mut("code").unwrap()).parent = into;
    day.move_row("box", ["ReplicatedStorage", "ServerStorage"], "root2")?;
    for command in ["pl ReplicatedStorage", "pl", "ps"] {
        let answer = day.run(command)?;
        assert!(answer.contains("onflict"), "{command}: {answer}");
        let [files, studio] = day.stand()?;
        assert!(!files.iter().any(|place| place.ends_with("Code")));
        assert!(studio.contains("ReplicatedStorage/Box/Code"));
    }
    day.start_deciding(ConflictSide::Editor)?;
    let left = ["ReplicatedStorage/Rest", "ServerStorage/Box"].map(String::from);
    let left = BTreeSet::from(left);
    assert_eq!(day.stand()?, [left.clone(), left]);
    Ok(())
}

/// The files took a folder out of the one it stood in, and Studio put it
/// elsewhere and that one below it.
#[test]
fn a_pull_leaves_a_folder_to_be_decided_that_came_above_the_one_it_was_in() -> Result<()> {
    let fixture = day_fixture()?;
    let mut day = day_of(
        &fixture,
        &[
            ("box", "Box", "Folder", "root"),
            ("outer", "Outer", "Folder", "box"),
            ("inner", "Inner", "Folder", "outer"),
            ("rest", "Rest", "Folder", "root"),
        ],
    )?;
    day.edit_row(json!({
        "op": "move", "service": "ReplicatedStorage", "path": "inner", "parent": "box",
    }))?;
    {
        let mut studio = day.studio.borrow_mut();
        studio.nodes.get_mut("inner").unwrap().parent = Some("rest".into());
        studio.nodes.get_mut("outer").unwrap().parent = Some("inner".into());
    }
    for _ in 0..2 {
        let answer = day.run("pl")?;
        assert!(answer.contains("onflict"), "{answer}");
        assert!(day.stand()?[0].contains("ReplicatedStorage/Box/Inner/Outer"));
    }
    day.start_deciding(ConflictSide::Editor)?;
    let left = ["Box", "Box/Inner", "Box/Inner/Outer", "Rest"];
    let left = BTreeSet::from(left.map(|name| format!("ReplicatedStorage/{name}")));
    assert_eq!(day.stand()?, [left.clone(), left]);
    Ok(())
}

/// Studio moved a script into a folder that had none, and the files removed its
/// file. A pull that merges leaves the folder without it in the files, which
/// does not say that they removed the folder too.
#[test]
fn a_pull_beside_a_conflict_keeps_the_folder_of_a_removed_script() -> Result<()> {
    let fixture = day_fixture()?;
    let mut day = day_of(
        &fixture,
        &[
            ("box", "Box", "Folder", "root"),
            ("code", "Code", "ModuleScript", "root"),
            ("rest", "Rest", "ModuleScript", "root"),
        ],
    )?;
    let source = day.root.join("src/ReplicatedStorage");
    fs::remove_file(source.join("Code.luau"))?;
    fs::write(source.join("Rest.luau"), "return 'files'\n")?;
    {
        let mut studio = day.studio.borrow_mut();
        studio.nodes.get_mut("code").unwrap().parent = Some("box".into());
        studio.nodes.get_mut("rest").unwrap().source = Some("return 'studio'\n".into());
    }
    assert!(day.run("pl ReplicatedStorage")?.contains("onflict"));
    assert!(!source.join("Box/Code.luau").exists());
    day.start_deciding(ConflictSide::Editor)?;
    let left = ["Box", "Rest"].map(|name| format!("ReplicatedStorage/{name}"));
    let left = BTreeSet::from(left);
    assert_eq!(day.stand()?, [left.clone(), left]);
    Ok(())
}

/// Whatever a pull has to do beside it, a script that the files removed and
/// that Studio moved stays removed, or is asked about. It comes back alone with
/// the store that had it, where the files lost that too.
#[test]
fn a_removed_script_that_studio_moved_stays_away_whatever_else_a_pull_does() -> Result<()> {
    let own = "ReplicatedStorage";
    let mut cases = Vec::new();
    for beside in ["nothing", "lost", "lost and a form", "both edited"] {
        for service in [own, "ServerStorage"] {
            for (to, folder) in [(own, "box"), ("ServerStorage", "shelf")] {
                for side in [ConflictSide::Editor, ConflictSide::Studio] {
                    cases.push((beside, service, (to, folder), side));
                }
            }
        }
    }
    let mut wrong = Vec::new();
    for (beside, service, (to, folder), side) in cases {
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("box", "Box", "Folder", "root"),
                ("code", "Code", "ModuleScript", "root"),
                ("first", "First", "Folder", "root"),
                ("next", "Next", "Folder", "root"),
                ("gear", "Gear", "ModuleScript", "root"),
                ("shelf", "Shelf", "Folder", "root2"),
                ("one", "One", "Folder", "root2"),
                ("two", "Two", "Folder", "root2"),
                ("tool", "Tool", "ModuleScript", "root2"),
            ],
        )?;
        let source = day.root.join("src");
        fs::remove_file(source.join("ReplicatedStorage/Code.luau"))?;
        let [into, one, two, tool] = if service == own {
            ["box", "first", "next", "Gear"]
        } else {
            ["shelf", "one", "two", "Tool"]
        };
        {
            let mut studio = day.studio.borrow_mut();
            studio.nodes.get_mut("code").unwrap().parent = Some(folder.into());
            if beside == "both edited" {
                studio.nodes.get_mut(two).unwrap().name = "Three".into();
            }
        }
        if beside == "both edited" {
            day.move_row(one, [service, service], into)?;
        }
        if beside == "lost and a form" {
            let scripts = source.join(service);
            fs::create_dir_all(scripts.join(tool))?;
            fs::rename(
                scripts.join(format!("{tool}.luau")),
                scripts.join(tool).join("init.luau"),
            )?;
        }
        if beside.starts_with("lost") {
            fs::remove_file(day.root.join(&day.scopes[service][0]))?;
        }
        let case = format!("{beside} in {service}, moved to {to}, {side:?}");
        let place = match folder {
            "box" => "ReplicatedStorage/Box/Code",
            _ => "ServerStorage/Shelf/Code",
        };
        let back = beside.starts_with("lost") && service == own;
        let mut asks = false;
        for command in ["pl", "pl", "ps"] {
            let answer = day.run(command)?;
            asks = command == "ps" && answer.contains("onflict");
            if !back && source.join(format!("{place}.luau")).exists() {
                wrong.push(format!("{case}, {command}: {answer}"));
            }
        }
        if asks {
            day.start_deciding(side)?;
        }
        let [files, studio] = day.stand()?;
        let stays = back || asks && side == ConflictSide::Studio;
        if files != studio || studio.contains(place) != stays {
            wrong.push(format!("{case}, asks {asks}: {files:?} and {studio:?}"));
        }
        if asks != (!back && (to != own || beside == "both edited" && service == own)) {
            wrong.push(format!("{case}: asks {asks}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    Ok(())
}

/// What the files removed in a service and Studio moved into another one stays
/// away too where a pull read the first one alone.
#[test]
fn what_studio_moved_out_of_the_only_service_a_pull_read_stays_removed() -> Result<()> {
    let mut wrong = Vec::new();
    let pulls = [
        &["pl ReplicatedStorage", "pl"][..],
        &["pl ReplicatedStorage", "pl ReplicatedStorage", "pl"],
        &["pl ReplicatedStorage"],
    ];
    for (what, moved) in [
        ("script", true),
        ("row", true),
        ("script", false),
        ("row", false),
    ] {
        for pulls in pulls {
            for side in [ConflictSide::Editor, ConflictSide::Studio] {
                let case = format!("{what}, moved {moved}, {pulls:?}, {side:?}");
                let fixture = day_fixture()?;
                let mut day = day_of(
                    &fixture,
                    &[
                        ("box", "Box", "Folder", "root"),
                        ("code", "Code", "ModuleScript", "root"),
                        ("lamp", "Lamp", "Folder", "root"),
                        ("rest", "Rest", "Folder", "root"),
                        ("shelf", "Shelf", "Folder", "root2"),
                    ],
                )?;
                let (id, name) = if what == "script" {
                    fs::remove_file(day.root.join("src/ReplicatedStorage/Code.luau"))?;
                    ("code", "Code")
                } else {
                    day.edit_row(json!({
                        "op": "remove", "service": "ReplicatedStorage", "path": "lamp",
                    }))?;
                    ("lamp", "Lamp")
                };
                let place = format!("ServerStorage/Shelf/{name}");
                {
                    let nodes = &mut day.studio.borrow_mut().nodes;
                    if moved {
                        nodes.get_mut(id).unwrap().parent = Some("shelf".into());
                    } else {
                        nodes.remove(id);
                    }
                }
                for (at, command) in pulls.iter().enumerate() {
                    let answer = day.run(command)?;
                    if day.stand()?[0].contains(&place) {
                        wrong.push(format!("{case}, {command}: {answer}"));
                    }
                    if at == 0 {
                        // What is done after it is no work of both sides.
                        let nodes = &mut day.studio.borrow_mut().nodes;
                        nodes.get_mut("rest").unwrap().name = "Later".into();
                    }
                }
                let answer = day.run("ps")?;
                let asks = answer.contains("onflict");
                if asks != moved {
                    wrong.push(format!("{case}, ps: {answer}"));
                }
                day.start_deciding(side)?;
                let [files, studio] = day.stand()?;
                let stays = moved && side == ConflictSide::Studio;
                if files != studio
                    || studio.contains(&place) != stays
                    || studio.contains(&format!("ReplicatedStorage/{name}"))
                    || !studio.contains("ReplicatedStorage/Later")
                {
                    wrong.push(format!("{case}: {files:?} and {studio:?}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    Ok(())
}

/// The files removed a script that Studio moved. No file says so at either
/// place, and still a pull does not bring it back.
#[test]
fn a_pull_does_not_bring_back_a_removed_script_that_studio_moved() -> Result<()> {
    for (change, command) in [
        ("move", "pl"),
        ("move", "pl ReplicatedStorage"),
        ("rename", "pl"),
        ("move and edit", "pl"),
    ] {
        let edited = change == "move and edit";
        let there = if change == "rename" {
            "Kit"
        } else {
            "Box/Code"
        };
        let fixture = day_fixture()?;
        let mut day = day_of(
            &fixture,
            &[
                ("box", "Box", "Folder", "root"),
                ("code", "Code", "ModuleScript", "root"),
            ],
        )?;
        let source = day.root.join("src/ReplicatedStorage");
        fs::remove_file(source.join("Code.luau"))?;
        {
            let mut studio = day.studio.borrow_mut();
            let code = studio.nodes.get_mut("code").unwrap();
            match change {
                "rename" => code.name = "Kit".into(),
                _ => code.parent = Some("box".into()),
            }
            if edited {
                code.source = Some("return 'studio'\n".into());
            }
        }
        for command in [command, command, "ps"] {
            let answer = day.run(command)?;
            assert_eq!(answer.contains("onflict"), edited, "{command}: {answer}");
            assert!(
                !source.join(format!("{there}.luau")).exists(),
                "{command}: {answer}"
            );
        }
        let [_, studio] = day.stand()?;
        assert!(studio.contains("ReplicatedStorage/Box"));
        assert_eq!(
            studio.contains(&format!("ReplicatedStorage/{there}")),
            edited
        );
    }
    Ok(())
}

/// A store is away, so its scripts stand as files without a folder, when the
/// place opens again as it was before Studio took what the files have since.
#[test]
fn a_script_keeps_one_file_when_its_store_and_an_older_save_come_back() -> Result<()> {
    let fixture = day_fixture()?;
    let mut day = day_of(
        &fixture,
        &[
            ("one", "One", "ModuleScript", "root"),
            ("value", "Value", "StringValue", "one"),
            ("six", "Six", "ModuleScript", "root"),
        ],
    )?;
    day.run("ps")?;
    day.save()?;
    let folder = day.root.join("src/ReplicatedStorage");
    let edited = "return 'one'\n-- edited\n";
    fs::write(folder.join("One/init.luau"), edited)?;
    day.run_next("ps")?;
    let mut studio = day.studio.borrow_mut();
    let mut low = studio.nodes["value"].clone();
    low.parent = Some("six".into());
    studio.nodes.insert("low".into(), low);
    drop(studio);
    day.run_next("lon")?;
    fs::remove_file(day.root.join("instances/ReplicatedStorage.renium"))?;
    for name in ["One", "Six"] {
        let plain = folder.join(format!("{name}.luau"));
        fs::rename(folder.join(name).join("init.luau"), plain)?;
        fs::remove_dir(folder.join(name))?;
    }
    day.reopen()?;
    let answer = day.run_next("pl")?;
    let kept = r#""keptFiles":["src/ReplicatedStorage/One/init.luau"]"#;
    assert!(answer.contains(kept), "{answer}");
    let files = day.scripts()?;
    let expected =
        ["One/init.luau", "Six.luau"].map(|file| Path::new("src/ReplicatedStorage").join(file));
    assert_eq!(files, expected, "{answer}");
    assert_eq!(day.run("lon")?, "");
    assert_eq!(
        day.studio.borrow().nodes["one"].source.as_deref(),
        Some(edited)
    );
    Ok(())
}

#[test]
fn a_script_renamed_by_hand_as_studio_did_keeps_its_edit_without_its_store() -> Result<()> {
    for (child, commands) in [(false, &["pl", "lon", "ps"][..]), (true, &["lon"])] {
        for command in commands {
            let fixture = day_fixture()?;
            let rows = [
                ("tool", "Tool", "ModuleScript", "root"),
                ("other", "Other", "ModuleScript", "root"),
            ];
            let mut day = day_of(&fixture, &rows)?;
            let mut studio = day.studio.borrow_mut();
            studio.nodes.get_mut("tool").unwrap().name = "Named".into();
            if child {
                let mut inside = studio.nodes["other"].clone();
                (inside.class, inside.source) = ("Folder".into(), None);
                inside.parent = Some("tool".into());
                studio.nodes.insert("inside".into(), inside);
            }
            drop(studio);
            let folder = day.root.join("src/ReplicatedStorage");
            let edited = "return 'edited'\n";
            fs::remove_file(folder.join("Tool.luau"))?;
            fs::write(folder.join("Named.luau"), edited)?;
            fs::remove_file(day.root.join("instances/ReplicatedStorage.renium"))?;
            let answer = day.run(command)?;
            let what = format!("child {child}, {command}: {answer}");
            let name = ["Named.luau", "Named/init.luau"][usize::from(child)];
            let files =
                [name, "Other.luau"].map(|name| Path::new("src/ReplicatedStorage").join(name));
            assert_eq!(day.scripts()?, files, "{what}");
            let text = fs::read_to_string(folder.join(name))?;
            assert_eq!(text, edited, "{what}");
        }
    }
    Ok(())
}

/// A push leaves a value of Studio alone, a sync takes it into the files, and
/// Git puts the files back to before.
#[test]
fn what_a_push_left_alone_goes_once_the_files_had_it_and_lost_it_again() -> Result<()> {
    for steps in [
        &["ps", "lon"][..],
        &["ps", "lon", "ps"],
        &["ps", "away", "pl ReplicatedStorage"],
    ] {
        for last in ["ps", "lon", "pl"] {
            let fixture = day_fixture()?;
            let mut day = day_of(&fixture, &[("four", "Four", "Folder", "root")])?;
            day.run("ps")?;
            let store = day.root.join("instances/ReplicatedStorage.renium");
            let before = fs::read(&store)?;
            let mut studio = day.studio.borrow_mut();
            let four = studio.nodes.get_mut("four").unwrap();
            four.attributes.insert("Kept".into(), "new".into());
            drop(studio);
            for step in steps {
                match *step {
                    "away" => fs::remove_file(&store)?,
                    step => drop(day.run_next(step)?),
                }
            }
            assert_ne!(fs::read(&store)?, before, "{steps:?}");
            fs::write(&store, &before)?;
            let answer = day.run_next(last)?;
            let there = day.studio.borrow().nodes["four"].attributes.len();
            assert_eq!(
                there,
                usize::from(last == "pl"),
                "{steps:?} {last}: {answer}"
            );
            assert_eq!(fs::read(&store)?, before, "{steps:?} {last}: {answer}");
        }
    }
    Ok(())
}

/// One side took a script to another service, the other removed what it was
/// put under: the script goes back to where it was, or stays with its parent.
#[test]
fn a_script_put_under_what_the_other_side_removed_goes_back_where_it_was() -> Result<()> {
    let stands = |places: [&str; 3]| {
        let places = places.into_iter().filter(|place| !place.is_empty());
        places.map(str::to_string).collect::<BTreeSet<_>>()
    };
    let decided = |day: &mut Day<'_>, by_studio: bool, side: ConflictSide| -> Result<_> {
        day.arm();
        let setup = day.start(writing_pair())?;
        let [conflict] = &setup.conflicts[..] else {
            bail!("{:?}", setup.conflicts);
        };
        let (from, to) = ("ServerStorage/Four", "ReplicatedStorage/Five");
        let back = format!("puts it back under {from}");
        let keeps = format!("keeps it, bringing {to} back if removed");
        let ([who, other], [studio, editor]) = match by_studio {
            true => (["Studio", "the files"], [&keeps, &back]),
            false => (["the files", "Studio"], [&back, &keeps]),
        };
        assert_eq!(
            conflict.detail,
            format!(
                "{to}/Six: {who} put it under a parent {other} removed; \
                 deciding studio {studio}; deciding editor {editor}"
            )
        );
        day.start_deciding(side)?;
        Ok(match (side == ConflictSide::Studio) == by_studio {
            true => stands([from, to, "ReplicatedStorage/Five/Six"]),
            false => stands([from, "ServerStorage/Four/Six", ""]),
        })
    };
    let decided = &decided;
    let mut checks = Cases::default();
    for side in [ConflictSide::Editor, ConflictSide::Studio] {
        for command in ["ps -s ServerStorage", "ps"] {
            checks.add(move |_| {
                let fixture = day_fixture()?;
                let mut day = day_of(
                    &fixture,
                    &[
                        ("four", "Four", "Folder", "root"),
                        ("six", "Six", "ModuleScript", "four"),
                        ("five", "Five", "ModuleScript", "root"),
                    ],
                )?;
                day.move_row("four", ["ReplicatedStorage", "ServerStorage"], "root2")?;
                let mut studio = day.studio.borrow_mut();
                studio.nodes.get_mut("six").unwrap().parent = Some("five".into());
                drop(studio);
                day.run(command)?;
                fs::remove_file(day.root.join("src/ReplicatedStorage/Five.luau"))?;
                let expected = decided(&mut day, true, side)?;
                assert_eq!(
                    day.stand()?,
                    [expected.clone(), expected],
                    "{command} {side:?}"
                );
                Ok(())
            });
        }
        for emptied in [false, true] {
            checks.add(move |_| {
                let fixture = day_fixture()?;
                let mut day = day_of(
                    &fixture,
                    &[
                        ("four", "Four", "Folder", "root2"),
                        ("six", "Six", "ModuleScript", "four"),
                        ("five", "Five", "Folder", "root"),
                    ],
                )?;
                day.move_row("six", ["ServerStorage", "ReplicatedStorage"], "five")?;
                if emptied {
                    day.edit_row(
                        json!({"op": "remove", "service": "ServerStorage", "path": "four"}),
                    )?;
                }
                day.studio.borrow_mut().nodes.remove("five");
                let mut expected = decided(&mut day, false, side)?;
                if emptied && side == ConflictSide::Editor {
                    expected.remove("ServerStorage/Four");
                }
                let expected = [expected.clone(), expected];
                assert_eq!(day.stand()?, expected, "{side:?} {emptied}");
                Ok(())
            });
        }
    }
    checks.run()
}

#[test]
fn seeded_days_of_edits_and_commands_lose_nothing_without_a_word() {
    const FAILED: [u64; 65] = [
        540, 3400000310, 1930000392, 7400065, 1680000131, 1670000006, 1650000302, 95, 154, 186,
        247, 318, 524, 587, 894, 1136, 1429, 1983, 2068, 2841, 30249, 32023, 5000292, 6000119,
        6000228, 6000538, 6001484, 6001503, 996000210, 997100899, 1000000704, 1001000270,
        1001000539, 1002000305, 1002000701, 1003002896, 1006005260, 6000108, 6000324, 6000364,
        6000443, 6000589, 7200486, 7400162, 7400167, 7400332, 7800196, 7900406, 7900548, 8100485,
        1006014513, 1203000072, 8310189, 8310333, 8310887, 8311958, 7310117, 7600209, 8311217,
        8313425, 1540000549, 1800120330, 1800110002, 2400000732, 2500000124,
    ];
    run_seeds_and(60, &FAILED, |seed, log| {
        run_day(seed, [false; 4], log).map_err(|error| told(&error))
    });
    // A few chosen days need not come by all four.
    let chosen = ["RENIUM_SIM_SEED", "RENIUM_SIM_SEEDS"].map(std::env::var_os);
    let counts = WITHOUT_A_CAPTURE.each_ref();
    let counts = counts.map(|count| count.load(std::sync::atomic::Ordering::Relaxed));
    let all = counts.iter().all(|count| *count > 0);
    assert!(all || chosen.iter().any(Option::is_some), "{counts:?}");
}

#[test]
fn seeded_days_that_began_with_unsaved_work_lose_nothing_without_a_word() {
    run_seeds_and(
        6,
        &[
            2600002500, 2600002307, 1650000228, 1640000333, 1640000417, 1610000020, 1610000117, 9,
            11, 202, 455, 588, 813, 1017, 5000084, 5000089, 5000485, 6000107, 6000285, 6000464,
            6000589, 6000594, 6000769, 6000891, 6000900, 6000934, 6001033, 6001276, 6001414,
            6001976, 1054000134, 997100011, 998000001, 999000325, 999000677, 999000819, 1000001130,
            1002000999, 1002001047, 1003001062, 1003001801, 1003002068, 1003002188, 1003002538,
            1003002719, 1003002802, 1006000935, 1006003489, 1006005375, 1006006869, 6000094,
            6000321, 6000384, 6000408, 6000581, 6000912, 7100113, 7200064, 7200509, 7200587,
            7300117, 7300303, 7500062, 7900198, 8000053, 8000261, 8000347, 8100589, 8200529,
            1006014453, 8311181, 8311968, 8312343, 1800040172, 1800090328, 2300000001, 2500000037,
        ],
        |seed, log| run_day(seed, [true, false, false, false], log).map_err(|error| told(&error)),
    );
}

#[test]
fn seeded_days_with_stores_of_an_older_renium_lose_nothing_without_a_word() {
    const FAILED: [u64; 14] = [
        540, 1670000006, 1590000551, 1054000134, 1054000268, 1054000480, 1054000936, 1054000938,
        1054000976, 1054000995, 1054001033, 8800000509, 1800120112, 2300000576,
    ];
    run_seeds_and(6, &FAILED, |seed, log| {
        run_day(seed, [false, true, false, false], log).map_err(|error| told(&error))
    });
}

/// Copies have the text of what they were made from, and its name in another
/// place, so nothing but where they stand tells them apart.
#[test]
fn seeded_days_with_copies_leave_all_work_where_it_was_done() {
    const FAILED: [u64; 42] = [
        3200000433, 1800110367, 2810000051, 2800001139, 2800000813, 2800000556, 2700000568,
        2600002368, 2600000528, 1910000418, 1900000536, 1680000480, 1670000253, 1660000451,
        1660000052, 1660000181, 1660000207, 1660000426, 1650000294, 1630000179, 1620000059,
        1620000062, 1610000203, 8600000457, 8600002152, 1540000567, 1540000163, 1550000351,
        1560000067, 1560000534, 1560000671, 1550001706, 1800070056, 1800090007, 1800130321,
        1800150323, 1800150431, 1800140155, 1800160291, 1800170430, 1800170398, 2500000386,
    ];
    run_seeds_and(12, &FAILED, |seed, log| {
        run_day(seed, [false, false, true, false], log).map_err(|error| told(&error))
    });
}

/// A branch has other files, and other rows in the stores, all at once.
#[test]
fn seeded_days_with_other_branches_leave_the_work_of_both_sides() {
    const FAILED: [u64; 50] = [
        1137, 3400000428, 3100001318, 1800160134, 1800120159, 2600000757, 2600001010, 1910000050,
        1910000131, 1690000017, 1680000304, 1680000104, 1670000153, 1640000007, 1630000314,
        1610000621, 1610000213, 1542000210, 1570000274, 1580000279, 1610000307, 1610000338,
        1610000437, 1610000521, 8700000556, 8700001562, 8700002282, 8700003568, 8700003634,
        8700004094, 8700004153, 8900000087, 8900000282, 8900000303, 8900000786, 8900000914,
        1800050096, 1800030355, 1800080137, 1800060212, 1800100201, 1800130016, 2900000427,
        3100000350, 3100000860, 366, 3200000294, 3200000500, 3200000850, 3300000329,
    ];
    run_seeds_and(12, &FAILED, |seed, log| {
        run_day(seed, [false, false, false, true], log).map_err(|error| told(&error))
    });
}

/// Its new path is none that nobody sent: the last sync knows it elsewhere.
#[test]
fn a_script_leaves_a_folder_that_the_files_renamed_once_studio_removed_it() -> Result<()> {
    let fixture = day_fixture()?;
    let below = [
        ("box", "Box", "Folder", "root"),
        ("old", "Old", "ModuleScript", "box"),
        ("inner", "Inner", "Folder", "old"),
        ("kid", "Kid", "ModuleScript", "inner"),
        ("stays", "Stays", "ModuleScript", "box"),
    ];
    let mut day = day_of(&fixture, &below)?;
    let here = day.root.join("src/ReplicatedStorage");
    fs::rename(here.join("Box"), here.join("Crate"))?;
    (day.studio.borrow_mut().nodes).retain(|id, _| !["old", "inner", "kid"].contains(&&**id));
    let pulled = day.run_next("pl")?;
    assert!(!pulled.contains("conflicts"), "{pulled}");
    let scripts = [PathBuf::from("src/ReplicatedStorage/Crate/Stays.luau")];
    assert_eq!(day.scripts()?, scripts, "{pulled}");
    let [files, _] = day.stand()?;
    let left = ["ReplicatedStorage/Crate", "ReplicatedStorage/Crate/Stays"];
    assert_eq!(files, left.map(String::from).into(), "{pulled}");
    Ok(())
}

/// The last sync had another one there, or had it in a store that Git took back.
#[test]
fn a_script_that_stood_there_merges_under_a_new_id_and_leaves_without_one() -> Result<()> {
    let fixture = day_fixture()?;
    let mut day = day_of(&fixture, &[("other", "Other", "Folder", "root")])?;
    let store = day.root.join("instances/ReplicatedStorage.renium");
    let before = fs::read(&store)?;
    let text = (0..12).map(|n| format!("local a{n} = {n}\n"));
    let text = text.collect::<String>();
    let script = |source: &str| Node {
        name: "Old".into(),
        class: "ModuleScript".into(),
        parent: Some("root".into()),
        source: Some(source.into()),
        value: None,
        attributes: BTreeMap::new(),
    };
    (day.studio.borrow_mut().nodes).insert("old".into(), script(&text));
    day.run("pl")?;
    let file = day.root.join("src/ReplicatedStorage/Old.luau");
    day.edit_row(json!({"op": "remove", "service": "ReplicatedStorage", "path": "old"}))?;
    day.edit_row(json!({
        "op": "upsert", "parent": "ReplicatedStorage", "name": "Old", "class": "ModuleScript",
    }))?;
    fs::write(&file, text.replace("a0 = 0", "a0 = 'files'"))?;
    let edited = text.replace("a11 = 11", "a11 = 'studio'");
    (day.studio.borrow_mut().nodes).insert("old".into(), script(&edited));
    let pulled = day.run_next("pl")?;
    assert!(!pulled.contains("conflicts"), "{pulled}");
    let both = edited.replace("a0 = 0", "a0 = 'files'");
    assert_eq!(fs::read_to_string(&file)?, both, "{pulled}");
    day.run_next("ps")?;
    fs::write(&store, &before)?;
    day.studio.borrow_mut().nodes.remove("old");
    let other = day.studio.borrow_mut().nodes.get_mut("other").map(|other| {
        other.attributes.insert("K".into(), "v".into());
    });
    other.context("no folder")?;
    let pulled = day.run_next("pl")?;
    assert!(!pulled.contains("conflicts"), "{pulled}");
    assert!(!file.exists(), "{pulled}");
    Ok(())
}

/// The one that moved has a place in the store alone, the other one a file.
#[test]
fn a_script_that_studio_moves_onto_another_new_one_keeps_its_text() -> Result<()> {
    for (next, edited) in [
        ("ps", "edited"),
        ("lon", "edited"),
        ("ps", "same"),
        ("lon", "same"),
    ] {
        let fixture = day_fixture()?;
        let below = [
            ("to", "To", "Folder", "root"),
            ("from", "From", "Folder", "root"),
            ("kit", "Kit", "Folder", "from"),
            ("old", "Old", "ModuleScript", "kit"),
            ("same", "Same", "ModuleScript", "root"),
        ];
        let mut day = day_of(&fixture, &below)?;
        let source = day.root.join("src/ReplicatedStorage");
        let [from, to] = ["From/Kit", "To/Kit"].map(|kit| source.join(kit));
        fs::write(from.join("New.luau"), "return 'first'\n")?;
        // As a command that edits the store takes the script into it.
        day.edit_row(json!({
            "op": "set", "service": "ReplicatedStorage", "path": "to", "attrs": {"K": "v"},
        }))?;
        fs::create_dir_all(&to)?;
        for name in ["New.luau", "Old.luau"] {
            fs::copy(from.join(name), to.join(name))?;
        }
        fs::write(from.join("New.luau"), format!("return '{edited}'\n"))?;
        (day.studio.borrow_mut().nodes.get_mut("kit"))
            .context("no kit")?
            .parent = Some("to".into());
        // Each text, and how often that of two scripts stands there.
        let held = |day: &Day| -> Result<(BTreeSet<String>, usize)> {
            let files = day.scripts()?.into_iter();
            let texts = files.map(|file| Ok(fs::read_to_string(day.root.join(file))?));
            let texts = texts.collect::<Result<Vec<_>>>()?;
            let same = texts.iter().filter(|text| text.contains("same")).count();
            Ok((texts.into_iter().collect(), same))
        };
        let all = [edited, "first", "old", "same"].map(|text| format!("return '{text}'\n"));
        let all = (BTreeSet::from(all), 1 + usize::from(edited == "same"));
        let pulled = day.run_next("pl")?;
        assert_eq!(held(&day)?, all, "{pulled}");
        assert!(pulled.contains("From/Kit/New.luau"), "{pulled}");
        let answer = day.run_next(next).map_err(|error| format!("{error:#}"));
        assert_eq!(held(&day)?, all, "{next}: {answer:?}");
    }
    Ok(())
}

/// Studio opens without a value that refers into a service whose store is away,
/// and gives the target another name before the files have that again.
#[test]
fn a_reference_studio_lacked_outlasts_a_new_name_of_its_target() -> Result<()> {
    for next in ["pl", "ps", "lon"] {
        let fixture = day_fixture()?;
        let mut day = day_of(&fixture, &[("four", "Four", "Folder", "root2")])?;
        let mut six = day.studio.borrow().nodes["four"].clone();
        day.save()?;
        (six.name, six.class) = ("Six".into(), "ObjectValue".into());
        (six.parent, six.value) = (Some("root".into()), Some("four".into()));
        day.studio.borrow_mut().nodes.insert("six".into(), six);
        day.run("pl")?;
        day.reopen()?;
        let mut studio = day.studio.borrow_mut();
        studio.nodes.get_mut("four").unwrap().name = "Five".into();
        drop(studio);
        fs::remove_file(day.root.join("instances/ServerStorage.renium"))?;
        let answer = day.run_next("ps")?;
        assert!(
            answer.contains("Six.Value (Studio does not have it)"),
            "{answer}"
        );
        day.start_deciding(ConflictSide::Studio)?;
        let answer = day.run_next(next)?;
        let store =
            SettingsBytecode::read_file(&day.root.join("instances/ReplicatedStorage.renium"))?;
        let mut rows = store.instances.iter();
        let six = rows.find(|row| row.name == "Six").context("no value")?;
        let there = day.studio.borrow().nodes["six"].value.clone();
        assert!(next != "ps" || there.as_deref() == Some("four"), "{answer}");
        let names = six
            .properties
            .get("Value")
            .map(|value| &value["pathSegments"]);
        assert_eq!(
            names,
            Some(&json!(["ServerStorage", "Five"])),
            "{next}: {answer}"
        );
    }
    Ok(())
}

#[test]
fn what_is_below_a_script_moves_with_it_when_its_old_folder_is_renamed() -> Result<()> {
    for pull in ["pl", "pl ServerStorage"] {
        let fixture = day_fixture()?;
        let below = [
            ("outer", "Outer", "Folder", "root2"),
            ("target", "Target", "Folder", "outer"),
            ("inner", "Inner", "ModuleScript", "outer"),
            ("points", "Points", "ObjectValue", "inner"),
            ("one", "One", "ModuleScript", "root"),
        ];
        let mut day = day_of(&fixture, &below)?;
        let points = |day: &Day| day.studio.borrow().nodes.get("points").cloned();
        (day.studio.borrow_mut().nodes.get_mut("points"))
            .context("no value")?
            .value = Some("target".into());
        day.run("pl")?;
        let source = day.root.join("src");
        fs::rename(
            source.join("ServerStorage/Outer/Inner"),
            source.join("ReplicatedStorage/Inner"),
        )?;
        day.run_next("pl")?;
        (day.studio.borrow_mut().nodes.get_mut("outer"))
            .context("no folder")?
            .name = "Renamed".into();
        day.run_next(pull)?;
        day.run_next("ps")?;
        let value = points(&day).and_then(|points| points.value);
        assert_eq!(value.as_deref(), Some("target"), "{pull}");
    }
    Ok(())
}

/// Studio saved an edit of a script that the files had moved, and Git took it
/// back after the sync.
#[test]
fn an_edit_taken_back_stays_gone_where_its_script_moved_before_the_save() -> Result<()> {
    for command in ["lon", "ps"] {
        let fixture = day_fixture()?;
        let below = [
            ("box", "Box", "Folder", "root"),
            ("code", "Code", "ModuleScript", "root"),
        ];
        let mut day = day_of(&fixture, &below)?;
        day.move_row("code", ["ReplicatedStorage", "ReplicatedStorage"], "box")?;
        let edited = "return 'studio'\n";
        let text = |day: &Day| day.studio.borrow().nodes["code"].source.clone();
        (day.studio.borrow_mut().nodes.get_mut("code"))
            .context("no script")?
            .source = Some(edited.into());
        day.save()?;
        day.run_next("lon")?;
        let file = day.root.join("src/ReplicatedStorage/Box/Code.luau");
        assert_eq!(fs::read_to_string(&file)?, edited);
        fs::write(&file, "return 'code'\n")?;
        day.run_next("lon")?;
        day.reopen()?;
        day.run_next(command)?;
        assert_eq!(fs::read_to_string(&file)?, "return 'code'\n", "{command}");
        assert_eq!(text(&day).as_deref(), Some("return 'code'\n"), "{command}");
    }
    Ok(())
}

/// Studio saved something new in a folder that the files had moved to another
/// service, and it is deleted after Studio opened that save again.
#[test]
fn what_studio_made_in_a_folder_that_left_its_service_can_be_deleted_after_a_reopen() -> Result<()>
{
    let fixture = day_fixture()?;
    let below = [
        ("top", "Top", "Folder", "root"),
        ("code", "Code", "ModuleScript", "top"),
    ];
    let mut day = day_of(&fixture, &below)?;
    day.pull(&[])?;
    let new = Node {
        name: "New".into(),
        class: "Folder".into(),
        parent: Some("top".into()),
        value: None,
        attributes: BTreeMap::new(),
        source: None,
    };
    day.studio.borrow_mut().nodes.insert("new".into(), new);
    day.save()?;
    let src = day.root.join("src");
    fs::create_dir_all(src.join("ServerStorage"))?;
    fs::rename(
        src.join("ReplicatedStorage/Top"),
        src.join("ServerStorage/Top"),
    )?;
    day.run_next("lon")?;
    assert!(day.stand()?[0].contains("ServerStorage/Top/New"));
    day.reopen()?;
    day.studio.borrow_mut().nodes.remove("new");
    day.run_next("lon")?;
    let left = ["ServerStorage/Top", "ServerStorage/Top/Code"].map(String::from);
    assert_eq!(day.stand()?, [left.clone().into(), left.into()]);
    Ok(())
}

/// A reference in the files to what Studio renamed in another service: set
/// there just now, or of an instance that Studio lacks beside a conflict.
#[test]
fn a_reference_of_the_files_alone_follows_a_rename_in_studio() -> Result<()> {
    for (set, command) in [
        (true, "pl"),
        (true, "pl ReplicatedStorage"),
        (false, "pl"),
        (false, "pl ReplicatedStorage"),
    ] {
        let fixture = day_fixture()?;
        let below = [
            ("top", "Top", "Folder", "root"),
            ("thing", "Thing", "StringValue", "top"),
            ("second", "Second", "StringValue", "root"),
            ("side", "Side", "StringValue", "root2"),
        ];
        let mut day = day_of(&fixture, &below)?;
        let refer = Node {
            name: "Refer".into(),
            class: "ObjectValue".into(),
            parent: Some("root2".into()),
            value: Some(if set { "second" } else { "thing" }.into()),
            attributes: BTreeMap::new(),
            source: None,
        };
        (day.studio.borrow_mut().nodes).insert("refer".into(), refer);
        day.pull(&[])?;
        let own = |id: &str, value: Value| {
            day.edit_row(json!({
                "op": "set", "service": "ServerStorage", "path": id, "props": {"Value": value},
            }))
        };
        if set {
            let path = ["ReplicatedStorage", "Top", "Thing"];
            own(
                "refer",
                json!({"_type": "Ref", "pathSegments": path, "pathOrdinals": [1, 1, 1]}),
            )?;
            day.edit_row(json!({
                "op": "set", "service": "ServerStorage", "path": "side", "attrs": {"K": "k"},
            }))?;
        } else {
            let store = day.root.join(&day.scopes["ServerStorage"][0]);
            let with = fs::read(&store)?;
            day.edit_row(json!({"op": "remove", "service": "ServerStorage", "path": "refer"}))?;
            day.run_next("lon")?;
            fs::write(&store, with)?;
            day.edit_row(json!({
                "op": "set", "service": "ServerStorage", "path": "side", "props": {"Value": "f"},
            }))?;
        }
        {
            let nodes = &mut day.studio.borrow_mut().nodes;
            nodes.get_mut("top").context("no folder")?.name = "Named".into();
            if !set {
                nodes.get_mut("side").context("no value")?.value = Some("s".into());
            }
        }
        day.run_next(command)?;
        let path = path_of_reference(&day, "Refer")?;
        assert_eq!(
            path,
            ["ReplicatedStorage", "Named", "Thing"],
            "{set}, {command}"
        );
        if set {
            day.run_next("ps")?;
            let nodes = &day.studio.borrow().nodes;
            assert_eq!(nodes["refer"].value.as_deref(), Some("thing"), "{command}");
            assert_eq!(nodes["side"].attributes.len(), 1, "{command}");
        }
    }
    Ok(())
}

/// The pull takes the service with the work of both sides alone.
#[test]
fn a_reference_follows_a_rename_in_studio_beside_an_unsent_move() -> Result<()> {
    for (known, command) in [("", "pl"), ("", "pl ReplicatedStorage"), (KNOWN, "pl")] {
        let fixture = day_fixture()?;
        let below = [
            ("top", "Top", "Folder", "root"),
            ("thing", "Thing", "StringValue", "top"),
            ("box", "Box", "Folder", "root"),
            ("second", "Second", "StringValue", "root"),
            ("refer", "Refer", "ObjectValue", "root2"),
        ];
        let mut day = day_of(&fixture, &below)?;
        let node = |day: &Day, id: &str, change: &dyn Fn(&mut Node)| {
            change(day.studio.borrow_mut().nodes.get_mut(id).unwrap());
        };
        node(&day, "refer", &|refer| refer.value = Some("thing".into()));
        if known == KNOWN {
            day.run(known)?;
        }
        day.run("pl")?;
        day.move_row("second", ["ReplicatedStorage"; 2], "box")?;
        node(&day, "top", &|top| top.name = "Named".into());
        day.run(command)?;
        let path = path_of_reference(&day, "Refer")?;
        let wanted = ["ReplicatedStorage", "Named", "Thing"];
        assert_eq!(path, wanted, "{known:?} {command}");
    }
    Ok(())
}

/// Studio opened a save from before it moved the target to another service,
/// whose store the files lost since.
#[test]
fn a_reference_into_a_lost_store_follows_its_target_to_an_older_save() -> Result<()> {
    let fixture = day_fixture()?;
    let below = [
        ("top", "Top", "Folder", "root2"),
        ("thing", "Thing", "Folder", "top"),
        ("refer", "Refer", "ObjectValue", "root2"),
    ];
    let mut day = day_of(&fixture, &below)?;
    let node = |day: &Day, id: &str, change: &dyn Fn(&mut Node)| {
        change(day.studio.borrow_mut().nodes.get_mut(id).unwrap());
    };
    node(&day, "refer", &|refer| refer.value = Some("thing".into()));
    day.pull(&[])?;
    day.save()?;
    node(&day, "top", &|top| top.parent = Some("root".into()));
    day.pull(&[])?;
    day.reopen()?;
    fs::remove_file(day.root.join(&day.scopes["ReplicatedStorage"][0]))?;
    day.run_next("pl")?;
    let store = SettingsBytecode::read_file(&day.root.join(&day.scopes["ServerStorage"][0]))?;
    let mut rows = store.instances.iter();
    let refer = rows.find(|row| row.name == "Refer").context("no holder")?;
    let target = refer.properties["Value"]["instanceIndex"].as_u64();
    let target = target.context("It leads out of its store")?;
    assert_eq!(store.instances[usize::try_from(target)? - 1].name, "Thing");
    Ok(())
}

#[test]
fn a_push_of_one_store_keeps_a_reference_whose_new_target_is_in_another() -> Result<()> {
    let fixture = day_fixture()?;
    let below = [
        ("old", "Old", "Folder", "root"),
        ("refer", "Refer", "ObjectValue", "root2"),
    ];
    let mut day = day_of(&fixture, &below)?;
    let points = |day: &Day| day.studio.borrow().nodes["refer"].value.clone();
    (day.studio.borrow_mut().nodes.get_mut("refer"))
        .context("no holder")?
        .value = Some("old".into());
    day.pull(&[])?;
    day.edit_row(json!({
        "op": "add", "parent": "ReplicatedStorage", "name": "Fresh", "class": "Folder",
    }))?;
    let target = json!({"_type": "Ref", "pathSegments": ["ReplicatedStorage", "Fresh"]});
    day.edit_row(json!({
        "op": "set", "service": "ServerStorage", "path": "refer", "props": {"Value": target},
    }))?;
    let said = day.run_next("ps instances/ServerStorage.renium")?;
    assert!(said.contains("ServerStorage.Refer.Value"), "{said}");
    assert!(!said.contains("conflict"), "{said}");
    assert_eq!(points(&day).as_deref(), Some("old"));
    day.run_next("pl")?;
    let path = path_of_reference(&day, "Refer")?;
    assert_eq!(path, ["ReplicatedStorage", "Fresh"]);
    day.run_next("ps")?;
    let target = points(&day).context("no target")?;
    assert_eq!(day.studio.borrow().nodes[&target].name, "Fresh");
    Ok(())
}

#[test]
fn a_replacing_push_empties_a_reference_to_a_script_that_the_files_deleted() -> Result<()> {
    let fixture = day_fixture()?;
    let below = [
        ("thing", "Thing", "ModuleScript", "root"),
        ("second", "Second", "StringValue", "root"),
        ("refer", "Refer", "ObjectValue", "root2"),
    ];
    let mut day = day_of(&fixture, &below)?;
    let points = |day: &Day, target: &str| {
        let mut studio = day.studio.borrow_mut();
        studio.nodes.get_mut("refer").unwrap().value = Some(target.into());
    };
    points(&day, "thing");
    day.pull(&[])?;
    fs::remove_file(day.root.join("src/ReplicatedStorage/Thing.luau"))?;
    let renamed = json!({
        "op": "rename", "service": "ReplicatedStorage", "path": "second", "name": "Named",
    });
    day.edit_row(renamed)?;
    points(&day, "refer");
    let said = day.run_next("ps --replace-studio")?;
    assert!(!said.contains("unsupportedProperties"), "{said}");
    assert_eq!(day.studio.borrow().nodes["refer"].value, None);
    day.run_next("pl")?;
    assert_eq!(day.studio.borrow().nodes["refer"].value, None);
    let store = SettingsBytecode::read_file(&day.root.join(&day.scopes["ServerStorage"][0]))?;
    let holder = store.instances.iter().find(|row| row.name == "Refer");
    assert!(
        !holder
            .context("no holder")?
            .properties
            .contains_key("Value")
    );
    Ok(())
}

/// Studio deleted a script after the save it opens again, and the files made one
/// of a folder that has its name by then.
#[test]
fn a_new_script_has_the_place_of_the_one_an_opened_place_brings_back() -> Result<()> {
    for command in ["lon", "ps"] {
        let fixture = day_fixture()?;
        let mut day = day_of(&fixture, &[("old", "Shop", "ModuleScript", "root")])?;
        day.save()?;
        day.studio.borrow_mut().nodes.remove("old");
        day.run("lon")?;
        let folder = day.root.join("src/ReplicatedStorage/Shop");
        fs::create_dir_all(&folder)?;
        fs::write(folder.join("Price.luau"), "return 'price'\n")?;
        day.run("lon")?;
        fs::write(folder.join("init.luau"), "return 'new'\n")?;
        day.reopen()?;
        day.run(command)?;
        let studio = day.studio.borrow();
        let scripts = studio.nodes.values().filter_map(|node| {
            let source = node.source.as_deref()?;
            Some((node.name.as_str(), source))
        });
        assert_eq!(
            scripts.collect::<BTreeSet<_>>(),
            BTreeSet::from([("Shop", "return 'new'\n"), ("Price", "return 'price'\n")]),
            "{command}"
        );
        drop(studio);
        let places = ["ReplicatedStorage/Shop", "ReplicatedStorage/Shop/Price"];
        let places = BTreeSet::from(places.map(String::from));
        assert_eq!(day.stand()?, [places.clone(), places], "{command}");
        let store = day.root.join(&day.scopes["ReplicatedStorage"][0]);
        assert_eq!(SettingsBytecode::read_file(&store)?.instances.len(), 3);
    }
    Ok(())
}

/// What Git takes back after a push by a command, while Live Sync is off.
#[test]
fn files_that_go_back_behind_a_push_are_sent_by_the_next_start() -> Result<()> {
    let mut checks = Cases::default();
    for push in [
        "ps",
        "ps -s ReplicatedStorage",
        "ps src/ReplicatedStorage instances/ReplicatedStorage.renium",
    ] {
        for (script, value) in [(true, false), (false, true), (true, true)] {
            checks.add(move |wrong| {
                let fixture = day_fixture()?;
                let mut day = day_of(
                    &fixture,
                    &[
                        ("shop", "Shop", "ModuleScript", "root"),
                        ("price", "Price", "StringValue", "root"),
                        ("other", "Other", "StringValue", "root2"),
                    ],
                )?;
                let set = |day: &Day, id: &str, value: &str| {
                    day.studio.borrow_mut().nodes.get_mut(id).unwrap().value = Some(value.into());
                };
                set(&day, "price", "old");
                day.run(KNOWN)?;
                day.run_next("lon")?;
                day.run_next("ps --replace-studio")?;
                day.run_next("lon")?;
                let file = day.root.join("src/ReplicatedStorage/Shop.luau");
                let store = day.root.join(&day.scopes["ReplicatedStorage"][0]);
                let committed = [&file, &store].map(|path| fs::read(path).unwrap());
                if script {
                    fs::write(&file, "return 'edited'\n")?;
                }
                if value {
                    day.edit_row(json!({
                        "op": "set", "service": "ReplicatedStorage", "path": "price",
                        "props": {"Value": "edited"},
                    }))?;
                }
                set(&day, "other", "studio");
                day.run_next(push)?;
                for (path, bytes) in [&file, &store].into_iter().zip(&committed) {
                    fs::write(path, bytes)?;
                }
                day.run_next("lon")?;
                let studio = day.studio.borrow();
                let has = (
                    studio.nodes["shop"].source.clone().unwrap_or_default(),
                    studio.nodes["price"].value.clone().unwrap_or_default(),
                    fs::read_to_string(&file)?,
                    day.file_marks(None)?.get("studio").copied(),
                );
                let wanted = ("return 'shop'\n", "old", "return 'shop'\n", Some(1));
                if (&*has.0, &*has.1, &*has.2, has.3) != wanted {
                    wrong.push(format!("{push}, script {script}, value {value}: {has:?}"));
                }
                Ok(())
            });
        }
    }
    checks.run()
}
