//! The order in which Studio holds same-named siblings, by which a push names
//! them. A push leaves what stood in Studio in its order, however the files
//! have it, and puts what comes behind it, so the state it holds of Studio
//! has to stand in that order and not in the files'.

use std::borrow::Cow;

use super::merge::{script_paths_of, scripts_document};
use super::unlike_rows::{
    ids_of, ids_under, store_changed, under_ids_of, with_ids, with_the_files_ids, with_values_of,
};
use super::*;
use crate::bytecode::edit::collect_settings_subtree_preorder;
use crate::editor::paths::build_editor_instance_paths_for_indices;
use crate::settings::bytecode::blocks::{
    EditedStore, decode_rows_with_structure, is_marker, reads_in_blocks, same_structure_frame,
};
use crate::settings::bytecode::{
    encode_service_settings_binary, for_each_reference, for_each_reference_mut,
};
use crate::settings::equivalence::canonicalize_instances;
use crate::settings::instance::{
    after_their_parents, arrange, order_reparented_instances_last, rows_by_id,
};
use crate::settings::tree::{editor_service_root_index, settings_children_by_parent};
use crate::snapshot::export::is_store_path;
use crate::snapshot::types::ServiceState;
use crate::system::files::{read_file_if_present, write_bytes_if_changed};

/// The stores whose siblings Studio has in another order than the files.
pub(super) type StudiosOrder = BTreeMap<PathBuf, InStudio>;

/// How Studio took a change of the files.
#[derive(Clone, Default)]
pub(crate) struct Took {
    /// Whether an edit made it, which moves and makes in the order of the files
    /// (`StudioPrep`), and not a push, which moves before it makes.
    pub(super) edit: bool,
    pub(super) jumps: Vec<Jump>,
}

/// An instance that Studio put before others of its name as some left their
/// parent: its names and ordinals from before that, its id where it was made
/// since or the push knows it, and its number among those of its name now.
#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub(crate) struct Jump {
    pub(super) names: Vec<String>,
    pub(super) ordinals: Vec<f64>,
    pub(super) id: String,
    pub(super) now: f64,
}

impl Took {
    /// A push as Studio takes it where nothing jumps.
    pub(super) const PUSH: &'static Self = &Self {
        edit: false,
        jumps: Vec::new(),
    };

    /// Takes the jumps out of the `answer` that tells them.
    pub(crate) fn told(edit: bool, answer: Option<&mut Map<String, Value>>) -> Self {
        let jumps = answer.and_then(|answer| answer.remove("jumped"));
        let jumps = jumps.map(serde_json::from_value).transpose();
        let jumps = jumps.unwrap_or_else(|error| {
            log_global(3, format_args!("[renium] what Studio moved up: {error}"));
            None
        });
        Self {
            edit,
            jumps: jumps.unwrap_or_default(),
        }
    }

    /// The ids and numbers of those in the store at `path`, which Studio held
    /// as `was` before.
    fn jumped(&self, path: &Path, was: &SettingsBytecode) -> Vec<(String, usize)> {
        let target = crate::project::storage::store_target(path).unwrap_or_default();
        let below = |jump: &&Jump| jump.names.is_empty() || jump.names.starts_with(&target);
        let mut below = self.jumps.iter().filter(below).peekable();
        if below.peek().is_none() {
            return Vec::new();
        }
        let rows = &was.instances;
        let children = settings_children_by_parent(was);
        let root = rows.iter().position(|row| row.parent_index.is_none());
        let named = (rows.iter())
            .map(|row| (row.settings_id.as_str(), row.name.as_str()))
            .collect::<ahash::AHashMap<_, _>>();
        let (mut alike, mut jumped) = (ahash::AHashMap::new(), Vec::new());
        for jump in below {
            let mut row = root.filter(|_| !jump.names.is_empty());
            for (name, number) in (jump.names.iter().zip(&jump.ordinals)).skip(target.len()) {
                row = row.and_then(|above| {
                    let alike = alike.entry((above, name)).or_insert_with(|| {
                        let alike = children[above].iter().copied();
                        let alike = alike.filter(|child| rows[*child].name == *name);
                        alike.collect::<Vec<_>>()
                    });
                    alike.get((*number as usize).checked_sub(1)?).copied()
                });
            }
            let known = named.get(jump.id.as_str());
            let known = known.filter(|name| jump.names.last().is_none_or(|last| last == *name));
            let id = match row {
                Some(row) if known.is_none() => &rows[row].settings_id,
                _ => &jump.id,
            };
            if !id.is_empty() {
                jumped.push((id.clone(), jump.now as usize));
            }
        }
        jumped
    }
}

/// Puts each of the `jumped` at its number among those of its name, which keep
/// their order otherwise.
fn put_at_numbers(studio: &mut SettingsBytecode, jumped: &[(String, usize)]) {
    let numbers = (jumped.iter())
        .map(|(id, number)| (id.as_str(), *number))
        .collect::<ahash::AHashMap<_, _>>();
    let rows = &studio.instances;
    let number = |row: &usize| numbers.get(rows[*row].settings_id.as_str()).copied();
    let named = |row: usize| (rows[row].parent_index, rows[row].name.as_str());
    let mut alike = (0..rows.len())
        .filter(|row| number(row).is_some())
        .map(|row| (named(row), Vec::new()))
        .collect::<ahash::AHashMap<_, _>>();
    for row in 0..rows.len() {
        if let Some(alike) = alike.get_mut(&named(row)) {
            alike.push(row);
        }
    }
    let mut stands = (0..rows.len()).collect::<Vec<_>>();
    for places in alike.into_values() {
        let (mut put, mut order) =
            (places.iter().copied()).partition::<Vec<_>, _>(|row| number(row).is_some());
        put.sort_by_key(number);
        for row in put {
            let at = number(&row).unwrap_or_default().saturating_sub(1);
            order.insert(at.min(order.len()), row);
        }
        for (row, place) in order.into_iter().zip(places) {
            stands[row] = place;
        }
    }
    *studio = restood(studio, &stands);
}

/// The instances of a store of the files as Studio has them.
#[derive(Clone)]
pub(crate) struct InStudio {
    store: SettingsBytecode,
    apart: Apart,
    /// Of the same-named ones.
    places: Vec<Place>,
}

/// The siblings of a store that Studio has in another order than the files, in
/// that order.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Apart {
    pub(crate) ids: Vec<String>,
    /// Whether that moves one among those of its name.
    pub(crate) namesakes: bool,
}

/// The path of an instance and its ordinals in one copy, with those it has in
/// another where they are others.
type Place = ((Vec<String>, Vec<usize>), Vec<usize>);

#[derive(Clone, Default)]
pub(crate) struct Places(ahash::AHashMap<(Vec<String>, Vec<usize>), Vec<usize>>);

impl Places {
    /// Gives the instance at `segments` its other place.
    pub(crate) fn stand(&self, segments: &[String], ordinals: &mut Vec<usize>) {
        if !self.0.is_empty()
            && let Some(place) = (self.0).get(&(segments.to_vec(), ordinals.clone()))
        {
            ordinals.clone_from(place);
        }
    }

    pub(crate) fn name(&self, change: &mut EditorPropertyChange) {
        if self.0.is_empty() {
            return;
        }
        self.stand(&change.path_segments, &mut change.path_ordinals);
        for value in change.properties.values_mut() {
            refer_by(value, self);
        }
    }

    /// Has an import, made from the files, put its roots at the other places.
    pub(crate) fn name_import(&self, import: &mut crate::editor::types::EditorBinaryImport) {
        if self.0.is_empty() {
            return;
        }
        for group in import.groups.iter_mut().filter(|group| group.additive) {
            for root in &mut group.root_paths {
                self.stand(&root.path_segments, &mut root.path_ordinals);
            }
        }
        import.imported = std::sync::OnceLock::new();
        let by_path = std::mem::take(&mut import.post_apply_properties_by_path);
        import.post_apply_properties_by_path = (by_path.into_iter())
            .map(|(key, names)| {
                let Some((path, numbers)) = key.rsplit_once('\u{1}') else {
                    return (key, names);
                };
                let segments = path.split('\0').map(str::to_owned).collect::<Vec<_>>();
                let numbers = numbers.split_terminator('\0').map(str::parse);
                let Ok(mut ordinals) = numbers.collect::<std::result::Result<Vec<_>, _>>() else {
                    return (key, names);
                };
                self.stand(&segments, &mut ordinals);
                let key = crate::bytecode::edit::instance_path_parts_key(&segments, &ordinals);
                (key, names)
            })
            .collect();
    }

    /// The other place of the instance that `reference` names.
    fn of(&self, reference: &Map<String, Value>) -> Option<&Vec<usize>> {
        let segments = Vec::deserialize(reference.get("pathSegments")?).ok()?;
        let ordinals = Vec::deserialize(reference.get("pathOrdinals")?).ok()?;
        self.0.get(&(segments, ordinals))
    }

    /// Has the references of `store` that lead to these places name the other
    /// ones, and answers whether it holds one.
    pub(crate) fn refer(&self, store: &mut FileBytes) -> Result<bool> {
        if self.0.is_empty() || !reads_in_blocks(store) {
            return Ok(false);
        }
        let names = (self.0.keys())
            .filter_map(|(segments, _)| segments.last().map(String::as_str))
            .collect::<ahash::AHashSet<_>>();
        let into_them = |value: &Value| {
            let mut found = false;
            for_each_reference(value, &mut |reference| {
                let segments = reference.get("pathSegments").and_then(Value::as_array);
                let mut segments = segments.into_iter().flatten().filter_map(Value::as_str);
                found |= self.of(reference).is_some() || segments.any(is_marker);
            });
            found
        };
        let (mut document, mut edited) = EditedStore::decode(store)?;
        edited.materialize_where(&mut document, Some(&names), into_them)?;
        let mut refers = false;
        for instance in &mut document.instances {
            for value in instance.properties.values_mut() {
                refers |= refer_by(value, self);
            }
        }
        if refers {
            *store = edited.encode(&document)?.into();
        }
        Ok(refers)
    }
}

/// Where the files have the instance at a place of Studio's.
fn told_by_studio(((segments, files), studio): Place) -> Place {
    ((segments, studio), files)
}

fn places_apart(from: &SettingsBytecode, to: &SettingsBytecode) -> Vec<Place> {
    places_apart_of(from, to, |_| true)
}

/// Those of the instances at the rows of `from` that `wanted` takes.
fn places_apart_of(
    from: &SettingsBytecode,
    to: &SettingsBytecode,
    wanted: impl Fn(usize) -> bool + Sync,
) -> Vec<Place> {
    let (here, there) = (&from.instances, &to.instances);
    let stood = rows_by_id(here, there);
    // Siblings that both have under their names in one order have the ordinals
    // of the other: only those of these parents are counted.
    let mut unlike = vec![false; here.len()];
    let mut shared = vec![(0, None); here.len()];
    for (instance, at) in here.iter().zip(&stood) {
        let Some(parent) = instance.parent_index else {
            continue;
        };
        let (count, before) = &mut shared[parent];
        let stays = at.is_some_and(|at| {
            there[at].parent_index == stood[parent] && there[at].name == instance.name
        });
        unlike[parent] |= !stays || *before > *at;
        (*count, *before) = (*count + 1, *at);
    }
    let mut children = vec![0; there.len()];
    for parent in there.iter().filter_map(|instance| instance.parent_index) {
        children[parent] += 1;
    }
    let mut unlike_there = vec![false; there.len()];
    for (parent, at) in stood.iter().enumerate() {
        if let Some(at) = *at {
            unlike[parent] |= children[at] != shared[parent].0;
            unlike_there[at] = unlike[parent];
        }
    }
    if !unlike.contains(&true) {
        return Vec::new();
    }
    let ordinals = |instances: &[SettingsBytecodeInstance], of: &[bool]| {
        let mut counts = ahash::AHashMap::new();
        let ordinals = instances.iter().map(|instance| {
            let parent = instance.parent_index.filter(|parent| of[*parent])?;
            let count = counts.entry((parent, instance.name.as_str())).or_insert(0);
            *count += 1;
            Some(*count)
        });
        ordinals.collect::<Vec<_>>()
    };
    let (mine, theirs) = (ordinals(here, &unlike), ordinals(there, &unlike_there));
    let parent = |row: usize| here[row].parent_index;
    let apart = |row: usize| {
        stood[row].is_some_and(|at| {
            let above = parent(row).and_then(|above| stood[above]);
            mine[row] != theirs[at] || above != there[at].parent_index
        })
    };
    let rows = (0..here.len())
        .into_par_iter()
        .filter(|row| wanted(*row))
        .filter(|row| std::iter::successors(Some(*row), |row| parent(*row)).any(apart));
    let rows = rows.collect::<Vec<_>>();
    let paths = |store: &SettingsBytecode, rows: &[usize]| {
        let service = store_service(store).unwrap_or_default();
        build_editor_instance_paths_for_indices(store, service, rows)
    };
    let others = rows.iter().filter_map(|row| stood[*row]);
    let others = others.collect::<Vec<_>>();
    let (here, there) = rayon::join(|| paths(from, &rows), || paths(to, &others));
    (here.into_iter())
        .filter_map(|(row, here)| {
            let there = there.get(&stood[row]?)?;
            (there.path_segments == here.path_segments && there.path_ordinals != here.path_ordinals)
                .then(|| {
                    let place = (here.path_segments, here.path_ordinals);
                    (place, there.path_ordinals.clone())
                })
        })
        .collect()
}

/// That order once Studio holds what `files` say. `studio` is what it held
/// before, under the ids of the files' where a store could take them, and
/// `prepared` has the stores a comparison paired.
pub(super) fn studios_order(
    files: &ProjectSnapshot,
    studio: &ProjectSnapshot,
    prepared: &HashMap<PathBuf, PreparedEditorSettingsChange>,
) -> Result<StudiosOrder> {
    let _span = crate::app::profile::span("order of Studio's stores");
    let project = crate::app::context::project_override();
    if let Some(root) = project.as_deref().and_then(Path::parent) {
        refuse_alike(root, files, studio)?;
    }
    (files.unlike_stores(studio).into_par_iter())
        .filter_map(|(path, [files, studio])| {
            let order = match prepared.get(path) {
                Some(change) => Ok(in_studios_order(&change.current, &change.previous)),
                None => order_of_copies(files, studio),
            };
            Some(order.transpose()?.map(|order| (path.clone(), order)))
        })
        .collect()
}

/// What a script's file has behind its name, but for the extension.
const KINDS: [&str; 5] = [".server", ".client", ".plugin", ".run-client", ""];

/// Refuses a folder `Shop` that is one script with nothing in it beside a script
/// `Shop.luau` of its kind, where `studio` has only that one yet. Order alone tells
/// the two, and Studio would have the new one behind the other, not before it as
/// Rojo builds it. In a project that Rojo does not read they are one script in the two
/// forms of its file.
fn refuse_alike(root: &Path, files: &ProjectSnapshot, studio: &ProjectSnapshot) -> Result<()> {
    let is_held = |file: &PathBuf| {
        [files, studio]
            .iter()
            .all(|it| it.entries.contains_key(file))
    };
    for path in files.entries.keys() {
        let is_project = path.file_name().is_some_and(config::is_default_project);
        let is_new_init = || {
            name_of(path).is_some_and(|name| name.starts_with("init."))
                && !studio.entries.contains_key(path)
        };
        let Some(folder) = path.parent().filter(|_| is_project || is_new_init()) else {
            continue;
        };
        let beside = scripts_beside(folder).filter(|(_, file)| is_held(file));
        let beside = beside.collect::<Vec<_>>();
        if beside.is_empty() {
            continue;
        }
        let source = match is_project {
            true => {
                source_of_project(files, path).and_then(|(source, alone)| alone.then_some(source))
            }
            false => Some(folder.to_path_buf()),
        };
        let script = source.and_then(|source| lone_script(files, &source));
        let Some((_, kind)) = script.filter(|(script, _)| !studio.entries.contains_key(script))
        else {
            continue;
        };
        if let Some((_, beside)) = beside.iter().find(|(it, _)| *it == kind)
            && super::moved_files::is_apart(&root.join(folder))
        {
            bail!(
                "{} and {} are alike in Studio, two scripts {} of one kind with nothing in them, and Studio has only the first yet. Rename one or delete one; nothing was sent",
                beside.display(),
                path.display(),
                name_of(folder).unwrap_or_default(),
            );
        }
    }
    Ok(())
}

/// `refuse_alike` for a push of the files `sent` alone, where Studio has those that
/// are `held`.
pub(super) fn refuse_alike_sent<'a>(
    root: &Path,
    sent: impl Iterator<Item = &'a Path>,
    held: impl Fn(&Path) -> bool,
) -> Result<()> {
    let (mut seen, mut near) = (HashSet::new(), Vec::new());
    for path in sent.filter(|path| !held(path)) {
        let is_project = path.file_name().is_some_and(config::is_default_project);
        let Some(name) = name_of(path).filter(|_| is_project || is_source_path(path)) else {
            continue;
        };
        let is_of_folder = is_project || name.starts_with("init.");
        for (at, folder) in path.ancestors().skip(1).take(2).enumerate() {
            let is_it = || {
                at == 0 && is_of_folder || config::default_project_in(&root.join(folder)).is_some()
            };
            if !seen.insert(folder.to_path_buf()) || !is_it() {
                continue;
            }
            let beside = scripts_beside(folder).map(|(_, file)| file);
            let beside = beside.filter(|file| root.join(file).is_file());
            let known = near.len();
            near.extend(beside);
            if near.len() > known {
                near.push(folder.to_path_buf());
            }
        }
    }
    if near.is_empty() {
        return Ok(());
    }
    let files = capture_snapshot(root, &near)?;
    let mut studio = files.clone();
    studio.entries.retain(|path, _| held(path));
    refuse_alike(root, &files, &studio)
}

fn name_of(path: &Path) -> Option<&str> {
    path.file_name()?.to_str()
}

/// The files that a script named as `folder` can have beside it, by their kinds.
fn scripts_beside(folder: &Path) -> impl Iterator<Item = (&'static str, PathBuf)> {
    let name = name_of(folder).unwrap_or_default();
    KINDS.into_iter().flat_map(move |kind| {
        let file = |end| (kind, folder.with_file_name(format!("{name}{kind}.{end}")));
        ["luau", "lua"].map(file)
    })
}

/// What the project at `path` maps, and whether it puts nothing else below it.
pub(super) fn source_of_project(files: &ProjectSnapshot, path: &Path) -> Option<(PathBuf, bool)> {
    let Some(SnapshotEntry::File(text)) = files.entries.get(path) else {
        return None;
    };
    let project = config::parse_jsonc_value(std::str::from_utf8(text).ok()?).ok()?;
    let tree = project["tree"].as_object()?;
    let source = &tree.get("$path")?;
    let source = source.as_str().or(source["optional"].as_str())?;
    let mut place = path.parent()?.to_path_buf();
    for part in Path::new(source).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => drop(place.pop()),
            part => place.push(part),
        }
    }
    Some((place, tree.keys().all(|key| key.starts_with('$'))))
}

/// The script that the file or folder at `source` is with nothing in it, and its kind.
fn lone_script(files: &ProjectSnapshot, source: &Path) -> Option<(PathBuf, &'static str)> {
    let mut script = None;
    for (path, entry) in files.entries.at_and_below(source) {
        if *entry == SnapshotEntry::Directory {
            continue;
        }
        if path != source && !name_of(path)?.starts_with("init.") {
            return None;
        }
        if is_source_path(path) {
            let stem = path.file_stem()?.to_str()?;
            let kind = KINDS.into_iter().find(|kind| stem.ends_with(kind))?;
            script = Some((path.clone(), kind));
        }
    }
    script
}

/// Whether Studio's copy of a store has same-named siblings in another order
/// than `files`.
pub(super) fn moves_namesakes(files: &[u8], studio: &[u8]) -> Result<bool> {
    let order = order_of_copies(files, studio)?;
    Ok(order.is_some_and(|order| order.apart.namesakes))
}

/// The order of the instances of `files` in Studio's copy of the store.
pub(super) fn order_of_copies(files: &[u8], studio: &[u8]) -> Result<Option<InStudio>> {
    if same_structure_frame(files, studio) {
        return Ok(None);
    }
    let read = |store: &[u8]| SettingsBytecode::held_structure(store);
    let (here, there) = rayon::join(|| read(files), || read(studio));
    let (here, there) = (here?, there?);
    let rows = rows_by_id(&here.instances, &there.instances);
    let paired = rows.iter().flatten().count();
    let counts = [&here, &there].map(|side| side.instances.len());
    let alike = (rows.iter().zip(&here.instances)).all(|(was, now)| {
        was.is_none_or(|was| {
            let was = &there.instances[was];
            was.name == now.name && was.class_name == now.class_name
        })
    });
    if alike && counts == [paired; 2] {
        return Ok(in_studios_order(&here, &there));
    }
    let mut names = ahash::AHashSet::with_capacity(here.instances.len());
    if (here.instances.iter()).all(|row| names.insert((row.parent_index, row.name.as_str()))) {
        return Ok(None);
    }
    // Where one side alone has instances the other lacks, none of them is one
    // of the other's under another id.
    if alike && counts.contains(&paired) {
        return Ok(in_studios_order(&here, &there));
    }
    let in_blocks = |store| match reads_in_blocks(store) {
        true => Ok(Cow::Borrowed(store)),
        false => encode_settings_bytecode(&decode_settings_bytecode(store)?).map(Cow::Owned),
    };
    let Some(ids) = ids_under(&in_blocks(files)?, &in_blocks(studio)?)? else {
        return Ok(None);
    };
    let mut there = SettingsBytecode::clone(&there);
    for (row, id) in there.instances.iter_mut().zip(ids) {
        row.settings_id = id;
    }
    Ok(in_studios_order(&here, &there))
}

/// The instances of `files` as they stand in Studio, which held `studio`
/// before, where that moves one among its siblings.
fn in_studios_order(files: &SettingsBytecode, studio: &SettingsBytecode) -> Option<InStudio> {
    let (store, apart) = moved_apart(files, studio, Behind::default())?;
    let places = match apart.namesakes {
        true => places_apart(files, &store),
        false => Vec::new(),
    };
    Some(InStudio {
        store,
        apart,
        places,
    })
}

/// Where Studio has the siblings of a store in another order than the files.
pub(super) struct Disorder {
    /// The rows of their parents in the files.
    holders: ahash::AHashSet<usize>,
    /// What each row of the files goes by in Studio's order.
    places: Vec<(usize, usize)>,
    namesakes: bool,
}

/// How what moved and what came stand behind their siblings.
#[derive(Clone, Copy, Default)]
struct Behind<'a> {
    /// Whether what came stands between what moved, and not behind it.
    between: bool,
    /// The rows in the files, where their order is another.
    files: Option<&'a ahash::AHashMap<String, usize>>,
}

impl Disorder {
    pub(super) fn moves_namesakes(&self) -> bool {
        self.namesakes
    }
}

pub(super) fn disorder(files: &SettingsBytecode, studio: &SettingsBytecode) -> Option<Disorder> {
    disorder_behind(files, studio, Behind::default())
}

fn disorder_behind(
    files: &SettingsBytecode,
    studio: &SettingsBytecode,
    behind: Behind<'_>,
) -> Option<Disorder> {
    let in_place = files.instances.len() == studio.instances.len()
        && (files.instances.par_iter().zip(&studio.instances)).all(|(now, was)| {
            now.settings_id == was.settings_id
                && now.parent_index == was.parent_index
                && now.class_name == was.class_name
        });
    if in_place {
        return None;
    }
    let stood = rows_by_id(&files.instances, &studio.instances);
    let mut last = vec![None; files.instances.len()];
    let mut places = Vec::with_capacity(files.instances.len());
    let mut holders = ahash::AHashSet::new();
    for (row, instance) in files.instances.iter().enumerate() {
        let in_files = || {
            let at = behind
                .files
                .and_then(|rows| rows.get(&instance.settings_id));
            at.copied().unwrap_or(row)
        };
        let place = match stood[row].map(|was| (was, &studio.instances[was])) {
            Some((at, was)) if was.class_name == instance.class_name => {
                let parent = instance.parent_index.and_then(|parent| stood[parent]);
                match parent == was.parent_index {
                    true => (0, at),
                    false => (1, in_files()),
                }
            }
            None if behind.between => (1, in_files()),
            // Another class is another instance, put behind the rest.
            _ => (2, in_files()),
        };
        places.push(place);
        if let Some(parent) = instance.parent_index
            && last[parent].replace(place) > Some(place)
        {
            holders.insert(parent);
        }
    }
    if holders.is_empty() {
        return None;
    }
    let mut last = ahash::AHashMap::new();
    let mut namesakes = false;
    for (instance, place) in files.instances.iter().zip(&places) {
        if let Some(parent) = instance
            .parent_index
            .filter(|parent| holders.contains(parent))
        {
            let before = last.insert((parent, instance.name.as_str()), place);
            namesakes |= before > Some(place);
        }
    }
    Some(Disorder {
        holders,
        places,
        namesakes,
    })
}

fn moved_apart(
    files: &SettingsBytecode,
    studio: &SettingsBytecode,
    behind: Behind<'_>,
) -> Option<(SettingsBytecode, Apart)> {
    let Disorder {
        holders,
        places,
        namesakes,
    } = disorder_behind(files, studio, behind)?;
    let mut order = (0..places.len()).collect::<Vec<_>>();
    order.sort_by_key(|row| places[*row]);
    let parent_of = |row: usize| files.instances[row].parent_index;
    let order = after_their_parents(order.into_iter(), places.len(), parent_of);
    let mut store = files.bare();
    arrange(&mut store, &order)?;
    let holders = (holders.iter())
        .map(|holder| files.instances[*holder].settings_id.as_str())
        .collect::<ahash::AHashSet<_>>();
    let stand_apart = |row: &&SettingsBytecodeInstance| {
        let holder = row.parent_index.map(|holder| &store.instances[holder]);
        holder.is_some_and(|holder| holders.contains(holder.settings_id.as_str()))
    };
    let ids = store.instances.iter().filter(stand_apart);
    let ids = ids.map(|row| row.settings_id.clone()).collect();
    Some((store, Apart { ids, namesakes }))
}

/// The stores whose same-named siblings `studio`, with the ids of the
/// `files`', has in another order, with the instances of either.
fn stores_in_disorder(
    files: &ProjectSnapshot,
    studio: &ProjectSnapshot,
) -> Result<BTreeMap<PathBuf, [Arc<SettingsBytecode>; 2]>> {
    (files.unlike_stores(studio).into_par_iter())
        .filter(|(_, [files, studio])| !same_structure_frame(files, studio))
        .filter_map(|(path, [files, studio])| {
            let read = |store: &[u8]| SettingsBytecode::held_structure(store);
            let pair = read(files).and_then(|files| Ok([files, read(studio)?]));
            let pair = pair.map(|[files, studio]| {
                disorder(&files, &studio)
                    .filter(|disorder| disorder.namesakes)
                    .map(|_| (path.clone(), [files, studio]))
            });
            pair.transpose()
        })
        .collect()
}

/// The stores that a comparison of the `compared` files leaves out, where a
/// reference to one of same-named siblings names it by another place in Studio
/// than in the project at `root`.
pub(super) fn stores_beside(
    root: &Path,
    synced: &SyncedFiles,
    compared: &ProjectSnapshot,
) -> Result<StudiosOrder> {
    let mut beside = StudiosOrder::new();
    for (path, apart) in kept_order(&synced.path)? {
        let file = root.join(&path);
        if !apart.namesakes || compared.entries.contains_key(&path) || !file.is_file() {
            continue;
        }
        let Some(held) = synced.kept(&path) else {
            continue;
        };
        let store = as_kept(&SettingsBytecode::decode_structure(&held)?, &apart);
        let places = places_apart(&SettingsBytecode::read_structure_file(&file)?, &store);
        let store = InStudio {
            store,
            apart,
            places,
        };
        beside.insert(path, store);
    }
    Ok(beside)
}

/// The stores whose order the references and script files of a held copy of
/// Studio go by, wherever that is not the one the copy has them in.
pub(super) type HeldNames = BTreeMap<PathBuf, FileBytes>;

/// Has the references and the script files of `studio` name each instance by
/// the place it has in the files, as those do, or by Studio's in a store that
/// is in no other order there, and answers the script files that this moved, or
/// `None` where all did. What was `captured` goes by Studio's order until then,
/// but for the places the files have no longer, which `gone` names, and the
/// rest by the `held` names. `aligned` is `studio` with the ids of the files',
/// and `order` has the stores that neither of them has.
fn refer_as_the_files(
    files: &ProjectSnapshot,
    aligned: &ProjectSnapshot,
    studio: &mut ProjectSnapshot,
    (captured, held): (impl Fn(&Path) -> bool + Sync, &HeldNames),
    order: &StudiosOrder,
    gone: Places,
) -> Result<Option<Vec<PathBuf>>> {
    let mut stores = stores_in_disorder(files, aligned)?;
    let beside = (order.iter())
        .filter(|(path, _)| !files.entries.contains_key(*path))
        .flat_map(|(_, store)| store.places.iter().cloned().map(told_by_studio));
    let places = (stores.values()).flat_map(|[files, studio]| places_apart(studio, files));
    let by_studio = Places(gone.0.into_iter().chain(places).chain(beside).collect());
    let bytes = |side: &ProjectSnapshot, path: &Path| match side.entries.get(path) {
        Some(SnapshotEntry::File(store)) => Some(store.clone()),
        _ => None,
    };
    for (path, named) in held.iter().filter(|(path, _)| !captured(path)) {
        if let (false, Some(files), Some(stands)) = (
            stores.contains_key(path),
            bytes(files, path),
            bytes(aligned, path),
        ) && !same_structure_frame(&files, named)
        {
            let stands = SettingsBytecode::held_structure(&stands)?;
            stores.insert(path.clone(), [stands.clone(), stands]);
        }
    }
    let (mut by_held, mut moved) = (Places::default(), Vec::new());
    for (path, [wanted, stands]) in &stores {
        let named = match held.get(path) {
            Some(named) => SettingsBytecode::held_structure(named)?,
            None => stands.clone(),
        };
        let places = places_apart(&named, wanted);
        if places.is_empty() && !captured(path) {
            continue;
        }
        by_held.0.extend(places);
        let named = if captured(path) { stands } else { &named };
        let moves = renamed_scripts(aligned, path, [named, wanted])?;
        moved.extend(moves.iter().map(|(from, _)| from.clone()));
        move_files(studio, moves);
    }
    let stores = (studio.entries.par_iter_mut()).filter(|(path, _)| is_store_path(path));
    let referred = stores.map(|(path, entry)| match entry {
        SnapshotEntry::File(store) if captured(path) => by_studio.refer(store),
        SnapshotEntry::File(store) => by_held.refer(store),
        _ => Ok(false),
    });
    let refers = referred.try_reduce(|| false, |one, other| Ok(one | other))?;
    Ok((refers || !moved.is_empty()).then_some(moved))
}

/// Has the `conflicts` that a merge met in the files as they are `standing` in
/// Studio, by the order it has the stores `there` in, name each script by its
/// path in the `files`.
pub(super) fn name_scripts_as_the_files(
    conflicts: &mut [Conflict],
    there: &ProjectSnapshot,
    [standing, files]: [&ProjectSnapshot; 2],
) -> Result<()> {
    let mut moves = BTreeMap::new();
    for path in there.entries.keys() {
        let orders = [standing, files].map(|side| settings_structure(side.entries.get(path)));
        let [Some(stands), Some(files)] = orders else {
            continue;
        };
        moves.extend(renamed_scripts(standing, path, [&*stands?, &*files?])?);
    }
    let names = |path: &Path| {
        let names = path.iter().map(|name| name.to_string_lossy().into_owned());
        names.collect::<Vec<_>>()
    };
    for conflict in conflicts {
        if let Some((from, to)) = moves.get_key_value(Path::new(&conflict.path)) {
            conflict.stands_at(&names(from), &names(to));
        }
    }
    Ok(())
}

fn settings_structure(store: Option<&SnapshotEntry>) -> Option<Result<Arc<SettingsBytecode>>> {
    match store? {
        SnapshotEntry::File(store) => Some(SettingsBytecode::held_structure(store)),
        _ => None,
    }
}

/// The script files of the store at `path` of `side` that are others by the
/// second order of its instances than by the first.
fn renamed_scripts(
    side: &ProjectSnapshot,
    path: &Path,
    orders: [&SettingsBytecode; 2],
) -> Result<Vec<(PathBuf, PathBuf)>> {
    let scripts = scripts_document(side.entries.get(path))?;
    let paths = |like: &SettingsBytecode| {
        let mut ordered = scripts.clone();
        order_reparented_instances_last(&mut ordered, like);
        script_paths_of(&ordered, path)
    };
    let [from, to] = [paths(orders[0])?, paths(orders[1])?];
    let moves = (from.into_iter()).map(|(id, from)| (from, to[&id].clone()));
    Ok(moves.filter(|(from, to)| from != to).collect())
}

/// What Studio held at the `paths` of a push, for its undo: by the names and the
/// order of the `last` sync, which is what the files get back, where `studio`
/// goes by others. That is the order of the `files` where it has namesakes in
/// another, else its own. `aligned` is it with the ids of the files', and the
/// script files that this moves go to the `paths`. `apart` is the order kept
/// beside that sync, and what is `unsaid` stays out of it.
pub(super) fn as_last_synced(
    (last, apart, unsaid): (&SyncedFiles, &KeptOrder, &super::silence::Unsaid),
    [files, aligned, studio]: [&ProjectSnapshot; 3],
    captured: impl Fn(&Path) -> bool,
    paths: &mut HashSet<PathBuf>,
) -> Result<Option<ProjectSnapshot>> {
    let (mut moves, mut places) = (Vec::new(), Places::default());
    let mut stores = Vec::new();
    for path in paths.iter().filter(|path| is_store_path(path)) {
        let (Some(SnapshotEntry::File(there)), Some(SnapshotEntry::File(stands))) =
            (files.entries.get(path), aligned.entries.get(path))
        else {
            continue;
        };
        let known = apart.get(path).is_some_and(|apart| apart.namesakes);
        if !known && (!captured(path) || same_structure_frame(there, stands)) {
            continue;
        }
        let Some(synced) = last.kept(path) else {
            continue;
        };
        let as_synced = same_structure_frame(there, &synced);
        let read = |store: &[u8]| SettingsBytecode::held_structure(store);
        let [there, stands, synced] = [read(there)?, read(stands)?, read(&synced)?];
        let in_disorder = disorder(&there, &stands).is_some_and(|disorder| disorder.namesakes);
        if in_disorder && as_synced || !in_disorder && places_apart(&stands, &synced).is_empty() {
            continue;
        }
        let named = if in_disorder { &there } else { &stands };
        let renamed = renamed_scripts(aligned, path, [named, &synced])?;
        let [from, to] = [named, &synced].map(|like| {
            let mut ordered = stands.bare();
            order_reparented_instances_last(&mut ordered, like);
            ordered
        });
        let moved = places_apart(&from, &to);
        if !moved.is_empty() {
            moves.extend(renamed);
            places.0.extend(moved);
            stores.push((path.clone(), synced));
        }
    }
    if stores.is_empty() && !paths.iter().any(|path| unsaid.contains_key(path)) {
        return Ok(None);
    }
    let held =
        |(path, _): &(&PathBuf, &SnapshotEntry)| !is_store_path(path) || paths.contains(*path);
    let entries = studio.entries.iter().filter(held);
    let entries = entries.map(|(path, entry)| (path.clone(), entry.clone()));
    let mut before = ProjectSnapshot {
        entries: entries.collect(),
    };
    super::silence::leave_unsaid(&mut before, unsaid)?;
    paths.extend(
        moves
            .iter()
            .flat_map(|(from, to)| [from.clone(), to.clone()]),
    );
    move_files(&mut before, moves);
    for (path, synced) in stores {
        if let Some(SnapshotEntry::File(store)) = before.entries.get_mut(&path) {
            *store = in_order(store, &synced)?.into();
        }
    }
    (before.entries.par_iter_mut()).try_for_each(|(path, entry)| match entry {
        SnapshotEntry::File(store) if is_store_path(path) => places.refer(store).map(drop),
        _ => Ok(()),
    })?;
    Ok(Some(before))
}

/// The ids of the files' for the instances of the stores that were `captured`
/// and have same-named siblings in the order kept beside the last `synced`,
/// where what those hold does not speak against it, or that no sync knows, by
/// what they hold. `held` gives the files from before what Studio lacks.
pub(super) fn ids_in_kept_order(
    files: &ProjectSnapshot,
    studio: &ProjectSnapshot,
    synced: &SyncedFiles,
    (captured, held): (
        impl Fn(&Path) -> bool + Sync,
        impl Fn(&Path) -> Option<FileBytes> + Sync,
    ),
) -> Result<HashMap<PathBuf, Vec<String>>> {
    let kept = kept_order(&synced.path)?;
    (files.entries.par_iter())
        .filter(|(path, _)| is_store_path(path) && captured(path))
        .filter_map(|(path, files)| {
            let (SnapshotEntry::File(files), Some(SnapshotEntry::File(studio))) =
                (files, studio.entries.get(path))
            else {
                return None;
            };
            let ids = if synced.hashes.contains_key(path) {
                let apart = kept.get(path).filter(|apart| apart.namesakes)?;
                ids_told_as_kept([files, studio], held(path), apart)
            } else {
                ids_by_contents([held(path).as_ref().unwrap_or(files), studio])
            };
            Some(ids.transpose()?.map(|ids| (path.clone(), ids)))
        })
        .collect()
}

/// Those of the instances of a store that no sync knows, by what they hold,
/// where they have same-named siblings in another order.
fn ids_by_contents([files, studio]: [&[u8]; 2]) -> Result<Option<Vec<String>>> {
    let Some(told) = under_ids_of(files, studio)? else {
        return Ok(None);
    };
    let read = |store: &[u8]| SettingsBytecode::held_structure(store);
    let (files, told) = (read(files)?, read(&told)?);
    let apart = moved_apart(&files, &told, Behind::default()).filter(|(_, apart)| apart.namesakes);
    Ok(apart.map(|_| ids_of(&told)))
}

/// Those of one store: by its instances' places where the files or their last
/// `synced` copy hold the same ones as Studio, and else by what they hold too.
fn ids_told_as_kept(
    [files, studio]: [&[u8]; 2],
    synced: Option<FileBytes>,
    apart: &Apart,
) -> Result<Option<Vec<String>>> {
    let there = SettingsBytecode::held_structure(studio)?;
    for held in [Some(files), synced.as_ref().map(|synced| &synced[..])]
        .into_iter()
        .flatten()
    {
        let read = |rows: &[usize]| decode_rows_with_structure(studio, &there.instances, rows);
        if let Some((fits, ids)) = ids_as_kept(held, (&there, read), apart)? {
            return Ok(fits.then_some(ids));
        }
    }
    let as_kept = as_kept(&*SettingsBytecode::held_structure(files)?, apart);
    let told = under_ids_of(&in_order(files, &as_kept)?, studio)?;
    let told = told.map(|told| SettingsBytecode::held_structure(&told));
    Ok(told.transpose()?.map(|told| ids_of(&told)))
}

/// Studio's stores whose same-named siblings it has in the order kept beside
/// the last `synced`, once `studio` holds them with the ids of the files'.
pub(super) fn stores_in_kept_order(
    files: &ProjectSnapshot,
    studio: &mut ProjectSnapshot,
    synced: &SyncedFiles,
) -> Result<ProjectSnapshot> {
    let mut apart = ProjectSnapshot::default();
    let held = |path: &Path| synced.kept(path);
    for (path, ids) in ids_in_kept_order(files, studio, synced, (|_| true, held))? {
        if let Some(SnapshotEntry::File(store)) = studio.entries.get_mut(&path) {
            *store = with_ids(store, &ids)?.into();
            let store = SnapshotEntry::File(store.clone());
            apart.entries.insert(path, store);
        }
    }
    Ok(apart)
}

/// Has `side`, the files or an earlier copy of them, stand as Studio does: the
/// same-named siblings of the stores `there` in the order of these, and what
/// names them by their places there. `files` has such a store where `side`
/// does not.
pub(super) fn stand_as_studio(
    side: &mut ProjectSnapshot,
    files: &ProjectSnapshot,
    there: &ProjectSnapshot,
) -> Result<()> {
    let stores = there.entries.keys();
    let was = stores.filter_map(|path| {
        let held = side.entries.get(path).or(files.entries.get(path))?;
        Some((path.clone(), held.clone()))
    });
    let was = ProjectSnapshot {
        entries: was.collect(),
    };
    let Some((stands, moved)) = in_order_of_the_files(there, &was)? else {
        return Ok(());
    };
    let captured = (|_: &Path| true, &HeldNames::new());
    refer_as_the_files(
        &stands,
        &was,
        side,
        captured,
        &StudiosOrder::new(),
        Places::default(),
    )?;
    for path in moved {
        if let (Some(SnapshotEntry::File(store)), SnapshotEntry::File(stands)) =
            (side.entries.get_mut(&path), &stands.entries[&path])
        {
            *store = in_order(store, &*SettingsBytecode::held_structure(stands)?)?.into();
        }
    }
    Ok(())
}

/// The row of `here` at the place of each row of `there`, where both have the
/// same places with an instance of one class at each.
fn rows_in_place(here: &SettingsBytecode, there: &SettingsBytecode) -> Option<Vec<usize>> {
    let [ours, theirs] = [here, there].map(settings_children_by_parent);
    let root = |store: &SettingsBytecode| editor_service_root_index(store, store_service(store)?);
    let mut rows = vec![None; there.instances.len()];
    let mut pairs = vec![(root(here)?, root(there)?)];
    while let Some((row, at)) = pairs.pop() {
        let (held, stands) = (&here.instances[row], &there.instances[at]);
        if (&held.name, &held.class_name) != (&stands.name, &stands.class_name)
            || ours[row].len() != theirs[at].len()
        {
            return None;
        }
        rows[at] = Some(row);
        let mut named = ahash::AHashMap::<_, Vec<_>>::new();
        for row in ours[row].iter().rev() {
            let name = here.instances[*row].name.as_str();
            named.entry(name).or_default().push(*row);
        }
        for at in &theirs[at] {
            let row = named.get_mut(there.instances[*at].name.as_str())?.pop()?;
            pairs.push((row, *at));
        }
    }
    rows.into_iter().collect()
}

/// The ids of the files' for the instances of Studio's store `there`, whose
/// rows `read` gives, by the order kept of those that stand `apart`, and
/// whether what they hold does not speak for the files' own order. `None`
/// where the two do not hold the same instances.
fn ids_as_kept(
    files: &[u8],
    (there, read): (
        &SettingsBytecode,
        impl Fn(&[usize]) -> Result<Vec<SettingsBytecodeInstance>>,
    ),
    apart: &Apart,
) -> Result<Option<(bool, Vec<String>)>> {
    let here = SettingsBytecode::held_structure(files)?;
    let service = store_service(&here).unwrap_or_default();
    let kept = as_kept(&here, apart);
    let (in_place, stands) = rayon::join(
        || rows_in_place(&here, there),
        || rows_in_place(&kept, there),
    );
    let (Some(in_place), Some(stands)) = (in_place, stands) else {
        return Ok(None);
    };
    let row_of = rows_by_id(&kept.instances, &here.instances);
    let as_kept = stands.into_iter().filter_map(|row| row_of[row]);
    let as_kept = as_kept.collect::<Vec<_>>();
    let moved = (0..in_place.len()).filter(|at| in_place[*at] != as_kept[*at]);
    let moved = moved.collect::<Vec<_>>();
    let mut rows = moved.iter().map(|at| as_kept[*at]).collect::<Vec<_>>();
    rows.sort_unstable();
    let instances = |rows: &[usize], mut read: Vec<SettingsBytecodeInstance>| {
        canonicalize_instances(&mut read)?;
        anyhow::Ok(rows.iter().copied().zip(read).collect::<HashMap<_, _>>())
    };
    let ours = decode_rows_with_structure(files, &here.instances, &rows)?;
    let (ours, theirs) = (instances(&rows, ours)?, instances(&moved, read(&moved)?)?);
    let alike = |stand: &[usize]| {
        let same =
            |at: &&usize| instance_values_equal(Some(service), &ours[&stand[**at]], &theirs[*at]);
        moved.iter().filter(same).count()
    };
    let ids = (as_kept.iter()).map(|row| here.instances[*row].settings_id.clone());
    let fits = alike(&as_kept) >= alike(&in_place);
    Ok(Some((fits, ids.collect())))
}

/// Puts the siblings of the store at `path` in the stage at `root` in the
/// order that is kept beside the `last` sync, so that a capture that gives
/// `studio` finds each of them at its place.
pub(crate) fn stage_in_kept_order(
    last: &LastSync,
    (root, path): (&Path, &Path),
    studio: impl FnOnce() -> Result<SettingsBytecode>,
) -> Result<()> {
    let state = &last.state;
    let kept = kept_order(state)?.remove(path);
    let kept = kept.filter(|apart| apart.namesakes);
    let Some(apart) = kept.filter(|_| last.knows(path)) else {
        return Ok(());
    };
    let staged = root.join(path);
    let Some(store) = read_file_if_present(&staged)? else {
        return Ok(());
    };
    let files = SettingsBytecode::held_structure(&store)?;
    let Some(order) = in_studios_order(&files, &as_kept(&files, &apart)) else {
        return Ok(());
    };
    let studio = studio()?;
    let read = |rows: &[usize]| {
        Ok(rows
            .iter()
            .map(|row| studio.instances[*row].clone())
            .collect())
    };
    if let Some((false, _)) = ids_as_kept(&store, (&studio, read), &apart)? {
        return Ok(());
    }
    stage_in_order(&staged, &store, order)
}

fn stage_in_order(staged: &Path, store: &[u8], order: InStudio) -> Result<()> {
    let mut ordered = in_order(store, &order.store)?.into();
    Places(order.places.into_iter().collect()).refer(&mut ordered)?;
    write_bytes_if_changed(staged, &ordered)
}

/// The same for a store that no sync knows: what its same-named siblings hold
/// tells the order, and it is kept. Answers whether they stood in another one.
pub(crate) fn stage_by_contents(
    last: &LastSync,
    (root, path): (&Path, &Path),
    studio: &ServiceState,
) -> Result<bool> {
    let staged = root.join(path);
    let Some(store) = read_file_if_present(&staged)?.filter(|_| !last.knows(path)) else {
        return Ok(false);
    };
    let studio = encode_service_settings_binary(studio)?;
    let Some(ids) = ids_under(&store, &studio)? else {
        return Ok(false);
    };
    let read = |store: &[u8]| SettingsBytecode::held_structure(store);
    let mut told = Arc::unwrap_or_clone(read(&studio)?);
    for (instance, id) in told.instances.iter_mut().zip(ids) {
        instance.settings_id = id;
    }
    let order = in_studios_order(&*read(&store)?, &told);
    let Some(order) = order.filter(|order| order.apart.namesakes) else {
        return Ok(false);
    };
    keep_new_order(
        &last.state,
        vec![(path.to_path_buf(), Some(order.apart.clone()))],
    )?;
    stage_in_order(&staged, &store, order)?;
    Ok(true)
}

/// Gives the instances of the store at `path` in the stage at `root` what they
/// held at the `last` sync, by which Studio's are told however the files edited
/// theirs since. Answers whether the files had.
pub(crate) fn stage_as_synced(last: &LastSync, (root, path): (&Path, &Path)) -> Result<bool> {
    let staged = root.join(path);
    let Some(store) = read_file_if_present(&staged)? else {
        return Ok(false);
    };
    let Some(as_synced) = (last.store_at(path))
        .map(|synced| with_values_of(&synced, &store))
        .transpose()?
        .flatten()
    else {
        return Ok(false);
    };
    write_bytes_if_changed(&staged, &as_synced)?;
    Ok(true)
}

/// `studio` with the ids of the files', once it names its instances as those
/// do, and the script files that this moved, or `None` where it named all so
/// before (`refer_as_the_files`).
pub(super) fn aligned_as_the_files(
    files: &ProjectSnapshot,
    studio: &mut ProjectSnapshot,
    kept: impl Fn(&Path) -> Option<Vec<String>> + Sync,
    synced: impl Fn(&Path) -> Option<FileBytes> + Sync,
    named: (impl Fn(&Path) -> bool + Sync, &HeldNames),
    beside: &StudiosOrder,
) -> Result<(ProjectSnapshot, Option<Vec<PathBuf>>)> {
    let aligned = with_the_files_ids(files, studio, (&kept, &synced));
    let gone = places_of_the_gone(files, &aligned, |path| {
        kept(path).and_then(|_| synced(path))
    })?;
    Ok(
        match refer_as_the_files(files, &aligned, studio, named, beside, gone)? {
            Some(moved) => (
                with_the_files_ids(files, studio, (kept, synced)),
                Some(moved),
            ),
            None => (aligned, None),
        },
    )
}

/// The name of the instance at `row`, and the id of the one that holds it.
pub(super) fn named_in(store: &SettingsBytecode, row: usize) -> (&str, Option<&str>) {
    let row = &store.instances[row];
    let holder = row.parent_index.map(|holder| &store.instances[holder]);
    (&row.name, holder.map(|row| row.settings_id.as_str()))
}

/// Where the last `synced` stores had the instances that the files removed,
/// renamed or moved since and `studio`, with their ids, has elsewhere.
fn places_of_the_gone(
    files: &ProjectSnapshot,
    studio: &ProjectSnapshot,
    synced: impl Fn(&Path) -> Option<FileBytes>,
) -> Result<Places> {
    let mut places = Places::default();
    for (path, entry) in &files.entries {
        let (SnapshotEntry::File(files), Some(SnapshotEntry::File(studio)), true) =
            (entry, studio.entries.get(path), is_store_path(path))
        else {
            continue;
        };
        let Some(synced) = synced(path) else {
            continue;
        };
        let read = |store: &[u8]| SettingsBytecode::held_structure(store);
        let [files, studio, synced] = [read(files)?, read(studio)?, read(&synced)?];
        let there = rows_by_id(&studio.instances, &files.instances);
        let (children, mut left) = (settings_children_by_parent(&studio), Vec::new());
        for (row, there) in there.into_iter().enumerate() {
            if there.is_none_or(|there| named_in(&studio, row) != named_in(&files, there)) {
                collect_settings_subtree_preorder(&children, row, &mut left);
            }
        }
        if left.is_empty() {
            continue;
        }
        let left = left.into_iter().collect::<ahash::AHashSet<_>>();
        (places.0).extend(places_apart_of(&studio, &synced, |row| left.contains(&row)));
    }
    Ok(places)
}

/// `studio`, a store, in the order of `files` where it has same-named siblings
/// in another.
pub(super) fn named_as(files: &[u8], studio: &[u8]) -> Result<Option<Vec<u8>>> {
    if same_structure_frame(files, studio) {
        return Ok(None);
    }
    let read = |store: &[u8]| SettingsBytecode::held_structure(store);
    let (files, stands) = (read(files)?, read(studio)?);
    let apart = disorder(&files, &stands).filter(|disorder| disorder.namesakes);
    apart.map(|_| in_order(studio, &files)).transpose()
}

/// Moves each file from its first path to its second, with the folders that
/// these take.
fn move_files(side: &mut ProjectSnapshot, moves: Vec<(PathBuf, PathBuf)>) {
    let entries = &mut side.entries;
    let texts = (moves.iter())
        .map(|(from, _)| entries.remove(from))
        .collect::<Vec<_>>();
    for ((_, to), text) in moves.iter().zip(texts) {
        entries.extend(text.map(|text| (to.clone(), text)));
        for folder in to.ancestors().skip(1) {
            if entries.contains_key(folder) {
                break;
            }
            entries.insert(folder.into(), SnapshotEntry::Directory);
        }
    }
    for (from, _) in &moves {
        for folder in from.ancestors().skip(1) {
            if entries.below(folder).next().is_some() {
                break;
            }
            entries.remove(folder);
        }
    }
}

/// `studio`, whose references and script files name instances as the `files`
/// do (`refer_as_the_files`), with the stores that it has in another order put
/// in that of the files, and those stores.
pub(super) fn in_order_of_the_files(
    files: &ProjectSnapshot,
    studio: &ProjectSnapshot,
) -> Result<Option<(ProjectSnapshot, HashSet<PathBuf>)>> {
    let stores = stores_in_disorder(files, studio)?;
    if stores.is_empty() {
        return Ok(None);
    }
    let mut ordered = studio.clone();
    for (path, [files, _]) in &stores {
        let Some(SnapshotEntry::File(store)) = ordered.entries.get_mut(path) else {
            continue;
        };
        *store = in_order(store, files)?.into();
    }
    Ok(Some((ordered, stores.into_keys().collect())))
}

/// `store` with its instances in the order they have in `like`.
fn in_order(store: &[u8], like: &SettingsBytecode) -> Result<Vec<u8>> {
    let structure = SettingsBytecode::held_structure(store)?;
    store_changed(store, &structure, &[], |document| {
        order_reparented_instances_last(document, like);
        Ok(())
    })
}

/// `refer_as_the_files` for what Studio holds after a push of `sent`, which
/// left it in `order`.
pub(super) fn refer_as_sent(
    order: &StudiosOrder,
    sent: &ProjectSnapshot,
    studio: &mut ProjectSnapshot,
) -> Result<()> {
    if order.values().any(|store| store.apart.namesakes) {
        let aligned = with_the_files_ids(sent, studio, (|_| None, |_| None));
        let captured = (|_: &Path| true, &HeldNames::new());
        refer_as_the_files(sent, &aligned, studio, captured, order, Places::default())?;
    }
    Ok(())
}

/// Whether `value` refers to one of the `places`, whose other place it names
/// from then on.
fn refer_by(value: &mut Value, places: &Places) -> bool {
    let mut refers = false;
    for_each_reference_mut(value, &mut |reference| {
        if let Some(place) = places.of(reference) {
            reference.insert("pathOrdinals".into(), json!(place));
            refers = true;
        }
    });
    refers
}

/// Has `changes`, which the files made, name each instance by the place it has
/// in Studio.
pub(super) fn name_in_order(changes: &mut EditorChangeSet, order: &StudiosOrder) {
    if order.is_empty() {
        return;
    }
    let places = order.values().flat_map(|store| store.places.clone());
    let places = Places(places.collect());
    let upserts = (changes.instance_changes.iter_mut())
        .filter(|change| change.mode == "upsertInstances")
        .flat_map(|change| &mut change.instances);
    for row in upserts {
        places.stand(&row.path_segments, &mut row.path_ordinals);
    }
    for change in &mut changes.source_changes {
        places.stand(&change.path_segments, &mut change.path_ordinals);
    }
    for change in &mut changes.geometry_readbacks {
        places.stand(&change.path_segments, &mut change.path_ordinals);
    }
    for change in &mut changes.property_changes {
        places.name(change);
    }
    changes.places = places;
}

/// Puts the instances of each store of `held` in `order`, and answers what
/// `held` had there, which is what the files hold.
pub(super) fn stand_in_order(
    held: &mut ProjectSnapshot,
    order: &StudiosOrder,
) -> Result<PathMap<Option<SnapshotEntry>>> {
    let mut files = PathMap::new();
    for (path, order) in order {
        let Some(SnapshotEntry::File(store)) = held.entries.get(path) else {
            continue;
        };
        let ordered = in_order(store, &order.store)?;
        let was = (held.entries).insert(path.clone(), SnapshotEntry::file(ordered));
        files.insert(path.clone(), was);
    }
    Ok(files)
}

/// `now`, the instances of the store at `path` that Studio held as `was`, as
/// they stand there once it `took` that, and which of them stand apart: what
/// moved is behind its siblings in the order of the rows in the `files` with
/// what came between it, or behind it for a push, but for what jumped.
fn stands_after(
    [was, now]: [&SettingsBytecode; 2],
    files: Option<&ahash::AHashMap<String, usize>>,
    (path, took): (&Path, &Took),
) -> Option<(SettingsBytecode, Apart)> {
    let jumped = took.jumped(path, was);
    let between = took.edit;
    let stands = moved_apart(now, was, Behind { between, files });
    if jumped.is_empty() {
        return stands;
    }
    let mut stands = stands.map_or_else(|| now.bare(), |(stands, _)| stands);
    put_at_numbers(&mut stands, &jumped);
    moved_apart(now, &stands, Behind::default())
}

/// Has what Studio held of each store that a push `prepared` stand in the
/// `kept` order.
pub(super) fn stand_as_kept(
    prepared: &mut HashMap<PathBuf, PreparedEditorSettingsChange>,
    kept: &KeptOrder,
) {
    for (path, apart) in kept {
        if let Some(PreparedEditorSettingsChange { previous, .. }) = prepared.get_mut(path) {
            let stands = as_kept(previous, apart);
            order_reparented_instances_last(previous, &stands);
        }
    }
}

/// The stores of `synced`, which both sides hold, in the `kept` order.
pub(super) fn stores_as_kept(synced: &ProjectSnapshot, kept: &KeptOrder) -> Result<StudiosOrder> {
    let mut stores = StudiosOrder::new();
    for (path, apart) in kept.iter().filter(|(_, apart)| apart.namesakes) {
        if let Some(SnapshotEntry::File(store)) = synced.entries.get(path) {
            let files = SettingsBytecode::held_structure(store)?;
            let order = in_studios_order(&files, &as_kept(&files, apart));
            stores.extend(order.map(|order| (path.clone(), order)));
        }
    }
    Ok(stores)
}

/// Keeps `order`, in which Studio takes a push of the `files` over the `synced`
/// ones, which stood there as `kept`, with what jumped as it `took` that. The
/// push sent the instances of the stores that it `placed`.
pub(super) fn keep_order_pushed(
    state: &Path,
    (order, kept): (StudiosOrder, &KeptOrder),
    [files, synced]: [&ProjectSnapshot; 2],
    placed: impl Fn(&Path) -> bool,
    took: &Took,
) -> Result<()> {
    let stores = (synced.entries.iter()).filter(|(path, _)| placed(path) && is_store_path(path));
    let mut studio = ProjectSnapshot {
        entries: (stores.map(|(path, store)| (path.clone(), store.clone()))).collect(),
    };
    if !took.jumps.is_empty() {
        let stood = stores_as_kept(&studio, kept)?;
        stand_in_order(&mut studio, &stood)?;
    }
    keep_order_taken(state, order, [files, &studio], took).map(drop)
}

/// Keeps `order`, in which Studio, which held `studio`, takes a push of the
/// `files`, at `state` with what jumped as it `took` that, and gives it.
pub(super) fn keep_order_taken(
    state: &Path,
    mut order: StudiosOrder,
    [files, studio]: [&ProjectSnapshot; 2],
    took: &Took,
) -> Result<StudiosOrder> {
    let stores = files.entries.iter().filter(|_| !took.jumps.is_empty());
    for (path, files) in stores {
        let (SnapshotEntry::File(files), Some(SnapshotEntry::File(studio)), true) =
            (files, studio.entries.get(path), is_store_path(path))
        else {
            continue;
        };
        let read = |store: &[u8]| SettingsBytecode::held_structure(store);
        let jumped = took.jumped(path, &*read(studio)?);
        if jumped.is_empty() {
            continue;
        }
        let files = read(files)?;
        let mut stands = (order.get(path)).map_or_else(|| files.bare(), |order| order.store.bare());
        put_at_numbers(&mut stands, &jumped);
        match in_studios_order(&files, &stands) {
            Some(stands) => drop(order.insert(path.clone(), stands)),
            None => drop(order.remove(path)),
        }
    }
    keep_order(state, &order, |path| studio.entries.contains_key(path))?;
    Ok(order)
}

/// `now`, the store at `path` as Studio holds it once it `took` what made it of
/// `was`, in the order it has there where that is another (`stands_after`). The
/// `files` are given by their rows where their order is not that of `now`.
pub(super) fn stood_behind(
    [was, now]: [&[u8]; 2],
    files: Option<&ahash::AHashMap<String, usize>>,
    at: (&Path, &Took),
) -> Result<Option<Vec<u8>>> {
    if same_structure_frame(was, now) {
        return Ok(None);
    }
    let read = |store: &[u8]| SettingsBytecode::held_structure(store);
    let (then, stands) = rayon::join(|| read(was), || read(now));
    let (then, stands) = (then?, stands?);
    let order = stands_after([&then, &stands], files, at);
    order.map(|(order, _)| in_order(now, &order)).transpose()
}

/// The siblings of each store of `StudiosOrder` that stand apart. A pull that
/// leaves such a store as it is tells by them which instance of it Studio's
/// references name.
pub(crate) type KeptOrder = BTreeMap<PathBuf, Apart>;

/// How the siblings of the stores that a command changed stand in Studio now.
type NewOrder = Vec<(PathBuf, Option<Apart>)>;

/// The instances of the stores that a command changed, before and after it.
pub(crate) type Changed = Vec<(PathBuf, [Arc<SettingsBytecode>; 2])>;

/// The file for it, beside the last sync whose state is at `state`.
fn order_file(state: &Path) -> PathBuf {
    state.with_extension("order.rmp")
}

pub(crate) fn kept_order(state: &Path) -> Result<KeptOrder> {
    let kept = read_file_if_present(&order_file(state))?;
    Ok(kept.map_or_else(Default::default, |kept| {
        rmp_serde::from_slice(&kept).unwrap_or_default()
    }))
}

/// Those of them that have same-named siblings in another order.
pub(super) fn kept_namesakes(state: &Path) -> Result<KeptOrder> {
    let mut kept = kept_order(state)?;
    kept.retain(|_, apart| apart.namesakes);
    Ok(kept)
}

/// The places in the files of the last sync of those siblings, by the ones
/// Studio has them at.
pub(super) fn places_at_sync(synced: &SyncedFiles) -> Result<Places> {
    let mut places = Places::default();
    for (path, apart) in kept_namesakes(&synced.path)? {
        if let Some(store) = synced.kept(&path) {
            let files = SettingsBytecode::decode_structure(&store)?;
            let stands = as_kept(&files, &apart);
            places.0.extend(places_apart(&stands, &files));
        }
    }
    Ok(places)
}

/// Keeps `order` of the stores that were `compared`.
pub(crate) fn keep_order(
    state: &Path,
    order: &StudiosOrder,
    compared: impl Fn(&Path) -> bool,
) -> Result<()> {
    keep_changed_order(state, |kept| {
        kept.retain(|path, _| !compared(path));
        kept.extend((order.iter()).map(|(path, store)| (path.clone(), store.apart.clone())));
    })
}

/// Keeps `order` of its stores.
pub(super) fn keep_new_order(state: &Path, order: NewOrder) -> Result<()> {
    if order.is_empty() {
        return Ok(());
    }
    keep_changed_order(state, |kept| {
        for (path, apart) in order {
            match apart {
                Some(apart) => drop(kept.insert(path, apart)),
                None => drop(kept.remove(&path)),
            }
        }
    })
}

/// Keeps how the siblings of the `changed` stores stand in Studio once it
/// `took` that, beside the last sync at `state`.
pub(super) fn keep_order_after(state: &Path, changed: &Changed, took: &Took) -> Result<()> {
    if changed.is_empty() {
        return Ok(());
    }
    let kept = kept_order(state)?;
    let order = changed.iter().map(|(path, [was, now])| {
        let stood = kept.get(path).map(|apart| as_kept(was, apart));
        let stood = stood.as_ref().unwrap_or(was);
        let stands = stands_after([stood, now], None, (path, took));
        (path.clone(), stands.map(|(_, apart)| apart))
    });
    keep_new_order(state, order.collect())
}

fn keep_changed_order(state: &Path, change: impl FnOnce(&mut KeptOrder)) -> Result<()> {
    /// A pull reads several stores at once.
    static CHANGING: Mutex<()> = Mutex::new(());
    let _changing = CHANGING.lock_recover();
    let before = kept_order(state)?;
    let mut kept = before.clone();
    change(&mut kept);
    if kept == before {
        return Ok(());
    }
    if kept.is_empty() {
        return Ok(fs::remove_file(order_file(state))?);
    }
    atomic_write_file(&order_file(state), &rmp_serde::to_vec(&kept)?)
}

/// The places Studio's instances have in the stores of the project at `root`
/// that are in another `order` there and not `pulled`.
pub(crate) fn places_in_files(
    root: &Path,
    order: &KeptOrder,
    pulled: impl Fn(&Path) -> bool,
) -> Result<Places> {
    let order = still_in_order(root, order, |path| !pulled(path), |_| Ok(None))?;
    let places = order.into_values().flat_map(|store| store.places);
    Ok(Places(places.map(told_by_studio).collect()))
}

/// `name_in_order` for `changes` of the project at `root` that were not
/// compared with Studio, by the last sync at `state` and the order kept beside
/// it. What the push makes, all but the `edited` instances, comes behind its
/// siblings there.
pub(crate) fn name_in_kept_order(
    changes: &mut EditorChangeSet,
    root: &Path,
    state: &Path,
    edited: &[crate::editor::types::EditedValues],
) -> Result<()> {
    let edited = crate::editor::types::EditedValues::names_by_id(edited);
    let is_new = |row: &crate::editor::types::EditorInstanceDescriptor| {
        !row.anchor_only && row.ambiguous_siblings && !edited.contains_key(row.settings_id.as_str())
    };
    let mut kept = kept_order(state)?;
    let mut held = BTreeMap::new();
    let mut synced = None;
    for change in &mut changes.instance_changes {
        let rows = &change.instances;
        if change.mode != "upsertInstances"
            || !rows.iter().any(is_new)
            || !(rows.iter()).any(|row| row.anchor_only && row.ambiguous_siblings)
        {
            continue;
        }
        let synced = synced.get_or_insert_with(|| last_synced_files(state));
        let Some((path, store)) =
            (synced.as_ref()).and_then(|files| files.store_of(&change.service))
        else {
            continue;
        };
        let store = SettingsBytecode::decode_structure(&store)?;
        // The rows go in several requests, and only the first of them knows
        // which instances there are others'.
        if change.instances.len() > crate::studio::native::editor::INSTANCE_BATCH_SIZE {
            let known = (store.instances.iter())
                .map(|row| row.settings_id.as_str())
                .collect::<ahash::AHashSet<_>>();
            for row in &mut change.instances {
                row.recreate |= is_new(row) && !known.contains(row.settings_id.as_str());
            }
        }
        kept.entry(path.clone()).or_default();
        held.insert(path, store);
    }
    let order = still_in_order(root, &kept, |_| true, |path| Ok(held.remove(path)))?;
    name_in_order(changes, &order);
    Ok(())
}

/// Has the targets a chunk is `given`, named as in the files of the last sync,
/// name each instance by its place in Studio. Those of the services in
/// `astray`, which the files have moved or renamed since, get their names of
/// then too. Gives the ids of all that it looked up and that sync had.
pub(crate) fn place_targets(
    given: &mut Value,
    synced: &SyncedFiles,
    astray: &BTreeSet<String>,
) -> Result<BTreeSet<String>> {
    let kept = kept_namesakes(&synced.path)?;
    if kept.is_empty() && astray.is_empty() {
        return Ok(BTreeSet::new());
    }
    let mut asked = BTreeMap::<String, ahash::AHashSet<String>>::new();
    each_target(given, &mut |names, _, id| {
        if let Some(service) = names[0].as_str() {
            let ids = asked.entry(service.to_owned()).or_default();
            ids.insert(id.to_owned());
        }
    });
    let mut places = ahash::AHashMap::new();
    for (service, ids) in asked {
        let Some((path, store)) = synced.store_of(&service) else {
            continue;
        };
        let apart = kept.get(&path);
        if apart.is_none() && !astray.contains(&service) {
            continue;
        }
        let mut studio = SettingsBytecode::held_structure(&store)?;
        let asked = |store: &SettingsBytecode| {
            let rows = store.instances.iter().enumerate();
            rows.filter(|(_, row)| ids.contains(&row.settings_id))
                .map(|(row, _)| row)
                .collect::<Vec<_>>()
        };
        let mut rows = asked(&studio);
        // An instance alone under its name is the first of it in any order.
        let apart = apart.filter(|_| common_state::among_namesakes(&studio, &rows, |_| true));
        if let Some(apart) = apart {
            studio = Arc::new(as_kept(&studio, apart));
            rows = asked(&studio);
        }
        for (row, path) in build_editor_instance_paths_for_indices(&studio, &service, &rows) {
            let id = studio.instances[row].settings_id.clone();
            let place = (json!(path.path_segments), json!(path.path_ordinals));
            places.insert((service.clone(), id), place);
        }
    }
    each_target(given, &mut |names, ordinals, id| {
        let service = names[0].as_str().unwrap_or_default().to_owned();
        let service = service.as_str();
        if let Some((segments, there)) = places.get(&(service.to_owned(), id.to_owned()))
            && (segments == names || astray.contains(service))
        {
            names.clone_from(segments);
            ordinals.clone_from(there);
        }
    });
    Ok(places.into_keys().map(|(_, id)| id).collect())
}

/// The targets in `given` that `given_target` made of stored instances: their
/// names, ordinals and ids.
fn each_target(given: &mut Value, see: &mut impl FnMut(&mut Value, &mut Value, &str)) {
    match given.as_array_mut().map(Vec::as_mut_slice) {
        Some([names, ordinals, Value::String(id)]) if names.is_array() && ordinals.is_array() => {
            see(names, ordinals, id);
        }
        Some(rows) => rows.iter_mut().for_each(|row| each_target(row, see)),
        None => {}
    }
}

/// The `wanted` stores of the project at `root` as Studio has them in `order`.
/// It holds what is `held` of a store, or else what the files have.
fn still_in_order(
    root: &Path,
    order: &KeptOrder,
    wanted: impl Fn(&Path) -> bool,
    mut held: impl FnMut(&Path) -> Result<Option<SettingsBytecode>>,
) -> Result<StudiosOrder> {
    let mut stores = StudiosOrder::new();
    for (path, apart) in order.iter().filter(|(path, _)| wanted(path)) {
        let store = root.join(path);
        if !store.is_file() {
            continue;
        }
        let files = SettingsBytecode::read_structure_file(&store)?;
        let studio = as_kept(held(path)?.as_ref().unwrap_or(&files), apart);
        stores.extend(in_studios_order(&files, &studio).map(|studio| (path.clone(), studio)));
    }
    Ok(stores)
}

/// The instances of `files` as Studio has them, with the siblings that stand
/// `apart` in their order.
fn as_kept(files: &SettingsBytecode, apart: &Apart) -> SettingsBytecode {
    let at = (apart.ids.iter().enumerate())
        .map(|(at, id)| (id.as_str(), at))
        .collect::<ahash::AHashMap<_, _>>();
    let known = (0..files.instances.len())
        .filter(|row| at.contains_key(files.instances[*row].settings_id.as_str()))
        .collect::<Vec<_>>();
    let mut in_order = known.clone();
    in_order.sort_by_key(|row| at[files.instances[*row].settings_id.as_str()]);
    let mut stands = (0..files.instances.len()).collect::<Vec<_>>();
    for (row, stood) in known.into_iter().zip(in_order) {
        stands[stood] = row;
    }
    restood(files, &stands)
}

/// `store` with each of its rows at the place that `stands` has for it.
fn restood(store: &SettingsBytecode, stands: &[usize]) -> SettingsBytecode {
    let mut restood = store.bare();
    for (row, instance) in store.instances.iter().enumerate() {
        let parent_index = instance.parent_index.map(|parent| stands[parent]);
        restood.instances[stands[row]] = SettingsBytecodeInstance {
            parent_index,
            ..instance.bare()
        };
    }
    restood
}

/// Only their order tells two scripts of one name and kind without anything in
/// them, and Studio puts a new one behind.
#[test]
fn a_script_that_studio_cannot_tell_from_the_one_beside_it_is_refused() {
    let holds = |files: &[&str]| {
        let mut held = ProjectSnapshot::default();
        for file in files {
            let text = match *file {
                "src/T/default.project.json" => r#"{"tree":{"$path":"main.luau"}}"#,
                "src/T/default.project.jsonc" => r#"{"tree":{"$path":"./x/../lib"}}"#,
                _ => "return 1",
            };
            let text = SnapshotEntry::file(text.as_bytes().to_vec());
            held.entries.insert(PathBuf::from(file), text);
        }
        held
    };
    let (alone, own, below) = ("src/T.luau", "src/T/init.luau", "src/T/In.luau");
    let (one, main) = ("src/T/default.project.json", "src/T/main.luau");
    let (folder, lib) = ("src/T/default.project.jsonc", "src/T/lib/init.luau");
    for (files, studio, is_refused) in [
        (&[alone, own][..], &[alone][..], true),
        (&["src/T.lua", own], &["src/T.lua"], true),
        (&[alone, own], &[alone, own], false),
        (&[alone, own], &[own], false),
        (&[alone, own], &[], false),
        (&[alone, own, below], &[alone], false),
        (&[alone, "src/T/init.server.luau"], &[alone], false),
        (&[own], &[alone], false),
        (&[alone, one, main], &[alone], true),
        (&[alone, one, main], &[one, main], false),
        (&[alone, one, main], &[alone, one], true),
        (&[alone, one, main], &[], false),
        (&[alone, one, main], &[alone, one, main], false),
        (&["src/T.server.luau", one, main], &[one, main], false),
        (&[one, main], &[], false),
        (&[alone, folder, lib], &[alone], true),
        (&[alone, folder, lib], &[folder, lib], false),
        (&[alone, folder, lib, "src/T/lib/In.luau"], &[alone], false),
    ] {
        let case = format!("{files:?} {studio:?}");
        let (files, studio) = (holds(files), holds(studio));
        let root = crate::tests::support::temp_dir("alike-sent");
        for (path, entry) in &files.entries {
            if let SnapshotEntry::File(text) = entry {
                fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
                fs::write(root.join(path), &text[..]).unwrap();
            }
        }
        let found = || {
            let sent = files.entries.keys().map(PathBuf::as_path);
            let sent = refuse_alike_sent(&root, sent, |path| studio.entries.contains_key(path));
            [refuse_alike(&root, &files, &studio), sent].map(|found| found.is_err())
        };
        // Without Rojo's file the two are one script.
        assert_eq!(found(), [false; 2], "{case}");
        let tree = r#"{"name":"x","tree":{"$className":"DataModel"}}"#;
        fs::write(root.join("default.project.json"), tree).unwrap();
        config::load_project(None, Some(&root)).unwrap();
        assert_eq!(found(), [is_refused; 2], "{case}");
    }
}

#[test]
fn a_change_names_an_instance_by_its_place_in_studio() {
    let row = |id: &str, class: &str, parent| {
        SettingsBytecodeInstance::new(id.into(), "Same".into(), class.into(), parent)
    };
    let mut root = row("root", "ServerStorage", None);
    root.name = "ServerStorage".into();
    let store = |twins: &[&str]| {
        let twins = twins.iter().map(|id| row(id, "ModuleScript", Some(0)));
        let version = SETTINGS_BINARY_VERSION;
        let instances = std::iter::once(root.clone()).chain(twins).collect();
        SettingsBytecode { version, instances }
    };
    let files = store(&["first", "second", "third"]);
    let studio = in_studios_order(&files, &store(&["first", "third", "second"]));
    let order = BTreeMap::from([("instances/ServerStorage.renium".into(), studio.unwrap())]);
    let mut changes = EditorChangeSet::default();
    let segments = vec!["ServerStorage".to_string(), "Same".to_string()];
    changes
        .source_changes
        .push(crate::editor::types::EditorSourceChange {
            service: "ServerStorage".into(),
            settings_id: None,
            path_segments: segments.clone(),
            path_ordinals: vec![1, 2],
            class_name: "ModuleScript".into(),
            source: Some("return 2".into()),
            deleted: false,
        });
    let link = json!({ "_type": "Ref", "pathSegments": segments, "pathOrdinals": [1, 3] });
    changes.property_changes.push(EditorPropertyChange {
        service: "Workspace".into(),
        settings_id: Some("link".into()),
        path_ordinals: vec![1, 1],
        properties: Map::from_iter([("Value".into(), link)]),
        ..EditorPropertyChange::default()
    });
    let folder = crate::tests::support::temp_dir("kept-order");
    let state = pull_state_path(&folder, "pair");
    let mut targeted = EditorChangeSet {
        source_changes: changes.source_changes.clone(),
        ..EditorChangeSet::default()
    };
    fs::create_dir_all(state.parent().unwrap()).unwrap();
    keep_order(&state, &order, |_| true).unwrap();
    let path = PathBuf::from("instances/ServerStorage.renium");
    let written = folder.join(&path);
    fs::create_dir_all(written.parent().unwrap()).unwrap();
    files.write_file(&written).unwrap();
    name_in_order(&mut changes, &order);
    name_in_kept_order(&mut targeted, &folder, &state, &[]).unwrap();
    assert_eq!(targeted.source_changes[0].path_ordinals, [1, 3]);
    assert_eq!(changes.source_changes[0].path_ordinals, [1, 3]);
    let link = &changes.property_changes[0];
    assert_eq!(link.path_ordinals, [1, 1]);
    assert_eq!(link.properties["Value"]["pathOrdinals"], json!([1, 2]));

    // One that the files put before its siblings comes behind them in Studio.
    let sent = std::slice::from_ref(&path);
    let hashes = crate::snapshot::export::collect_publish_hashes(&folder, sent).unwrap();
    let synced = SyncedFiles {
        path: state.clone(),
        ..Default::default()
    };
    let synced = synced.remember(sent, &[], &hashes, PathMap::new()).unwrap();
    let now = ["new", "first", "second", "third"];
    store(&now).write_file(&written).unwrap();
    let rows = (now.iter().enumerate()).map(|(at, id)| {
        let mut row = crate::editor::types::EditorInstanceDescriptor {
            settings_id: (*id).into(),
            path_segments: segments.clone(),
            path_ordinals: vec![1, at + 1],
            ambiguous_siblings: true,
            ..Default::default()
        };
        row.anchor_only = *id != "new";
        row
    });
    let mut made = EditorChangeSet::default();
    made.instance_changes.push(EditorInstanceChange {
        mode: "upsertInstances".into(),
        service: "ServerStorage".into(),
        allow_deletes: false,
        instances: rows.collect(),
        preserve_instances: Vec::new(),
    });
    name_in_kept_order(&mut made, &folder, &state, &[]).unwrap();
    let rows = made.instance_changes[0].instances.iter();
    let places = rows.map(|row| row.path_ordinals[1]).collect::<Vec<_>>();
    assert_eq!(places, [4, 1, 3, 2]);

    let mut import = crate::editor::sync::sync_tests::replacement_fixture();
    import.groups[0].additive = true;
    let root = crate::editor::types::EditorBinaryRootPath {
        path_segments: segments.clone(),
        path_ordinals: vec![1, 1],
    };
    import.groups[0].root_paths.push(root);
    let key =
        |ordinals: &[usize]| crate::bytecode::edit::instance_path_parts_key(&segments, ordinals);
    let names = std::collections::HashSet::from(["Source".to_owned()]);
    import.post_apply_properties_by_path = HashMap::from([(key(&[1, 1]), names)]);
    assert!(import.imports_path("ServerStorage", &segments, &[1, 1]));
    made.places.name_import(&mut import);
    assert!(import.imports_path("ServerStorage", &segments, &[1, 4]));
    assert!(!import.imports_path("ServerStorage", &segments, &[1, 1]));
    assert!(
        import
            .post_apply_properties_by_path
            .contains_key(&key(&[1, 4]))
    );

    // A chunk is given the places of the files, and the ids beside them.
    let target = |ordinal: usize, id: &str| json!([segments, [1, ordinal], id]);
    let mut given = json!([
        [target(2, "second"), target(3, "third")],
        [[target(1, "new"), 7]]
    ]);
    place_targets(&mut given, &synced, &BTreeSet::new()).unwrap();
    let expected = json!([
        [target(3, "second"), target(2, "third")],
        [[target(1, "new"), 7]]
    ]);
    assert_eq!(given, expected);
    // One that the files renamed since goes by its name of the last sync.
    let renamed = |id: &str| json!([["ServerStorage", "Renamed"], [1, 1], id]);
    let mut given = json!([[renamed("second"), renamed("new")]]);
    let astray = BTreeSet::from(["ServerStorage".to_string()]);
    let known = place_targets(&mut given, &synced, &astray).unwrap();
    assert_eq!(given, json!([[target(3, "second"), renamed("new")]]));
    assert_eq!(known, BTreeSet::from(["second".to_string()]));
}

/// A store that is staged in Studio's order, whose references go on naming the
/// same instances.
#[test]
fn a_store_is_staged_as_its_instances_stand_in_studio() -> Result<()> {
    let store = |twins: [&str; 2], link: usize| {
        let row = |id: &str, name: &str, class: &str, parent| {
            SettingsBytecodeInstance::new(id.into(), name.into(), class.into(), parent)
        };
        let mut instances = vec![row("root", "Workspace", "Workspace", None)];
        instances.extend(twins.map(|id| row(id, "Same", "Folder", Some(0))));
        let mut value = row("link", "Link", "ObjectValue", Some(0));
        let to = json!({ "_type": "Ref", "pathSegments": ["Workspace", "Same"], "pathOrdinals": [1, link] });
        value.properties.insert("Value".into(), to);
        instances.push(value);
        let version = SETTINGS_BINARY_VERSION;
        SettingsBytecode { version, instances }
    };
    let (files, studio) = (store(["a", "b"], 2), store(["b", "a"], 1));
    let staged = crate::tests::support::temp_dir("staged-order").join("Workspace.renium");
    let order = in_studios_order(&files, &studio).unwrap();
    stage_in_order(&staged, &encode_settings_bytecode(&files)?, order)?;
    let staged = SettingsBytecode::read_file(&staged)?;
    let ids = staged.instances.iter().map(|one| &*one.settings_id);
    assert_eq!(ids.collect::<Vec<_>>(), ["root", "b", "a", "link"]);
    let studio = decode_settings_bytecode(&encode_settings_bytecode(&studio)?)?;
    assert_eq!(
        staged.instances[3].properties,
        studio.instances[3].properties
    );
    Ok(())
}

/// An instance has other ordinals by its own place among its namesakes, by that
/// of one above it, and by a move to a namesake of its parent.
#[test]
fn places_differ_by_the_siblings_of_a_whole_lineage() {
    let store = |rows: &[(&str, usize)]| {
        let mut instances = vec![SettingsBytecodeInstance::new(
            "root".into(),
            "Workspace".into(),
            "Workspace".into(),
            None,
        )];
        instances.extend(rows.iter().map(|(id, parent)| {
            let name = if *parent == 0 { "Same" } else { "Child" };
            SettingsBytecodeInstance::new((*id).into(), name.into(), "Folder".into(), Some(*parent))
        }));
        let version = SETTINGS_BINARY_VERSION;
        SettingsBytecode { version, instances }
    };
    let from = store(&[("1", 0), ("2", 0), ("in 1", 1), ("in 2", 2)]);
    let place = |ordinals: &[usize], others: &[usize]| {
        let segments = ["Workspace", "Same", "Child"].iter().take(ordinals.len());
        let segments = segments.map(|name| (*name).to_string()).collect();
        ((segments, ordinals.to_vec()), others.to_vec())
    };
    for (to, expected) in [
        (vec![("1", 0), ("2", 0), ("in 2", 2), ("in 1", 1)], vec![]),
        (
            vec![("2", 0), ("in 2", 1)],
            vec![place(&[1, 2], &[1, 1]), place(&[1, 2, 1], &[1, 1, 1])],
        ),
        (
            vec![("1", 0), ("2", 0), ("in 1", 2)],
            vec![place(&[1, 1, 1], &[1, 2, 1])],
        ),
    ] {
        let mut apart = places_apart(&from, &store(&to));
        apart.sort();
        assert_eq!(apart, expected);
    }
}

/// Studio has what comes back behind its siblings, also behind one that gets
/// the same name later.
#[test]
fn what_a_push_brings_back_stands_last_in_studio() {
    let path = PathBuf::from("instances/Workspace.renium");
    let store = |rows: &[(&str, &str)]| {
        let mut root = SettingsBytecodeInstance::new(
            "root".into(),
            "Workspace".into(),
            "Workspace".into(),
            None,
        );
        root.properties.insert("Gravity".into(), json!(1.0));
        let rows = rows.iter().map(|(id, name)| {
            SettingsBytecodeInstance::new((*id).into(), (*name).into(), "Folder".into(), Some(0))
        });
        let instances = std::iter::once(root).chain(rows).collect();
        let version = SETTINGS_BINARY_VERSION;
        encode_settings_bytecode(&SettingsBytecode { version, instances }).unwrap()
    };
    let side = |store: &[u8]| ProjectSnapshot {
        entries: [(path.clone(), SnapshotEntry::file(store.to_vec()))].into(),
    };
    let ids = |side: &ProjectSnapshot| match &side.entries[&path] {
        SnapshotEntry::File(store) => (SettingsBytecode::decode_structure(store).unwrap())
            .instances
            .into_iter()
            .skip(1)
            .map(|row| row.settings_id)
            .collect::<Vec<_>>(),
        _ => unreachable!(),
    };
    let state = crate::tests::support::temp_dir("new-order").join("pair.pull.rmp");
    let mut was = store(&[("1", "Same"), ("2", "Same"), ("3", "Other")]);
    let (mut studio, mut left) = (side(&was), LeftAlone::default());
    for (rows, stands, namesakes) in [
        (vec![("2", "Same"), ("3", "Other")], vec!["2", "3"], false),
        (
            vec![("1", "Same"), ("2", "Same"), ("3", "Other")],
            vec!["2", "3", "1"],
            true,
        ),
        (
            vec![("1", "Same"), ("2", "Two"), ("3", "Other")],
            vec!["2", "3", "1"],
            false,
        ),
        (
            vec![("1", "Same"), ("2", "Two"), ("3", "Same")],
            vec!["2", "3", "1"],
            true,
        ),
        (vec![("2", "Two"), ("3", "Same")], vec!["2", "3"], false),
    ] {
        let now = store(&rows);
        let sides = store_sides([&was, &now]);
        let read = |store: &[u8]| SettingsBytecode::decode_structure(store).unwrap();
        let changed = vec![(path.clone(), [read(&was), read(&now)].map(Arc::new))];
        keep_order_after(&state, &changed, Took::PUSH).unwrap();
        let files = (side(&now), StoreSides::from([(path.clone(), sides)]));
        studio = left.follow(&studio, files, Took::PUSH).unwrap();
        let (mut settled, mut held) = (left.clone(), studio.clone());
        settled.settle(&mut held).unwrap();
        assert_eq!(ids(&held), stands);
        let in_order = rows.iter().map(|(id, _)| *id).eq(stands.iter().copied());
        assert_eq!(settled.files.contains_key(&path), !in_order);
        let kept = kept_order(&state).unwrap().remove(&path);
        let expected = (!in_order).then(|| Apart {
            ids: stands.iter().map(|id| (*id).to_string()).collect(),
            namesakes,
        });
        assert_eq!(kept, expected);
        was = now;
    }
    // A command makes the new one between those it moves, a push after them.
    let read = |rows: &[(&str, &str, usize)]| {
        let mut read = SettingsBytecode::decode_structure(&store(&[])).unwrap();
        let rows = rows.iter().map(|(id, name, parent)| {
            let (id, name) = ((*id).into(), (*name).into());
            SettingsBytecodeInstance::new(id, name, "Folder".into(), Some(*parent))
        });
        read.instances.extend(rows);
        read
    };
    let (set, house) = (("set", "Set", 0), ("house", "House", 0));
    let was = read(&[set, ("1", "Same", 1), ("2", "Same", 1), house]);
    let now = [set, house, ("1", "Same", 2), ("new", "Same", 2)];
    let now = read(&[&now[..], &[("2", "Same", 2)]].concat());
    let apart = Apart {
        ids: ["2", "1"].map(Into::into).into(),
        namesakes: true,
    };
    for (edit, stands) in [(true, None), (false, Some(vec!["1", "2", "new"]))] {
        keep_new_order(&state, vec![(path.clone(), Some(apart.clone()))]).unwrap();
        let changed = vec![(path.clone(), [&was, &now].map(|side| Arc::new(side.bare())))];
        keep_order_after(&state, &changed, &Took::told(edit, None)).unwrap();
        let ids = kept_order(&state)
            .unwrap()
            .remove(&path)
            .map(|apart| apart.ids);
        let stands = stands.map(|ids| ids.into_iter().map(str::to_owned).collect::<Vec<_>>());
        assert_eq!(ids, stands, "{edit}");
    }
}

/// Studio has the last of more than 20 children take the place of one that
/// leaves. What it tells of that is enough to know its order of same-named
/// siblings, for the order kept beside the last sync as for a held copy.
#[test]
fn what_jumped_tells_studios_order() {
    use crate::tests::support::{SimRng, run_seeds_and, temp_dir};
    use std::sync::atomic::{AtomicUsize, Ordering};
    type Lists = Vec<Vec<(String, &'static str)>>;

    fn document(lists: &Lists) -> SettingsBytecode {
        let row = |id: &str, name: &str, class: &str, parent| {
            SettingsBytecodeInstance::new(id.into(), name.into(), class.into(), parent)
        };
        let boxes = (0..lists.len()).map(|at| row(&format!("box {at}"), "Box", "Folder", Some(0)));
        let children = lists.iter().enumerate().flat_map(|(at, list)| {
            (list.iter()).map(move |(id, name)| row(id, name, "Folder", Some(at + 1)))
        });
        let root = std::iter::once(row("root", "Workspace", "Workspace", None));
        SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: root.chain(boxes).chain(children).collect(),
        }
    }
    fn alike(store: &SettingsBytecode) -> BTreeMap<(&str, &str), Vec<&str>> {
        let rows = &store.instances;
        let mut alike = BTreeMap::<_, Vec<_>>::new();
        for row in rows.iter().filter(|row| row.parent_index > Some(0)) {
            let parent = rows[row.parent_index.unwrap()].settings_id.as_str();
            let named = alike.entry((parent, row.name.as_str())).or_default();
            named.push(row.settings_id.as_str());
        }
        alike
    }
    fn place(lists: &Lists, id: &str) -> Option<(usize, usize)> {
        let of_list = |list: &Vec<(String, _)>| list.iter().position(|(held, _)| held == id);
        let mut places = lists.iter().enumerate();
        places.find_map(|(box_at, list)| Some((box_at, of_list(list)?)))
    }
    fn number(lists: &Lists, (box_at, at): (usize, usize)) -> f64 {
        let list = &lists[box_at][..=at];
        list.iter().filter(|(_, name)| *name == list[at].1).count() as f64
    }
    /// As `jumped` of the plugin tells it.
    fn jumps(was: &Lists, now: &Lists) -> Vec<Jump> {
        let mut jumps = Vec::new();
        for (box_at, list) in now.iter().enumerate() {
            let mut least = usize::MAX;
            let came = |id: &str| place(was, id).is_none_or(|(stood, _)| stood != box_at);
            let arrived = list.iter().filter(|(id, _)| came(id)).count();
            let is_swapped = was[box_at].len() + arrived > 20;
            let left = is_swapped && list.len() - arrived < was[box_at].len();
            let last = list.iter().rev().take_while(|(id, _)| left && came(id));
            let last = Some(last.count()).filter(|last| *last > 1).unwrap_or(0);
            for (at, (id, name)) in list.iter().enumerate().rev() {
                let stood = place(was, id);
                let here = stood.filter(|(stood, _)| *stood == box_at);
                let before = here.map_or(usize::MAX, |(_, at)| at);
                if before > least
                    || at + last >= list.len()
                    || here.is_some_and(|(_, at)| was[box_at][at].1 != *name)
                {
                    let path = stood.map(|(box_at, at)| {
                        let names = ["Workspace", "Box", was[box_at][at].1];
                        let ordinals = [1.0, box_at as f64 + 1.0, number(was, (box_at, at))];
                        (names.map(String::from).to_vec(), ordinals.to_vec())
                    });
                    // An edit names by its id only what it makes.
                    let id = stood.map_or(id.clone(), |_| String::new());
                    let (names, ordinals) = path.unwrap_or_default();
                    let now = number(now, (box_at, at));
                    jumps.push(Jump {
                        names,
                        ordinals,
                        id,
                        now,
                    });
                }
                least = least.min(before);
            }
        }
        jumps
    }

    let path = PathBuf::from("instances/Workspace.renium");
    let bytes = |lists: &Lists| encode_settings_bytecode(&document(lists)).unwrap();
    let side = |store: Vec<u8>| ProjectSnapshot {
        entries: [(path.clone(), SnapshotEntry::file(store))].into(),
    };
    let jumped = AtomicUsize::new(0);
    // In 287 a push moves some from two parents under a third.
    run_seeds_and(200, &[287], |seed, log| {
        let mut rng = SimRng(seed);
        let folder = temp_dir("jumped");
        let state = folder.join("pair.pull.rmp");
        let mut files = Lists::new();
        for box_at in 0..3 {
            let list = (0..3 + rng.below(40)).map(|at| {
                let name = ["Car", "Car", "Car", "Door"][rng.below(4)];
                (format!("{box_at}:{at}"), name)
            });
            files.push(list.collect());
        }
        let mut studio = files.clone();
        let (mut held, mut left) = (side(bytes(&files)), LeftAlone::default());
        for round in 0..4 {
            let edit = rng.below(2) == 0;
            let (was, stood) = (files.clone(), studio.clone());
            let (mut gone, mut came) = (Vec::new(), Vec::new());
            for step in 0..1 + rng.below(9) {
                let [from, to] = [rng.below(3), rng.below(3)];
                let child = match rng.below(4) {
                    0 => Some((format!("new {round} {step}"), "Car")),
                    kind if !files[from].is_empty() => {
                        let at = rng.below(files[from].len());
                        let id = files[from][at].0.clone();
                        if came.contains(&id) {
                            continue;
                        }
                        if kind == 1 {
                            files[from][at].1 = "Bus";
                            let (box_at, at) = place(&studio, &id).unwrap();
                            studio[box_at][at].1 = "Bus";
                            continue;
                        }
                        let child = files[from].remove(at);
                        let moves = kind == 2 && from != to;
                        gone.extend((!moves).then_some(id));
                        moves.then_some(child)
                    }
                    _ => None,
                };
                if let Some(child) = child {
                    came.push(child.0.clone());
                    let last = files[to].len();
                    let at = if edit { last } else { rng.below(last + 1) };
                    files[to].insert(at, child);
                }
            }
            // An edit moves and makes them in the order of the files, a push
            // makes the new ones after it moved the others.
            let mut arrivals = (files.iter().enumerate())
                .flat_map(|(at, list)| list.iter().map(move |child| (at, child.clone())))
                .filter(|(_, (id, _))| came.contains(id))
                .collect::<Vec<_>>();
            if !edit {
                arrivals.sort_by_key(|(_, (id, _))| place(&was, id).is_none());
            }
            rng.shuffle(&mut gone);
            let leave = |studio: &mut Lists, id: &str| {
                if let Some((box_at, at)) = place(studio, id) {
                    match studio[box_at].len() > 20 {
                        true => drop(studio[box_at].swap_remove(at)),
                        false => drop(studio[box_at].remove(at)),
                    }
                }
            };
            for (box_at, child) in arrivals {
                if let Some(id) = gone.pop_if(|_| rng.below(2) == 0) {
                    leave(&mut studio, &id);
                }
                leave(&mut studio, &child.0);
                studio[box_at].push(child);
            }
            gone.iter().for_each(|id| leave(&mut studio, id));

            let jumps = jumps(&stood, &studio);
            jumped.fetch_add(jumps.len(), Ordering::Relaxed);
            log.push(format!(
                "round {round}, edit {edit}: {} jumped",
                jumps.len()
            ));
            let took = Took { edit, jumps };
            let changed = [&was, &files].map(|lists| Arc::new(document(lists)));
            keep_order_after(&state, &vec![(path.clone(), changed)], &took).unwrap();
            let apart = kept_order(&state).unwrap().remove(&path);
            let (now, stands) = (document(&files), document(&studio));
            let kept = apart.map(|apart| as_kept(&now, &apart));
            if alike(kept.as_ref().unwrap_or(&now)) != alike(&stands) {
                return Err(format!("round {round}: the kept order is not Studio's"));
            }
            let sides = store_sides([&bytes(&was), &bytes(&files)]);
            let sides = StoreSides::from([(path.clone(), sides)]);
            held = left
                .follow(&held, (side(bytes(&files)), sides), &took)
                .unwrap();
            let (mut settled, mut copy) = (left.clone(), held.clone());
            settled.settle(&mut copy).unwrap();
            let SnapshotEntry::File(copy) = &copy.entries[&path] else {
                unreachable!()
            };
            let copy = SettingsBytecode::decode_structure(copy).unwrap();
            if alike(&copy) != alike(&stands) {
                return Err(format!(
                    "round {round}: the held copy is not in Studio's order"
                ));
            }
        }
        _ = fs::remove_dir_all(folder);
        Ok(())
    });
    let jumped = jumped.into_inner();
    assert!(jumped > 200, "only {jumped} jumped");
}
