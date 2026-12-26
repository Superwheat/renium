//! A pull of the instances Studio added, removed, renamed, moved or changed
//! alone: the plugin exports those that stand there now with all below them,
//! and the held stores take them in place of what they held. Every doubt
//! leaves the pull to the capture of the services.

use super::instance_pull::{
    INSTANCE_PULL_ROWS, camera_names, children_of, files_of_other_text, names_refused, refused,
    stands_within, subtree, too_many,
};
use super::*;
use crate::settings::bytecode::blocks::{UnlikeValues, decode_rows_with_structure};
use crate::settings::bytecode::property_edit::{RetainedPropertyColumns, decode_for_property_edit};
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
    orders: Vec<ChildOrder>,
}

/// The children of an instance that share their names with others, by their
/// debug numbers in Studio's order: a child that leaves may have another take
/// its place among them.
pub(crate) struct ChildOrder {
    pub(crate) parent: usize,
    pub(crate) children: Vec<u64>,
}

/// A touched instance no other touched one stands above.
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
pub(crate) struct CapturedRows {
    /// Each captured instance with its debug number and its parent among
    /// them; its references name the service, then these, then `outside`.
    pub(crate) rows: Vec<(u64, Option<usize>, SettingsBytecodeInstance)>,
    /// The other instances of the service the captured ones refer to.
    pub(crate) outside: Vec<u64>,
    /// The text of each script among the rows.
    pub(crate) texts: Vec<(usize, String)>,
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
}

/// A store as Studio holds it now, and what changed places in it.
pub(crate) type RestructuredStore = (Vec<u8>, Vec<StructuralPathChange>);

fn debug_numbers(ids: &[String]) -> Taken<Vec<u64>> {
    (ids.iter().map(|id| debug_number(id)).collect::<Option<_>>())
        .ok_or_else(|| "Studio names an instance by no debug id".into())
}

impl<'t> StructurePull<'t> {
    /// Plans the pull of what `entries` say of `service` over its held store
    /// `bytes`, or says why there is none.
    pub(crate) fn plan(
        service: &'t str,
        bytes: &[u8],
        entries: &'t [TouchedInstance],
        known: KnownIds<'_>,
    ) -> Taken<Self> {
        if service == crate::roblox::schema::MATERIAL_SERVICE_CLASS {
            return Err("MaterialService keeps a stored value no capture holds".into());
        }
        let unread = |_| "the store does not decode".to_string();
        let (mut document, retained) = decode_for_property_edit(bytes).map_err(unread)?;
        let ids = crate::settings::bytecode::blocks::BlockStore::open(bytes)
            .and_then(|store| store.extract_unique_ids_and_root_camera(&mut document.instances))
            .map_err(unread)?;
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
                }
                "values" if plan.camera.as_ref() == Some(&entry.path_segments) => {}
                "values" | "subtree" if entry.path_segments.len() > 1 => touched.push(entry),
                _ => return Err("the service itself changed".into()),
            }
        }
        let mut most = 0;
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
                    let parent = match entry.path_segments.len() {
                        2 => 0,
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
        if most > INSTANCE_PULL_ROWS {
            return Err(format!(
                "more than {INSTANCE_PULL_ROWS} stored instances stand under the touched ones"
            ));
        }
        Ok(plan)
    }

    fn row_of(&self, debug_id: &str, known: KnownIds<'_>) -> Taken<usize> {
        let number = debug_number(debug_id).ok_or("Studio names an instance by no debug id")?;
        Ok(self.rows_of(&[number], known)?[0])
    }

    fn rows_of(&self, numbers: &[u64], known: KnownIds<'_>) -> Taken<Vec<usize>> {
        (known(numbers).into_iter())
            .map(|id| self.rows.get(id?.as_str()).copied().flatten())
            .collect::<Option<_>>()
            .ok_or_else(|| "a touched instance is none the store is known to hold".into())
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
        names.reverse();
        names
    }

    /// Has the store take these orders.
    pub(crate) fn take_orders(&mut self, orders: Vec<ChildOrder>) {
        self.orders = orders;
    }

    /// Whether a change Studio reports since the pull's proof leaves its
    /// capture what a whole pull would capture.
    pub(crate) fn holds(&self, entry: &TouchedInstance) -> bool {
        entry.kind == "values"
            && entry.fields.is_some()
            && names_refused(entry, true).is_none()
            && (self.camera.as_ref() == Some(&entry.path_segments)
                || (self.roots.iter()).any(|root| {
                    root.entry.path_segments == entry.path_segments
                        && root.entry.path_ordinals == entry.path_ordinals
                        || stands_within(entry, root.entry)
                }))
    }

    /// Whether `holds` is true of all Studio reports in `since` for the services
    /// of `plans`, and it moved in no other.
    pub(crate) fn all_hold<'p>(
        plans: impl IntoIterator<Item = &'p Self> + Clone,
        since: &ProofScope,
    ) -> bool
    where
        't: 'p,
    {
        let ProofScope::Services { touched, .. } = since else {
            return false;
        };
        (touched.iter()).all(|(service, since)| {
            let plan = (plans.clone().into_iter()).find(|plan| plan.service == service);
            (plan.zip(since.as_ref()))
                .is_some_and(|(plan, since)| since.iter().all(|e| plan.holds(e)))
        })
    }

    /// The held rows that refer to others by position, each with one it names.
    pub(crate) fn references(&self) -> Result<Vec<(usize, usize)>> {
        self.retained.positions_held()
    }

    /// The files of `held`, the store at `store` and those of the captured
    /// scripts, that hold something else than Studio does, and what changed
    /// places in the store: `captured` and the rest as `apply` takes them. Of a
    /// script that took a new place Studio does not say whether its text
    /// changed too.
    pub(crate) fn files(
        &mut self,
        (held, store): (&ProjectSnapshot, &Path),
        mut captured: CapturedRows,
        known: KnownIds<'_>,
        as_pulled: (&[(usize, usize)], Option<&UnlikeValues>, bool),
        pushed: Option<&PushedStore<'_>>,
    ) -> Taken<(Vec<TouchedStore>, Vec<StructuralPathChange>)> {
        let texts = (std::mem::take(&mut captured.texts).into_iter())
            .map(|(at, text)| {
                let id = unique_id_text(&captured.rows[at].2.properties);
                let row = id.and_then(|id| self.rows.get(id.trim()).copied().flatten());
                Ok((
                    row.ok_or("a captured script is none the store holds")?,
                    text,
                ))
            })
            .collect::<Taken<Vec<_>>>()?;
        let scripts = files_of_other_text(
            (&mut self.document, &mut self.retained),
            (held, store),
            texts,
        )?;
        let (_, _, for_files) = as_pulled;
        let (mut files, mut changed) = (Vec::new(), Vec::new());
        if let Some((now, changes)) = self.apply(captured, known, as_pulled, pushed)? {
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
                now,
                restructured,
            });
            changed = changes;
        }
        files.extend(scripts.into_iter().map(|(path, now)| TouchedStore {
            service: self.service.to_string(),
            path,
            now,
            restructured: None,
        }));
        Ok((files, changed))
    }

    /// The store with `captured`, all the plugin holds of the roots, in place
    /// of what it held of them, its rows in the order a capture gives them
    /// where `in_order` says so; `None` where a pull counts that as no change.
    /// `references` are the held ones; the capture holds every row pushes
    /// `sent`. Those that `pushed` other instances leave the files as they are
    /// where a pull counts what Studio holds beside them as no change.
    pub(crate) fn apply(
        &mut self,
        captured: CapturedRows,
        known: KnownIds<'_>,
        (references, sent, in_order): (&[(usize, usize)], Option<&UnlikeValues>, bool),
        pushed: Option<&PushedStore<'_>>,
    ) -> Taken<Option<RestructuredStore>> {
        let database = rbx_reflection_database::get().map_err(|_| "no reflection database")?;
        let is_a = |class: &str, bases: &[&str]| {
            (database.classes.get(class)).is_some_and(|class| {
                (database.superclasses_iter(class)).any(|class| bases.contains(&class.name))
            })
        };
        let CapturedRows { rows, outside, .. } = captured;
        let outside = self.rows_of(&outside, known)?;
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
                    let root = (self.roots.get(tops.len()))
                        .filter(|root| debug_number(root.debug_id) == Some(*debug))
                        .ok_or("the capture holds other roots than asked")?;
                    root_of.push(tops.len());
                    tops.push((at, root));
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
        let sent = sent.into_iter().flat_map(|sent| sent.keys()).chain(changed);
        if sent.into_iter().any(|row| !captured_at.contains_key(row))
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
        if let Some((at, _)) =
            (tops.iter()).find(|(at, _)| parent_now[*at] < count && left_of(parent_now[*at]))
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
        // The file of a script goes by its values.
        let scripts_beside = (self.document.instances.iter().enumerate())
            .filter(|(row, held)| {
                in_order
                    && crate::editor::sync::is_lua_source_class(&held.class_name)
                    && !left_of(*row)
            })
            .map(|(row, _)| row);
        let mut kept_rows = (number.iter().copied().filter(|row| *row < count))
            .chain(scripts_beside)
            .collect::<Vec<_>>();
        kept_rows.sort_unstable();
        (self.retained.materialize(&mut self.document, &kept_rows))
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

        let scripts = self.script_paths();
        let mut arrived = (tops.iter())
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

        let mut order = subtree_in_order(&self.children, 0);
        if order.len() != count + new - self.gone.len() {
            return Err("an instance of the store stands nowhere".into());
        }
        if !in_order {
            let name = |row: usize| match captured_at.get(&row) {
                Some(at) => rows[*at].2.name.as_str(),
                None => self.document.instances[row].name.as_str(),
            };
            let held = (count, &*gone, &arrivals);
            order = in_place(&self.children, held, name, (&order, &reordered));
        }
        let mut stands = vec![None; count + new];
        for (at, row) in order.iter().enumerate() {
            stands[*row] = Some(at);
        }

        let numbers = std::iter::once(0)
            .chain(number.iter().copied())
            .chain(outside)
            .map(Some)
            .collect::<Vec<_>>();
        let (mut as_held, mut as_named) = (true, true);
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
            && (in_order || order.iter().copied().eq(0..count));
        if (as_held || as_named) && placed_alike && pushed.is_none() {
            return Ok(None);
        }
        let mut captured = number
            .iter()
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

        let mut parents = vec![None; count + new];
        for &row in &order {
            for child in &self.children[row] {
                parents[*child] = stands[row];
            }
        }
        let mut held = (std::mem::take(&mut self.document.instances).into_iter())
            .map(Some)
            .collect::<Vec<_>>();
        self.document.instances = (order.iter())
            .map(|row| {
                let mut instance = match taken.remove(row) {
                    Some(taken) => taken,
                    None => {
                        let mut kept = held[*row].take()?;
                        remap_references(&mut kept, &stands);
                        kept
                    }
                };
                instance.parent_index = parents[*row];
                Some(instance)
            })
            .collect::<Option<_>>()
            .ok_or("an instance stands in two places")?;
        let of_order = order.iter().map(|row| scripts.get(*row).cloned().flatten());
        if !of_order.eq(self.script_paths()) || self.gone.iter().any(|row| scripts[*row].is_some())
        {
            return Err("a script stands in another file".into());
        }
        if let Some(pushed) = pushed {
            let came = order.iter().enumerate().filter(|(_, row)| **row >= count);
            self.take_ids(pushed, came.map(|(at, _)| at))?;
            if self.stands_in(pushed, &captured)? {
                return Ok(Some((pushed.files.to_vec(), changes)));
            }
        }
        let bytes = (self.retained.encode_restructured(&self.document))
            .map_err(|_| "the store does not encode")?;
        Ok(Some((bytes, changes)))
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

    /// Whether a pull counts what the store holds now, of which the rows at
    /// `captured` came from Studio, as what the files hold.
    fn stands_in(&self, pushed: &PushedStore<'_>, captured: &[usize]) -> Taken<bool> {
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
        let in_order = super::studio_order::disorder(&pushed.structure, &self.document);
        if rows.len() != files.len()
            || in_files.contains(&None)
            || in_order.is_some_and(|disorder| disorder.moves_namesakes())
        {
            return Ok(false);
        }
        let held = captured.iter().filter_map(|row| in_files[*row]);
        let held = decode_rows_with_structure(pushed.files, files, &held.collect::<Vec<_>>())
            .map_err(|_| "the files' instances do not read")?;
        let (mut as_held, mut as_named) = (true, true);
        for (row, held) in captured.iter().zip(&held) {
            let mut row = rows[*row].clone();
            remap_references(&mut row, &in_files);
            let same = pulled_instance_values_unchanged(held, &row, Some(self.service));
            let Ok(Some((same_held, same_named))) = same else {
                return Err("an enum item of a changed instance gains its type".into());
            };
            let same_id = held.properties.get("UniqueId") == row.properties.get("UniqueId");
            as_held &= same_held && same_id;
            as_named &= same_named && same_id;
        }
        Ok(as_held || as_named)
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

/// Has what `row` refers to by position stand where `places` says.
fn remap_references(row: &mut SettingsBytecodeInstance, places: &[Option<usize>]) {
    for value in (row.properties.values_mut()).chain(row.attributes.values_mut()) {
        remap_ref_indices_in_value(value, places);
    }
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
    let known = |service: &str, ids: &[u64]| {
        (bridge
            .captured_identities
            .of(runtime, service, ids)
            .into_iter())
        .map(|id| id.map(|id| id.to_string()))
        .collect::<Vec<_>>()
    };
    let stores = held_stores(held);
    let mut plans = Vec::new();
    for (service, entries) in touched {
        let entries = entries.as_deref().unwrap_or_default();
        let store = stores.iter().find(|(name, ..)| name == service);
        let Some((_, store, SnapshotEntry::File(bytes))) = store else {
            return refused(Refused::of(service, "the baseline holds no store of it"));
        };
        match StructurePull::plan(service, bytes, entries, &|ids| known(service, ids)) {
            Ok(plan) => plans.push((store, bytes, plan)),
            Err(reason) => return refused(Refused::of(service, reason)),
        }
    }
    let roots = (plans.iter()).map(|(.., plan)| (plan.service, plan.roots.len()));
    if let Some(too_many) = too_many(roots.clone()) {
        return refused(too_many);
    }
    let roots = roots.map(|(_, roots)| roots).sum::<usize>();
    let chosen = (plans.iter())
        .filter(|(.., plan)| !plan.roots.is_empty())
        .map(|(.., plan)| {
            let roots = (plan.roots.iter())
                .map(|root| ChosenInstance {
                    path_segments: root.entry.path_segments.clone(),
                    path_ordinals: (root.entry.path_ordinals.iter())
                        .map(|ordinal| *ordinal as usize)
                        .collect(),
                    debug_id: root.debug_id.to_string(),
                })
                .collect();
            (plan.service.to_string(), roots)
        })
        .collect::<ChosenInstances>();
    let planned_ms = elapsed_ms(started);
    let (exported, read) = std::thread::scope(|scope| {
        let read = scope.spawn(|| {
            (plans.iter())
                .map(|(_, held, plan)| {
                    let files = sent.stores.get(plan.service);
                    let pushed = files.map(|files| PushedStore::of(held, files));
                    Ok((plan.references()?, pushed.transpose()?))
                })
                .collect::<Result<Vec<_>>>()
        });
        let exported = match chosen.is_empty() {
            true => Ok(HashMap::new()),
            false => export_chosen_instances(bridge, &chosen),
        };
        (exported, read.join().expect("Reading the stores panicked"))
    });
    let (mut exported, read) = match (exported, read) {
        (Ok(exported), Ok(read)) => (exported, read),
        (Err(error), _) | (_, Err(error)) => {
            return refused(format!("the capture failed: {error:#}"));
        }
    };
    let captured_ms = elapsed_ms(started);
    for ((.., plan), (_, pushed)) in plans.iter_mut().zip(&read) {
        let kept = sent.order.get(plan.service);
        let kept = kept.map(|kept| (kept, pushed.as_ref().and_then(Option::as_ref)));
        match child_orders((bridge, runtime), plan, kept) {
            Ok(orders) => plan.take_orders(orders),
            Err(reason) => return refused(Refused::of(plan.service, format!("{reason:#}"))),
        }
    }
    let premise = match proof {
        None => ScopedPremise::Held,
        Some(proof) => {
            let state = bridge.call_for_runtime_with_timeout(
                "getStudioChangeState",
                json!({"start": false, "verifyPushProof": proof, "scopePushProof": true}),
                BridgeTarget::Edit,
                runtime,
                Some(Duration::from_secs(10)),
            )?;
            ensure_plugin_api_ok(&state)?;
            let since = ProofScope::parse(&state["pushProofScope"]);
            if state["pushProofMatches"] == true {
                ScopedPremise::Held
            } else if StructurePull::all_hold(plans.iter().map(|(.., plan)| plan), &since) {
                ScopedPremise::Inside
            } else {
                return refused("Studio moved outside the captured instances during the capture");
            }
        }
    };
    let mut stores = Vec::new();
    let mut whole = BTreeSet::new();
    for ((store, _, plan), (references, pushed)) in plans.iter_mut().zip(read) {
        let service = plan.service;
        if let Some(None) = pushed {
            return refused(Refused::of(service, "a push changed what no id tells"));
        }
        let captured = match exported.remove(service) {
            Some(parts) => match CapturedRows::of(service, parts) {
                Ok(captured) => captured,
                Err(error) => return refused(Refused::of(service, format!("{error:#}"))),
            },
            None => CapturedRows {
                rows: Vec::new(),
                outside: Vec::new(),
                texts: Vec::new(),
            },
        };
        let as_pulled = (&*references, sent.values.get(service), for_files);
        let pushed = pushed.flatten();
        match plan.files(
            (held, store),
            captured,
            &|ids| known(service, ids),
            as_pulled,
            pushed.as_ref(),
        ) {
            Ok((files, changes)) => {
                if !changes.is_empty() {
                    let changes = StructuralChanges::from([(service.to_string(), changes)]);
                    whole.append(&mut referring_services_for_changes(held, &changes)?);
                }
                stores.extend(files);
            }
            Err(reason) => return refused(Refused::of(service, reason)),
        }
    }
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
        whole,
    }))
}

/// Studio's order of the children that `plan` does not tell (`unordered`).
fn child_orders(
    (bridge, runtime): (&BridgeServer, &str),
    plan: &StructurePull<'_>,
    kept: Option<(&Apart, Option<&PushedStore<'_>>)>,
) -> Result<Vec<ChildOrder>> {
    let asked = plan.unordered(kept);
    if asked.is_empty() {
        return Ok(Vec::new());
    }
    let parents = (asked.iter())
        .map(|row| {
            let (names, id) = plan.place_of(*row);
            let id =
                id.and_then(|id| (bridge.captured_identities).debug_id(runtime, plan.service, id));
            json!({ "pathSegments": names, "debugId": id })
        })
        .collect::<Vec<_>>();
    let answer = bridge.call_for_runtime_with_timeout(
        "getEditorNamesakes",
        json!({ "parents": parents }),
        BridgeTarget::Edit,
        runtime,
        Some(Duration::from_secs(10)),
    )?;
    let told = answer["namesakes"].as_array();
    let told = told.filter(|told| told.len() == asked.len());
    let told = told.context("Studio does not tell the order of same-named instances")?;
    (asked.into_iter().zip(told))
        .map(|(parent, children)| {
            let children = string_list(children).context("Studio has a parent elsewhere")?;
            let children = debug_numbers(&children).map_err(anyhow::Error::msg)?;
            Ok(ChildOrder { parent, children })
        })
        .collect()
}
