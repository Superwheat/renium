//! Seeded simulation of the staged copy a project with mapped folders is
//! pushed through.
//!
//! The copy is kept between commands and refreshed from the files a command
//! names. Each seed edits a project the way an editor, a pull and a version
//! control checkout do, then pushes some of what changed, a mapped folder,
//! or everything, while others go on editing until the push writes its
//! stores. The kept copy holds the same files as one staged from nothing, and
//! a push collected from the kept copy sends what a push collected from a
//! fresh copy sends: a kept copy that misses an edit pushes the state before
//! it. No push fails or takes away what others wrote, and in the end every
//! script stands once in its folder's store, with the id it was first sent
//! with.
//!
//! `crate::tests::support::run_seeds` names the variables that run more
//! seeds or replay one.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};

use super::sync::{EditorSettingsTransaction, collect_project_editor_changes};
use super::types::EditorChangeSet;
use crate::automation::tools::script_files;
use crate::cli::{BridgeConnectionArgs, ProjectSourceArgs, PushEditorChangesArgs};
use crate::project::config::lent::read_script;
use crate::project::config::{
    LoadedProject, ProjectionStage, forget_projection, leave_projection, load_project,
    stage_one_service, stage_project, stage_project_cached, stage_pushed, stage_to_build,
    stage_to_read,
};
use crate::settings::bytecode::{
    SettingsBytecode, SettingsBytecodeInstance, decode_settings_bytecode,
};
use crate::system::files::{exact_path_key, path_extension_is, service_settings_path};
use crate::system::listing::Listing;
use crate::tests::support::{SimRng, run_seeds_and};

const DEFAULT_SEEDS: u64 = 8;
const STEPS: usize = 10;
/// Others write a store during a push that sends new scripts of it, before a
/// file that makes instances comes to the service or goes.
const OTHER_STORES: [u64; 3] = [1883, 1919, 1550001339];
const PROJECT: &str = r#"{"schemaVersion":1,"tree":{"ReplicatedStorage":{"Shared":{"$path":"src/Shared"}},"ServerScriptService":{"Server":{"$path":"src/Server"}}}}"#;
/// Of every second seed, whose folders also hold files that make instances.
const RULES: &str = r#""syncRules":[{"pattern":"**/*.json","use":"json","suffix":".json"},{"pattern":"**/*.txt","use":"txt","suffix":".txt"}],"tree""#;
const SERVICES: [&str; 3] = ["ReplicatedStorage", "ServerScriptService", "ServerStorage"];
/// Each folder of scripts with the store that holds their instances.
const STORES: [(&str, &str); 3] = [
    ("src/Shared", "instances/ReplicatedStorage/Shared.renium"),
    ("src/Server", "instances/ServerScriptService/Server.renium"),
    ("src/ServerStorage", "instances/ServerStorage.renium"),
];
const FOLDERS: [&str; 8] = [
    "src/Shared",
    "src/Shared/Sub",
    "src/Shared/Sub/Deep",
    "src/Server",
    "src/Server/Jobs",
    "src/Server/Jobs/Night",
    "src/ServerStorage",
    "src/ServerStorage/Kits",
];

struct Project {
    root: PathBuf,
    text: String,
    scripts: Vec<PathBuf>,
    /// The instances pulls wrote, by store and id.
    pulled: Vec<(PathBuf, String)>,
    /// The id each script was first sent with, by its name.
    sent: HashMap<String, String>,
    counter: u64,
}

impl Project {
    fn new(seed: u64) -> Result<Self, String> {
        let root = crate::tests::support::temp_dir(&format!("stage-sim-{seed}"));
        fs::create_dir_all(root.join("empty")).map_err(text_of)?;
        for (folder, _) in STORES {
            fs::create_dir_all(root.join(folder)).map_err(text_of)?;
        }
        let text = match seed % 2 {
            0 => PROJECT.to_string(),
            _ => PROJECT.replace("\"tree\"", RULES),
        };
        fs::write(root.join("renium.project.jsonc"), &text).map_err(text_of)?;
        for service in SERVICES {
            crate::rbx::model::source_only_settings_document(&root.join("empty"), service)
                .and_then(|document| {
                    document.write_file(&root.join(format!("instances/{service}.renium")))
                })
                .map_err(self::text)?;
        }
        Ok(Self {
            root,
            text,
            scripts: Vec::new(),
            pulled: Vec::new(),
            sent: HashMap::new(),
            counter: 0,
        })
    }

    /// Writes text no earlier write of this run had, of another length than
    /// the file holds now: the kept copy tells a changed file by its size
    /// and time. Half of the files are old, as most of a project's are.
    fn write(&mut self, path: &Path) -> Result<(), String> {
        self.counter += 1;
        let mut text = match path.extension().is_some_and(|ext| ext == "json") {
            true => format!("[{}]\n", self.counter),
            false => format!("return {}\n", self.counter),
        };
        let held = fs::metadata(path).map(|metadata| metadata.len()).ok();
        while held == Some(text.len() as u64) {
            text.push('\n');
        }
        fs::create_dir_all(path.parent().unwrap()).map_err(text_of)?;
        fs::write(path, text).map_err(text_of)?;
        if self.counter.is_multiple_of(2) {
            let written = SystemTime::now() - Duration::from_secs(3600 - self.counter);
            let file = fs::File::options().write(true).open(path);
            (file.and_then(|file| file.set_modified(written))).map_err(text_of)?;
        }
        Ok(())
    }

    /// One edit; returns what it did and the paths it touched.
    fn edit(&mut self, rng: &mut SimRng) -> Result<(String, Vec<PathBuf>), String> {
        let existing = rng.pick(&self.scripts);
        if self.text != PROJECT && rng.below(4) == 0 {
            let described = described_files(&self.root);
            let path = described[rng.below(described.len())].clone();
            if path.is_file() && rng.below(2) == 0 {
                fs::remove_file(&path).map_err(text_of)?;
                return Ok((format!("remove {}", self.shown(&path)), vec![path]));
            }
            self.write(&path)?;
            return Ok((format!("write {}", self.shown(&path)), vec![path]));
        }
        match (rng.below(100), existing) {
            (0..=29, _) | (_, None) => {
                self.counter += 1;
                let folder = FOLDERS[rng.below(FOLDERS.len())];
                let suffix = ["luau", "server.luau", "client.luau"][rng.below(3)];
                let path = self
                    .root
                    .join(folder)
                    .join(format!("M{}.{suffix}", self.counter));
                self.write(&path)?;
                self.scripts.push(path.clone());
                Ok((format!("add {}", self.shown(&path)), vec![path]))
            }
            (30..=54, Some(path)) => {
                self.write(&path)?;
                Ok((format!("edit {}", self.shown(&path)), vec![path]))
            }
            (55..=64, Some(path)) => {
                fs::remove_file(&path).map_err(text_of)?;
                self.scripts.retain(|script| *script != path);
                Ok((format!("delete {}", self.shown(&path)), vec![path]))
            }
            (65..=79, Some(path)) => {
                self.counter += 1;
                let folder = self.root.join(FOLDERS[rng.below(FOLDERS.len())]);
                let to = folder.join(format!("R{}.luau", self.counter));
                fs::create_dir_all(&folder).map_err(text_of)?;
                fs::rename(&path, &to).map_err(text_of)?;
                self.scripts.retain(|script| *script != path);
                self.scripts.push(to.clone());
                Ok((
                    format!("move {} to {}", self.shown(&path), self.shown(&to)),
                    vec![path, to],
                ))
            }
            (80..=91, Some(_)) => {
                self.counter += 1;
                let stores = (SERVICES.map(|service| format!("instances/{service}.renium")))
                    .into_iter()
                    .chain(STORES.map(|(_, store)| store.to_string()))
                    .map(|store| self.root.join(store))
                    .filter(|store| store.is_file())
                    .collect::<Vec<_>>();
                let store = rng.pick(&stores).unwrap();
                let mut document = SettingsBytecode::read_file(&store).map_err(text)?;
                let id = format!("pulled-{}", self.counter);
                document.instances.push(SettingsBytecodeInstance::new(
                    id.clone(),
                    format!("Pulled{}", self.counter % 2),
                    "Folder".to_string(),
                    Some(0),
                ));
                document.write_file(&store).map_err(text)?;
                self.pulled.push((store.clone(), id));
                Ok((format!("pull into {}", self.shown(&store)), Vec::new()))
            }
            (_, Some(_)) => {
                let path = self.root.join(format!("src/NOTES{}.md", rng.below(2)));
                self.write(&path)?;
                Ok((format!("note {}", self.shown(&path)), Vec::new()))
            }
        }
    }

    fn shown(&self, path: &Path) -> String {
        path.strip_prefix(&self.root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/")
    }

    /// Pushes these paths from a folder of its own, as a planned push does with
    /// some of the scripts it sends nothing of left out, and fails where the
    /// copy that is kept for such pushes is then not as a fresh one.
    fn push_apart(&self, named: &[PathBuf], rng: &mut SimRng) -> Result<(), String> {
        let sent = self.root.with_extension("sent");
        let outcome = (|| {
            for (folder, _) in STORES {
                fs::create_dir_all(sent.join(folder)).map_err(text_of)?;
            }
            fs::write(sent.join("renium.project.jsonc"), &self.text).map_err(text_of)?;
            for folder in ["src", "instances"] {
                for (path, bytes) in staged_files(&self.root.join(folder))? {
                    let path = Path::new(folder).join(path);
                    let is_named = named.iter().any(|named| self.root.join(&path) == *named);
                    let is_script = path.extension().is_some_and(|ext| ext == "luau");
                    if is_script && !is_named && rng.below(2) == 0 {
                        continue;
                    }
                    let path = sent.join(path);
                    fs::create_dir_all(path.parent().unwrap()).map_err(text_of)?;
                    fs::write(path, bytes).map_err(text_of)?;
                }
            }
            let loaded = load_project(None, Some(&sent)).map_err(text)?;
            let moved = named.iter().map(|path| {
                let below = path.strip_prefix(&self.root).unwrap();
                sent.join(below)
            });
            let mut args = push_args(&sent);
            args.changed_paths = moved.collect();
            args.link_project_root = Some(self.root.clone());
            if self.counter.is_multiple_of(2) {
                forget_projection(&self.root);
            }
            let of_some = sent_by(&collect_project_editor_changes(&args).map_err(text)?.0);
            let kept = stage_pushed(&loaded, &self.root, || Ok(None)).map_err(text)?;
            let fresh = stage_project(&loaded).map_err(text)?;
            let files = [&kept, &fresh].map(|stage| staged_files(stage.root()));
            let [held, made] = files;
            if let Some(difference) = first_difference(&held?, &made?) {
                return Err(format!("for a push {difference}"));
            }
            let (held, made) = (kept.records(), fresh.records());
            if held != made {
                return Err(format!("for a push the kept copy notes {held}, not {made}"));
            }
            drop(kept);
            let of_all = sent_by(&collect_project_editor_changes(&args).map_err(text)?.0);
            match of_some == of_all {
                true => Ok(()),
                false => Err(format!(
                    "a push of some services sends {of_some}, not {of_all}"
                )),
            }
        })();
        let _ = fs::remove_dir_all(&sent);
        outcome
    }

    /// The changes a push of these paths collects, and what it would send to
    /// Studio of them, without the places on disk it was read from.
    fn push(&self, named: &[PathBuf]) -> Result<(EditorChangeSet, Value), String> {
        let (changes, _) = self.collect(named)?;
        let sent = sent_by(&changes);
        Ok((changes, sent))
    }

    /// The changes a push of these paths collects, with the copy it reads them
    /// from: a push holds that until it ends.
    fn collect(
        &self,
        named: &[PathBuf],
    ) -> Result<(EditorChangeSet, Option<ProjectionStage>), String> {
        let mut args = push_args(&self.root);
        args.changed_paths = named.to_vec();
        collect_project_editor_changes(&args).map_err(text)
    }

    /// Writes the stores of a push as it ends.
    fn finish(&mut self, mut changes: EditorChangeSet) -> Result<(), String> {
        EditorSettingsTransaction::apply(&mut changes, (&self.root, &self.root))
            .map_err(text)?
            .commit();
        for script in (changes.source_changes.iter()).filter(|change| !change.deleted) {
            let name = script.path_segments.last().unwrap();
            let id = script.settings_id.clone().unwrap_or_default();
            let first = (self.sent.entry(name.clone())).or_insert_with(|| id.clone());
            if *first != id {
                return Err(format!("{name} was sent as {first} and as {id}"));
            }
        }
        Ok(())
    }

    /// What the stores hold otherwise than the edits left it.
    fn wrong_store(&self) -> Result<Option<String>, String> {
        let mut stores = HashMap::new();
        for (folder, store) in STORES {
            let store = self.root.join(store);
            let document = SettingsBytecode::read_file(&store).map_err(text)?;
            stores.insert(store.clone(), document);
            for script in &self.scripts {
                if !script.starts_with(self.root.join(folder)) {
                    continue;
                }
                let name = script.file_name().unwrap().to_str().unwrap();
                let name = name.split('.').next().unwrap();
                let ids = (stores[&store].instances.iter())
                    .filter(|instance| instance.name == name)
                    .map(|instance| &instance.settings_id)
                    .collect::<Vec<_>>();
                let sent = self.sent.get(name);
                if ids.as_slice() != sent.as_slice() {
                    return Ok(Some(format!(
                        "{} holds {} as {ids:?}, sent as {sent:?}",
                        self.shown(&store),
                        self.shown(script),
                    )));
                }
            }
        }
        for (store, id) in &self.pulled {
            let held = match stores.get(store) {
                Some(document) => document,
                None => &SettingsBytecode::read_file(store).map_err(text)?,
            };
            if !(held.instances.iter()).any(|instance| instance.settings_id == *id) {
                return Ok(Some(format!("{} lost {id}", self.shown(store))));
            }
        }
        Ok(None)
    }
}

/// The files that a project with `RULES` may hold.
fn described_files(root: &Path) -> Vec<PathBuf> {
    let files = |(at, folder): (usize, &&str)| {
        let folder = root.join(folder);
        ["json", "txt"].map(|kind| folder.join(format!("{kind}{at}.{kind}")))
    };
    FOLDERS.iter().enumerate().flat_map(files).collect()
}

fn sent_by(changes: &EditorChangeSet) -> Value {
    let mut sources = serde_json::to_value(&changes.source_changes).unwrap();
    let mut instances = serde_json::to_value(&changes.instance_changes).unwrap();
    let mut properties = serde_json::to_value(&changes.property_changes).unwrap();
    for list in [&mut sources, &mut instances, &mut properties] {
        let items = list.as_array_mut().unwrap();
        items.sort_by_key(Value::to_string);
    }
    json!({ "sources": sources, "instances": instances, "properties": properties })
}

fn push_args(root: &Path) -> PushEditorChangesArgs {
    let project = ProjectSourceArgs {
        project_root: root.to_path_buf(),
        src_root: PathBuf::from("src"),
    };
    PushEditorChangesArgs::new(project, BridgeConnectionArgs::local(0.1))
}

fn text(error: anyhow::Error) -> String {
    format!("{error:#}")
}

fn text_of(error: std::io::Error) -> String {
    error.to_string()
}

fn staged_files(root: &Path) -> Result<BTreeMap<String, Vec<u8>>, String> {
    let mut files = BTreeMap::new();
    for entry in walkdir::WalkDir::new(root) {
        let entry = entry.map_err(|error| error.to_string())?;
        if entry.file_type().is_file() {
            let relative = entry
                .path()
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            files.insert(relative, fs::read(entry.path()).map_err(text_of)?);
        }
    }
    Ok(files)
}

fn staged_store(bytes: &[u8]) -> Vec<SettingsBytecodeInstance> {
    decode_settings_bytecode(bytes)
        .map(|document| document.instances)
        .unwrap_or_default()
}

fn first_difference(
    kept: &BTreeMap<String, Vec<u8>>,
    fresh: &BTreeMap<String, Vec<u8>>,
) -> Option<String> {
    for (path, bytes) in fresh {
        match kept.get(path) {
            None => return Some(format!("the kept copy lacks {path}")),
            Some(held) if held != bytes => {
                if !path.ends_with(".renium") {
                    return Some(format!("the kept copy holds another {path}"));
                }
                let (held, fresh) = (staged_store(held), staged_store(bytes));
                if held != fresh {
                    let differing = held
                        .iter()
                        .zip(&fresh)
                        .find(|(held, fresh)| held != fresh)
                        .map(|(held, fresh)| format!("{held:?} against {fresh:?}"))
                        .unwrap_or_else(|| {
                            format!("{} against {} instances", held.len(), fresh.len())
                        });
                    return Some(format!("the kept copy holds another {path}: {differing}"));
                }
            }
            Some(_) => {}
        }
    }
    kept.keys()
        .find(|path| !fresh.contains_key(*path))
        .map(|path| format!("the kept copy still holds {path}"))
}

/// Reads some services, each composed alone, and then all in the copy that
/// leaves services in their own files, with a build now and then, and fails
/// where one differs from the same one in the `whole` project.
fn differences_read(loaded: &LoadedProject, whole: &Path, rng: &mut SimRng) -> Result<(), String> {
    let mut services = Vec::new();
    for service in fs::read_dir(whole).map_err(text_of)? {
        let service = service.map_err(text_of)?.file_name();
        services.push(service.to_string_lossy().into_owned());
    }
    services.sort();
    let builds = [rng.below(2) == 0, rng.below(2) == 0];
    let build = || {
        let built = stage_to_build(loaded).map_err(text)?;
        for service in &services {
            let folder = built.stores().folder(service);
            same_service(service, "to build", (&folder, whole))?;
        }
        Ok::<_, String>(())
    };
    builds[0].then(build).transpose()?;
    for service in services.iter().filter(|_| rng.below(2) == 0) {
        let alone = stage_one_service(loaded, service).map_err(text)?;
        same_service(service, "alone", (&alone.root().join(service), whole))?;
    }
    let to_read = stage_to_read(loaded, None).map_err(text)?;
    for service in &services {
        let folder = to_read.stores().folder(service);
        same_service(service, "to read", (&folder, whole))?;
    }
    builds[1].then(build).transpose()?;
    Ok(())
}

fn same_service(service: &str, how: &str, (folder, whole): (&Path, &Path)) -> Result<(), String> {
    let read = |folder: &Path| {
        let mut files = BTreeMap::new();
        for file in Listing::anew(folder).under(folder) {
            if path_extension_is(file, &["luau"]) {
                let name = exact_path_key(file.strip_prefix(folder).unwrap());
                files.insert(name, read_script(file).map_err(text_of)?.into_bytes());
            }
        }
        let store = service_settings_path(folder);
        if store.is_file() {
            files.insert("store.renium".into(), fs::read(store).map_err(text_of)?);
        }
        Ok::<_, String>(files)
    };
    match first_difference(&read(folder)?, &read(&whole.join(service))?) {
        Some(difference) => Err(format!("{service} {how}: {difference}")),
        None => Ok(()),
    }
}

fn run_seed(seed: u64, log: &mut Vec<String>) -> Result<(), String> {
    let mut rng = SimRng(seed);
    let mut project = Project::new(seed)?;
    let project_file = project.root.join("renium.project.jsonc");
    let outcome = (|| {
        for step in 0..STEPS {
            let mut touched = Vec::new();
            for _ in 0..1 + rng.below(3) {
                let (what, paths) = project.edit(&mut rng)?;
                log.push(format!("step {step}: {what}"));
                touched.extend(paths);
            }
            let named = match rng.below(8) {
                0 => vec![project.root.join(FOLDERS[rng.below(FOLDERS.len())])],
                1 => Vec::new(),
                _ => touched.into_iter().filter(|_| rng.below(2) == 0).collect(),
            };
            let named = named
                .into_iter()
                .filter(|path| path.exists() || path.extension().is_some())
                .collect::<Vec<_>>();
            log.push(format!(
                "step {step}: push {:?}",
                named
                    .iter()
                    .map(|path| project.shown(path))
                    .collect::<Vec<_>>()
            ));
            if !named.is_empty() && rng.below(2) == 0 {
                match rng.below(6) {
                    0 => forget_projection(&project.root),
                    1 => drop(leave_projection(&project.root)),
                    _ => {}
                }
                (project.push_apart(&named, &mut rng))
                    .map_err(|difference| format!("step {step}: {difference}"))?;
            }
            let (_, from_kept) = project.push(&named)?;
            let loaded = load_project(Some(&project_file), None).map_err(text)?;
            let fresh = stage_project(&loaded).map_err(text)?;
            // What reads leave in the kept copy is part of the service or all
            // of them, and older than the files of the next step.
            let reads_first = rng.below(2) == 0;
            if reads_first {
                match rng.below(6) {
                    0 => forget_projection(&project_file),
                    1 | 2 => drop(leave_projection(&project_file)),
                    _ => {}
                }
                differences_read(&loaded, fresh.root(), &mut rng)
                    .map_err(|difference| format!("step {step}: {difference}"))?;
            }
            if rng.below(4) == 0 {
                let left = leave_projection(&project_file);
                // A system cleans old files out of the temporary folder.
                if rng.below(3) == 0
                    && let Some(script) = script_files(&left).first()
                {
                    fs::remove_file(script).map_err(text_of)?;
                }
            }
            let kept = stage_project_cached(&loaded, &named).map_err(text)?;
            let difference =
                first_difference(&staged_files(kept.root())?, &staged_files(fresh.root())?);
            if let Some(difference) = difference {
                return Err(format!("step {step}: {difference}"));
            }
            if !reads_first {
                differences_read(&loaded, fresh.root(), &mut rng)
                    .map_err(|difference| format!("step {step}: {difference}"))?;
            }
            if rng.below(2) == 0 {
                forget_projection(&project_file);
                let (_, from_fresh) = project.push(&named)?;
                if from_kept != from_fresh {
                    return Err(format!(
                        "step {step}: a push from the kept copy sends {from_kept} and one from a fresh copy sends {from_fresh}"
                    ));
                }
            }
            let (changes, _held) = project.collect(&named)?;
            for _ in 0..rng.below(3) {
                let (what, _) = project.edit(&mut rng)?;
                log.push(format!("step {step}: during the push {what}"));
            }
            project.finish(changes)?;
        }
        for described in described_files(&project.root) {
            let _ = fs::remove_file(described);
        }
        let (changes, _) = project.push(&[])?;
        project.finish(changes)?;
        let loaded = load_project(Some(&project_file), None).map_err(text)?;
        let adopted = stage_project(&loaded).map_err(text)?.adopted();
        if !adopted.is_empty() {
            return Err(format!("the stores hold all, yet {adopted:?} count as new"));
        }
        project.wrong_store()?.map_or(Ok(()), Err)
    })();
    forget_projection(&project_file);
    forget_projection(&project.root);
    let _ = fs::remove_dir_all(&project.root);
    outcome
}

#[test]
fn a_kept_staged_copy_pushes_what_a_fresh_one_does_after_seeded_edits() {
    run_seeds_and(DEFAULT_SEEDS, &OTHER_STORES, run_seed);
}
