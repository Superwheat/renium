//! What both sides last held, over any order of edits in the files, of them
//! sent or not, of edits in Studio, of pulls, whole pushes and undos: the
//! project is on disk, and the real pull, history and row merges work on it.

use super::*;
use crate::app::context;
use crate::automation::reconcile::history::{keep_files, record_published_files, revert_sync};
use crate::cli::{BridgeConnectionArgs, ProjectSourceArgs};
use crate::editor::types::EditedValues;
use crate::snapshot::export::{collect_publish_hashes, is_store_path};
use crate::system::files::{OnDrop, sha256_hex, write_bytes_if_changed};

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

    fn hashes(&self) -> Result<BTreeMap<PathBuf, PublishEntryState>> {
        collect_publish_hashes(&self.root, &Self::scopes())
    }

    /// Writes the files as the running command leaves them.
    fn write(&mut self, files: Tree) -> Result<()> {
        let [before, after] = [&self.files, &files].map(|tree| project_snapshot(tree, None));
        let paths = (before.entries.keys().chain(after.entries.keys()))
            .filter(|path| before.entries.get(*path) != after.entries.get(*path))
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

    /// What `push_targeted` takes for the last sync once Studio took a push.
    fn sent(&self, args: &PushEditorChangesArgs) -> Result<()> {
        let partly_sent = (args.changed_paths.iter())
            .filter(|path| is_store_path(path))
            .cloned()
            .collect::<Vec<_>>();
        let sent = collect_publish_hashes(&self.root, &args.changed_paths)?;
        let edit = args.sent_edit.as_ref();
        let push = Some((args, &sent, partly_sent.as_slice()));
        let settled = settled_by_edit(&self.synced()?, &self.root, edit, push)?;
        self.synced()?
            .remember(&args.changed_paths, &partly_sent, &sent, settled)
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
            1000 + self.before.len() as u64,
            None,
        );
        match &gone {
            Some(id) => fs::remove_file(self.root.join(&paths[id]))?,
            None => {
                let file = format!("src/{SERVICE}/{}.luau", node.name);
                fs::write(self.root.join(file), node.source.as_ref().unwrap())?;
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
    /// command sends it. A rename, move or removal may come with the push of an
    /// instance, of the values that the command gave it.
    fn edit_files(
        &mut self,
        op: &Op,
        pushed: Option<(&str, Option<&Op>)>,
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
        let other = rng.below(4) == 0;
        if other {
            let chosen = [Some(id.as_str()), pushed.map(|(id, _)| id)];
            self.take_in(
                &mut files,
                &chosen.into_iter().flatten().collect::<Vec<_>>(),
                rng,
            )?;
        }
        self.write(files)?;
        if other {
            // An undo leaves the files of other programs alone.
            self.before.clear();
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
            Op::Rename(id, _) | Op::Move(id, _) | Op::Delete(id) if known(id) => {
                sides.iter_mut().for_each(|side| op.apply(side));
                None
            }
            Op::Rename(..) | Op::Move(..) | Op::Delete(_) => return Ok(false),
            Op::Source(id, _) if known(id) => {
                args.changed_paths = script(&self.files, id).into_iter().collect();
                sides.iter_mut().for_each(|side| op.apply(side));
                Some(None)
            }
            Op::Source(..) => return Ok(false),
            Op::Value(id, _) | Op::Attribute(id, ..) => {
                args.changed_paths = vec![self.store(id)];
                args.target_settings_ids = vec![id.clone()];
                let name = match op {
                    Op::Attribute(_, name, _) => format!("@{name}"),
                    _ => "Value".into(),
                };
                args.edited_values = vec![EditedValues {
                    names: [name].into(),
                    ids: vec![id.clone()],
                }];
                if known(id) {
                    sides.iter_mut().for_each(|side| op.apply(side));
                    Some(None)
                } else {
                    Some(Some(id))
                }
            }
            Op::Add(id, _) => {
                args.changed_paths = vec![self.store(id)];
                args.target_settings_ids = vec![id.clone()];
                args.exact_target_ids = false;
                Some(Some(id))
            }
        };
        if let Some(Some(id)) = whole {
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
        let pushed = pushed.filter(|(id, _)| {
            [&studio, &common].iter().all(|side| {
                side.nodes.contains_key(*id) && side.service_of(id) == self.files.service_of(id)
            })
        });
        if whole.is_some() {
            self.sent(&args)?;
        } else {
            let later = pushed.map(|(id, _)| self.root.join(self.store(id)));
            let later = later.iter().map(PathBuf::as_path).collect::<Vec<_>>();
            let edit = SentEdit::of(&store, &later);
            let edit = edit.as_ref();
            let settled = settled_by_edit(&self.synced()?, &self.root, edit, None)?;
            (self.synced()?).advance(&[], &[], std::iter::empty(), settled)?;
        }
        (self.studio, self.common) = (studio, common);
        let Some((id, op)) = pushed else {
            return Ok(true);
        };
        args = self.push_args();
        args.sent_edit = SentEdit::of(&store, &[]);
        args.changed_paths = vec![self.store(id)];
        args.target_settings_ids = vec![id.to_string()];
        args.exact_target_ids = true;
        let names = op.map(|op| match op {
            Op::Attribute(_, name, _) => format!("@{name}"),
            _ => "Value".into(),
        });
        args.edited_values = vec![EditedValues {
            names: names.into_iter().collect(),
            ids: vec![id.to_string()],
        }];
        if let Some(op) = op {
            op.apply(&mut self.studio);
            op.apply(&mut self.common);
        }
        self.sent(&args)?;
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
        let (last_sync, _) =
            file_edits::last_sync_of(&self.synced()?, sides, &differences, &|_| true)?;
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
        Ok(())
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
        for tree in [&self.files, &self.studio, &self.common] {
            let sources = tree.nodes.values().filter_map(|node| node.source.clone());
            (self.sources).extend(sources.map(|text| (sha256_hex(text.as_bytes()), text)));
        }
        let synced = self.synced()?;
        let mut last_sync = ProjectSnapshot::default();
        for (path, digest) in synced.hashes.iter() {
            let bytes = match is_store_path(path) {
                true => synced
                    .kept(path)
                    .context("a store of the last sync is lost")?,
                false => self.sources[digest].clone().into_bytes(),
            };
            (last_sync.entries).insert(path.clone(), SnapshotEntry::File(bytes));
        }
        let disk = capture_snapshot(&self.root, &Self::scopes())?;
        let sides = [
            ("the files", disk, &self.files),
            ("the last sync", last_sync, &self.common),
        ];
        for (what, found, expected) in sides {
            let tree = Tree::read(&found).map_err(|error| anyhow::anyhow!("{what}: {error}"))?;
            if let Some(difference) = tree.difference(expected) {
                bail!("{what}: {difference}");
            }
        }
        Ok(())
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

fn run_sync_seed(seed: u64, log: &mut Vec<String>) -> Result<(), String> {
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
    let folder = create_unique_directory(&target, "sync-sim-").unwrap();
    let _folder = OnDrop::new({
        let folder = folder.clone();
        move || _ = fs::remove_dir_all(folder)
    });
    sync_steps(&folder.join("project"), seed, log).map_err(|error| format!("{error:#}"))
}

fn sync_steps(root: &Path, seed: u64, log: &mut Vec<String>) -> Result<()> {
    let (mut rng, mut counter) = (Rng(seed), 0);
    let mut first = first_tree(&mut rng, &mut counter);
    let (root2, service) = SERVICES[1];
    let mut other = first.nodes[ROOT].clone();
    (other.name, other.class) = (service.into(), service.into());
    first.nodes.insert(root2.into(), other);
    for class in ["Folder", "ModuleScript", "StringValue"] {
        counter += 1;
        let node = new_node(class, root2.into(), counter, None);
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
    let _selection = context::select_automation_for_thread(None, project, None);
    config::try_load_project(None, Some(root))?;
    let mut sides = Sides {
        root: root.to_path_buf(),
        files: first.clone(),
        studio: first.clone(),
        common: first,
        before: Vec::new(),
        sources: HashMap::new(),
    };
    let scopes = Sides::scopes();
    (sides.synced()?).remember(&scopes, &[], &sides.hashes()?, BTreeMap::new())?;
    for step in 0..24 {
        let rng = &mut rng;
        let what = match rng.below(12) {
            kind @ 0..=5 => {
                let mut files = sides.files.clone();
                let op = match rng.below(6) {
                    0 => move_across(&mut files, rng),
                    _ => edit_freely(&mut files, rng, &mut counter, Side::Editor),
                };
                let Some(op) = op else { continue };
                let mut value = None;
                let mut pushed = None;
                if matches!(op, Op::Rename(..) | Op::Move(..) | Op::Delete(_)) && kind > 3 {
                    let mut ids = files.nodes.keys().cloned().collect::<Vec<_>>();
                    ids.retain(|id| !id.starts_with(ROOT));
                    // After a move to another service, only that one is pushed.
                    let moved = match &op {
                        Op::Move(id, _) => Some(id.clone()),
                        _ => None,
                    };
                    let crossed = moved.filter(|id| {
                        files.service_of(id) != sides.files.service_of(id) || rng.below(2) == 0
                    });
                    pushed = crossed.or_else(|| rng.pick(&ids));
                    value = (pushed.clone()).filter(|_| rng.below(2) == 0).map(|id| {
                        let value = format!("sent{step}");
                        Op::Attribute(id, "Sent".into(), Some(value))
                    });
                    value.iter().for_each(|value| value.apply(&mut files));
                }
                if files == sides.files || !goes_together(&sides.common, &files, &sides.studio) {
                    continue;
                }
                let pushed = pushed.as_deref().map(|id| (id, value.as_ref()));
                let sent = sides.edit_files(&op, pushed, files, (kind > 1, rng));
                format!("files, sent {:?}: {op:?}, then {pushed:?}", sent?)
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
            _ => format!("undo: {}", sides.undo()?),
        };
        log.push(format!("{step}: {what}"));
        sides.check()?;
    }
    Ok(())
}

/// The last sync is, at every instance and value, what both sides last held
/// alike by a command, whatever else either of them changed since: so a pull
/// and a push find exactly the values both changed to be decided.
#[test]
fn seeded_syncs_keep_what_both_sides_last_held() {
    run_seeds(DEFAULT_SEEDS, run_sync_seed);
}
