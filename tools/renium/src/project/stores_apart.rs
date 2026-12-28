//! The stores of two projects read by the instances a comparison of them
//! has something to say of.

use std::collections::{BTreeSet, HashMap, HashSet};

use anyhow::Result;
use rayon::prelude::*;
use serde_json::{Map, Value};

use super::place_diff::selected_sides;
use super::place_file::asked_service;
use super::version_control::{RowsOf, rows_placed_apart};
use crate::automation::reconcile::{rows_as_whole, under_ids_of};
use crate::editor::sync::is_lua_source_class;
use crate::rbx::model::ServiceFolders;
use crate::settings::bytecode::blocks::{
    decode_rows_with_structure, external_reference_targets, reads_in_blocks, rows_referring,
};
use crate::settings::bytecode::{
    SETTINGS_BINARY_VERSION, SettingsBytecode, SettingsBytecodeInstance, decode_settings_bytecode,
    for_each_reference,
};
use crate::settings::tree::DUPLICATE_REPAIR_GROUP_LIMIT;
use crate::system::files::service_settings_path;

/// What the place of a project is built with beside another project.
#[derive(Default)]
pub(super) struct Stores {
    /// The stores of the services that are not read whole.
    pub(super) read: HashMap<String, SettingsBytecode>,
    /// The namesakes to pair by their ids, by their services.
    pub(super) twins: Vec<(String, String)>,
}

/// How many instances the comparisons of this process left out.
#[cfg(test)]
pub(crate) static LEFT_OUT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(test)]
thread_local! {
    /// Whether the comparisons of this thread read every instance.
    pub(crate) static READS_ALL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// One service of two projects: its stores, and of each its instances with
/// the rows the other does not hold the same, the row of the other that each
/// is, and which of its instances a comparison may pair with others than those
/// of their ids.
struct Apart {
    service: String,
    stores: [Vec<u8>; 2],
    sides: [RowsOf; 2],
    at: [Vec<Option<usize>>; 2],
    unsure: [Vec<bool>; 2],
}

fn store_of(stores: ServiceFolders<'_>, service: &str) -> Option<Vec<u8>> {
    std::fs::read(service_settings_path(&stores.folder(service))).ok()
}

impl Apart {
    fn of(held: [ServiceFolders<'_>; 2], service: &str) -> Option<Self> {
        let stores = [store_of(held[0], service)?, store_of(held[1], service)?];
        let (sides, at) = rows_placed_apart(&stores[0], &stores[1]).ok()??;
        Some(Self {
            service: service.to_string(),
            sides,
            at,
            stores,
            unsure: Default::default(),
        })
    }

    /// Whether the other side holds at least half of each side the same.
    fn mostly_same(&self) -> [bool; 2] {
        let same = |(all, rows): &RowsOf| rows.len() <= all.instances.len() / 2;
        self.sides.each_ref().map(same)
    }

    /// Whether an id names the same instance on both sides. Two captures give
    /// the same instances ids of their own.
    fn shares_ids(&self) -> bool {
        self.mostly_same().contains(&true)
    }
}

/// The namesakes of which a value that differs names one or what is under it:
/// a comparison that pairs them by what they hold does not see that the value
/// names another. Each stands at the same place on both sides.
fn named_twins(services: &[Apart]) -> Result<Vec<(String, String)>> {
    let known = || services.iter().filter(|service| service.shares_ids());
    let mut named = Named::default();
    for Apart { stores, sides, .. } in known() {
        for (store, (structure, rows)) in stores.iter().zip(sides) {
            named.add_all(&read_rows(store, &structure.instances, rows)?);
        }
    }
    let mut twins_of_all = Vec::new();
    if named.ids.is_empty() && named.ends.is_empty() {
        return Ok(twins_of_all);
    }
    for Apart { service, sides, .. } in known() {
        let sides = sides
            .each_ref()
            .map(|(structure, _)| &structure.instances[..]);
        let twins = sides.map(|instances| {
            let mut named = named.within(instances);
            mark_above(instances, &mut named);
            twins(instances, &named)
        });
        let ids = (sides.into_iter().zip(&twins))
            .flat_map(|(instances, twins)| ids_of(instances, twins))
            .collect::<HashSet<_>>();
        let [one, other] = sides.map(|instances| {
            let place = |row| {
                let instance: &SettingsBytecodeInstance = &instances[row];
                let place = (names_to(instances, row), instance.class_name.as_str());
                (instance.settings_id.as_str(), place)
            };
            let rows = rows_of(instances, &ids);
            rows.into_iter().map(place).collect::<HashMap<_, _>>()
        });
        let same = one
            .iter()
            .filter(|(id, place)| other.get(*id) == Some(*place));
        twins_of_all.extend(same.map(|(id, _)| (service.clone(), id.to_string())));
    }
    Ok(twins_of_all)
}

/// The twins of `services` in two projects and, where a comparison in
/// words of what is `asked` reads them, their stores without the instances both
/// hold the same and a comparison in words does not name. It reads the ones
/// that differ, the twins it may pair them with, the ones that refer to any
/// it may pair otherwise and every script, whose text stands in a file, with
/// all above these. What their values, those of the services read whole and
/// `asked` name and what stands beside any of them stand there without their
/// values.
pub(super) fn stores_apart(
    held: [ServiceFolders<'_>; 2],
    services: &BTreeSet<String>,
    asked: Option<&[String]>,
) -> Result<[Stores; 2]> {
    let all = (services.par_iter())
        .filter_map(|service| Apart::of(held, service))
        .collect::<Vec<_>>();
    let twins = named_twins(&all)?;
    let mut stores = [(); 2].map(|()| Stores {
        twins: twins.clone(),
        ..Default::default()
    });
    #[cfg(test)]
    let asked = asked.filter(|_| !READS_ALL.get());
    let Some(asked) = asked else {
        return Ok(stores);
    };
    let apart = |mut apart: Apart| {
        if !apart.shares_ids() {
            apart.stores[1] = under_ids_of(&apart.stores[0], &apart.stores[1]).ok()??;
            (apart.sides, apart.at) =
                rows_placed_apart(&apart.stores[0], &apart.stores[1]).ok()??;
        }
        apart.unsure = pairs_unsurely(&apart.sides, &apart.at);
        (apart.mostly_same() == [true; 2]).then_some(apart)
    };
    let mut apart = (all.into_par_iter().filter_map(apart)).collect::<Vec<_>>();
    if apart.is_empty() {
        return Ok(stores);
    }
    let others = (services.iter())
        .filter(|service| apart.iter().all(|apart| apart.service != **service))
        .collect::<Vec<_>>();
    let mut into = Unsure {
        paths: (others.iter())
            .map(|service| vec![service.to_string()])
            .collect(),
        ..Default::default()
    };
    for apart in &apart {
        for ((structure, _), unsure) in apart.sides.iter().zip(&apart.unsure) {
            into.add(&structure.instances, unsure);
        }
    }
    let referring = (apart.par_iter())
        .map(|apart| apart.referring(&into))
        .collect::<Result<Vec<_>>>()?;
    for (apart, referring) in apart.iter_mut().zip(referring) {
        for ((_, rows), referring) in apart.sides.iter_mut().zip(referring) {
            rows.extend(referring);
            rows.sort_unstable();
            rows.dedup();
        }
    }
    let classes = (apart.iter().flat_map(|apart| &apart.sides))
        .flat_map(|(structure, rows)| rows.iter().map(|row| &structure.instances[*row]))
        .map(|instance| instance.class_name.as_str())
        .collect::<HashSet<_>>();
    let whole = (apart.par_iter())
        .map(Apart::read_whole)
        .collect::<Result<Vec<_>>>()?;
    let mut named = Named::default();
    (whole.iter().flatten()).for_each(|(_, read)| named.add_all(read));
    for service in others {
        for store in (held.into_iter()).filter_map(|held| store_of(held, service)) {
            named.add_store(&store)?;
        }
    }
    let documents = (apart.par_iter().zip(whole))
        .map(|(apart, whole)| apart.documents(whole, &named, &classes, asked))
        .collect::<Result<Vec<_>>>()?;
    for (apart, documents) in apart.iter().zip(documents) {
        for (stores, document) in stores.iter_mut().zip(documents) {
            stores.read.insert(apart.service.clone(), document);
        }
    }
    Ok(stores)
}

/// What the values of some instances refer to: ids, and paths as the steps
/// from one name to the next, of which `ends` are the last.
#[derive(Default)]
struct Named {
    ids: HashSet<String>,
    steps: HashMap<(usize, String), usize>,
    ends: HashSet<usize>,
}

impl Named {
    fn add_all(&mut self, rows: &[SettingsBytecodeInstance]) {
        for value in
            (rows.iter()).flat_map(|row| row.properties.values().chain(row.attributes.values()))
        {
            for_each_reference(value, &mut |reference| self.add(reference));
        }
    }

    /// Adds what a store refers to in others.
    fn add_store(&mut self, store: &[u8]) -> Result<()> {
        if !reads_in_blocks(store) {
            self.add_all(&decode_settings_bytecode(store)?.instances);
            return Ok(());
        }
        for target in external_reference_targets(store, None)?.1 {
            self.ids.extend(target.ids);
            self.add_path(target.path_segments.unwrap_or_default());
        }
        Ok(())
    }

    fn add(&mut self, reference: &Map<String, Value>) {
        for selector in ["settingsId", "instanceId"] {
            let id = reference.get(selector).and_then(Value::as_str);
            self.ids.extend(id.map(str::to_string));
        }
        let path = reference.get("pathSegments").and_then(Value::as_array);
        if let Some(path) = path {
            let names = path.iter().map(|name| name.as_str().unwrap_or_default());
            self.add_path(names.map(str::to_string));
        }
    }

    fn add_path(&mut self, names: impl IntoIterator<Item = String>) {
        let end = names.into_iter().fold(0, |at, name| {
            let next = self.steps.len() + 1;
            *self.steps.entry((at, name)).or_insert(next)
        });
        self.ends.insert(end);
    }

    /// Which instances of a store an id or the names of a path lead to.
    fn within(&self, instances: &[SettingsBytecodeInstance]) -> Vec<bool> {
        let mut reached = Vec::<Option<usize>>::with_capacity(instances.len());
        for instance in instances {
            let from = instance
                .parent_index
                .map_or(Some(0), |parent| reached[parent]);
            let to = from.and_then(|at| self.steps.get(&(at, instance.name.clone())));
            reached.push(to.copied());
        }
        (instances.iter().zip(reached))
            .map(|(instance, reached)| {
                self.ids.contains(&instance.settings_id)
                    || reached.is_some_and(|at| self.ends.contains(&at))
            })
            .collect()
    }
}

/// The instances a comparison may pair with others than those of their ids:
/// their ids, and the names from its service down of each that stands under
/// none of them.
#[derive(Default)]
struct Unsure {
    ids: HashSet<String>,
    paths: HashSet<Vec<String>>,
}

impl Unsure {
    fn add(&mut self, instances: &[SettingsBytecodeInstance], unsure: &[bool]) {
        for (row, instance) in (instances.iter().enumerate()).filter(|(row, _)| unsure[*row]) {
            self.ids.insert(instance.settings_id.clone());
            if instance.parent_index.is_none_or(|parent| !unsure[parent]) {
                self.paths.insert(names_to(instances, row));
            }
        }
    }
}

impl Apart {
    /// The instances of each side that refer to one of `into`, or to one no
    /// store tells of.
    fn referring(&self, into: &Unsure) -> Result<[Vec<usize>; 2]> {
        if into.ids.is_empty() && into.paths.is_empty() {
            return Ok(Default::default());
        }
        let of_side = |side: usize| {
            let instances = &self.sides[side].0.instances;
            let own = (instances.iter())
                .map(|instance| instance.settings_id.as_str())
                .collect::<HashSet<_>>();
            rows_referring(&self.stores[side], |id, place, path| {
                place.is_some_and(|row| self.unsure[side].get(row) != Some(&false))
                    || id.is_some_and(|id| {
                        into.ids.contains(id) || path.is_empty() && !own.contains(id)
                    })
                    || (1..=path.len()).any(|names| into.paths.contains(&path[..names]))
            })
        };
        Ok([of_side(0)?, of_side(1)?])
    }

    /// The instances of each side that are read whole, by their rows.
    fn read_whole(&self) -> Result<[Whole; 2]> {
        let mut ids = HashSet::new();
        for ((structure, rows), unsure) in self.sides.iter().zip(&self.unsure) {
            let instances = &structure.instances;
            let mut whole = with_above(instances, rows);
            let twins = twins(instances, &whole);
            for (row, instance) in instances.iter().enumerate() {
                whole[row] |= twins[row]
                    || unsure[row]
                    || instance.parent_index.is_none()
                    || is_lua_source_class(&instance.class_name);
            }
            mark_above(instances, &mut whole);
            ids.extend(ids_of(instances, &whole));
        }
        let of_side = |side: usize| {
            let instances = &self.sides[side].0.instances;
            let rows = rows_of(instances, &ids);
            let read = read_rows(&self.stores[side], instances, &rows)?;
            anyhow::Ok((rows, read))
        };
        Ok([of_side(0)?, of_side(1)?])
    }

    /// Both documents: what is read `whole`, and without its values what
    /// `named` and `asked` lead to and one of each of `classes` that both
    /// sides hold the same, since a member all of a class lack on one side
    /// came with a Studio version; with what stands above and beside any.
    fn documents(
        &self,
        whole: [Whole; 2],
        named: &Named,
        classes: &HashSet<&str>,
        asked: &[String],
    ) -> Result<[SettingsBytecode; 2]> {
        let asked = (asked.iter())
            .filter(|path| asked_service(path) == Some(&self.service))
            .cloned()
            .collect::<Vec<_>>();
        let documents = self.sides.each_ref().map(|(structure, _)| &**structure);
        let selected = match asked.is_empty() {
            true => documents.map(|document| vec![false; document.instances.len()]),
            false => selected_sides(documents, &asked)?,
        };
        let mut ids = HashSet::new();
        for (side, selected) in selected.iter().enumerate() {
            let (instances, unlike) = (&documents[side].instances, &self.sides[side].1);
            let mut stand = named.within(instances);
            let mut classes = classes.clone();
            for (row, instance) in instances.iter().enumerate() {
                let top = instance.parent_index.is_none_or(|parent| !selected[parent]);
                stand[row] |= selected[row] && top
                    || unlike.binary_search(&row).is_err()
                        && classes.remove(instance.class_name.as_str());
            }
            whole[side].0.iter().for_each(|row| stand[*row] = true);
            mark_above(instances, &mut stand);
            let above = stand.clone();
            for (stand, instance) in stand.iter_mut().zip(instances) {
                *stand |= instance.parent_index.is_some_and(|parent| above[parent]);
            }
            ids.extend(ids_of(instances, &stand));
        }
        let mut side = 0;
        Ok(whole.map(|(whole, read)| {
            let instances = &documents[side].instances;
            side += 1;
            let stands = rows_of(instances, &ids);
            #[cfg(test)]
            LEFT_OUT.fetch_add(
                instances.len() - stands.len(),
                std::sync::atomic::Ordering::Relaxed,
            );
            let mut read = whole.into_iter().zip(read).peekable();
            let instances = (stands.iter())
                .map(|row| {
                    let read = read.next_if(|(whole, _)| whole == row);
                    let mut instance = read.map_or_else(|| instances[*row].bare(), |(_, row)| row);
                    instance.parent_index = (instance.parent_index)
                        .and_then(|parent| stands.binary_search(&parent).ok());
                    instance
                })
                .collect();
            SettingsBytecode {
                version: SETTINGS_BINARY_VERSION,
                instances,
            }
        }))
    }
}

/// Which instances of each side a comparison may pair with others than
/// those of their ids: the ones that stand there under another name,
/// class or parent, in another order or not at all, their twins, and all
/// under these.
fn pairs_unsurely(sides: &[RowsOf; 2], at: &[Vec<Option<usize>>; 2]) -> [Vec<bool>; 2] {
    let unlike = sides.each_ref().map(|(structure, rows)| {
        let instances = rows.iter().map(|row| {
            let instance = &structure.instances[*row];
            let parent = (instance.parent_index)
                .map(|parent| structure.instances[parent].settings_id.as_str());
            let place = (&instance.name, &instance.class_name, parent);
            (instance.settings_id.as_str(), place)
        });
        instances.collect::<HashMap<_, _>>()
    });
    [0, 1].map(|side| {
        let (structure, rows) = &sides[side];
        let instances = &structure.instances;
        let reordered = reordered(instances, &at[side]);
        let differ = [rows, &reordered[..]].concat();
        let mut unsure = twins(instances, &with_above(instances, &differ));
        reordered.into_iter().for_each(|row| unsure[row] = true);
        for row in rows {
            let id = instances[*row].settings_id.as_str();
            unsure[*row] |= unlike[0].get(id) != unlike[1].get(id);
        }
        with_under(instances, &mut unsure);
        unsure
    })
}

/// The instances right behind a namesake that stands behind them on the other
/// side, where each is the row `at` says: a path to one leads to another there.
fn reordered(instances: &[SettingsBytecodeInstance], at: &[Option<usize>]) -> Vec<usize> {
    if at.iter().flatten().is_sorted() {
        return Vec::new();
    }
    let mut last = HashMap::new();
    (instances.iter().zip(at).enumerate())
        .filter_map(|(row, (instance, at))| {
            let before = last.insert((instance.parent_index, &instance.name), (*at)?);
            (before > *at).then_some(row)
        })
        .collect()
}

/// The names from the service of an instance down to its own.
fn names_to(instances: &[SettingsBytecodeInstance], row: usize) -> Vec<String> {
    let mut names = std::iter::successors(Some(row), |row| instances[*row].parent_index)
        .map(|row| instances[row].name.clone())
        .collect::<Vec<_>>();
    names.reverse();
    names
}

/// The instances at `rows` of a store, as a whole document holds them.
fn read_rows(
    store: &[u8],
    instances: &[SettingsBytecodeInstance],
    rows: &[usize],
) -> Result<Vec<SettingsBytecodeInstance>> {
    let read = decode_rows_with_structure(store, instances, rows)?;
    rows_as_whole(instances, read, false)
}

/// Rows of a store and their instances.
type Whole = (Vec<usize>, Vec<SettingsBytecodeInstance>);

fn ids_of<'i>(
    instances: &'i [SettingsBytecodeInstance],
    marked: &[bool],
) -> impl Iterator<Item = &'i str> {
    (instances.iter().zip(marked))
        .filter_map(|(instance, marked)| marked.then_some(instance.settings_id.as_str()))
}

fn rows_of(instances: &[SettingsBytecodeInstance], ids: &HashSet<&str>) -> Vec<usize> {
    (instances.iter().enumerate())
        .filter(|(_, instance)| ids.contains(instance.settings_id.as_str()))
        .map(|(row, _)| row)
        .collect()
}

/// Marks `rows` and every instance above one.
fn with_above(instances: &[SettingsBytecodeInstance], rows: &[usize]) -> Vec<bool> {
    let mut marked = vec![false; instances.len()];
    rows.iter().for_each(|row| marked[*row] = true);
    mark_above(instances, &mut marked);
    marked
}

fn mark_above(instances: &[SettingsBytecodeInstance], marked: &mut [bool]) {
    for (row, instance) in instances.iter().enumerate().rev() {
        if let Some(parent) = instance.parent_index.filter(|_| marked[row]) {
            marked[parent] = true;
        }
    }
}

fn with_under(instances: &[SettingsBytecodeInstance], marked: &mut [bool]) {
    for (row, instance) in instances.iter().enumerate() {
        marked[row] |= instance.parent_index.is_some_and(|parent| marked[parent]);
    }
}

/// The instances of one name and class under one parent that a comparison
/// pairs by what they hold, where `differ` marks one of them, and all under
/// them.
fn twins(instances: &[SettingsBytecodeInstance], differ: &[bool]) -> Vec<bool> {
    let twins = |instance: &SettingsBytecodeInstance| {
        let parent = instance.parent_index.filter(|parent| differ[*parent])?;
        Some((parent, instance.name.clone(), instance.class_name.clone()))
    };
    let mut groups = HashMap::<_, (usize, bool)>::new();
    for (row, instance) in instances.iter().enumerate() {
        if let Some(twins) = twins(instance) {
            let (count, one_differs) = groups.entry(twins).or_default();
            *count += 1;
            *one_differs |= differ[row];
        }
    }
    let mut marked = (instances.iter())
        .map(|instance| {
            let group = twins(instance).map(|twins| groups[&twins]);
            matches!(group, Some((2..=DUPLICATE_REPAIR_GROUP_LIMIT, true)))
        })
        .collect::<Vec<_>>();
    with_under(instances, &mut marked);
    marked
}
