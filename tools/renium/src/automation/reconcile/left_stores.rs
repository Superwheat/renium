//! References out of the stores of a pull that takes some services alone.
//!
//! A reference into another store says the path of its target. Studio gives
//! the one it has now, and the store of a service that is not pulled can still
//! have the target under an older name.

use super::unlike_rows::store_changed;
use super::*;
use crate::bytecode::edit::{path_ordinals_from_value, path_segments_from_value};
use crate::bytecode::references::PlacedStores;
use crate::project::structural::{NamedById, named_by_id};
use crate::settings::bytecode::blocks::{
    SoughtStrings, decode_rows_with_structure, reads_in_blocks, rows_led_out, same_structure_frame,
};
use crate::settings::bytecode::{for_each_reference, for_each_reference_mut};
use crate::settings::instance::rows_by_id;

type Reference = Map<String, Value>;

/// The rows of a store by the one they are in and their name.
type Named = ahash::AHashMap<(Option<usize>, String), Vec<usize>>;

/// The stores by their `store_key` that a pull leaves as they are.
pub(crate) struct LeftStores {
    files: BTreeMap<String, PathBuf>,
    placed: PlacedStores,
    read: HashMap<String, Named>,
}

impl LeftStores {
    /// `None` where there are none.
    pub(crate) fn of(files: BTreeMap<String, PathBuf>) -> Option<Self> {
        let placed = PlacedStores::beside(files.values().next()?);
        Some(Self {
            files,
            placed,
            read: HashMap::new(),
        })
    }

    fn key<'k>(&'k self, reference: &'k Reference) -> Option<&'k str> {
        let segments = reference.get("pathSegments")?.as_array()?;
        let key = self.placed.store_of(segments)?;
        self.files.contains_key(key).then_some(key)
    }

    /// Whether one of them has an instance where `reference` leads.
    fn hold(&mut self, reference: &Reference) -> Result<bool> {
        let segments = reference.get("pathSegments");
        let (Some(key), Some(segments)) = (
            self.key(reference).map(str::to_string),
            segments.and_then(path_segments_from_value),
        ) else {
            return Ok(false);
        };
        let ordinals = reference.get("pathOrdinals");
        let ordinals = ordinals.and_then(path_ordinals_from_value);
        let ordinals = ordinals.unwrap_or_default();
        let above = self.placed.led_into(&segments).1 - 1;
        if !self.read.contains_key(&key) {
            let store = SettingsBytecode::held_structure(&fs::read(&self.files[&key])?)?;
            let mut named = Named::default();
            for (row, instance) in store.instances.iter().enumerate() {
                let place = (instance.parent_index, instance.name.clone());
                named.entry(place).or_default().push(row);
            }
            self.read.insert(key.clone(), named);
        }
        let mut at = None;
        for (depth, name) in segments.into_iter().enumerate().skip(above) {
            let ordinal = ordinals
                .get(depth)
                .map_or(0, |ordinal| ordinal.wrapping_sub(1));
            let rows = self.read[&key].get(&(at, name));
            at = rows.and_then(|rows| rows.get(ordinal)).copied();
            if at.is_none() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The store `pulled`, whose references to an instance of one of them say
    /// the path the `files` have for it, where Studio's leads nowhere there.
    /// `None` where that changes none.
    pub(crate) fn as_the_files_name(
        &mut self,
        pulled: &[u8],
        files: &[u8],
    ) -> Result<Option<Vec<u8>>> {
        if !reads_in_blocks(pulled) || !reads_in_blocks(files) {
            return Ok(None);
        }
        let services = self.files.keys().filter_map(|key| key.split('/').next());
        let sought = SoughtStrings::of(services, std::iter::empty(), std::iter::empty());
        // What Studio and the files hold alike needs no other path.
        let rows = rows_led_out(pulled, Some(files), &sought, |reference| {
            self.key(reference).is_some()
        })?;
        if rows.is_empty() {
            return Ok(None);
        }
        let here = SettingsBytecode::held_structure(pulled)?;
        let there = SettingsBytecode::held_structure(files)?;
        let held = rows_by_id(&here.instances, &there.instances);
        let (rows, stood) = (rows.into_iter())
            .filter_map(|row| Some((row, held[row]?)))
            .unzip::<_, _, Vec<_>, Vec<_>>();
        let now = decode_rows_with_structure(pulled, &here.instances, &rows)?;
        let was = decode_rows_with_structure(files, &there.instances, &stood)?;
        let mut renamed = BTreeMap::new();
        for ((row, mut now), was) in rows.into_iter().zip(now).zip(&was) {
            let mut changed = false;
            for (now, was) in [
                (&mut now.properties, &was.properties),
                (&mut now.attributes, &was.attributes),
            ] {
                for (name, value) in now {
                    let Some(was) = was.get(name).filter(|was| *was != value) else {
                        continue;
                    };
                    changed |= self.name_again(value, was)?;
                }
            }
            if changed {
                renamed.insert(row, now);
            }
        }
        if renamed.is_empty() {
            return Ok(None);
        }
        let rows = renamed.keys().copied().collect::<Vec<_>>();
        let named = store_changed(pulled, &here, &rows, |document| {
            for (row, instance) in renamed {
                document.instances[row] = instance;
            }
            Ok(())
        })?;
        Ok(Some(named))
    }

    /// Has the references in `value` be those in `was` that name the same
    /// instance of one of these stores by the path it has there.
    fn name_again(&mut self, value: &mut Value, was: &Value) -> Result<bool> {
        let (mut old, mut new) = (Vec::new(), Vec::new());
        for_each_reference(was, &mut |reference| old.push(reference.clone()));
        for_each_reference(value, &mut |reference| new.push(reference.clone()));
        if old.len() != new.len() {
            return Ok(false);
        }
        let mut again = Vec::with_capacity(old.len());
        for (old, new) in old.into_iter().zip(&new) {
            let id = new.get("debugId").filter(|id| id.is_string());
            let same = id.is_some() && old.get("debugId") == id;
            let stays = same && old != *new && self.hold(&old)? && !self.hold(new)?;
            again.push(stays.then_some(old));
        }
        let changed = again.iter().any(Option::is_some);
        let mut again = again.into_iter();
        if changed {
            for_each_reference_mut(value, &mut |reference| {
                if let Some(old) = again.next().flatten() {
                    *reference = old;
                }
            });
        }
        Ok(changed)
    }
}

fn references_of(row: &SettingsBytecodeInstance) -> Vec<Reference> {
    let mut references = Vec::new();
    for value in row.properties.values().chain(row.attributes.values()) {
        for_each_reference(value, &mut |reference| references.push(reference.clone()));
    }
    references
}

/// The store `pulled` whose references by an id into one of the `services`
/// that are not as the `last` sync had them say the path at which the `target`
/// store has the instance. `None` where that changes none.
pub(crate) fn led_to_their_targets<'s>(
    pulled: &[u8],
    last: Option<&[u8]>,
    services: impl Iterator<Item = &'s str>,
    placed: &PlacedStores,
    mut target: impl FnMut(&str) -> Result<Option<Arc<SettingsBytecode>>>,
) -> Result<Option<Vec<u8>>> {
    if !reads_in_blocks(pulled) {
        return Ok(None);
    }
    let last = last.filter(|last| reads_in_blocks(last));
    let sought = SoughtStrings::of(services, std::iter::empty(), std::iter::empty());
    let rows = rows_led_out(pulled, last, &sought, |reference| {
        named_by_id(reference, placed).is_some()
    })?;
    if rows.is_empty() {
        return Ok(None);
    }
    let structure = SettingsBytecode::held_structure(pulled)?;
    let read = |store: &[u8]| decode_rows_with_structure(store, &structure.instances, &rows);
    let was = last.filter(|last| same_structure_frame(last, pulled));
    let was = was.map(read).transpose()?;
    let (rows, mut now) = (rows.iter().zip(read(pulled)?).enumerate())
        .filter(|(at, (_, now))| {
            let was = was.as_ref().map(|was| references_of(&was[*at]));
            now.class_name != "PackageLink" && was != Some(references_of(now))
        })
        .map(|(_, (row, now))| (*row, now))
        .unzip::<_, _, Vec<_>, Vec<_>>();
    let mut targets = BTreeMap::new();
    for reference in now.iter().flat_map(references_of) {
        if let Some((key, _)) = named_by_id(&reference, placed)
            && !targets.contains_key(key)
            && let Some(store) = target(key)?
        {
            targets.insert(key.to_string(), store);
        }
    }
    let by_id = NamedById::of(&now, &targets, placed);
    let mut changed = false;
    for row in &mut now {
        changed |= by_id.refer(&mut row.properties);
        changed |= by_id.refer(&mut row.attributes);
    }
    if !changed {
        return Ok(None);
    }
    let named = store_changed(pulled, &structure, &rows, |document| {
        for (row, instance) in rows.iter().zip(now) {
            document.instances[*row] = instance;
        }
        Ok(())
    })?;
    Ok(Some(named))
}
