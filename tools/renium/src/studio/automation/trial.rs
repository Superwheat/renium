//! Scripts one test runs in place of the project's, or beside them: `--with`,
//! and `--random`, which has the game draw the same random numbers each time.
//! Every test opens a copy that Studio wrote of the place, and the scripts are
//! put into this copy, so the files, the Edit window and whoever works in them
//! never see them.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::validate_luau_syntax;
use crate::automation::luau_random as random;
use crate::automation::tools::{has_script_extension, relative, script_by_name, script_files};
use crate::editor::paths::infer_source_script;
use crate::project::config::{self, LoadedProject};
use crate::project::sourcemap::{SourcemapNode, build_project_sourcemap_with_loaded};
use crate::studio::bridge::{BridgeServer, BridgeTarget};
use crate::studio::headless;
use crate::studio::native::serializer::{self, probes};
use crate::studio::native::test_copy::{self, Swap};
use crate::system::files::atomic_write_file;

/// How many scripts an answer names.
const NAMED: usize = 6;
/// How many scripts the server of a test is asked for, and up to which size.
const LOOKS_AT: usize = 8;
const LOOKED_THROUGH: usize = 1 << 18;
const PATIENCE: Duration = Duration::from_secs(5);

/// What a start runs in place of the project's scripts.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct Trial {
    pub(super) swaps: Vec<Swap>,
    /// `--with ../old`, as whoever works in the same test can repeat it.
    pub(super) asked: String,
    /// The scripts that differ from the project's, in a line.
    pub(super) said: String,
    /// Where the fixed random numbers do not reach.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) varies: Vec<String>,
    /// The project file of each script tried, with the file it was read from.
    #[serde(skip)]
    files: BTreeMap<String, PathBuf>,
}

/// Where a script file of the project stands in the place.
#[derive(Clone)]
struct Placed {
    path: Vec<String>,
    class: String,
}

/// The scripts of the project by their files, in lower case.
#[derive(Default)]
struct Scripts {
    files: BTreeMap<String, (String, Vec<Placed>)>,
    /// The instance that the scripts of a folder stand in.
    folders: HashMap<String, Vec<String>>,
}

impl Scripts {
    fn of(node: &SourcemapNode) -> Self {
        let mut scripts = Self::default();
        scripts.add(node, &mut Vec::new());
        scripts
    }

    fn add(&mut self, node: &SourcemapNode, path: &mut Vec<String>) {
        for child in &node.children {
            path.push(child.name.clone());
            let files = child.file_paths.iter().map(|file| file.replace('\\', "/"));
            for file in files.filter(|file| has_script_extension(Path::new(file))) {
                let (folder, name) = file.rsplit_once('/').unwrap_or(("", &file));
                let of_folder = name.to_lowercase().starts_with("init.");
                let holder = &path[..path.len() - usize::from(!of_folder)];
                let folders = self.folders.entry(folder.to_lowercase());
                folders.or_insert_with(|| holder.to_vec());
                let placed = Placed {
                    path: path.clone(),
                    class: child.class_name.clone(),
                };
                let of_file = self.files.entry(file.to_lowercase());
                let of_file = of_file.or_insert_with(|| (file.clone(), Vec::new()));
                of_file.1.push(placed);
            }
            self.add(child, path);
            path.pop();
        }
    }
}

struct Project {
    root: PathBuf,
    source: PathBuf,
    loaded: Option<LoadedProject>,
    scripts: Scripts,
}

/// A script of the project that `--with` replaces, adds or takes out.
pub(crate) struct Changed {
    /// As the project names it, also a new one.
    pub(crate) file: String,
    pub(crate) from: Option<PathBuf>,
    /// The project's text, None for a new script.
    pub(crate) before: Option<String>,
    /// None where the script is taken out.
    pub(crate) now: Option<String>,
    /// The names that lead to each of its places, and its class.
    pub(crate) places: Vec<(Vec<String>, String)>,
}

/// The scripts of a project that `with` changes, as a start with these `--with`
/// runs them, and what an answer says of them.
pub(crate) fn changed_by(
    with: &[String],
    loaded: &LoadedProject,
    cwd: &Path,
) -> Result<(Vec<Changed>, String)> {
    let project = Project::of(&loaded.root, Some(loaded.clone()))?;
    let (scripts, said) = project.changed(with, cwd)?;
    Ok((scripts, said.join("; ")))
}

/// What `--with` says of a project file: the file tried in its place, or none
/// where the test goes without the script.
type Tried = BTreeMap<String, Option<PathBuf>>;

impl Project {
    fn at(root: &Path) -> Result<Self> {
        Self::of(root, config::try_load_project(None, Some(root))?)
    }

    fn of(root: &Path, loaded: Option<LoadedProject>) -> Result<Self> {
        let map = build_project_sourcemap_with_loaded(root, loaded.as_ref())?;
        let source = loaded.as_ref().map(|loaded| &*loaded.project.source_root);
        Ok(Self {
            root: root.to_path_buf(),
            source: root.join(source.unwrap_or(Path::new("src"))),
            loaded,
            scripts: Scripts::of(&map),
        })
    }

    /// `file` as the project names it, or as it would name a new one.
    fn file_of(&self, file: &str) -> Option<String> {
        let below = relative(&self.root, &self.source);
        let both = [file.to_string(), format!("{below}/{file}")];
        let known = both
            .iter()
            .find_map(|file| self.scripts.files.get(&file.to_lowercase()));
        if let Some((known, _)) = known {
            return Some(known.clone());
        }
        both.into_iter().find(|file| self.new_place(file).is_some())
    }

    /// `file` as the project names it by where it lies in `folder`, which is
    /// laid out like the project or like a folder of it.
    fn laid_out(&self, file: &Path, folder: &Path) -> Option<String> {
        let mut around = folder.ancestors();
        around.find_map(|around| self.file_of(&relative(around, file)))
    }

    /// Where a script would stand whose file the project does not have.
    fn new_place(&self, file: &str) -> Option<Placed> {
        let (class, name, _) = self.kind(file)?;
        let folder = file.rsplit_once('/').map_or("", |(folder, _)| folder);
        let mut path = match self.scripts.folders.get(&folder.to_lowercase()) {
            Some(path) => path.clone(),
            None => {
                let file = self.root.join(file);
                let staged = match &self.loaded {
                    Some(loaded) => config::project_source_to_staged_relatives(loaded, &file)
                        .ok()?
                        .into_iter()
                        .next()?,
                    None => file.strip_prefix(&self.source).ok()?.to_path_buf(),
                };
                let folders = staged.parent()?.iter();
                let folders = folders.map(|name| name.to_str().map(str::to_string));
                folders.collect::<Option<Vec<_>>>()?
            }
        };
        path.extend(name);
        let service = path.first()?;
        let service = crate::roblox::services::DEFAULT_SYNC_SERVICES.contains(&service.as_str());
        (service && path.len() > 1).then(|| Placed {
            path,
            class: class.to_string(),
        })
    }

    fn kind(&self, file: &str) -> Option<(&'static str, Option<String>, Option<&'static str>)> {
        let naming = (self.loaded.as_ref())
            .map(|loaded| config::project_script_naming(&loaded.project))
            .unwrap_or_default();
        infer_source_script(Path::new(file).file_name()?.to_str()?, &naming)
    }

    /// Adds what one `--with` asks for.
    fn take(&self, asked: &str, cwd: &Path, tried: &mut Tried) -> Result<()> {
        let at = cwd.join(asked);
        if at.is_dir() {
            return self.take_folder(&at, asked, tried);
        }
        let (script, file) = match asked.split_once('=') {
            _ if at.is_file() => (Path::new(asked).file_name(), Some(at)),
            Some((script, file)) => (
                Some(script.as_ref()),
                (!file.is_empty()).then(|| cwd.join(file)),
            ),
            None => bail!(
                "--with {asked}: no such folder or file. It takes a folder laid out like the project, or SCRIPT=FILE"
            ),
        };
        let script = script.and_then(|name| name.to_str()).unwrap_or_default();
        if let Some(file) = &file {
            ensure!(
                file.is_file(),
                "--with {asked}: {} is no file",
                file.display()
            );
            ensure!(
                has_script_extension(file),
                "--with {asked}: a test takes scripts alone, .luau or .lua"
            );
        }
        let laid_out = file.as_deref().filter(|_| !asked.contains('='));
        let laid_out = laid_out.and_then(|file| self.laid_out(file, file.parent()?));
        let by_name = || {
            let named = script_by_name(&self.root, &self.source, script, "sr");
            let named = named.map_err(anyhow::Error::msg)?;
            anyhow::Ok(named.map(|path| relative(&self.root, &path)))
        };
        let project_file = match laid_out.map_or_else(by_name, |file| Ok(Some(file)))? {
            Some(file) => file,
            None => (self.file_of(&script.replace('\\', "/")))
                .filter(|_| file.is_some())
                .with_context(|| format!(
                    "--with {asked}: the project has no script {script}. A new one is named by the path its file would have: --with {}/ServerScriptService/New.server.luau=FILE",
                    relative(&self.root, &self.source)
                ))?,
        };
        tried.insert(project_file, file);
        Ok(())
    }

    fn take_folder(&self, folder: &Path, asked: &str, tried: &mut Tried) -> Result<()> {
        let folder = crate::system::files::canonical_path(folder)?;
        let files = script_files(&folder);
        ensure!(
            !files.is_empty(),
            "--with {asked}: no script lies in that folder"
        );
        let mut names = [config::PROJECT_FILE_NAME, config::PROJECT_JSON_FILE_NAME].iter();
        let is_project = names.any(|name| folder.join(name).is_file());
        let mut there = HashSet::new();
        for file in files {
            let Some(project_file) = self.laid_out(&file, &folder) else {
                let below = relative(&folder, &file);
                // A copy of the project has scripts that are no part of the place.
                ensure!(
                    is_project,
                    "--with {asked}: {below} has no place in the project. Lay the folder out like it, as in {}/ServerScriptService/Main.server.luau",
                    relative(&self.root, &self.source)
                );
                continue;
            };
            ensure!(
                self.root.join(&project_file) != file,
                "--with {asked} is the project's own folder. Copy the scripts to try to one outside of it and change them there"
            );
            there.insert(project_file.to_lowercase());
            tried.insert(project_file, Some(file));
        }
        if is_project {
            let gone = self.scripts.files.iter();
            let gone = gone.filter(|(key, (file, _))| {
                let top = file.split('/').next().unwrap_or_default();
                !there.contains(*key) && folder.join(top).is_dir()
            });
            tried.extend(gone.map(|(_, (file, _))| (file.clone(), None)));
        }
        Ok(())
    }

    fn text(&self, file: &str) -> Result<String> {
        script_text(&self.root.join(file))
    }

    /// Where a script file stands in the place, or a new one would.
    fn places(&self, file: &str) -> Vec<Placed> {
        match self.scripts.files.get(&file.to_lowercase()) {
            Some((_, placed)) => placed.clone(),
            None => self.new_place(file).into_iter().collect(),
        }
    }

    /// The scripts that differ from the project's with each of `with` laid over
    /// it, and what an answer says of them.
    fn changed(&self, with: &[String], cwd: &Path) -> Result<(Vec<Changed>, Vec<String>)> {
        let mut tried = Tried::new();
        for asked in with {
            self.take(asked, cwd, &mut tried)?;
        }
        // A script that moves into a folder of its own, or out of it, leaves
        // the file it had.
        let is_new = |file: &str| !self.scripts.files.contains_key(&file.to_lowercase());
        let new = (tried.iter()).filter(|(file, from)| from.is_some() && is_new(file));
        let new = new
            .map(|(file, _)| without_form(file))
            .collect::<HashSet<_>>();
        if !new.is_empty() {
            for (file, _) in self.scripts.files.values() {
                if new.contains(&without_form(file)) {
                    tried.entry(file.clone()).or_insert(None);
                }
            }
        }
        let (mut scripts, mut same) = (Vec::new(), 0);
        let (mut changed, mut added, mut gone) = (vec![], vec![], vec![]);
        for (file, from) in tried {
            let known = self.scripts.files.contains_key(&file.to_lowercase());
            let before = known.then(|| self.text(&file)).transpose()?;
            let now = from.as_deref().map(script_text).transpose()?;
            if now.is_some() && now == before {
                same += 1;
                continue;
            }
            match (&before, &now) {
                (_, None) => gone.push(file.clone()),
                (Some(_), _) => changed.push(file.clone()),
                (None, _) => added.push(file.clone()),
            }
            let places = self.places(&file);
            scripts.push(Changed {
                places: places.into_iter().map(|it| (it.path, it.class)).collect(),
                file,
                from,
                before,
                now,
            });
        }
        let mut said = [("", changed), ("new: ", added), ("taken out: ", gone)]
            .into_iter()
            .filter(|(_, files)| !files.is_empty())
            .map(|(kind, files)| format!("{kind}{}", named(&files)))
            .collect::<Vec<_>>();
        if said.is_empty() && !with.is_empty() {
            said.push("no script that differs from the project's".to_string());
        } else if same > 0 {
            said.push(format!("{same} more are the same as the project's"));
        }
        Ok((scripts, said))
    }

    /// The swaps of one project file at each of its places.
    fn swaps(&self, file: &str, change: &Change) -> Vec<Swap> {
        let known = self.scripts.files.contains_key(&file.to_lowercase());
        let run_context = self.kind(file).and_then(|(_, _, context)| context);
        let run_context = run_context.filter(|_| !known);
        let name = file.rsplit('/').next().unwrap_or_default();
        let holds = name.to_lowercase().starts_with("init.");
        let swaps = self.places(file).into_iter().map(|placed| Swap {
            path: placed.path,
            class: placed.class,
            run_context: run_context.map(str::to_string),
            holds,
            length: change.project.as_ref().map(String::len),
            source: change.tried.clone(),
            patches: match change.tried {
                Some(_) => Vec::new(),
                None => change.patches.clone(),
            },
        });
        swaps.collect()
    }
}

/// Without its copy a test does not start, and Studio does not say why.
pub(super) fn with_cause(error: anyhow::Error, tried: &Result<()>) -> anyhow::Error {
    match tried {
        Err(cause) if !format!("{cause:#}").contains(test_copy::NOT_ASKED) => error.context(
            format!("The scripts to try did not get into the test: {cause:#}"),
        ),
        _ => error,
    }
}

/// A script's file without what says whether it has a folder of its own:
/// `Shop/init.server.luau` and `Shop.server.luau` are one.
pub(crate) fn without_form(file: &str) -> String {
    let file = file.to_lowercase();
    let file = file
        .strip_suffix(".luau")
        .or(file.strip_suffix(".lua"))
        .unwrap_or(&file);
    match file.rsplit_once('/') {
        Some((folder, "init")) => folder.to_string(),
        Some((folder, name)) if name.starts_with("init.") => format!("{folder}{}", &name[4..]),
        _ => file.to_string(),
    }
}

/// A script file as Studio holds it.
fn script_text(file: &Path) -> Result<String> {
    let text =
        fs::read_to_string(file).with_context(|| format!("Could not read {}", file.display()))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    Ok(text.replace("\r\n", "\n"))
}

#[derive(Default)]
struct Change {
    project: Option<String>,
    tried: Option<String>,
    patches: Vec<random::Patch>,
}

impl Trial {
    /// Whether an ordinary Play of the Studio `pid` can run these scripts. If
    /// not, the test needs a server of its own.
    pub(super) fn fits_play(&self, pid: u32) -> bool {
        if headless::of(pid).is_some() {
            let begun = self.begin(pid, None);
            let _ = test_copy::scripts_tried(pid);
            return begun.is_ok();
        }
        let known = || probes::run(pid, "", probes::NativeOperation::TestCopy).is_ok();
        known() || (serializer::find_panels(pid).is_ok() && known())
    }

    /// Has the next test that the Studio `pid` starts run these scripts: an
    /// ordinary Play, or else one with a server of its own and `players`.
    pub(super) fn begin(&self, pid: u32, players: Option<u32>) -> Result<()> {
        let Some(engine) = headless::of(pid) else {
            return serializer::try_scripts(pid, &self.swaps);
        };
        let folder = test_copy::try_in_engine(pid, &self.swaps)?;
        let told = engine.expect_copy(&folder, players);
        if told.is_err() {
            let _ = test_copy::scripts_tried(pid);
        }
        told
    }

    /// Tells whether the test that has begun runs them.
    pub(super) fn end(pid: u32) -> Result<()> {
        let Some(engine) = headless::of(pid) else {
            return serializer::scripts_tried(pid);
        };
        let tried = test_copy::scripts_tried(pid);
        if tried.is_err() {
            // It would wait for them in the next test that has a server too.
            engine.expect_test(false);
        }
        tried
    }

    /// Which of these scripts the server of a test that has begun does not have.
    pub(super) fn missed(&self, bridge: &BridgeServer, server: &str) -> Vec<String> {
        let mut left = LOOKED_THROUGH;
        let scripts = self.swaps.iter().filter_map(|swap| {
            let source = swap.source.as_ref()?;
            left = left.checked_sub(source.len())?;
            Some(json!({ "path": swap.path, "class": swap.class, "source": source }))
        });
        let scripts = scripts.take(LOOKS_AT).collect::<Vec<_>>();
        if scripts.is_empty() {
            return Vec::new();
        }
        let answer = bridge.call_for_runtime_with_timeout(
            "otherScripts",
            json!({ "scripts": scripts }),
            BridgeTarget::Server,
            server,
            Some(PATIENCE),
        );
        // A server that is busy does not end a test that may well be right.
        let others = answer.ok().map(|mut answer| answer["others"].take());
        others
            .and_then(|others| serde_json::from_value(others).ok())
            .unwrap_or_default()
    }

    /// What a start with these `--with` and `--random` runs, None with neither.
    pub(super) fn of(
        with: &[String],
        seed: Option<u32>,
        root: Option<&Path>,
        cwd: &Path,
    ) -> Result<Option<Self>> {
        if with.is_empty() && seed.is_none() {
            return Ok(None);
        }
        let root = root.context(
            "--with and --random start the scripts of a project, and this folder has none",
        )?;
        let project = Project::at(root)?;
        let (tried, mut said) = project.changed(with, cwd)?;
        let mut trial = Self::default();
        let asked = with.iter().map(|asked| format!("--with {asked}"));
        let asked = asked.chain(seed.map(|seed| format!("--random {seed}")));
        trial.asked = asked.collect::<Vec<_>>().join(" ");
        let mut changes = BTreeMap::new();
        for script in tried {
            if let (Some(from), Some(text)) = (script.from, &script.now) {
                validate_luau_syntax(text).with_context(|| from.display().to_string())?;
                trial.files.insert(script.file.clone(), from);
            }
            let change = Change {
                project: script.before,
                tried: script.now,
                ..Change::default()
            };
            changes.insert(script.file, change);
        }
        if let Some(seed) = seed {
            said.push(trial.fix_random(seed, &project, &mut changes)?);
        }
        trial.said = said.join("; ");
        let goes = |change: &Change| change.tried.is_none() && change.patches.is_empty();
        let gone = (changes.iter())
            .filter(|(_, change)| goes(change))
            .map(|(file, _)| (without_form(file), file.clone()))
            .collect::<HashMap<_, _>>();
        let moved = (changes.iter())
            .filter(|(_, change)| change.project.is_none())
            .filter_map(|(file, _)| Some((gone.get(&without_form(file))?.clone(), file.clone())))
            .collect::<Vec<_>>();
        for (old, new) in moved {
            let before = changes.remove(&old).and_then(|change| change.project);
            changes.entry(new).or_default().project = before;
        }
        let swaps = changes.iter();
        trial.swaps = swaps
            .flat_map(|(file, change)| project.swaps(file, change))
            .collect();
        // What comes needs what it stands in first; what goes takes its
        // children with it, so those go first.
        trial.swaps.sort_by_key(|swap| {
            let depth = swap.path.len() as isize;
            (swap.goes(), if swap.goes() { -depth } else { depth })
        });
        Ok(Some(trial))
    }

    /// Has every script draw its random numbers from `seed`.
    fn fix_random(
        &mut self,
        seed: u32,
        project: &Project,
        changes: &mut BTreeMap<String, Change>,
    ) -> Result<String> {
        let files = project.scripts.files.values().map(|(file, _)| file);
        let files = files.chain(changes.keys()).collect::<HashSet<_>>();
        let fixed = files
            .into_par_iter()
            .filter(|file| (changes.get(*file)).is_none_or(|change| change.tried.is_some()))
            .map(|file| {
                let text = match changes.get(file).and_then(|change| change.tried.clone()) {
                    Some(text) => text,
                    None => project.text(file)?,
                };
                let fixed = random::fix(&text, random::seed_of(seed, file));
                Ok((file.clone(), text, fixed))
            })
            .collect::<Result<Vec<_>>>()?;
        let (mut scripts, mut places) = (0, 0);
        for (file, text, fixed) in fixed {
            let varies = fixed.varies.iter().map(|line| format!("{file}:{line}"));
            self.varies.extend(varies);
            if fixed.patches.is_empty() {
                continue;
            }
            scripts += 1;
            places += fixed.patches.len() - 1;
            let change = changes.entry(file).or_default();
            if change.tried.is_some() {
                change.tried = Some(random::patched(&text, &fixed.patches));
            } else {
                change.project = Some(text);
                change.patches = fixed.patches;
            }
        }
        self.varies.sort();
        Ok(format!(
            "random numbers from {seed} at {places} places in {scripts} scripts"
        ))
    }

    /// Notes for the console which file a line of a script is in, until the next
    /// start.
    pub(super) fn note_files(trial: Option<&Self>, root: &Path) -> Result<()> {
        let kept = kept_files(root);
        let Some(files) = trial.map(|trial| &trial.files).filter(|it| !it.is_empty()) else {
            return match kept.is_file() {
                true => Ok(fs::remove_file(kept)?),
                false => Ok(()),
            };
        };
        crate::project::version_control::ensure_renium_local_state_ignored(root)?;
        atomic_write_file(&kept, &serde_json::to_vec(files)?)
    }
}

fn named(files: &[String]) -> String {
    let more = files.len().saturating_sub(NAMED);
    let mut said = files[..files.len() - more].join(", ");
    if more > 0 {
        said.push_str(&format!(" and {more} more"));
    }
    said
}

fn kept_files(root: &Path) -> PathBuf {
    root.join(".renium").join("trial-files.json")
}

/// The files the last test ran in place of the project's.
pub(super) fn files(root: &Path) -> BTreeMap<String, PathBuf> {
    fs::read(kept_files(root))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::support::temp_dir;

    fn write(root: &Path, files: &[(&str, &str)]) {
        for (file, text) in files {
            let file = root.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }
    }

    fn project() -> PathBuf {
        let root = temp_dir("trial");
        let files = [
            (
                config::PROJECT_FILE_NAME,
                "{ \"schemaVersion\": 1, \"tree\": {} }",
            ),
            ("src/ServerScriptService/Main.server.luau", "print(1)\r\n"),
            ("src/ServerScriptService/Round.server.luau", "return\n"),
            (
                "src/ReplicatedStorage/Shop/init.luau",
                "return math.random()\n",
            ),
            ("src/ReplicatedStorage/Shop/Price.luau", "return 5\n"),
            ("tools/build.luau", "return 1\n"),
        ];
        write(&root, &files);
        root
    }

    fn start(root: &Path, with: &[&str], seed: Option<u32>) -> Result<Trial> {
        let with = with.iter().map(|it| it.to_string()).collect::<Vec<_>>();
        Trial::of(&with, seed, Some(root), root).map(Option::unwrap)
    }

    fn told(trial: &Trial) -> Vec<String> {
        let swaps = trial.swaps.iter().map(|swap| {
            let what = match &swap.source {
                Some(source) => source.trim_end().to_string(),
                None if swap.goes() => "out".to_string(),
                None => format!("{} patches", swap.patches.len()),
            };
            let length = swap.length.map_or("new".to_string(), |it| it.to_string());
            format!("{} {} {length}: {what}", swap.class, swap.path.join("."))
        });
        swaps.collect()
    }

    #[test]
    fn a_folder_brings_the_scripts_that_differ() {
        let root = project();
        let files = [
            ("try/src/ServerScriptService/Main.server.luau", "print(2)\n"),
            (
                "try/src/ServerScriptService/Round.server.luau",
                "return\r\n",
            ),
            ("try/ReplicatedStorage/Shop/Price.luau", "return 6\n"),
            ("try/ReplicatedStorage/Shop/Tax/Rate.luau", "return 7\n"),
            ("try/src/ServerScriptService/New.server.luau", "print(3)\n"),
        ];
        write(&root, &files);
        let trial = start(&root, &["try"], None).unwrap();
        assert_eq!(
            told(&trial),
            [
                "Script ServerScriptService.Main 9: print(2)",
                "Script ServerScriptService.New new: print(3)",
                "ModuleScript ReplicatedStorage.Shop.Price 9: return 6",
                "ModuleScript ReplicatedStorage.Shop.Tax.Rate new: return 7",
            ]
        );
        assert_eq!(
            trial.said,
            "src/ReplicatedStorage/Shop/Price.luau, src/ServerScriptService/Main.server.luau; new: src/ReplicatedStorage/Shop/Tax/Rate.luau, src/ServerScriptService/New.server.luau; 1 more are the same as the project's"
        );
        Trial::note_files(Some(&trial), &root).unwrap();
        let main = "src/ServerScriptService/Main.server.luau";
        assert!(files_end_with(
            &root,
            main,
            "try/src/ServerScriptService/Main.server.luau"
        ));
        Trial::note_files(None, &root).unwrap();
        assert!(super::files(&root).is_empty());
    }

    fn files_end_with(root: &Path, file: &str, end: &str) -> bool {
        super::files(root)[file].ends_with(end)
    }

    #[test]
    fn a_copy_of_the_project_runs_without_what_it_lacks() {
        let root = project();
        let copy = temp_dir("trial-copy");
        let files = [
            (
                config::PROJECT_FILE_NAME,
                "{ \"schemaVersion\": 1, \"tree\": {} }",
            ),
            ("src/ServerScriptService/Main.server.luau", "print(1)\n"),
            ("tools/other.luau", "return 1\n"),
        ];
        write(&copy, &files);
        let trial = start(&root, &[copy.to_str().unwrap()], None).unwrap();
        assert_eq!(
            told(&trial),
            [
                "ModuleScript ReplicatedStorage.Shop.Price 9: out",
                "ModuleScript ReplicatedStorage.Shop 21: out",
                "Script ServerScriptService.Round 7: out",
            ]
        );
    }

    #[test]
    fn a_new_module_comes_before_the_scripts_it_holds() {
        let root = project();
        let files = [
            ("try/ReplicatedStorage/Kits/Packed.luau", "return 2\n"),
            ("try/ReplicatedStorage/Kits/init.luau", "return 1\n"),
            ("try/ReplicatedStorage/Kits/Art/Hat.luau", "return 4\n"),
            ("try/ReplicatedStorage/Kits/Art/init.luau", "return 3\n"),
            (
                "try/ServerScriptService/Main/init.server.luau",
                "print(9)\n",
            ),
            ("try/ServerScriptService/Main/Part.luau", "return 5\n"),
        ];
        write(&root, &files);
        let trial = start(&root, &["try"], None).unwrap();
        assert_eq!(
            told(&trial),
            [
                "ModuleScript ReplicatedStorage.Kits new: return 1",
                // The project has it as a file without a folder.
                "Script ServerScriptService.Main 9: print(9)",
                "ModuleScript ReplicatedStorage.Kits.Art new: return 3",
                "ModuleScript ReplicatedStorage.Kits.Packed new: return 2",
                "ModuleScript ServerScriptService.Main.Part new: return 5",
                "ModuleScript ReplicatedStorage.Kits.Art.Hat new: return 4",
            ]
        );
        let holds = trial.swaps.iter().map(|swap| swap.holds);
        assert_eq!(
            holds.collect::<Vec<_>>(),
            [true, true, true, false, false, false]
        );
    }

    #[test]
    fn a_test_without_its_scripts_tells_why_it_did_not_start() {
        let told = |cause: &'static str| {
            let error = with_cause(anyhow::anyhow!("no start"), &Err(anyhow::anyhow!(cause)));
            format!("{error:#}")
        };
        assert!(told("Main: it is not in the place").ends_with("it is not in the place: no start"));
        assert_eq!(told(test_copy::NOT_ASKED), "no start");
    }

    #[test]
    fn a_script_the_server_does_not_run_is_found() {
        use crate::studio::automation::play_state_tests::answering;
        use crate::studio::bridge::routing_tests::{fixture, play_info};
        let swap = |name: &str, source: Option<&str>| Swap {
            path: vec!["ServerScriptService".into(), name.into()],
            class: "Script".into(),
            run_context: None,
            holds: false,
            length: Some(1),
            source: source.map(str::to_owned),
            patches: Vec::new(),
        };
        let trial = |swaps: Vec<Swap>| Trial {
            swaps,
            asked: String::new(),
            said: String::new(),
            varies: Vec::new(),
            files: BTreeMap::new(),
        };
        let bridge = fixture();
        let server = play_info(
            "server",
            "edit",
            crate::studio::bridge::BRIDGE_ROLE_PLAY_SERVER,
            "",
            20,
        );
        let _server = answering(4_240_000_001, &bridge, server, |method, params| {
            assert_eq!(method, "otherScripts");
            let scripts = params["scripts"].as_array().unwrap().iter();
            let others = scripts.filter(|script| script["source"] != "return 1");
            let others = others.map(|script| script["path"][1].clone());
            json!({ "ok": true, "others": others.collect::<Vec<_>>() })
        });
        let scripts = vec![
            swap("Main", Some("return 1")),
            swap("Round", Some("return 2")),
            swap("Old", None),
        ];
        assert_eq!(trial(scripts).missed(&bridge, "server"), ["Round"]);
        assert!(
            trial(vec![swap("Old", None)])
                .missed(&bridge, "nobody")
                .is_empty()
        );
        // A test that may well be right goes on where the server does not answer.
        let scripts = vec![swap("Round", Some("return 2"))];
        assert!(trial(scripts).missed(&bridge, "nobody").is_empty());
    }

    #[test]
    fn one_script_is_named_with_its_file() {
        let root = project();
        write(
            &root,
            &[("Main.server.luau", "print(4)\n"), ("a.luau", "return 8\n")],
        );
        let with = [
            "Main.server.luau",
            "ReplicatedStorage.Shop=a.luau",
            "Round=",
        ];
        assert_eq!(
            told(&start(&root, &with, None).unwrap()),
            [
                "ModuleScript ReplicatedStorage.Shop 21: return 8",
                "Script ServerScriptService.Main 9: print(4)",
                "Script ServerScriptService.Round 7: out",
            ]
        );
        let new = ["src/ServerScriptService/Extra.server.luau=a.luau"];
        assert_eq!(
            told(&start(&root, &new, None).unwrap()),
            ["Script ServerScriptService.Extra new: return 8"]
        );
    }

    #[test]
    fn what_no_test_could_run_is_refused() {
        let root = project();
        let files = [
            ("bad/src/ServerScriptService/Main.server.luau", "print(\n"),
            ("odd/Main.server.luau", "print(4)\n"),
            ("a.luau", "return 8\n"),
        ];
        write(&root, &files);
        for (with, why) in [
            ("nothing", "no such folder or file"),
            ("Shop=nothing.luau", "is no file"),
            ("Nobody=a.luau", "no script Nobody"),
            ("Nobody=", "no script Nobody"),
            ("bad", "Invalid Luau syntax"),
            ("odd", "has no place in the project"),
            ("src", "project's own folder"),
        ] {
            let error = format!("{:#}", start(&root, &[with], None).unwrap_err());
            assert!(error.contains(why), "{with}: {error}");
        }
    }

    #[test]
    fn a_seed_reaches_the_scripts_of_the_project_and_those_tried() {
        let root = project();
        let tried = "local rng = Random.new()\nprint(rng)\n";
        write(&root, &[("try.luau", tried)]);
        let trial = start(&root, &["Main=try.luau"], Some(4)).unwrap();
        let swaps = told(&trial);
        assert_eq!(
            swaps[0],
            "ModuleScript ReplicatedStorage.Shop 21: 2 patches"
        );
        assert!(swaps[1].contains("rng = __fixedRandom.new()"), "{swaps:?}");
        assert!(
            trial
                .said
                .ends_with("random numbers from 4 at 2 places in 2 scripts")
        );
        assert_eq!(trial.asked, "--with Main=try.luau --random 4");
        let again: Trial = serde_json::from_value(serde_json::json!(trial)).unwrap();
        assert_eq!(again.swaps, trial.swaps);
    }
}
