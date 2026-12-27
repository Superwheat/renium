//! What both sides last held, over any order of edits in the files, of them
//! sent or not, of edits in Studio, of pulls, whole pushes and undos: the
//! project is on disk, and the real pull, history and row merges work on it.

use super::*;
use crate::app::context;
use crate::automation::reconcile::history::{keep_files, record_published_files, revert_sync};
use crate::cli::{BridgeConnectionArgs, ProjectSourceArgs};
use crate::editor::sync::{collect_editor_changes, send_as_new};
use crate::editor::types::{EditedValues, EditorChangeSet, SentParts};
use crate::settings::EXTERNAL_SOURCE_MARKER;
use crate::snapshot::export::{collect_publish_hashes, is_store_path};
use crate::system::files::{OnDrop, sha256_hex, write_bytes_if_changed};
use anyhow::ensure;

const SERVICES: [(&str, &str); 2] = [(ROOT, SERVICE), ("root2", "ServerStorage")];

fn store_of(service: &str) -> PathBuf {
    PathBuf::from(format!("instances/{service}.renium"))
}

fn project_snapshot(tree: &Tree, noise: Option<&mut Rng>) -> ProjectSnapshot {
    let mut snapshot = tree.snapshot(noise);
    for (_, service) in SERVICES {
        let staged = service_settings_path(&Path::new("src").join(service));
        let store = snapshot.entries.remove(&staged).unwrap();
        snapshot.entries.insert(store_of(service), store);
    }
    (snapshot.entries).insert("src".into(), SnapshotEntry::Directory);
    snapshot
}

/// What the files, Studio and the last sync hold, and what the files held
/// before each entry of the history.
struct Sides {
    root: PathBuf,
    files: Tree,
    studio: Tree,
    common: Tree,
    before: Vec<Tree>,
    sources: HashMap<String, String>,
    /// The value that a filter of the project keeps from Studio.
    filter: Option<String>,
    /// The files as Studio holds them, where that is known.
    baseline: Option<ProjectSnapshot>,
}

/// How often a request left the baseline unknown and had it follow, and after
/// how many steps Studio held what the files do, and the baseline the same.
static FOLLOWED: [std::sync::atomic::AtomicUsize; 3] =
    [const { std::sync::atomic::AtomicUsize::new(0) }; 3];

fn count(index: usize) {
    FOLLOWED[index].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// A value of an instance: `Value`, `source`, or an attribute after `@`.
fn values(node: &Node) -> BTreeMap<String, &String> {
    let attributes = node.attributes.iter();
    (attributes.map(|(name, value)| (format!("@{name}"), value)))
        .chain(node.value.iter().map(|value| ("Value".into(), value)))
        .chain(node.source.iter().map(|value| ("source".into(), value)))
        .collect()
}

fn set_value(node: &mut Node, name: &str, value: Option<&String>) {
    match (name.strip_prefix('@'), value) {
        (Some(name), Some(value)) => _ = node.attributes.insert(name.into(), value.clone()),
        (Some(name), None) => _ = node.attributes.remove(name),
        (None, value) if name == "Value" => node.value = value.cloned(),
        (None, value) => node.source = value.cloned(),
    }
}

/// The changes of both sides together, the files' where both changed one
/// value, with those values.
fn merged(common: &Tree, files: &Tree, studio: &Tree) -> (Tree, Vec<(String, String)>) {
    let (mut tree, mut contested) = (Tree::default(), Vec::new());
    let ids = [common, files, studio].map(|tree| tree.nodes.keys());
    for id in ids.into_iter().flatten().collect::<BTreeSet<_>>() {
        let sides = [common, files, studio].map(|tree| tree.nodes.get(id));
        let node = match sides {
            [_, Some(files), None] if sides[0].is_none() => files.clone(),
            [None, None, Some(studio)] => studio.clone(),
            [common, Some(files), Some(studio)] => {
                let common = common.unwrap_or(files);
                let mut node = files.clone();
                if files.name == common.name {
                    node.name.clone_from(&studio.name);
                }
                if files.parent == common.parent {
                    node.parent.clone_from(&studio.parent);
                }
                let [common, files, studio] = [common, files, studio].map(values);
                let names = [&common, &files, &studio].map(BTreeMap::keys);
                for name in names.into_iter().flatten().collect::<BTreeSet<_>>() {
                    let [was, mine, theirs] =
                        [&common, &files, &studio].map(|values| values.get(name).copied());
                    if mine == was {
                        set_value(&mut node, name, theirs);
                    } else if theirs != was && theirs != mine {
                        contested.push((id.clone(), name.clone()));
                    }
                }
                node
            }
            _ => continue,
        };
        tree.nodes.insert(id.clone(), node);
    }
    (tree, contested)
}

/// Whether the two sides changed nothing that takes a decision but values: no
/// instance that one side removed, renamed or moved and the other changed
/// below, and no reference to one that is gone.
fn goes_together(common: &Tree, files: &Tree, studio: &Tree) -> bool {
    let stands = |tree: &Tree| {
        tree.nodes.keys().all(|id| tree.reaches_root(id))
            && tree.nodes.iter().all(|(id, node)| {
                let target = node.value.as_ref().filter(|_| node.class == "ObjectValue");
                target.is_none_or(|target| {
                    tree.nodes.contains_key(target)
                        && tree.service_of(target) == tree.service_of(id)
                })
            })
    };
    if ![common, files, studio].into_iter().all(stands) {
        return false;
    }
    let place = |tree: &Tree, id: &str| {
        let node = tree.nodes.get(id)?;
        Some((node.name.clone(), node.parent.clone()))
    };
    let whole = |tree: &Tree, id: &str| {
        let ids = tree.subtree(id).into_iter();
        ids.map(|id| (id.clone(), tree.nodes[&id].clone()))
            .collect::<BTreeMap<_, _>>()
    };
    let apart = common.nodes.keys().any(|id| {
        let [was, mine, theirs] = [common, files, studio].map(|tree| place(tree, id));
        match (&mine, &theirs) {
            (None, Some(_)) => whole(studio, id) != whole(common, id),
            (Some(_), None) => whole(files, id) != whole(common, id),
            (Some(_), Some(_)) if files.service_of(id) != common.service_of(id) => {
                whole(studio, id) != whole(common, id)
            }
            (Some(_), Some(_)) if studio.service_of(id) != common.service_of(id) => {
                whole(files, id) != whole(common, id)
            }
            _ => mine != was && theirs != was && mine != theirs,
        }
    });
    let twice = files.nodes.keys().any(|id| {
        !common.nodes.contains_key(id)
            && (studio.nodes.get(id)).is_some_and(|node| *node != files.nodes[id])
    });
    let tree = merged(common, files, studio).0;
    !apart && !twice && stands(&tree) && !path_contest(common, files, studio)
}

impl Tree {
    fn reaches_root(&self, id: &str) -> bool {
        let mut at = id;
        for _ in 0..=self.nodes.len() {
            match self.nodes[at].parent.as_deref() {
                None => return true,
                Some(parent) if self.nodes.contains_key(parent) => at = parent,
                Some(_) => return false,
            }
        }
        false
    }
}

impl Sides {
    fn synced(&self) -> Result<SyncedFiles> {
        let path = self.root.join(".renium/reconcile/pair.pull.rmp");
        Ok(SyncedFiles::read(path.clone())?.unwrap_or(SyncedFiles {
            path,
            ..Default::default()
        }))
    }

    fn scopes() -> [PathBuf; 2] {
        ["instances".into(), "src".into()]
    }

    /// The store that holds the instance `id` in the files.
    fn store(&self, id: &str) -> PathBuf {
        store_of(self.files.service_of(id).unwrap())
    }

    /// Has the baseline follow a request, after which `synced` is as it is,
    /// or `untold` what Studio took.
    fn follow(&mut self, before: &SyncedFiles, untold: bool) -> Result<()> {
        let Some(held) = self.baseline.take() else {
            return Ok(());
        };
        let files = (self.root.as_path(), &Self::scopes()[..]);
        let after = self.synced()?;
        let syncs = [before, &after];
        let changed = files_after(files, syncs)?;
        let followed = baseline_after(held, files, syncs, changed, |_| true);
        self.baseline = followed.ok().map(|(files, _)| files).filter(|_| !untold);
        count(usize::from(self.baseline.is_some()));
        Ok(())
    }

    /// Has the baseline be the files, where a comparison found Studio alike.
    fn compare(&mut self) -> Result<()> {
        let alike = self.files == self.studio;
        let files = alike.then(|| capture_snapshot(&self.root, &Self::scopes()));
        self.baseline = files.transpose()?;
        Ok(())
    }

    fn hashes(&self) -> Result<BTreeMap<PathBuf, PublishEntryState>> {
        collect_publish_hashes(&self.root, &Self::scopes())
    }

    /// Writes the files as the running command leaves them.
    fn write(&mut self, files: Tree) -> Result<()> {
        let [before, after] = [&self.files, &files].map(|tree| project_snapshot(tree, None));
        let disk = capture_snapshot(&self.root, &["src".into()])?;
        let scripts = disk.entries.keys().filter(|path| is_source_path(path));
        let held = |path: &PathBuf| match is_source_path(path) {
            true => disk.entries.get(path),
            false => before.entries.get(path),
        };
        let paths = (before.entries.keys().chain(after.entries.keys()))
            .chain(scripts)
            .filter(|path| held(path) != after.entries.get(*path))
            .cloned()
            .collect::<HashSet<_>>();
        let changes = (paths.iter())
            .map(|path| {
                let file = self.root.join(path);
                let after = match after.entries.get(path) {
                    Some(SnapshotEntry::File(bytes)) => Some(bytes.as_slice()),
                    _ => None,
                };
                let before = file.is_file().then(|| fs::read(&file)).transpose()?;
                Ok((file, before, after))
            })
            .collect::<Result<Vec<_>>>()?;
        keep_files(
            (changes.iter())
                .map(|(file, before, after)| (file.as_path(), [before.as_deref(), *after])),
        )?;
        for path in &paths {
            let file = self.root.join(path);
            match after.entries.get(path) {
                Some(SnapshotEntry::File(bytes)) => write_bytes_if_changed(&file, bytes)?,
                Some(_) => fs::create_dir_all(&file)?,
                None => remove_path(&file)?,
            }
        }
        self.before.push(std::mem::replace(&mut self.files, files));
        Ok(())
    }

    fn push_args(&self) -> PushEditorChangesArgs {
        let project = ProjectSourceArgs {
            project_root: self.root.clone(),
            src_root: "src".into(),
        };
        PushEditorChangesArgs::new(project, BridgeConnectionArgs::local(0.1))
    }

    /// What `push_targeted` takes for the last sync once Studio took a push,
    /// and what a running Live Sync does.
    fn sent(&mut self, args: &PushEditorChangesArgs) -> Result<()> {
        self.note_sources();
        let mut live = StoredSnapshot::write(&self.root, "pair", &self.last_sync()?)?;
        let paths = args.changed_paths.as_slice();
        let stores = (paths.iter())
            .filter(|path| is_store_path(path))
            .cloned()
            .collect::<Vec<_>>();
        let mut args = args.clone();
        let edited = args.edited_values.iter().flat_map(|edit| &edit.ids);
        let new = edited.filter(|id| !self.studio.nodes.contains_key(*id));
        let new = new.cloned().collect::<Vec<_>>();
        send_as_new(&mut args, &new);
        let mut changes = collect_editor_changes(&args)?;
        let scripts = SentParts::scripts_of(&changes, &self.root);
        changes.keep_edited(&args.edited_values);
        let filtered = self.filter.is_some();
        for (change, name) in changes
            .property_changes
            .iter_mut()
            .zip(self.filter.iter().cycle())
        {
            change.attributes_complete = false;
            match name.strip_prefix('@') {
                Some(name) => {
                    change.attributes.remove(name);
                    change.deleted_attributes.retain(|gone| gone != name);
                }
                None => drop(change.properties.remove(name)),
            }
        }
        changes.look_up_edited(&args.edited_values);
        let instances = SentParts::instances_of(&changes, None);
        let (tell, told) = std::sync::mpsc::channel();
        tell.send(SentParts {
            scripts,
            instances,
            filtered,
        })?;
        let synced = self.synced()?;
        let sent = collect_publish_hashes(&self.root, paths)?;
        let push = SentPush::of((paths, &sent), &stores, told);
        let edit = args.sent_edit.as_ref();
        let Settled {
            files: settled,
            untold,
            ..
        } = settled_by_edit(&synced, &self.root, (edit, Some(push)), BTreeMap::new())?;
        let before = synced.clone();
        synced.remember(paths, &stores, &sent, settled)?;
        self.follow(&before, untold)?;
        let named = capture_snapshot(&self.root, paths)?;
        let left = live.replace_pushed(&self.root, "pair", paths, &named)?;
        let (live, last_sync) = (live.load(&self.root, "pair")?, self.last_sync()?);
        let is_file = |entry: &SnapshotEntry| matches!(entry, SnapshotEntry::File(_));
        let within = ScopeSet::new(paths);
        let held = live.entries.keys().chain(last_sync.entries.keys());
        for path in held.filter(|path| within.contains(path)) {
            let [live, last_sync] = [&live, &last_sync].map(|side| side.entries.get(path));
            if live.is_none_or(is_file) && live != last_sync {
                let held = [live, last_sync].map(|side| match side {
                    Some(SnapshotEntry::File(bytes)) => String::from_utf8_lossy(bytes).into_owned(),
                    Some(_) => "a folder".into(),
                    None => "nothing".into(),
                });
                bail!(
                    "Live Sync and the last sync hold {}: {held:?}",
                    path.display()
                );
            }
        }
        let files = named.entries.iter().filter(|(_, entry)| is_file(entry));
        for (path, entry) in files {
            if last_sync.entries.get(path) != Some(entry) && !left.contains(path) {
                bail!("Live Sync takes {} for sent", path.display());
            }
        }
        Ok(())
    }

    fn note_sources(&mut self) {
        for tree in [&self.files, &self.studio, &self.common] {
            let sources = tree.nodes.values().filter_map(|node| node.source.clone());
            (self.sources).extend(sources.map(|text| (sha256_hex(text.as_bytes()), text)));
        }
    }

    fn last_sync(&self) -> Result<ProjectSnapshot> {
        let synced = self.synced()?;
        let mut last_sync = ProjectSnapshot::default();
        for (path, digest) in synced.hashes.iter() {
            let bytes = match is_store_path(path) {
                true => synced
                    .kept(path)
                    .context("a store of the last sync is lost")?,
                false => self.sources[digest].clone().into_bytes().into(),
            };
            (last_sync.entries).insert(path.clone(), SnapshotEntry::File(bytes));
        }
        Ok(last_sync)
    }

    /// Whether the last sync is as modeled.
    fn check_last_sync(&mut self) -> Result<()> {
        self.note_sources();
        is_modeled("the last sync", &self.last_sync()?, &self.common)
    }

    /// What a side holds once Studio took `changes`, which send values of the
    /// files. `None` where Studio refuses them or one is not found in place.
    fn taking(&self, changes: &EditorChangeSet, side: &Tree) -> Option<Tree> {
        let mut side = side.clone();
        let place = |tree: &Tree, id: &str| {
            let node = tree.nodes.get(id)?;
            Some((node.name.clone(), node.parent.clone()))
        };
        for change in &changes.instance_changes {
            let ids = change.instances.iter().filter(|row| !row.anchor_only);
            let ids = ids.map(|row| row.settings_id.as_str());
            for id in ids {
                match change.mode.as_str() {
                    "upsertInstances" if !side.nodes.contains_key(id) => {
                        let node = &self.files.nodes[id];
                        side.nodes.insert(id.into(), without_values(node));
                    }
                    "upsertInstances" => {}
                    _ => return None,
                }
            }
        }
        for change in &changes.property_changes {
            let id = change.settings_id.as_deref()?;
            let (node, files) = (side.nodes.get_mut(id)?, &self.files.nodes[id]);
            if change.properties.contains_key("Value") {
                node.value.clone_from(&files.value);
            }
            if change.attributes_complete {
                node.attributes.clone_from(&files.attributes);
            }
        }
        for change in &changes.source_changes {
            let id = change.settings_id.as_deref()?;
            side.nodes.get_mut(id)?.source = change.source.clone();
        }
        let rows = (changes.instance_changes.iter()).flat_map(|change| &change.instances);
        let ids = (rows.map(|row| Some(&row.settings_id)))
            .chain(
                changes
                    .property_changes
                    .iter()
                    .map(|row| row.settings_id.as_ref()),
            )
            .chain(
                changes
                    .source_changes
                    .iter()
                    .map(|row| row.settings_id.as_ref()),
            );
        for id in ids.flatten() {
            for id in std::iter::once(id.clone()).chain(self.files.ancestors(id)) {
                if place(&side, &id) != place(&self.files, &id) {
                    return None;
                }
            }
        }
        Some(side)
    }

    /// A push that names some of the files, of the instances and of the
    /// values: Studio gets what is collected for it.
    fn push_part(&mut self, rng: &mut Rng) -> Result<Option<String>> {
        let mut args = self.push_args();
        let scripts = [&self.common, &self.files].map(|tree| script_paths(tree).into_values());
        let scripts = scripts.into_iter().flatten().collect::<BTreeSet<_>>();
        let scripts = scripts.into_iter().filter(|_| rng.below(3) == 0);
        args.changed_paths = scripts.collect();
        for (_, service) in SERVICES {
            if rng.below(2) == 0 {
                args.changed_paths.push(store_of(service));
            }
            if rng.below(8) == 0 {
                args.changed_paths.push(Path::new("src").join(service));
            }
        }
        let mut ids = self.files.nodes.keys().cloned().collect::<Vec<_>>();
        ids.retain(|id| !id.starts_with(ROOT));
        let mut new = ids.clone();
        new.retain(|id| !self.studio.nodes.contains_key(id));
        for _ in 0..rng.below(3) {
            let new = rng.pick(&new).filter(|_| rng.below(2) == 0);
            args.target_settings_ids
                .extend(new.or_else(|| rng.pick(&ids)));
        }
        if rng.below(2) == 0 {
            args.target_properties = vec!["Value".into()];
        }
        let filtered = !args.target_settings_ids.is_empty() || !args.target_properties.is_empty();
        let names_store = args.changed_paths.iter().any(|path| is_store_path(path));
        args.upsert_instances_only = rng.below(6) == 0 || names_store && !filtered;
        if args.changed_paths.is_empty() {
            return Ok(None);
        }
        // Another program removes a script that the push names and leaves out.
        let named = (args.changed_paths.iter())
            .map(|path| self.root.join(path))
            .filter(|path| path.is_file() && is_source_path(path))
            .collect::<Vec<_>>();
        let gone = rng.pick(&named).filter(|_| rng.below(4) == 0);
        let text = gone.as_ref().map(fs::read).transpose()?;
        gone.iter().try_for_each(fs::remove_file)?;
        let sent = self.send_part(&args);
        if let (Some(path), Some(text)) = (&gone, text) {
            fs::write(path, text)?;
        }
        Ok(Some(format!(
            "push of {:?}, ids {:?}, names {:?}, upserts {}, without {gone:?}: {}",
            args.changed_paths,
            args.target_settings_ids,
            args.target_properties,
            args.upsert_instances_only,
            sent?
        )))
    }

    fn send_part(&mut self, args: &PushEditorChangesArgs) -> Result<bool> {
        let changes = collect_editor_changes(args)?;
        let sides = [&self.studio, &self.common].map(|side| self.taking(&changes, side));
        let [Some(studio), Some(common)] = sides else {
            return Ok(false);
        };
        let refused = changes.source_changes.iter().any(|change| {
            let id = change.settings_id.as_deref().unwrap_or_default();
            let [now, then] = [&self.studio, &self.common]
                .map(|side| side.nodes.get(id).map(|node| node.source.clone()));
            now != then
        });
        // A folder brings values along that no record has to say.
        let folder = (args.changed_paths.iter()).any(|path| self.root.join(path).is_dir());
        let known = [&common, &self.common]
            .into_iter()
            .take(1 + usize::from(folder));
        let together = |known| goes_together(known, &self.files, &studio);
        if refused || !known.into_iter().all(together) {
            return Ok(false);
        }
        self.sent(args)?;
        let was = std::mem::replace(&mut self.common, common);
        self.studio = studio;
        if folder {
            self.note_sources();
            let found = Tree::read(&self.last_sync()?).map_err(anyhow::Error::msg)?;
            self.common = known_of(&found, [&was, &self.common]);
        }
        Ok(true)
    }

    /// Whether the instance `id`, where Studio has it, stands in the service
    /// that a command names it in.
    fn is_found(&self, id: &str) -> bool {
        let service = self.files.service_of(id);
        let mut sides = [&self.studio, &self.common].into_iter();
        sides.all(|side| {
            side.nodes
                .get(id)
                .is_none_or(|_| side.service_of(id) == service)
        })
    }

    /// What a push of the instance `id` sends with it: a script goes alone.
    fn sent_with(&self, id: &str) -> Vec<String> {
        match self.files.nodes[id].source {
            Some(_) => vec![id.to_string()],
            None => self.files.subtree(id),
        }
    }

    /// Another program writes or removes a script file, which the running
    /// command takes into the `files` it writes.
    fn take_in(&self, files: &mut Tree, chosen: &[&str], rng: &mut Rng) -> Result<()> {
        let paths = script_paths(&self.files);
        let mut ids = paths.keys().cloned().collect::<Vec<_>>();
        ids.sort();
        ids.retain(|id| {
            let mut left = files.clone();
            left.nodes.remove(id);
            !chosen.contains(&id.as_str())
                && files.nodes.get(id) == self.files.nodes.get(id)
                && [&*files, &self.files, &self.studio]
                    .iter()
                    .all(|side| side.nodes.contains_key(id) && side.subtree(id).len() == 1)
                && goes_together(&self.common, &left, &self.studio)
        });
        let gone = rng.pick(&ids).filter(|_| rng.below(2) == 0);
        let service = gone.as_ref().map(|id| self.files.service_of(id).unwrap());
        let store = self.root.join(store_of(service.unwrap_or(SERVICE)));
        let node = new_node(
            "ModuleScript",
            ROOT.into(),
            1000 + rng.next() % 1_000_000,
            None,
        );
        match &gone {
            Some(id) => fs::remove_file(self.root.join(&paths[id]))?,
            None => {
                let file = self.root.join(format!("src/{SERVICE}/{}.luau", node.name));
                write_bytes_if_changed(&file, node.source.as_ref().unwrap().as_bytes())?;
            }
        }
        let taken = crate::bytecode::ScriptFiles::TakenIn;
        let (store, _) = crate::bytecode::read_store_for_structure(&store, taken)?;
        match gone {
            Some(id) => drop(files.nodes.remove(&id)),
            None => {
                let row = store.instances.iter().find(|row| row.name == node.name);
                files.nodes.insert(row.unwrap().settings_id.clone(), node);
            }
        }
        Ok(())
    }

    /// An edit of the files that a command makes, and Studio takes where the
    /// command sends it. A rename, move or removal may come with the push of
    /// instances of one store, new ones and the values it gave others.
    fn edit_files(
        &mut self,
        op: &Op,
        pushed: &Pushed,
        mut files: Tree,
        (send, rng): (bool, &mut Rng),
    ) -> Result<bool> {
        let _command = context::run_as("bs");
        let (id, parent) = match op {
            Op::Value(id, _)
            | Op::Attribute(id, ..)
            | Op::Source(id, _)
            | Op::Rename(id, _)
            | Op::Delete(id) => (id, id),
            Op::Move(id, parent) => (id, parent),
            Op::Add(id, node) => (id, node.parent.as_ref().unwrap()),
        };
        let send = send && self.is_found(id) && self.is_found(parent);
        // Studio is asked for no move that the files have already.
        let mut placed = self.files.clone();
        op.apply(&mut placed);
        let is_placed = placed == self.files;
        // A filter of the project may keep the value from Studio, but not one
        // that the same command sets beside it.
        let filter = match op {
            Op::Value(..) => Some("Value".to_string()),
            Op::Attribute(_, name, _) => Some(format!("@{name}")),
            _ => None,
        };
        let filter = filter.filter(|_| rng.below(4) == 0);
        let beside = Op::Attribute(id.clone(), "Beside".into(), Some(format!("b{}", rng.0)));
        if filter.is_some() {
            beside.apply(&mut files);
        }
        let other = rng.below(4) == 0;
        if other {
            let chosen = pushed
                .iter()
                .map(|(id, _)| id.as_str())
                .chain([id.as_str()]);
            self.take_in(&mut files, &chosen.collect::<Vec<_>>(), rng)?;
        }
        self.write(files)?;
        if other {
            // An undo leaves the files of other programs alone.
            self.before.clear();
        }
        if matches!(op, Op::Rename(..) | Op::Move(..) | Op::Delete(_)) {
            let studio = self.studio.clone();
            let took = send && !is_placed && self.restructure(op, pushed, rng)?;
            if !goes_together(&self.common, &self.files, &self.studio) {
                self.studio = studio;
                self.baseline = None;
            }
            return Ok(took);
        }
        let store = self.root.join(store_of(SERVICE));
        let mut args = self.push_args();
        args.sent_edit = SentEdit::of(&store, &[]);
        args.exact_target_ids = true;
        let script =
            |files: &Tree, id: &str| -> Option<PathBuf> { script_paths(files).get(id).cloned() };
        let mut sides = [self.studio.clone(), self.common.clone()];
        let known = |id: &str| sides.iter().all(|side| side.nodes.contains_key(id));
        let whole = match op {
            Op::Source(id, _) if known(id) => {
                args.changed_paths = script(&self.files, id).into_iter().collect();
                sides.iter_mut().for_each(|side| op.apply(side));
                None
            }
            Op::Rename(..) | Op::Move(..) | Op::Delete(_) | Op::Source(..) => return Ok(false),
            Op::Value(id, _) | Op::Attribute(id, ..) => {
                args.changed_paths = vec![self.store(id)];
                args.target_settings_ids = vec![id.clone()];
                let name = match op {
                    Op::Attribute(_, name, _) => format!("@{name}"),
                    _ => "Value".into(),
                };
                args.edited_values = vec![EditedValues {
                    names: (std::iter::once(name))
                        .chain(filter.is_some().then(|| "@Beside".into()))
                        .collect(),
                    ids: vec![id.clone()],
                }];
                if known(id) {
                    let sent = filter.as_ref().map_or(op, |_| &beside);
                    sides.iter_mut().for_each(|side| sent.apply(side));
                    None
                } else {
                    Some(id)
                }
            }
            Op::Add(id, _) => {
                args.changed_paths = vec![self.store(id)];
                args.target_settings_ids = vec![id.clone()];
                args.exact_target_ids = false;
                Some(id)
            }
        };
        if let Some(id) = whole {
            let parent = self.files.nodes[id].parent.as_ref().unwrap();
            let sent = self.sent_with(id);
            let new = |side: &Tree| !sent.iter().any(|id| side.nodes.contains_key(id));
            if !self.is_found(parent)
                || !(sides.iter()).all(|side| side.nodes.contains_key(parent) && new(side))
            {
                return Ok(false);
            }
            for id in sent {
                args.changed_paths.extend(script(&self.files, &id));
                for side in &mut sides {
                    side.nodes.insert(id.clone(), self.files.nodes[&id].clone());
                }
            }
        }
        let [studio, common] = sides;
        if !send || !goes_together(&common, &self.files, &studio) {
            return Ok(false);
        }
        self.filter = filter.filter(|_| whole.is_none());
        let sent = self.sent(&args);
        self.filter = None;
        sent?;
        (self.studio, self.common) = (studio, common);
        Ok(true)
    }

    /// The requests of a command that renamed, moved or removed an instance:
    /// one for that, and the push of what is `pushed`, which
    /// may not come. A new instance that takes in the moved one is made first.
    fn restructure(&mut self, op: &Op, pushed: &Pushed, rng: &mut Rng) -> Result<bool> {
        let (Op::Rename(id, _) | Op::Move(id, _) | Op::Delete(id)) = op else {
            return Ok(false);
        };
        let store = self.root.join(store_of(SERVICE));
        let mut sides = [self.studio.clone(), self.common.clone()];
        let both_hold = |sides: &[Tree; 2], id: &str| {
            let held = sides.each_ref().map(|side| side.nodes.contains_key(id));
            (held[0] == held[1]).then_some(held[0])
        };
        let Some(held) = both_hold(&sides, id) else {
            return Ok(false);
        };
        let later = pushed.first().map(|(id, _)| self.store(id));
        if held {
            if let Op::Move(_, parent) = op
                && both_hold(&sides, parent) != Some(true)
            {
                let new = &self.files.nodes[parent];
                let above = new.parent.as_ref().unwrap();
                let made = pushed.iter().any(|(id, op)| id == parent && op.is_none());
                if !made || both_hold(&sides, above) != Some(true) || !self.is_found(above) {
                    return Ok(false);
                }
                for side in &mut sides {
                    side.nodes.insert(parent.clone(), without_values(new));
                }
            }
            sides.iter_mut().for_each(|side| op.apply(side));
            if !goes_together(&sides[1], &self.files, &sides[0]) {
                return Ok(false);
            }
            let pushed = later.iter().map(|store| self.root.join(store));
            let pushed = pushed.collect::<Vec<_>>();
            let edit = SentEdit::of(
                &store,
                &pushed.iter().map(PathBuf::as_path).collect::<Vec<_>>(),
            );
            let before = self.synced()?;
            let settled =
                settled_by_edit(&before, &self.root, (edit.as_ref(), None), BTreeMap::new())?;
            (self.synced()?).advance(&[], &[], std::iter::empty(), settled.files)?;
            self.follow(&before, settled.untold)?;
            self.studio.clone_from(&sides[0]);
            self.common.clone_from(&sides[1]);
            self.check_last_sync()
                .context("before the push of the same command")?;
        }
        let mut args = self.push_args();
        args.sent_edit = SentEdit::of(&store, &[]);
        if let Some(edit) = args.sent_edit.as_mut().filter(|_| !held) {
            edit.follows(&json!({ "missing": [id] }));
        }
        args.changed_paths = later.into_iter().collect();
        args.target_settings_ids = pushed.iter().map(|(id, _)| id.clone()).collect();
        args.exact_target_ids = pushed.iter().all(|(_, op)| op.is_some());
        let paths = script_paths(&self.files);
        let edits = pushed.iter().any(|(_, op)| op.is_some());
        for (id, op) in pushed {
            let sent = match op {
                Some(_) => vec![id.clone()],
                None => self.sent_with(id),
            };
            for sent in sent {
                let wanted = &self.files.nodes[&sent];
                let above = wanted.parent.as_deref().unwrap();
                let in_place = |side: &Tree| {
                    side.service_of(above) == self.files.service_of(above)
                        && side.nodes.get(&sent).is_none_or(|node| {
                            node.name == wanted.name
                                && node.parent == wanted.parent
                                && side.service_of(&sent) == self.files.service_of(&sent)
                        })
                };
                let found = both_hold(&sides, &sent).filter(|held| *held || op.is_none());
                if found.is_none()
                    || both_hold(&sides, above) != Some(true)
                    || !sides.iter().all(in_place)
                {
                    return Ok(true);
                }
                if op.is_none() && !pushed.iter().any(|(id, op)| *id == sent && op.is_some()) {
                    args.changed_paths.extend(paths.get(&sent).cloned());
                    // Beside edited values a push says nothing of a script
                    // without values, whose last attribute then stays.
                    let is_bare = wanted.source.is_some() && wanted.attributes.is_empty();
                    for side in &mut sides {
                        let mut node = wanted.clone();
                        if let Some(held) = side.nodes.get(&sent).filter(|_| edits && is_bare) {
                            node.attributes.clone_from(&held.attributes);
                        }
                        side.nodes.insert(sent.clone(), node);
                    }
                }
            }
            if let Some(op) = op {
                let name = match op {
                    Op::Attribute(_, name, _) => format!("@{name}"),
                    _ => "Value".into(),
                };
                args.edited_values.push(EditedValues {
                    names: [name].into(),
                    ids: vec![id.clone()],
                });
                sides.iter_mut().for_each(|side| op.apply(side));
            }
        }
        let [studio, common] = sides;
        let sends = !pushed.is_empty() && rng.below(4) != 0;
        if !sends || !goes_together(&common, &self.files, &studio) {
            return Ok(true);
        }
        self.sent(&args)?;
        (self.studio, self.common) = (studio, common);
        Ok(true)
    }

    /// Sends the instance `id` as the files hold it, or with `below` all that
    /// stands under it too.
    fn push_instance(&mut self, id: &str, below: bool) -> Result<bool> {
        let chosen = match below {
            true => self.sent_with(id),
            false => vec![id.to_string()],
        };
        let mut sides = [self.studio.clone(), self.common.clone()];
        let above = self.files.nodes[id].parent.as_ref();
        if !chosen.iter().chain(above).all(|id| self.is_found(id)) {
            return Ok(false);
        }
        for id in &chosen {
            let wanted = &self.files.nodes[id];
            let parent = wanted.parent.as_ref().unwrap();
            for side in &mut sides {
                let stands = side.nodes.contains_key(parent);
                match side.nodes.get_mut(id) {
                    Some(node) if node.name == wanted.name && node.parent == wanted.parent => {
                        if wanted.value.is_some() {
                            node.value.clone_from(&wanted.value);
                        }
                        node.attributes.clone_from(&wanted.attributes);
                        node.source.clone_from(&wanted.source);
                    }
                    None if stands => {
                        side.nodes.insert(id.clone(), wanted.clone());
                    }
                    _ => return Ok(false),
                }
            }
        }
        let [studio, common] = sides;
        if !goes_together(&common, &self.files, &studio) {
            return Ok(false);
        }
        let mut args = self.push_args();
        args.changed_paths = vec![self.store(id)];
        args.target_settings_ids = vec![id.to_string()];
        args.exact_target_ids = !below;
        let paths = script_paths(&self.files);
        let scripts = chosen.iter().filter_map(|id| paths.get(id));
        args.changed_paths.extend(scripts.cloned());
        self.sent(&args)?;
        (self.studio, self.common) = (studio, common);
        Ok(true)
    }

    fn pull(&mut self, rng: &mut Rng) -> Result<()> {
        let _command = context::run_as("pl");
        let (expected, contested) = merged(&self.common, &self.files, &self.studio);
        let mut stage = ExportProjectStage::create(
            &self.root,
            Path::new("src"),
            &SERVICES.map(|(_, service)| service.into()),
        )?;
        let files = project_snapshot(&self.files, None);
        let studio = pulled_over(&files, &project_snapshot(&self.studio, Some(rng)))?;
        let paths = files.entries.keys().chain(studio.entries.keys()).cloned();
        apply_snapshot_paths(&stage.project_root, &paths.collect(), &studio)?;
        stage.pull_guard = Some(self.synced()?.guard());
        let published = stage.publish(&self.root, false)?;
        self.synced()?.remember(
            &published.publish_paths,
            &published.preserved,
            &published.settled,
            published.both.clone(),
        )?;
        if record_published_files(&self.root, Path::new("src"), &published)?.is_some() {
            self.before.push(self.files.clone());
        }
        if published.conflicts.is_empty() != contested.is_empty() {
            bail!(
                "the pull names {:?}, both changed {contested:?}",
                published.conflicts
            );
        }
        self.files = expected;
        self.compare()?;
        let last_sync = std::mem::replace(&mut self.common, self.studio.clone());
        for (id, name) in &contested {
            let was = values(&last_sync.nodes[id]).get(name).copied();
            set_value(self.common.nodes.get_mut(id).unwrap(), name, was);
        }
        Ok(())
    }

    /// A push of the whole project, which goes through where nothing is left
    /// to decide.
    fn push(&mut self, rng: &mut Rng) -> Result<()> {
        let (expected, contested) = merged(&self.common, &self.files, &self.studio);
        let files = project_snapshot(&self.files, None);
        let studio = project_snapshot(&self.studio, Some(rng));
        let differences = (files.entries.keys().chain(studio.entries.keys()))
            .filter(|path| files.entries.get(*path) != studio.entries.get(*path))
            .cloned()
            .collect::<HashSet<_>>();
        let sides = (&files, &studio);
        let synced = (&self.synced()?, &LeftAlone::default());
        let (last_sync, _) = file_edits::last_sync_of(synced, sides, &differences, &|_| true)?;
        let (sent, conflicts, _) = merge_snapshots_with_changes(
            Some(&last_sync),
            &files,
            &studio,
            ConflictPreference::None,
            Some(&differences),
        )?;
        if conflicts.is_empty() != contested.is_empty() {
            bail!("the push names {conflicts:?}, both changed {contested:?}");
        }
        if !contested.is_empty() {
            return Ok(());
        }
        let sent = Tree::read(&sent).map_err(anyhow::Error::msg)?;
        if let Some(difference) = sent.difference(&expected) {
            bail!("the push sends another tree: {difference}");
        }
        let scopes = Self::scopes();
        (self.synced()?).remember(&scopes, &[], &self.hashes()?, BTreeMap::new())?;
        self.studio = expected;
        self.common = self.files.clone();
        self.compare()
    }

    fn undo(&mut self) -> Result<bool> {
        let Some(before) = self.before.last().cloned() else {
            return Ok(false);
        };
        if !goes_together(&self.common, &before, &self.studio) {
            return Ok(false);
        }
        let _command = context::run_as("rev");
        revert_sync(&self.root, Path::new("src"), "latest")?;
        self.before.pop();
        self.files = before;
        Ok(true)
    }

    /// Whether the files on disk and what the last sync left are as modeled.
    fn check(&mut self) -> Result<()> {
        let disk = capture_snapshot(&self.root, &Self::scopes())?;
        is_modeled("the files", &disk, &self.files)?;
        if let Some(baseline) = &self.baseline {
            is_modeled("the baseline", baseline, &self.studio)?;
        }
        self.check_last_sync()
    }
}

fn is_modeled(what: &str, found: &ProjectSnapshot, expected: &Tree) -> Result<()> {
    let tree = Tree::read(found).map_err(|error| anyhow::anyhow!("{what}: {error}"))?;
    match tree.difference(expected) {
        Some(difference) => bail!("{what}: {difference}"),
        None => Ok(()),
    }
}

/// The tree `now` that both sides hold, but each value as it `was` where that
/// is what is `found` instead.
fn known_of(found: &Tree, [was, now]: [&Tree; 2]) -> Tree {
    let mut known = now.clone();
    known.nodes.retain(|id, node| {
        let (Some(found), Some(was)) = (found.nodes.get(id), was.nodes.get(id)) else {
            return found.nodes.contains_key(id) || was.nodes.contains_key(id);
        };
        if found == was {
            node.clone_from(was);
        }
        if found.value == was.value {
            node.value.clone_from(&was.value);
        }
        if found.attributes == was.attributes {
            node.attributes.clone_from(&was.attributes);
        }
        true
    });
    known
}

/// An instance as Studio makes it new, of its class and name alone.
fn without_values(node: &Node) -> Node {
    Node {
        value: None,
        attributes: BTreeMap::new(),
        source: node.source.as_ref().map(|_| String::new()),
        ..node.clone()
    }
}

/// Moves an instance to the other service.
fn move_across(tree: &mut Tree, rng: &mut Rng) -> Option<Op> {
    let ids = tree.nodes.keys().cloned().collect::<Vec<_>>();
    let (id, parent) = (rng.pick(&ids)?, rng.pick(&ids)?);
    if id.starts_with(ROOT) || tree.service_of(&id) == tree.service_of(&parent) {
        return None;
    }
    let op = Op::Move(id, parent);
    op.apply(tree);
    Some(op)
}

/// The instances of one store that the push of a command names, each with the
/// value the command gave it or as a new one.
type Pushed = Vec<(String, Option<Op>)>;

/// Has the command that does `op` give values to instances of a store and make
/// new ones there, one of which may take in what it moves.
fn push_after(op: &mut Op, files: &mut Tree, counter: &mut u64, rng: &mut Rng) -> Pushed {
    let mut pushed = Pushed::new();
    let mut make = |files: &mut Tree, parent: String, rng: &mut Rng| {
        *counter += 1;
        let class = ["Folder", "StringValue", "ModuleScript"][rng.below(3)];
        let mut node = new_node(class, parent, *counter, None);
        node.attributes
            .insert("Made".into(), format!("made{counter}"));
        files.nodes.insert(format!("e{counter}"), node);
        format!("e{counter}")
    };
    if let Op::Move(_, parent) = op
        && rng.below(3) == 0
    {
        *parent = make(files, parent.clone(), rng);
        pushed.push((parent.clone(), None));
        op.apply(files);
    }
    let ids = files.nodes.keys().cloned().collect::<Vec<_>>();
    let first = pushed.first().map(|(id, _)| id.clone());
    let Some(first) = first.or_else(|| rng.pick(&ids)) else {
        return pushed;
    };
    let ids = (ids.into_iter())
        .filter(|id| files.service_of(id) == files.service_of(&first))
        .collect::<Vec<_>>();
    if rng.below(3) == 0
        && let Some(parent) = rng.pick(&ids)
    {
        pushed.push((make(files, parent, rng), None));
    }
    for _ in 0..rng.below(3) {
        let id = rng.pick(&ids).filter(|id| !id.starts_with(ROOT));
        let Some(id) = id.filter(|id| pushed.iter().all(|(pushed, _)| pushed != id)) else {
            continue;
        };
        let value = Some(format!("sent{counter}"));
        let value = Op::Attribute(id.clone(), "Sent".into(), value);
        value.apply(files);
        pushed.push((id, Some(value)));
    }
    pushed
}

fn run_sync_seed(seed: u64, log: &mut Vec<String>) -> Result<(), String> {
    in_project(|root| sync_steps(root, seed, log)).map_err(|error| format!("{error:#}"))
}

fn in_project(run: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let target = crate::tests::support::source_dir().join("target");
    let folder = create_unique_directory(&target, "sync-sim-").unwrap();
    let _folder = OnDrop::new({
        let folder = folder.clone();
        move || _ = fs::remove_dir_all(folder)
    });
    run(&folder.join("project"))
}

/// A project that Studio holds as it stands.
fn synced_project(
    root: &Path,
    rng: &mut Rng,
    counter: &mut u64,
) -> Result<(Sides, context::Selection)> {
    let mut first = first_tree(rng, counter);
    let (root2, service) = SERVICES[1];
    let mut other = first.nodes[ROOT].clone();
    (other.name, other.class) = (service.into(), service.into());
    first.nodes.insert(root2.into(), other);
    for class in ["Folder", "ModuleScript", "StringValue"] {
        *counter += 1;
        let node = new_node(class, root2.into(), *counter, None);
        first.nodes.insert(format!("b{counter}"), node);
    }
    let project = root.join("renium.project.jsonc");
    fs::create_dir_all(root)?;
    fs::write(
        &project,
        serde_json::to_vec(&config::ReniumProject::default())?,
    )?;
    let snapshot = project_snapshot(&first, None);
    apply_snapshot_paths(root, &snapshot.entries.keys().cloned().collect(), &snapshot)?;
    let selection = context::select_automation_for_thread(None, project, None);
    config::try_load_project(None, Some(root))?;
    let sides = Sides {
        root: root.to_path_buf(),
        files: first.clone(),
        studio: first.clone(),
        common: first,
        before: Vec::new(),
        sources: HashMap::from([(sha256_hex(b""), String::new())]),
        filter: None,
        baseline: Some(capture_snapshot(root, &Sides::scopes())?),
    };
    let scopes = Sides::scopes();
    (sides.synced()?).remember(&scopes, &[], &sides.hashes()?, BTreeMap::new())?;
    Ok((sides, selection))
}

/// The instances of a store by their ids, each with that of what holds it.
fn held_rows(
    store: Option<&SnapshotEntry>,
) -> Result<BTreeMap<String, (Option<String>, SettingsBytecodeInstance)>> {
    let rows = settings_document(store)?.instances;
    let ids = (rows.iter().map(|row| row.settings_id.clone())).collect::<Vec<_>>();
    let by_id = rows.into_iter().map(|mut row| {
        let holder = row.parent_index.take().map(|holder| ids[holder].clone());
        (row.settings_id.clone(), (holder, row))
    });
    Ok(by_id.collect())
}

/// Whether the last sync knows the files as they are, whatever the order of a
/// store's instances. Of an instance that a push of named values made, it may
/// lack the `UniqueId` and what only folders have, which such a push does not
/// send, and any script may say that its source is in a file.
fn are_known([known, files]: &[ProjectSnapshot; 2]) -> Result<bool> {
    for path in known.entries.keys().chain(files.entries.keys()) {
        let [known, files] = [known, files].map(|side| side.entries.get(path));
        if known == files {
            continue;
        }
        if !is_store_path(path) || known.is_none() || files.is_none() {
            return Ok(false);
        }
        let (mut known, mut files) = (held_rows(known)?, held_rows(files)?);
        for (_, row) in known.values_mut().chain(files.values_mut()) {
            let marker = |source: &Value| source == EXTERNAL_SOURCE_MARKER;
            if row.properties.get("Source").is_some_and(marker) {
                row.properties.remove("Source");
            }
        }
        for (id, (_, row)) in &mut files {
            for name in ["UniqueId", FOLDER_ONLY] {
                if (known.get(id)).is_some_and(|(_, row)| !row.properties.contains_key(name)) {
                    row.properties.remove(name);
                }
            }
        }
        if known != files {
            return Ok(false);
        }
    }
    Ok(true)
}

fn sync_steps(root: &Path, seed: u64, log: &mut Vec<String>) -> Result<()> {
    let (mut rng, mut counter) = (Rng(seed), 0);
    let (mut sides, _selection) = synced_project(root, &mut rng, &mut counter)?;
    for step in 0..24 {
        let rng = &mut rng;
        let what = match rng.below(15) {
            kind @ 0..=5 => {
                let mut files = sides.files.clone();
                let op = match rng.below(6) {
                    0 => move_across(&mut files, rng),
                    _ => edit_freely(&mut files, rng, &mut counter, Side::Editor),
                };
                let Some(mut op) = op else { continue };
                let mut pushed = Pushed::new();
                if let Op::Add(id, node) = &mut op {
                    node.attributes.insert("Made".into(), format!("made {id}"));
                    files.nodes.insert(id.clone(), node.clone());
                }
                if matches!(op, Op::Rename(..) | Op::Move(..) | Op::Delete(_)) && kind > 3 {
                    pushed = push_after(&mut op, &mut files, &mut counter, rng);
                }
                if files == sides.files || !goes_together(&sides.common, &files, &sides.studio) {
                    continue;
                }
                let sent = sides.edit_files(&op, &pushed, files, (kind > 1, rng));
                let step = format!("{op:?}, then {pushed:?}");
                format!(
                    "files, sent {:?}: {step}",
                    sent.with_context(|| step.clone())?
                )
            }
            6 | 7 => {
                let mut studio = sides.studio.clone();
                let op = match rng.below(6) {
                    0 => move_across(&mut studio, rng),
                    _ => edit_freely(&mut studio, rng, &mut counter, Side::Studio),
                };
                let Some(op) = op else { continue };
                if !goes_together(&sides.common, &sides.files, &studio) {
                    continue;
                }
                sides.studio = studio;
                sides.baseline = None;
                format!("Studio: {op:?}")
            }
            8 => {
                let mut ids = sides.files.nodes.keys().cloned().collect::<Vec<_>>();
                ids.retain(|id| !id.starts_with(ROOT));
                let Some(id) = rng.pick(&ids) else { continue };
                let below = rng.below(2) == 0;
                let sent = sides.push_instance(&id, below)?;
                format!("push of {id}, below {below}: {sent}")
            }
            9 => {
                sides.pull(rng)?;
                "pull".into()
            }
            10 => {
                sides.push(rng)?;
                "push".into()
            }
            11..=13 => match sides.push_part(rng)? {
                Some(push) => push,
                None => continue,
            },
            _ => format!("undo: {}", sides.undo()?),
        };
        log.push(format!("{step}: {what}"));
        sides.check()?;
        if let Some(baseline) = &sides.baseline
            && sides.files == sides.studio
        {
            count(2);
            // An undo takes a service's folder along with its last script.
            let folders = SERVICES.map(|(_, service)| Path::new("src").join(service));
            let mut held = [baseline.clone(), capture_snapshot(root, &Sides::scopes())?];
            held.iter_mut()
                .for_each(|side| side.entries.retain(|path, _| !folders.contains(path)));
            let step = log.last().unwrap();
            ensure!(are_known(&held)?, "{step}: the last sync knows other files");
        }
    }
    Ok(())
}

/// The last sync is, at every instance and value, what both sides last held
/// alike by a command, whatever else either of them changed since: so a pull
/// and a push find exactly the values both changed to be decided. The files as
/// Studio holds them are known after most requests.
#[test]
fn seeded_syncs_keep_what_both_sides_last_held() {
    crate::tests::support::run_seeds_and(
        DEFAULT_SEEDS,
        &[
            90, 147, 4505, 4559, 995003702, 996020969, 998028104, 1000018722, 1022003934,
            1032002767,
        ],
        run_sync_seed,
    );
    let [lost, followed, alike] =
        (FOLLOWED.each_ref()).map(|count| count.load(std::sync::atomic::Ordering::Relaxed));
    assert!(
        lost > 0 && followed > lost * 4 && alike > 0,
        "{lost} {followed} {alike}"
    );
}

/// Studio's references follow an instance that a command moves, and so does what
/// both sides held of a store that its push leaves.
#[test]
fn what_a_push_leaves_refers_to_what_it_moved_by_its_new_place() -> Result<()> {
    in_project(|root| {
        let (mut sides, _selection) = synced_project(root, &mut Rng(0), &mut 0)?;
        let _command = context::run_as("mv");
        let tree = &sides.files;
        let alone = |id: &&String| {
            tree.service_of(id) == Some(SERVICE)
                && tree.nodes[*id].source.is_none()
                && tree.subtree(id) == [(*id).clone()]
        };
        let moved = tree.nodes.keys().rfind(alone).unwrap().clone();
        let (beside, holder) = (store_of(SERVICES[1].1), SERVICES[1].0);
        let mut files = tree.clone();
        let link = new_node("ObjectValue", holder.into(), 99, Some(moved.clone()));
        files.nodes.insert("link".into(), link);
        sides.write(files.clone())?;
        let hashes = sides.hashes()?;
        (sides.synced()?).remember(&Sides::scopes(), &[], &hashes, BTreeMap::new())?;
        sides.baseline = None;
        sides.note_sources();
        let link = |store: Option<&SnapshotEntry>| {
            let mut rows = settings_document(store)?.instances.into_iter();
            let mut link = (rows.find(|row| row.settings_id == "link")).context("no link")?;
            for id in ["settingsId", "debugId"] {
                link.properties["Value"].as_object_mut().unwrap().remove(id);
            }
            anyhow::Ok(link)
        };
        let beside_later = [root.join(&beside)];
        for (op, sends_link) in [
            (Op::Rename(moved.clone(), "Renamed".into()), false),
            (Op::Move(moved.clone(), ROOT.into()), false),
            (Op::Rename(moved, "Again".into()), true),
        ] {
            let before = link(sides.last_sync()?.entries.get(&beside))?;
            op.apply(&mut files);
            sides.write(files.clone())?;
            let mut args = sides.push_args();
            args.changed_paths = vec![store_of(SERVICE)];
            let later = beside_later.iter().filter(|_| sends_link);
            let later = later.map(PathBuf::as_path).collect::<Vec<_>>();
            args.sent_edit = SentEdit::of(&root.join(store_of(SERVICE)), &later);
            sides.sent(&args)?;
            let held = link(sides.last_sync()?.entries.get(&beside))?;
            let store = SnapshotEntry::file(fs::read(root.join(&beside))?);
            let file = link(Some(&store))?;
            assert_ne!(before, file, "{op:?}");
            assert_eq!(held, if sends_link { before } else { file }, "{op:?}");
        }
        Ok(())
    })
}

/// A command clears with its next push what names an instance that it removed:
/// both sides hold it until then, also beside work in the files.
#[test]
fn what_names_a_removed_instance_is_held_until_the_push_that_clears_it() -> Result<()> {
    in_project(|root| {
        let (mut sides, _selection) = synced_project(root, &mut Rng(0), &mut 0)?;
        let store = store_of(SERVICE);
        let node = |class, value: &str| new_node(class, ROOT.into(), 99, Some(value.into()));
        let mut files = sides.files.clone();
        (files.nodes).insert("work".into(), node("StringValue", "synced"));
        for (target, link, unsent) in [("one", "near", false), ("other", "far", true)] {
            files.nodes.insert(target.into(), node("StringValue", ""));
            files.nodes.insert(link.into(), node("ObjectValue", target));
            sides.write(files.clone())?;
            let hashes = sides.hashes()?;
            (sides.synced()?).remember(&Sides::scopes(), &[], &hashes, BTreeMap::new())?;
            if unsent {
                Op::Value("work".into(), "unsent".into()).apply(&mut files);
                sides.write(files.clone())?;
            }
            let held = |sides: &Sides| {
                let kept = sides.synced()?.kept(&store).context("no store")?;
                let rows = settings_document(Some(&SnapshotEntry::file(kept)))?.instances;
                let mut held = rows.into_iter().filter(|row| row.settings_id == link);
                held.next().context("no link")
            };
            let before = held(&sides)?;
            let _command = context::run_as("br");
            Op::Delete(target.into()).apply(&mut files);
            files.nodes.get_mut(link).unwrap().value = None;
            sides.write(files.clone())?;
            let at = root.join(&store);
            let edit = SentEdit::of(&at, &[&at]);
            let synced = sides.synced()?;
            let settled = settled_by_edit(&synced, root, (edit.as_ref(), None), BTreeMap::new())?;
            synced.advance(&[], &[], std::iter::empty(), settled.files)?;
            assert_eq!(held(&sides)?.properties, before.properties, "{unsent}");
        }
        Ok(())
    })
}

/// A command removes all that a script holds and makes another instance in it:
/// until its next push sends that, both sides hold the script without any, whose
/// file then stands elsewhere.
#[test]
fn a_script_holds_nothing_until_the_push_that_sends_what_it_holds() -> Result<()> {
    // The push comes after the one and stays away after the other.
    for seed in [0, 6] {
        in_project(|root| {
            let (mut sides, _selection) = synced_project(root, &mut Rng(0), &mut 0)?;
            let node = |class, parent: &str, number| new_node(class, parent.into(), number, None);
            let mut files = sides.files.clone();
            (files.nodes).insert("code".into(), node("ModuleScript", ROOT, 97));
            (files.nodes).insert("held".into(), node("Folder", "code", 98));
            sides.write(files.clone())?;
            let hashes = sides.hashes()?;
            (sides.synced()?).remember(&Sides::scopes(), &[], &hashes, BTreeMap::new())?;
            (sides.studio, sides.common) = (files.clone(), files.clone());
            sides.baseline = None;
            let _command = context::run_as("bs");
            let removal = Op::Delete("held".into());
            removal.apply(&mut files);
            (files.nodes).insert("new".into(), node("Folder", "code", 99));
            sides.write(files)?;
            sides.restructure(&removal, &vec![("new".into(), None)], &mut Rng(seed))?;
            sides.check()
        })?;
    }
    Ok(())
}

/// Studio lost an instance that a command renames, so the request for that did
/// nothing: the push of the value it gave another one says nothing of the name.
#[test]
fn a_push_leaves_out_what_the_request_before_did_not_find() -> Result<()> {
    in_project(|root| {
        let (mut sides, _selection) = synced_project(root, &mut Rng(0), &mut 0)?;
        let _command = context::run_as("bs");
        let tree = &sides.files;
        let alone = |id: &&String| {
            tree.service_of(id) == Some(SERVICE) && tree.subtree(id) == [(*id).clone()]
        };
        let lost = tree.nodes.keys().rfind(alone).unwrap().clone();
        let other = tree.nodes[&lost].parent.clone().unwrap();
        sides.studio.nodes.remove(&lost);
        sides.baseline = None;
        let mut files = sides.files.clone();
        Op::Rename(lost.clone(), "Renamed".into()).apply(&mut files);
        let value = Op::Attribute(other.clone(), "Sent".into(), Some("sent".into()));
        value.apply(&mut files);
        sides.write(files)?;
        let mut args = sides.push_args();
        args.changed_paths = vec![store_of(SERVICE)];
        args.sent_edit = SentEdit::of(&root.join(store_of(SERVICE)), &[]);
        let edit = args.sent_edit.as_mut().context("a history entry")?;
        edit.follows(&json!({ "missing": [lost] }));
        args.target_settings_ids = vec![other.clone()];
        args.exact_target_ids = true;
        args.edited_values = vec![EditedValues {
            names: ["@Sent".into()].into(),
            ids: vec![other],
        }];
        sides.sent(&args)?;
        value.apply(&mut sides.common);
        sides.check()
    })
}
