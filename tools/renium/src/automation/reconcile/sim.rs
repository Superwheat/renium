//! Seeded simulation of the three-way merge between the files and Studio.
//!
//! Each seed builds a small service, lets both sides edit it, merges, and
//! compares the result with a model: the same edits applied to one tree.
//! Rounds continue from the merged state, through the stops a real sync can
//! meet between its steps: after the files were written, after Studio was
//! written, or before the shared state was recorded. Studio's side is always
//! captured with its siblings in another order.
//!
//! `crate::tests::support::run_seeds` names the variables that run more
//! seeds or replay one.

use super::instance_pull::{TAKEN_WITH, in_a_store};
use super::structure_pull::{
    CapturedRows, PushedStore, StructurePull, StructureRoot, plans_of, settled, stores_touched,
};
use super::*;
use crate::settings::bytecode::blocks::UnlikeValues;
use crate::settings::bytecode::{for_each_reference, visit_reference_objects_mut};
use crate::tests::support::{SimRng as Rng, run_seeds, run_seeds_and, settings_instance};

mod syncs;

const SERVICE: &str = "ReplicatedStorage";
const ROOT: &str = "root";
pub(super) const SERVICE_ID: &str = "1";
const DEFAULT_SEEDS: u64 = 64;
const ROUNDS: usize = 5;

/// A property of folders that the reflection database does not know.
pub(super) const FOLDER_ONLY: &str = "ExplorerIconContent";

/// The property that holds the value of a node: a union's is its shape.
pub(super) fn valued(class: &str, value: &str) -> (&'static str, Value) {
    match class {
        "UnionOperation" => (
            "MeshData2",
            json!({"_type": "SharedString", "base64": base64::encode(value)}),
        ),
        "Script" => (
            "RunContext",
            crate::editor::paths::editor_run_context_value(value),
        ),
        _ => ("Value", json!(value)),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Node {
    pub(super) name: String,
    pub(super) class: String,
    pub(super) parent: Option<String>,
    pub(super) value: Option<String>,
    pub(super) attributes: BTreeMap<String, String>,
    pub(super) source: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Tree {
    pub(super) nodes: BTreeMap<String, Node>,
    /// What the ids of this Studio session end with.
    pub(super) session: String,
    came: Came,
}

/// When each got the parent it has, which two trees of the same work can tell
/// otherwise.
#[derive(Clone, Debug, Default, Eq)]
struct Came(HashMap<String, usize>);

impl PartialEq for Came {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Tree {
    /// Studio has one that got its parent later behind the others.
    pub(super) fn children(&self, id: &str) -> Vec<String> {
        let mut children = (self.nodes.iter())
            .filter(|(_, node)| node.parent.as_deref() == Some(id))
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        children.sort_by_key(|id| self.came.0.get(id));
        children
    }

    /// Keeps its place among its siblings.
    pub(super) fn go_by(&mut self, held: &str, id: &str) {
        if let Some(node) = self.nodes.remove(held) {
            self.nodes.insert(id.to_string(), node);
        }
        if let Some(came) = self.came.0.remove(held) {
            self.came.0.insert(id.to_string(), came);
        }
    }

    /// Notes those that `before` has elsewhere or not at all: first the ones
    /// that moved, as `order` names them, then the new ones.
    pub(super) fn note_came<'a>(
        &mut self,
        before: &Self,
        order: impl Iterator<Item = &'a String> + Clone,
    ) {
        for moved in [true, false] {
            for id in order.clone() {
                let was = before.nodes.get(id);
                let Some(node) = self.nodes.get(id) else {
                    continue;
                };
                if was.is_some() == moved && was.is_none_or(|was| was.parent != node.parent) {
                    let last = self.came.0.values().max().map_or(1, |last| last + 1);
                    self.came.0.insert(id.clone(), last);
                }
            }
        }
    }

    pub(super) fn subtree(&self, id: &str) -> Vec<String> {
        let mut found = vec![id.to_string()];
        let mut index = 0;
        while index < found.len() {
            let children = self.children(&found[index]);
            found.extend(children);
            index += 1;
        }
        found
    }

    /// Whether every node stands under a service.
    fn stands(&self) -> bool {
        let above = |id: &String| self.nodes.get(id).map(|node| &node.parent);
        self.nodes.keys().all(|id| {
            let mut at = Some(id);
            for _ in 0..self.nodes.len() {
                match at.map(above) {
                    Some(Some(parent)) => at = parent.as_ref(),
                    Some(None) => return false,
                    None => return true,
                }
            }
            at.is_none()
        })
    }

    fn ancestors(&self, id: &str) -> Vec<String> {
        let mut found = Vec::new();
        let mut current = self.nodes.get(id).and_then(|node| node.parent.clone());
        while let Some(id) = current {
            current = self.nodes.get(&id).and_then(|node| node.parent.clone());
            found.push(id);
        }
        found
    }

    /// The service a node is in: the name of its root.
    pub(super) fn service_of(&self, id: &str) -> Option<&str> {
        let root = self
            .ancestors(id)
            .last()
            .cloned()
            .unwrap_or_else(|| id.to_string());
        self.nodes.get(&root).map(|node| node.name.as_str())
    }

    /// The services that hold something else in `other`.
    pub(super) fn services_unlike<'a>(&'a self, other: &'a Self) -> BTreeSet<&'a str> {
        let sides = [(self, other), (other, self)];
        let unlike = sides.into_iter().flat_map(|(one, other)| {
            let unlike = (one.nodes.iter()).filter(|(id, node)| other.nodes.get(*id) != Some(node));
            unlike.filter_map(|(id, _)| one.service_of(id))
        });
        unlike.collect()
    }

    /// Whether `service` holds the same instances at the same places in `other`.
    pub(super) fn places_as(&self, other: &Self, service: &str) -> bool {
        let [here, there] = [self, other].map(|tree| {
            (tree.nodes.iter())
                .filter(|(id, _)| tree.service_of(id) == Some(service))
                .map(|(id, node)| (id, &node.name, &node.class, &node.parent))
                .collect::<Vec<_>>()
        });
        here == there
    }

    /// What `other` holds otherwise in `service` where the two have the same
    /// instances at the same places, as Studio's plugin names it.
    pub(super) fn values_unlike(&self, other: &Self, service: &str) -> Vec<Value> {
        let nodes = other.nodes.iter();
        let unlike = nodes.filter(|(id, node)| {
            other.service_of(id) == Some(service) && self.nodes.get(*id) != Some(node)
        });
        let named = unlike.map(|(id, node)| {
            let was = &self.nodes[id];
            let changed = [
                ("Value", was.value != node.value),
                ("Source", was.source != node.source),
            ];
            let names = changed.iter().filter(|(_, changed)| *changed);
            json!({
                "pathSegments": other.name_path(id),
                "pathOrdinals": other.number_path(id),
                "kind": "values",
                "debugId": id,
                "properties": names.map(|(name, _)| name).collect::<Vec<_>>(),
                "attributes": was.attributes != node.attributes,
                "tags": false,
            })
        });
        named.collect()
    }

    /// The names from a node's service down to it.
    pub(super) fn name_path(&self, id: &str) -> Vec<String> {
        let mut names = self
            .ancestors(id)
            .iter()
            .rev()
            .map(|id| self.nodes[id].name.clone())
            .collect::<Vec<_>>();
        names.push(self.nodes[id].name.clone());
        names
    }

    /// Which of its name each of these is below the one above it.
    pub(super) fn number_path(&self, id: &str) -> Vec<usize> {
        let mut path = self.ancestors(id);
        path.reverse();
        path.push(id.to_string());
        let number = |id: &String| {
            let node = &self.nodes[id];
            let Some(above) = &node.parent else { return 1 };
            let beside = self.children(above).into_iter();
            let named = beside.filter(|other| self.nodes[other].name == node.name);
            1 + named.take_while(|other| other != id).count()
        };
        path.iter().map(number).collect()
    }

    /// The id a store gives `id`: an instance two services hold goes by
    /// `id~SERVICE` in the second, and by its own id in the store there. A
    /// capture gives every service the same one.
    fn stored<'a>(&self, id: &'a str) -> &'a str {
        if self.nodes.get(id).is_some_and(|node| node.parent.is_none()) {
            return SERVICE_ID;
        }
        let own = id.split('~').next().unwrap_or(id);
        let beside =
            |own| self.nodes.contains_key(own) && self.service_of(own) == self.service_of(id);
        if own != id && beside(own) { id } else { own }
    }

    /// An ObjectValue's reference: an id in its own store, or the path and
    /// the session's id of an instance of another service, as Studio gives
    /// one, and nothing for no target.
    fn reference(&self, holder: &str, target: &str) -> Value {
        if target.is_empty() {
            json!({"_type": "Ref"})
        } else if self.nodes.contains_key(target)
            && self.service_of(target) != self.service_of(holder)
        {
            let segments = self.name_path(target);
            json!({
                "_type": "Ref",
                "debugId": format!("{}{}", self.stored(target), self.session),
                "pathOrdinals": self.number_path(target),
                "pathSegments": segments,
            })
        } else {
            json!({"_type": "Ref", "settingsId": self.stored(target)})
        }
    }

    /// Every service the tree holds: each root is one, with one store.
    pub(super) fn snapshot(&self, mut noise: Option<&mut Rng>) -> ProjectSnapshot {
        let mut entries = PathMap::new();
        for (root, root_node) in self.nodes.iter().filter(|(_, node)| node.parent.is_none()) {
            self.service_snapshot(root, &root_node.name, noise.as_deref_mut(), &mut entries);
        }
        ProjectSnapshot { entries }
    }

    /// The files with what was edited since they held `before`: a reference
    /// into another service names its target there by the id, as commands do.
    fn edited_since(&self, before: &Self) -> ProjectSnapshot {
        let mut files = self.snapshot(None);
        for (path, entry) in &mut files.entries {
            if !crate::snapshot::export::is_store_path(path) {
                continue;
            }
            let mut document = settings_document(Some(entry)).unwrap();
            for row in &mut document.instances {
                let value = |tree: &Self| Some(tree.nodes.get(&row.settings_id)?.value.clone());
                if value(self) == value(before) {
                    continue;
                }
                visit_reference_objects_mut(&mut row.properties, |reference| {
                    if let Some(id) = reference.remove("debugId") {
                        reference.insert("settingsId".into(), id);
                    }
                });
            }
            *entry = SnapshotEntry::file(encode_settings_bytecode(&document).unwrap());
        }
        files
    }

    fn service_snapshot(
        &self,
        root: &str,
        service: &str,
        mut noise: Option<&mut Rng>,
        entries: &mut PathMap<SnapshotEntry>,
    ) {
        let mut order = vec![root.to_string()];
        let mut index = 0;
        while index < order.len() {
            let mut children = self.children(&order[index]);
            if let Some(rng) = noise.as_deref_mut() {
                rng.shuffle(&mut children);
            }
            order.extend(children);
            index += 1;
        }
        let positions = order
            .iter()
            .enumerate()
            .map(|(index, id)| (id.as_str(), index))
            .collect::<HashMap<_, _>>();
        let instances = order
            .iter()
            .map(|id| {
                let node = &self.nodes[id];
                let mut instance = SettingsBytecodeInstance::new(
                    self.stored(id).to_string(),
                    node.name.clone(),
                    node.class.clone(),
                    node.parent.as_deref().map(|parent| positions[parent]),
                );
                match (&node.value, node.class.as_str()) {
                    (Some(target), "ObjectValue") => {
                        instance
                            .properties
                            .insert("Value".into(), self.reference(id, target));
                    }
                    (Some(value), class) => {
                        let (name, value) = valued(class, value);
                        instance.properties.insert(name.into(), value);
                    }
                    (None, "Folder") => {
                        let icon = json!({"_type": "Content", "value": ""});
                        instance.properties.insert(FOLDER_ONLY.into(), icon);
                    }
                    (None, _) => {}
                }
                for (key, value) in &node.attributes {
                    instance.attributes.insert(key.clone(), json!(value));
                }
                instance.properties.insert("UniqueId".into(), unique_id(id));
                if node.source.is_some() {
                    let marker = json!(crate::settings::EXTERNAL_SOURCE_MARKER);
                    instance.properties.insert("Source".into(), marker);
                }
                instance
            })
            .collect();
        let document = SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances,
        };
        let service_dir = Path::new("src").join(service);
        entries.insert(service_dir.clone(), SnapshotEntry::Directory);
        let paths = named_source_paths_by_index(&document, service, &service_dir);
        for (id, path) in order.iter().zip(paths) {
            let Some(path) = path else { continue };
            for ancestor in path.ancestors().skip(1) {
                if ancestor.starts_with(&service_dir) {
                    entries.insert(ancestor.to_path_buf(), SnapshotEntry::Directory);
                }
            }
            let source = self.nodes[id].source.clone().unwrap_or_default();
            entries.insert(path, SnapshotEntry::file(source.into_bytes()));
        }
        entries.insert(
            service_settings_path(&service_dir),
            SnapshotEntry::file(encode_settings_bytecode(&document).unwrap()),
        );
    }

    /// Reads a snapshot back into the model, refusing one that is not a
    /// well-formed project: an identity twice, a script without its file, a
    /// script file no script owns.
    pub(super) fn read(snapshot: &ProjectSnapshot) -> Result<Tree, String> {
        let mut tree = Tree::default();
        let mut owned = HashSet::new();
        let stores = snapshot.entries.keys().filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(is_service_settings_file_name)
        });
        for settings_path in stores {
            tree.read_store(snapshot, settings_path, &mut owned)?;
        }
        for (path, entry) in &snapshot.entries {
            if matches!(entry, SnapshotEntry::File(_))
                && is_source_path(path)
                && !owned.contains(path)
            {
                return Err(format!("no script owns the file {}", path.display()));
            }
        }
        Ok(tree)
    }

    fn read_store(
        &mut self,
        snapshot: &ProjectSnapshot,
        settings_path: &Path,
        owned: &mut HashSet<PathBuf>,
    ) -> Result<(), String> {
        let document = settings_document(snapshot.entries.get(settings_path))
            .map_err(|error| format!("the store does not decode: {error:#}"))?;
        let paths = source_paths_by_settings_index(&document, settings_path)
            .map_err(|error| format!("script paths: {error:#}"))?;
        let service = (document.instances.first()).map_or("", |root| root.name.as_str());
        let known = |id: &str| match (id, service) {
            (SERVICE_ID, "ServerStorage") => "root2".to_string(),
            (SERVICE_ID, "Workspace") => "root3".to_string(),
            (SERVICE_ID, _) => ROOT.to_string(),
            _ => id.to_string(),
        };
        for (row, (instance, path)) in document.instances.iter().zip(paths).enumerate() {
            if instance.parent_index.is_some_and(|parent| parent >= row) {
                return Err(format!("{} stands before its parent", instance.settings_id));
            }
            let source = match path {
                Some(path) => match snapshot.entries.get(&path) {
                    Some(SnapshotEntry::File(bytes)) => {
                        let source = String::from_utf8_lossy(bytes).into_owned();
                        owned.insert(path);
                        Some(source)
                    }
                    _ => {
                        return Err(format!(
                            "script {} has no file at {}",
                            instance.settings_id,
                            path.display()
                        ));
                    }
                },
                None => None,
            };
            let value = instance.properties.get("Value");
            let node = Node {
                name: instance.name.clone(),
                class: instance.class_name.clone(),
                parent: instance
                    .parent_index
                    .map(|parent| known(&document.instances[parent].settings_id)),
                value: value
                    .and_then(|value| {
                        (value.get("settingsId"))
                            .or_else(|| value.get("value"))
                            .or(Some(value))
                    })
                    .and_then(Value::as_str)
                    .map(|value| match instance.class_name.as_str() {
                        "ObjectValue" => known(value),
                        _ => value.to_string(),
                    }),
                attributes: instance
                    .attributes
                    .iter()
                    .map(|(key, value)| (key.clone(), value.as_str().unwrap_or("?").to_string()))
                    .collect(),
                source,
            };
            if self
                .nodes
                .insert(known(&instance.settings_id), node)
                .is_some()
            {
                return Err(format!("identity {} twice", instance.settings_id));
            }
        }
        Ok(())
    }

    fn difference(&self, expected: &Tree) -> Option<String> {
        for (id, node) in &expected.nodes {
            match self.nodes.get(id) {
                None => return Some(format!("{id} ({}) is missing", node.name)),
                Some(found) if found != node => {
                    return Some(format!("{id} is {found:?}, expected {node:?}"));
                }
                Some(_) => {}
            }
        }
        self.nodes
            .keys()
            .find(|id| !expected.nodes.contains_key(*id))
            .map(|id| format!("{id} ({:?}) should not exist", self.nodes[id]))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Side {
    Editor,
    Studio,
}

impl Side {
    fn index(self) -> usize {
        self as usize
    }

    fn other(self) -> Side {
        match self {
            Side::Editor => Side::Studio,
            Side::Studio => Side::Editor,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) enum Op {
    Value(String, String),
    Attribute(String, String, Option<String>),
    Source(String, String),
    Rename(String, String),
    Move(String, String),
    Delete(String),
    Add(String, Node),
}

impl Op {
    fn apply(&self, tree: &mut Tree) {
        match self {
            Op::Value(id, value) => tree.nodes.get_mut(id).unwrap().value = Some(value.clone()),
            Op::Attribute(id, key, value) => {
                let attributes = &mut tree.nodes.get_mut(id).unwrap().attributes;
                match value {
                    Some(value) => attributes.insert(key.clone(), value.clone()),
                    None => attributes.remove(key),
                };
            }
            Op::Source(id, source) => {
                tree.nodes.get_mut(id).unwrap().source = Some(source.clone());
            }
            Op::Rename(id, name) => tree.nodes.get_mut(id).unwrap().name.clone_from(name),
            Op::Move(id, parent) => {
                tree.nodes.get_mut(id).unwrap().parent = Some(parent.clone());
            }
            Op::Delete(id) => {
                for id in tree.subtree(id) {
                    tree.nodes.remove(&id);
                }
            }
            Op::Add(id, node) => {
                tree.nodes.insert(id.clone(), node.clone());
            }
        }
    }
}

/// One round of edits on both sides, with the tree each preference must end
/// in. An edit is taken only where it is independent of the other side's
/// edits, or, for a value, where it contests one of them on purpose.
struct Edits {
    sides: [Tree; 2],
    expected: [Tree; 2],
    fields: HashMap<String, HashMap<String, Side>>,
    contested: HashSet<(String, String)>,
    needed: HashMap<String, [bool; 2]>,
    /// Instances renamed to make room for a new one under their old name.
    /// Removing one afterwards leaves a new instance where an old one of the
    /// same name stood, which a merge may rightly read as that old instance
    /// changed in place, under the old identity.
    renamed_aside: HashSet<String>,
    log: Vec<String>,
}

impl Edits {
    fn new(shared: &Tree) -> Self {
        Self {
            sides: [shared.clone(), shared.clone()],
            expected: [shared.clone(), shared.clone()],
            fields: HashMap::new(),
            contested: HashSet::new(),
            needed: HashMap::new(),
            renamed_aside: HashSet::new(),
            log: Vec::new(),
        }
    }

    fn touched_by(&self, side: Side, id: &str) -> bool {
        self.needed
            .get(id)
            .is_some_and(|needed| needed[side.index()])
            || self
                .fields
                .get(id)
                .is_some_and(|fields| fields.values().any(|owner| *owner == side))
    }

    fn need(&mut self, side: Side, id: &str) {
        let mut chain = vec![id.to_string()];
        chain.extend(self.sides[side.index()].ancestors(id));
        chain.extend(self.expected[0].ancestors(id));
        for id in chain {
            self.needed.entry(id).or_default()[side.index()] = true;
        }
    }

    /// Whether `side` may write the field: yes when the other side left it
    /// alone, and, for a contest, when the caller allows one.
    fn claim(&mut self, side: Side, id: &str, field: &str, contest: bool) -> Option<bool> {
        let key = (id.to_string(), field.to_string());
        let owner = self.fields.get(id).and_then(|fields| fields.get(field));
        let contested = match owner {
            Some(owner) if *owner != side => {
                if !contest {
                    return None;
                }
                self.contested.insert(key.clone());
                true
            }
            _ => self.contested.contains(&key),
        };
        self.fields
            .entry(key.0)
            .or_default()
            .entry(key.1)
            .or_insert(side);
        self.need(side, id);
        Some(contested)
    }

    fn take(&mut self, side: Side, op: Op, contested: bool) {
        self.log.push(format!("{side:?}: {op:?}"));
        op.apply(&mut self.sides[side.index()]);
        if contested {
            op.apply(&mut self.expected[side.index()]);
        } else {
            op.apply(&mut self.expected[0]);
            op.apply(&mut self.expected[1]);
        }
    }

    /// Leaves out the contests that are none in the end: of an attribute that
    /// both sides removed, or that one of them holds as `shared` does.
    fn settle(&mut self, shared: &Tree) {
        let (sides, expected) = (&self.sides, &mut self.expected);
        self.contested.retain(|(id, field)| {
            let Some(key) = field.strip_prefix("attribute ") else {
                return true;
            };
            let held = |tree: &Tree| tree.nodes[id].attributes.get(key).cloned();
            let (was, [editor, studio]) = (held(shared), sides.each_ref().map(held));
            if editor != studio && editor != was && studio != was {
                return true;
            }
            let value = if editor == was { studio } else { editor };
            for tree in expected.iter_mut() {
                Op::Attribute(id.clone(), key.to_string(), value.clone()).apply(tree);
            }
            false
        });
    }

    fn edit(&mut self, rng: &mut Rng, counter: &mut u64, side: Side, contests: bool) {
        let own = self.sides[side.index()].clone();
        let present = own
            .nodes
            .keys()
            .filter(|id| self.expected[0].nodes.contains_key(*id))
            .cloned()
            .collect::<Vec<_>>();
        let of_class = |class: &str| {
            present
                .iter()
                .filter(|id| own.nodes[*id].class == class)
                .cloned()
                .collect::<Vec<_>>()
        };
        let movable = present
            .iter()
            .filter(|id| *id != ROOT)
            .cloned()
            .collect::<Vec<_>>();
        *counter += 1;
        let fresh = *counter;
        let contest = contests && rng.below(3) == 0;
        match rng.below(100) {
            0..=24 => {
                let Some(id) = rng.pick(&of_class("StringValue")) else {
                    return;
                };
                if let Some(contested) = self.claim(side, &id, "value", contest) {
                    self.take(side, Op::Value(id, format!("v{fresh}")), contested);
                }
            }
            25..=39 => {
                let Some(id) = rng.pick(&movable) else { return };
                let key = format!("K{}", rng.below(3));
                let value = (rng.below(4) != 0).then(|| format!("a{fresh}"));
                if value.is_none() && !own.nodes[&id].attributes.contains_key(&key) {
                    return;
                }
                let field = format!("attribute {key}");
                if let Some(contested) = self.claim(side, &id, &field, contest) {
                    self.take(side, Op::Attribute(id, key, value), contested);
                }
            }
            40..=54 => {
                let Some(id) = rng.pick(&of_class("ModuleScript")) else {
                    return;
                };
                if let Some(contested) = self.claim(side, &id, "source", contest) {
                    self.take(side, Op::Source(id, format!("return {fresh}\n")), contested);
                }
            }
            55..=64 => {
                let Some(id) = rng.pick(&movable) else { return };
                if self.claim(side, &id, "name", false) == Some(false) {
                    self.take(side, Op::Rename(id, format!("N{fresh}")), false);
                }
            }
            65..=76 => {
                let (Some(id), Some(parent)) = (rng.pick(&movable), rng.pick(&present)) else {
                    return;
                };
                let inside = |tree: &Tree| tree.subtree(&id).contains(&parent);
                if inside(&own)
                    || inside(&self.expected[0])
                    || own.nodes[&id].parent.as_ref() == Some(&parent)
                {
                    return;
                }
                if self.claim(side, &id, "parent", false) == Some(false) {
                    self.need(side, &parent);
                    self.take(side, Op::Move(id, parent), false);
                }
            }
            77..=86 => {
                let Some(id) = rng.pick(&movable) else { return };
                let mut subtree = own.subtree(&id);
                subtree.extend(self.expected[0].subtree(&id));
                if subtree
                    .iter()
                    .any(|id| self.touched_by(side.other(), id) || self.renamed_aside.contains(id))
                {
                    return;
                }
                for id in &subtree {
                    self.fields
                        .entry(id.clone())
                        .or_default()
                        .entry("exists".into())
                        .or_insert(side);
                }
                self.take(side, Op::Delete(id), false);
            }
            87..=92 => {
                // A rename, and a new instance under the name that is free now.
                let Some(id) = rng.pick(&movable) else { return };
                let node = &own.nodes[&id];
                let (name, parent) = (node.name.clone(), node.parent.clone().unwrap());
                if !self.expected[0].nodes.contains_key(&parent)
                    || self.claim(side, &id, "name", false) != Some(false)
                {
                    return;
                }
                self.renamed_aside.insert(id.clone());
                self.take(side, Op::Rename(id, format!("N{fresh}")), false);
                let class = ["Folder", "StringValue", "ModuleScript"][rng.below(3)];
                let id = format!("{}{fresh}", if side == Side::Editor { "e" } else { "s" });
                let node = Node {
                    name,
                    class: class.to_string(),
                    parent: Some(parent.clone()),
                    value: (class == "StringValue").then(|| format!("v{fresh}")),
                    attributes: BTreeMap::new(),
                    source: (class == "ModuleScript").then(|| format!("return {fresh}\n")),
                };
                self.need(side, &parent);
                self.fields
                    .entry(id.clone())
                    .or_default()
                    .insert("exists".into(), side);
                self.take(side, Op::Add(id, node), false);
            }
            _ => {
                let Some(parent) = rng.pick(&present) else {
                    return;
                };
                let class = ["Folder", "StringValue", "ModuleScript"][rng.below(3)];
                let id = format!("{}{fresh}", if side == Side::Editor { "e" } else { "s" });
                let node = Node {
                    name: format!("N{fresh}"),
                    class: class.to_string(),
                    parent: Some(parent.clone()),
                    value: (class == "StringValue").then(|| format!("v{fresh}")),
                    attributes: BTreeMap::new(),
                    source: (class == "ModuleScript").then(|| format!("return {fresh}\n")),
                };
                self.need(side, &parent);
                self.fields
                    .entry(id.clone())
                    .or_default()
                    .insert("exists".into(), side);
                self.take(side, Op::Add(id, node), false);
            }
        }
    }
}

pub(super) fn first_tree(rng: &mut Rng, counter: &mut u64) -> Tree {
    let mut tree = Tree::default();
    tree.nodes.insert(
        ROOT.to_string(),
        Node {
            name: SERVICE.to_string(),
            class: SERVICE.to_string(),
            parent: None,
            value: None,
            attributes: BTreeMap::new(),
            source: None,
        },
    );
    for _ in 0..6 + rng.below(10) {
        let present = tree.nodes.keys().cloned().collect::<Vec<_>>();
        let parent = rng.pick(&present).unwrap();
        *counter += 1;
        let class = ["Folder", "StringValue", "ModuleScript"][rng.below(3)];
        let node = Node {
            name: format!("N{counter}"),
            class: class.to_string(),
            parent: Some(parent),
            value: (class == "StringValue").then(|| format!("v{counter}")),
            attributes: BTreeMap::new(),
            source: (class == "ModuleScript").then(|| format!("return {counter}\n")),
        };
        tree.nodes.insert(format!("b{counter}"), node);
    }
    tree
}

struct Merged {
    tree: Result<Tree, String>,
    paths: BTreeSet<PathBuf>,
    conflicts: Vec<Conflict>,
    changes: MergeChanges,
}

fn script_paths(tree: &Tree) -> HashMap<String, PathBuf> {
    let snapshot = tree.snapshot(None);
    tree.nodes
        .values()
        .filter(|node| node.parent.is_none())
        .flat_map(|root| {
            let settings_path = service_settings_path(&Path::new("src").join(&root.name));
            script_paths_by_settings_id(&snapshot.entries, &settings_path).unwrap()
        })
        .collect()
}

/// Whether one side changed a script's source while the other changed the
/// path of its file: a rename or a move of the script or of something above
/// it, or a first or last child.
fn path_contest(shared: &Tree, editor: &Tree, studio: &Tree) -> bool {
    let shared_paths = script_paths(shared);
    let sides = [
        (script_paths(editor), editor),
        (script_paths(studio), studio),
    ];
    shared_paths.iter().any(|(id, shared_path)| {
        [(0, 1), (1, 0)].into_iter().any(|(mover, writer)| {
            sides[mover]
                .0
                .get(id)
                .is_some_and(|path| path != shared_path)
                && sides[writer]
                    .1
                    .nodes
                    .get(id)
                    .is_some_and(|node| node.source != shared.nodes[id].source)
        })
    })
}

fn merge(
    shared: &Tree,
    editor: &Tree,
    studio: &Tree,
    preference: impl Into<ConflictDecisions>,
    rng: &mut Rng,
) -> Result<Merged, String> {
    merge_from(Some(shared), editor, studio, preference, rng)
}

/// A merge against the shared tree, or a first pairing without one.
fn merge_from(
    shared: Option<&Tree>,
    editor: &Tree,
    studio: &Tree,
    preference: impl Into<ConflictDecisions>,
    rng: &mut Rng,
) -> Result<Merged, String> {
    // Without a shared tree the pairing reads Studio's order, which a real
    // capture keeps from one comparison to the next.
    let noise = shared.is_some().then_some(&mut *rng);
    let (editor, studio) = (editor.snapshot(None), studio.snapshot(noise));
    // A sync merges only the paths its two sides hold differently.
    let differences = (rng.below(2) == 0)
        .then(|| snapshot_differences(&editor, &studio))
        .transpose()
        .map_err(|error| format!("comparing the sides failed: {error:#}"))?;
    let (snapshot, conflicts, changes) = merge_snapshots_with_changes(
        shared.map(|shared| shared.snapshot(None)).as_ref(),
        &editor,
        &studio,
        preference,
        differences.as_ref(),
    )
    .map_err(|error| format!("the merge failed: {error:#}"))?;
    Ok(Merged {
        tree: Tree::read(&snapshot),
        paths: snapshot.entries.into_keys().collect(),
        conflicts,
        changes,
    })
}

fn expect_tree(what: &str, found: &Merged, expected: &Tree) -> Result<(), String> {
    if !found.conflicts.is_empty() {
        return Err(format!(
            "{what}: unexpected conflicts {:?}",
            found.conflicts
        ));
    }
    let tree = found
        .tree
        .as_ref()
        .map_err(|error| format!("{what}: {error}"))?;
    if let Some(difference) = tree.difference(expected) {
        return Err(format!("{what}: {difference}"));
    }
    // The files and folders too: a folder left behind, or one that is
    // missing, is a difference the next readback of Studio reports.
    let expected_paths = expected
        .snapshot(None)
        .entries
        .into_keys()
        .collect::<BTreeSet<_>>();
    match found.paths.symmetric_difference(&expected_paths).next() {
        Some(path) if found.paths.contains(path) => {
            Err(format!("{what}: {} should not exist", path.display()))
        }
        Some(path) => Err(format!("{what}: {} is missing", path.display())),
        None => Ok(()),
    }
}

fn run_seed(seed: u64, log: &mut Vec<String>) -> Result<(), String> {
    let mut rng = Rng(seed);
    let mut counter = 0;
    let mut shared = first_tree(&mut rng, &mut counter);
    for round in 0..ROUNDS {
        let contests = rng.below(3) == 0;
        let mut edits = Edits::new(&shared);
        for _ in 0..rng.below(9) {
            let side = if rng.below(2) == 0 {
                Side::Editor
            } else {
                Side::Studio
            };
            edits.edit(&mut rng, &mut counter, side, contests);
        }
        edits.settle(&shared);
        log.push(format!(
            "round {round}: {}",
            shared
                .nodes
                .iter()
                .map(|(id, node)| format!(
                    "{id}={}:{}<{}",
                    node.name,
                    &node.class[..1],
                    node.parent.as_deref().unwrap_or("-")
                ))
                .collect::<Vec<_>>()
                .join(" ")
        ));
        log.append(&mut edits.log);
        let [editor, studio] = &edits.sides;
        let contested = !edits.contested.is_empty();
        let path_contested = path_contest(&shared, editor, studio);

        let open = merge(&shared, editor, studio, ConflictPreference::None, &mut rng)?;
        if contested {
            if open.conflicts.is_empty() {
                return Err(format!(
                    "round {round}: both sides changed {:?} and no conflict was reported",
                    edits.contested
                ));
            }
        } else if !path_contested || open.conflicts.is_empty() {
            expect_tree(&format!("round {round}"), &open, &edits.expected[0])?;
        }
        let (preference, winner) = if rng.below(2) == 0 {
            (ConflictPreference::Editor, Side::Editor)
        } else {
            (ConflictPreference::Studio, Side::Studio)
        };
        let expected = &edits.expected[winner.index()];
        let settled = merge(&shared, editor, studio, preference, &mut rng)?;
        expect_tree(
            &format!(
                "round {round}, {winner:?} preferred{}",
                if path_contested {
                    " (path contest)"
                } else {
                    ""
                }
            ),
            &settled,
            expected,
        )?;
        let settled_tree = settled.tree.as_ref().unwrap();

        // A stop between the steps of a sync leaves one side, or both, already
        // holding the result while the shared state is the old one. The next
        // sync must end in the same place.
        let stops: [(&str, &Tree, &Tree); 3] = [
            (
                "the files were written and Studio was not",
                settled_tree,
                studio,
            ),
            (
                "Studio was written and the files were not",
                editor,
                settled_tree,
            ),
            (
                "both were written and the shared state was not",
                settled_tree,
                settled_tree,
            ),
        ];
        let (stop, editor_then, studio_then) = stops[rng.below(3)];
        let again = merge(&shared, editor_then, studio_then, preference, &mut rng)?;
        expect_tree(
            &format!("round {round}, after a stop when {stop}"),
            &again,
            expected,
        )?;

        let rest = merge(
            expected,
            expected,
            expected,
            ConflictPreference::None,
            &mut rng,
        )?;
        expect_tree(&format!("round {round}, a second sync"), &rest, expected)?;
        if !rest.changes.editor.is_empty() || !rest.changes.studio.is_empty() {
            return Err(format!(
                "round {round}: a second sync still changes {:?} in the files and {:?} in Studio",
                rest.changes.editor, rest.changes.studio
            ));
        }
        shared = expected.clone();
    }
    Ok(())
}

#[test]
fn seeded_edits_on_both_sides_merge_to_the_modeled_tree() {
    run_seeds(DEFAULT_SEEDS, run_seed);
}

/// A new node of `class` under `parent`; an ObjectValue refers to `target`.
fn new_node(class: &str, parent: String, fresh: u64, target: Option<String>) -> Node {
    Node {
        name: format!("N{fresh}"),
        class: class.to_string(),
        parent: Some(parent),
        value: match class {
            "StringValue" => Some(format!("v{fresh}")),
            "ObjectValue" => target,
            _ => None,
        },
        attributes: BTreeMap::new(),
        source: (class == "ModuleScript").then(|| format!("return {fresh}\n")),
    }
}

/// A second service whose ObjectValues refer into the first, which gets
/// some of its own.
pub(super) fn add_second_service(tree: &mut Tree, rng: &mut Rng, counter: &mut u64) {
    tree.nodes.insert(
        "root2".to_string(),
        Node {
            name: "ServerStorage".to_string(),
            class: "ServerStorage".to_string(),
            parent: None,
            value: None,
            attributes: BTreeMap::new(),
            source: None,
        },
    );
    let first = tree.subtree(ROOT)[1..].to_vec();
    for _ in 0..3 + rng.below(4) {
        *counter += 1;
        let (parent, target) = if rng.below(3) == 0 {
            (rng.pick(&tree.subtree(ROOT)), rng.pick(&first))
        } else {
            (rng.pick(&tree.subtree("root2")), rng.pick(&first))
        };
        let class = ["Folder", "ObjectValue", "ObjectValue"][rng.below(3)];
        let node = new_node(class, parent.unwrap(), *counter, target);
        tree.nodes.insert(format!("b{counter}"), node);
    }
}

/// Edits one side without regard for the other: a rename, a move or a
/// removal can meet the other side's edit of the same instance, which is
/// where the structural conflicts come from.
pub(super) fn edit_freely(
    tree: &mut Tree,
    rng: &mut Rng,
    counter: &mut u64,
    side: Side,
) -> Option<Op> {
    *counter += 1;
    let fresh = *counter;
    let movable = tree
        .nodes
        .iter()
        .filter(|(_, node)| node.parent.is_some())
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>();
    let of_class = |class: &str| {
        movable
            .iter()
            .filter(|id| tree.nodes[*id].class == class)
            .cloned()
            .collect::<Vec<_>>()
    };
    // Half the edits of a field go to the same few instances, so the two
    // sides meet on one instance often.
    let hot = movable.iter().take(3).cloned().collect::<HashSet<_>>();
    let choose = |rng: &mut Rng, candidates: Vec<String>| {
        let focused = candidates
            .iter()
            .filter(|id| hot.contains(*id))
            .cloned()
            .collect::<Vec<_>>();
        if !focused.is_empty() && rng.below(2) == 0 {
            rng.pick(&focused)
        } else {
            rng.pick(&candidates)
        }
    };
    let op = match rng.below(11) {
        0 | 1 => Op::Value(choose(rng, of_class("StringValue"))?, format!("v{fresh}")),
        10 => Op::Value(choose(rng, of_class("ObjectValue"))?, rng.pick(&movable)?),
        2 => {
            let id = choose(rng, movable.clone())?;
            let value = (rng.below(3) != 0).then(|| format!("a{fresh}"));
            Op::Attribute(id, format!("K{}", rng.below(2)), value)
        }
        3 => Op::Source(
            choose(rng, of_class("ModuleScript"))?,
            format!("return {fresh}\n"),
        ),
        4 => Op::Rename(choose(rng, movable.clone())?, format!("N{fresh}")),
        5 => {
            let id = rng.pick(&movable)?;
            let parent = rng.pick(&tree.nodes.keys().cloned().collect::<Vec<_>>())?;
            if tree.subtree(&id).contains(&parent)
                || tree.service_of(&parent) != tree.service_of(&id)
            {
                return None;
            }
            Op::Move(id, parent)
        }
        6 => Op::Delete(rng.pick(&movable)?),
        _ => {
            let parent = rng.pick(&tree.nodes.keys().cloned().collect::<Vec<_>>())?;
            let class = ["Folder", "StringValue", "ModuleScript", "ObjectValue"][rng.below(4)];
            let id = format!("{}{fresh}", if side == Side::Editor { "e" } else { "s" });
            Op::Add(id, new_node(class, parent, fresh, rng.pick(&movable)))
        }
    };
    op.apply(tree);
    Some(op)
}

fn other_side(side: ConflictSide) -> ConflictSide {
    match side {
        ConflictSide::Studio => ConflictSide::Editor,
        ConflictSide::Editor => ConflictSide::Studio,
    }
}

fn decisions(by_id: &BTreeMap<String, ConflictSide>) -> ConflictDecisions {
    ConflictDecisions {
        preference: ConflictPreference::None,
        by_id: by_id.clone(),
    }
}

/// What tells a conflict apart: its kind, file, instance, field.
fn conflict_identity(conflict: &Conflict) -> String {
    format!(
        "{:?} {} {:?} {:?} {}",
        conflict.kind,
        conflict.path,
        conflict.instance.as_ref().map(|instance| &instance.id),
        conflict.field,
        conflict.discriminator
    )
}

/// The ids of a run's open conflicts with what each is about; an id two
/// different conflicts share is a failure.
fn identities(merged: &Merged) -> Result<BTreeMap<String, String>, String> {
    let mut found = BTreeMap::new();
    for conflict in &merged.conflicts {
        let identity = conflict_identity(conflict);
        if let Some(other) = found.insert(conflict.id.clone(), identity.clone())
            && other != identity
        {
            return Err(format!(
                "two conflicts share the id {}: {other} and {identity}",
                conflict.id
            ));
        }
    }
    Ok(found)
}

/// Whether the trees of two runs differ only where the conflict decides:
/// its instance's field, its script's text, the instance a removal is about
/// with what hangs under it, and what those bring along: the parents they
/// stand under and the instances they refer to.
fn outside_scope(
    conflict: &Conflict,
    inputs: [&Tree; 2],
    decided: &Tree,
    flipped: &Tree,
) -> Option<String> {
    let ids = decided
        .nodes
        .keys()
        .chain(flipped.nodes.keys())
        .filter(|id| decided.nodes.get(*id) != flipped.nodes.get(*id))
        .cloned()
        .collect::<BTreeSet<_>>();
    let only = |id: &str, clear: &dyn Fn(&mut Node)| {
        let (Some(left), Some(right)) = (decided.nodes.get(id), flipped.nodes.get(id)) else {
            return false;
        };
        let (mut left, mut right) = (left.clone(), right.clone());
        clear(&mut left);
        clear(&mut right);
        left == right
    };
    // A reference to an instance one run holds and the other does not keeps
    // or loses its target with it.
    let gone = |id: &String| decided.nodes.contains_key(id) != flipped.nodes.contains_key(id);
    let follows_target = |id: &String| {
        only(id, &|node: &mut Node| node.value = None)
            && [decided, flipped]
                .into_iter()
                .any(|tree| tree.nodes[id].value.as_ref().is_some_and(gone))
    };
    let ids = ids
        .iter()
        .filter(|id| !follows_target(id))
        .cloned()
        .collect::<BTreeSet<_>>();
    let instance = conflict
        .instance
        .as_ref()
        .map(|instance| instance.id.as_str());
    let field = conflict.field.clone().unwrap_or_default();
    let trees = [inputs[0], inputs[1], decided, flipped];
    // What a decision about some instances brings along: the parents they
    // stand under and what they refer to, with theirs in turn.
    let reach = |seeds: BTreeSet<String>| {
        let mut reached = seeds;
        loop {
            let before = reached.len();
            for id in reached.clone() {
                for tree in trees {
                    reached.extend(tree.ancestors(&id));
                    if let Some(node) = tree.nodes.get(&id)
                        && node.class == "ObjectValue"
                        && let Some(target) = &node.value
                    {
                        reached.insert(target.clone());
                    }
                }
            }
            if reached.len() == before {
                return reached;
            }
        }
    };
    // The subject differs only in what the conflict is about; anything else
    // that differs is what the subject brings along.
    let subject_and_reach = |instance: &str, clear: &dyn Fn(&mut Node)| {
        let reached = reach(BTreeSet::from([instance.to_string()]));
        ids.iter().all(|id| {
            if id == instance {
                only(id, clear)
            } else {
                reached.contains(id)
            }
        })
    };
    let within = match (conflict.kind, instance) {
        // A cycle's members take one side's parents, whose chains come back
        // with them.
        (ConflictKind::Parent, Some(_)) if conflict.discriminator.starts_with("cycle") => {
            let (members, others): (Vec<_>, Vec<_>) = ids
                .iter()
                .partition(|id| only(id, &|node: &mut Node| node.parent = None));
            let reached = reach(members.into_iter().cloned().collect());
            others.iter().all(|id| reached.contains(*id))
        }
        (ConflictKind::Parent, Some(instance)) => {
            subject_and_reach(instance, &|node: &mut Node| node.parent = None)
        }
        (ConflictKind::Property | ConflictKind::Reference, Some(instance)) => {
            subject_and_reach(instance, &|node: &mut Node| node.value = None)
        }
        (ConflictKind::Attribute, Some(instance)) => {
            subject_and_reach(instance, &|node: &mut Node| {
                node.attributes.remove(&field);
            })
        }
        (ConflictKind::Name, Some(instance)) => {
            subject_and_reach(instance, &|node: &mut Node| node.name.clear())
        }
        (ConflictKind::Script, Some(instance)) => {
            subject_and_reach(instance, &|node: &mut Node| node.source = None)
        }
        // An instance kept against a removal comes back with what hangs
        // under it and what it brings along.
        (ConflictKind::Removal, Some(instance)) => {
            let subtree = [decided, flipped]
                .into_iter()
                .flat_map(|tree| tree.subtree(instance))
                .collect();
            ids.is_subset(&reach(subtree))
        }
        (_, None) => {
            let owners = [decided, flipped]
                .into_iter()
                .flat_map(|tree| {
                    script_paths(tree)
                        .into_iter()
                        .filter(|(_, path)| conflict_path(path) == conflict.path)
                        .map(|(id, _)| id)
                })
                .collect::<BTreeSet<_>>();
            ids.iter()
                .all(|id| owners.contains(id) && only(id, &|node: &mut Node| node.source = None))
        }
        _ => false,
    };
    (!within).then(|| {
        ids.iter()
            .map(|id| {
                format!(
                    "{id}: {:?} against {:?}",
                    decided.nodes.get(id),
                    flipped.nodes.get(id)
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    })
}

/// The fields both sides changed, each to its own value, on an instance all
/// three trees hold: (instance, kind, field).
fn contested_fields(
    shared: &Tree,
    editor: &Tree,
    studio: &Tree,
) -> Vec<(String, ConflictKind, Option<String>)> {
    let mut contested = Vec::new();
    for (id, base) in &shared.nodes {
        let (Some(files), Some(live)) = (editor.nodes.get(id), studio.nodes.get(id)) else {
            continue;
        };
        let both = |pick: &dyn Fn(&Node) -> Option<String>| {
            let (base, files, live) = (pick(base), pick(files), pick(live));
            files != base && live != base && files != live
        };
        if both(&|node| node.value.clone()) {
            contested.push((
                id.clone(),
                ConflictKind::Property,
                Some("Value".to_string()),
            ));
        }
        if both(&|node| Some(node.name.clone())) {
            contested.push((id.clone(), ConflictKind::Name, None));
        }
        let keys = [base, files, live]
            .into_iter()
            .flat_map(|node| node.attributes.keys())
            .collect::<BTreeSet<_>>();
        for key in keys {
            if both(&|node| node.attributes.get(key).cloned()) {
                contested.push((id.clone(), ConflictKind::Attribute, Some(key.clone())));
            }
        }
    }
    contested
}

fn same_outcome(what: &str, left: &Merged, right: &Merged) -> Result<(), String> {
    if left.tree != right.tree {
        return Err(format!(
            "{what}: the trees differ: {:?} against {:?}",
            left.tree, right.tree
        ));
    }
    if left.paths != right.paths {
        return Err(format!(
            "{what}: the files differ: {:?}",
            left.paths
                .symmetric_difference(&right.paths)
                .collect::<Vec<_>>()
        ));
    }
    for (side, left, right) in [
        ("files", &left.changes.editor, &right.changes.editor),
        ("Studio", &left.changes.studio, &right.changes.studio),
    ] {
        if left != right {
            return Err(format!(
                "{what}: the changes to {side} differ: {left:?} against {right:?}"
            ));
        }
    }
    Ok(())
}

/// A run with every conflict it met decided toward one side.
struct AllDecided {
    decided: BTreeMap<String, ConflictSide>,
    records: BTreeMap<String, Conflict>,
    run: Merged,
}

/// Decides every conflict a run meets toward `side`, run after run, until
/// none is open. `None` when a conflict no side settles stays open.
fn decide_all(
    base: Option<&Tree>,
    sides: [&Tree; 2],
    side: ConflictSide,
    rng: &mut Rng,
) -> Result<Option<AllDecided>, String> {
    let mut decided = BTreeMap::new();
    let mut records = BTreeMap::new();
    for _ in 0..12 {
        let run = merge_from(base, sides[0], sides[1], decisions(&decided), rng)
            .map_err(|error| format!("deciding {decided:?}: {error}"))?;
        if run.conflicts.is_empty() {
            return Ok(Some(AllDecided {
                decided,
                records,
                run,
            }));
        }
        for conflict in &run.conflicts {
            if !conflict.decidable {
                return Ok(None);
            }
            if decided.contains_key(&conflict.id) {
                return Err(format!(
                    "the decided conflict {} stays open: {}",
                    conflict.id, conflict.detail
                ));
            }
            decided.insert(conflict.id.clone(), side);
            records.insert(conflict.id.clone(), conflict.clone());
        }
    }
    Err("deciding every conflict met never ends".to_string())
}

/// Both sides' free edits of one shared tree of two services, Studio
/// answering some of the files' field edits with its own value.
fn edited_sides(
    shared: &Tree,
    rng: &mut Rng,
    counter: &mut u64,
    log: &mut Vec<String>,
) -> [Tree; 2] {
    let mut sides = [shared.clone(), shared.clone()];
    let mut files_ops = Vec::new();
    for _ in 0..1 + rng.below(6) {
        if let Some(op) = edit_freely(&mut sides[0], rng, counter, Side::Editor) {
            log.push(format!("Editor: {op:?}"));
            files_ops.push(op);
        }
    }
    for op in files_ops {
        *counter += 1;
        let fresh = *counter;
        let present = sides[1].nodes.keys().cloned().collect::<Vec<_>>();
        let answer = match op {
            Op::Value(id, _)
                if sides[1]
                    .nodes
                    .get(&id)
                    .is_some_and(|node| node.class == "ObjectValue") =>
            {
                let Some(target) = rng.pick(&present) else {
                    continue;
                };
                Op::Value(id, target)
            }
            Op::Value(id, _) => Op::Value(id, format!("v{fresh}")),
            Op::Attribute(id, key, _) => Op::Attribute(id, key, Some(format!("a{fresh}"))),
            Op::Source(id, _) => Op::Source(id, format!("return {fresh}\n")),
            Op::Rename(id, _) => Op::Rename(id, format!("N{fresh}")),
            _ => continue,
        };
        let id = match &answer {
            Op::Value(id, _) | Op::Attribute(id, ..) | Op::Source(id, _) | Op::Rename(id, _) => id,
            _ => continue,
        };
        if rng.below(2) == 0 && sides[1].nodes.contains_key(id) {
            log.push(format!("Studio: {answer:?}"));
            answer.apply(&mut sides[1]);
        }
    }
    for _ in 0..1 + rng.below(6) {
        if let Some(op) = edit_freely(&mut sides[1], rng, counter, Side::Studio) {
            log.push(format!("Studio: {op:?}"));
        }
    }
    sides
}

/// Leaving one conflict undecided applies nothing for it: it stays open,
/// unless the other decisions made it moot, and then neither of its own
/// decisions changes the run.
fn undecided_stays_open(
    base: Option<&Tree>,
    sides: [&Tree; 2],
    open: &[Conflict],
    rng: &mut Rng,
) -> Result<(), String> {
    let decidable = open
        .iter()
        .filter(|conflict| conflict.decidable)
        .collect::<Vec<_>>();
    let mut picks = decidable.clone();
    rng.shuffle(&mut picks);
    for undecided in picks.into_iter().take(3) {
        let others = decidable
            .iter()
            .filter(|conflict| conflict.id != undecided.id)
            .map(|conflict| (conflict.id.clone(), ConflictSide::Studio))
            .collect::<BTreeMap<_, _>>();
        let what = format!("leaving {} ({}) undecided", undecided.id, undecided.detail);
        let partial = merge_from(base, sides[0], sides[1], decisions(&others), rng)
            .map_err(|error| format!("{what}: {error}"))?;
        if partial.conflicts.iter().any(|open| open.id == undecided.id) {
            continue;
        }
        for side in [ConflictSide::Studio, ConflictSide::Editor] {
            let mut with = others.clone();
            with.insert(undecided.id.clone(), side);
            let decided = merge_from(base, sides[0], sides[1], decisions(&with), rng)
                .map_err(|error| format!("{what}, then {side:?}: {error}"))?;
            same_outcome(
                &format!(
                    "{what}: it was settled without its own decision, as {side:?} shows, with {:?} open",
                    identities(&partial)?
                ),
                &partial,
                &decided,
            )?;
        }
    }
    Ok(())
}

/// The laws of deciding conflicts one by one, over edits both sides made
/// freely to one shared tree of two services, or to no shared tree at all.
fn run_decision_seed(seed: u64, log: &mut Vec<String>) -> Result<(), String> {
    let mut rng = Rng(seed);
    let mut counter = 0;
    let mut shared = first_tree(&mut rng, &mut counter);
    add_second_service(&mut shared, &mut rng, &mut counter);
    let first_pairing = rng.below(4) == 0;
    log.push(format!("first pairing: {first_pairing}"));
    let base = (!first_pairing).then_some(&shared);
    let sides = edited_sides(&shared, &mut rng, &mut counter, log);
    let [editor, studio] = &sides;

    // Ids are unique and stable: a second run, with Studio's siblings in
    // another order, gives every conflict the id it had.
    let open = merge_from(base, editor, studio, ConflictPreference::None, &mut rng)?;
    let again = merge_from(base, editor, studio, ConflictPreference::None, &mut rng)?;
    let ids = identities(&open)?;
    if identities(&again)? != ids {
        return Err(format!(
            "the ids changed between two runs: {ids:?} against {:?}",
            identities(&again)?
        ));
    }

    // A decision for an id no conflict of the run has is refused, alone or
    // among decisions for real ones, and it names only the stale one.
    let stale = (0u32..)
        .map(|value| format!("{value:08x}"))
        .find(|id| !ids.contains_key(id))
        .unwrap();
    let mut mixed = open
        .conflicts
        .iter()
        .filter(|conflict| conflict.decidable)
        .map(|conflict| (conflict.id.clone(), ConflictSide::Editor))
        .collect::<BTreeMap<_, _>>();
    mixed.insert(stale.clone(), ConflictSide::Studio);
    for by_id in [
        BTreeMap::from([(stale.clone(), ConflictSide::Studio)]),
        mixed,
    ] {
        match merge_from(base, editor, studio, decisions(&by_id), &mut rng) {
            Err(error) if error.contains(&stale) => {
                if let Some(named) = by_id
                    .keys()
                    .find(|id| **id != stale && error.contains(id.as_str()))
                {
                    return Err(format!("a stale decision's error names {named}: {error}"));
                }
            }
            Err(error) => return Err(format!("a stale decision failed without its id: {error}")),
            Ok(_) => return Err(format!("the stale decision {stale} was taken")),
        }
    }

    // A field both sides changed is an open conflict while nothing decides
    // it, so the run applies nothing.
    if !first_pairing {
        for (id, kind, field) in contested_fields(&shared, editor, studio) {
            if !open.conflicts.iter().any(|conflict| {
                conflict.kind == kind
                    && conflict.field == field
                    && conflict
                        .instance
                        .as_ref()
                        .is_some_and(|instance| instance.id == id)
            }) {
                return Err(format!(
                    "both sides changed {kind:?} {field:?} of {id} and no conflict is open"
                ));
            }
        }
    }
    if open.conflicts.is_empty() {
        return Ok(());
    }
    undecided_stays_open(base, [editor, studio], &open.conflicts, &mut rng)?;

    // A run with every conflict decided toward one side equals the run
    // that prefers that side.
    let side = if rng.below(2) == 0 {
        ConflictSide::Studio
    } else {
        ConflictSide::Editor
    };
    let Some(AllDecided {
        decided,
        records,
        run: all,
    }) = decide_all(base, [editor, studio], side, &mut rng)?
    else {
        return Ok(());
    };
    let preference = match side {
        ConflictSide::Studio => ConflictPreference::Studio,
        ConflictSide::Editor => ConflictPreference::Editor,
    };
    let preferred = merge_from(base, editor, studio, preference, &mut rng)?;
    if !preferred.conflicts.is_empty() {
        return Ok(());
    }
    same_outcome(
        &format!("every conflict decided for {side:?}"),
        &all,
        &preferred,
    )?;

    // Deciding one conflict for the other side changes only what that
    // conflict is about.
    let Ok(all_tree) = &all.tree else {
        return Ok(());
    };
    let mut flips = decided.keys().cloned().collect::<Vec<_>>();
    rng.shuffle(&mut flips);
    for id in flips.into_iter().take(8) {
        let mut flipped = decided.clone();
        flipped.insert(id.clone(), other_side(side));
        // A decision whose conflict only the flipped one brought about is
        // stale now, and the run refuses it: nothing to compare.
        let run = match merge_from(base, editor, studio, decisions(&flipped), &mut rng) {
            Err(error) if error.contains("No open conflict has the id") => continue,
            run => run.map_err(|error| format!("{id} flipped: {error}"))?,
        };
        if !run.conflicts.is_empty() {
            continue;
        }
        let conflict = &records[&id];
        let tree = run
            .tree
            .as_ref()
            .map_err(|error| format!("{id} flipped: {error}"))?;
        if let Some(outside) = outside_scope(conflict, [editor, studio], all_tree, tree) {
            return Err(format!(
                "deciding {id} ({}, {}) the other way changed more than it: {outside}",
                conflict.detail,
                conflict_identity(conflict)
            ));
        }
    }
    Ok(())
}

#[test]
fn seeded_decisions_by_id_keep_the_laws_of_a_conflict_record() {
    run_seeds_and(80, &[1030002900], run_decision_seed);
}

/// The files the daemon holds as what Studio holds, at the Studio version
/// its proof was taken at: every change Studio takes, its own pushes
/// included, moves the version, as it retires a proof.
struct Held {
    project: ProjectSnapshot,
    version: u64,
}

static BASELINE_OUTCOMES: [std::sync::atomic::AtomicUsize; 2] =
    [const { std::sync::atomic::AtomicUsize::new(0) }; 2];

/// One edit of the kind either side makes: a value set or cleared, an
/// attribute set or removed, a script's source, or a rename.
fn edit_one(tree: &mut Tree, rng: &mut Rng, counter: &mut u64) -> String {
    *counter += 1;
    let ids = tree
        .nodes
        .keys()
        .filter(|id| *id != ROOT)
        .cloned()
        .collect::<Vec<_>>();
    let id = rng.pick(&ids).unwrap();
    let node = tree.nodes.get_mut(&id).unwrap();
    let kind = match rng.below(6) {
        0 if node.class == "StringValue" => {
            node.value = Some(format!("v{counter}"));
            "value"
        }
        1 if node.class == "StringValue" => {
            node.value = None;
            "value cleared"
        }
        2 if node.class == "ModuleScript" => {
            node.source = Some(format!("return {counter}\n"));
            "source"
        }
        3 => {
            node.attributes.clear();
            "attributes cleared"
        }
        4 if rng.below(3) == 0 => {
            node.name = format!("R{counter}");
            "rename"
        }
        _ => {
            node.attributes
                .insert(format!("A{}", rng.below(3)), format!("a{counter}"));
            "attribute"
        }
    };
    format!("{kind} of {id}")
}

fn settled_of(snapshot: &ProjectSnapshot) -> PathMap<PublishEntryState> {
    snapshot
        .entries
        .iter()
        .map(|(path, entry)| (path.clone(), entry_publish_state(entry)))
        .collect()
}

/// A pull: answered from the baseline, or a capture that keeps one where
/// the files are still what it wrote and Studio did not change meanwhile.
fn pull_step(
    rng: &mut Rng,
    (studio, files, version): (&mut Tree, &mut Tree, &mut u64),
    held: Option<Held>,
    (counter, log): (&mut u64, &mut Vec<String>),
) -> Result<Option<Held>, String> {
    let current = files.snapshot(None);
    if let Some(held) = held.filter(|held| held.version == *version && held.project == current) {
        log.push("pull answered unchanged".into());
        if let Some(difference) = files.difference(studio) {
            return Err(format!(
                "a pull answered unchanged where a capture writes: {difference}"
            ));
        }
        return Ok(Some(held));
    }
    let proof = *version;
    *files = studio.clone();
    let settled = settled_of(&files.snapshot(None));
    if rng.below(4) == 0 {
        let edit = edit_one(files, rng, counter);
        log.push(format!("pull, then a file edit: {edit}"));
    }
    if rng.below(4) == 0 {
        let edit = edit_one(studio, rng, counter);
        *version += 1;
        log.push(format!("pull, with a Studio edit: {edit}"));
    }
    let project = files.snapshot(None);
    let kept = publish_settled(&project, &settled) && proof == *version;
    BASELINE_OUTCOMES[usize::from(kept)].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Ok(kept.then_some(Held {
        project,
        version: *version,
    }))
}

fn run_baseline_seed(seed: u64, log: &mut Vec<String>) -> Result<(), String> {
    let mut rng = Rng(seed);
    let mut counter = 0;
    let mut studio = first_tree(&mut rng, &mut counter);
    let mut files = studio.clone();
    let mut version = 0;
    let mut held = None;
    for step in 0..40 {
        match rng.below(4) {
            0 => {
                let edit = edit_one(&mut files, &mut rng, &mut counter);
                log.push(format!("file edit: {edit}"));
            }
            1 => {
                let edit = edit_one(&mut studio, &mut rng, &mut counter);
                version += 1;
                log.push(format!("Studio edit: {edit}"));
            }
            2 => {
                held = pull_step(
                    &mut rng,
                    (&mut studio, &mut files, &mut version),
                    held,
                    (&mut counter, log),
                )?;
            }
            _ => {
                let current = files.snapshot(None);
                if held
                    .as_ref()
                    .is_some_and(|held: &Held| held.version == version && held.project == current)
                {
                    log.push("full push answered unchanged".into());
                    if let Some(difference) = files.difference(&studio) {
                        return Err(format!(
                            "a full push answered unchanged where it writes: {difference}"
                        ));
                    }
                } else {
                    log.push("full push".into());
                    studio = files.clone();
                    version += 1;
                    held = Some(Held {
                        project: current,
                        version,
                    });
                }
            }
        }
        if let Some(held) = held.as_ref().filter(|held| held.version == version) {
            let tree = Tree::read(&held.project)?;
            if let Some(difference) = tree.difference(&studio) {
                return Err(format!(
                    "step {step}: the held baseline is not what Studio holds: {difference}"
                ));
            }
        }
    }
    Ok(())
}

/// The services of the scoped-pull model, each one root with one store:
/// `root`, `root2` and `root3`, which holds Terrain.
const SCOPED_SERVICES: [&str; 3] = ["ReplicatedStorage", "ServerStorage", "Workspace"];

const SCOPED_OUTCOMES: [&str; 8] = [
    "scoped pull kept a baseline",
    "scoped pull published and kept none",
    "scoped pull fell back to a whole pull",
    "pull not scoped: Studio could not say where it moved",
    "scope took a store referring into a moved service",
    "pull not scoped: it covers every service",
    "a scoped pull's baseline answered a later pull",
    "scope left out a store referring into a service moved only in values",
];

static SCOPED_COUNTS: [std::sync::atomic::AtomicUsize; 8] =
    [const { std::sync::atomic::AtomicUsize::new(0) }; 8];

fn scoped_outcome(index: usize) {
    SCOPED_COUNTS[index].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

const INSTANCE_OUTCOMES: [&str; 16] = [
    "a pull of instances wrote",
    "a pull of instances found nothing to write",
    "a pull of instances met a difference Studio did not name",
    "a pull of instances met a named reference",
    "a pull of instances met a change outside its capture",
    "a pull of instances wrote several",
    "a pull of instances wrote one touched under another",
    "a pull of instances wrote with a change since its proof",
    "a pull of instances wrote over a store a pull aligned",
    "a joint carried a change to an instance Studio named nothing of",
    "a pull of instances wrote what Studio made of a pushed value",
    "a pull of instances met a push to an instance Studio did not name",
    "a pull of instances wrote beside a service captured whole",
    "a pull of instances wrote the file of a script",
    "a pull of instances wrote one read by itself",
    "a pull of instances wrote beside the text a push gave a script",
];

static INSTANCE_COUNTS: [std::sync::atomic::AtomicUsize; 16] =
    [const { std::sync::atomic::AtomicUsize::new(0) }; 16];

fn instance_outcome(index: usize) {
    INSTANCE_COUNTS[index].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

const STRUCTURE_OUTCOMES: [&str; 18] = [
    "a pull of what came, left or moved wrote",
    "a pull of what came, left or moved wrote in several services",
    "a pull wrote instances that came",
    "a pull wrote what is left of instances that left",
    "a pull wrote instances that moved within their service",
    "a pull of what came, left or moved met a change outside its capture",
    "a pull of what came, left or moved wrote over a pushed value",
    "a pull of what came, left or moved wrote beside a service captured whole",
    "a pull wrote a store that a push changed the instances of",
    "a pull left a store as a push of its instances wrote it",
    "a pull of what came, left or moved wrote the text of a script",
    "a pull of what came, left or moved wrote one read by itself",
    "a pull of what came, left or moved took the script files of a push",
    "a pull of what came, left or moved wrote the store of a mapped folder",
    "a pull of what came, left or moved wrote two stores of a service",
    "a pull wrote the store of a mapped folder that a push changed the instances of",
    "a pull wrote a store of a mapped service over a pushed value",
    "a pull of what came, left or moved made or removed the file of a script",
];

static STRUCTURE_COUNTS: [std::sync::atomic::AtomicUsize; 18] =
    [const { std::sync::atomic::AtomicUsize::new(0) }; 18];

fn structure_outcome(index: usize) {
    STRUCTURE_COUNTS[index].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// What the plugin lays one change to: each service it touched with how
/// (`values`, `children`, `subtree`, `left` where nothing told the old place,
/// or `whole`) and, for values it names, the instance and what of it changed,
/// and for a subtree the instance and whether it `arrived` or was `renamed`;
/// or `None` where no service answers for it.
type Laid = Option<Vec<(String, &'static str, Option<(String, &'static str)>)>>;

/// Removed subtrees by when they left, which an undo brings back with their
/// identities.
type Removed = Vec<(u64, Vec<(String, Node)>)>;

/// Studio in the scoped-pull model, with what the plugin lays each change
/// to, by the version the change made.
struct ScopedStudio {
    tree: Tree,
    /// Each change with the tree before it.
    changes: Vec<(Tree, Laid)>,
    removed: Removed,
    /// When Studio took its latest proof; the plugin lays an instance that
    /// arrives in a service by it.
    proof: u64,
}

/// When the model made an instance: its id carries the counter then.
fn created(id: &str) -> u64 {
    id.trim_start_matches(|character: char| !character.is_ascii_digit())
        .parse()
        .unwrap_or(0)
}

/// The debug id Studio gives an instance of the model.
fn debug_id(id: &str) -> String {
    let number = match id {
        "terrain" => 1,
        root if root.starts_with("root") => created(root),
        _ => 10 + created(id),
    };
    format!("0_{number}")
}

impl ScopedStudio {
    fn version(&self) -> u64 {
        self.changes.len() as u64
    }

    /// The instance the plugin names for the change `at` that is laid to `id`:
    /// of a parent that a pull may read without what stands under it, the
    /// child that changed.
    fn named_for(&self, proof: usize, at: usize, id: &str) -> String {
        let trees = [&self.changes[proof].0, &self.changes[at].0, &self.tree];
        let read_alone = trees.map(|tree| tree.subtree(id).len() > TAKEN_WITH);
        let before = &self.changes[at].0;
        let after = self.changes.get(at + 1).map_or(&self.tree, |(was, _)| was);
        let changed = |id: &String| before.nodes.get(id) != after.nodes.get(id);
        (after.children(id).into_iter())
            .find(|child| read_alone.contains(&true) && !changed(&id.to_string()) && changed(child))
            .unwrap_or_else(|| id.to_string())
    }

    /// The plugin's answer for the proof taken at `proof`, as it sends it:
    /// an instance whose values it named stands where it stands now, and
    /// one that left its service since is left out.
    fn answer_since(&self, proof: u64) -> Value {
        let mut kinds = BTreeMap::<String, Vec<&str>>::new();
        let mut named = BTreeMap::<(String, String), BTreeSet<&str>>::new();
        let mut standing = BTreeMap::<(String, String), Option<usize>>::new();
        let mut arrived = 0;
        for (at, (_, change)) in self.changes.iter().enumerate().skip(proof as usize) {
            let Some(touched) = change else {
                return json!({"unknown": "no service answers for a change"});
            };
            for (service, kind, instance) in touched {
                match instance {
                    Some((id, how)) if *kind == "subtree" => {
                        let at = (standing.entry((service.clone(), id.clone()))).or_default();
                        if *how == "arrived" {
                            arrived += 1;
                            *at = Some(arrived);
                        }
                    }
                    Some((id, field)) => {
                        named
                            .entry((service.clone(), self.named_for(proof as usize, at, id)))
                            .or_default()
                            .insert(*field);
                    }
                    None => kinds.entry(service.clone()).or_default().push(*kind),
                }
            }
        }
        let services = (kinds.keys())
            .chain(
                named
                    .keys()
                    .chain(standing.keys())
                    .map(|(service, _)| service),
            )
            .cloned()
            .collect::<BTreeSet<_>>();
        let touched = services
            .iter()
            .map(|service| {
                let unnamed = kinds.get(service).map(Vec::as_slice).unwrap_or_default();
                let of_service = |kind: &str| json!({"pathSegments": [service], "pathOrdinals": [1], "kind": kind});
                let mut entries = (unnamed.iter().filter(|kind| **kind != "left"))
                    .map(|kind| of_service(kind))
                    .collect::<Vec<_>>();
                let was = self.changes.get(proof as usize).map_or(&self.tree, |(was, _)| was);
                let only_in = |tree: &Tree, other: &Tree| {
                    (tree.nodes.keys())
                        .filter(|id| {
                            tree.service_of(id) == Some(service)
                                && other.service_of(id) != Some(service)
                        })
                        .map(|id| debug_id(id))
                        .collect::<Vec<_>>()
                };
                let left = unnamed.contains(&"left");
                for (kind, ids, told) in [
                    ("came", only_in(&self.tree, was), false),
                    (if left { "left" } else { "gone" }, only_in(was, &self.tree), left),
                ] {
                    if told || !ids.is_empty() {
                        let mut entry = of_service(kind);
                        entry["debugIds"] = json!(ids);
                        entries.push(entry);
                    }
                }
                for ((at, id), arrived) in &standing {
                    if at != service || self.tree.service_of(id) != Some(service.as_str()) {
                        continue;
                    }
                    let segments = self.tree.name_path(id);
                    let parent = self.tree.nodes[id].parent.as_deref().unwrap_or_default();
                    entries.push(json!({
                        "pathSegments": segments, "pathOrdinals": vec![1; segments.len()],
                        "kind": "subtree", "debugId": debug_id(id),
                        "parentDebugId": debug_id(parent), "arrived": arrived,
                    }));
                }
                for ((at, id), fields) in &named {
                    // The plugin lays one thing to an instance.
                    if at != service
                        || standing.contains_key(&(at.clone(), id.clone()))
                        || self.tree.service_of(id) != Some(service.as_str())
                    {
                        continue;
                    }
                    let segments = self.tree.name_path(id);
                    entries.push(json!({
                        "pathSegments": segments, "pathOrdinals": vec![1; segments.len()],
                        "kind": "values", "debugId": debug_id(id),
                        "properties": fields.iter().filter(|field| !field.starts_with('@')).collect::<Vec<_>>(),
                        "attributes": fields.contains("@attributes"), "tags": fields.contains("@tags"),
                    }));
                }
                let entries = if unnamed.contains(&"whole") || entries.is_empty() {
                    json!("whole")
                } else {
                    Value::Array(entries)
                };
                (service.clone(), entries)
            })
            .collect::<Map<_, _>>();
        json!({"services": services, "touched": touched})
    }

    fn edit(&mut self, rng: &mut Rng, counter: &mut u64, log: &mut Vec<String>) {
        let was = self.tree.clone();
        if rng.below(12) == 0 {
            log.push("Studio: the observation ended".into());
            self.changes.push((was, None));
            return;
        }
        let (what, touched) = scoped_edit(
            &mut self.tree,
            (&mut self.removed, self.proof),
            rng,
            counter,
        );
        log.push(format!("Studio: {what}, laid to {touched:?}"));
        self.changes.push((was, touched));
    }

    fn take_proof(&mut self, counter: u64) -> u64 {
        self.proof = counter;
        self.version()
    }
}

/// Workspace with its Terrain, and ObjectValues between it and the other
/// services.
fn add_workspace(tree: &mut Tree, rng: &mut Rng, counter: &mut u64) {
    for (id, name, parent, value) in [
        ("root3", "Workspace", None, None),
        ("terrain", "Terrain", Some("root3"), Some("voxels")),
    ] {
        tree.nodes.insert(
            id.to_string(),
            Node {
                name: name.to_string(),
                class: name.to_string(),
                parent: parent.map(str::to_string),
                value: value.map(str::to_string),
                attributes: BTreeMap::new(),
                source: None,
            },
        );
    }
    let elsewhere = tree
        .nodes
        .keys()
        .filter(|id| !id.starts_with("root") && *id != "terrain")
        .cloned()
        .collect::<Vec<_>>();
    for _ in 0..3 + rng.below(4) {
        *counter += 1;
        let parent = if rng.below(3) == 0 {
            rng.pick(&elsewhere)
        } else {
            rng.pick(&tree.subtree("root3"))
                .filter(|id| id.as_str() != "terrain")
        };
        let target = rng.pick(&tree.nodes.keys().cloned().collect::<Vec<_>>());
        let class = ["Folder", "ObjectValue", "ObjectValue", "StringValue"][rng.below(4)];
        let node = new_node(
            class,
            parent.unwrap_or_else(|| "root3".to_string()),
            *counter,
            target,
        );
        tree.nodes.insert(format!("w{counter}"), node);
    }
}

/// One edit of the scoped model, with what the plugin lays it to under the
/// proof taken at `proof`.
fn scoped_edit(
    tree: &mut Tree,
    removed: (&mut Removed, u64),
    rng: &mut Rng,
    counter: &mut u64,
) -> (String, Laid) {
    loop {
        if let Some(edit) = try_scoped_edit(tree, (&mut *removed.0, removed.1), rng, counter) {
            return edit;
        }
    }
}

fn try_scoped_edit(
    tree: &mut Tree,
    (removed, proof): (&mut Removed, u64),
    rng: &mut Rng,
    counter: &mut u64,
) -> Option<(String, Laid)> {
    *counter += 1;
    let fresh = *counter;
    let movable = tree
        .nodes
        .iter()
        .filter(|(_, node)| node.parent.is_some() && node.class != "Terrain")
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>();
    let all = tree.nodes.keys().cloned().collect::<Vec<_>>();
    let laid = |tree: &Tree, id: &str, kind: &'static str| {
        Some(vec![(tree.service_of(id)?.to_string(), kind, None)])
    };
    let arrived = |tree: &Tree, id: String| {
        let service = tree.service_of(&id)?.to_string();
        Some(vec![
            (service.clone(), "children", None),
            (service, "subtree", Some((id, "arrived"))),
        ])
    };
    // Values the plugin names: of the instance, or, as a model of a change
    // it misses, of the instance's parent. A capture holds no reference and
    // compares no text, so a pull of instances counts on Studio naming each.
    let misnamed = rng.below(6) == 0;
    let named = |tree: &Tree, id: &str, field: &'static str, misnamed: bool| {
        let parent = tree.nodes[id].parent.clone().filter(|parent| {
            misnamed && tree.nodes[parent].parent.is_some() && tree.nodes[parent].class != "Terrain"
        });
        let id = parent.unwrap_or_else(|| id.to_string());
        Some(vec![(
            tree.service_of(&id)?.to_string(),
            "values",
            Some((id, field)),
        )])
    };
    let edit = match rng.below(11) {
        0..=4 => {
            let id = rng.pick(&movable)?;
            let class = tree.nodes[&id].class.clone();
            let node = tree.nodes.get_mut(&id)?;
            let (what, field) = match (rng.below(5), class.as_str()) {
                (0, "StringValue") => {
                    node.value = Some(format!("v{fresh}"));
                    // A joint carries the change to another instance of the
                    // service with no event of its own; the plugin names
                    // nothing of an instance with a joint.
                    let subtree = tree.subtree(&id);
                    let service = tree.service_of(&id).map(str::to_string);
                    let beside = (tree.nodes.iter())
                        .filter(|(other, node)| {
                            node.class == "StringValue"
                                && !subtree.contains(other)
                                && tree.service_of(other).map(str::to_string) == service
                        })
                        .map(|(other, _)| other.clone())
                        .collect::<Vec<_>>();
                    if let Some(other) = rng.pick(&beside).filter(|_| rng.below(4) == 0) {
                        tree.nodes.get_mut(&other)?.value = Some(format!("j{fresh}"));
                        instance_outcome(9);
                        let touched = laid(tree, &id, "values");
                        return Some((format!("value of {id}, carried to {other}"), touched));
                    }
                    ("value", Some("Value"))
                }
                (0, "ObjectValue") => {
                    node.value = rng.pick(&all);
                    ("reference", Some("Value"))
                }
                (1, "ModuleScript") => {
                    node.source = Some(format!("return {fresh}\n"));
                    // Edited while it, or what it stands in, stood in another
                    // place: Studio tells of the place alone.
                    let above = |id: &String| tree.nodes[id].parent.clone();
                    let above = (std::iter::successors(Some(id.clone()), above))
                        .filter(|id| movable.contains(id))
                        .collect::<Vec<_>>();
                    if let Some(back) = rng.pick(&above).filter(|_| rng.below(3) == 0) {
                        let what = format!("source of {id}, with {back} out of its place");
                        return Some((what, arrived(tree, back)));
                    }
                    ("source", Some("Source"))
                }
                (2, _) => {
                    node.name = format!("R{fresh}");
                    let service = tree.service_of(&id)?.to_string();
                    let touched = vec![
                        (service.clone(), "children", None),
                        (service, "subtree", Some((id.clone(), "renamed"))),
                    ];
                    return Some((format!("rename of {id}"), Some(touched)));
                }
                (3, _) => {
                    let key = format!("A{}", rng.below(2));
                    if rng.below(3) == 0 {
                        node.attributes.remove(&key);
                    } else {
                        node.attributes.insert(key, format!("a{fresh}"));
                    }
                    let above = node.parent.clone().filter(|_| rng.below(4) == 0);
                    if let Some(above) = above.filter(|above| movable.contains(above)) {
                        let attributes = &mut tree.nodes.get_mut(&above)?.attributes;
                        attributes.insert("A0".into(), format!("a{fresh}"));
                        let touched = [&id, &above]
                            .map(|id| named(tree, id, "@attributes", false).unwrap_or_default());
                        let what = format!("attribute of {id} and of {above}");
                        return Some((what, Some(touched.concat())));
                    }
                    ("attribute", Some("@attributes"))
                }
                (4, _) => {
                    // A tag is an attribute here; the first or last use of a
                    // tag anywhere is the tag's creation or retirement.
                    let key = format!("Tag{}", rng.below(2));
                    if node.attributes.remove(&key).is_none() {
                        node.attributes.insert(key.clone(), String::new());
                    }
                    let uses = tree
                        .nodes
                        .values()
                        .filter(|node| node.attributes.contains_key(&key))
                        .count();
                    let first_or_last =
                        uses == 0 || (uses == 1 && tree.nodes[&id].attributes.contains_key(&key));
                    let touched = if first_or_last {
                        None
                    } else {
                        named(tree, &id, "@attributes", misnamed)
                    };
                    return Some((format!("tag {key} of {id}"), touched));
                }
                _ => return None,
            };
            let touched = match field {
                Some(field) => {
                    let told = matches!(what, "reference" | "source");
                    named(tree, &id, field, misnamed && !told)
                }
                None => laid(tree, &id, "values"),
            };
            (format!("{what} of {id}"), touched)
        }
        5 => {
            tree.nodes.get_mut("terrain")?.value = Some(format!("voxels{fresh}"));
            (
                "Terrain voxels".to_string(),
                named(tree, "terrain", "Value", false),
            )
        }
        6 | 7 => {
            // A move within a service has no old parent to name, nor has one
            // to another where Studio tells of it once it stands there.
            let id = rng.pick(&movable)?;
            let parent = rng.pick(&all)?;
            if parent == "terrain" || tree.subtree(&id).contains(&parent) {
                return None;
            }
            let from = tree.service_of(&id)?.to_string();
            Op::Move(id.clone(), parent.clone()).apply(tree);
            let to = tree.service_of(&id)?.to_string();
            let left = match rng.below(4) {
                0 if from != to => "children",
                1 => "whole",
                _ => "left",
            };
            let touched = vec![
                (from, left, None),
                (to.clone(), "children", None),
                (to, "subtree", Some((id.clone(), "arrived"))),
            ];
            (format!("move of {id} into {parent}"), Some(touched))
        }
        8 => {
            let id = rng.pick(&movable)?;
            let left = ["children", "left"][rng.below(2)];
            let touched = laid(tree, &id, left);
            removed.push((
                fresh,
                tree.subtree(&id)
                    .into_iter()
                    .map(|id| {
                        let node = tree.nodes[&id].clone();
                        (id, node)
                    })
                    .collect(),
            ));
            Op::Delete(id.clone()).apply(tree);
            (format!("removal of {id}"), touched)
        }
        9 => {
            let parent = rng.pick(&all)?;
            if parent == "terrain" {
                return None;
            }
            let class = ["Folder", "StringValue", "ModuleScript", "ObjectValue"][rng.below(4)];
            let node = new_node(class, parent.clone(), fresh, rng.pick(&all));
            let id = format!("s{fresh}");
            tree.nodes.insert(id.clone(), node);
            let touched = (fresh > proof).then(|| arrived(tree, id)).flatten();
            (format!("new {class} in {parent}"), touched)
        }
        _ => {
            // An undo brings a removed subtree back with its identities, so
            // a reference another store held to it while it was away is
            // written again. The plugin lays it to its service only where
            // it left since the proof, or was made since and so was named
            // by no store before.
            let index = rng.below(removed.len().max(1));
            let (_, subtree) = removed.get(index)?;
            let parent = subtree[0].1.parent.clone()?;
            if !tree.nodes.contains_key(&parent)
                || subtree.iter().any(|(id, _)| tree.nodes.contains_key(id))
            {
                return None;
            }
            let (left, subtree) = removed.remove(index);
            let id = subtree[0].0.clone();
            let what = format!("undo of the removal of {id}");
            let placed = left > proof || subtree.iter().all(|(id, _)| created(id) > proof);
            tree.nodes.extend(subtree);
            (what, placed.then(|| arrived(tree, id)).flatten())
        }
    };
    Some(edit)
}

/// A whole pull of the scoped model: the files become Studio, and keep a
/// baseline where neither side changed while it wrote.
fn scoped_whole_pull(
    rng: &mut Rng,
    (studio, files): (&mut ScopedStudio, &mut Tree),
    (counter, log): (&mut u64, &mut Vec<String>),
) -> Option<Held> {
    log.push("whole pull".into());
    let proof = studio.take_proof(*counter);
    *files = studio.tree.clone();
    let settled = settled_of(&files.snapshot(None));
    if rng.below(5) == 0 {
        let (what, _) = scoped_edit(files, (&mut Vec::new(), 0), rng, counter);
        log.push(format!("  then a file edit: {what}"));
    }
    if rng.below(5) == 0 {
        studio.edit(rng, counter, log);
    }
    let project = files.snapshot(None);
    (publish_settled(&project, &settled) && proof == studio.version()).then_some(Held {
        project,
        version: proof,
    })
}

/// Pushes a value of the files, which Studio may keep otherwise or not name,
/// or the text of a script, which it keeps.
fn push_value(
    rng: &mut Rng,
    (studio, files): (&mut ScopedStudio, &mut Tree),
    (counter, log): (&mut u64, &mut Vec<String>),
) {
    let movable = (files.nodes.iter())
        .filter(|(id, node)| {
            node.parent.is_some() && node.class != "Terrain" && studio.tree.nodes.contains_key(*id)
        })
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>();
    let scripts = (movable.iter())
        .filter(|id| files.nodes[*id].source.is_some())
        .cloned()
        .collect::<Vec<_>>();
    let script = rng.pick(&scripts).filter(|_| rng.below(2) == 0);
    let Some(id) = script.or_else(|| rng.pick(&movable)) else {
        return;
    };
    *counter += 1;
    let was = studio.tree.clone();
    let field = match files.nodes[&id].class.as_str() {
        "StringValue" | "ObjectValue" if rng.below(3) > 0 => "Value",
        _ if files.nodes[&id].source.is_some() && rng.below(3) > 0 => "Source",
        _ => "@attributes",
    };
    let refers = files.nodes[&id].class == "ObjectValue";
    let kept = rng.below(3) > 0 || field == "Source";
    let (sent, made) = match (field, refers) {
        ("Value", true) => (rng.pick(&movable), was.nodes[&id].value.clone()),
        ("Source", _) => (Some(format!("return {counter}\n")), None),
        _ => (Some(format!("p{counter}")), Some(format!("p{counter}~"))),
    };
    let made = if kept { sent.clone() } else { made };
    for (tree, value) in [(files, sent), (&mut studio.tree, made)] {
        let node = tree.nodes.get_mut(&id).unwrap();
        match field {
            "Value" => node.value = value,
            "Source" => node.source = value,
            _ => drop(
                node.attributes
                    .insert("A0".into(), value.unwrap_or_default()),
            ),
        }
    }
    let service = studio.tree.service_of(&id).map(str::to_string);
    let mut touched = Vec::from_iter(service.map(|at| (at, "values", Some((id.clone(), field)))));
    let named = rng.below(4) > 0;
    if !named {
        touched.clear();
    }
    log.push(format!(
        "push of {field} of {id}, named: {named}, kept: {kept}"
    ));
    studio.changes.push((was, Some(touched)));
}

/// Pushes an edit of the files that Studio takes as it is; one that they
/// cannot hold is Studio's own.
fn push_edit(
    rng: &mut Rng,
    (studio, files): (&mut ScopedStudio, &mut Tree),
    (counter, log): (&mut u64, &mut Vec<String>),
) {
    let was = studio.tree.clone();
    studio.edit(rng, counter, log);
    let mut pushed = files.clone();
    for id in was.nodes.keys().chain(studio.tree.nodes.keys()) {
        let now = studio.tree.nodes.get(id);
        if was.nodes.get(id) != now {
            pushed.nodes.remove(id);
            (pushed.nodes).extend(now.map(|node| (id.clone(), node.clone())));
        }
    }
    if pushed.stands() {
        log.push("  which a push made".into());
        *files = pushed;
    }
}

/// A pull of the scoped model. Under a held baseline whose files are
/// unchanged it captures only the services Studio moved in since and the
/// stores referring into them, decided by the code a pull runs, and its
/// files must be byte for byte those of a whole pull at its capture.
fn scoped_pull_step(
    rng: &mut Rng,
    (studio, files): (&mut ScopedStudio, &mut Tree),
    held: Option<Held>,
    (counter, from_scope, log): (&mut u64, &mut bool, &mut Vec<String>),
) -> Result<Option<Held>, String> {
    let Some(mut held) = held.filter(|held| held.project == files.snapshot(None)) else {
        *from_scope = false;
        return Ok(scoped_whole_pull(rng, (studio, files), (counter, log)));
    };
    let mut pulled = Pulled {
        proof: json!(held.version),
        sourcemap: Box::default(),
        files: HeldEntries::new(),
        captured: false,
        held_back: None,
        exact: false,
    };
    while rng.below(3) == 0 {
        match rng.below(2) {
            0 => push_value(rng, (studio, files), (counter, log)),
            _ => push_edit(rng, (studio, files), (counter, log)),
        }
        if rng.below(3) == 0 {
            studio.edit(rng, counter, log);
        }
        let now = files.snapshot(None);
        pulled = pulled.follow(&held.project, &now);
        held.project = now;
    }
    let mut then = HeldEntries::new();
    let service_of = |path: &Path| {
        (SCOPED_SERVICES.iter())
            .find(|service| path.starts_with(Path::new("src").join(service)))
            .map(|service| service.to_string())
    };
    let sent = Sent::since(&pulled.files, &held.project, &mut then, service_of)
        .map_err(|error| format!("{error:#}"))?;
    let mut base = held.project.clone();
    base.exchange(&mut then);
    let mut before = held.project.clone();
    before.exchange(&mut pulled.files.clone());
    let current = held.project.clone();
    if held.version == studio.version() {
        log.push("pull answered unchanged".into());
        if let Some(difference) = files.difference(&studio.tree) {
            return Err(format!(
                "a pull answered unchanged where a capture writes: {difference}"
            ));
        }
        if *from_scope {
            scoped_outcome(6);
        }
        return Ok(Some(held));
    }
    *from_scope = false;
    let stores = SCOPED_SERVICES
        .iter()
        .map(|service| {
            let store = service_settings_path(&Path::new("src").join(service));
            (service.to_string(), store)
        })
        .collect::<BTreeMap<_, _>>();
    let mut moved = match StudioMoved::of(ProofScope::parse(&studio.answer_since(held.version))) {
        Ok(moved) => moved,
        Err(reason) => {
            log.push(format!("pull not scoped: {reason}"));
            scoped_outcome(3);
            return Ok(scoped_whole_pull(rng, (studio, files), (counter, log)));
        }
    };
    (moved.services).extend(pulled.files.keys().filter_map(|path| service_of(path)));
    for service in sent.files.iter().filter_map(|path| service_of(path)) {
        moved.touched.insert(service, None);
    }
    let moved = (moved.referred_in(&held.project)).map_err(|error| format!("{error:#}"))?;
    if !moved.referring.is_empty() {
        scoped_outcome(4);
    }
    let scope = moved.captured();
    let whole_moved: StructuralChanges = (moved.services.iter())
        .map(|service| (service.clone(), vec![StructuralPathChange::WholeService]))
        .collect();
    if !referring_services_for_changes(&held.project, &whole_moved)
        .map_err(|error| format!("{error:#}"))?
        .is_subset(&scope)
    {
        scoped_outcome(7);
    }
    log.push(format!(
        "pull scoped to {scope:?}: Studio moved {:?}, structure in {:?}, stores referring to it {:?}",
        moved.services, moved.paths_moved, moved.referring
    ));
    if scope.len() >= SCOPED_SERVICES.len() {
        scoped_outcome(5);
        return Ok(scoped_whole_pull(rng, (studio, files), (counter, log)));
    }
    let proof = studio.take_proof(*counter);
    let at_proof = studio.tree.snapshot(None);
    // With nothing to capture, the pull is of Studio at the proof.
    if !scope.is_empty() && rng.below(4) == 0 {
        log.push("  before the capture:".into());
        studio.edit(rng, counter, log);
    }
    let whole = studio.tree.snapshot(None);
    let paths = scope
        .iter()
        .map(|service| Path::new("src").join(service))
        .collect::<Vec<_>>();
    let in_scope = ScopeSet::new(&paths);
    let under_scope = |snapshot: &ProjectSnapshot| ProjectSnapshot {
        entries: snapshot
            .entries
            .iter()
            .filter(|(path, _)| in_scope.contains(path))
            .map(|(path, entry)| (path.clone(), entry.clone()))
            .collect(),
    };
    let captured = under_scope(&whole);
    if rng.below(4) == 0 {
        log.push("  after the capture:".into());
        studio.edit(rng, counter, log);
    }
    // An attribute of an instance Studio named, changed after the capture.
    let named = (moved.touched.values().flatten().flatten())
        .filter_map(|entry| Some(entry.fields.as_ref()?.debug_id.as_str()))
        .filter_map(|debug| {
            (studio.tree.nodes.keys())
                .find(|id| debug_id(id) == debug)
                .cloned()
        })
        .collect::<Vec<_>>();
    if let Some(id) = rng.pick(&named).filter(|_| rng.below(3) == 0)
        && let Some(service) = studio.tree.service_of(&id).map(str::to_string)
    {
        *counter += 1;
        let value = format!("a{counter}");
        let was = studio.tree.clone();
        studio
            .tree
            .nodes
            .get_mut(&id)
            .unwrap()
            .attributes
            .insert("A0".into(), value);
        log.push(format!("  after the capture: attribute of {id}"));
        let touched = vec![(service, "values", Some((id, "@attributes")))];
        studio.changes.push((was, Some(touched)));
    }
    let premise = if studio.version() == proof {
        ScopedPremise::Held
    } else {
        let now = ProofScope::parse(&studio.answer_since(proof));
        scoped_premise(&now, &scope, &held.project).map_err(|error| format!("{error:#}"))?
    };
    log.push(format!("  premise: {premise:?}"));
    let since = (studio.version() != proof).then(|| ProofScope::parse(&studio.answer_since(proof)));
    let as_pulled = (scope.iter())
        .filter(|service| !sent.stores.contains_key(&stores[*service]))
        .cloned()
        .collect();
    let (aligned, kept) = aligned_stores(&base, (&as_pulled, &stores), rng);
    // The stores that the instances Studio touched tell, and the rest captured.
    let in_parts = |taken: TouchedStores, held: &ProjectSnapshot, whole: &ProjectSnapshot| {
        let mut project = held.clone();
        for store in taken.stores {
            match store.now {
                Some(now) => _ = project.entries.insert(store.path, SnapshotEntry::File(now)),
                None => _ = project.entries.remove(&store.path),
            }
        }
        let paths = (taken
            .whole
            .iter()
            .map(|service| Path::new("src").join(service)))
        .collect::<Vec<_>>();
        let captured = ScopeSet::new(&paths);
        let mut written = whole.clone();
        (written.entries).retain(|path, _| captured.contains(path));
        rescope(&mut project, written, &paths);
        project
    };
    let mut told = (0, false, false);
    let taken = taken_in_parts((&aligned, &sent), &moved, |touched| {
        let taken = instance_pull(
            (&aligned, &sent),
            (touched, &stores),
            &whole,
            since.as_ref(),
            &mut told,
        );
        if let Err(refused) = &taken {
            log.push(format!("  instance pull not taken: {}", refused.reason));
            for (index, cause) in [
                (2, "where Studio named no change"),
                (3, "which the capture does not hold"),
                (4, "Studio moved outside the captured instances"),
                (11, SENT_ELSEWHERE),
            ] {
                if refused.reason.contains(cause) {
                    instance_outcome(index);
                }
            }
        }
        Ok(taken)
    });
    let taken = taken.map_err(|error| format!("{error:#}"))?;
    let (wrote, beside) = (!taken.stores.is_empty(), !taken.whole.is_empty());
    let wrote_script = (taken.stores.iter()).any(|store| is_source_path(&store.path));
    // Where Studio moved outside what is captured, a whole pull follows.
    let publishes = !beside || premise != ScopedPremise::False;
    let by_instances = publishes && taken.whole != scope;
    let project = in_parts(taken, &aligned, &whole);
    if publishes && project != whole {
        let difference = Tree::read(&project)?.difference(&Tree::read(&whole)?);
        if !kept || difference.is_some() || !stores_a_pull_leaves(&project, &whole)? {
            return Err(format!(
                "a pull of instances wrote other files than a whole pull: {difference:?}"
            ));
        }
    }
    if by_instances {
        let (roots, nested, alone) = told;
        log.push(format!(
            "  instance pull of {roots} instances, written: {wrote}, over a store a pull aligned: {kept}, beside a capture: {beside}"
        ));
        instance_outcome(usize::from(!wrote));
        for (index, reached) in [
            (5, roots > 1),
            (6, nested),
            (7, since.is_some()),
            (8, kept),
            (10, !sent.values.is_empty()),
            (12, beside),
            (13, wrote_script),
            (14, alone),
            (15, !sent.scripts.is_empty()),
        ] {
            if wrote && reached {
                instance_outcome(index);
            }
        }
    }
    let identified = (with_unique_ids(&aligned)?, with_unique_ids(&whole)?);
    let sent = Sent {
        stores: stores_pushed(&sent.stores, (&held.project, &base))?,
        ..sent
    };
    for for_files in [true, false] {
        let studio = (&studio.changes[..], &studio.tree);
        let mut told = Vec::new();
        let taken = taken_in_parts((&identified.0, &sent), &moved, |touched| {
            let taken = structure_pull(
                (&identified.0, &sent),
                (touched, &stores),
                (studio, &identified.1),
                since.as_ref(),
                for_files,
            );
            Ok(taken.map(|(taken, reached)| {
                told = reached;
                taken
            }))
            .inspect(|taken| {
                if let Err(refused) = taken {
                    log.push(format!(
                        "  pull of what came, left or moved not taken: {}",
                        refused.reason
                    ));
                    if refused.reason.contains("Studio moved outside") {
                        structure_outcome(5);
                    }
                }
            })
        });
        let taken = taken.map_err(|error| format!("{error:#}"))?;
        let (wrote, beside) = (!taken.stores.is_empty(), !taken.whole.is_empty());
        if beside && premise == ScopedPremise::False {
            continue;
        }
        let project = in_parts(taken, &identified.0, &identified.1);
        let difference = Tree::read(&project)?.difference(&Tree::read(&whole)?);
        if difference.is_some() {
            return Err(format!(
                "a pull of what came, left or moved, for the files: {for_files}, wrote other files than a whole pull: {difference:?}"
            ));
        }
        if wrote {
            log.push(format!(
                "  pull of what came, left or moved, for the files: {for_files}, reached {told:?}, beside a capture: {beside}"
            ));
            told.into_iter().for_each(structure_outcome);
            if beside {
                structure_outcome(7);
            }
        }
        let projects = [&before, &held.project, &identified.1];
        let told = |service: &&String| matches!(moved.touched.get(*service), Some(Some(_)));
        for target in mappable(&projects, stores.keys().filter(told)) {
            let reached = mapped_pull(
                projects,
                (&moved, &stores),
                studio,
                (since.as_ref(), for_files, premise),
                &target,
            )?;
            log.push(format!(
                "  the same with {target:?} mapped, for the files: {for_files}, reached {reached:?}"
            ));
            reached.into_iter().for_each(structure_outcome);
        }
    }
    if premise == ScopedPremise::False {
        scoped_outcome(2);
        return Ok(scoped_whole_pull(rng, (studio, files), (counter, log)));
    }
    let mut published = current.clone();
    rescope(&mut published, captured.clone(), &paths);
    if published != whole {
        let difference = Tree::read(&published)?.difference(&Tree::read(&whole)?);
        return Err(format!(
            "a pull scoped to {scope:?} wrote other files than a whole pull: {difference:?}"
        ));
    }
    *files = Tree::read(&published)?;
    if rng.below(5) == 0 {
        let (what, _) = scoped_edit(files, (&mut Vec::new(), 0), rng, counter);
        log.push(format!("  then a file edit: {what}"));
    }
    let written = under_scope(&files.snapshot(None));
    match scoped_baseline(
        held.project.clone(),
        publish_settled(&written, &settled_of(&captured)).then_some(written),
        &paths,
        premise,
    ) {
        Ok(project) => {
            if project != at_proof {
                let difference = Tree::read(&project)?.difference(&Tree::read(&at_proof)?);
                return Err(format!(
                    "a scoped pull kept a baseline other than Studio at its proof: {difference:?}"
                ));
            }
            scoped_outcome(0);
            *from_scope = true;
            Ok(Some(Held {
                project,
                version: proof,
            }))
        }
        Err(reason) => {
            log.push(format!("  no baseline: {reason}"));
            scoped_outcome(1);
            Ok(None)
        }
    }
}

/// The stores a pull of the instances Studio named in `touched` leaves, by the
/// code a pull runs, or why it falls back; `told` how many it captured,
/// whether one touched instance stood under another, and whether one was read
/// by itself. Studio is as `whole` holds
/// it at the capture, and `since` says where it moved since the proof.
fn instance_pull(
    (held, sent): (&ProjectSnapshot, &Sent),
    (touched, stores): (&TouchedServices, &BTreeMap<String, PathBuf>),
    whole: &ProjectSnapshot,
    since: Option<&ProofScope>,
    told: &mut (usize, bool, bool),
) -> Result<TouchedStores, Refused> {
    let mut plans = BTreeMap::new();
    let mut nested = false;
    for (service, entries) in touched {
        let entries = entries.as_deref().unwrap_or_default();
        if (entries.iter()).any(|entry| entry.kind != "values" || entry.fields.is_none())
            || sent.stores.contains_key(&stores[service])
        {
            let reason = "not every touched instance is values Studio named";
            return Err(Refused::of(service, reason));
        }
        let Some(SnapshotEntry::File(bytes)) = held.entries.get(&stores[service]) else {
            return Err(Refused::of(service, "the baseline holds no store of it"));
        };
        let plan = StoreInstancePull::plan(std::slice::from_ref(service), bytes, entries)
            .map_err(|reason| Refused::of(service, reason))?;
        nested |= plan.roots.len() < entries.len();
        plans.insert(service.clone(), plan);
    }
    let mut taken = TouchedStores::none(BTreeSet::new());
    if let Some(since) = since {
        let pulls = plans.values().collect::<Vec<_>>();
        if instance_premise(since, &pulls) == ScopedPremise::False {
            return Err("Studio moved outside the captured instances".into());
        }
        taken.premise = ScopedPremise::Inside;
        if let ProofScope::Services { touched, .. } = since {
            for (service, plan) in &mut plans {
                if let Some(Some(entries)) = touched.get(service) {
                    plan.name_since(entries)?;
                }
            }
        }
    }
    let studio = Tree::read(whole)?;
    let text = |script: &EditorInstancePath| {
        (studio.nodes.iter())
            .find(|(id, _)| studio.name_path(id) == script.path_segments)
            .and_then(|(_, node)| node.source.clone())
    };
    let (none, mut read) = (UnlikeValues::new(), BTreeSet::new());
    for (service, plan) in &mut plans {
        let store = stores[service].as_path();
        let captured = captured_from(whole, store, &plan.roots)?;
        let texts = plan.scripts().map(|(_, script)| text(&script)).collect();
        let values = sent.values.get(store).unwrap_or(&none);
        let files = plan
            .files((held, store), (&captured, texts), (values, &mut read))
            .map_err(|reason| Refused::of(service, reason))?;
        taken.stores.extend(files);
    }
    for service in touched.keys() {
        (sent.scripts_told(service, &read, held)).map_err(|reason| Refused::of(service, reason))?;
    }
    let mut roots = plans.values().flat_map(|plan| &plan.roots);
    let count = roots.clone().count();
    *told = (count, nested, roots.any(|root| root.alone));
    Ok(taken)
}

/// Each store of `project` with the UniqueId Studio gives each instance.
fn with_unique_ids(project: &ProjectSnapshot) -> Result<ProjectSnapshot, String> {
    let mut project = project.clone();
    for (path, entry) in &mut project.entries {
        let store = (path.file_name().and_then(|name| name.to_str()))
            .is_some_and(is_service_settings_file_name);
        let SnapshotEntry::File(bytes) = entry else {
            continue;
        };
        if store {
            let mut document =
                decode_settings_bytecode(bytes).map_err(|error| format!("{error:#}"))?;
            for instance in &mut document.instances {
                let id = unique_id_of(&debug_id(&instance.settings_id));
                let id = json!({"_type": "UniqueId", "value": id});
                instance.properties.insert("UniqueId".into(), id);
            }
            *bytes = encode_settings_bytecode(&document).unwrap().into();
        }
    }
    Ok(project)
}

/// The stores `pushed` of `files` as pushes leave them, whose new instances
/// have no UniqueId yet; `base` is what the last pull left.
fn stores_pushed(
    pushed: &BTreeMap<PathBuf, FileBytes>,
    (files, base): (&ProjectSnapshot, &ProjectSnapshot),
) -> Result<BTreeMap<PathBuf, FileBytes>, String> {
    let files = with_unique_ids(files)?;
    (pushed.keys())
        .map(|path| {
            let Some(SnapshotEntry::File(bytes)) = files.entries.get(path) else {
                return Err("a pushed store is gone".into());
            };
            let made = made_in(bytes, &base.entries[path])?;
            let mut now = decode_settings_bytecode(bytes).map_err(|error| format!("{error:#}"))?;
            for instance in &mut now.instances {
                if made.contains(&instance.settings_id) {
                    instance.properties.remove("UniqueId");
                }
            }
            let now = encode_settings_bytecode(&now).unwrap();
            Ok((path.clone(), now.into()))
        })
        .collect()
}

/// The ids of the store `now` that `before` lacks.
fn made_in(now: &[u8], before: &SnapshotEntry) -> Result<BTreeSet<String>, String> {
    let SnapshotEntry::File(before) = before else {
        return Err("a pushed store is gone".into());
    };
    let ids = |bytes| {
        let document = decode_settings_bytecode(bytes).map_err(|error| format!("{error:#}"))?;
        let ids = document.instances.into_iter().map(|row| row.settings_id);
        Ok::<_, String>(ids.collect::<BTreeSet<_>>())
    };
    Ok(&ids(now)? - &ids(before)?)
}

fn unique_id_of(debug_id: &str) -> String {
    let number = crate::studio::native::identities::debug_number(debug_id).unwrap();
    format!("{:032x}", number + 1)
}

/// The stores a pull of what came to, left or moved as `touched` says leaves
/// over `held`, by the code a pull runs, and what it reached; or why it falls
/// back.
/// Studio is as `whole` holds it at the capture, both with the UniqueIds, its
/// captures told that of every instance the model ever held, and `since` says
/// where it moved since the proof.
#[allow(clippy::type_complexity)]
fn structure_pull(
    (held, sent): (&ProjectSnapshot, &Sent),
    (touched, stores): (&TouchedServices, &BTreeMap<String, PathBuf>),
    ((changes, tree), whole): ((&[(Tree, Laid)], &Tree), &ProjectSnapshot),
    since: Option<&ProofScope>,
    for_files: bool,
) -> Result<(TouchedStores, Vec<usize>), Refused> {
    let known = |_: &str, numbers: &[u64]| {
        let of = |number: &u64| {
            (changes.iter().map(|(tree, _)| tree).chain([tree]))
                .flat_map(|tree| tree.nodes.keys())
                .map(|id| debug_id(id))
                .find(|id| crate::studio::native::identities::debug_number(id) == Some(*number))
                .map(|id| unique_id_of(&id))
        };
        numbers.iter().map(of).collect::<Vec<_>>()
    };
    let of_stores = stores_touched((held, sent), touched, &known)?;
    let mut plans = plans_of(&of_stores, &known)?;
    let moved = plans.iter_mut().map(|(_, plan)| plan);
    if since.is_some_and(|since| !StructurePull::all_hold(moved, since)) {
        return Err("Studio moved outside the captured instances".into());
    }
    let mut taken = TouchedStores::none(BTreeSet::new());
    if since.is_some() {
        taken.premise = ScopedPremise::Inside;
    }
    let unread = |error: anyhow::Error| format!("{error:#}");
    let (mut read, mut captured, mut copies) = (Vec::new(), HashMap::new(), Vec::new());
    for ((_, store, bytes, _), (_, plan)) in of_stores.iter().zip(&plans) {
        let pushed = sent.stores.get(*store);
        let pushed = pushed
            .map(|files| PushedStore::of(bytes, files))
            .transpose();
        read.push((plan.references().map_err(unread)?, pushed.map_err(unread)?));
        copies.extend(copies_from(whole, &stores[plan.service], &plan.alone)?);
    }
    for service in touched.keys() {
        let of_service = plans.iter().filter(|(_, plan)| plan.service == service);
        let roots = of_service.clone().flat_map(|(_, plan)| &plan.roots);
        let mut rows = captured_rows(whole, &stores[service], &roots.collect::<Vec<_>>())?;
        // A capture names what a push made otherwise than the files.
        let mut made = BTreeSet::new();
        for (store, _) in of_service {
            if let Some(files) = sent.stores.get(*store) {
                made.append(&mut made_in(files, &held.entries[*store])?);
            }
        }
        for (.., row) in &mut rows.rows {
            if made.contains(&row.settings_id) {
                row.settings_id.insert_str(0, "captured:");
            }
        }
        captured.insert(service.clone(), rows);
    }
    let of_files = (held, sent, for_files);
    let (files, referring) =
        settled((&mut plans, (captured, copies), read), of_files, &known).map_err(unread)??;
    taken.whole = referring;
    let mut reached = BTreeSet::new();
    if files.iter().any(|file| is_source_path(&file.path)) {
        reached.insert(10);
    }
    if (files.iter()).any(|file| file.now.is_none() || !held.entries.contains_key(&file.path)) {
        reached.insert(17);
    }
    let mut written = BTreeMap::<_, usize>::new();
    for (store, plan) in &plans {
        let Some(file) = files.iter().find(|file| file.path == *store) else {
            continue;
        };
        *written.entry(plan.service).or_default() += 1;
        let entries = touched[plan.service].iter().flatten();
        for entry in entries.filter(|entry| !entry.debug_ids.is_empty() || entry.kind == "left") {
            match entry.kind.as_str() {
                "came" => reached.insert(2),
                "left" if entry.debug_ids.is_empty() => reached.insert(4),
                _ => reached.insert(3),
            };
        }
        reached.insert(0);
        if !plan.alone.is_empty() {
            reached.insert(11);
        }
        let is_mapped = stores[plan.service] != *store;
        if is_mapped {
            reached.insert(13);
        }
        if sent.values.contains_key(*store) {
            reached.insert(if stores_of(held, plan.service) > 1 {
                16
            } else {
                6
            });
        }
        if sent.scripts.contains_key(plan.service) {
            reached.insert(12);
        }
        if let Some(files) = sent.stores.get(*store) {
            reached.insert(if Some(files) == file.now.as_ref() {
                9
            } else {
                8
            });
            if is_mapped {
                reached.insert(15);
            }
        }
    }
    if plans.len() > 1 && written.len() > 1 {
        reached.insert(1);
    }
    if written.values().any(|stores| *stores > 1) {
        reached.insert(14);
    }
    taken.stores = files;
    Ok((taken, reached.into_iter().collect()))
}

fn stores_of(project: &ProjectSnapshot, service: &str) -> usize {
    let stores = project
        .entries
        .keys()
        .filter_map(|path| service_of_store(path));
    stores.filter(|of| of == service).count()
}

/// `project` with the folder at `target` in a store of its own at `mapped`,
/// beside the one of its service at `store`.
fn with_mapped(
    project: &ProjectSnapshot,
    (target, mapped): (&[String], &Path),
    store: &Path,
) -> Result<ProjectSnapshot, String> {
    let unread = |error: anyhow::Error| format!("{error:#}");
    let document = settings_document(project.entries.get(store)).map_err(unread)?;
    let parts = crate::project::config::parts_of_mapped(document, target).map_err(unread)?;
    let mut project = project.clone();
    for (path, part) in [store, mapped].into_iter().zip(&parts) {
        let bytes = encode_settings_bytecode(part).unwrap();
        (project.entries).insert(path.to_path_buf(), SnapshotEntry::file(bytes));
    }
    Ok(project)
}

/// The folders right below one of `services` that a project may map: each
/// stands alone by its name in all of `projects` and holds no script, whose
/// file would stand elsewhere.
fn mappable<'s>(
    projects: &[&ProjectSnapshot],
    services: impl Iterator<Item = &'s String>,
) -> Vec<Vec<String>> {
    let trees = (projects.iter()).map(|project| Tree::read(project).ok());
    let Some(trees) = trees.collect::<Option<Vec<_>>>() else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for service in services {
        let roots = |tree: &Tree| {
            let root =
                |(_, node): &(&String, &Node)| node.parent.is_none() && node.name == *service;
            tree.nodes.iter().find(root).map(|(id, _)| id.clone())
        };
        let Some(root) = roots(&trees[0]) else {
            continue;
        };
        for id in trees[0].children(&root) {
            let stands = |tree: &Tree| {
                let node = tree.nodes.get(&id)?;
                let beside = tree.children(&root);
                let named = beside
                    .iter()
                    .filter(|beside| tree.nodes[*beside].name == node.name);
                (node.class == "Folder"
                    && node.parent.as_ref() == Some(&root)
                    && named.count() == 1
                    && (tree.subtree(&id).iter()).all(|id| tree.nodes[id].source.is_none()))
                .then(|| node.name.clone())
            };
            let names = trees.iter().map(stands).collect::<Option<BTreeSet<_>>>();
            if let Some([name]) = names.map(Vec::from_iter).as_deref() {
                found.push(vec![service.clone(), name.clone()]);
            }
        }
    }
    found
}

/// `structure_pull` where the project maps the folder at `target`, from the
/// files `before` the pushes since the last pull and the `files` now to what a
/// `whole` pull writes: what it reached.
fn mapped_pull(
    [before, files, whole]: [&ProjectSnapshot; 3],
    (moved, stores): (&StudioMoved, &BTreeMap<String, PathBuf>),
    studio: (&[(Tree, Laid)], &Tree),
    (since, for_files, premise): (Option<&ProofScope>, bool, ScopedPremise),
    target: &[String],
) -> Result<Vec<usize>, String> {
    let unread = |error: anyhow::Error| format!("{error:#}");
    let store = &stores[&target[0]];
    let mapped = PathBuf::from(format!("instances/{}.renium", target.join("/")));
    let split = |project| with_mapped(project, (target, &mapped), store);
    let (before, mut held, captured) = (split(before)?, split(files)?, split(whole)?);
    let then = (before.unlike(&held))
        .map(|path| (path.clone(), before.entries.get(path).cloned()))
        .collect::<HeldEntries>();
    let service_of = |path: &Path| {
        (SCOPED_SERVICES.iter())
            .find(|service| path.starts_with(Path::new("src").join(service)))
            .map(|service| service.to_string())
    };
    let mut as_left = HeldEntries::new();
    let sent = Sent::since(&then, &held, &mut as_left, service_of).map_err(unread)?;
    let files = held.clone();
    held.exchange(&mut as_left);
    let sent = Sent {
        stores: stores_pushed(&sent.stores, (&files, &held))?,
        ..sent
    };
    let held = with_unique_ids(&held)?;
    let places = [&target[..1], target].map(|target| config::ToldPlace {
        target: target.to_vec(),
        with_values: target.len() == 1,
        with_below: false,
        ignores_unknown: false,
    });
    let mut moved = moved.clone();
    let of_service = moved.touched.get_mut(&target[0]).unwrap();
    *of_service = (of_service.take())
        .filter(|entries| entries.iter().all(|entry| in_a_store(entry, &places)));
    for service in sent.files.iter().filter_map(|path| service_of(path)) {
        moved.touched.insert(service, None);
    }
    let moved = moved.referred_in(&held).map_err(unread)?;
    let mut reached = Vec::new();
    let taken = taken_in_parts((&held, &sent), &moved, |touched| {
        let whole = (studio, whole);
        let taken = structure_pull((&held, &sent), (touched, stores), whole, since, for_files);
        Ok(taken.map(|(taken, now)| {
            reached = now;
            taken
        }))
    });
    let taken = taken.map_err(unread)?;
    if !taken.whole.is_empty() && premise == ScopedPremise::False {
        return Ok(Vec::new());
    }
    let wrote = !taken.stores.is_empty();
    let mut project = held;
    for store in taken.stores {
        match store.now {
            Some(now) => _ = project.entries.insert(store.path, SnapshotEntry::File(now)),
            None => _ = project.entries.remove(&store.path),
        }
    }
    let is_whole = |path: &Path| {
        let service = service_of_store(path).or_else(|| service_of(path));
        service.is_some_and(|service| taken.whole.contains(&service))
    };
    (project.entries).retain(|path, _| !is_whole(path));
    let in_whole = captured.entries.iter().filter(|(path, _)| is_whole(path));
    let in_whole = in_whole.map(|(path, entry)| (path.clone(), entry.clone()));
    project.entries.extend(in_whole.collect::<Vec<_>>());
    let difference = Tree::read(&project)?.difference(&Tree::read(&captured)?);
    if difference.is_some() {
        return Err(format!(
            "a pull with {target:?} mapped, for the files: {for_files}, wrote other files than a whole pull: {difference:?}"
        ));
    }
    Ok(if wrote { reached } else { Vec::new() })
}

/// What the plugin exports of `roots` where Studio is as `whole` holds it.
fn captured_rows(
    whole: &ProjectSnapshot,
    store: &Path,
    roots: &[&StructureRoot<'_>],
) -> Result<CapturedRows, String> {
    let Some(SnapshotEntry::File(bytes)) = whole.entries.get(store) else {
        return Err("a touched instance is gone".into());
    };
    let document = decode_settings_bytecode(bytes).map_err(|error| format!("{error:#}"))?;
    let held = &document.instances;
    let number = |row: usize| {
        crate::studio::native::identities::debug_number(&debug_id(&held[row].settings_id)).unwrap()
    };
    let mut taken = Vec::new();
    for root in roots {
        let top = (0..held.len())
            .find(|row| debug_id(&held[*row].settings_id) == root.debug_id)
            .ok_or("a touched instance is gone")?;
        let mut pending = vec![(top, None)];
        while let Some((row, parent)) = pending.pop() {
            let at = taken.len();
            taken.push((row, parent));
            let below = (0..held.len()).filter(|child| held[*child].parent_index == Some(row));
            pending.extend(below.rev().map(|child| (child, Some(at))));
        }
    }
    let mut places = vec![None; held.len()];
    places[0] = Some(0);
    for (at, (row, _)) in taken.iter().enumerate() {
        places[*row] = Some(at + 1);
    }
    let mut others = BTreeSet::new();
    for (row, _) in &taken {
        for value in held[*row].properties.values() {
            for_each_reference(value, &mut |reference| {
                let at = reference.get("instanceIndex").and_then(Value::as_u64);
                others.extend(at.map(|at| at as usize - 1));
            });
        }
    }
    others.retain(|row| places[*row].is_none());
    for (at, row) in others.iter().enumerate() {
        places[*row] = Some(taken.len() + 1 + at);
    }
    let studio = Tree::read(whole)?;
    let texts = (taken.iter().enumerate())
        .filter_map(|(at, (row, _))| {
            let node = &studio.nodes[&held[*row].settings_id];
            Some((at, node.source.clone()?))
        })
        .collect();
    let rows = (taken.iter())
        .map(|(row, parent)| {
            let mut instance = held[*row].clone();
            for value in instance.properties.values_mut() {
                crate::settings::instance::remap_ref_indices_in_value(value, &places);
            }
            (number(*row), *parent, instance)
        })
        .collect();
    Ok(CapturedRows {
        rows,
        outside: others.into_iter().map(number).collect(),
        texts,
        alone: Vec::new(),
    })
}

/// What copies hold of the instances `alone` where Studio is as `whole` holds
/// it.
fn copies_from(
    whole: &ProjectSnapshot,
    store: &Path,
    alone: &[(&TouchedInstance, usize)],
) -> Result<Vec<CapturedInstance>, String> {
    if alone.is_empty() {
        return Ok(Vec::new());
    }
    let roots = (alone.iter())
        .map(|(entry, _)| InstanceRoot {
            segments: entry.path_segments.clone(),
            ordinals: Vec::new(),
            debug_id: entry.fields.as_ref().unwrap().debug_id.clone(),
            alone: true,
            touched: 0,
        })
        .collect::<Vec<_>>();
    let copies = captured_from(whole, store, &roots)?;
    Ok(copies.into_iter().flatten().collect())
}

/// The held files as a pull that aligned the stores of `scope` may leave
/// them: some values in the typed form an older store kept, which a pull
/// counts as the value itself; and whether any is.
fn aligned_stores(
    project: &ProjectSnapshot,
    (scope, stores): (&BTreeSet<String>, &BTreeMap<String, PathBuf>),
    rng: &mut Rng,
) -> (ProjectSnapshot, bool) {
    let mut project = project.clone();
    let mut kept = false;
    for service in scope {
        let Some(SnapshotEntry::File(bytes)) = project.entries.get(&stores[service]) else {
            continue;
        };
        let Ok(mut document) = decode_settings_bytecode(bytes) else {
            continue;
        };
        for instance in &mut document.instances {
            let text = instance.properties.get("Value").and_then(Value::as_str);
            if let Some(text) = text.map(str::to_string)
                && rng.below(3) == 0
            {
                let typed = json!({"_type": "Content", "value": text});
                instance.properties.insert("Value".into(), typed);
                kept = true;
            }
        }
        let bytes = encode_settings_bytecode(&document).unwrap();
        (project.entries).insert(stores[service].clone(), SnapshotEntry::file(bytes));
    }
    (project, kept)
}

/// Whether a whole pull of Studio as `whole` leaves each store of `project`
/// as it is.
fn stores_a_pull_leaves(
    project: &ProjectSnapshot,
    whole: &ProjectSnapshot,
) -> Result<bool, String> {
    use crate::settings::equivalence::{
        SettingsAlignment, align_pulled_settings_bytes_to_reference,
    };
    for (path, entry) in &project.entries {
        let (SnapshotEntry::File(stored), Some(SnapshotEntry::File(captured))) =
            (entry, whole.entries.get(path))
        else {
            continue;
        };
        let store = (path.file_name().and_then(|name| name.to_str()))
            .is_some_and(is_service_settings_file_name);
        if stored == captured || !store {
            continue;
        }
        match align_pulled_settings_bytes_to_reference(stored, captured) {
            Ok(SettingsAlignment::Equivalent) => {}
            Ok(SettingsAlignment::Changed(_)) => return Ok(false),
            Err(error) => return Err(format!("{error:#}")),
        }
    }
    Ok(true)
}

/// What a native capture of `roots` holds where Studio is as `whole` holds
/// it: each root, found by its debug id where its names lead, with the
/// instances under it breadth first, without the references a native
/// capture leaves out, and the plugin reading every ObjectValue's.
fn captured_from(
    whole: &ProjectSnapshot,
    store: &Path,
    roots: &[InstanceRoot],
) -> Result<Vec<Vec<CapturedInstance>>, String> {
    let Some(SnapshotEntry::File(bytes)) = whole.entries.get(store) else {
        return Err("a touched instance is gone".into());
    };
    let document = decode_settings_bytecode(bytes).map_err(|error| format!("{error:#}"))?;
    let database = rbx_reflection_database::get().map_err(|error| format!("{error:#}"))?;
    let schemas = crate::roblox::schema::PropertySchemaMap::from([(
        "ObjectValue".to_string(),
        vec![crate::roblox::schema::PropertySchemaEntry {
            name: "Value".into(),
            type_id: crate::roblox::schema::TYPE_ID_REF,
            enum_type: None,
        }],
    )]);
    let rows = &document.instances;
    let conversions = class_conversions(
        database,
        &schemas,
        rows.iter().map(|row| row.class_name.as_str()),
    );
    let names = |mut row: usize| {
        let mut names = vec![rows[row].name.clone()];
        while let Some(parent) = rows[row].parent_index {
            names.insert(0, rows[parent].name.clone());
            row = parent;
        }
        names
    };
    let mut captured = Vec::new();
    for root in roots {
        let top = (0..rows.len())
            .find(|row| {
                debug_id(&rows[*row].settings_id) == root.debug_id && names(*row) == root.segments
            })
            .ok_or("a touched instance is gone or stands elsewhere")?;
        let mut order = vec![(top, None)];
        let mut at = 0;
        while let Some(&(row, _)) = order.get(at).filter(|_| !root.alone) {
            let children = (0..rows.len()).filter(|child| rows[*child].parent_index == Some(row));
            order.extend(children.map(|child| (child, Some(at))));
            at += 1;
        }
        let mut instances = (order.into_iter())
            .map(|(row, parent)| {
                let row = &rows[row];
                let mut properties = row.properties.clone();
                properties.retain(|_, value| {
                    !crate::settings::equivalence::reconciliation_value_contains_reference(value)
                });
                CapturedInstance {
                    name: row.name.clone(),
                    class_name: row.class_name.clone(),
                    parent,
                    values: CapturedValues {
                        properties,
                        attributes: row.attributes.clone(),
                        overlaid: conversions[&row.class_name].overlaid.clone(),
                    },
                }
            })
            .collect::<Vec<_>>();
        if root.alone {
            instances[0].is_copy_of(&rows[top].name);
        }
        captured.push(instances);
    }
    Ok(captured)
}

fn run_scoped_pull_seed(seed: u64, log: &mut Vec<String>) -> Result<(), String> {
    let mut rng = Rng(seed);
    let mut counter = 0;
    let mut tree = first_tree(&mut rng, &mut counter);
    add_second_service(&mut tree, &mut rng, &mut counter);
    add_workspace(&mut tree, &mut rng, &mut counter);
    let mut studio = ScopedStudio {
        tree,
        changes: Vec::new(),
        removed: Vec::new(),
        proof: counter,
    };
    let mut files = studio.tree.clone();
    let mut held = Some(Held {
        project: files.snapshot(None),
        version: 0,
    });
    let mut from_scope = false;
    for step in 0..40 {
        match rng.below(8) {
            0 => {
                let (what, _) =
                    scoped_edit(&mut files, (&mut Vec::new(), 0), &mut rng, &mut counter);
                log.push(format!("file edit: {what}"));
            }
            1..=3 => {
                for _ in 0..1 + rng.below(2) {
                    studio.edit(&mut rng, &mut counter, log);
                }
            }
            4 => {
                log.push("full push".into());
                let was = std::mem::replace(&mut studio.tree, files.clone());
                studio.changes.push((was, None));
                from_scope = false;
                held = Some(Held {
                    project: files.snapshot(None),
                    version: studio.take_proof(counter),
                });
            }
            _ => {
                held = scoped_pull_step(
                    &mut rng,
                    (&mut studio, &mut files),
                    held,
                    (&mut counter, &mut from_scope, log),
                )?;
            }
        }
        if let Some(held) = held
            .as_ref()
            .filter(|held| held.version == studio.version())
            && held.project != studio.tree.snapshot(None)
        {
            let difference = Tree::read(&held.project)?.difference(&studio.tree);
            return Err(format!(
                "step {step}: the held baseline is not what Studio holds: {difference:?}"
            ));
        }
    }
    Ok(())
}

/// Every baseline a pull or a push keeps is what Studio holds, and an answer
/// from one is the answer of a capture: random file and Studio edits, pulls
/// (some with a file or Studio edit while they write) and full pushes.
/// A pull scoped to the services Studio moved in writes what a whole pull
/// writes, with edits in three services: values, attributes, tags, sources,
/// renames, removals and their undo, moves between services, references
/// across them and Terrain, some made before or after the pull's capture.
/// So does a pull of the instances that came, left or moved, where it writes.
/// So does a pull of the instances Studio named values of, where it writes:
/// some changes are laid to the instance's parent, as Studio missing one.
#[test]
fn seeded_baselines_answer_as_captures_do() {
    run_seeds(80, run_baseline_seed);
    run_seeds_and(160, &[374, 566, 639, 1_510_026_021], run_scoped_pull_seed);
    if std::env::var_os("RENIUM_SIM_SEED").is_some() {
        return;
    }
    for (index, what) in ["pull dropped", "pull kept"].iter().enumerate() {
        assert!(
            BASELINE_OUTCOMES[index].load(std::sync::atomic::Ordering::Relaxed) > 0,
            "no seed reached: {what}"
        );
    }
    for (count, what) in (SCOPED_COUNTS.iter().zip(SCOPED_OUTCOMES))
        .chain(INSTANCE_COUNTS.iter().zip(INSTANCE_OUTCOMES))
        .chain(STRUCTURE_COUNTS.iter().zip(STRUCTURE_OUTCOMES))
    {
        assert!(
            count.load(std::sync::atomic::Ordering::Relaxed) > 0,
            "no seed reached: {what}"
        );
    }
}

const LIVE_START_OUTCOMES: [&str; 5] = [
    "started from the baseline",
    "captured the services Studio moved in",
    "captured a store referring into a moved service",
    "captured every service: Studio could not say where it moved",
    "captured every service: the files changed since the pull",
];

static LIVE_START_COUNTS: [std::sync::atomic::AtomicUsize; 5] =
    [const { std::sync::atomic::AtomicUsize::new(0) }; 5];

/// A Live Sync start of the scoped model under the baseline a pull keeps,
/// decided by the code a start runs. Where it starts from the baseline,
/// Studio and the files are that baseline; where it captures the services
/// Studio moved in, its Studio side is byte for byte a whole capture's.
fn live_start_step(
    studio: &ScopedStudio,
    files: &Tree,
    held: Option<&Held>,
    log: &mut Vec<String>,
) -> Result<(), String> {
    let outcome = |index: usize| {
        LIVE_START_COUNTS[index].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    };
    let whole = studio.tree.snapshot(None);
    let Some(held) = held.filter(|held| held.project == files.snapshot(None)) else {
        log.push("live start captures every service".into());
        outcome(4);
        return Ok(());
    };
    if held.version == studio.version() {
        log.push("live start from the baseline".into());
        if let Some(difference) = files.difference(&studio.tree) {
            return Err(format!(
                "a live start from the baseline compared other Studio than a capture: {difference}"
            ));
        }
        outcome(0);
        return Ok(());
    }
    let scope = ProofScope::parse(&studio.answer_since(held.version));
    let moved = moved_services(StudioMoved::of(scope), &held.project);
    let moved = match moved.map_err(|error| format!("{error:#}"))? {
        Ok(moved) => moved,
        Err(reason) => {
            log.push(format!("live start captures every service: {reason}"));
            outcome(3);
            return Ok(());
        }
    };
    let services = moved.captured();
    log.push(format!("live start captures {services:?}"));
    let scopes = services
        .iter()
        .flat_map(|service| {
            let directory = Path::new("src").join(service);
            [service_settings_path(&directory), directory]
        })
        .collect::<Vec<_>>();
    let scope_set = ScopeSet::new(&scopes);
    let mut side = held.project.clone();
    side.entries.retain(|path, _| !scope_set.contains(path));
    side.entries.extend(
        whole
            .entries
            .iter()
            .filter(|(path, _)| scope_set.contains(path))
            .map(|(path, entry)| (path.clone(), entry.clone())),
    );
    if side != whole {
        let difference = Tree::read(&side)?.difference(&studio.tree);
        return Err(format!(
            "a live start capturing {services:?} compared other Studio than a capture: {difference:?}"
        ));
    }
    outcome(if services == moved.services { 1 } else { 2 });
    Ok(())
}

fn run_live_start_seed(seed: u64, log: &mut Vec<String>) -> Result<(), String> {
    let mut rng = Rng(seed);
    let mut counter = 0;
    let mut tree = first_tree(&mut rng, &mut counter);
    add_second_service(&mut tree, &mut rng, &mut counter);
    add_workspace(&mut tree, &mut rng, &mut counter);
    let mut studio = ScopedStudio {
        tree,
        changes: Vec::new(),
        removed: Vec::new(),
        proof: counter,
    };
    let mut files = studio.tree.clone();
    let mut held = Some(Held {
        project: files.snapshot(None),
        version: 0,
    });
    let mut from_scope = false;
    for _ in 0..40 {
        match rng.below(9) {
            0 => {
                let (what, _) =
                    scoped_edit(&mut files, (&mut Vec::new(), 0), &mut rng, &mut counter);
                log.push(format!("file edit: {what}"));
            }
            1..=3 => {
                for _ in 0..1 + rng.below(3) {
                    studio.edit(&mut rng, &mut counter, log);
                }
            }
            4 => {
                // A push keeps a baseline of what it sent, which a start
                // does not begin from.
                log.push("full push".into());
                let was = std::mem::replace(&mut studio.tree, files.clone());
                studio.changes.push((was, None));
                studio.take_proof(counter);
                held = None;
            }
            5 | 6 => {
                held = scoped_pull_step(
                    &mut rng,
                    (&mut studio, &mut files),
                    held,
                    (&mut counter, &mut from_scope, log),
                )?;
            }
            _ => live_start_step(&studio, &files, held.as_ref(), log)?,
        }
    }
    Ok(())
}

/// A Live Sync start under a pull's baseline compares what a start that
/// captures every service compares: random file and Studio edits, pushes,
/// whole and scoped pulls, and starts where Studio moved in some services
/// or where it cannot say.
#[test]
fn seeded_live_starts_compare_what_a_capture_compares() {
    run_seeds(160, run_live_start_seed);
    if std::env::var_os("RENIUM_SIM_SEED").is_some() {
        return;
    }
    for (count, what) in LIVE_START_COUNTS.iter().zip(LIVE_START_OUTCOMES) {
        assert!(
            count.load(std::sync::atomic::Ordering::Relaxed) > 0,
            "no seed reached: {what}"
        );
    }
}

/// A store outside a pull's scope that refers into a service the pull
/// captures is written from the capture's paths: a change there during the
/// pull is outside the scope, one in a service it does not refer to is not,
/// and one that leaves the paths it refers to in place moves none of them.
#[test]
fn a_change_a_store_outside_the_scope_refers_to_falsifies_the_premise() {
    let mut tree = Tree::default();
    for (id, service) in [
        ("root", "ReplicatedStorage"),
        ("root2", "ServerStorage"),
        ("root3", "Workspace"),
    ] {
        let mut node = new_node(service, String::new(), 0, None);
        node.name = service.to_string();
        node.parent = None;
        tree.nodes.insert(id.to_string(), node);
    }
    tree.nodes
        .insert("b1".into(), new_node("Folder", "root2".into(), 1, None));
    tree.nodes.insert(
        "w2".into(),
        new_node("ObjectValue", "root3".into(), 2, Some("b1".into())),
    );
    let scope = BTreeSet::from(["ReplicatedStorage", "ServerStorage"].map(String::from));
    let premise = |moved: &str| {
        let now = ProofScope::Services {
            services: BTreeSet::from([moved.to_string()]),
            touched: BTreeMap::new(),
            values_only: BTreeSet::new(),
        };
        scoped_premise(&now, &scope, &tree.snapshot(None)).unwrap()
    };
    assert_eq!(premise("ServerStorage"), ScopedPremise::False);
    assert_eq!(premise("ReplicatedStorage"), ScopedPremise::Inside);
    assert_eq!(premise("Workspace"), ScopedPremise::False);
    // Studio moved only values in a service another store refers into:
    // that store writes its references as before. So it does where the
    // children of the instance it names changed, or a session lock's marker
    // beside it: neither moves that instance's path. The instance's own
    // subtree, its parent's children and the whole service do.
    let scope = BTreeSet::from(["ServerStorage".to_string()]);
    let premise = |touched: Option<(&[&str], &str)>| {
        let touched = touched.map(|(below, kind)| {
            let mut path_segments = vec!["ServerStorage".to_string()];
            path_segments.extend(below.iter().map(|name| name.to_string()));
            vec![TouchedInstance {
                path_ordinals: vec![1; path_segments.len()],
                path_segments,
                kind: kind.into(),
                ..Default::default()
            }]
        });
        let now = ProofScope::Services {
            services: scope.clone(),
            touched: BTreeMap::from([("ServerStorage".to_string(), touched)]),
            values_only: BTreeSet::new(),
        };
        scoped_premise(&now, &scope, &tree.snapshot(None)).unwrap()
    };
    assert_eq!(premise(Some((&["N1"], "values"))), ScopedPremise::Inside);
    assert_eq!(premise(Some((&["N1"], "children"))), ScopedPremise::Inside);
    assert_eq!(
        premise(Some((&["__Renium_SessionLock"], "values"))),
        ScopedPremise::Inside
    );
    assert_eq!(premise(Some((&["N1"], "subtree"))), ScopedPremise::False);
    assert_eq!(premise(Some((&[], "children"))), ScopedPremise::False);
    assert_eq!(premise(None), ScopedPremise::False);
    let unnamed = BTreeMap::from([("ServerStorage".to_string(), Some(Vec::new()))]);
    assert_eq!(
        paths_moved_in(&scope, &unnamed),
        scope,
        "a service with no instance named moved as a whole"
    );
}

/// A push of chosen instances keeps a baseline only where it sends every
/// value that differs: it sends no PackageLink, not a camera, and a script's
/// RunContext names its file.
#[test]
fn a_baseline_goes_over_only_what_a_push_sends() {
    let store_of = |values: &[(&str, &str, Value)]| {
        let row = |id: &str, class: &str, parent| {
            SettingsBytecodeInstance::new(id.into(), id.into(), class.into(), parent)
        };
        let mut rows = vec![row("Workspace", "Workspace", None)];
        for (class, name, value) in values {
            if rows.last().unwrap().class_name != *class {
                rows.push(row(&format!("row{}", rows.len()), class, Some(0)));
            }
            let held = &mut rows.last_mut().unwrap().properties;
            held.insert(name.to_string(), value.clone());
        }
        encode_settings_bytecode(&SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: rows,
        })
        .unwrap()
    };
    let store = |class: &str, values: &[(&str, Value)]| {
        let values = values.iter().cloned();
        store_of(&(values.map(|(name, value)| (class, name, value))).collect::<Vec<_>>())
    };
    let sent = |was: Vec<u8>, now: Vec<u8>| {
        let left = left_alone_between(&store_sides([&was, &now]));
        left.unwrap().is_none()
    };
    for (class, name, was, now, is_sent) in [
        ("Part", "Transparency", json!(0.0), json!(0.5), true),
        ("Script", "Disabled", json!(false), json!(true), true),
        (
            "Script",
            "RunContext",
            json!("Legacy"),
            json!("Client"),
            false,
        ),
        ("Camera", "FieldOfView", json!(70.0), json!(40.0), false),
        (
            "PackageLink",
            "AutoUpdate",
            json!(false),
            json!(true),
            false,
        ),
    ] {
        let held = store(class, &[(name, was)]);
        assert_eq!(
            sent(held, store(class, &[(name, now.clone())])),
            is_sent,
            "{class}"
        );
        let made = sent(store("", &[]), store(class, &[(name, now.clone())]));
        assert_eq!(made, is_sent || class == "Script", "a new {class}");
        assert!(
            sent(store(class, &[(name, now.clone())]), store("", &[])),
            "no {class}"
        );
        let beside = |transparency: f64| {
            let rows = [
                ("Part", "Transparency", json!(transparency)),
                (class, name, now.clone()),
            ];
            store_of(&rows)
        };
        assert!(sent(beside(0.0), beside(0.5)), "beside a {class}");
    }
    let decal = |texture: &str, map: &str| {
        let [texture, map] = [texture, map].map(|id| json!(format!("rbxassetid://{id}")));
        store(
            "Decal",
            &[("TextureContent", texture), ("ColorMapContent", map)],
        )
    };
    assert!(sent(decal("1", "1"), decal("2", "2")));
    assert!(!sent(decal("1", "1"), decal("1", "2")));
    assert!(!sent(decal("1", "1"), decal("2", "1")));

    // Studio keeps the values of its own where the files change others.
    let path = PathBuf::from("instances/Workspace.renium");
    let side = |entry: &SnapshotEntry| ProjectSnapshot {
        entries: [(path.clone(), entry.clone())].into(),
    };
    let values = |side: &ProjectSnapshot| match &side.entries[&path] {
        SnapshotEntry::File(bytes) => {
            let store = decode_settings_bytecode(bytes).unwrap();
            store.instances[1].properties.clone()
        }
        _ => unreachable!(),
    };
    let changed = |was: &SnapshotEntry, now: &SnapshotEntry| match [was, now] {
        [SnapshotEntry::File(was), SnapshotEntry::File(now)] => {
            StoreSides::from([(path.clone(), store_sides([was, now]))])
        }
        _ => unreachable!(),
    };
    let versions = |class: &str, was: &[_], now: &[_]| {
        let own = [("CastShadow", json!(false))];
        [
            was.to_vec(),
            now.to_vec(),
            [was, &own].concat(),
            [now, &own].concat(),
        ]
        .map(|values| SnapshotEntry::file(store(class, &values)))
    };
    let [clear, half] = [0.0, 0.5].map(|value| [("Transparency", json!(value))]);
    let hull = json!({ "_type": "EnumItem", "name": "Hull" });
    let given = [clear[0].clone(), ("CollisionFidelity", hull)];
    for (class, was, now) in [
        ("Part", &clear[..], &half[..]),
        ("MeshPart", &clear, &given),
        ("MeshPart", &given, &clear),
    ] {
        let [was, now, held, both] = versions(class, was, now);
        let mut left = LeftAlone::of(&side(&was), &side(&held), [path.clone()].into());
        let files = (side(&now), changed(&was, &now));
        let mut studio = left.follow(&side(&held), files, Took::PUSH).unwrap();
        left.settle(&mut studio).unwrap();
        assert_eq!(values(&studio), values(&side(&both)));
        assert!(left.changed.contains(&path) && left.files[&path].as_ref() == Some(&now));
        let same = &studio.entries[&path];
        let files = (side(same), changed(&now, same));
        let mut studio = left.follow(&studio, files, Took::PUSH).unwrap();
        left.settle(&mut studio).unwrap();
        assert!(left.changed.is_empty() && left.files.is_empty());
    }

    // Edits stand in it together, and a value they gave back is the files'.
    let [was, now, _, both] = versions("Part", &clear, &half);
    let mut studio = side(&SnapshotEntry::file(store(
        "Part",
        &[("Transparency", json!(0.3))],
    )));
    let mut left = LeftAlone::of(&side(&was), &studio, [path.clone()].into());
    let edits = [[&was, &now], [&now, &both], [&both, &was]];
    for edits in [&edits[..2], &edits[2..]] {
        for [was, now] in edits {
            let files = (side(now), changed(was, now));
            studio = left.follow(&studio, files, Took::PUSH).unwrap();
        }
        let (mut left, mut studio) = (left.clone(), studio.clone());
        left.settle(&mut studio).unwrap();
        assert_eq!(values(&studio), values(&side(edits[edits.len() - 1][1])));
    }

    // What an edit makes or moves stands behind what the edits before it did.
    let folders = |rows: &[(&str, usize)], held: f64| {
        let row = |(id, parent): &(&str, usize)| {
            let mut row = settings_instance(*id, *id, "Part", Some(*parent));
            row.properties.insert("Transparency".into(), json!(held));
            row
        };
        let root = settings_instance("Workspace", "Workspace", "Workspace", None);
        let rows = std::iter::once(root).chain(rows.iter().map(row)).collect();
        SnapshotEntry::File(
            encode_settings_bytecode(&crate::tests::support::settings_document(rows))
                .unwrap()
                .into(),
        )
    };
    let stand = [
        &[("P", 0), ("Q", 0), ("X", 1), ("Y", 2)][..],
        &[("P", 0), ("Q", 0), ("X", 1), ("N", 1), ("Y", 2)],
        &[("P", 0), ("Q", 0), ("X", 1), ("N", 1), ("Y", 1)],
        &[("P", 0), ("Q", 0), ("M", 1), ("X", 1), ("N", 1), ("Y", 1)],
    ];
    for own in [0.0, 0.3] {
        let mut studio = side(&folders(stand[0], own));
        let of_its_own = [path.clone()].into_iter().filter(|_| own > 0.0);
        let mut left = LeftAlone::of(
            &side(&folders(stand[0], 0.0)),
            &studio,
            of_its_own.collect(),
        );
        for edit in stand.windows(2) {
            let [was, now] = [edit[0], edit[1]].map(|rows| folders(rows, 0.0));
            let files = (side(&now), changed(&was, &now));
            studio = left.follow(&studio, files, Took::PUSH).unwrap();
        }
        left.settle(&mut studio).unwrap();
        let store = settings_document(studio.entries.get(&path)).unwrap();
        let below = |row: &&SettingsBytecodeInstance| row.parent_index == Some(1);
        let below = store.instances.iter().filter(below);
        let below = below.map(|row| row.name.as_str()).collect::<Vec<_>>();
        assert_eq!(below, ["X", "N", "Y", "M"], "own changes: {own}");
        assert!(left.files[&path] == Some(folders(stand[3], 0.0)));
    }
}

/// A push of the edits beside changes that Studio has of its own looks at the
/// edits alone, unless one concerns what Studio changed.
#[test]
fn edits_stand_beside_studios_own_changes_of_something_else() {
    use crate::tests::support::settings_instance as row;
    type Edit = fn(&mut Vec<SettingsBytecodeInstance>);
    let store = |edits: &[Edit]| {
        let mut instances = vec![
            row("root", "Workspace", "Workspace", None),
            row("house", "House", "Folder", Some(0)),
            row("door", "Door", "Part", Some(1)),
        ];
        let root = json!({ "_type": "Ref", "settingsId": "root" });
        instances[1].properties = Map::from_iter([("Leads".into(), root)]);
        instances[2].properties = Map::from_iter([("Transparency".into(), json!(0.5))]);
        edits.iter().for_each(|edit| edit(&mut instances));
        let version = SETTINGS_BINARY_VERSION;
        encode_settings_bytecode(&SettingsBytecode { version, instances }).unwrap()
    };
    let clear: Edit = |rows| _ = rows[2].properties.insert("Transparency".into(), json!(1));
    let faded: Edit = |rows| _ = rows[2].properties.insert("Transparency".into(), json!(0.7));
    let bright: Edit = |rows| _ = rows[2].properties.insert("CastShadow".into(), json!(false));
    let icon: Edit = |rows| {
        let icon = json!({ "_type": "Content", "value": "" });
        if let Some(house) = rows.get_mut(1) {
            house.properties.insert("ExplorerIconContent".into(), icon);
        }
    };
    let leads: Edit = |rows| {
        let house = json!({ "_type": "Ref", "settingsId": "house" });
        rows[2].properties.insert("Leads".into(), house);
    };
    let no_door: Edit = |rows| rows.truncate(2);
    let no_house: Edit = |rows| rows.truncate(1);
    let lamp: Edit = |rows| rows.push(row("lamp", "Lamp", "Folder", Some(1)));
    let own_lamp: Edit = |rows| rows.push(row("own", "Lamp", "Folder", Some(1)));
    let own_tree: Edit = |rows| rows.push(row("tree", "Tree", "Folder", Some(0)));
    for (index, (files, studio, is_apart)) in [
        (clear, bright, true),
        (clear, icon, true),
        (leads, bright, true),
        (clear, leads, true),
        (clear, faded, false),
        (clear, no_door, false),
        (no_door, icon, true),
        (no_door, own_lamp, true),
        (no_door, bright, false),
        (no_house, icon, true),
        (no_house, own_tree, true),
        (no_house, own_lamp, false),
        (lamp, bright, true),
        (lamp, own_tree, true),
        (lamp, own_lamp, false),
        (lamp, no_house, false),
    ]
    .into_iter()
    .enumerate()
    {
        let [was, now, held] = [&[][..], &[files], &[studio]].map(store);
        let after = edits_beside_own_changes([&was, &now, &held]).unwrap();
        assert_eq!(after.is_some(), is_apart, "{index}");
        if let Some(after) = after {
            let both = store(&[files, studio]);
            let [after, both] =
                [&after, &both].map(|store| decode_settings_bytecode(store).unwrap());
            assert!(settings_documents_equivalent(&after, &both), "{index}");
        }
    }

    // What Studio changed since it held a push stands the same way, also where
    // Studio was read anew and gives its instances other ids.
    let path = PathBuf::from("instances/Workspace.renium");
    let side = |bytes: &[u8]| ProjectSnapshot {
        entries: [(path.clone(), SnapshotEntry::file(bytes.to_vec()))].into(),
    };
    let anew: Edit = |rows| {
        for row in rows {
            row.settings_id.insert_str(0, "debug:");
        }
    };
    let was = store(&[]);
    let moved = [(path.clone(), Some(SnapshotEntry::file(was.clone())))].into();
    for (edits, is_changed) in [(&[bright, anew][..], true), (&[anew], false)] {
        let mut studio = side(&store(edits));
        let left = LeftAlone::default().since(&moved, &mut studio, |_| true, |_, _| true);
        let left = left.unwrap().unwrap();
        assert_eq!(left.changed.contains(&path), is_changed);
        assert_eq!(left.new, left.changed);
        let Some(SnapshotEntry::File(held)) = studio.entries.get(&path) else {
            unreachable!()
        };
        let after = edits_beside_own_changes([&was, &store(&[clear]), held]).unwrap();
        assert!(after.is_some());
    }
}

/// What a pull writes of Studio, as `studio` holds it, over the files
/// `files`: each store aligned to the files' copy, or left as the files hold
/// it where Studio holds it alike, and every other path as Studio has it.
pub(super) fn pulled_over(
    files: &ProjectSnapshot,
    studio: &ProjectSnapshot,
) -> Result<ProjectSnapshot> {
    use crate::settings::equivalence::{
        SettingsAlignment, align_pulled_settings_bytes_to_reference,
    };
    let mut pulled = studio.clone();
    let mut laid = Vec::new();
    for (path, entry) in &mut pulled.entries {
        let (Some(SnapshotEntry::File(held)), SnapshotEntry::File(observed)) =
            (files.entries.get(path), &*entry)
        else {
            continue;
        };
        if !(path.file_name().and_then(|name| name.to_str()))
            .is_some_and(is_service_settings_file_name)
        {
            continue;
        }
        let aligned = match align_pulled_settings_bytes_to_reference(held, observed)
            .with_context(|| format!("{} does not align", path.display()))?
        {
            SettingsAlignment::Equivalent => held.clone(),
            SettingsAlignment::Changed(aligned) => aligned.into(),
        };
        let aligned = SnapshotEntry::File(aligned);
        laid.extend(scripts_laid(path, &*entry, &aligned)?);
        *entry = aligned;
    }
    let moved = (laid.into_iter())
        .map(|(from, to)| (pulled.entries.remove(&from), from, to))
        .collect::<Vec<_>>();
    // The folder of a service stands whether or not it holds a script.
    let in_service = |folder: &&Path| folder.components().count() > 2;
    for (entry, from, to) in moved {
        for folder in from.ancestors().skip(1).take_while(in_service) {
            if pulled.entries.below(folder).next().is_some() {
                break;
            }
            pulled.entries.remove(folder);
        }
        let Some(entry) = entry else { continue };
        for folder in to.ancestors().skip(1).take_while(in_service) {
            (pulled.entries).or_insert(folder.to_path_buf(), SnapshotEntry::Directory);
        }
        pulled.entries.insert(to, entry);
    }
    // A script whose lines only end in another way stays as the file has it.
    let text = |entry: &SnapshotEntry| match entry {
        SnapshotEntry::File(bytes) => Some(bytes.clone()),
        _ => None,
    };
    for (path, entry) in &mut pulled.entries {
        if super::is_source_path(path)
            && let Some(held) = files.entries.get(path)
            && let (Some(ours), Some(taken)) = (text(held), text(entry))
            && crate::system::text::normalized_source_bytes(&ours)
                .eq(crate::system::text::normalized_source_bytes(&taken))
        {
            *entry = held.clone();
        }
    }
    Ok(pulled)
}

/// The script files of the store at `path` that stand elsewhere once
/// `studio` is `aligned` with the files, whose order says which of several
/// namesakes has the plain name: where each stands and where it goes.
fn scripts_laid(
    path: &Path,
    studio: &SnapshotEntry,
    aligned: &SnapshotEntry,
) -> Result<Vec<(PathBuf, PathBuf)>> {
    let (studio, aligned) = (
        settings_document(Some(studio))?,
        settings_document(Some(aligned))?,
    );
    let rows = |document: &SettingsBytecode| {
        let rows = document.instances.iter().enumerate();
        rows.map(|(row, instance)| (instance.settings_id.clone(), row))
            .collect::<HashMap<_, _>>()
    };
    let (known, mut left) = (rows(&studio), rows(&aligned));
    let mut placed = Vec::<Option<usize>>::new();
    for instance in &studio.instances {
        let parent = instance.parent_index.and_then(|parent| placed[parent]);
        // One the files made anew under another id is found by its place.
        let alike = |(id, row): &(&String, &usize)| {
            let other = &aligned.instances[**row];
            !known.contains_key(*id)
                && (other.parent_index, &other.name, &other.class_name)
                    == (parent, &instance.name, &instance.class_name)
        };
        let id = match left.contains_key(&instance.settings_id) {
            true => Some(instance.settings_id.clone()),
            false => {
                (left.iter().filter(alike).min_by_key(|(_, row)| **row)).map(|(id, _)| id.clone())
            }
        };
        placed.push(id.and_then(|id| left.remove(&id)));
    }
    let to = source_paths_by_settings_index(&aligned, path)?;
    let from = source_paths_by_settings_index(&studio, path)?.into_iter();
    Ok(from
        .zip(placed)
        .filter_map(|(from, row)| from.zip(to[row?].clone()))
        .filter(|(from, to)| from != to)
        .collect())
}

/// Whether `entry` is the store of a service with nothing in it, which has no
/// file.
fn holds_only_its_service(path: &Path, entry: Option<&SnapshotEntry>) -> bool {
    crate::snapshot::export::is_store_path(path)
        && settings_document(entry).is_ok_and(|document| document.instances.len() == 1)
}

/// The UniqueId the model's Studio gives the instance `id`.
pub(super) fn unique_id(id: &str) -> Value {
    let unique = (id.bytes()).fold(0u128, |all, byte| {
        (all.wrapping_mul(0x0100_0000_01b3)).wrapping_add(u128::from(byte))
    });
    json!({"_type": "UniqueId", "value": format!("{unique:032x}")})
}

/// `snapshot` without the UniqueIds in its stores: Studio gives one to what
/// the files made, and the next pull adds it there. A reference into another
/// service whose store does not have its id gets that of the instance at its
/// path, which is the one it names. One that names by its session or by number
/// which of the same-named it means gets the id of that one where the `other`
/// side knows it too, as either may order them otherwise.
fn without_idle_ids(
    snapshot: &ProjectSnapshot,
    other: &ProjectSnapshot,
) -> Result<ProjectSnapshot> {
    let mut snapshot = snapshot.clone();
    let is_store = |(path, entry): &(&PathBuf, &SnapshotEntry)| {
        crate::snapshot::export::is_store_path(path) && matches!(entry, SnapshotEntry::File(_))
    };
    let (mut held, mut ids) = (HashMap::new(), HashSet::new());
    let (mut numbered, mut known) = (HashMap::new(), HashSet::new());
    for (_, entry) in other.entries.iter().filter(is_store) {
        let rows = settings_document(Some(entry))?.instances.into_iter();
        known.extend(rows.map(|row| row.settings_id));
    }
    for (_, entry) in snapshot.entries.iter().filter(is_store) {
        let document = settings_document(Some(entry))?;
        let (mut beside, mut numbers) = (HashMap::new(), Vec::<Vec<u64>>::new());
        for (row, instance) in document.instances.iter().enumerate() {
            let place = super::moves_across::names_to(&document, row);
            let parent = instance.parent_index;
            let number = beside.entry((parent, &instance.name)).or_insert(0);
            *number += 1;
            let above = parent.and_then(|parent| numbers.get(parent));
            let path = [above.cloned().unwrap_or_default(), vec![*number]].concat();
            numbered.insert((place.clone(), path.clone()), instance.settings_id.clone());
            numbers.push(path);
            held.entry(place)
                .or_insert_with(|| instance.settings_id.clone());
            ids.insert(instance.settings_id.clone());
        }
    }
    for (path, entry) in &mut snapshot.entries {
        if is_store(&(path, &*entry)) {
            let mut document = settings_document(Some(entry))?;
            for instance in &mut document.instances {
                instance.properties.remove("UniqueId");
                visit_reference_objects_mut(&mut instance.properties, |reference| {
                    let id = reference.get("settingsId").and_then(Value::as_str);
                    let names = reference.get("pathSegments").and_then(Value::as_array);
                    let names = names.into_iter().flatten().filter_map(Value::as_str);
                    let place = names.map(str::to_string).collect::<Vec<_>>();
                    let path = reference.get("pathOrdinals").and_then(Value::as_array);
                    let path = path.into_iter().flatten().filter_map(Value::as_u64);
                    let session = reference.get("debugId").and_then(Value::as_str);
                    let meant = session.and_then(|id| ids.get(id.split('#').next()?));
                    let meant = meant.or_else(|| numbered.get(&(place.clone(), path.collect())));
                    if let Some(meant) = meant.filter(|meant| {
                        known.contains(*meant)
                            && id.is_none_or(|id| id == meant.as_str() || !ids.contains(id))
                    }) {
                        reference.insert("settingsId".into(), json!(meant));
                        reference.remove("pathOrdinals");
                    } else if id.is_some_and(|id| !ids.contains(id))
                        && let Some(there) = held.get(&place)
                    {
                        reference.insert("settingsId".into(), json!(there));
                    }
                });
            }
            *entry = SnapshotEntry::file(encode_settings_bytecode(&document)?);
        }
    }
    Ok(snapshot)
}

/// The first instance two copies of a store at `path` hold differently.
fn first_difference(path: &Path, sides: [Option<&SnapshotEntry>; 2]) -> Result<String> {
    if !crate::snapshot::export::is_store_path(path) || sides.contains(&None) {
        return Ok(String::new());
    }
    let [held, taken] = sides.map(settings_document);
    let (held, taken) = (held?, taken?);
    let rows = crate::settings::instance::rows_by_id(&held.instances, &taken.instances);
    let differs = held.instances.iter().zip(rows).find_map(|(held, row)| {
        let taken = row.map(|row| &taken.instances[row]);
        let names = held.properties.keys().map(String::as_str);
        let told = |field: &str| {
            let now = taken.and_then(|taken| taken.properties.get(field));
            (held.properties.get(field) != now).then(|| {
                let was = held.properties.get(field);
                format!(" ({} {field}: {} to {})", held.name, json!(was), json!(now))
            })
        };
        names.chain(["Value"]).find_map(told)
    });
    Ok(differs.unwrap_or_default())
}

/// Why a pull of Studio as `studio` holds it would write over `files`, or a
/// push of them send anything; `None` where neither does.
pub(super) fn unsettled(
    files: &ProjectSnapshot,
    studio: &ProjectSnapshot,
) -> Result<Option<String>> {
    let file = |entry: Option<&SnapshotEntry>| matches!(entry, Some(SnapshotEntry::File(_)));
    let (files, held) = (&without_idle_ids(files, studio)?, files);
    // A script that holds nothing may stand in the files as `Name/init.luau`.
    let mut studio = without_idle_ids(studio, held)?;
    for path in files.entries.keys() {
        if let Some(other) = other_file_form(path).filter(|_| !studio.entries.contains_key(path))
            && !files.entries.contains_key(&other)
            && let Some(text) = studio.entries.remove(&other)
        {
            studio.entries.insert(path.clone(), text);
        }
    }
    let pulled = pulled_over(files, &studio)?;
    let written = (files.entries.keys().chain(pulled.entries.keys())).find(|path| {
        let (held, taken) = (files.entries.get(*path), pulled.entries.get(*path));
        held != taken && (file(held) || file(taken) && !holds_only_its_service(path, taken))
    });
    if let Some(path) = written {
        let sides = [files.entries.get(path), pulled.entries.get(path)];
        return Ok(Some(format!(
            "a pull after the start writes {}{}",
            path.display(),
            first_difference(path, sides)?
        )));
    }
    // A push reads the scripts of Studio where the files' stores put them.
    studio
        .entries
        .retain(|path, _| crate::snapshot::export::is_store_path(path));
    for (path, entry) in pulled.entries {
        studio.entries.or_insert(path, entry);
    }
    let studio = &studio;
    let mut sent = super::replacement::snapshot_differences_prepared(files, studio, None, true)?
        .into_iter()
        .filter(|path| {
            let taken = studio.entries.get(path);
            file(files.entries.get(path)) || file(taken) && !holds_only_its_service(path, taken)
        })
        .collect::<Vec<_>>();
    sent.sort();
    Ok((!sent.is_empty()).then(|| format!("a push after the start sends {sent:?}")))
}

/// A PackageLink under an instance of `tree` that is not one.
fn add_package_link(tree: &mut Tree, rng: &mut Rng, counter: &mut u64, side: Side) -> Option<Op> {
    *counter += 1;
    let parents = (tree.nodes.iter())
        .filter(|(_, node)| node.class != "PackageLink")
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>();
    let id = format!("{}{counter}", if side == Side::Editor { "e" } else { "s" });
    let op = Op::Add(
        id,
        new_node("PackageLink", rng.pick(&parents)?, *counter, None),
    );
    op.apply(tree);
    Some(op)
}

/// A rename, a removal or a move of a PackageLink of `tree`, which a merge
/// refuses.
fn edit_package_link(tree: &mut Tree, rng: &mut Rng, counter: &mut u64) -> Option<Op> {
    *counter += 1;
    let of_class = |link: bool| {
        (tree.nodes.iter())
            .filter(|(_, node)| (node.class == "PackageLink") == link)
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>()
    };
    let link = rng.pick(&of_class(true))?;
    let op = match rng.below(3) {
        0 => Op::Rename(link, format!("N{counter}")),
        1 => Op::Delete(link),
        _ => {
            let parent = rng.pick(&of_class(false))?;
            if parent == tree.nodes[&link].parent.clone()?
                || tree.subtree(&link).contains(&parent)
                || tree.service_of(&parent) != tree.service_of(&link)
            {
                return None;
            }
            Op::Move(link, parent)
        }
    };
    op.apply(tree);
    Some(op)
}

/// An edit that leaves or takes away instances alike in parent, name and
/// class: a copy of an instance beside it, or the removal or a move to
/// another parent of one of two such siblings.
fn twin_edit(tree: &mut Tree, rng: &mut Rng, counter: &mut u64) -> Option<Op> {
    *counter += 1;
    let alike = |id: &String, other: &String| {
        let (left, right) = (&tree.nodes[id], &tree.nodes[other]);
        id != other
            && left.parent.is_some()
            && (left.parent.as_ref(), &left.name, &left.class)
                == (right.parent.as_ref(), &right.name, &right.class)
    };
    let twins = (tree.nodes.keys())
        .filter(|id| tree.nodes.keys().any(|other| alike(id, other)))
        .cloned()
        .collect::<Vec<_>>();
    let op = match rng.below(3) {
        0 => {
            let leaves = (tree.nodes.iter())
                .filter(|(id, node)| {
                    node.parent.is_some()
                        && node.class != "ModuleScript"
                        && tree.children(id).is_empty()
                })
                .map(|(id, _)| id.clone())
                .collect::<Vec<_>>();
            let copied = rng.pick(&leaves)?;
            Op::Add(format!("e{counter}"), tree.nodes[&copied].clone())
        }
        1 => Op::Delete(rng.pick(&twins)?),
        _ => {
            let twin = rng.pick(&twins)?;
            let parents = (tree.nodes.keys())
                .filter(|id| {
                    **id != twin
                        && !tree.subtree(&twin).contains(*id)
                        && tree.nodes[&twin].parent.as_ref() != Some(*id)
                        && tree.service_of(id) == tree.service_of(&twin)
                })
                .cloned()
                .collect::<Vec<_>>();
            Op::Move(twin, rng.pick(&parents)?)
        }
    };
    op.apply(tree);
    Some(op)
}

/// A PackageLink of Studio added, renamed, removed or moved, which the
/// plugin lays to its service as a whole.
fn studio_package_edit(
    studio: &mut ScopedStudio,
    rng: &mut Rng,
    counter: &mut u64,
    log: &mut Vec<String>,
) {
    let before = studio.tree.clone();
    let op = if rng.below(3) == 0 {
        add_package_link(&mut studio.tree, rng, counter, Side::Studio)
    } else {
        edit_package_link(&mut studio.tree, rng, counter)
    };
    let at = match &op {
        Some(Op::Add(_, node)) => node.parent.clone(),
        Some(Op::Rename(id, _) | Op::Delete(id) | Op::Move(id, _)) => Some(id.clone()),
        _ => None,
    };
    let Some(service) = at.and_then(|id| before.service_of(&id).map(str::to_string)) else {
        return;
    };
    log.push(format!("Studio: {op:?}, laid to {service}"));
    (studio.changes).push((before, Some(vec![(service, "whole", None)])));
}

/// A Live Sync start the coordinator's simulation draws: what a pull wrote,
/// a sync older than it, and the files and Studio now, of which one moved
/// since the pull, with Studio's answer of where it moved since.
pub(super) struct DrawnStart {
    pub(super) older: ProjectSnapshot,
    pub(super) pulled: ProjectSnapshot,
    pub(super) files: ProjectSnapshot,
    pub(super) studio: ProjectSnapshot,
    pub(super) scope: Value,
    /// Whether the files hold an instance the pull did not write where one of
    /// its name and class that it wrote is gone.
    pub(super) replaced_alike: bool,
    /// The names of siblings that the pull wrote and the files added to: what
    /// number each has goes by the order of the files or by Studio's.
    pub(super) numbered_apart: BTreeSet<String>,
}

/// Draws a start in two services, with twins and a PackageLink now and then:
/// the files move since the pull where `files_move`, by values, references,
/// attributes, sources, renames, moves, removals, additions, twins and
/// PackageLinks; else Studio does, by those and tags, moves between
/// services and the undo of a removal. Studio that moved holds its siblings
/// in another order than the files, and names no instance by its debug id,
/// so a pull takes a service it moved in whole. A removal from the files
/// takes the references to what it removed with it, as `rm` does.
pub(super) fn drawn_start(rng: &mut Rng, files_move: bool, log: &mut Vec<String>) -> DrawnStart {
    let mut counter = 0;
    let mut older = first_tree(rng, &mut counter);
    add_second_service(&mut older, rng, &mut counter);
    if rng.below(3) == 0 {
        let link = add_package_link(&mut older, rng, &mut counter, Side::Studio);
        log.push(format!("older sync: {link:?}"));
    }
    for _ in 0..rng.below(3) {
        let twin = twin_edit(&mut older, rng, &mut counter);
        log.push(format!("older sync: {twin:?}"));
    }
    let mut pulled = older.clone();
    for _ in 0..1 + rng.below(2) {
        let op = edit_freely(&mut pulled, rng, &mut counter, Side::Studio);
        log.push(format!("before the pull: {op:?}"));
    }
    let mut files = pulled.clone();
    let mut studio = ScopedStudio {
        tree: pulled.clone(),
        changes: Vec::new(),
        removed: Vec::new(),
        proof: counter,
    };
    for _ in 0..1 + rng.below(3) {
        if files_move {
            let held = files.nodes.clone();
            let op = match rng.below(10) {
                0 => add_package_link(&mut files, rng, &mut counter, Side::Editor),
                1 => edit_package_link(&mut files, rng, &mut counter),
                2 | 3 => twin_edit(&mut files, rng, &mut counter),
                _ => edit_freely(&mut files, rng, &mut counter, Side::Editor),
            };
            log.push(format!("file edit: {op:?}"));
            let mut gone = held.into_keys().collect::<HashSet<_>>();
            gone.retain(|id| !files.nodes.contains_key(id));
            for node in files.nodes.values_mut() {
                let target = (node.value.as_mut()).filter(|_| node.class == "ObjectValue");
                if let Some(target) = target.filter(|target| gone.contains(*target)) {
                    target.clear();
                }
            }
        } else if rng.below(10) == 0 {
            studio_package_edit(&mut studio, rng, &mut counter, log);
        } else {
            studio.edit(rng, &mut counter, log);
        }
    }
    let mut scope = studio.answer_since(0);
    let touched = scope.get_mut("touched").and_then(Value::as_object_mut);
    for entries in touched.into_iter().flat_map(|touched| touched.values_mut()) {
        for entry in entries.as_array_mut().into_iter().flatten() {
            if let Some(entry) = entry.as_object_mut() {
                entry.remove("debugId");
            }
        }
    }
    let replaced_alike = (files.nodes.iter())
        .filter(|(id, _)| !pulled.nodes.contains_key(*id))
        .any(|(_, node)| {
            let place = |node: &Node| (node.parent.clone(), node.name.clone(), node.class.clone());
            (pulled.nodes.iter())
                .any(|(id, gone)| !files.nodes.contains_key(id) && place(gone) == place(node))
        });
    let added = (files.nodes.iter()).filter(|(id, _)| !pulled.nodes.contains_key(*id));
    let numbered_apart = added.filter(|(_, added)| {
        files.nodes.iter().any(|(id, node)| {
            pulled.nodes.contains_key(id)
                && (&node.parent, &node.name) == (&added.parent, &added.name)
        })
    });
    let numbered_apart = numbered_apart.map(|(_, node)| node.name.clone()).collect();
    DrawnStart {
        replaced_alike,
        numbered_apart,
        older: older.snapshot(None),
        pulled: pulled.snapshot(None),
        files: files.edited_since(&pulled),
        studio: studio.tree.snapshot((!files_move).then_some(rng)),
        scope,
    }
}
