//! What the switches of Studio's Renium panel hold back from the files:
//! without "Syncback properties" the values Studio changed, and in "Only code
//! mode" all that no script stands below. Studio tells its edits one by one
//! and leaves these out, yet whoever reads a service reads them too. What was
//! read of Studio then stands as the last sync left it there. The files get
//! none of it, and the last sync tells of none, so that they are Studio's
//! edits still once the switch is changed. What the files changed too is held
//! back nowhere: that takes a decision.

use super::replacement::rows_as_whole;
use super::unlike_rows::{UnlikeRows, under_ids_of, unlike_rows, with_values_at};
use super::*;
use crate::editor::paths::SOURCE_PATH_CONTEXT_PROPERTY;
use crate::settings::bytecode::blocks::{
    BlockStore, RowBatches, decode_rows_with_structure, instance_count, same_structure_frame,
    values_unlike,
};
use crate::settings::bytecode::{for_each_reference, reference_leads_out_of};
use crate::settings::equivalence::{
    align_instance_values, canonicalize_instances, persistent_identity_text,
};
use crate::settings::held::{same, same_properties};
use crate::settings::instance::after_their_parents;
use crate::snapshot::export::{is_store_of, is_store_path};
use crate::system::contents::FileBytes;
use crate::system::path_map::PathMap;
use std::cell::OnceCell;

/// Whether the files' edits at `paths` are more than new texts of scripts they
/// `kept`. An instance is sent with all its values, by the last sync, and that
/// tells of nothing that is held back.
pub(crate) fn more_than_texts<'a>(
    paths: impl IntoIterator<Item = &'a PathBuf>,
    kept: impl Fn(&Path) -> bool,
) -> bool {
    (paths.into_iter()).any(|path| !super::merge::is_source_path(path) || !kept(path))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct HeldBack {
    values: bool,
    beside_code: bool,
}

/// The files and Studio, each as it has the file at a path.
pub(crate) type Sides<'a> = [&'a dyn Fn(&Path) -> Result<Option<FileBytes>>; 2];

struct Store<'a> {
    path: &'a Path,
    synced: FileBytes,
    held: FileBytes,
    was: SettingsBytecode,
    files: SettingsBytecode,
    now: SettingsBytecode,
    /// Which instances of the last sync and of Studio are a script or have one
    /// below them, where scripts are told apart.
    code: [Vec<bool>; 2],
    /// What was read of these where the instances they all hold alike have no
    /// values here.
    rows: Option<UnlikeRows>,
    /// Whether these instances do not stand here at all: Studio's store is
    /// written with them where they are.
    is_apart: bool,
}

/// What is known of an instance that is new in a store.
enum Before {
    /// The last sync had it in another service, and it stays there in the files.
    Stays,
    /// That had it there, and it comes: as it was then and as the files have it,
    /// and whether it is or was code.
    Comes(Box<[SettingsBytecodeInstance; 2]>, bool),
    /// The files have it here too.
    Here,
}

/// An instance that Studio has in a store where the last sync has it not, with
/// its row, and that of the files where they have it there too.
#[derive(Clone, Copy)]
struct New<'a> {
    store: &'a Store<'a>,
    at: usize,
    files: Option<usize>,
}

impl<'a> New<'a> {
    fn instance(self) -> &'a SettingsBytecodeInstance {
        &self.store.now.instances[self.at]
    }

    fn in_files(self) -> Option<&'a SettingsBytecodeInstance> {
        self.files.map(|at| &self.store.files.instances[at])
    }

    fn key(self) -> (&'a Path, &'a str) {
        (self.store.path, &self.instance().settings_id)
    }
}

/// The instances that Studio or the files took from one service to another: all
/// stores go by one decision about each.
#[derive(Default)]
struct Elsewhere<'a> {
    /// What the files have elsewhere of one that a store held at the last sync.
    files: HashMap<(&'a Path, usize), SettingsBytecodeInstance>,
    /// By the store an instance is new in and its id there.
    new: HashMap<(&'a Path, &'a str), Before>,
    /// One that a store held at the last sync as it stays there, or that it does
    /// not.
    stays: HashMap<(&'a Path, usize), Option<SettingsBytecodeInstance>>,
    /// The stores of what stays, each with that which has it in Studio.
    apart: BTreeSet<[PathBuf; 2]>,
    /// The stores that Studio was not read for and something comes from.
    unread: BTreeSet<PathBuf>,
}

/// Where a pair keeps which stores hold something apart, for its last sync at
/// `state`.
fn apart_path(state: &Path) -> PathBuf {
    state.with_extension("").with_extension("apart")
}

/// The stores that hold something in the files which stands in another one in
/// Studio, each with that one, as the reads of Studio found them.
fn stores_apart(state: &Path) -> BTreeSet<[PathBuf; 2]> {
    let held = fs::read(apart_path(state)).ok();
    let apart = held.and_then(|held| serde_json::from_slice(&held).ok());
    apart.unwrap_or_default()
}

/// A store as the files get it, `None` where nothing is held back, and whether
/// one of its instances is a script, where scripts are told apart.
type Given = (Option<FileBytes>, bool);

/// What stands in place of Studio's files, `None` for nothing.
#[derive(Default)]
pub(crate) struct Stood {
    pub(crate) files: PathMap<Option<FileBytes>>,
    /// What Studio has there, where these are stores alone.
    studio: HeldEntries,
    beside_stores: bool,
    /// Whether instances stand elsewhere than in Studio.
    pub(crate) restructured: bool,
    /// The stores of what stays where it was while Studio has it in another one.
    apart: BTreeSet<[PathBuf; 2]>,
    /// The stores that Studio was not read for and something comes from: they still
    /// have it too.
    pub(crate) unread: BTreeSet<PathBuf>,
}

/// An instance as the files get it, and its rows in the last sync and in
/// Studio.
struct Row {
    instance: SettingsBytecodeInstance,
    was: Option<usize>,
    now: Option<usize>,
}

impl HeldBack {
    /// What the switches hold back in the Studio of this change state.
    pub(crate) fn told(state: &Value) -> Option<Self> {
        let held = Self {
            values: state["syncbackProperties"] == false,
            beside_code: state["onlyCodeMode"] == true,
        };
        (held.values || held.beside_code).then_some(held)
    }

    /// The stores that only together tell where something goes that Studio moved
    /// from the first to the second of each pair, by what was found at `state`.
    pub(crate) fn apart(self, state: &Path) -> BTreeSet<[PathBuf; 2]> {
        match self.beside_code {
            true => stores_apart(state),
            false => BTreeSet::new(),
        }
    }

    /// The services to read beside these `services`, where more than values
    /// changed, by what was found at `state`: what Studio moved from one to
    /// another stays in the files where it was, as long as what it stood in does
    /// and it has no script, so one alone does not tell where it goes.
    pub(super) fn read_together(self, state: &Path, services: &BTreeSet<String>) -> Vec<String> {
        let apart = self.apart(state).into_iter();
        let pairs = apart.filter_map(|[files, studio]| {
            Some([service_of_store(&files)?, service_of_store(&studio)?])
        });
        let others = pairs.filter_map(|[files, studio]| {
            match [&files, &studio].map(|service| services.contains(service)) {
                [true, false] => Some(studio),
                [false, true] => Some(files),
                _ => None,
            }
        });
        others.collect::<BTreeSet<_>>().into_iter().collect()
    }

    /// The switches as the panel names them.
    pub(crate) fn switches(self) -> &'static str {
        match (self.values, self.beside_code) {
            (true, true) => "\"Syncback properties\" is off and \"Only code mode\" is on",
            (true, false) => "\"Syncback properties\" is off",
            _ => "\"Only code mode\" is on",
        }
    }

    /// `stand_in` of a capture of Studio staged at a root for its paths, beside
    /// the `files`. Answers whether something is held back, and what, where the
    /// stores alone tell it; `None`, with nothing done, where something came from
    /// a store that is not in `paths`.
    pub(super) fn stand_in_capture(
        self,
        (root, (staged, paths)): (&Path, (&Path, &[PathBuf])),
        (state, last): (&Path, &SyncedFiles),
        (files, studio): (&ProjectSnapshot, &mut ProjectSnapshot),
    ) -> Result<Option<(bool, Option<HeldAtPull>)>> {
        let of = |side: &ProjectSnapshot, path: &Path| match side.entries.get(path) {
            Some(SnapshotEntry::File(bytes)) => Ok(Some(bytes.clone())),
            _ => Ok(None),
        };
        let scope = ScopeSet::new(paths);
        let mut stood = self.stand_in(
            root,
            studio.entries.keys(),
            (last, &scope),
            [&|path| of(files, path), &|path| of(studio, path)],
        )?;
        if !stood.unread.is_empty() {
            return Ok(None);
        }
        stood.keep_apart(state, &scope)?;
        let entry = |bytes: &FileBytes| SnapshotEntry::File(bytes.clone());
        let states = (SnapshotEntry::Directory, entry);
        let held = stood.held_at_pull(self);
        let placed = stood.place((staged, &scope), &mut studio.entries, states)?;
        Ok(Some((!placed.is_empty(), held)))
    }

    /// What stands at the `paths` of Studio, and at those its scripts go by,
    /// once what is held back is as the last sync has it. Only what differs is
    /// told. Of what is in `scope` Studio was read.
    pub(crate) fn stand_in<'a>(
        self,
        root: &Path,
        paths: impl Iterator<Item = &'a PathBuf>,
        (last, scope): (&SyncedFiles, &ScopeSet),
        [files, studio]: Sides<'_>,
    ) -> Result<Stood> {
        let mut stood = Stood::default();
        let mut stores = Vec::new();
        let mut in_place = Vec::new();
        let mut described = Vec::new();
        for path in paths {
            if !is_store_path(path) && !config::is_described_json(path) {
                continue;
            }
            let (Some(synced), Some(held)) = (last.kept(path), studio(path)?) else {
                continue;
            };
            if synced == held {
                continue;
            }
            if !is_store_path(path) {
                described.push((path, synced, files(path)?, held));
                continue;
            }
            let files = files(path)?.unwrap_or_else(|| synced.clone());
            let mut sides = [synced, files, held];
            let captured = take_ids_of_the_sync(&mut sides)?;
            match self.given_in_place(&sides)? {
                Some(given) => in_place.push((path, sides, given)),
                None => stores.push(Store::read(path, sides, captured, self.beside_code)?),
            }
        }
        for (path, [_, _, held], (given, _)) in &in_place {
            if let Some(given) = given {
                let there = SnapshotEntry::File(held.clone());
                stood.studio.insert((*path).clone(), Some(there));
                stood.files.insert((*path).clone(), Some(given.clone()));
            }
        }
        let elsewhere = from_other_services(&stores, (last, scope), files, self.beside_code)?;
        for store in &stores {
            let Some(bytes) = self.given(store, &elsewhere)? else {
                continue;
            };
            let restructured = !has_same_files(&store.held, &bytes)?;
            let [before, after] = [&store.held, &bytes].map(|bytes| match restructured {
                true => script_paths_in(bytes.to_vec(), root, store.path),
                false => Ok(HashMap::new()),
            });
            let (before, after) = (before?, after?);
            let is_elsewhere = |(id, path): &(&String, &PathBuf)| after.get(*id) != Some(*path);
            let mut texts = Vec::new();
            for (id, path) in before.iter().filter(is_elsewhere) {
                if let Some(to) = after.get(id) {
                    texts.push((to.clone(), studio(path)?));
                }
                stood.files.insert(path.clone(), None);
                stood.beside_stores = true;
            }
            let texts = texts.into_iter().filter(|(_, text)| text.is_some());
            stood.files.extend(texts);
            stood.restructured |= restructured;
            let there = SnapshotEntry::File(store.held.clone());
            (stood.studio).insert(store.path.to_path_buf(), Some(there));
            stood.files.insert(store.path.to_path_buf(), Some(bytes));
        }
        (stood.apart, stood.unread) = (elsewhere.apart, elsewhere.unread);
        for (path, synced, files, held) in described {
            let values = |bytes: &FileBytes| -> Result<Value> {
                config::parse_jsonc_value(std::str::from_utf8(bytes)?)
            };
            let was = values(&synced)?;
            if files.is_some_and(|files| values(&files).ok().as_ref() != Some(&was)) {
                continue;
            }
            let now = values(&held)?;
            let of_code = || {
                let service = config::project_part(path).map(|(_, service)| service);
                let stores = (stores.iter())
                    .map(|store| (store.path, store.code[1].contains(&true)))
                    .chain((in_place.iter()).map(|(path, _, (_, code))| (path.as_path(), *code)));
                match service {
                    Some(service) => {
                        (stores.into_iter()).any(|(path, code)| code && is_store_of(path, service))
                    }
                    None => config::only_gives_values(path) || holds_code(&now),
                }
            };
            let mut stands = now.clone();
            if self.beside_code && !of_code() {
                stands.clone_from(&was);
            } else if self.values {
                keep_values(&mut stands, &was);
            }
            if stands != now {
                let bytes = match stands == was {
                    true => synced,
                    false => serde_json::to_vec_pretty(&stands)?.into(),
                };
                stood.files.insert(path.clone(), Some(bytes));
                stood.beside_stores = true;
            }
        }
        Ok(stood)
    }

    /// Whether the files stay at a store that they have as the last sync does,
    /// for all that Studio has there by `now`.
    pub(super) fn leaves(self, synced: &FileBytes, now: &FileBytes) -> Result<bool> {
        let given = self.given_in_place(&[synced.clone(), synced.clone(), now.clone()])?;
        Ok(given.is_some_and(|(given, _)| given.as_ref() == Some(synced)))
    }

    /// `given` of a store whose instances all stand in the files and in Studio
    /// where the last sync has them, by those with other values alone. `None`
    /// where it takes more to tell which instance is which.
    fn given_in_place(self, [synced, files, held]: &[FileBytes; 3]) -> Result<Option<Given>> {
        if !same_structure_frame(synced, files) {
            return Ok(None);
        }
        let Some(unlike) = values_unlike(synced, held)? else {
            return Ok(None);
        };
        if unlike.values().any(|names| names.contains("UniqueId")) {
            return Ok(None);
        }
        let structure = SettingsBytecode::held_structure(synced)?;
        let instances = &structure.instances;
        let code = match self.beside_code {
            true => has_code(instances),
            false => Vec::new(),
        };
        let has_code = code.contains(&true);
        let rows = unlike.into_keys().collect::<Vec<_>>();
        let read = |side: &FileBytes| {
            let rows = decode_rows_with_structure(side, instances, &rows)?;
            rows_as_whole(instances, rows, false)
        };
        let [was, files, there] = [synced, files, held].map(read);
        let (was, files, there) = (was?, files?, there?);
        let unique_id = |row: &SettingsBytecodeInstance| row.properties.get("UniqueId").cloned();
        if (was.iter().zip(&files)).any(|(was, files)| unique_id(was) != unique_id(files)) {
            return Ok(None);
        }
        let service = (instances.iter())
            .find(|row| row.parent_index.is_none())
            .map(|row| row.name.as_str());
        let is_unheld = |at: usize| {
            let is_unedited = same_properties(&files[at].properties, &was[at].properties)
                && files[at].attributes == was[at].attributes;
            Ok(is_unedited && is_other_spelling(service, &was[at], &there[at])?)
        };
        let unheld = (0..rows.len()).into_par_iter().map(is_unheld);
        let unheld = unheld.collect::<Result<Vec<_>>>()?;
        let mut stands = there.clone();
        let mut is_synced = true;
        let mut named = AHashSet::new();
        for (at, now) in stands.iter_mut().enumerate() {
            let (was, files) = (&was[at], &files[at]);
            if unheld[at] {
                continue;
            }
            let whole = self.beside_code && !code[rows[at]];
            if whole || self.values {
                let tags = |name: &str| !whole && name == "Tags";
                hold_values(
                    &mut now.properties,
                    &was.properties,
                    &files.properties,
                    tags,
                );
                hold_values(
                    &mut now.attributes,
                    &was.attributes,
                    &files.attributes,
                    tags,
                );
            }
            is_synced &= now == was;
            for value in now.properties.values().chain(now.attributes.values()) {
                for_each_reference(value, &mut |reference| {
                    let id = reference.get("settingsId").and_then(Value::as_str);
                    let is_out = service.is_some_and(|own| reference_leads_out_of(reference, own));
                    named.extend(id.filter(|_| !is_out).map(str::to_string));
                });
            }
        }
        if stands == there {
            return Ok(Some((None, has_code)));
        }
        let context = |row: &SettingsBytecodeInstance| {
            row.properties.get(SOURCE_PATH_CONTEXT_PROPERTY).cloned()
        };
        if (stands.iter().zip(&there)).any(|(now, there)| context(now) != context(there)) {
            return Ok(None);
        }
        if !named.is_empty() {
            for row in instances {
                named.remove(&row.settings_id);
            }
            if !named.is_empty() {
                return Ok(None);
            }
        }
        let bytes = match is_synced {
            true => synced.clone(),
            false => with_values_at(held, &structure, &rows, [&there, &stands])?.into(),
        };
        Ok(Some((Some(bytes), has_code)))
    }

    /// The store as the files get it, `None` where nothing is held back.
    fn given(self, store: &Store<'_>, elsewhere: &Elsewhere<'_>) -> Result<Option<FileBytes>> {
        let Some(document) = self.document(store, elsewhere)? else {
            return Ok(None);
        };
        // Those that do not stand here may stand in another order in Studio.
        let is_ordered = !store.is_apart || same_structure_frame(&store.synced, &store.held);
        Ok(Some(match &store.rows {
            _ if is_ordered && document == store.was => store.synced.clone(),
            Some(rows) if store.is_apart => {
                let own = Some(&store.now);
                rows.studio.encoded(document, own)?.into()
            }
            Some(rows) => rows.studio.encoded_whole(document)?.into(),
            None => encode_settings_bytecode(&document)?.into(),
        }))
    }

    /// The document of `given`.
    fn document(
        self,
        store: &Store<'_>,
        elsewhere: &Elsewhere<'_>,
    ) -> Result<Option<SettingsBytecode>> {
        let (was, now) = (&store.was, &store.now);
        let (Some(root), true) = (now.instances.first(), !was.instances.is_empty()) else {
            return Ok(None);
        };
        let service = &root.name;
        let files = &store.files;
        let [was_rows, files_rows] = [was, files].map(rows_by_id);
        let found = |rows: &AHashMap<&str, usize>, id: &str| rows.get(id).copied();
        let paired = |row: &SettingsBytecodeInstance| {
            found(&was_rows, &row.settings_id)
                .filter(|at| was.instances[*at].class_name == row.class_name)
        };
        let [code_was, code_now] = &store.code;
        let is_code = |was: Option<usize>, now: Option<usize>| {
            !self.beside_code
                || was.is_some_and(|row| code_was[row])
                || now.is_some_and(|row| code_now[row])
        };
        // An instance of the files as the last sync has it.
        let left = |at: usize| {
            let was = &was.instances[at];
            let here = found(&files_rows, &was.settings_id).map(|row| &files.instances[row]);
            here.or_else(|| elsewhere.files.get(&(store.path, at)))
        };
        let mut new_whole = vec![false; now.instances.len()];
        let mut rows = Vec::with_capacity(now.instances.len());
        let mut row_of_now = vec![None; now.instances.len()];
        let mut row_of_was = vec![None; was.instances.len()];
        for (at, instance) in now.instances.iter().enumerate() {
            let before = paired(instance);
            let mut instance = instance.clone();
            if before.is_none() {
                let below = instance
                    .parent_index
                    .is_some_and(|parent| new_whole[parent]);
                let id = &*now.instances[at].settings_id;
                match elsewhere.new.get(&(store.path, id)) {
                    Some(Before::Stays) => continue,
                    Some(Before::Comes(sides, is_code)) => {
                        self.hold_what_came(&mut instance, sides, !is_code);
                    }
                    Some(Before::Here) => {}
                    None if !below && !is_code(None, Some(at)) => continue,
                    None => new_whole[at] = true,
                }
            }
            row_of_now[at] = Some(rows.len());
            if let Some(before) = before {
                row_of_was[before] = Some(rows.len());
            }
            rows.push(Row {
                instance,
                was: before,
                now: Some(at),
            });
        }
        // One of another class that has the id takes its place.
        let replaced = (rows.iter().filter(|row| row.was.is_none()))
            .map(|row| row.instance.settings_id.clone())
            .collect::<HashSet<_>>();
        for (at, instance) in was.instances.iter().enumerate() {
            let above = instance.parent_index.and_then(|parent| row_of_was[parent]);
            if row_of_was[at].is_some()
                || above.is_none()
                || replaced.contains(&instance.settings_id)
            {
                continue;
            }
            let stays = match elsewhere.stays.get(&(store.path, at)) {
                Some(stays) => stays.as_ref(),
                None => Some(instance).filter(|_| {
                    !is_code(Some(at), None)
                        && left(at).is_some_and(|files| is_as_it_was(files, instance))
                }),
            };
            if let Some(stays) = stays {
                row_of_was[at] = Some(rows.len());
                rows.push(Row {
                    instance: stays.clone(),
                    was: Some(at),
                    now: None,
                });
            }
        }
        let place_of = |document: &SettingsBytecode, at: usize| {
            let parent = document.instances[at].parent_index;
            parent.map(|parent| document.instances[parent].settings_id.clone())
        };
        let in_studio = |row: &Row| {
            let above = |at: &usize| now.instances[*at].parent_index;
            let mut above = std::iter::successors(row.now.as_ref().and_then(above), above);
            above.find_map(|at| row_of_now[at])
        };
        let mut parents = Vec::with_capacity(rows.len());
        let (mut put_back, mut by_files) = (Vec::new(), Vec::new());
        for (at, row) in rows.iter_mut().enumerate() {
            let there = in_studio(row);
            let Some(before) = row.was else {
                parents.push(there);
                continue;
            };
            let stays = || {
                let parent = was.instances[before].parent_index?;
                row_of_was[parent]
            };
            let was_row = &was.instances[before];
            let Some(studio) = row.now else {
                let in_files = || {
                    let parent =
                        files.instances[found(&files_rows, &was_row.settings_id)?].parent_index?;
                    row_of_was[found(&was_rows, &files.instances[parent].settings_id)?]
                };
                let (stays, in_files) = (stays(), in_files());
                if in_files.is_some() && in_files != stays {
                    by_files.push((at, stays));
                }
                parents.push(in_files.or(stays));
                continue;
            };
            let kept = left(before);
            let whole = !is_code(row.was, row.now);
            let lost = now.instances[studio]
                .parent_index
                .is_some_and(|parent| row_of_now[parent].is_none());
            let files_moved = || {
                let row = found(&files_rows, &was_row.settings_id);
                row.is_none_or(|row| place_of(files, row) != place_of(was, before))
            };
            let mut parent = there;
            if (lost || whole && !files_moved())
                && let Some(stays) = stays()
                && parent != Some(stays)
            {
                parent = Some(stays);
                put_back.push(at);
            }
            parents.push(parent);
            if whole && kept.is_some_and(|files| files.name == was_row.name) {
                row.instance.name.clone_from(&was_row.name);
            }
            if whole || self.values {
                let Some(files) = kept else {
                    continue;
                };
                let tags = |name: &str| !whole && name == "Tags";
                for (now, was, files) in [
                    (
                        &mut row.instance.properties,
                        &was_row.properties,
                        &files.properties,
                    ),
                    (
                        &mut row.instance.attributes,
                        &was_row.attributes,
                        &files.attributes,
                    ),
                ] {
                    hold_values(now, was, files, tags);
                }
            }
        }
        let otherwise = put_back.into_iter().map(|at| (at, in_studio(&rows[at])));
        for (at, otherwise) in by_files.into_iter().chain(otherwise) {
            let above = std::iter::successors(parents[at], |parent| parents[*parent]);
            if above.take(rows.len()).any(|parent| parent == at) {
                parents[at] = otherwise;
            }
        }
        let ids = rows.iter().map(|row| row.instance.settings_id.clone());
        let ids = ids.collect::<HashSet<_>>();
        let rest = OnceCell::new();
        let is_rest = |id: &str| rest.get_or_init(|| store.ids_of_the_rest()).contains(id);
        let leads_nowhere = |value: &Value| {
            let mut nowhere = false;
            for_each_reference(value, &mut |reference| {
                let id = reference.get("settingsId").and_then(Value::as_str);
                nowhere |= id.is_some_and(|id| !ids.contains(id) && !is_rest(id))
                    && !reference_leads_out_of(reference, service);
            });
            nowhere
        };
        for row in &mut rows {
            let there = row.now.map(|at| &now.instances[at]);
            let before = row.was.map(|at| &was.instances[at]);
            let leads = |map: &Map<String, Value>| {
                let nowhere = map.iter().filter(|(_, value)| leads_nowhere(value));
                nowhere.map(|(name, _)| name.clone()).collect::<Vec<_>>()
            };
            for name in leads(&row.instance.properties) {
                let sides = [there, before].into_iter().flatten();
                let mut values = sides.filter_map(|side| side.properties.get(&name));
                match values.find(|value| !leads_nowhere(value)) {
                    Some(value) => row.instance.properties.insert(name, value.clone()),
                    None => row.instance.properties.remove(&name),
                };
            }
        }
        let order = match self.beside_code {
            true => in_order(&rows, &parents, code_now),
            false => (0..rows.len()).collect(),
        };
        let mut placed = vec![0; rows.len()];
        for (at, row) in order.iter().enumerate() {
            placed[*row] = at;
        }
        let mut rows = rows.into_iter().map(Some).collect::<Vec<_>>();
        let instances = order.iter().filter_map(|row| {
            let mut instance = rows[*row].take()?.instance;
            instance.parent_index = parents[*row].map(|parent| placed[parent]);
            Some(instance)
        });
        let document = SettingsBytecode {
            version: now.version,
            instances: instances.collect(),
        };
        Ok(
            (document.instances != now.instances).then(|| SettingsBytecode {
                version: match document.instances == was.instances {
                    true => was.version,
                    false => now.version,
                },
                ..document
            }),
        )
    }
}

impl HeldBack {
    /// Has an `instance` that Studio took along from another service hold what
    /// it `was` there but for what the `files` changed, the `whole` of it where
    /// no script stands below.
    fn hold_what_came(
        self,
        instance: &mut SettingsBytecodeInstance,
        [was, files]: &[SettingsBytecodeInstance; 2],
        whole: bool,
    ) {
        if whole && files.name == was.name {
            instance.name.clone_from(&was.name);
        }
        if !whole && !self.values {
            return;
        }
        let refers = [&*instance, was, files].map(|row| {
            let refers = |(name, value): (&String, &Value)| {
                let mut refers = false;
                for_each_reference(value, &mut |_| refers = true);
                refers.then(|| name.clone())
            };
            row.properties.iter().filter_map(refers).collect::<Vec<_>>()
        });
        let refers = refers.concat();
        let through = |name: &str| {
            !whole && name == "Tags" || name == "UniqueId" || refers.iter().any(|held| held == name)
        };
        let now = &mut instance.properties;
        hold_values(now, &was.properties, &files.properties, through);
        let now = &mut instance.attributes;
        hold_values(now, &was.attributes, &files.attributes, |_| false);
    }
}

impl Stood {
    /// Keeps at `state` which stores hold something apart. Those that are both in
    /// `scope` were read, and tell it anew.
    pub(crate) fn keep_apart(&self, state: &Path, scope: &ScopeSet) -> Result<()> {
        let before = stores_apart(state);
        let mut apart = before.clone();
        apart.retain(|stores| !stores.iter().all(|store| scope.contains(store)));
        apart.extend(self.apart.iter().cloned());
        if apart != before {
            atomic_write_file(&apart_path(state), &serde_json::to_vec(&apart)?)?;
        }
        Ok(())
    }

    /// What `switches` held back, where the stores alone tell it.
    pub(crate) fn held_at_pull(&mut self, switches: HeldBack) -> Option<HeldAtPull> {
        (!self.beside_stores).then(|| HeldAtPull {
            switches,
            studio: std::mem::take(&mut self.studio),
        })
    }

    /// Puts it into the copy of Studio's files at `root`, which holds what is
    /// in `scope`, and into the `entries` that tell of them. Answers the files
    /// that differ.
    pub(crate) fn place<E: Clone>(
        self,
        (root, scope): (&Path, &ScopeSet),
        entries: &mut PathMap<E>,
        (folder, file): (E, impl Fn(&FileBytes) -> E),
    ) -> Result<Vec<PathBuf>> {
        let paths = self.files.keys().cloned().collect::<HashSet<_>>();
        let mut stands = ProjectSnapshot::default();
        for (path, bytes) in &self.files {
            if let Some(bytes) = bytes {
                let entry = SnapshotEntry::File(bytes.clone());
                stands.entries.insert(path.clone(), entry);
            }
        }
        apply_snapshot_paths(root, &paths, &stands)?;
        for path in self.files.keys() {
            entries.remove(path);
        }
        for (path, bytes) in &self.files {
            let Some(bytes) = bytes else {
                continue;
            };
            entries.insert(path.clone(), file(bytes));
            if config::project_part(path).is_none() {
                let above = path.ancestors().skip(1);
                for above in above.take_while(|above| scope.contains(above)) {
                    entries.or_insert(above.into(), folder.clone());
                }
            }
        }
        let gone = self.files.iter().filter(|(_, bytes)| bytes.is_none());
        for (path, _) in gone {
            let above = path.ancestors().skip(1);
            for above in above.take_while(|above| scope.contains(above)) {
                if entries.below(above).next().is_some() {
                    break;
                }
                entries.remove(above);
                reach(root.join(above), |at| unless_gone(fs::remove_dir(at)))?;
            }
        }
        Ok(self.files.into_keys().collect())
    }
}

impl<'a> Store<'a> {
    /// Of a store that was `captured` of Studio under other ids than these, if
    /// `take_ids_of_the_sync` told it so.
    fn read(
        path: &'a Path,
        [synced, files, held]: [FileBytes; 3],
        captured: Option<FileBytes>,
        beside_code: bool,
    ) -> Result<Self> {
        let entry = |side: &FileBytes| SnapshotEntry::File(side.clone());
        let sides = [&synced, &files, &held].map(entry);
        let held = captured.unwrap_or(held);
        let Some((documents, rows)) = unlike_rows(sides.each_ref().map(Some), None, None)? else {
            return Self::whole(path, [synced, files, held], beside_code);
        };
        // A merge takes some instances that the files hold under their id of
        // the last sync for others. They are the same here.
        let structure = SettingsBytecode::held_structure(&files)?;
        let renamed = (structure.instances.iter().zip(rows.files.instances()))
            .filter(|(row, read)| row.settings_id != read.settings_id)
            .map(|(row, _)| &*row.settings_id)
            .collect::<HashSet<_>>();
        let is_renamed = |row: &SettingsBytecodeInstance| renamed.contains(&*row.settings_id);
        if !renamed.is_empty() && rows.base.instances().iter().any(is_renamed) {
            return Self::whole(path, [synced, files, held], beside_code);
        }
        // Beside code others may take the places of the rest.
        let [was, of_files, now] = match beside_code {
            true => rows.whole(documents),
            false => documents,
        };
        let code = match beside_code {
            true => [&was, &now].map(|side| has_code(&side.instances)),
            false => [Vec::new(), Vec::new()],
        };
        Ok(Self {
            path,
            synced,
            held: rows.studio.store().to_vec().into(),
            was,
            files: of_files,
            now,
            code,
            rows: Some(rows),
            is_apart: !beside_code,
        })
    }

    fn whole(
        path: &'a Path,
        [synced, files, mut held]: [FileBytes; 3],
        beside_code: bool,
    ) -> Result<Self> {
        let decoded =
            |side: &FileBytes| decoded_settings_document(Some(&SnapshotEntry::File(side.clone())));
        let (was, files, mut now) = (decoded(&synced)?, decoded(&files)?, decoded(&held)?);
        // A comparison reads Studio's instances under ids of its own.
        let ids = now.instances.iter().map(|row| row.settings_id.clone());
        let ids = ids.collect::<Vec<_>>();
        align_settings_ids_to_reference(&was, &mut now);
        if (now.instances.iter().zip(&ids)).any(|(row, id)| row.settings_id != *id) {
            held = encode_settings_bytecode(&now)?.into();
        }
        let code = match beside_code {
            true => [&was, &now].map(|side| has_code(&side.instances)),
            false => [Vec::new(), Vec::new()],
        };
        Ok(Self {
            path,
            synced,
            held,
            was,
            files,
            now,
            code,
            rows: None,
            is_apart: false,
        })
    }

    /// The ids of the instances that do not stand here.
    fn ids_of_the_rest(&self) -> HashSet<&str> {
        match self.rows.as_ref().filter(|_| self.is_apart) {
            Some(rows) => rows.studio.ids_of_the_rest().collect(),
            None => HashSet::new(),
        }
    }

    /// The instances that Studio has here and the last sync has not, and whether
    /// each comes as far as this store tells: the files have it too, or, where
    /// scripts are told apart, it is new code or stands below some.
    fn new_rows(&self) -> Vec<(New<'_>, bool)> {
        let (was, here) = (rows_by_id(&self.was), rows_by_id(&self.files));
        let is_new = |row: &SettingsBytecodeInstance| !was.contains_key(&*row.settings_id);
        let files = &self.files.instances;
        let made = (0..files.len()).filter(|at| is_new(&files[*at]));
        let made = made.collect::<Vec<_>>();
        let told = made.iter().map(|at| (told_by(&files[*at]), *at));
        let told = told.collect::<HashMap<_, _>>();
        // One that the files made has no UniqueId in them at first, and Studio
        // may have read it under another id.
        let mut unnamed = HashMap::<_, Vec<usize>>::new();
        for at in made.into_iter().rev() {
            let row = &files[at];
            if persistent_identity(row).is_none() {
                let place = (row.parent_index, &*row.name, &*row.class_name);
                unnamed.entry(place).or_default().push(at);
            }
        }
        let code = &self.code[1];
        let now = &self.now.instances;
        let (mut comes, mut in_files) = (vec![false; now.len()], vec![None; now.len()]);
        let mut new = Vec::new();
        for (at, row) in now.iter().enumerate() {
            if !is_new(row) {
                in_files[at] = here.get(&*row.settings_id).copied();
                continue;
            }
            let by_id = told.get(&told_by(row)).or_else(|| {
                let at = here.get(&*row.settings_id)?;
                is_new(&files[*at]).then_some(at)
            });
            let by_id = by_id.copied();
            let by_id = by_id.filter(|at| files[*at].class_name == row.class_name);
            let above = row.parent_index.and_then(|parent| in_files[parent]);
            let place = (above, &*row.name, &*row.class_name);
            in_files[at] = match unnamed.get_mut(&place).filter(|_| above.is_some()) {
                Some(rows) if by_id.is_none() => rows.pop(),
                Some(rows) => {
                    rows.retain(|at| Some(*at) != by_id);
                    by_id
                }
                None => by_id,
            };
            let below = row.parent_index.is_some_and(|parent| comes[parent]);
            comes[at] = below || code.get(at) != Some(&false);
            let (store, files) = (self, in_files[at]);
            new.push((New { store, at, files }, comes[at] || files.is_some()));
        }
        new
    }
}

/// What `switches` give the files of a store, by the instances that differ,
/// where these are told, and by the whole store, and whether they hold
/// something back. A store with instances that the two take for others is left
/// out: the first alone takes one that the files hold under another id for the
/// same, and either may be right about twins.
#[cfg(test)]
pub(super) fn given_both_ways(
    (values, beside_code): (bool, bool),
    mut sides: [FileBytes; 3],
) -> Result<Option<[(FileBytes, bool); 2]>> {
    let switches = HeldBack {
        values,
        beside_code,
    };
    let path = Path::new("instances/Workspace.renium");
    let captured = take_ids_of_the_sync(&mut sides)?;
    let in_place = switches.given_in_place(&sides)?;
    let of_rows = Store::read(path, sides.clone(), captured.clone(), beside_code)?;
    if let Some(captured) = captured {
        sides[2] = captured;
    }
    let whole = Store::whole(path, sides, beside_code)?;
    let is_told_alike = of_rows.rows.as_ref().is_some_and(|rows| {
        [(&rows.files, &whole.files), (&rows.studio, &whole.now)]
            .into_iter()
            .all(|(copy, whole)| {
                let ids = copy.instances().iter().map(|row| &row.settings_id);
                ids.eq(whole.instances.iter().map(|row| &row.settings_id))
            })
    });
    if !is_told_alike {
        return Ok(None);
    }
    let given = |store: &Store<'_>, known: Option<Given>| {
        let given = match known {
            Some((given, _)) => given,
            None => switches.given(store, &Elsewhere::default())?,
        };
        let is_held = given.is_some();
        anyhow::Ok((given.unwrap_or_else(|| store.held.clone()), is_held))
    };
    Ok(Some([given(&of_rows, in_place)?, given(&whole, None)?]))
}

/// Puts Studio's store under the ids of the last sync where it, like the files,
/// holds the instances of that in their order: a capture that knows none of
/// them names them anew. Answers the store as it was captured.
fn take_ids_of_the_sync([synced, files, held]: &mut [FileBytes; 3]) -> Result<Option<FileBytes>> {
    let count = instance_count(synced);
    if count.is_none()
        || count != instance_count(held)
        || !same_structure_frame(synced, files)
        || same_structure_frame(synced, held)
    {
        return Ok(None);
    }
    let in_place = BlockStore::open(&**held)?.with_ids_of(&BlockStore::open(&**synced)?)?;
    let told = match in_place {
        None => under_ids_of(synced, held)?,
        in_place => in_place,
    };
    let told = told.map(FileBytes::from);
    let told = told.filter(|told| same_structure_frame(synced, told));
    Ok(told.map(|told| std::mem::replace(held, told)))
}

/// Whether Studio only writes an instance another way than the last sync, as
/// a merge takes it (`leave_other_spellings`).
fn is_other_spelling(
    service: Option<&str>,
    was: &SettingsBytecodeInstance,
    now: &SettingsBytecodeInstance,
) -> Result<bool> {
    let mut refers = false;
    for value in [was, now].iter().flat_map(|row| row.properties.values()) {
        for_each_reference(value, &mut |_| refers = true);
    }
    if refers || now.parent_index.is_none() || is_lua_source_class(&now.class_name) {
        return Ok(false);
    }
    let mut sides = [was.clone(), now.clone()];
    canonicalize_instances(&mut sides)?;
    let [was, now] = sides;
    let mut aligned = now.clone();
    align_instance_values(service, &was, &mut aligned);
    Ok(aligned == now && instance_values_equal(service, &was, &now))
}

/// Whether the files of the scripts go by the same names in two stores.
fn has_same_files(left: &[u8], right: &[u8]) -> Result<bool> {
    if !same_structure_frame(left, right) {
        return Ok(false);
    }
    let unlike = values_unlike(left, right)?;
    let names_file = |names: &BTreeSet<String>| names.contains(SOURCE_PATH_CONTEXT_PROPERTY);
    Ok(unlike.is_some_and(|rows| !rows.values().any(names_file)))
}

/// Whether the scripts of two stores at `path` go by the same files: what holds
/// one may have another name or place in one of them.
pub(super) fn has_scripts_alike(
    (root, path): (&Path, &Path),
    [left, right]: [&FileBytes; 2],
) -> Result<bool> {
    if left == right || has_same_files(left, right)? {
        return Ok(true);
    }
    let paths = |bytes: &FileBytes| script_paths_in(bytes.to_vec(), root, path);
    Ok(paths(left)? == paths(right)?)
}

/// Whether the files left an instance as the last sync has it.
fn is_as_it_was(files: &SettingsBytecodeInstance, was: &SettingsBytecodeInstance) -> bool {
    files.name == was.name
        && same_properties(&files.properties, &was.properties)
        && files.attributes == was.attributes
}

/// An instance that stays where it `was` in the files while Studio has it in
/// another service `now`, with what both the `files` and Studio changed: that
/// is what a push sent. A reference stands as the files name its target.
fn as_it_stays([was, files, now]: [&SettingsBytecodeInstance; 3]) -> SettingsBytecodeInstance {
    let mut stays = was.clone();
    let is_same = |left: Option<&Value>, right: Option<&Value>| match (left, right) {
        (Some(left), Some(right)) => same(left, right),
        (left, right) => left.is_none() && right.is_none(),
    };
    for (stays, files, now) in [
        (&mut stays.properties, &files.properties, &now.properties),
        (&mut stays.attributes, &files.attributes, &now.attributes),
    ] {
        let names = files.keys().chain(stays.keys());
        let changed = names.filter(|name| {
            let was = stays.get(*name);
            !is_same(files.get(*name), was) && !is_same(now.get(*name), was)
        });
        for name in changed.cloned().collect::<Vec<_>>() {
            let (files, now) = (files.get(&name), now.get(&name));
            let mut refers = false;
            if let Some(files) = files {
                for_each_reference(files, &mut |_| refers = true);
            }
            match if refers { files } else { now } {
                Some(value) => stays.insert(name, value.clone()),
                None => stays.remove(&name),
            };
        }
    }
    if files.name != was.name && now.name != was.name {
        stays.name.clone_from(&now.name);
    }
    stays
}

/// Instances that are new in a store, by what tells them in another and by what
/// they stand below.
#[derive(Default)]
struct Came<'a> {
    told: HashMap<(&'a str, &'a str), Vec<New<'a>>>,
    named: HashMap<(&'a str, &'a str), Vec<New<'a>>>,
    below: HashMap<(&'a Path, usize), Vec<New<'a>>>,
    found: HashSet<(&'a Path, usize)>,
}

impl<'a> Came<'a> {
    fn add(&mut self, new: New<'a>) {
        let instance = new.instance();
        self.told.entry(told_by(instance)).or_default().push(new);
        let named = self.named.entry((&instance.name, &instance.class_name));
        named.or_default().push(new);
        if let Some(above) = instance.parent_index {
            let below = self.below.entry((new.store.path, above));
            below.or_default().push(new);
        }
    }

    /// The one that is new in another store than that at `path` and was `row`
    /// there, which is `told` by this, below what came as `above`.
    fn take(
        &mut self,
        path: &Path,
        (row, told): (&SettingsBytecodeInstance, (&str, &str)),
        above: Option<New<'a>>,
    ) -> Option<New<'a>> {
        let is_it = |new: &&New<'a>| {
            new.store.path != path
                && new.instance().class_name == row.class_name
                && !self.found.contains(&(new.store.path, new.at))
        };
        let by_id = self.told.get(&told).and_then(|new| new.iter().find(is_it));
        // One that the files made has no UniqueId in them at first.
        let by_place = || {
            let above = above.filter(|_| !told.1.is_empty())?;
            let mut below = self.below.get(&(above.store.path, above.at))?.iter();
            below.find(|new| is_it(new) && new.instance().name == row.name)
        };
        let new = by_id.or_else(by_place).copied()?;
        self.found.insert((new.store.path, new.at));
        Some(new)
    }

    /// The only one of its name and class that is new in another store than that
    /// at `path`, for a `row` that the files made and that has no UniqueId yet.
    fn take_named(&mut self, path: &Path, row: &SettingsBytecodeInstance) -> Option<New<'a>> {
        if persistent_identity(row).is_some() {
            return None;
        }
        self.take_only(path, row)
    }

    /// `take_named` of a `row` that is known to have none.
    fn take_only(&mut self, path: &Path, row: &SettingsBytecodeInstance) -> Option<New<'a>> {
        let named = self.named.get(&(&*row.name, &*row.class_name))?.iter();
        let mut named = named.filter(|new| {
            new.store.path != path && !self.found.contains(&(new.store.path, new.at))
        });
        let new = *named.next().filter(|_| named.next().is_none())?;
        self.found.insert((new.store.path, new.at));
        Some(new)
    }
}

/// Has `read` take the instances of a store as they are wanted, with what tells
/// each.
fn with_rows<T>(
    store: &FileBytes,
    read: impl FnOnce(&RowBatches<'_>, &[(&str, &str)]) -> Result<T>,
) -> Result<T> {
    let store = RowBatches::open_holding(store)?;
    let unique_ids = store.unique_ids()?;
    let told = store.structure().iter().zip(&unique_ids).map(|(row, id)| {
        match id.as_deref().and_then(persistent_identity_text) {
            Some(id) => (id, ""),
            None => (&*row.settings_id, &*row.name),
        }
    });
    read(&store, &told.collect::<Vec<_>>())
}

/// A store that a pull would write.
pub(crate) struct PulledStore<'a> {
    pub(crate) path: &'a PathBuf,
    /// As the files have it, and as Studio does.
    pub(crate) sides: [Option<FileBytes>; 2],
    /// The ids of the scripts that only the files have here and that stay there.
    pub(crate) edited: HashSet<String>,
    /// Whether it stays as the files have it.
    pub(crate) is_kept: bool,
}

/// What tells an instance in every store.
type Told = HashSet<(String, String)>;

impl PulledStore<'_> {
    /// What only the files have here, what only Studio has, and `edited`.
    fn on_one_side(&self) -> Result<[Told; 3]> {
        if let [Some(files), Some(studio)] = &self.sides
            && same_structure_frame(files, studio)
        {
            return Ok(Default::default());
        }
        let read = |store: &Option<FileBytes>| match store {
            Some(store) => with_rows(store, |rows, told| {
                let rows = rows.structure().iter().zip(told);
                let rows = rows.map(|(row, (id, name))| {
                    let told = (id.to_string(), name.to_string());
                    (row.settings_id.clone(), told)
                });
                Ok(rows.collect::<Vec<_>>())
            }),
            None => Ok(Vec::new()),
        };
        let [files, studio] = &self.sides;
        let (files, studio) = (read(files)?, read(studio)?);
        let edited = files.iter().filter(|(id, _)| self.edited.contains(id));
        let edited = edited.map(|(_, told)| told.clone()).collect();
        let [files, studio] =
            [files, studio].map(|rows| rows.into_iter().map(|(_, told)| told).collect::<Told>());
        Ok([&files - &studio, &studio - &files, edited])
    }
}

/// The `stores` that stay with those kept and with the edited scripts, since
/// Studio moved something between them: one alone would lose it or have it a
/// second time.
pub(crate) fn stay_together<'a>(stores: &[PulledStore<'a>]) -> Result<Vec<&'a PathBuf>> {
    let mut found = Vec::new();
    let sides = stores.iter().map(PulledStore::on_one_side);
    let sides = sides.collect::<Result<Vec<_>>>()?;
    let came = |edited: &Told| {
        sides
            .iter()
            .any(|[_, studio, _]| !edited.is_disjoint(studio))
    };
    let (mut with, mut others) = (stores.iter().zip(&sides))
        .partition::<Vec<_>, _>(|(store, [.., edited])| store.is_kept || came(edited));
    while let Some((store, [files, studio, _])) = with.pop() {
        found.extend((!store.is_kept).then_some(store.path));
        with.extend(others.extract_if(.., |(_, [here, there, _])| {
            !files.is_disjoint(there) || !studio.is_disjoint(here)
        }));
    }
    Ok(found)
}

/// What the `files` have in another store since the `last` sync of what these
/// held then, by where that was.
fn moved_in_files<'a>(
    stores: &'a [Store<'a>],
    last: &SyncedFiles,
    files: &dyn Fn(&Path) -> Result<Option<FileBytes>>,
) -> Result<HashMap<(&'a Path, usize), SettingsBytecodeInstance>> {
    let (mut gone, mut moved) = (HashMap::new(), HashMap::new());
    for store in stores {
        let held = rows_by_id(&store.files);
        let rows = store.was.instances.iter().enumerate();
        for (at, row) in rows.filter(|(_, row)| !held.contains_key(&*row.settings_id)) {
            gone.insert(told_by(row), (store.path, at, &*row.class_name));
        }
    }
    if gone.is_empty() {
        return Ok(moved);
    }
    for (path, digest) in last.hashes.iter() {
        if !is_store_path(path) {
            continue;
        }
        let Some(bytes) = files(path)?.filter(|bytes| bytes.sha256() != digest) else {
            continue;
        };
        with_rows(&bytes, |store, told| {
            let is_it = |at: &usize| {
                let gone = gone.get(&told[*at]);
                gone.is_some_and(|(from, _, class)| {
                    *from != path && *class == store.structure()[*at].class_name
                })
            };
            let rows = (0..told.len()).filter(is_it).collect::<Vec<_>>();
            for (at, row) in rows.iter().zip(store.read(&rows)?) {
                let (from, was, _) = gone[&told[*at]];
                moved.insert((from, was), row);
            }
            Ok(())
        })?;
    }
    Ok(moved)
}

/// The instances beside code that Studio no longer has in a store, while the
/// `last` sync has them in another one too: a pull of that service alone took
/// them there.
fn synced_elsewhere<'a>(
    stores: &'a [Store<'a>],
    last: &SyncedFiles,
) -> Result<HashSet<(&'a Path, usize)>> {
    let (mut gone, mut found) = (HashMap::new(), HashSet::new());
    for store in stores {
        let now = rows_by_id(&store.now);
        let rows = store.was.instances.iter().zip(&store.code[0]).enumerate();
        for (at, (row, _)) in rows.filter(|(_, (_, code))| !**code) {
            if !now.contains_key(&*row.settings_id) && persistent_identity(row).is_some() {
                gone.insert(told_by(row), (store.path, at));
            }
        }
    }
    if gone.is_empty() {
        return Ok(found);
    }
    for path in last.hashes.keys().filter(|path| is_store_path(path)) {
        let Some(bytes) = last.kept(path) else {
            continue;
        };
        with_rows(&bytes, |_, told| {
            let here = told.iter().filter_map(|told| gone.get(told));
            found.extend(here.filter(|(store, _)| *store != path));
            Ok(())
        })?;
    }
    Ok(found)
}

/// What moved from one service to another since the `last` sync. Where scripts
/// are told apart, one that Studio moved and that is no code on either side
/// stays where it was, as long as what it stood in does and the files have it
/// there. Of a service that is not in `scope` Studio was not read.
fn from_other_services<'a>(
    stores: &'a [Store<'a>],
    (last, scope): (&SyncedFiles, &ScopeSet),
    files: &dyn Fn(&Path) -> Result<Option<FileBytes>>,
    beside_code: bool,
) -> Result<Elsewhere<'a>> {
    let mut found = Elsewhere {
        files: moved_in_files(stores, last, files)?,
        ..Elsewhere::default()
    };
    let gone = match beside_code {
        true => synced_elsewhere(stores, last)?,
        false => HashSet::new(),
    };
    (found.stays).extend(gone.iter().map(|at| (*at, None)));
    let (mut came, mut left) = (Came::default(), Vec::new());
    for store in stores {
        for (new, comes) in store.new_rows() {
            came.add(new);
            if comes {
                left.push(new);
            }
            if new.files.is_some() {
                found.new.insert(new.key(), Before::Here);
            }
        }
    }
    if came.told.is_empty() {
        return Ok(found);
    }
    let is_code =
        |store: &Store<'_>, side: usize, at: usize| store.code[side].get(at) == Some(&true);
    let mut came_as = HashMap::new();
    for by_name in [false, true] {
        for store in stores {
            let now = rows_by_id(&store.now);
            for (at, row) in store.was.instances.iter().enumerate() {
                let at = (store.path, at);
                if now.contains_key(&*row.settings_id) || came_as.contains_key(&at) {
                    continue;
                }
                let above = row
                    .parent_index
                    .and_then(|parent| came_as.get(&(store.path, parent)));
                let new = came.take(store.path, (row, told_by(row)), above.copied());
                let new = new.or_else(|| match by_name {
                    true => came.take_named(store.path, row),
                    false => None,
                });
                if let Some(new) = new {
                    came_as.insert(at, new);
                }
            }
        }
    }
    for store in stores {
        let [files, now] = [&store.files, &store.now].map(rows_by_id);
        let mut stays = Vec::with_capacity(store.was.instances.len());
        for (at, row) in store.was.instances.iter().enumerate() {
            if now.contains_key(&*row.settings_id) {
                stays.push(true);
                continue;
            }
            let above = row.parent_index.is_none_or(|parent| stays[parent]);
            let was_code = is_code(store, 0, at);
            let files = files.get(&*row.settings_id);
            let files = files.map(|at| &store.files.instances[*at]);
            let files = files.or_else(|| found.files.get(&(store.path, at)));
            let Some(new) = came_as.get(&(store.path, at)).copied() else {
                let is_left = !gone.contains(&(store.path, at))
                    && files.is_some_and(|files| is_as_it_was(files, row));
                stays.push(beside_code && above && !was_code && is_left);
                continue;
            };
            let code = !beside_code || was_code || is_code(new.store, 1, new.at);
            let is_left = above && !code && new.files.is_none();
            stays.push(is_left);
            let as_left = is_left.then(|| as_it_stays([row, files.unwrap_or(row), new.instance()]));
            found.stays.insert((store.path, at), as_left);
            let before = match is_left {
                true => {
                    let apart = [store.path, new.store.path].map(Path::to_path_buf);
                    found.apart.insert(apart);
                    Before::Stays
                }
                false => {
                    let files = new.in_files().or(files).unwrap_or(row);
                    Before::Comes(Box::new([row, files].map(Clone::clone)), code)
                }
            };
            found.new.insert(new.key(), before);
        }
    }
    let mut came = Came::default();
    for new in left {
        if !matches!(found.new.get(&new.key()), Some(Before::Comes(..))) {
            came.add(new);
        }
    }
    let stored = last.hashes.keys();
    let mut unnamed = Vec::new();
    for path in stored.filter(|path| is_store_path(path) && !scope.contains(path)) {
        if came.told.is_empty() {
            break;
        }
        let Some(bytes) = last.kept(path) else {
            continue;
        };
        with_rows(&bytes, |store, told| {
            let structure = store.structure();
            let mut came_as = vec![None; structure.len()];
            for (at, row) in structure.iter().enumerate() {
                let parent = row.parent_index.and_then(|parent| came_as[parent]);
                came_as[at] = came.take(path, (row, told[at]), parent);
            }
            let is_alike = |at: &usize| {
                let (row, (_, name)) = (&structure[*at], told[*at]);
                let named = (&*row.name, &*row.class_name);
                came_as[*at].is_none() && !name.is_empty() && came.named.contains_key(&named)
            };
            let alike = (0..structure.len()).filter(is_alike).collect::<Vec<_>>();
            if !alike.is_empty() {
                let code = has_code(structure);
                let alike = alike.into_iter();
                unnamed.extend(alike.map(|at| (path, structure[at].clone(), code[at])));
            }
            let rows = (0..structure.len()).filter(|at| came_as[*at].is_some());
            let rows = rows.collect::<Vec<_>>();
            if rows.is_empty() {
                return Ok(());
            }
            let code = match beside_code {
                true => has_code(structure),
                false => vec![true; structure.len()],
            };
            let mut comes = vec![false; structure.len()];
            for (at, row) in rows.iter().zip(store.read(&rows)?) {
                let Some(new) = came_as[*at] else {
                    continue;
                };
                let code = code[*at] || is_code(new.store, 1, new.at);
                let below = row.parent_index.is_some_and(|parent| comes[parent]);
                comes[*at] = code || below || new.files.is_some();
                if comes[*at] && new.files.is_none() {
                    found.unread.insert(path.clone());
                }
                let before = match comes[*at] {
                    true => {
                        let files = new.in_files().unwrap_or(&row).clone();
                        Before::Comes(Box::new([row, files]), code)
                    }
                    false => {
                        found
                            .apart
                            .insert([path.clone(), new.store.path.to_path_buf()]);
                        Before::Stays
                    }
                };
                found.new.insert(new.key(), before);
            }
            Ok(())
        })?;
    }
    for (path, row, was_code) in unnamed {
        let Some(new) = came.take_only(path, &row) else {
            continue;
        };
        if !beside_code || was_code || is_code(new.store, 1, new.at) {
            found.unread.insert(path.clone());
        } else {
            let apart = [path, new.store.path].map(Path::to_path_buf);
            found.apart.insert(apart);
            found.new.insert(new.key(), Before::Stays);
        }
    }
    Ok(found)
}

/// What tells an instance in another service too: its UniqueId, or its id
/// beside its name.
fn told_by(row: &SettingsBytecodeInstance) -> (&str, &str) {
    match persistent_identity(row) {
        Some(id) => (id, ""),
        None => (&row.settings_id, &row.name),
    }
}

fn rows_by_id(document: &SettingsBytecode) -> AHashMap<&str, usize> {
    let rows = document.instances.iter().enumerate();
    rows.map(|(at, row)| (&*row.settings_id, at)).collect()
}

/// Which instances are a script or have one below them.
fn has_code(instances: &[SettingsBytecodeInstance]) -> Vec<bool> {
    let mut code = vec![false; instances.len()];
    for (at, row) in instances.iter().enumerate() {
        let mut next = is_lua_source_class(&row.class_name).then_some(at);
        while let Some(at) = next.filter(|at| !code[*at]) {
            code[at] = true;
            next = instances[at].parent_index;
        }
    }
    code
}

/// Has `now` hold what `was` does, but for the names that go `through` and
/// what the `files` changed.
fn hold_values(
    now: &mut Map<String, Value>,
    was: &Map<String, Value>,
    files: &Map<String, Value>,
    through: impl Fn(&str) -> bool,
) {
    let as_was = |side: &Map<String, Value>, name: &str| match (side.get(name), was.get(name)) {
        (Some(left), Some(right)) => same(left, right),
        (None, None) => true,
        _ => false,
    };
    let names = now.keys().chain(was.keys());
    let held = names
        .filter(|name| !through(name) && !as_was(now, name) && as_was(files, name))
        .cloned()
        .collect::<Vec<_>>();
    for name in held {
        match was.get(&name) {
            Some(value) => now.insert(name, value.clone()),
            None => now.remove(&name),
        };
    }
}

/// The rows as the last sync has them, those of code among their siblings as
/// Studio has them, and each new one behind what it follows there.
fn in_order(rows: &[Row], parents: &[Option<usize>], code: &[bool]) -> Vec<usize> {
    let known = (0..rows.len()).filter(|row| rows[*row].was.is_some());
    let mut order = known.collect::<Vec<_>>();
    order.sort_by_key(|row| rows[*row].was);
    let mut there = vec![None; code.len()];
    for (at, row) in rows.iter().enumerate() {
        if let Some(now) = row.now {
            there[now] = Some(at);
        }
    }
    let mut followers = HashMap::<Option<usize>, Vec<usize>>::new();
    let mut last = HashMap::<Option<usize>, usize>::new();
    let mut siblings = HashMap::<Option<usize>, Vec<usize>>::new();
    for (now, row) in there.iter().enumerate() {
        let Some(row) = *row else {
            continue;
        };
        let parent = parents[row];
        if rows[row].was.is_none() {
            let ahead = last.get(&parent).copied().or(parent);
            followers.entry(ahead).or_default().push(row);
        } else if code[now] {
            siblings.entry(parent).or_default().push(row);
        }
        last.insert(parent, row);
    }
    let mut turns = siblings
        .into_iter()
        .map(|(parent, rows)| (parent, rows.into_iter()))
        .collect::<HashMap<_, _>>();
    let is_code = |row: usize| rows[row].now.is_some_and(|now| code[now]);
    for slot in &mut order {
        if is_code(*slot)
            && let Some(next) = turns.get_mut(&parents[*slot]).and_then(Iterator::next)
        {
            *slot = next;
        }
    }
    let mut arranged = Vec::with_capacity(rows.len());
    let mut next = order;
    next.reverse();
    while let Some(row) = next.pop() {
        arranged.push(row);
        next.extend(followers.remove(&Some(row)).into_iter().flatten().rev());
    }
    after_their_parents(arranged.into_iter(), rows.len(), |row| parents[row])
}

const VALUES: [&str; 6] = [
    "properties",
    "attributes",
    "Properties",
    "Attributes",
    "$properties",
    "$attributes",
];

/// Whether a described instance or one below it is a script.
fn holds_code(described: &Value) -> bool {
    let class = ["className", "ClassName", "$className"]
        .iter()
        .find_map(|key| described[*key].as_str());
    class.is_some_and(is_lua_source_class)
        || match described {
            Value::Object(object) => object.values().any(holds_code),
            Value::Array(items) => items.iter().any(holds_code),
            _ => false,
        }
}

/// Has what describes instances give them the values of `was`, each to the one
/// at its place that has its name.
fn keep_values(now: &mut Value, was: &Value) {
    match (now, was) {
        (Value::Object(now), Value::Object(was)) => {
            for key in VALUES {
                match was.get(key) {
                    Some(values) => now.insert(key.into(), values.clone()),
                    None => now.remove(key),
                };
            }
            for (key, value) in now {
                if let (false, Some(was)) = (VALUES.contains(&&**key), was.get(key)) {
                    keep_values(value, was);
                }
            }
        }
        (Value::Array(now), Value::Array(was)) => {
            for (now, was) in now.iter_mut().zip(was) {
                let named = ["name", "Name", "className", "ClassName"];
                if named.iter().all(|key| now[*key] == was[*key]) {
                    keep_values(now, was);
                }
            }
        }
        _ => {}
    }
}

#[test]
fn values_that_stay_behind_are_put_back_where_the_same_instance_stands() {
    let was = json!({"className": "Folder", "children": [
        {"name": "Door", "className": "Part", "properties": {"Transparency": 0}},
        {"name": "Old", "className": "Part", "attributes": {"Level": 1}},
    ]});
    let mut now = json!({"className": "Folder", "properties": {"Archivable": false}, "children": [
        {"name": "Door", "className": "Part", "properties": {"Transparency": 1}, "attributes": {"Level": 3}},
        {"name": "New", "className": "Part", "attributes": {"Level": 2}},
        {"name": "Last", "className": "Part"},
    ]});
    keep_values(&mut now, &was);
    let kept = json!({"className": "Folder", "children": [
        {"name": "Door", "className": "Part", "properties": {"Transparency": 0}},
        {"name": "New", "className": "Part", "attributes": {"Level": 2}},
        {"name": "Last", "className": "Part"},
    ]});
    assert_eq!(now, kept);
    assert!(!holds_code(&now));
    now["children"][1]["children"] = json!([{"name": "Main", "ClassName": "LocalScript"}]);
    assert!(holds_code(&now));
}

#[cfg(test)]
#[test]
fn files_with_other_instances_than_the_sync_are_not_told_by_values_alone() -> Result<()> {
    use crate::tests::support::{settings_document, settings_instance};
    let store = |names: &[&str], transparency: f64| -> Result<FileBytes> {
        let mut rows = vec![settings_instance("w", "Workspace", "Workspace", None)];
        rows.extend(names.iter().map(|name| {
            let mut row = settings_instance(*name, *name, "Part", Some(0));
            let transparency = json!(transparency);
            row.properties.insert("Transparency".into(), transparency);
            row
        }));
        Ok(encode_settings_bytecode(&settings_document(rows))?.into())
    };
    let switches = HeldBack {
        values: true,
        beside_code: false,
    };
    let (synced, studio) = (store(&["A"], 0.0)?, store(&["A"], 0.5)?);
    let told = |files| switches.given_in_place(&[synced.clone(), files, studio.clone()]);
    assert!(told(synced.clone())?.is_some());
    assert!(told(store(&["A", "B"], 0.0)?)?.is_none());
    Ok(())
}
