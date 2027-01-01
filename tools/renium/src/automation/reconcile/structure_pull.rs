//! A pull of the instances Studio added, removed, renamed, moved or changed
//! alone: the plugin exports those that stand there now with all below them,
//! and the held stores take them in place of what they held. Every doubt
//! leaves the pull to the capture of the services.

use super::instance_pull::{
    CapturedInstance, OfStore, TAKEN_WITH, accepted_row, by_stores, camera_names, children_of,
    conversions_in, copies_in, files_of_texts, holds_more, holds_scripts, most_captured,
    names_refused, refused, same_text, stands_within, subtree, too_many,
};
use super::*;
use crate::settings::bytecode::blocks::{UnlikeValues, decode_rows_with_structure};
use crate::settings::bytecode::property_edit::{
    RetainedPropertyColumns, decode_for_property_edit, decode_for_structural_edit,
};
use crate::settings::equivalence::{
    pulled_instance_values_unchanged, reconciliation_value_contains_reference,
};
use crate::settings::instance::{after_their_parents, remap_ref_indices_in_value};
use crate::snapshot::types::{ExportedSnapshotParts, SnapshotInstance};
use crate::studio::native::editor::{ChosenInstance, ChosenInstances, export_chosen_instances};
use crate::studio::native::identities::{debug_number, unique_id_text};

/// The UniqueId of the instance Studio gave each debug number, where a
/// capture told it.
pub(crate) type KnownIds<'k> = &'k dyn Fn(&[u64]) -> Vec<Option<String>>;

type Taken<T> = std::result::Result<T, String>;

/// One store's part of the pull: the store as held, and what Studio touched
/// of it.
pub(crate) struct StructurePull<'t> {
    pub(crate) service: &'t str,
    /// The names from there down to the instance the store holds.
    target: &'t [String],
    document: SettingsBytecode,
    retained: RetainedPropertyColumns,
    children: Vec<Vec<usize>>,
    /// The row of each UniqueId, or none where several hold it.
    rows: AHashMap<Box<str>, Option<usize>>,
    viewport: Option<usize>,
    camera: Option<Vec<String>>,
    came: AHashSet<u64>,
    gone: Vec<usize>,
    /// The rows that arrived somewhere from another place.
    moved: Vec<usize>,
    pub(crate) roots: Vec<StructureRoot<'t>>,
    /// The touched instances above very many others that Studio named values
    /// of, each with its row, which are read by themselves.
    pub(crate) alone: Vec<(&'t TouchedInstance, usize)>,
    /// What Studio named of those after the pull's proof, by their rows.
    since: Vec<(usize, TouchedFields)>,
    orders: Vec<ChildOrder>,
}

/// The children of an instance that share their names with others, by their
/// debug numbers in Studio's order: a child that leaves may have another take
/// its place among them.
pub(crate) struct ChildOrder {
    pub(crate) parent: usize,
    pub(crate) children: Vec<u64>,
}

/// A touched instance that a capture takes with what stands under it.
pub(crate) struct StructureRoot<'t> {
    entry: &'t TouchedInstance,
    pub(crate) debug_id: &'t str,
    /// Its own held row, unless it came.
    row: Option<usize>,
    /// The held row of its parent, and when it arrived there, where it took a
    /// new place or name.
    place: Option<(usize, Option<u64>)>,
    /// Whether something changed under it that Studio does not name.
    unnamed: bool,
}

/// What the plugin exported of one service.
#[derive(Default)]
pub(crate) struct CapturedRows {
    /// Each captured instance with its debug number and its parent among
    /// them; its references name the service, then these, then `outside`.
    pub(crate) rows: Vec<(u64, Option<usize>, SettingsBytecodeInstance)>,
    /// The other instances of the service the captured ones refer to.
    pub(crate) outside: Vec<u64>,
    /// The text of each script among the rows.
    pub(crate) texts: Vec<(usize, String)>,
    /// What Studio holds of each instance read by itself.
    pub(crate) alone: Vec<CapturedInstance>,
}

/// A store that pushes changed the instances of since the last pull, which
/// left it as the plan holds it.
pub(crate) struct PushedStore<'f> {
    files: &'f [u8],
    structure: Arc<SettingsBytecode>,
    /// The held rows that the files have another way, and those they lack.
    changed: Vec<usize>,
    gone: Vec<usize>,
    /// The rows of the files that the plan does not hold.
    made: Vec<usize>,
}

impl<'f> PushedStore<'f> {
    /// `files` beside `held`, or none where their instances are not told apart.
    pub(crate) fn of(held: &[u8], files: &'f [u8]) -> Result<Option<Self>> {
        let apart = crate::project::version_control::rows_apart(held, files)?;
        Ok(apart.map(|[(was, before), (now, after)]| {
            let id = |of: &SettingsBytecode, row: usize| of.instances[row].settings_id.clone();
            let ids = |of, rows: &[usize]| {
                (rows.iter().map(|row| id(of, *row))).collect::<AHashSet<String>>()
            };
            let (in_held, in_files) = (ids(&was, &before), ids(&now, &after));
            let (changed, gone) =
                (before.into_iter()).partition(|row| in_files.contains(&id(&was, *row)));
            let made = (after.into_iter())
                .filter(|row| !in_held.contains(&id(&now, *row)))
                .collect();
            Self {
                files,
                structure: now,
                changed,
                gone,
                made,
            }
        }))
    }

    /// Whether the files hold the script of each instance where `paths` say,
    /// each of which they hold where `in_files` says.
    fn names_files(
        &self,
        service: &str,
        paths: &[Option<PathBuf>],
        in_files: &[Option<usize>],
    ) -> Result<bool> {
        let context = crate::editor::paths::SOURCE_PATH_CONTEXT_PROPERTY;
        let mut document = (*self.structure).clone();
        let scripts = (0..document.instances.len())
            .filter(|row| document.instances[*row].class_name == "Script")
            .collect::<Vec<_>>();
        let contexts = crate::settings::bytecode::blocks::BlockStore::open(self.files)?
            .property_of(&scripts, context)?;
        for (row, value) in scripts.into_iter().zip(contexts) {
            let properties = &mut document.instances[row].properties;
            properties.extend(value.map(|value| (context.to_string(), value)));
        }
        let held = build_editor_source_paths_by_index(&document, service, Path::new(""));
        Ok(in_files
            .iter()
            .zip(paths)
            .all(|(at, path)| at.is_some_and(|at| held[at] == *path)))
    }
}

/// A store as Studio holds it now, and what changed places in it.
pub(crate) type RestructuredStore = (Vec<u8>, Vec<StructuralPathChange>);

/// What the captured instances make of the plan's store.
pub(crate) struct TakenIn {
    /// `None` where a pull counts them as no change.
    pub(crate) store: Option<RestructuredStore>,
    /// Where each of them stands among the instances of the plan now.
    places: Vec<usize>,
    /// The files that scripts left, from the folder of the service.
    left: Vec<PathBuf>,
    /// The instances of the plan now whose scripts have no file yet.
    put: BTreeSet<usize>,
    pub(crate) refers_out: bool,
}

fn debug_numbers(ids: &[String]) -> Taken<Vec<u64>> {
    (ids.iter().map(|id| debug_number(id)).collect::<Option<_>>())
        .ok_or_else(|| "Studio names an instance by no debug id".into())
}

/// Which of the `stores` held the instances of `debug_ids` that left, by their
/// places, each with those it held. The largest one is not read: what no other
/// held is for its plan to find.
pub(super) fn holders(
    stores: &[&[u8]],
    debug_ids: &[String],
    known: KnownIds<'_>,
) -> Taken<Vec<(usize, Vec<String>)>> {
    let ids = known(&debug_numbers(debug_ids)?).into_iter();
    let ids = ids.collect::<Option<Vec<_>>>().ok_or(NOT_HELD)?;
    let mut away = debug_ids.iter().cloned().zip(ids).collect::<Vec<_>>();
    let mut by_size = (0..stores.len()).collect::<Vec<_>>();
    by_size.sort_by_key(|at| stores[*at].len());
    let largest = by_size.pop();
    let mut holders = Vec::new();
    for at in by_size {
        if away.is_empty() {
            break;
        }
        let mut document = SettingsBytecode::held_structure(stores[at])
            .map(Arc::unwrap_or_clone)
            .map_err(|_| "a store does not read")?;
        let held = unique_ids(stores[at], &mut document)?;
        let held = held.into_iter().flatten().collect::<AHashSet<_>>();
        let (here, rest) = (away.into_iter()).partition(|(_, id)| held.contains(id.as_str()));
        holders.push((at, here));
        away = rest;
    }
    holders.extend(largest.map(|at| (at, away)));
    Ok((holders.into_iter())
        .filter(|(_, left)| !left.is_empty())
        .map(|(at, left)| (at, left.into_iter().map(|(debug_id, _)| debug_id).collect()))
        .collect())
}

const NOT_HELD: &str = "a touched instance is none the store is known to hold";

/// The UniqueId of each row of the store `bytes`, whose instances `document`
/// holds and which takes the viewport camera its root names.
fn unique_ids(bytes: &[u8], document: &mut SettingsBytecode) -> Taken<Vec<Option<Box<str>>>> {
    crate::settings::bytecode::blocks::BlockStore::open(bytes)
        .and_then(|store| store.extract_unique_ids_and_root_camera(&mut document.instances))
        .map_err(|_| "the store does not decode".into())
}

impl<'t> StructurePull<'t> {
    /// Plans the pull of what `entries` say of the held store `bytes` of the
    /// instance that the names `target` lead to from its service down, or says
    /// why there is none.
    pub(crate) fn plan(
        target: &'t [String],
        bytes: &[u8],
        entries: &'t [TouchedInstance],
        known: KnownIds<'_>,
    ) -> Taken<Self> {
        let service = target[0].as_str();
        if service == crate::roblox::schema::MATERIAL_SERVICE_CLASS {
            return Err("MaterialService keeps a stored value no capture holds".into());
        }
        let (mut document, retained) =
            decode_for_structural_edit(bytes).map_err(|_| "the store does not decode")?;
        let ids = unique_ids(bytes, &mut document)?;
        let mut rows = AHashMap::with_capacity(ids.len());
        for (row, id) in ids.into_iter().enumerate() {
            if let Some(id) = id {
                (rows.entry(id))
                    .and_modify(|row| *row = None)
                    .or_insert(Some(row));
            }
        }
        let children = children_of(&document)?;
        let viewport = crate::settings::equivalence::workspace_current_camera_index(&document);
        let mut plan = Self {
            service,
            target,
            camera: viewport.and_then(|row| camera_names(&document, &children, row)),
            document,
            retained,
            children,
            rows,
            viewport,
            came: AHashSet::new(),
            gone: Vec::new(),
            moved: Vec::new(),
            roots: Vec::new(),
            alone: Vec::new(),
            since: Vec::new(),
            orders: Vec::new(),
        };
        let mut touched = Vec::new();
        for entry in entries {
            if let Some(name) = names_refused(entry, true) {
                return Err(format!("{name} changed"));
            }
            match entry.kind.as_str() {
                "children" => {}
                "came" => plan.came.extend(debug_numbers(&entry.debug_ids)?),
                "gone" | "left" => {
                    let left = debug_numbers(&entry.debug_ids)?;
                    plan.gone = plan.rows_of(&left, known)?;
                    if plan.gone.contains(&0) {
                        return Err("the instance of a store left".into());
                    }
                }
                "values" if plan.camera.as_ref() == Some(&entry.path_segments) => {}
                "values" | "subtree" if entry.path_segments.len() > target.len() => {
                    touched.push(entry);
                }
                _ => return Err("the instance of a store itself changed".into()),
            }
        }
        let mut with_all = Vec::with_capacity(touched.len());
        for entry in touched {
            match plan.row_alone(entry, known) {
                Some(row) => plan.alone.push((entry, row)),
                None => with_all.push(entry),
            }
        }
        let touched = with_all;
        (plan.alone).retain(|(entry, _)| !touched.iter().any(|outer| stands_within(entry, outer)));
        plan.refuse_alone()?;
        let mut most = plan.alone.len();
        for entry in &touched {
            if let Some(place) = entry.place.as_ref().filter(|at| at.arrived.is_some())
                && let Some(number) = debug_number(&place.debug_id)
                && !plan.came.contains(&number)
            {
                plan.moved.extend(plan.rows_of(&[number], known)?);
            }
            if touched.iter().any(|outer| stands_within(entry, outer)) {
                continue;
            }
            let (debug_id, place) = match (&entry.place, &entry.fields) {
                (Some(place), _) => {
                    let parent = match entry.path_segments.len() - target.len() {
                        1 => 0,
                        _ => plan.row_of(&place.parent_debug_id, known)?,
                    };
                    (&place.debug_id, Some((parent, place.arrived)))
                }
                (None, Some(fields)) => (&fields.debug_id, None),
                (None, None) => {
                    return Err("an instance changed that Studio named nothing of".into());
                }
            };
            let number = debug_numbers(std::slice::from_ref(debug_id))?[0];
            let row = match plan.came.contains(&number) {
                true => None,
                false => Some(plan.row_of(debug_id, known)?),
            };
            most += row.map_or(0, |row| subtree(&plan.children, row).len());
            plan.roots.push(StructureRoot {
                entry,
                debug_id,
                row,
                place,
                unnamed: (touched.iter()).any(|inner| {
                    inner.kind == "values" && inner.fields.is_none() && stands_within(inner, entry)
                }),
            });
        }
        let limit = most_captured(plan.document.instances.len());
        if most > limit {
            return Err(format!(
                "more than {limit} stored instances stand under the touched ones"
            ));
        }
        Ok(plan)
    }

    /// The row of `entry` where it is read by itself.
    fn row_alone(&self, entry: &TouchedInstance, known: KnownIds<'_>) -> Option<usize> {
        let fields = (entry.fields.as_ref()).filter(|_| entry.place.is_none())?;
        let number = debug_number(&fields.debug_id)?;
        if self.came.contains(&number) || names_refused(entry, false).is_some() {
            return None;
        }
        let row = *self.rows_of(&[number], known).ok()?.first()?;
        holds_more(&self.children, row, TAKEN_WITH).then_some(row)
    }

    /// Refuses an instance read by itself that a copy does not tell all of.
    fn refuse_alone(&self) -> Taken<()> {
        for (_, row) in &self.alone {
            let class = |row: usize| self.document.instances[row].class_name.as_str();
            let mut near = self.children[*row].iter().copied().chain([*row]);
            if self.viewport == Some(*row)
                || near.any(|row| matches!(class(row), "Terrain" | "PackageLink"))
            {
                return Err(format!("a {} is read by itself", class(*row)));
            }
        }
        Ok(())
    }

    fn row_of(&self, debug_id: &str, known: KnownIds<'_>) -> Taken<usize> {
        let number = debug_number(debug_id).ok_or("Studio names an instance by no debug id")?;
        Ok(self.rows_of(&[number], known)?[0])
    }

    fn rows_of(&self, numbers: &[u64], known: KnownIds<'_>) -> Taken<Vec<usize>> {
        (known(numbers).into_iter())
            .map(|id| self.rows.get(id?.as_str()).copied().flatten())
            .collect::<Option<_>>()
            .ok_or_else(|| NOT_HELD.into())
    }

    /// The rows of the instances with same-named children whose order no capture
    /// of the roots tells, and that may be another than the held one with what
    /// arrived behind it: one left or got its name, or it is the one `kept`
    /// since a push.
    pub(crate) fn unordered(
        &self,
        kept: Option<(&Apart, Option<&PushedStore<'_>>)>,
    ) -> BTreeSet<usize> {
        let rows = &self.document.instances;
        let left = (self.gone.iter().chain(&self.moved)).filter_map(|row| rows[*row].parent_index);
        let renamed = (self.roots.iter()).filter_map(|root| root.place);
        let renamed = renamed.filter(|(_, arrived)| arrived.is_none());
        let mut parents = (left.chain(renamed.map(|(parent, _)| parent))).collect::<BTreeSet<_>>();
        if let Some((apart, pushed)) = kept {
            let files = pushed.map_or(rows, |pushed| &pushed.structure.instances);
            let apart = apart.ids.iter().collect::<AHashSet<_>>();
            let holders = (files.iter())
                .filter(|row| apart.contains(&row.settings_id))
                .filter_map(|row| Some(files[row.parent_index?].settings_id.as_str()))
                .collect::<AHashSet<_>>();
            let held = rows.iter().enumerate();
            parents.extend(
                held.filter(|(_, row)| holders.contains(row.settings_id.as_str()))
                    .map(|(at, _)| at),
            );
        }
        let gone = self.gone.iter().copied().collect::<AHashSet<_>>();
        let numbers = self.roots.iter().filter_map(|root| root.row);
        let captured = numbers
            .flat_map(|row| subtree(&self.children, row))
            .collect::<AHashSet<_>>();
        parents.retain(|row| !gone.contains(row) && !captured.contains(row));
        let mut arrived = AHashMap::<_, Vec<_>>::new();
        for root in &self.roots {
            if let (Some((parent, _)), Some(name)) = (root.place, root.entry.path_segments.last()) {
                arrived.entry(parent).or_default().push(name.as_str());
            }
        }
        let alike = |parent: &usize| {
            let stays = |row: &&usize| !gone.contains(*row) && !captured.contains(*row);
            let mut names = AHashSet::new();
            let children = self.children[*parent].iter().filter(stays);
            let children = children.map(|row| rows[*row].name.as_str());
            let arrived = arrived.get(parent).into_iter().flatten().copied();
            !children.chain(arrived).all(|name| names.insert(name))
        };
        parents.retain(alike);
        parents
    }

    /// The names from the service down to the instance at `row`, and its
    /// UniqueId.
    pub(crate) fn place_of(&self, row: usize) -> (Vec<String>, Option<&str>) {
        let id = self.rows.iter().find(|(_, at)| **at == Some(row));
        (self.names_to(Some(row)), id.map(|(id, _)| &**id))
    }

    fn names_to(&self, row: Option<usize>) -> Vec<String> {
        let rows = &self.document.instances;
        let above = std::iter::successors(row, |row| rows[*row].parent_index);
        let mut names = above.map(|row| rows[row].name.clone()).collect::<Vec<_>>();
        names.extend(self.target.iter().rev().skip(1).cloned());
        names.reverse();
        names
    }

    /// Where Studio finds the instance of `row`.
    fn studio_place(&self, (bridge, runtime): (&BridgeServer, &str), row: usize) -> Value {
        let (names, id) = self.place_of(row);
        let known = &bridge.captured_identities;
        let id = id.and_then(|id| known.debug_id(runtime, self.service, id));
        json!({ "pathSegments": names, "debugId": id })
    }

    /// Has the store take these orders.
    pub(crate) fn take_orders(&mut self, orders: Vec<ChildOrder>) {
        self.orders = orders;
    }

    /// Whether a change Studio reports since the pull's proof leaves its
    /// capture what a whole pull would capture.
    pub(crate) fn holds(&self, entry: &TouchedInstance) -> bool {
        let is_named = |known: &TouchedInstance| {
            known.path_segments == entry.path_segments && known.path_ordinals == entry.path_ordinals
        };
        entry.kind == "values"
            && entry.fields.is_some()
            && names_refused(entry, true).is_none()
            && (self.camera.as_ref() == Some(&entry.path_segments)
                || (self.roots.iter())
                    .any(|root| is_named(root.entry) || stands_within(entry, root.entry))
                // The text of a script read by itself is not read with it.
                || names_refused(entry, false).is_none()
                    && self.alone.iter().any(|(alone, _)| is_named(alone)))
    }

    /// Whether `holds` is true of all Studio reports in `since` for the services
    /// of `plans`, and it moved in no other. What it names there of an instance
    /// read by itself counts as named too: the copy may not hold it.
    pub(crate) fn all_hold<'p>(
        plans: impl IntoIterator<Item = &'p mut Self>,
        since: &ProofScope,
    ) -> bool
    where
        't: 'p,
    {
        let ProofScope::Services { touched, .. } = since else {
            return false;
        };
        let mut plans = plans.into_iter().collect::<Vec<_>>();
        (touched.iter()).all(|(service, since)| {
            let mut of_service = (plans.iter_mut())
                .filter(|plan| plan.service == service)
                .collect::<Vec<_>>();
            for entry in since.iter().flatten() {
                for plan in &mut of_service {
                    let alone = plan.alone.iter().find(|(alone, _)| {
                        alone.path_segments == entry.path_segments
                            && alone.path_ordinals == entry.path_ordinals
                    });
                    let named = alone.map(|(_, row)| *row).zip(entry.fields.clone());
                    plan.since.extend(named);
                }
            }
            let held = |entry| of_service.iter().any(|plan| plan.holds(entry));
            !of_service.is_empty() && since.as_ref().is_some_and(|since| since.iter().all(held))
        })
    }

    /// The class of each instance read by itself.
    fn classes_alone(&self) -> impl Iterator<Item = &str> {
        (self.alone.iter()).map(|(_, row)| self.document.instances[*row].class_name.as_str())
    }

    /// The held rows that refer to others by position, each with one it names.
    pub(crate) fn references(&self) -> Result<Vec<(usize, usize)>> {
        self.retained.positions_held()
    }

    /// The files of `held`, the store at `store` and those of the captured
    /// scripts, that hold something else than Studio does, and what changed
    /// places in the store: `captured` and the rest as `apply` takes them. Of a
    /// script that took a new place Studio does not say whether its text
    /// changed too. `told` takes the files of the scripts it tells of.
    pub(crate) fn files(
        &mut self,
        (held, store): (&ProjectSnapshot, &Path),
        mut captured: CapturedRows,
        known: KnownIds<'_>,
        as_pulled: (&[(usize, usize)], Option<&UnlikeValues>, bool),
        pushed: Option<&PushedStore<'_>>,
        told: &mut BTreeSet<PathBuf>,
    ) -> Taken<(Vec<TouchedStore>, Vec<StructuralPathChange>)> {
        let texts = std::mem::take(&mut captured.texts);
        let (.., for_files) = as_pulled;
        let TakenIn {
            store: taken,
            places,
            left,
            mut put,
            refers_out,
        } = self.apply(captured, known, as_pulled, pushed)?;
        let pushed = pushed.is_some();
        if pushed {
            // The files have them where the push put them.
            put.clear();
        }
        let texts = texts.into_iter().map(|(at, text)| (places[at], text));
        let (new, texts) = texts.partition::<Vec<_>, _>(|(row, _)| put.contains(row));
        let scripts = files_of_texts(&self.document, (held, store), texts)?;
        told.extend(scripts.iter().map(|(path, _)| path.clone()));
        let mut scripts = (scripts.into_iter())
            .filter_map(|(path, now)| Some((path, Some(now?))))
            .collect::<Vec<_>>();
        let folder = match left.is_empty() {
            true => PathBuf::new(),
            false => super::merge::script_folder_in_project(store)
                .map_err(|error| format!("{error:#}"))?,
        };
        let mut left = (left.into_iter().map(|left| folder.join(left))).collect::<BTreeSet<_>>();
        if !pushed {
            left = (left.iter().map(|left| held_script(held, left)))
                .collect::<Option<_>>()
                .ok_or("a script that left has no file")?;
        }
        let stays = |path: &Path| pushed || !left.contains(path);
        for left in &left {
            let above = (left.ancestors().skip(1)).take_while(|above| **above != *folder);
            if above.into_iter().any(|above| {
                held.entries.get(above) == Some(&SnapshotEntry::Directory)
                    && !holds_scripts(held, above, stays)
            }) {
                return Err("a script left its folder empty".into());
            }
        }
        if new.len() != put.len() {
            return Err("a script stands in another file".into());
        }
        let rows = new.iter().map(|(row, _)| *row).collect::<Vec<_>>();
        let paths = super::merge::source_paths_of_rows(&self.document, store, &rows)
            .map_err(|error| format!("{error:#}"))?;
        let mut put = BTreeSet::new();
        for (path, (_, text)) in paths.into_iter().zip(new) {
            let path = path.ok_or("a script has no file")?;
            let is_free = held_script(held, &path).is_none_or(|held| !stays(&held));
            let above = path.parent().and_then(|above| held.entries.get(above));
            if !is_free || above != Some(&SnapshotEntry::Directory) {
                return Err("a script has no place for its file".into());
            }
            let was = held.entries.get(&path);
            let stays = matches!(was, Some(SnapshotEntry::File(was)) if same_text(was, &text));
            put.insert(path.clone());
            scripts.extend((!stays).then(|| (path, Some(text.into_bytes()))));
        }
        if !pushed {
            let gone = left.difference(&put);
            scripts.extend(gone.map(|gone| (gone.clone(), None)));
        }
        told.extend(put);
        told.extend(left);
        let (mut files, mut changed) = (Vec::new(), Vec::new());
        if let Some((now, changes)) = taken {
            let document = std::mem::take(&mut self.document);
            let restructured = if for_files {
                Some(document)
            } else {
                drop_settings_document(document);
                None
            };
            files.push(TouchedStore {
                service: self.service.to_string(),
                path: store.to_path_buf(),
                now: Some(now.into()),
                restructured,
                refers_out,
            });
            changed = changes;
        }
        files.extend((scripts.into_iter()).map(|(path, now)| TouchedStore {
            service: self.service.to_string(),
            path,
            now: now.map(Into::into),
            restructured: None,
            refers_out: false,
        }));
        Ok((files, changed))
    }

    /// The store with `captured`, all the plugin holds of the roots, in place
    /// of what it held of them, nearly every row where it stood (`in_place`).
    /// `references` are the held ones; the capture holds every row pushes
    /// `sent`. With `for_files` the run context of each script beside them is
    /// read too, which names its file. Those that `pushed` other instances
    /// have the files take the values of the captured ones alone, unless a
    /// pull counts them as no change, and take scripts to other files.
    pub(crate) fn apply(
        &mut self,
        captured: CapturedRows,
        known: KnownIds<'_>,
        (references, sent_values, for_files): (&[(usize, usize)], Option<&UnlikeValues>, bool),
        pushed: Option<&PushedStore<'_>>,
    ) -> Taken<TakenIn> {
        let _span = crate::app::profile::span("captured instances taken in");
        let database = rbx_reflection_database::get().map_err(|_| "no reflection database")?;
        let is_a = |class: &str, bases: &[&str]| {
            (database.classes.get(class)).is_some_and(|class| {
                (database.superclasses_iter(class)).any(|class| bases.contains(&class.name))
            })
        };
        let CapturedRows {
            rows,
            outside,
            alone,
            ..
        } = captured;
        let outside = self.rows_of(&outside, known)?;
        if self.target.len() > 1
            && rows
                .iter()
                .any(|(.., row)| referred_places(row).contains(&0))
        {
            return Err("a captured instance refers to one above its store".into());
        }
        let count = self.document.instances.len();
        let mut below = vec![Vec::new(); rows.len()];
        let mut tops = Vec::new();
        // The root each captured instance stands at or under.
        let mut root_of = Vec::with_capacity(rows.len());
        for (at, (debug, parent, _)) in rows.iter().enumerate() {
            match parent {
                Some(parent) if *parent < at => {
                    below[*parent].push(at);
                    root_of.push(root_of[*parent]);
                }
                Some(_) => return Err("the capture holds an instance before its parent".into()),
                None => {
                    (self.roots.get(tops.len()))
                        .filter(|root| debug_number(root.debug_id) == Some(*debug))
                        .ok_or("the capture holds other roots than asked")?;
                    root_of.push(tops.len());
                    tops.push(at);
                }
            }
        }
        if tops.len() != self.roots.len() {
            return Err("the capture holds other roots than asked".into());
        }

        // Rows that stay keep their number, and new ones are numbered on.
        let mut gone = vec![false; count];
        for row in &self.gone {
            gone[*row] = true;
        }
        let mut number = Vec::with_capacity(rows.len());
        let mut captured_at = AHashMap::with_capacity(rows.len());
        let mut new = 0;
        for (at, (debug, _, row)) in rows.iter().enumerate() {
            let id = unique_id_text(&row.properties).ok_or("a captured instance has no id")?;
            let held = self.rows.get(id.trim());
            if self.came.contains(debug) {
                if held.is_some() {
                    return Err("an instance that came is one the store holds".into());
                }
                number.push(count + new);
                new += 1;
            } else {
                let held = (held.copied().flatten())
                    .filter(|held| {
                        !gone[*held] && self.document.instances[*held].class_name == row.class_name
                    })
                    .ok_or("a captured instance is none the store holds")?;
                if self.roots[root_of[at]].unnamed {
                    return Err("an instance changed that Studio named nothing of".into());
                }
                number.push(held);
            }
            if captured_at.insert(number[at], at).is_some() {
                return Err("two captured instances are one stored instance".into());
            }
        }

        let (changed, removed) = pushed.map_or_else(Default::default, |pushed| {
            (pushed.changed.as_slice(), pushed.gone.as_slice())
        });
        let sent = (sent_values.into_iter())
            .flat_map(|sent| sent.keys())
            .chain(changed);
        let is_alone = |row: usize| self.alone.iter().any(|(_, alone)| *alone == row);
        if (sent.into_iter()).any(|row| !captured_at.contains_key(row) && !is_alone(*row))
            || !removed.iter().all(|row| gone[*row])
        {
            return Err(SENT_ELSEWHERE.into());
        }

        // Where each captured instance stands now.
        let mut parent_now = vec![0; rows.len()];
        for (at, (_, parent, _)) in rows.iter().enumerate() {
            parent_now[at] = match (parent, self.roots[root_of[at]].place) {
                (Some(parent), _) => number[*parent],
                (None, Some((parent, _))) => parent,
                (None, None) => (self.document.instances.get(number[at]))
                    .and_then(|held| held.parent_index)
                    .ok_or("Studio does not say where a captured instance stands")?,
            };
        }
        let left_of = |row: usize| gone[row] || captured_at.contains_key(&row);
        let taken = (gone
            .iter()
            .enumerate()
            .filter(|(_, gone)| **gone)
            .map(|(row, _)| row))
        .chain(number.iter().copied().filter(|row| *row < count))
        .collect::<Vec<_>>();
        for &row in &taken {
            if !self.children[row].iter().all(|child| left_of(*child)) {
                return Err("an instance is held where the capture holds none".into());
            }
        }
        if let Some(at) =
            (tops.iter()).find(|at| parent_now[**at] < count && left_of(parent_now[**at]))
        {
            return Err(format!(
                "the parent of {} is not where the store holds it",
                rows[*at].2.name
            ));
        }

        self.refuse_side_effects(&rows, (&number, &parent_now), &is_a)?;

        let moved = (number.iter().zip(&parent_now))
            .map(|(row, parent)| {
                let held = self.document.instances.get(*row);
                held.is_none_or(|held| held.parent_index != Some(*parent))
            })
            .collect::<Vec<_>>();
        let renamed = (number.iter().zip(&rows)).any(|(row, (.., now))| {
            (self.document.instances.get(*row)).is_none_or(|held| held.name != now.name)
        });
        let scripts_beside = (self.document.instances.iter().enumerate())
            .filter(|(row, held)| for_files && held.class_name == "Script" && !left_of(*row))
            .map(|(row, _)| row)
            .collect::<Vec<_>>();
        let mut kept_rows = (number.iter().copied().filter(|row| *row < count))
            .chain(self.alone.iter().map(|(_, row)| *row))
            .collect::<Vec<_>>();
        kept_rows.sort_unstable();
        let context = crate::editor::paths::SOURCE_PATH_CONTEXT_PROPERTY;
        (self.retained.materialize(&mut self.document, &kept_rows))
            .and_then(|()| (self.retained).give(&mut self.document, &scripts_beside, context))
            .map_err(|_| "the store's instances do not read")?;
        for &(row, target) in references {
            let model = || is_a(&self.document.instances[row].class_name, &["Model"]);
            if !left_of(row)
                && (gone[target]
                    || captured_at.get(&target).is_some_and(|at| moved[*at]) && model())
            {
                return Err("a held instance refers to one that left its place".into());
            }
        }

        let (mut as_held, mut as_named) = self.take_alone(&alone, sent_values, pushed)?;
        let ordering = crate::app::profile::span("instances put in order");
        let scripts = self.script_paths();
        let mut arrived = (tops.iter().zip(&self.roots))
            .filter_map(|(at, root)| Some((root.place?.1?, *at)))
            .collect::<Vec<_>>();
        arrived.sort_unstable();
        let arrivals = arrived
            .iter()
            .map(|(_, at)| number[*at])
            .collect::<AHashSet<_>>();
        let mut changes = self.path_changes(&rows, (&number, &parent_now), (&gone, &arrivals));
        let left_parents = (taken.iter())
            .filter_map(|row| self.document.instances[*row].parent_index)
            .filter(|parent| !left_of(*parent))
            .collect::<AHashSet<_>>();
        self.children.resize_with(count + new, Vec::new);
        for parent in left_parents {
            self.children[parent].retain(|child| {
                !gone[*child]
                    && !arrivals.contains(child)
                    && (captured_at.get(child)).is_none_or(|at| parent_now[*at] == parent)
            });
        }
        for (at, below) in below.iter().enumerate() {
            self.children[number[at]] = below.iter().map(|at| number[*at]).collect();
        }
        for (_, at) in arrived {
            self.children[parent_now[at]].push(number[at]);
        }
        let reordered = self.put_as_told(&rows, &number, known, &mut changes)?;

        let order = subtree_in_order(&self.children, 0);
        if order.len() != count + new - self.gone.len() {
            return Err("an instance of the store stands nowhere".into());
        }
        let name = |row: usize| match captured_at.get(&row) {
            Some(at) => rows[*at].2.name.as_str(),
            None => self.document.instances[row].name.as_str(),
        };
        let held = (count, &*gone, &arrivals);
        let order = in_place(&self.children, held, name, (&order, &reordered));
        let mut stands = vec![None; count + new];
        for (at, row) in order.iter().enumerate() {
            if stands[*row].replace(at).is_some() {
                return Err("an instance stands in two places".into());
            }
        }

        drop(ordering);
        let numbers = std::iter::once(0)
            .chain(number.iter().copied())
            .chain(outside)
            .map(Some)
            .collect::<Vec<_>>();
        let refers_out = rows.iter().any(|(.., row)| refers_out(row));
        let mut taken = AHashMap::with_capacity(rows.len());
        for (at, (_, _, mut row)) in rows.into_iter().enumerate() {
            remap_references(&mut row, &numbers);
            if let Some(held) = self.document.instances.get(number[at]) {
                row.settings_id.clone_from(&held.settings_id);
                if let Some(history) = held.properties.get("HistoryId") {
                    (row.properties.entry("HistoryId")).or_insert_with(|| history.clone());
                }
                let same = pulled_instance_values_unchanged(held, &row, Some(self.service));
                let Ok(Some((same_held, same_named))) = same else {
                    return Err("an enum item of a changed instance gains its type".into());
                };
                as_held &= same_held;
                as_named &= same_named;
            }
            remap_references(&mut row, &stands);
            taken.insert(number[at], row);
        }
        let placed_alike = !renamed
            && reordered.is_empty()
            && !moved.contains(&true)
            && new == 0
            && self.gone.is_empty()
            && order.iter().copied().eq(0..count);
        if (as_held || as_named) && placed_alike && pushed.is_none() {
            return Ok(TakenIn {
                store: None,
                places: number,
                left: Vec::new(),
                put: BTreeSet::new(),
                refers_out,
            });
        }
        let mut captured = (number.iter())
            .chain(self.alone.iter().map(|(_, row)| row))
            .filter_map(|row| stands[*row])
            .collect::<Vec<_>>();
        captured.sort_unstable();

        if new > 0 {
            let of_files = (pushed.into_iter()).flat_map(|pushed| {
                pushed
                    .made
                    .iter()
                    .map(|row| &pushed.structure.instances[*row])
            });
            let ids = (self.document.instances.iter().chain(of_files))
                .map(|row| row.settings_id.as_str())
                .collect::<AHashSet<_>>();
            let mut made = (0..)
                .map(|made: usize| format!("reconcile:{made:x}"))
                .filter(|id| !ids.contains(id.as_str()));
            for row in order.iter().filter(|row| **row >= count) {
                if let Some(row) = taken.get_mut(row)
                    && ids.contains(row.settings_id.as_str())
                {
                    row.settings_id = made.next().ok_or("no id is left")?;
                }
            }
        }

        let placing = crate::app::profile::span("instances placed");
        let instances = &mut self.document.instances;
        (instances.iter_mut()).for_each(|kept| remap_references(kept, &stands));
        instances.resize_with(count + new, SettingsBytecodeInstance::default);
        for (row, taken) in taken {
            instances[row] = taken;
        }
        let moved = (order.iter().enumerate())
            .filter(|(at, row)| at != *row)
            .map(|(at, row)| (at, std::mem::take(&mut instances[*row])))
            .collect::<Vec<_>>();
        for (at, instance) in moved {
            instances[at] = instance;
        }
        instances.truncate(order.len());
        for (at, row) in order.iter().enumerate() {
            for child in self.children[*row]
                .iter()
                .filter_map(|child| stands[*child])
            {
                instances[child].parent_index = Some(at);
            }
        }
        let paths = self.script_paths();
        let now = |row: usize| stands[row].and_then(|at| paths[at].as_ref());
        let left = (scripts.iter().enumerate())
            .filter(|(row, path)| path.is_some() && path.as_ref() != now(*row))
            .filter_map(|(_, path)| path.clone())
            .collect::<Vec<_>>();
        let put = (order.iter().zip(&paths).enumerate())
            .filter(|(_, (row, path))| path.is_some() && scripts.get(**row) != Some(*path))
            .map(|(at, _)| at)
            .collect::<BTreeSet<_>>();
        let moves_files = (!left.is_empty() || !put.is_empty()) && (pushed.is_some() || !for_files);
        drop(placing);
        let in_files = match pushed {
            Some(pushed) => {
                let came = order.iter().enumerate().filter(|(_, row)| **row >= count);
                self.take_ids(pushed, came.map(|(at, _)| at))?;
                self.stands_in(pushed).map(|in_files| (pushed, in_files))
            }
            None => None,
        };
        let of_files = |(pushed, in_files): &(&PushedStore<'_>, Vec<Option<usize>>)| {
            pushed
                .names_files(self.service, &paths, in_files)
                .unwrap_or(false)
        };
        if moves_files && !in_files.as_ref().is_some_and(of_files) {
            return Err("a script stands in another file".into());
        }
        let bytes = match in_files {
            Some((pushed, in_files)) => self.taken_into(pushed, &in_files, &captured)?,
            None => (self.retained.encode_restructured(&self.document))
                .map_err(|_| "the store does not encode")?,
        };
        let places = number.iter().map(|row| stands[*row]).collect::<Option<_>>();
        Ok(TakenIn {
            store: Some((bytes, changes)),
            places: places.ok_or("a captured instance stands nowhere")?,
            left,
            put,
            refers_out,
        })
    }

    /// Has the rows of the instances read by themselves hold what `copies` of
    /// them do, and says whether a pull counts all of that as no change, by the
    /// values as held and as named.
    fn take_alone(
        &mut self,
        copies: &[CapturedInstance],
        sent: Option<&UnlikeValues>,
        pushed: Option<&PushedStore<'_>>,
    ) -> Taken<(bool, bool)> {
        let database = rbx_reflection_database::get().map_err(|_| "no reflection database")?;
        if copies.len() != self.alone.len() {
            return Err("the capture holds other instances than asked".into());
        }
        let (mut as_held, mut as_named) = (true, true);
        for ((entry, row), copy) in self.alone.iter().zip(copies) {
            let held = &self.document.instances[*row];
            if (&held.name, &held.class_name) != (&copy.name, &copy.class_name) {
                return Err("a copy is of another instance than asked".into());
            }
            let mut sent = (sent.and_then(|sent| sent.get(row)).cloned()).unwrap_or_default();
            if let Some(pushed) = pushed.filter(|pushed| pushed.changed.contains(row)) {
                sent.extend(self.names_pushed(pushed, *row)?);
            }
            let mut fields = entry.fields.clone();
            for (_, since) in self.since.iter().filter(|(at, _)| at == row) {
                if let Some(fields) = &mut fields {
                    fields.properties.extend(since.properties.iter().cloned());
                    fields.attributes |= since.attributes;
                    fields.tags |= since.tags;
                }
            }
            let fields = (fields.as_ref(), Some(&sent));
            let now = accepted_row((database, self.service), held, &copy.values, fields)?;
            if now == *held {
                continue;
            }
            let same = pulled_instance_values_unchanged(held, &now, Some(self.service));
            let Ok(Some((same_held, same_named))) = same else {
                return Err("an enum item of a changed instance gains its type".into());
            };
            as_held &= same_held;
            as_named &= same_named;
            self.document.instances[*row] = now;
        }
        Ok((as_held, as_named))
    }

    /// The properties of the held instance at `row` that the files have
    /// another way, with those that hold a reference in either.
    fn names_pushed(&self, pushed: &PushedStore<'_>, row: usize) -> Taken<BTreeSet<String>> {
        let held = &self.document.instances[row];
        let files = &pushed.structure.instances;
        let at = (files.iter())
            .position(|file| file.settings_id == held.settings_id)
            .ok_or(SENT_ELSEWHERE)?;
        let file = decode_rows_with_structure(pushed.files, files, &[at])
            .map_err(|_| "the files' instances do not read")?;
        let (was, now) = (&held.properties, &file[0].properties);
        let refers =
            |value: Option<&Value>| value.is_some_and(reconciliation_value_contains_reference);
        Ok((was.keys().chain(now.keys()))
            .filter(|name| {
                let (was, now) = (was.get(*name), now.get(*name));
                was != now || refers(was) || refers(now)
            })
            .cloned()
            .collect())
    }

    /// Puts the children that share their names in the `orders` Studio told, by
    /// the `rows` captured, which got each its `number`. Answers those that
    /// stood in another one, with what that `changes`.
    fn put_as_told(
        &mut self,
        rows: &[(u64, Option<usize>, SettingsBytecodeInstance)],
        number: &[usize],
        known: KnownIds<'_>,
        changes: &mut Vec<StructuralPathChange>,
    ) -> Taken<Vec<Vec<usize>>> {
        if self.orders.is_empty() {
            return Ok(Vec::new());
        }
        let mut reordered = Vec::new();
        let captured = (rows.iter().zip(number))
            .map(|((debug, ..), row)| (*debug, *row))
            .collect::<AHashMap<_, _>>();
        let names = (rows.iter().zip(number))
            .map(|((.., now), row)| (*row, now.name.as_str()))
            .collect::<AHashMap<_, _>>();
        let held = &self.document.instances;
        let name = |row: usize| (names.get(&row).copied()).unwrap_or_else(|| &held[row].name);
        for ChildOrder { parent, children } in &self.orders {
            let mut shared = AHashMap::<_, usize>::new();
            for child in &self.children[*parent] {
                *shared.entry(name(*child)).or_default() += 1;
            }
            let stood = self.children[*parent].iter().copied();
            let stood = stood.filter(|row| shared[name(*row)] > 1);
            let stood = stood.collect::<Vec<_>>();
            let alike = stood.iter().copied().collect::<AHashSet<_>>();
            let stands = (children.iter().zip(known(children)))
                .filter_map(|(debug, id)| {
                    let held = || self.rows.get(id?.as_str()).copied()?;
                    captured.get(debug).copied().or_else(held)
                })
                .filter(|row| alike.contains(row))
                .collect::<Vec<_>>();
            if stands.len() != stood.len() {
                return Err("Studio does not say where a same-named instance stands".into());
            }
            if stands != stood {
                let numbered = |rows: &[usize]| {
                    let mut alike = BTreeMap::<_, Vec<_>>::new();
                    for row in rows {
                        alike.entry(name(*row)).or_default().push(*row);
                    }
                    alike
                };
                let was = numbered(&stood);
                let names = (numbered(&stands).into_iter())
                    .filter(|(name, rows)| was[name] != *rows)
                    .map(|(name, _)| name.to_owned())
                    .collect();
                changes.push(StructuralPathChange::Children {
                    parent: self.names_to(Some(*parent)),
                    child_names: Some(names),
                });
                reordered.push((*parent, stands));
            }
        }
        for (parent, stands) in &reordered {
            put_in_order(&mut self.children[*parent], stands);
        }
        Ok(reordered.into_iter().map(|(_, stands)| stands).collect())
    }

    /// Gives the instances at `came` the ids that the files have for those of
    /// them that pushes made.
    fn take_ids(
        &mut self,
        pushed: &PushedStore<'_>,
        came: impl Iterator<Item = usize>,
    ) -> Taken<()> {
        let files = &pushed.structure.instances;
        let made = decode_rows_with_structure(pushed.files, files, &pushed.made)
            .map_err(|_| "the files' instances do not read")?;
        let made = apart_below(files, pushed.made.iter().copied().zip(made));
        let rows = &self.document.instances;
        let mut came = apart_below(rows, came.map(|row| (row, rows[row].clone())));
        for (above, (made, _)) in made {
            let (now, rows) = came.remove(&above).ok_or(SENT_ELSEWHERE)?;
            let mut now = now;
            if !crate::settings::equivalence::align_settings_ids_to_reference(&made, &mut now) {
                return Err("the instances of a push are not told apart".into());
            }
            let ids = (now.instances.iter())
                .map(|row| row.settings_id.as_str())
                .collect::<AHashSet<_>>();
            if !(made.instances.iter()).all(|row| ids.contains(row.settings_id.as_str())) {
                return Err(SENT_ELSEWHERE.into());
            }
            for (row, now) in rows.into_iter().zip(now.instances).skip(1) {
                self.document.instances[row].settings_id = now.settings_id;
            }
        }
        Ok(())
    }

    /// Where the files hold each instance, if they hold the same ones at the
    /// same places.
    fn stands_in(&self, pushed: &PushedStore<'_>) -> Option<Vec<Option<usize>>> {
        let (rows, files) = (&self.document.instances, &pushed.structure.instances);
        let places = (files.iter().enumerate())
            .map(|(row, instance)| (instance.settings_id.as_str(), row))
            .collect::<AHashMap<_, _>>();
        let id_above = |of: &[SettingsBytecodeInstance], row: &SettingsBytecodeInstance| {
            row.parent_index.map(|above| of[above].settings_id.clone())
        };
        let in_files = (rows.iter())
            .map(|row| {
                let place = *places.get(row.settings_id.as_str())?;
                let held = &files[place];
                (row.name == held.name
                    && row.class_name == held.class_name
                    && id_above(rows, row) == id_above(files, held))
                .then_some(place)
            })
            .collect::<Vec<_>>();
        let disorder = super::studio_order::disorder(&pushed.structure, &self.document);
        (rows.len() == files.len()
            && !in_files.contains(&None)
            && disorder.is_none_or(|disorder| !disorder.moves_namesakes()))
        .then_some(in_files)
    }

    /// The files' store, which holds each instance where `in_files` says, with
    /// what Studio holds of the instances at `captured`, or as it is where a
    /// pull counts that as no change.
    fn taken_into(
        &self,
        pushed: &PushedStore<'_>,
        in_files: &[Option<usize>],
        captured: &[usize],
    ) -> Taken<Vec<u8>> {
        let unread = |_| "the files' instances do not read".to_string();
        let mut taken = (captured.iter())
            .filter_map(|row| Some((in_files[*row]?, *row)))
            .collect::<Vec<_>>();
        taken.sort_unstable();
        let at = taken.iter().map(|(at, _)| *at).collect::<Vec<_>>();
        let (mut document, mut retained) =
            decode_for_property_edit(pushed.files).map_err(unread)?;
        retained.materialize(&mut document, &at).map_err(unread)?;
        let (mut as_held, mut as_named) = (true, true);
        for (at, row) in taken {
            let held = &mut document.instances[at];
            let mut row = self.document.instances[row].clone();
            remap_references(&mut row, in_files);
            let same = pulled_instance_values_unchanged(held, &row, Some(self.service));
            let Ok(Some((same_held, same_named))) = same else {
                return Err("an enum item of a changed instance gains its type".into());
            };
            let same_id = held.properties.get("UniqueId") == row.properties.get("UniqueId");
            as_held &= same_held && same_id;
            as_named &= same_named && same_id;
            held.properties = row.properties;
            held.attributes = row.attributes;
        }
        if as_held || as_named {
            return Ok(pushed.files.to_vec());
        }
        (retained.encode(&document)).map_err(|_| "the store does not encode".to_string())
    }

    /// The file of each script of the store.
    fn script_paths(&self) -> Vec<Option<PathBuf>> {
        build_editor_source_paths_by_index(&self.document, self.service, Path::new(""))
    }

    /// Refuses what a change of instances does beside them: a package takes
    /// note of what changed in it, and a new joint moves the parts it joins.
    fn refuse_side_effects(
        &self,
        rows: &[(u64, Option<usize>, SettingsBytecodeInstance)],
        (number, parent_now): (&[usize], &[usize]),
        is_a: &dyn Fn(&str, &[&str]) -> bool,
    ) -> Taken<()> {
        let held = &self.document.instances;
        let special = |class: &str| matches!(class, "Terrain" | "PackageLink");
        let mut places = AHashSet::new();
        for row in &self.gone {
            let class = held[*row].class_name.as_str();
            if special(class) || self.viewport == Some(*row) {
                return Err(format!("a {class} left"));
            }
            places.extend(held[*row].parent_index);
        }
        for (at, (_, _, row)) in rows.iter().enumerate() {
            let class = row.class_name.as_str();
            if special(class) || self.viewport == Some(number[at]) {
                return Err(format!("a {class} stands under a touched instance"));
            }
            let was = held.get(number[at]);
            places.extend(was.and_then(|was| was.parent_index));
            places.extend(Some(parent_now[at]).filter(|parent| *parent < held.len()));
            const JOINTS: [&str; 4] = [
                "JointInstance",
                "Constraint",
                "WeldConstraint",
                "NoCollisionConstraint",
            ];
            if was.is_none()
                && is_a(class, &JOINTS)
                && (row.properties.values()).any(|value| {
                    let to = value.get("instanceIndex").and_then(Value::as_u64);
                    to.is_some_and(|to| to as usize > rows.len() + 1)
                })
            {
                return Err("a new joint holds instances beside the captured ones".into());
            }
        }
        let mut seen = AHashSet::new();
        for place in places {
            let mut above = Some(place);
            while let Some(row) = above.filter(|row| seen.insert(*row)) {
                if (self.children[row].iter()).any(|child| held[*child].class_name == "PackageLink")
                {
                    return Err("the change is in a package".into());
                }
                above = held[row].parent_index;
            }
        }
        Ok(())
    }

    /// The paths that led to an instance that left or moved, or lead to one
    /// that came or moved.
    fn path_changes(
        &self,
        rows: &[(u64, Option<usize>, SettingsBytecodeInstance)],
        (number, parent_now): (&[usize], &[usize]),
        (gone, arrivals): (&[bool], &AHashSet<usize>),
    ) -> Vec<StructuralPathChange> {
        let held = &self.document.instances;
        let path_of = |row| self.names_to(row);
        let mut changes = Vec::new();
        let mut add = |parent: Vec<String>, name: &str| {
            changes.push(StructuralPathChange::Children {
                parent,
                child_names: Some(BTreeSet::from([name.to_string()])),
            });
        };
        for &row in &self.gone {
            let parent = held[row].parent_index;
            if parent.is_none_or(|parent| !gone[parent]) {
                add(path_of(parent), &held[row].name);
            }
        }
        // The names above an instance that moved within the captured ones.
        let mut now = Vec::<Vec<String>>::with_capacity(rows.len());
        for (at, (_, parent, row)) in rows.iter().enumerate() {
            let above = match parent {
                Some(parent) => now[*parent].clone(),
                None => path_of(Some(parent_now[at])),
            };
            let was = held.get(number[at]);
            let stays = was.is_some_and(|was| {
                was.name == row.name
                    && was.parent_index == Some(parent_now[at])
                    && !arrivals.contains(&number[at])
            });
            let parent_came = parent.is_some_and(|parent| number[parent] >= held.len());
            if !(stays || was.is_none() && parent_came) {
                if let Some(was) = was {
                    add(path_of(was.parent_index), &was.name);
                }
                add(above.clone(), &row.name);
            }
            now.push([above, vec![row.name.clone()]].concat());
        }
        changes
    }
}

/// The file of `held` that the script at `path` has: in its other form too, and
/// under the older ending.
fn held_script(held: &ProjectSnapshot, path: &Path) -> Option<PathBuf> {
    [path.to_path_buf(), path.with_extension("lua")]
        .into_iter()
        .flat_map(|path| [Some(path.clone()), other_file_form(&path)])
        .flatten()
        .find(|path| matches!(held.entries.get(path), Some(SnapshotEntry::File(_))))
}

/// Has what `row` refers to by position stand where `places` says.
fn remap_references(row: &mut SettingsBytecodeInstance, places: &[Option<usize>]) {
    for value in (row.properties.values_mut()).chain(row.attributes.values_mut()) {
        remap_ref_indices_in_value(value, places);
    }
}

/// The places that the references of `row` name instances by.
fn referred_places(row: &SettingsBytecodeInstance) -> Vec<usize> {
    let mut places = Vec::new();
    for value in row.properties.values().chain(row.attributes.values()) {
        crate::settings::bytecode::for_each_reference(value, &mut |reference| {
            let at = reference.get("instanceIndex").and_then(Value::as_u64);
            places.extend(at.and_then(|at| usize::try_from(at).ok()?.checked_sub(1)));
        });
    }
    places
}

/// Whether `row` refers to an instance by more than its place, as it does to
/// one of another store.
pub(crate) fn refers_out(row: &SettingsBytecodeInstance) -> bool {
    let mut out = false;
    for value in row.properties.values().chain(row.attributes.values()) {
        crate::settings::bytecode::for_each_reference(value, &mut |reference| {
            out |= !reference.contains_key("instanceIndex");
        });
    }
    out
}

/// The instances `apart` at rows of `all`, by the id of the one beside them
/// that each stands under: that one with those below it, without what they
/// refer to, and the rows they are at.
fn apart_below(
    all: &[SettingsBytecodeInstance],
    apart: impl Iterator<Item = (usize, SettingsBytecodeInstance)>,
) -> BTreeMap<String, (SettingsBytecode, Vec<usize>)> {
    let mut documents = BTreeMap::<_, (SettingsBytecode, Vec<usize>)>::new();
    let mut places = AHashMap::new();
    for (row, mut instance) in apart {
        let Some(parent) = instance.parent_index else {
            continue;
        };
        let (above, at) =
            (places.get(&parent).cloned()).unwrap_or_else(|| (all[parent].settings_id.clone(), 0));
        let (document, rows) = documents.entry(above.clone()).or_insert_with(|| {
            let mut top = all[parent].bare();
            top.parent_index = None;
            let document = SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances: vec![top],
            };
            (document, vec![parent])
        });
        instance.parent_index = Some(at);
        (instance.properties).retain(|_, value| !reconciliation_value_contains_reference(value));
        places.insert(row, (above, rows.len()));
        document.instances.push(instance);
        rows.push(row);
    }
    documents
}

/// `top` and every row below it, each before those below it.
fn subtree_in_order(children: &[Vec<usize>], top: usize) -> Vec<usize> {
    let mut order = Vec::with_capacity(children.len());
    let mut pending = vec![top];
    // A row in two places would come round without end.
    while let Some(row) = pending.pop().filter(|_| order.len() < children.len()) {
        order.push(row);
        pending.extend(children[row].iter().rev());
    }
    order
}

/// Puts those of `rows` that `stands` holds in its order.
fn put_in_order(rows: &mut [usize], stands: &[usize]) {
    let standing = stands.iter().copied().collect::<AHashSet<_>>();
    let places = rows.iter_mut().filter(|row| standing.contains(row));
    for (place, row) in places.zip(stands) {
        *place = *row;
    }
}

/// The rows of `order` with nearly each of the `count` held ones at its place,
/// which spares a comparison reading it anew: new ones, and those of the
/// `arrivals` that stood before a namesake, go behind, and the places of
/// those and of the `gone` are taken by late rows without a namesake beside
/// them. Only among namesakes does the order of instances tell them apart:
/// those in `ordered` take theirs. A row whose parent then stands later follows
/// that one.
fn in_place<'n>(
    children: &[Vec<usize>],
    (count, gone, arrivals): (usize, &[bool], &AHashSet<usize>),
    name: impl Fn(usize) -> &'n str,
    (order, ordered): (&[usize], &[Vec<usize>]),
) -> Vec<usize> {
    let mut parents = vec![0; children.len()];
    for &parent in order {
        (children[parent].iter()).for_each(|child| parents[*child] = parent);
    }
    let named_alike = |row: usize, other: usize| other != row && name(other) == name(row);
    let beside = |row: usize| children[parents[row]].iter().copied();
    let behind = |row: usize| {
        row >= count
            || arrivals.contains(&row)
                && beside(row).any(|other| other > row && named_alike(row, other))
    };
    let mut places = (0..count)
        .map(|row| (!gone[row] && !behind(row)).then_some(row))
        .chain((order.iter().copied()).filter(|row| behind(*row)).map(Some))
        .collect::<Vec<_>>();
    let mut late = places.len();
    for hole in 0..count {
        while places[hole].is_none() && late > hole + 1 {
            late -= 1;
            let alone = |row| row != 0 && !beside(row).any(|other| named_alike(row, other));
            if places[late].is_some_and(alone) {
                places.swap(hole, late);
            }
        }
    }
    let mut places = places.into_iter().flatten().collect::<Vec<_>>();
    for stands in ordered {
        put_in_order(&mut places, stands);
    }
    let parent_of = |row: usize| (row != 0).then(|| parents[row]);
    after_their_parents(places.into_iter(), children.len(), parent_of)
}

impl CapturedRows {
    /// These apart by the stores that hold them: each takes the next ones of
    /// the topmost instances, as many as `roots` says, with what is below them.
    fn apart(self, roots: &[usize]) -> Taken<Vec<Self>> {
        if roots.len() == 1 {
            return Ok(vec![self]);
        }
        let other = "the capture holds other roots than asked";
        let mut of_tops =
            (roots.iter().enumerate()).flat_map(|(part, count)| std::iter::repeat_n(part, *count));
        let mut parts = roots.iter().map(|_| Self::default()).collect::<Vec<_>>();
        let mut stands = Vec::<(usize, usize)>::with_capacity(self.rows.len());
        for (debug, parent, row) in self.rows {
            let above = match parent {
                Some(parent) => Some(*stands.get(parent).ok_or(other)?),
                None => None,
            };
            let part = above.map(|(part, _)| part).or_else(|| of_tops.next());
            let part = part.ok_or(other)?;
            let rows = &mut parts[part].rows;
            stands.push((part, rows.len()));
            rows.push((debug, above.map(|(_, at)| at), row));
        }
        for (at, text) in self.texts {
            let (part, at) = stands[at];
            parts[part].texts.push((at, text));
        }
        for (part, captured) in parts.iter_mut().enumerate() {
            let mut places = vec![None; 1 + stands.len() + self.outside.len()];
            places[0] = Some(0);
            for (at, (_, row)) in (stands.iter().enumerate()).filter(|(_, (of, _))| *of == part) {
                places[at + 1] = Some(row + 1);
            }
            for (.., row) in &captured.rows {
                for at in referred_places(row) {
                    if places.get(at).is_some_and(Option::is_none) {
                        let outside = at.checked_sub(1 + stands.len());
                        let outside =
                            outside.ok_or("a captured instance refers to one of another store")?;
                        captured.outside.push(self.outside[outside]);
                        places[at] = Some(captured.rows.len() + captured.outside.len());
                    }
                }
            }
            for (.., row) in &mut captured.rows {
                remap_references(row, &places);
            }
        }
        Ok(parts)
    }

    /// The rows of `parts`, the plugin's export of chosen instances of
    /// `service`, as a capture of the service converts them.
    pub(crate) fn of(service: &str, mut parts: ExportedSnapshotParts) -> Result<Self> {
        let count = parts.instances.len();
        // The service is none of the chosen instances, whatever it refers to.
        parts.instances[0].properties.clear();
        let mut outside = Vec::<String>::new();
        for value in (parts.instances.iter_mut()).flat_map(|row| row.properties.values_mut()) {
            // One that leads into another service stays a path.
            if value["_type"] != "Ref" || value["pathSegments"][0] != service {
                continue;
            }
            let id = value["debugId"].as_str().context("A reference has no id")?;
            let known = outside.iter().position(|known| known == id);
            let at = known.unwrap_or_else(|| {
                outside.push(id.to_string());
                outside.len() - 1
            });
            *value = json!({"_type": "Ref", "instanceIndex": count + at + 1});
        }
        let numbers = |ids: &mut dyn Iterator<Item = Option<&str>>| {
            (ids.map(|id| debug_number(id?)).collect::<Option<Vec<_>>>())
                .context("The plugin names an instance by no debug id")
        };
        let captured = &mut parts.instances[1..];
        let debug = numbers(&mut captured.iter().map(|row| row.debug_id.as_deref()))?;
        let texts = (captured.iter_mut().enumerate())
            .filter(|(_, row)| crate::editor::sync::is_lua_source_class(&row.class_name))
            .map(|(at, row)| match row.properties.remove("Source") {
                Some(Value::String(text)) if text != crate::settings::EXTERNAL_SOURCE_MARKER => {
                    Ok((at, text))
                }
                _ => anyhow::bail!("A script came without its text"),
            })
            .collect::<Result<_>>()?;
        for index in 0..outside.len() {
            parts.instances.push(SnapshotInstance {
                class_name: "Folder".into(),
                instance_index: Some(count + index + 1),
                parent_index: Some(1),
                ..Default::default()
            });
        }
        let total = parts.instances.len();
        if let Some(natives) = &mut parts.native_properties_by_instance {
            natives.resize_with(total, Vec::new);
        }
        let state = crate::snapshot::export::exported_parts_to_service_state(service, parts, None)?;
        anyhow::ensure!(
            crate::settings::bytecode::pulled_digest_from_service_state(&state)?
                .rows
                .encodes_as_its_document(),
            "A captured instance encodes otherwise than its document"
        );
        let document = crate::settings::bytecode::settings_bytecode_from_service_state(&state)?;
        anyhow::ensure!(
            document.instances.len() == total,
            "The captured instances convert to others"
        );
        let mut rows = Vec::with_capacity(count - 1);
        for (row, debug) in document.instances.into_iter().skip(1).zip(debug) {
            let parent = row
                .parent_index
                .context("A captured instance has no parent")?;
            rows.push((debug, parent.checked_sub(1), row));
        }
        Ok(Self {
            rows,
            outside: numbers(&mut outside.iter().map(|id| Some(id.as_str())))?,
            texts,
            alone: Vec::new(),
        })
    }
}

/// `touched_stores` where Studio changed more than values it named.
pub(super) fn restructured_stores(
    (bridge, runtime): (&BridgeServer, &str),
    (held, sent): (&ProjectSnapshot, &Sent),
    (proof, for_files): (Option<&Value>, bool),
    touched: &TouchedServices,
) -> Result<std::result::Result<TouchedStores, Refused>> {
    let started = Instant::now();
    let planning = crate::app::profile::span("structure pull planned");
    let known = |service: &str, ids: &[u64]| {
        let known = &bridge.captured_identities;
        (known.of(runtime, service, ids).into_iter())
            .map(|id| id.map(|id| id.to_string()))
            .collect::<Vec<_>>()
    };
    let of_stores = match stores_touched((held, sent), touched, &known) {
        Ok(of_stores) => of_stores,
        Err(refusal) => return refused(refusal),
    };
    let mut plans = match plans_of(&of_stores, &known) {
        Ok(plans) => plans,
        Err(refusal) => return refused(refusal),
    };
    let roots = (plans.iter()).map(|(_, plan)| (plan.service, plan.roots.len()));
    if let Some(too_many) = too_many(roots.clone()) {
        return refused(too_many);
    }
    let roots = roots.map(|(_, roots)| roots).sum::<usize>();
    let mut chosen = ChosenInstances::new();
    for (_, plan) in plans.iter().filter(|(_, plan)| !plan.roots.is_empty()) {
        let roots = plan.roots.iter().map(|root| ChosenInstance {
            path_segments: root.entry.path_segments.clone(),
            path_ordinals: (root.entry.path_ordinals.iter())
                .map(|ordinal| *ordinal as usize)
                .collect(),
            debug_id: root.debug_id.to_string(),
        });
        (chosen.entry(plan.service.to_string()).or_default()).extend(roots);
    }
    let planned_ms = elapsed_ms(started);
    drop(planning);
    let capturing = crate::app::profile::span("touched instances captured");
    let (exported, read) = std::thread::scope(|scope| {
        let read = scope.spawn(crate::studio::bridge::for_request(|| {
            (of_stores.iter().zip(&plans))
                .map(|((_, store, held, _), (_, plan))| {
                    let comparing = crate::app::profile::span("pushed instances found");
                    let files = sent.stores.get(*store);
                    let pushed = files.map(|files| PushedStore::of(held, files));
                    drop(comparing);
                    Ok((plan.references()?, pushed.transpose()?))
                })
                .collect::<Result<Vec<_>>>()
        }));
        let exported = match chosen.is_empty() {
            true => Ok((HashMap::new(), None)),
            false => export_chosen_instances(bridge, &chosen)
                .map(|(exported, ending)| (exported, Some(ending))),
        };
        (exported, read.join().expect("Reading the stores panicked"))
    });
    let ((exported, _ending), read) = match (exported, read) {
        (Ok(exported), Ok(read)) => (exported, read),
        (Err(error), _) | (_, Err(error)) => {
            return refused(format!("the capture failed: {error:#}"));
        }
    };
    let captured_ms = elapsed_ms(started);
    drop(capturing);
    let mut parents = Vec::new();
    let unordered = (plans.iter().zip(&read))
        .map(|((store, plan), (_, pushed))| {
            let kept = sent.order.get(*store);
            let kept = kept.map(|kept| (kept, pushed.as_ref().and_then(Option::as_ref)));
            let rows = plan.unordered(kept);
            parents.extend(
                rows.iter()
                    .map(|row| plan.studio_place((bridge, runtime), *row)),
            );
            rows
        })
        .collect::<Vec<_>>();
    let copies = (plans.iter())
        .flat_map(|(_, plan)| &plan.alone)
        .map(|(entry, _)| ChosenInstance {
            path_segments: entry.path_segments.clone(),
            path_ordinals: (entry.path_ordinals.iter())
                .map(|ordinal| *ordinal as usize)
                .collect(),
            debug_id: (entry.fields.as_ref()).map_or_else(String::new, |f| f.debug_id.clone()),
        })
        .collect::<Vec<_>>();
    let (mut premise, mut kept) = (ScopedPremise::Held, None);
    let mut copied = Vec::new();
    if proof.is_some() || !copies.is_empty() || !parents.is_empty() {
        let classes = (plans.iter())
            .flat_map(|(_, plan)| plan.classes_alone())
            .collect::<BTreeSet<_>>();
        let mut look = KeptProof::request(proof);
        look["propertySchemaClasses"] = json!((!classes.is_empty()).then_some(&classes));
        look["copies"] = json!((!copies.is_empty()).then_some(&copies));
        let steps = (!parents.is_empty())
            .then(|| ("getEditorNamesakes", json!({ "parents": parents })))
            .into_iter();
        let Ok((orders, state)) = studio_change_state_after(bridge, runtime, steps.collect(), look)
        else {
            return refused("Studio's state did not read");
        };
        let orders = match child_orders(orders.first(), unordered) {
            Ok(orders) => orders,
            Err(reason) => return refused(format!("{reason:#}")),
        };
        kept = KeptProof::told(&state, proof);
        let read = conversions_in(&state, classes)
            .and_then(|conversions| copies_in(&state, &copies, &conversions));
        if proof.is_some() && state["pushProofMatches"] != true {
            let since = ProofScope::parse(&state["pushProofScope"]);
            if !StructurePull::all_hold(plans.iter_mut().map(|(_, plan)| plan), &since) {
                return refused("Studio moved outside the captured instances during the capture");
            }
            premise = ScopedPremise::Inside;
        }
        let Ok(read) = read else {
            return refused("the copies of the instances did not read");
        };
        copied = read;
        for ((_, plan), orders) in plans.iter_mut().zip(orders) {
            plan.take_orders(orders);
        }
    }
    let captured = exported.into_iter().map(|(service, parts)| {
        let rows = CapturedRows::of(&service, parts);
        rows.map_err(|error| Refused::of(&service, format!("{error:#}")))
            .map(|rows| (service, rows))
    });
    let captured = match captured.collect::<std::result::Result<_, _>>() {
        Ok(captured) => captured,
        Err(refusal) => return refused(refusal),
    };
    let settled = settled(
        (&mut plans, (captured, copied), read),
        (held, sent, for_files),
        &known,
    )?;
    let (stores, whole) = match settled {
        Ok(settled) => settled,
        Err(refusal) => return refused(refusal),
    };
    log_global(
        5,
        format_args!(
            "[renium] baseline: {roots} instances and what left settled in {} files: planned in {planned_ms:.1}ms, captured after {captured_ms:.1}ms, {:.1}ms in all",
            stores.len(),
            elapsed_ms(started)
        ),
    );
    Ok(Ok(TouchedStores {
        stores,
        premise,
        kept,
        whole,
    }))
}

/// `KnownIds` of the instances of each service.
pub(crate) type KnownOf<'k> = &'k dyn Fn(&str, &[u64]) -> Vec<Option<String>>;

/// The stores of `held` that Studio `touched` or pushes `sent` something of,
/// each with what it touched there.
pub(crate) fn stores_touched<'h>(
    (held, sent): (&'h ProjectSnapshot, &Sent),
    touched: &'h TouchedServices,
    known: KnownOf<'_>,
) -> std::result::Result<Vec<OfStore<'h>>, Refused> {
    let stores = held_stores(held);
    let mut of_stores = Vec::new();
    for (service, entries) in touched {
        let entries = (entries.as_deref().unwrap_or_default(), sent);
        let found = by_stores(service, &stores, entries, &|ids| known(service, ids));
        of_stores.extend(found.map_err(|reason| Refused::of(service, reason))?);
    }
    Ok(of_stores)
}

/// The plan of each store with its path.
type StorePlans<'t> = Vec<(&'t Path, StructurePull<'t>)>;

/// What the plan of each of `stores` is, in their order.
pub(crate) fn plans_of<'t>(
    stores: &'t [OfStore<'_>],
    known: KnownOf<'_>,
) -> std::result::Result<StorePlans<'t>, Refused> {
    (stores.iter())
        .map(|(target, store, bytes, entries)| {
            let service = &target[0];
            StructurePull::plan(target, bytes, entries, &|ids| known(service, ids))
                .map(|plan| (*store, plan))
                .map_err(|reason| Refused::of(service, reason))
        })
        .collect()
}

/// What each plan reads of its store: `StructurePull::references`, and what
/// pushes changed the instances of, or `None` where no id tells that.
type ReadOfStore<'f> = (Vec<(usize, usize)>, Option<Option<PushedStore<'f>>>);

/// The files that hold something else than Studio, by what was `captured` of
/// each service for the roots of its `plans`, one plan's after another's, with
/// the copies of their instances read by themselves; and the services whose
/// stores refer to what changed places.
#[allow(clippy::type_complexity)]
pub(crate) fn settled(
    (plans, (mut captured, copied), read): (
        &mut StorePlans<'_>,
        (HashMap<String, CapturedRows>, Vec<CapturedInstance>),
        Vec<ReadOfStore<'_>>,
    ),
    (held, sent, for_files): (&ProjectSnapshot, &Sent, bool),
    known: KnownOf<'_>,
) -> Result<std::result::Result<(Vec<TouchedStore>, BTreeSet<String>), Refused>> {
    let mut roots = BTreeMap::<_, Vec<_>>::new();
    for (_, plan) in plans.iter() {
        (roots.entry(plan.service.to_string()).or_default()).push(plan.roots.len());
    }
    let mut apart = HashMap::new();
    for (service, roots) in &roots {
        let rows = captured.remove(service).unwrap_or_default();
        match rows.apart(roots) {
            Ok(rows) => apart.insert(service.as_str(), rows.into_iter()),
            Err(reason) => return refused(Refused::of(service, reason)),
        };
    }
    let mut copied = copied.into_iter();
    let (mut stores, mut told) = (Vec::new(), BTreeSet::new());
    let mut moved = StructuralChanges::new();
    for ((store, plan), (references, pushed)) in plans.iter_mut().zip(read) {
        let service = plan.service;
        if let Some(None) = pushed {
            return refused(Refused::of(service, "a push changed what no id tells"));
        }
        let captured = apart.get_mut(service).and_then(Iterator::next);
        let mut captured = captured.context("A plan has no rows of its own")?;
        captured.alone.extend((&mut copied).take(plan.alone.len()));
        let files = plan.files(
            (held, store),
            captured,
            &|ids| known(service, ids),
            (&references, sent.values.get(*store), for_files),
            pushed.flatten().as_ref(),
            &mut told,
        );
        match files {
            Ok((files, changes)) => {
                stores.extend(files);
                if !changes.is_empty() {
                    (moved.entry(service.to_string()).or_default()).extend(changes);
                }
            }
            Err(reason) => return refused(Refused::of(service, reason)),
        }
    }
    for service in roots.keys() {
        if let Err(reason) = sent.scripts_told(service, &told, held) {
            return refused(Refused::of(service, reason));
        }
    }
    let mut whole = BTreeSet::new();
    for changes in moved {
        let changes = StructuralChanges::from([changes]);
        whole.append(&mut referring_services_for_changes(held, &changes)?);
    }
    Ok(Ok((stores, whole)))
}

/// Studio's order of the children of each plan's `unordered` rows, as `answer`
/// tells it for all of these after each other.
fn child_orders(
    answer: Option<&Value>,
    unordered: Vec<BTreeSet<usize>>,
) -> Result<Vec<Vec<ChildOrder>>> {
    let told = answer.and_then(|answer| answer["namesakes"].as_array());
    let mut told = told.into_iter().flatten();
    let mut order = |parent| {
        let children =
            (told.next()).context("Studio does not tell the order of same-named instances")?;
        let children = string_list(children).context("Studio has a parent elsewhere")?;
        let children = debug_numbers(&children).map_err(anyhow::Error::msg)?;
        Ok(ChildOrder { parent, children })
    };
    (unordered.into_iter())
        .map(|rows| rows.into_iter().map(&mut order).collect())
        .collect()
}
