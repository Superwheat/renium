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
}

#[derive(Clone, Copy, PartialEq)]
enum Held {
    Value,
    BesideCode,
    Not,
}

type FileRow = (String, SettingsBytecodeInstance);

/// The services that hold something in Studio.
const SERVICES: [&str; 2] = ["ReplicatedStorage", "ServerStorage"];

fn holds_code(tree: &Tree, id: &str) -> bool {
    (tree.subtree(id).iter()).any(|id| tree.nodes[id].source.is_some())
}

impl Work<'_> {
    fn mark(&mut self, of: &str) -> String {
        self.made += 1;
        format!("{of}{}", self.made)
    }

    fn rows(&self) -> Result<Vec<FileRow>> {
        let mut rows = Vec::new();
        for (service, [store, _]) in self.day.scopes.iter() {
            let store = self.day.root.join(store);
            if store.is_file() {
                let store = SettingsBytecode::read_file(&store)?;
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

    /// What is a script in the files or has one below it there.
    fn with_code_in_files(&self) -> Result<BTreeSet<String>> {
        let mut found = BTreeSet::new();
        for [store, _] in self.day.scopes.values() {
            let store = self.day.root.join(store);
            if !store.is_file() {
                continue;
            }
            let rows = SettingsBytecode::read_file(&store)?.instances;
            for (at, row) in rows.iter().enumerate() {
                if is_lua_source_class(&row.class_name) {
                    let above = |at: &usize| rows[*at].parent_index;
                    let with_it = std::iter::successors(Some(at), above);
                    found.extend(with_it.filter_map(|at| self.studio_id(&rows[at])));
                }
            }
        }
        Ok(found)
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
        if self.rng.below(5) == 0 {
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
        let name = format!("Mine{}", self.made);
        self.day.edit_row(json!({
            "op": "set", "service": service, "path": row.settings_id,
            "attributes": {name: mark},
        }))?;
        self.files.insert(mark.clone(), id.clone());
        Ok(format!("files: {} ({id}) gets {mark}", row.name))
    }

    /// What a command may not do, beside what it was to do.
    fn check(&mut self, before: &[FileRow], sent: bool) -> Result<()> {
        let [files, studio] = self.day.marks()?;
        let tree = self.day.studio.borrow().clone();
        if let Err(error) = Tree::read(&self.day.files()?) {
            let is_new = (self.files.keys()).any(|mark| error.ends_with(&format!("/{mark}.luau")));
            anyhow::ensure!(is_new && !sent, "the files: {error}");
        }
        for (mark, (id, held)) in &mut self.studio {
            anyhow::ensure!(studio.contains_key(mark), "Studio lost its {mark} at {id}");
            let is_held = match held {
                Held::Value => self.switches[0],
                Held::BesideCode => {
                    let holder = (tree.nodes.iter()).find(|(_, node)| {
                        node.name == *mark || node.attributes.values().any(|held| held == mark)
                    });
                    // What came while a script stood below it stays there.
                    if holder.is_some_and(|(id, _)| holds_code(&tree, id)) {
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
        let now = self.rows()?;
        let now = (now.iter()).filter_map(|(_, row)| self.studio_id(row));
        let now = now.collect::<BTreeSet<_>>();
        for (_, row) in before {
            if let Some(id) = self.studio_id(row) {
                anyhow::ensure!(now.contains(&id), "the files lost {} ({id})", row.name);
            }
        }
        Ok(())
    }

    /// Runs a command and says whether it sent all edits of the files; `None`
    /// where there is something to decide.
    fn attempt(&mut self, command: &str) -> Result<Option<bool>> {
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
        Ok(setup.error.is_none().then_some(true))
    }
}

/// Answers whether the work of a seed went to its end, or to a decision.
fn run(seed: u64, log: &mut Vec<String>) -> Result<bool> {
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
    let switches = SWITCHES[rng.below(3)];
    let mut work = Work {
        day,
        rng,
        switches,
        studio: BTreeMap::new(),
        files: BTreeMap::new(),
        made: 0,
        crossed: false,
    };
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
        let mut command = commands[work.rng.below(commands.len())];
        if work.crossed {
            command = command.split(' ').next().unwrap_or(command);
        }
        work.crossed &= switches[1] || command.starts_with("ps");
        log.push(command.into());
        work.day.counter = work.rng.below(12) as u64;
        let before = work.rows()?;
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
        let before = work.rows()?;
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
    let decided = AtomicUsize::new(0);
    let seeds = run_seeds_and(120, &[], |seed, log| {
        let ended = run(seed, log);
        let ended = ended.map_err(|error| format!("{}\n{}", log.join("\n"), told(&error)))?;
        decided.fetch_add(usize::from(!ended), Ordering::Relaxed);
        Ok(())
    });
    let decided = decided.into_inner() as u64;
    eprintln!("{decided} of {seeds} ended at a decision");
    assert!(decided * 2 < seeds.max(2), "{decided} of {seeds}");
}

#[test]
fn only_code_mode_leaves_out_what_is_new_in_a_service_without_a_script() -> Result<()> {
    let mut wrong = Vec::new();
    for with_script in [false, true] {
        for takes in TAKES {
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
        }
    }
    assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
    Ok(())
}

#[test]
fn only_code_mode_takes_what_moves_to_another_service_with_its_script() -> Result<()> {
    let mut wrong = Vec::new();
    for takes in TAKES {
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
    }
    assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
    Ok(())
}

#[test]
fn a_run_context_that_a_switch_holds_back_keeps_the_file_of_its_script() -> Result<()> {
    let mut wrong = Vec::new();
    for switches in SWITCHES {
        for edits_text in [false, true] {
            for takes in TAKES {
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
            }
        }
    }
    assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
    Ok(())
}
