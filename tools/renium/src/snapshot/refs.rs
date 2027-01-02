use std::borrow::Cow;
use std::cell::OnceCell;
use std::collections::HashMap;
use std::fmt::Write;

use ahash::{AHashMap, RandomState};
use serde_json::{Map, Value, json};

use crate::settings::bytecode::{
    SettingsBytecode, reference_leads_out_of, visit_reference_objects_mut,
};

pub(crate) fn settings_instance_path(document: &SettingsBytecode, index: usize) -> String {
    let mut parts = Vec::new();
    let mut current = Some(index);
    let mut hops = 0usize;
    while let Some(i) = current {
        if hops > document.instances.len() {
            break;
        }
        let instance = &document.instances[i];
        parts.push(instance.name.clone());
        current = instance.parent_index;
        hops += 1;
    }
    parts.reverse();
    parts.join("/")
}

/// How the instances of a document are named to a person: each of several
/// siblings of one name with its number, `Part[2]`.
#[derive(Default)]
pub(crate) struct InstanceNames<'a> {
    /// Where the document holds only some instances of a store, that store and
    /// the row of it each of them is.
    store: Option<(&'a SettingsBytecode, Cow<'a, [usize]>)>,
    /// The number of each instance among its siblings of the same name, 0
    /// where it is the only one.
    numbers: OnceCell<Vec<usize>>,
    /// The instances of the document and of the store by their ids.
    rows: [IdRows; 2],
}

/// The row of each instance by the hash of its id, in order.
#[derive(Default)]
struct IdRows(OnceCell<(RandomState, Vec<(u64, usize)>)>);

impl IdRows {
    fn row(&self, document: &SettingsBytecode, id: &str) -> Option<usize> {
        let (hasher, rows) = self.0.get_or_init(|| {
            let hasher = RandomState::new();
            let ids = document.instances.iter().map(|row| &row.settings_id);
            let mut rows =
                (ids.map(|id| hasher.hash_one(id.as_str())).zip(0..)).collect::<Vec<_>>();
            rows.sort_unstable();
            (hasher, rows)
        });
        let wanted = hasher.hash_one(id);
        let alike = &rows[rows.partition_point(|(hash, _)| *hash < wanted)..];
        let mut alike = alike.iter().take_while(|(hash, _)| *hash == wanted);
        let found = alike.find(|(_, row)| document.instances[*row].settings_id == id);
        found.map(|(_, row)| *row)
    }
}

impl<'a> InstanceNames<'a> {
    pub(crate) fn of_rows(store: &'a SettingsBytecode, rows: &'a [usize]) -> Self {
        Self {
            store: Some((store, Cow::Borrowed(rows))),
            ..Self::default()
        }
    }

    /// Follows the document where it loses the instances `gone`, in order.
    pub(crate) fn lose(&mut self, gone: &[usize]) {
        if let Some((_, rows)) = &mut self.store {
            let mut row = 0..;
            rows.to_mut().retain(|_| {
                row.next()
                    .is_none_or(|row| gone.binary_search(&row).is_err())
            });
        }
    }

    fn numbers(&self, document: &SettingsBytecode) -> &[usize] {
        self.numbers.get_or_init(|| {
            let mut numbers = vec![0; document.instances.len()];
            let mut named = AHashMap::with_capacity(numbers.len());
            for (row, instance) in document.instances.iter().enumerate() {
                let (first, count) = named
                    .entry((instance.parent_index, instance.name.as_str()))
                    .or_insert((row, 0));
                *count += 1;
                if *count > 1 {
                    numbers[*first] = 1;
                    numbers[row] = *count;
                }
            }
            numbers
        })
    }

    /// The names down to an instance of `document`, the top one first.
    fn each_name(
        &self,
        document: &SettingsBytecode,
        index: usize,
        mut name: impl FnMut(&str, usize),
    ) {
        let numbers = self.numbers(document);
        let above = std::iter::successors(Some(index), |row| document.instances[*row].parent_index);
        let rows = above.take(numbers.len()).collect::<Vec<_>>();
        for row in rows.into_iter().rev() {
            name(&document.instances[row].name, numbers[row]);
        }
    }

    fn joined_in(&self, document: &SettingsBytecode, index: usize, between: char) -> String {
        let mut path = String::with_capacity(64);
        self.each_name(document, index, |name, number| {
            if !path.is_empty() {
                path.push(between);
            }
            path.push_str(name);
            if number > 0 {
                let _ = write!(path, "[{number}]");
            }
        });
        path
    }

    fn placed<'b>(
        &'b self,
        document: &'b SettingsBytecode,
        index: usize,
    ) -> (&'b SettingsBytecode, usize) {
        match &self.store {
            Some((store, rows)) => (store, rows[index]),
            None => (document, index),
        }
    }

    /// The names down to an instance.
    pub(crate) fn names(&self, document: &SettingsBytecode, index: usize) -> Vec<String> {
        let (document, index) = self.placed(document, index);
        let mut names = Vec::new();
        self.each_name(document, index, |name, number| {
            names.push(match number {
                0 => name.to_string(),
                number => format!("{name}[{number}]"),
            });
        });
        names
    }

    pub(crate) fn path(&self, document: &SettingsBytecode, index: usize) -> String {
        let (document, index) = self.placed(document, index);
        self.joined_in(document, index, '/')
    }

    pub(crate) fn dotted(&self, document: &SettingsBytecode, index: usize) -> String {
        let (document, index) = self.placed(document, index);
        self.joined_in(document, index, '.')
    }

    /// The path of an instance's parent.
    pub(crate) fn parent(&self, document: &SettingsBytecode, index: usize) -> Option<Value> {
        let parent = document.instances[index].parent_index?;
        Some(json!(self.path(document, parent)))
    }

    pub(crate) fn row(&self, document: &SettingsBytecode, id: &str) -> Option<usize> {
        self.rows[0].row(document, id)
    }

    /// Gives a reference that has the id of its target alone the target's
    /// `path` too. `row` finds an instance of the document by its id.
    pub(crate) fn place(
        &self,
        document: &SettingsBytecode,
        value: Option<&mut Value>,
        row: impl Fn(&str) -> Option<usize>,
    ) {
        let Some(Value::Object(reference)) = value else {
            return;
        };
        if reference.get("_type").is_none_or(|kind| kind != "Ref")
            || reference.contains_key("pathSegments")
        {
            return;
        }
        let Some(id) = reference.get("settingsId").and_then(Value::as_str) else {
            return;
        };
        let in_store = || {
            let store = self.store.as_ref()?.0;
            Some(self.joined_in(store, self.rows[1].row(store, id)?, '.'))
        };
        let path = row(id).map(|row| self.dotted(document, row));
        if let Some(path) = path.or_else(in_store) {
            reference.insert("path".into(), Value::String(path));
        }
    }
}

pub(crate) fn stabilize_record_references(
    record: &mut Map<String, Value>,
    ids: &[impl AsRef<str>],
) {
    rewrite_record_reference_ids(record, Some(ids), None, false, None);
}

/// The service a document is the store of: the name of its root, when it
/// has one root and that root is a service. A model or a whole place is no
/// service's store, and every id in it is its own.
pub(crate) fn store_service(document: &SettingsBytecode) -> Option<&str> {
    let mut roots = document
        .instances
        .iter()
        .filter(|instance| instance.parent_index.is_none());
    let root = roots.next()?;
    if roots.next().is_some() {
        return None;
    }
    rbx_reflection_database::get()
        .ok()?
        .classes
        .get(root.class_name.as_str())?
        .tags
        .contains(&rbx_reflection::ClassTag::Service)
        .then_some(root.name.as_str())
}

/// Renames settings ids in the references of a record of one document.
/// `service` is the service the document is the store of, as `store_service`
/// gives it. Settings ids are unique within one store only: a reference
/// whose path leads into another service names an instance of that service's
/// store and keeps its id. Without a service every id is the document's own.
pub(crate) fn remap_record_reference_ids(
    record: &mut Map<String, Value>,
    ids: &HashMap<String, String>,
    service: Option<&str>,
) {
    rewrite_record_reference_ids(record, None::<&[String]>, Some(ids), false, service);
}

/// `remap_record_reference_ids` for a record of the store of `service`.
pub(crate) fn remap_store_reference_ids(
    record: &mut Map<String, Value>,
    ids: &HashMap<String, String>,
    service: &str,
) {
    remap_record_reference_ids(record, ids, Some(service));
}

/// `stabilize_record_references` and `remap_record_reference_ids` in one
/// pass over a record of the document `service` is the store of.
pub(crate) fn remap_and_stabilize_record_references(
    record: &mut Map<String, Value>,
    ids: &[String],
    remap: &HashMap<String, String>,
    keep_instance_indices: bool,
    service: Option<&str>,
) {
    rewrite_record_reference_ids(
        record,
        Some(ids),
        Some(remap),
        keep_instance_indices,
        service,
    );
}

fn rewrite_record_reference_ids(
    record: &mut Map<String, Value>,
    indices: Option<&[impl AsRef<str>]>,
    remap: Option<&HashMap<String, String>>,
    keep_instance_indices: bool,
    store_service: Option<&str>,
) {
    visit_reference_objects_mut(record, |object| {
        let has_text_id = ["settingsId", "instanceId"]
            .into_iter()
            .any(|key| object.get(key).and_then(Value::as_str).is_some());
        if let Some(remap) = remap
            && !store_service.is_some_and(|service| reference_leads_out_of(object, service))
        {
            for key in ["settingsId", "instanceId"] {
                if let Some(current) = object.get(key).and_then(Value::as_str)
                    && let Some(next) = remap.get(current)
                {
                    object.insert(key.to_string(), Value::String(next.clone()));
                }
            }
        }
        if let Some(ids) = indices {
            if !has_text_id
                && let Some(id) = object
                    .get("instanceIndex")
                    .and_then(Value::as_u64)
                    .and_then(|index| usize::try_from(index).ok())
                    .and_then(|index| index.checked_sub(1))
                    .and_then(|index| ids.get(index))
            {
                object.insert(
                    "settingsId".to_string(),
                    Value::String(id.as_ref().to_string()),
                );
            }
            if !keep_instance_indices {
                object.remove("instanceIndex");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reference_keeps_the_id_it_names_whatever_row_it_gives() {
        let named = |reference: Value| {
            let mut record = Map::from_iter([("Value".to_string(), reference)]);
            rewrite_record_reference_ids(
                &mut record,
                Some(&["first", "second"]),
                None,
                false,
                None,
            );
            record["Value"]["settingsId"].clone()
        };
        assert_eq!(named(json!({"_type": "Ref", "instanceIndex": 2})), "second");
        let both = json!({"_type": "Ref", "instanceIndex": 2, "settingsId": "own"});
        assert_eq!(named(both), "own");
    }
}
