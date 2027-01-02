//! Seeded work of both sides while switches of Studio's panel hold edits back:
//! no command brings one into the files while its switch stays, takes it from
//! Studio or loses an edit of the files, and all of it comes once they change.

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

const SWITCHES: [[bool; 2]; 3] = [[true, false], [false, true], [true, true]];

struct Work<'a> {
    day: Day<'a>,
    rng: Rng,
    switches: [bool; 2],
    /// Marks of Studio's edits with the instance each was made at, and what
    /// held it back then.
    studio: BTreeMap<String, (String, Held)>,
    /// Those of the files' edits.
    files: BTreeMap<String, String>,
    made: usize,
    /// Whether something moved to another service since both were synced: a
    /// pull or push of one service leaves it in two until the other follows.
    crossed: bool,
    /// The same of the files.
    files_crossed: bool,
    /// The Live Sync that runs, with the files and Studio as it left them.
    live: Option<(String, ProjectSnapshot, Tree)>,
    /// Whether Live Sync hears of Studio's edits only what Studio's plugin tells.
    hears: bool,
    /// Whether it looks at what is held back beside that too, as it does before an
    /// edit that it sends.
    looks: Option<Rng>,
}

#[derive(Clone, Copy, PartialEq)]
enum Held {
    Value,
    BesideCode,
    Not,
}

/// A step of a Live Sync that runs.
const LIVE: &str = "live";

type FileRow = (String, SettingsBytecodeInstance);

/// The services that hold something in Studio.
const SERVICES: [&str; 2] = ["ReplicatedStorage", "ServerStorage"];

fn holds_code(tree: &Tree, id: &str) -> bool {
    (tree.subtree(id).iter()).any(|id| tree.nodes[id].source.is_some())
}

/// Whether `id` comes with code: new code comes with what stands below it.
fn comes_with_code(tree: &Tree, known: &BTreeSet<String>, id: &str) -> bool {
    let above = |id: &String| tree.nodes[id].parent.clone();
    let mut new = std::iter::successors(Some(id.to_string()), above);
    holds_code(tree, id)
        || new
            .by_ref()
            .take_while(|id| !known.contains(id))
            .any(|id| holds_code(tree, &id))
}

/// The files before a command, and what had code then on one of the sides.
struct Before {
    rows: Vec<FileRow>,
    code: BTreeSet<String>,
}

/// Whether Studio's plugin tells of what changed in `service` between two trees.
fn tells([was, now]: [&Tree; 2], service: &str, switches: [bool; 2]) -> bool {
    let ids = was.nodes.keys().chain(now.nodes.keys());
    ids.collect::<BTreeSet<_>>().into_iter().any(|id| {
        let [before, after] = [was, now].map(|tree| {
            let here = tree.service_of(id) == Some(service);
            tree.nodes.get(id).filter(|_| here)
        });
        let moved = match (before, after) {
            (Some(before), Some(after)) => {
                let place = |node: &Node| (node.name.clone(), node.parent.clone());
                before.source != after.source
                    || place(before) != place(after)
                    || before != after && !switches[0]
            }
            _ => before != after,
        };
        let at = if after.is_some() { now } else { was };
        moved && (!switches[1] || holds_code(at, id))
    })
}

impl<'a> Work<'a> {
    fn of(day: Day<'a>, rng: Rng, switches: [bool; 2]) -> Self {
        Self {
            day,
            rng,
            switches,
            studio: BTreeMap::new(),
            files: BTreeMap::new(),
            made: 0,
            crossed: false,
            files_crossed: false,
            live: None,
            hears: false,
            looks: None,
        }
    }

    fn mark(&mut self, of: &str) -> String {
        self.made += 1;
        format!("{of}{}", self.made)
    }

    fn rows(&self) -> Result<Vec<FileRow>> {
        let mut rows = Vec::new();
        let there = self.day.stores()?;
        for (service, [store, _]) in self.day.scopes.iter() {
            if there.contains(store) {
                let store = SettingsBytecode::read_file(&self.day.root.join(store))?;
                rows.extend((store.instances.iter()).map(|row| (service.clone(), row.clone())));
            }
        }
        Ok(rows)
    }

    /// The instance of Studio that a row of the files is.
    fn studio_id(&self, row: &SettingsBytecodeInstance) -> Option<String> {
        let own = row.properties.get("UniqueId")?;
        let studio = self.day.studio.borrow();
        (studio.nodes.keys())
            .find(|id| super::super::super::sim::unique_id(id) == *own)
            .cloned()
    }

    /// What is a script in the files or at the last sync or has one below it
    /// there.
    fn with_code_in_files(&self) -> Result<BTreeSet<String>> {
        let mut found = BTreeSet::new();
        let state = pair_state(self.day.context, self.day.bridge)?.state;
        let last = super::super::super::types::last_synced_files(&state);
        let there = self.day.stores()?;
        for [store, _] in self.day.scopes.values() {
            let files = there.contains(store);
            let files = files.then(|| SettingsBytecode::read_file(&self.day.root.join(store)));
            let synced = last.as_ref().and_then(|last| last.kept(store));
            let synced = synced.map(|bytes| decode_settings_bytecode(&bytes));
            for rows in files.into_iter().chain(synced) {
                let rows = rows?.instances;
                for (at, row) in rows.iter().enumerate() {
                    if is_lua_source_class(&row.class_name) {
                        let above = |at: &usize| rows[*at].parent_index;
                        let with_it = std::iter::successors(Some(at), above);
                        found.extend(with_it.filter_map(|at| self.studio_id(&rows[at])));
                    }
                }
            }
        }
        Ok(found)
    }

    fn before(&self) -> Result<Before> {
        let rows = self.rows()?;
        let known = rows.iter().filter_map(|(_, row)| self.studio_id(row));
        let known = known.collect::<BTreeSet<_>>();
        let mut code = self.with_code_in_files()?;
        let tree = self.day.studio.borrow();
        let ids = tree.nodes.keys().cloned();
        code.extend(ids.filter(|id| comes_with_code(&tree, &known, id)));
        drop(tree);
        Ok(Before { rows, code })
    }

    fn edit_studio(&mut self) -> Result<String> {
        let known = (self.rows()?.iter())
            .filter_map(|(_, row)| self.studio_id(row))
            .collect::<BTreeSet<_>>();
        let had_code = self.with_code_in_files()?;
        let tree = self.day.studio.borrow().clone();
        let ids = (tree.nodes.keys())
            .filter(|id| tree.nodes[*id].parent.is_some())
            .cloned()
            .collect::<Vec<_>>();
        let Some(id) = self.rng.pick(&ids) else {
            return Ok("nothing".into());
        };
        let all = tree.nodes.keys().cloned().collect::<Vec<_>>();
        let is_code = holds_code(&tree, &id) || had_code.contains(&id);
        let held = |value: bool| match (value, is_code) {
            _ if !known.contains(&id) => Held::Not,
            (true, _) if self.switches[0] => Held::Value,
            (_, false) if self.switches[1] => Held::BesideCode,
            _ => Held::Not,
        };
        let (of_value, of_place) = (held(true), held(false));
        let op = self.rng.below(10);
        let mark = self.mark("S");
        let into = self.rng.pick(&all).context("no instance")?;
        let mut studio = tree.clone();
        let told = match op {
            0..=2 => {
                let node = studio.nodes.get_mut(&id).unwrap();
                let name = format!("Own{}", self.made % 3);
                if let Some(before) = node.attributes.insert(name, mark.clone()) {
                    self.studio.remove(&before);
                }
                self.studio.insert(mark.clone(), (id.clone(), of_value));
                format!("{id} gets {mark}, {}", node.name)
            }
            3 if tree.nodes[&id].source.is_some() => {
                let node = studio.nodes.get_mut(&id).unwrap();
                let source = node.source.as_mut().unwrap();
                *source = format!("-- {mark}\n{source}");
                self.studio
                    .insert(format!("-- {mark}"), (id.clone(), Held::Not));
                format!("{id} gets a line {mark}")
            }
            4 => {
                let node = studio.nodes.get_mut(&id).unwrap();
                self.studio.remove(&node.name);
                self.files.remove(&node.name);
                node.name = mark.clone();
                self.studio.insert(mark.clone(), (id.clone(), of_place));
                format!("{id} is named {mark}")
            }
            5 | 6 => {
                let class = ["Folder", "StringValue", "ModuleScript"][self.rng.below(3)];
                let new = format!("n{}", self.made);
                let node = Node {
                    name: mark.clone(),
                    class: class.into(),
                    parent: Some(into.clone()),
                    source: (class == "ModuleScript").then(|| format!("-- {mark}\n-- {new}\n")),
                    value: (class == "StringValue").then(|| format!("V{new}")),
                    attributes: BTreeMap::new(),
                };
                studio.nodes.insert(new.clone(), node);
                // New code comes with all it holds.
                let beside_code = self.switches[1] && known.contains(&into);
                let held = match beside_code && class != "ModuleScript" {
                    true => Held::BesideCode,
                    false => Held::Not,
                };
                self.studio.insert(mark.clone(), (new.clone(), held));
                format!("new {class} {mark} ({new}) in {into}")
            }
            7 | 8 if !tree.subtree(&id).contains(&into) => {
                self.crossed |= tree.service_of(&id) != tree.service_of(&into);
                studio.nodes.get_mut(&id).unwrap().parent = Some(into.clone());
                format!("{id} moves into {into}")
            }
            9 => {
                let gone = tree.subtree(&id);
                for id in &gone {
                    studio.nodes.remove(id);
                }
                let mut left = tree.clone();
                left.nodes.retain(|id, _| gone.contains(id));
                let marks = studio_marks(&left);
                (self.studio)
                    .retain(|mark, (at, _)| !gone.contains(at) && !marks.contains_key(mark));
                (self.files).retain(|mark, at| !gone.contains(at) && !marks.contains_key(mark));
                format!("{id} goes with {gone:?}")
            }
            _ => return Ok("nothing".into()),
        };
        *self.day.studio.borrow_mut() = studio;
        Ok(format!("Studio: {told}"))
    }

    fn edit_files(&mut self) -> Result<String> {
        let rows = self.rows()?;
        let rows = (rows.into_iter())
            .filter(|(_, row)| row.parent_index.is_some())
            .filter_map(|(service, row)| Some((service, self.studio_id(&row)?, row)))
            .collect::<Vec<_>>();
        let op = self.rng.below(12);
        if op < 2 {
            let service = SERVICES[self.rng.below(2)];
            let mark = self.mark("F");
            let folder = self.day.root.join(&self.day.scopes[service][1]);
            fs::create_dir_all(&folder)?;
            fs::write(folder.join(format!("{mark}.luau")), format!("-- {mark}\n"))?;
            self.files.insert(mark.clone(), String::new());
            self.files.insert(format!("-- {mark}"), String::new());
            return Ok(format!("files: new script {mark}"));
        }
        let Some((service, id, row)) = self.rng.pick(&rows) else {
            return Ok("files: nothing".into());
        };
        let mark = self.mark("F");
        let told = match op {
            2 => {
                let class = ["Folder", "StringValue"][self.rng.below(2)];
                self.day.edit_row(json!({
                    "op": "add", "service": service, "parent": row.settings_id,
                    "name": mark, "class": class, "id": format!("made:{mark}"),
                }))?;
                self.files.insert(mark.clone(), String::new());
                Some(format!("new {class} {mark} in {} ({id})", row.name))
            }
            3 => {
                self.day.edit_row(json!({
                    "op": "rename", "service": service, "path": row.settings_id, "name": mark,
                }))?;
                self.studio.remove(&row.name);
                self.files.remove(&row.name);
                self.files.insert(mark.clone(), id.clone());
                Some(format!("{} ({id}) is named {mark}", row.name))
            }
            4 => {
                let (to, into_id, into) = self.rng.pick(&rows).context("no row")?;
                let is_below = {
                    let store = self.day.root.join(&self.day.scopes[&to][0]);
                    let held = SettingsBytecode::read_file(&store)?.instances;
                    let at = held
                        .iter()
                        .position(|row| row.settings_id == into.settings_id);
                    let above = |at: &usize| held[*at].parent_index;
                    let mut above = std::iter::successors(at, above);
                    to == service && above.any(|at| held[at].settings_id == row.settings_id)
                };
                if is_below {
                    return Ok("files: nothing".into());
                }
                self.files_crossed |= to != service;
                let from = [&*service, &*to];
                self.day
                    .move_row(&row.settings_id, from, &into.settings_id)?;
                Some(format!(
                    "{} ({id}) moves into {} ({into_id})",
                    row.name, into.name
                ))
            }
            5 => {
                let [had, _] = self.day.marks()?;
                self.day.edit_row(json!({
                    "op": "remove", "service": service, "path": row.settings_id,
                }))?;
                let [left, _] = self.day.marks()?;
                self.files.retain(|mark, _| left.contains_key(mark));
                (self.studio).retain(|mark, _| left.contains_key(mark) || !had.contains_key(mark));
                Some(format!("{} ({id}) goes", row.name))
            }
            _ => None,
        };
        if let Some(told) = told {
            return Ok(format!("files: {told}"));
        }
        let name = format!("Mine{}", self.made);
        self.day.edit_row(json!({
            "op": "set", "service": service, "path": row.settings_id,
            "attributes": {name: mark},
        }))?;
        self.files.insert(mark.clone(), id.clone());
        Ok(format!("files: {} ({id}) gets {mark}", row.name))
    }

    /// Gives an instance of the files a value that Studio does not keep.
    fn limit_files(&mut self, rng: &mut Rng) -> Result<String> {
        let rows = self.rows()?;
        let rows = rows
            .into_iter()
            .filter(|(_, row)| row.parent_index.is_some());
        let Some((service, row)) = rng.pick(&rows.collect::<Vec<_>>()) else {
            return Ok("files: no value".into());
        };
        self.made += 1;
        let value = format!("over{}", self.made);
        self.day.edit_row(json!({
            "op": "set", "service": service, "path": row.settings_id,
            "attributes": {LIMITED: value},
        }))?;
        Ok(format!(
            "files: {} gets {value}, which Studio does not keep",
            row.name
        ))
    }

    /// What a command may not do, beside what it was to do.
    fn check(&mut self, before: &Before, sent: bool) -> Result<()> {
        let [files, studio] = self.day.marks()?;
        let tree = self.day.studio.borrow().clone();
        let known = (before.rows.iter()).filter_map(|(_, row)| self.studio_id(row));
        let known = known.collect::<BTreeSet<_>>();
        if let Err(error) = Tree::read(&self.day.files()?) {
            let file = error.rsplit(['/', '\\']).next();
            let is_new = (self.files.keys()).any(|mark| file == Some(&*format!("{mark}.luau")));
            anyhow::ensure!(is_new && !sent, "the files: {error}");
        }
        for (mark, (id, held)) in &mut self.studio {
            anyhow::ensure!(studio.contains_key(mark), "Studio lost its {mark} at {id}");
            // One that the files no longer had comes back with all it holds.
            if *held == Held::Value && !known.contains(id) && files.contains_key(mark) {
                *held = Held::Not;
            }
            let is_held = match held {
                Held::Value => self.switches[0],
                Held::BesideCode => {
                    let holder = (tree.nodes.iter()).find(|(_, node)| {
                        node.name == *mark || node.attributes.values().any(|held| held == mark)
                    });
                    // What came while a script stood below it stays there.
                    if holder.is_some_and(|(id, _)| {
                        comes_with_code(&tree, &known, id)
                            || before.code.contains(id) && files.contains_key(mark)
                    }) {
                        *held = Held::Not;
                    }
                    self.switches[1] && *held == Held::BesideCode
                }
                Held::Not => false,
            };
            anyhow::ensure!(
                !is_held || !files.contains_key(mark),
                "{mark} at {id} came into the files"
            );
        }
        for (mark, id) in &self.files {
            anyhow::ensure!(files.contains_key(mark), "the files lost {mark} at {id}");
            anyhow::ensure!(
                !sent || studio.contains_key(mark),
                "{mark} at {id} was not sent"
            );
        }
        let rows = self.rows()?;
        let now = (rows.iter()).filter_map(|(_, row)| self.studio_id(row));
        let now = now.collect::<BTreeSet<_>>();
        // One that a push made anew in Studio has another UniqueId then.
        let is_left = |id: &str| rows.iter().any(|(_, row)| row.settings_id == id);
        for (_, row) in &before.rows {
            if let Some(id) = self.studio_id(row) {
                let is_left = now.contains(&id) || is_left(&row.settings_id);
                anyhow::ensure!(is_left, "the files lost {} ({id})", row.name);
            }
        }
        Ok(())
    }

    /// Runs a command and says whether it sent all edits of the files; `None`
    /// where there is something to decide.
    fn attempt(&mut self, command: &str) -> Result<Option<bool>> {
        if command == LIVE {
            return self.step_live();
        }
        self.live = None;
        if command != "lon" {
            let answer = self.day.run(command)?;
            let waits = answer.contains("\"ok\":false") || answer.contains("conflict");
            return Ok((!waits).then_some(command == "ps"));
        }
        if !self.day.tracker.lock_recover().proves {
            (self.day.bridge.verified_full_pushes.lock_recover()).clear();
        }
        let _lease = self.day.bridge.activate_request_lease(Arc::new(
            crate::studio::bridge::BridgeRequestLease::new("push-fixture".into()),
        ))?;
        self.day.arm();
        let setup = self.day.start(writing_pair())?;
        if setup.error.is_some() {
            return Ok(None);
        }
        self.leave_live(setup.key.clone())?;
        Ok(Some(true))
    }

    fn leave_live(&mut self, key: String) -> Result<()> {
        let studio = self.day.studio.borrow().clone();
        self.live = Some((key, self.day.files()?, studio));
        Ok(())
    }

    /// A step of the Live Sync that runs: it takes what Studio changed, sends
    /// what the files did, and compares both where both did something.
    fn step_live(&mut self) -> Result<Option<bool>> {
        let (key, files, studio) = self.live.take().context("no Live Sync runs")?;
        let now = self.day.files()?;
        let changed = files.unlike(&now).filter(|path| {
            let at = |side: &ProjectSnapshot| {
                matches!(side.entries.get(*path), Some(SnapshotEntry::File(_)))
            };
            at(&files) || at(&now)
        });
        let changed = changed.map(|path| self.day.root.join(path));
        let changed = changed.collect::<Vec<_>>();
        let there = self.day.studio.borrow().clone();
        let of = |tree: &Tree, service: &str| {
            let nodes = tree.nodes.iter();
            let nodes = nodes.filter(|(id, _)| tree.service_of(id) == Some(service));
            nodes
                .map(|(id, node)| (id.clone(), node.clone()))
                .collect::<BTreeMap<_, _>>()
        };
        let services = SERVICES.iter().filter(|service| match self.hears {
            true => tells([&studio, &there], service, self.switches),
            false => of(&studio, service) != of(&there, service),
        });
        let services = services.map(|service| service.to_string());
        let services = services.collect::<Vec<_>>();
        let looks = (self.looks.as_mut()).is_some_and(|rng| rng.below(2) == 0);
        if looks && services.is_empty() {
            let day = &self.day;
            day.arm();
            (day.coordinator).hold_last_sync(day.context, &key, day.bridge, (None, true, None))?;
        }
        let sent = match (services.is_empty(), changed.is_empty()) {
            (true, true) => Some(false),
            (true, false) => push_live(&self.day, &key, &changed)?
                .is_none()
                .then_some(true),
            (false, true) => {
                let mut still = services.iter();
                let still = still.all(|service| studio.places_as(&there, service));
                self.pull_live(&key, (&services, !still))?;
                Some(false)
            }
            (false, false) => {
                let day = &self.day;
                let _lease = day.bridge.activate_request_lease(Arc::new(
                    crate::studio::bridge::BridgeRequestLease::new("push-fixture".into()),
                ))?;
                day.arm();
                let setup = (day.coordinator).reconcile_current(day.context, day.bridge)?;
                setup.error.is_none().then_some(true)
            }
        };
        if sent.is_some() {
            self.leave_live(key)?;
        }
        Ok(sent)
    }

    fn pull_live(&self, key: &str, (services, paths_moved): (&[String], bool)) -> Result<()> {
        let day = &self.day;
        day.arm();
        let told = json!({
            "syncbackProperties": !self.switches[0],
            "onlyCodeMode": self.switches[1],
        });
        let mut args = automation_pull_args(day.context, &json!({}))?;
        let last = pair_state(day.context, day.bridge)?;
        let held = Arc::new(std::sync::OnceLock::from(HeldBack::told(&told)));
        let unkept = crate::automation::reconcile::unkept_path(&day.root, key);
        let guard = import_guard(&day.root)?.of_live_sync(unkept);
        args.guard = Some(guard.holding_back(held, last.state.clone()));
        args.pair_state = Some(last);
        let info = day
            .bridge
            .cached_bridge_info_for_target(BridgeTarget::Edit)?;
        let changes = LiveChanges {
            services,
            paths_moved,
        };
        let session = (day.context, key);
        let (mut published, _) =
            (day.coordinator).pull_live_changes(session, day.bridge, &info, &mut args, &changes)?;
        let pulled = published.take_pulled();
        (day.coordinator).advance_pulled_baseline(day.context, day.bridge, key, pulled)?;
        Ok(())
    }
}

/// Answers whether the work of a seed went to its end, or to a decision.
fn run(seed: u64, log: &mut Vec<String>, [limited, hears]: [bool; 2]) -> Result<bool> {
    let mut limits = Rng(seed.wrapping_mul(0xd134_2543_de82_ef95) | 1);
    let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let fixture = day_fixture()?;
    let classes = ["Folder", "Folder", "StringValue", "ModuleScript"];
    let (mut names, mut above) = (Vec::new(), vec!["root".to_string(), "root2".into()]);
    for at in 0..5 + rng.below(6) {
        let parent = above[rng.below(above.len())].clone();
        let id = format!("a{at}");
        names.push((id.clone(), format!("A{at}"), classes[rng.below(4)], parent));
        above.push(id);
    }
    let below = (names.iter()).map(|(id, name, class, parent)| (&**id, &**name, *class, &**parent));
    let day = day_of(&fixture, &below.collect::<Vec<_>>())?;
    log.push(format!("{names:?}"));
    let sets = std::env::var_os("RENIUM_SIM_PLAIN").is_none();
    let switches = SWITCHES[rng.below(3)].map(|set| set && sets);
    let mut work = Work::of(day, rng, switches);
    work.hears = hears;
    work.looks = hears.then(|| Rng(seed.wrapping_mul(0xa076_1d64_78bd_642f) | 1));
    work.day.tracker.lock_recover().renumbers = work.rng.below(2) == 0;
    work.day.run("lon")?;
    if work.rng.below(2) == 0 {
        log.push("known".into());
        work.day.run(KNOWN)?;
    }
    work.day.tracker.lock_recover().switches = switches;
    log.push(format!("switches {switches:?}"));
    let commands = [
        "pl",
        "pl",
        "pl ReplicatedStorage",
        "pl ServerStorage",
        "ps",
        "ps -s ReplicatedStorage",
        "ps -s ServerStorage",
        "lon",
        "lon",
    ];
    for _ in 0..4 + work.rng.below(5) {
        for _ in 0..work.rng.below(4) {
            let told = work.edit_studio()?;
            log.push(told);
        }
        for _ in 0..work.rng.below(3) {
            let told = work.edit_files()?;
            log.push(told);
        }
        if limited && limits.below(2) == 0 {
            let told = work.limit_files(&mut limits)?;
            log.push(told);
        }
        let mut command = commands[work.rng.below(commands.len())];
        if work.live.is_some() && work.rng.below(4) != 0 {
            command = LIVE;
        }
        if work.crossed || work.files_crossed {
            command = command.split(' ').next().unwrap_or(command);
        }
        work.crossed &= switches[1] || command.starts_with("ps") || command == LIVE;
        work.crossed |= work.files_crossed;
        work.files_crossed &= command == "pl";
        log.push(command.into());
        work.day.counter = work.rng.below(12) as u64;
        let before = work.before()?;
        let Some(is_sent) = (work.attempt(command)).with_context(|| command.to_string())? else {
            return Ok(false);
        };
        work.check(&before, is_sent)
            .with_context(|| format!("after {command}"))?;
    }
    work.switches = [false; 2];
    work.day.tracker.lock_recover().switches = [false; 2];
    log.push("no switch".into());
    for command in ["pl", "ps", "pl"] {
        let before = work.before()?;
        if work.attempt(command)?.is_none() {
            return Ok(false);
        }
        work.check(&before, command == "ps")
            .with_context(|| format!("at last after {command}"))?;
    }
    let [files, studio] = work.day.stand()?;
    anyhow::ensure!(
        files == studio,
        "the files have {files:?}\nStudio {studio:?}"
    );
    let [files, _] = work.day.marks()?;
    for mark in work.studio.keys() {
        anyhow::ensure!(files.contains_key(mark), "{mark} did not come");
    }
    Ok(true)
}

#[test]
fn seeded_work_beside_the_switches_of_the_panel_stays_where_it_belongs() {
    run_all([false, false]);
}

#[test]
fn seeded_work_beside_the_switches_stays_while_live_sync_hears_less_of_it() {
    run_all([false, true]);
}

#[test]
fn seeded_work_beside_the_switches_and_values_studio_does_not_keep_stays_too() {
    run_all([true, false]);
}

fn run_all(how: [bool; 2]) {
    let decided = AtomicUsize::new(0);
    // Each of these lost something of Studio's or had it twice once.
    let named = [
        120_744,
        120_766,
        160_028,
        160_914,
        160_921,
        170_570,
        304_471,
        412_128,
        416_924,
        417_433,
        418_540,
        428_424,
        429_415,
        434_747,
        435_087,
        445_176,
        462_669,
        485_616,
        489_759,
        500_324,
        502_824,
        509_279,
        514_828,
        407_591,
        460_315,
        462_794,
        467_461,
        482_583,
        483_764,
        484_294,
        501_102,
        505_994,
        515_395,
        519_567,
        603_389,
        605_553,
        609_673,
        616_701,
        620_586,
        494_948,
        506_281,
        3_500_000_965,
        3_500_001_641,
    ];
    let seeds = run_seeds_and(120, &named, |seed, log| {
        let ended = run(seed, log, how);
        let ended = ended.map_err(|error| format!("{}\n{}", log.join("\n"), told(&error)))?;
        decided.fetch_add(usize::from(!ended), Ordering::Relaxed);
        Ok(())
    });
    let decided = decided.into_inner() as u64;
    eprintln!("{decided} of {seeds} ended at a decision");
    // Values that Studio does not keep take one often, with a switch or without.
    let few = how[0] || seeds < 30 || decided * 3 < seeds * 2;
    assert!(few, "{decided} of {seeds}");
}

#[test]
fn only_code_mode_leaves_out_what_is_new_in_a_service_without_a_script() -> Result<()> {
    let mut checks = Cases::default();
    for with_script in [false, true] {
        for takes in TAKES {
            checks.add(move |wrong| {
                let fixture = day_fixture()?;
                let mut below = vec![("code", "Code", "ModuleScript", "root")];
                if with_script {
                    below.push(("other", "Other", "ModuleScript", "root2"));
                }
                let mut day = day_of(&fixture, &below)?;
                let had = day.root.join(&day.scopes["ServerStorage"][0]).is_file();
                let what = format!("a script {with_script}, a store {had}, {takes:?}");
                day.tracker.lock_recover().switches = [false, true];
                {
                    let mut studio = day.studio.borrow_mut();
                    let mut node = studio.nodes["code"].clone();
                    (node.name, node.class, node.source) = ("Alone".into(), "Folder".into(), None);
                    node.parent = Some("root2".into());
                    studio.nodes.insert("alone".into(), node);
                    studio.nodes.get_mut("code").unwrap().source = Some("return 'new'\n".into());
                }
                for command in takes {
                    if let Err(error) = day.run(command) {
                        wrong.push(format!("{what} {command}: {error:#}"));
                        break;
                    }
                    if day.stand()?[0].contains("ServerStorage/Alone") {
                        wrong.push(format!("{what} {command}: came"));
                        break;
                    }
                }
                Ok(())
            });
        }
    }
    checks.run()
}

#[test]
fn only_code_mode_takes_what_moves_to_another_service_with_its_script() -> Result<()> {
    let mut checks = Cases::default();
    for takes in TAKES {
        checks.add(move |wrong| {
            let fixture = day_fixture()?;
            let below = [
                ("kit", "Kit", "Folder", "root"),
                ("code", "Code", "ModuleScript", "kit"),
                ("deco", "Deco", "Folder", "kit"),
                ("other", "Other", "ModuleScript", "root2"),
            ];
            let mut day = day_of(&fixture, &below)?;
            day.tracker.lock_recover().switches = [false, true];
            (day.studio.borrow_mut().nodes.get_mut("kit").unwrap()).parent = Some("root2".into());
            for command in takes {
                if let Err(error) = day.run(command) {
                    wrong.push(format!("{takes:?} {command}: {error:#}"));
                    break;
                }
            }
            let [files, studio] = day.stand()?;
            if files != studio {
                wrong.push(format!("{takes:?}: {files:?}, Studio {studio:?}"));
            }
            Ok(())
        });
    }
    checks.run()
}

#[test]
fn only_code_mode_leaves_nothing_in_the_service_it_moved_from_once_both_are_read() -> Result<()> {
    let mut checks = Cases::default();
    let takes: [&[&str]; 5] = [
        &["pl ReplicatedStorage", "pl"],
        &["pl ReplicatedStorage", "pl ServerStorage"],
        &["pl ReplicatedStorage", "lon"],
        &["pl ReplicatedStorage", "ps", "pl"],
        &["pl ReplicatedStorage", "ps", "lon"],
    ];
    for first in ["pl", "lon"] {
        for takes in takes {
            checks.add(move |wrong| {
                let fixture = day_fixture()?;
                let below = [
                    ("deco", "Deco", "Folder", "root2"),
                    ("leaf", "Leaf", "Folder", "deco"),
                    ("code", "Code", "ModuleScript", "root"),
                    ("other", "Other", "ModuleScript", "root2"),
                ];
                let mut day = day_of(&fixture, &below)?;
                day.tracker.lock_recover().switches = [false, true];
                (day.studio.borrow_mut().nodes.get_mut("deco").unwrap()).parent =
                    Some("root".into());
                day.run(first)?;
                let code = Node {
                    parent: Some("deco".into()),
                    name: "New".into(),
                    ..day.studio.borrow().nodes["code"].clone()
                };
                day.studio.borrow_mut().nodes.insert("new".into(), code);
                for command in takes {
                    if let Err(error) = day.run(command) {
                        wrong.push(format!("{first} {takes:?} {command}: {error:#}"));
                        break;
                    }
                }
                let [files, studio] = day.stand()?;
                if files != studio {
                    wrong.push(format!("{first} {takes:?}: {files:?}, Studio {studio:?}"));
                }
                Ok(())
            });
        }
    }
    checks.run()
}

#[test]
fn what_the_files_made_goes_with_the_script_that_studio_put_below_it_elsewhere() -> Result<()> {
    let mut checks = Cases::default();
    for switches in [[false, true], [true, true]] {
        let before: [&[&str]; 3] = [&["lon"], &["lon", "pl"], &["pl", "lon"]];
        for (before, takes) in
            (before.into_iter()).flat_map(|before| [(before, "pl"), (before, "lon")])
        {
            checks.add(move |wrong| {
                let fixture = day_fixture()?;
                let below = [
                    ("box", "Box", "Folder", "root2"),
                    ("code", "Code", "ModuleScript", "root"),
                ];
                let mut day = day_of(&fixture, &below)?;
                day.tracker.lock_recover().switches = switches;
                day.edit_row(json!({
                    "op": "add", "service": "ServerStorage", "parent": "box",
                    "name": "Made", "class": "Folder", "id": "made",
                }))?;
                day.run("ps")?;
                let made = (day.studio.borrow().nodes.iter())
                    .find(|(_, node)| node.name == "Made")
                    .map(|(id, _)| id.clone())
                    .context("Studio did not get it")?;
                (day.studio.borrow_mut().nodes.get_mut(&made).unwrap()).parent =
                    Some("root".into());
                day.tracker.lock_recover().checkpoint = true;
                for command in before {
                    day.run(command)?;
                }
                let code = Node {
                    parent: Some(made),
                    name: "New".into(),
                    ..day.studio.borrow().nodes["code"].clone()
                };
                day.studio.borrow_mut().nodes.insert("new".into(), code);
                let took = day.run(takes);
                let [files, studio] = day.stand()?;
                if files != studio || took.is_err() {
                    wrong.push(format!(
                        "{switches:?} {before:?} {takes}: {took:?} {files:?}, Studio {studio:?}"
                    ));
                }
                Ok(())
            });
        }
    }
    checks.run()
}

#[test]
fn what_only_code_mode_left_behind_goes_once_a_script_comes_below_it() -> Result<()> {
    let below = [
        ("deco", "Deco", "Folder", "root2"),
        ("box", "Box", "Folder", "root2"),
        ("kit", "Kit", "Folder", "root"),
        ("code", "Code", "ModuleScript", "root"),
    ];
    let moves = |day: &mut Day<'_>| {
        let mut studio = day.studio.borrow_mut();
        studio.nodes.get_mut("deco").context("no deco")?.parent = Some("root".into());
        Ok(())
    };
    let comes = |day: &mut Day<'_>| {
        let mut studio = day.studio.borrow_mut();
        studio.nodes.get_mut("code").context("no code")?.parent = Some("deco".into());
        Ok(())
    };
    let edits = |day: &mut Day<'_>| {
        day.edit_row(json!({
            "op": "set", "service": "ReplicatedStorage", "path": "kit",
            "attributes": {"Mine": "files"},
        }))
    };
    let edits_there = |day: &mut Day<'_>| {
        day.edit_row(json!({
            "op": "set", "service": "ServerStorage", "path": "box",
            "attributes": {"Mine": "files"},
        }))
    };
    let adds_there = |day: &mut Day<'_>| {
        day.edit_row(json!({
            "op": "add", "service": "ServerStorage", "parent": "box",
            "name": "Mine", "class": "Folder",
        }))
    };
    let steps: [&[Step<'_>]; 12] = [
        &[("pl", &moves), ("pl", &comes)],
        &[("pl", &moves), ("ps", &edits), ("pl", &comes)],
        &[("pl", &moves), ("pl", &code_changes), ("pl", &comes)],
        &[("lon", &moves), ("pl", &comes)],
        &[("lon", &moves), (LIVE, &comes)],
        &[("lon", &moves), (LIVE, &code_changes), (LIVE, &comes)],
        &[("lon", &moves), (LIVE, &edits_there), (LIVE, &comes)],
        &[("lon", &moves), (LIVE, &adds_there), (LIVE, &comes)],
        &[("pl", &moves), ("ps", &edits_there), ("pl", &comes)],
        &[("pl", &moves), ("ps", &adds_there), ("pl", &comes)],
        &[("pl", &moves), ("lon", &edits_there), (LIVE, &comes)],
        &[("pl", &moves), ("lon", &adds_there), (LIVE, &comes)],
    ];
    let mut checks = Cases::default();
    let none = |_: &mut Day<'_>| Ok(());
    let heard: [&[Step<'_>]; 6] = [
        &[("lon", &none), (LIVE, &moves), (LIVE, &comes)],
        &[
            ("lon", &none),
            (LIVE, &moves),
            (LIVE, &edits),
            (LIVE, &comes),
        ],
        &[
            ("lon", &none),
            (LIVE, &moves),
            (LIVE, &edits_there),
            (LIVE, &comes),
        ],
        &[
            ("lon", &none),
            (LIVE, &moves),
            (LIVE, &adds_there),
            (LIVE, &comes),
        ],
        &[("lon", &moves), (LIVE, &edits), (LIVE, &comes)],
        &[
            ("lon", &none),
            (LIVE, &moves),
            (LIVE, &edits),
            ("pl", &comes),
        ],
    ];
    for known in [false, true] {
        for (at, steps) in heard.iter().enumerate() {
            checks.add(move |_| {
                let what = format!("known {known}, heard {at}");
                let ended = in_only_code_mode_of(known, &below, steps, true);
                let [files, studio] = ended.with_context(|| what.clone())?;
                assert_eq!(files, studio, "{what}");
                Ok(())
            });
        }
        for (at, steps) in steps.iter().enumerate() {
            let commands = steps
                .iter()
                .map(|(command, _)| *command)
                .collect::<Vec<_>>();
            let what = format!("known {known}, {at} {commands:?}");
            checks.add(move |_| {
                let ended = in_only_code_mode(known, &below, steps);
                let [files, studio] = ended.with_context(|| what.clone())?;
                assert_eq!(files, studio, "{what}");
                Ok(())
            });
        }
    }
    checks.run()
}

/// A command and the edit before it.
type Step<'a> = (&'a str, &'a (dyn Fn(&mut Day<'_>) -> Result<()> + Sync));

/// Runs `steps` of commands in "Only code mode", each after an edit, with a
/// Live Sync that goes on where one is named, and answers what the files have
/// and what Studio has. Each command finds what the one before knew of Studio
/// where that is `known`.
fn in_only_code_mode(
    known: bool,
    below: &[(&str, &str, &str, &str)],
    steps: &[Step<'_>],
) -> Result<[BTreeSet<String>; 2]> {
    in_only_code_mode_of(known, below, steps, false)
}

/// The same where Live Sync `hears` only what Studio's plugin tells.
fn in_only_code_mode_of(
    known: bool,
    below: &[(&str, &str, &str, &str)],
    steps: &[Step<'_>],
    hears: bool,
) -> Result<[BTreeSet<String>; 2]> {
    let fixture = day_fixture()?;
    let day = day_of(&fixture, below)?;
    {
        let mut tracker = day.tracker.lock_recover();
        (tracker.switches, tracker.proves) = ([false, true], known);
    }
    let mut work = Work::of(day, Rng(1), [false, true]);
    work.hears = hears;
    for (command, edit) in steps {
        edit(&mut work.day)?;
        let went = work.attempt(command).with_context(|| command.to_string())?;
        anyhow::ensure!(went.is_some(), "{command} waits for a decision");
        Tree::read(&work.day.files()?).map_err(|error| anyhow::anyhow!("{command}: {error}"))?;
    }
    work.day.stand()
}

fn nothing(_: &mut Day<'_>) -> Result<()> {
    Ok(())
}

fn code_changes(day: &mut Day<'_>) -> Result<()> {
    let mut studio = day.studio.borrow_mut();
    let code = studio.nodes.get_mut("code").context("no script")?;
    (code.source.as_mut().context("no text")?).push_str("-- and more\n");
    Ok(())
}

#[test]
fn what_only_code_mode_left_to_studio_comes_after_live_sync_took_more() -> Result<()> {
    let below = [
        ("kit", "Kit", "Folder", "root2"),
        ("other", "Other", "ModuleScript", "root2"),
        ("code", "Code", "ModuleScript", "root"),
    ];
    for (first, known) in [("ps", true), ("pl", true), ("lon", true), ("ps", false)] {
        let goes = |day: &mut Day<'_>| {
            let mut studio = day.studio.borrow_mut();
            studio.nodes.remove("kit");
            let other = studio.nodes.get_mut("other").context("no other")?;
            other.name = "Renamed".into();
            let mut new = other.clone();
            new.name = "New".into();
            studio.nodes.insert("new".into(), new);
            Ok(())
        };
        let changes = |day: &mut Day<'_>| {
            day.tracker.lock_recover().switches = [false; 2];
            Ok(())
        };
        let [files, studio] = in_only_code_mode(
            known,
            &below,
            &[
                (first, &goes),
                ("lon", &nothing),
                (LIVE, &code_changes),
                ("pl", &changes),
            ],
        )?;
        assert_eq!(files, studio, "{first}, known {known}");
    }
    Ok(())
}

#[test]
fn live_sync_keeps_what_moved_away_before_its_old_place_went() -> Result<()> {
    let below = [
        ("kit", "Kit", "Folder", "root2"),
        ("code", "Code", "ModuleScript", "kit"),
        ("deco", "Deco", "Folder", "kit"),
        ("leaf", "Leaf", "Folder", "deco"),
        ("other", "Other", "ModuleScript", "root"),
    ];
    for (first, known) in [("ps", true), ("pl", true), ("lon", true), ("ps", false)] {
        let moves = |day: &mut Day<'_>| {
            let mut studio = day.studio.borrow_mut();
            studio.nodes.get_mut("deco").context("no deco")?.parent = Some("root".into());
            Ok(())
        };
        let goes = |day: &mut Day<'_>| {
            let mut studio = day.studio.borrow_mut();
            studio
                .nodes
                .retain(|id, _| !["kit", "code"].contains(&&**id));
            Ok(())
        };
        let steps: [Step<'_>; 3] = [(first, &moves), ("lon", &nothing), (LIVE, &goes)];
        let [files, studio] = in_only_code_mode(known, &below, &steps)?;
        assert_eq!(files, studio, "{first}, known {known}");
    }
    Ok(())
}

#[test]
fn what_moved_away_stays_after_later_syncs_when_its_old_place_goes() -> Result<()> {
    let below = [
        ("code", "Code", "ModuleScript", "root2"),
        ("deco", "Deco", "Folder", "code"),
        ("lamp", "Lamp", "Folder", "root2"),
        ("seat", "Seat", "ModuleScript", "root2"),
    ];
    let moves = |day: &mut Day<'_>| {
        day.run(KNOWN)?;
        let mut studio = day.studio.borrow_mut();
        studio.nodes.get_mut("deco").context("no deco")?.parent = Some("root".into());
        Ok(())
    };
    let edits = |day: &mut Day<'_>| {
        day.edit_row(json!({
            "op": "set", "service": "ServerStorage", "path": "lamp", "attributes": {LIMITED: "on"},
        }))
    };
    let goes = |day: &mut Day<'_>| {
        day.studio.borrow_mut().nodes.remove("code");
        Ok(())
    };
    for (command, last) in [("lon", "lon"), ("ps", LIVE)] {
        let steps: [Step<'_>; 5] = [
            ("lon", &nothing),
            (command, &moves),
            (command, &edits),
            ("lon", &nothing),
            (last, &goes),
        ];
        let [files, studio] = in_only_code_mode(false, &below, &steps)?;
        assert_eq!(files, studio, "{command}, {last}");
    }
    Ok(())
}

#[test]
fn a_script_the_files_move_keeps_what_only_code_mode_held_below_it() -> Result<()> {
    let below = [
        ("code", "Code", "ModuleScript", "root"),
        ("deco", "Deco", "Folder", "code"),
        ("kit", "Kit", "Folder", "root2"),
        ("other", "Other", "ModuleScript", "root2"),
    ];
    let goes = |day: &mut Day<'_>| {
        day.studio.borrow_mut().nodes.remove("deco");
        Ok(())
    };
    for reads_again in [false, true] {
        let both = |day: &mut Day<'_>| {
            code_changes(day)?;
            if reads_again {
                day.edit_row(json!({
                    "op": "set", "service": "ServerStorage", "path": "kit",
                    "attributes": {LIMITED: "over"},
                }))?;
            }
            day.move_row("code", ["ReplicatedStorage", "ServerStorage"], "kit")
        };
        let [files, studio] = in_only_code_mode(true, &below, &[("lon", &goes), ("lon", &both)])?;
        let more = files.difference(&studio).collect::<Vec<_>>();
        assert_eq!(more, ["ServerStorage/Kit/Code/Deco"], "{reads_again}");
        assert!(studio.is_subset(&files), "{reads_again}");
    }
    Ok(())
}

#[test]
fn a_value_studio_does_not_keep_leaves_what_a_switch_holds_back() -> Result<()> {
    let below = [
        ("kit", "Kit", "Folder", "root"),
        ("run", "Run", "Script", "kit"),
        ("deco", "Deco", "Folder", "kit"),
        ("light", "Light", "Folder", "root"),
        ("lamp", "Lamp", "Folder", "root2"),
        ("shift", "Shift", "Folder", "root"),
        ("other", "Other", "ModuleScript", "root2"),
    ];
    let mut checks = Cases::default();
    for switches in SWITCHES {
        // Whether the files change something in the store that gets a new script.
        for (proves, alone) in [(true, false), (false, false), (true, true), (false, true)] {
            for (first, commands) in [
                (None, &[LIVE, "pl", "ps", "pl"][..]),
                (Some(LIVE), &[LIVE, "pl", "ps", "pl"]),
                (Some(LIVE), &["lon", "pl", "ps", "pl"]),
                (None, &["pl", "ps", "pl"]),
                (None, &["ps", "pl", "ps"]),
            ] {
                checks.add(move |wrong| {
                    let what = format!(
                        "{switches:?}, known {proves}, alone {alone}, {first:?} {commands:?}"
                    );
                    let fixture = day_fixture()?;
                    let day = day_of(&fixture, &below)?;
                    day.tracker.lock_recover().proves = proves;
                    (day.studio.borrow_mut().nodes.get_mut("run").unwrap()).value =
                        Some("Server".into());
                    let mut work = Work::of(day, Rng(1), switches);
                    work.attempt("lon")?;
                    work.day.tracker.lock_recover().switches = switches;
                    {
                        let mut studio = work.day.studio.borrow_mut();
                        studio.nodes.get_mut("kit").unwrap().parent = Some("root2".into());
                        let run = studio.nodes.get_mut("run").unwrap();
                        run.value = Some("Client".into());
                        run.source = Some("return 'new'\n".into());
                        for id in ["run", "deco", "shift"] {
                            let node = studio.nodes.get_mut(id).unwrap();
                            node.attributes.insert("Own".into(), format!("own {id}"));
                        }
                    }
                    if let Some(command) = first {
                        work.attempt(command)?;
                    }
                    let service = "ReplicatedStorage";
                    let from = [service, "ServerStorage"];
                    let lamp = (!alone).then_some(("ServerStorage", "lamp"));
                    for (service, path) in [(service, "light")].into_iter().chain(lamp) {
                        work.day.edit_row(json!({
                            "op": "set", "service": service, "path": path,
                            "attributes": {LIMITED: "over"},
                        }))?;
                    }
                    if alone {
                        // A push proves no service then.
                        work.day.counter = 1;
                    } else {
                        work.day.move_row("shift", from, "other")?;
                    }
                    // Last, since an edit gives a new script its row.
                    let folder = work.day.root.join(&work.day.scopes["ServerStorage"][1]);
                    fs::create_dir_all(&folder)?;
                    fs::write(folder.join("Fresh.luau"), "return 'fresh'\n")?;
                    let mut sent = false;
                    for command in commands {
                        match work.attempt(command) {
                            Ok(Some(_)) => {}
                            Ok(None) => {
                                wrong.push(format!("{what}: {command} waits for a decision"));
                                break;
                            }
                            Err(error) => {
                                wrong.push(format!("{what} {command}: {error:#}"));
                                break;
                            }
                        }
                        sent |= *command != "pl";
                        if let Err(error) = Tree::read(&work.day.files()?)
                            && (sent || !error.contains("Fresh.luau"))
                        {
                            wrong.push(format!("{what} {command}: {error}"));
                        }
                        let run = work.day.studio.borrow().nodes["run"].value.clone();
                        if run.as_deref() != Some("Client") {
                            wrong.push(format!("{what} {command}: the script runs on {run:?}"));
                        }
                        let [files, studio] = work.day.marks()?;
                        for id in ["run", "deco", "shift"] {
                            let mark = format!("own {id}");
                            if !studio.contains_key(&mark) {
                                wrong.push(format!("{what} {command}: Studio lost {mark}"));
                            }
                            let is_held = switches[0] || id != "run";
                            if is_held && files.contains_key(&mark) {
                                wrong.push(format!("{what} {command}: {mark} came"));
                            }
                        }
                        let [files, _] = work.day.stand()?;
                        let shift = files.iter().filter(|at| at.ends_with("/Shift"));
                        let shift = shift.collect::<Vec<_>>();
                        let to = ["ServerStorage/Other/Shift", "ReplicatedStorage/Shift"];
                        if shift != [to[usize::from(alone)]] {
                            wrong.push(format!("{what} {command}: {shift:?}"));
                        }
                        let held = row_in_files(&work.day, service, "Light")?;
                        if !format!("{held:?}").contains("over") {
                            wrong.push(format!("{what} {command}: the files have {held:?}"));
                        }
                    }
                    Ok(())
                });
            }
        }
    }
    checks.run()
}

/// An edit of the files can come between what Live Sync looks at and its pull,
/// which leaves that store as it is, and then none of the two may go half.
#[test]
fn a_pull_that_meets_an_edit_leaves_what_moved_in_one_service() -> Result<()> {
    let below = [
        ("kit", "Kit", "Folder", "root"),
        ("run", "Run", "ModuleScript", "kit"),
        ("light", "Light", "Folder", "root"),
        ("lamp", "Lamp", "Folder", "root2"),
        ("other", "Other", "ModuleScript", "root2"),
    ];
    let mut checks = Cases::default();
    for switches in SWITCHES.into_iter().chain([[false; 2]]) {
        for (edited, fresh) in [
            (&["light"][..], false),
            (&["light"], true),
            (&["lamp"], false),
            (&["light", "lamp"], true),
            (&["run"], false),
            (&["run", "light"], true),
            (&[], true),
        ] {
            for command in [LIVE, "pl", "lon"] {
                checks.add(move |wrong| {
                    let what = format!("{switches:?}, {edited:?}, a new script {fresh}, {command}");
                    let fixture = day_fixture()?;
                    let day = day_of(&fixture, &below)?;
                    let mut work = Work::of(day, Rng(1), switches);
                    work.attempt("lon")?;
                    work.day.tracker.lock_recover().switches = switches;
                    {
                        let mut studio = work.day.studio.borrow_mut();
                        let kit = studio.nodes.get_mut("kit").unwrap();
                        kit.parent = Some("root2".into());
                        kit.attributes.insert("Own".into(), "own kit".into());
                    }
                    let text = "return 'mine'\n";
                    for id in edited {
                        if *id == "run" {
                            let folder =
                                work.day.root.join(&work.day.scopes["ReplicatedStorage"][1]);
                            fs::write(folder.join("Kit/Run.luau"), text)?;
                            continue;
                        }
                        let service = SERVICES[usize::from(*id == "lamp")];
                        work.day.edit_row(json!({
                            "op": "set", "service": service, "path": id, "attrs": {"Mine": id},
                        }))?;
                    }
                    if fresh {
                        let folder = work.day.root.join(&work.day.scopes["ServerStorage"][1]);
                        fs::create_dir_all(&folder)?;
                        fs::write(folder.join("Fresh.luau"), "return 'fresh'\n")?;
                    }
                    let (key, ..) = work.live.take().context("no Live Sync runs")?;
                    let services = SERVICES.map(str::to_string);
                    let pulled = match command {
                        LIVE => work.pull_live(&key, (&services, true)),
                        _ => work.attempt(command).map(drop),
                    };
                    pulled.with_context(|| what.clone())?;
                    let kits = |side: &BTreeSet<String>| {
                        let kits = side.iter().filter(|at| at.ends_with("/Kit"));
                        kits.cloned().collect::<Vec<_>>()
                    };
                    let held = kits(&work.day.stand()?[0]);
                    if held.len() != 1 {
                        wrong.push(format!("{what}: the files have {held:?}"));
                    }
                    match work.attempt("lon") {
                        Ok(Some(_)) => {}
                        Ok(None) => wrong.push(format!("{what}: a decision is asked for")),
                        Err(error) => wrong.push(format!("{what}: {error:#}")),
                    }
                    let [files, studio] = work.day.stand()?;
                    if files != studio || kits(&files) != ["ServerStorage/Kit"] {
                        wrong.push(format!("{what}: {files:?}, Studio {studio:?}"));
                    }
                    if let Err(error) = Tree::read(&work.day.files()?) {
                        wrong.push(format!("{what}: {error}"));
                    }
                    for id in edited {
                        let there = work.day.studio.borrow().nodes[*id].clone();
                        let mine = there.attributes.get("Mine").map(String::as_str) == Some(*id);
                        if !mine && there.source.as_deref() != Some(text) {
                            wrong.push(format!("{what}: Studio has {there:?}"));
                        }
                    }
                    Ok(())
                });
            }
        }
    }
    checks.run()
}

#[test]
fn a_name_held_back_stays_after_an_edit_of_what_has_it() -> Result<()> {
    let below = [
        ("box", "Box", "Folder", "root2"),
        ("kit", "Kit", "Folder", "root2"),
        ("code", "Code", "ModuleScript", "root2"),
    ];
    let mut checks = Cases::default();
    for attribute in [LIMITED, "Mine"] {
        checks.add(move |wrong| {
            let fixture = day_fixture()?;
            let mut work = Work::of(day_of(&fixture, &below)?, Rng(1), [false, true]);
            let edit = |work: &mut Work<'_>, path: &str, value: &str| {
                work.day.edit_row(json!({
                    "op": "set", "service": "ServerStorage", "path": path,
                    "attributes": {attribute: value},
                }))
            };
            work.day.run("lon")?;
            work.day.run(KNOWN)?;
            work.day.tracker.lock_recover().switches = [false, true];
            edit(&mut work, "box", "over")?;
            work.attempt("lon")?;
            {
                let mut studio = work.day.studio.borrow_mut();
                studio.nodes.get_mut("box").unwrap().name = "Own".into();
                let code = studio.nodes.get_mut("code").unwrap();
                code.attributes.insert("New".into(), "1".into());
            }
            for (path, value) in [("kit", "over"), ("box", "over more"), ("kit", "over most")] {
                edit(&mut work, path, value)?;
                let went = work.attempt(LIVE)?.is_some();
                let name = work.day.studio.borrow().nodes["box"].name.clone();
                if !went || name != "Own" {
                    wrong.push(format!("{attribute}, {value}: {went}, {name}"));
                }
            }
            Ok(())
        });
    }
    checks.run()
}

#[test]
fn a_run_context_that_a_switch_holds_back_keeps_the_file_of_its_script() -> Result<()> {
    let mut checks = Cases::default();
    for switches in SWITCHES {
        for edits_text in [false, true] {
            for takes in TAKES {
                checks.add(move |wrong| {
                    let what = format!("{switches:?}, text {edits_text}, {takes:?}");
                    let fixture = day_fixture()?;
                    let below = [
                        ("kit", "Kit", "Folder", "root"),
                        ("run", "Run", "Script", "kit"),
                        ("other", "Other", "ModuleScript", "root2"),
                    ];
                    let mut day = day_of(&fixture, &below)?;
                    {
                        let mut studio = day.studio.borrow_mut();
                        let run = studio.nodes.get_mut("run").unwrap();
                        run.source = Some("return 'run'\n".into());
                        run.value = Some("Server".into());
                    }
                    day.run("pl")?;
                    let before = day.scripts()?;
                    day.tracker.lock_recover().switches = switches;
                    {
                        let mut studio = day.studio.borrow_mut();
                        let run = studio.nodes.get_mut("run").unwrap();
                        run.value = Some("Client".into());
                        if edits_text {
                            run.source = Some("return 'new'\n".into());
                        }
                        let other = studio.nodes.get_mut("other").unwrap();
                        other.source = Some("return 'other new'\n".into());
                    }
                    for command in takes {
                        if let Err(error) = day.run(command) {
                            wrong.push(format!("{what} {command}: {error:#}"));
                            break;
                        }
                        let now = day.scripts()?;
                        if switches[0] && now != before {
                            wrong.push(format!("{what} {command}: {now:?} was {before:?}"));
                            break;
                        }
                        if let Err(error) = Tree::read(&day.files()?) {
                            wrong.push(format!("{what} {command}: {error}"));
                            break;
                        }
                    }
                    let there = day.studio.borrow().nodes["run"].clone();
                    if there.value.as_deref() != Some("Client") {
                        wrong.push(format!("{what}: Studio has {there:?}"));
                    }
                    Ok(())
                });
            }
        }
    }
    checks.run()
}
