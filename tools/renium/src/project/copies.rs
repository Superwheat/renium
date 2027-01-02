//! A copy of the project for a turn, so that several agents work on one project
//! without seeing each other's half-done files. It takes in what the project
//! got since, and the project gets what its agent wants to keep, both merged
//! from what the two last had in common.
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::automation::tools::has_script_extension;
use crate::collab::document::{Base, Content, MergeLabels, has_conflict_marks};
use crate::collab::{merge, mirror};
use crate::project::config;
use crate::snapshot::export::is_store_path;
use crate::system::LockRecover;
use crate::system::files::{
    Prepared, atomic_write_file_if, atomic_write_note, canonical_path, discard_directory, path_key,
    read_file_if_present, read_json_file, remove_file_if, sha256_hex,
};
use crate::system::listing::Listing;

const NOTE: &str = ".renium/turn.json";
const COMMON: &str = ".renium/turn-base.json";
/// The Studio that was opened for a turn, and the daemon that closes it.
const STUDIO: &str = ".renium/turn-studio.json";
/// The place that a Studio of a turn opens.
const PLACE: &str = ".renium/turn.rbxl";
/// The copy's own files as they were before the project's values won.
pub(crate) const OVERRULED: &str = ".renium/turn-overruled";
/// The contents that copies and the project last had in common.
const CONTENTS: &str = ".contents";
/// What Renium makes from the other files.
const MADE_ANEW: [&str; 2] = ["sourcemap.json", "RENIUM/map.md"];
/// What the project does not map is copied when it is text of this size at most.
const OTHER_FILE: u64 = 1 << 20;
/// A copy without changes of its own goes when nobody used it for this long.
const UNUSED: Duration = Duration::from_secs(14 * 24 * 3600);
const PROJECT: &str = "project";

/// The Studio that a turn works in from its copy.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Works {
    /// The one of the project, where only a Play runs the scripts of the copy.
    InProject,
    /// One of its own.
    Beside,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Copy {
    pub(crate) name: String,
    pub(crate) project: PathBuf,
    #[serde(default)]
    pub(crate) works: Option<Works>,
    #[serde(skip)]
    pub(crate) root: PathBuf,
}

/// What the copy got from the project.
#[derive(Default)]
pub(crate) struct Update {
    pub(crate) taken: Vec<String>,
    /// The files in which two versions of some lines stand between markers.
    pub(crate) conflicts: Vec<String>,
    /// The values both gave, of which the project's stand.
    pub(crate) overruled: Vec<String>,
    /// The new files of the copy that are too large or no text, which only the
    /// project's map would bring over.
    pub(crate) left_out: Vec<String>,
}

struct Entry {
    /// None where it is too large or no text, and no part of the project.
    content: Option<Content>,
    hash: String,
    mapped: bool,
}

type Entries = BTreeMap<String, Entry>;
/// The hash of each file that the copy and the project last had in common.
type Common = BTreeMap<String, String>;

#[derive(Deserialize, Serialize)]
struct Opened {
    studio: (u32, Option<String>),
    daemon: (u32, Option<String>),
}

fn is_running((pid, identity): &(u32, Option<String>)) -> bool {
    identity.is_some() && crate::studio::fps::identity(*pid) == *identity
}

/// Whether `file` is the place that the turn in the copy `root` opens.
pub(crate) fn is_place(root: &Path, file: &Path) -> bool {
    let place = canonical_path(&root.join(PLACE));
    place.is_ok_and(|place| canonical_path(file).is_ok_and(|file| file == place))
}

/// Notes the Studio that this daemon opened for the turn in the copy `root`.
pub(crate) fn note_studio(root: &Path, pid: u32) -> Result<()> {
    let process = |pid| (pid, crate::studio::fps::identity(pid));
    let opened = Opened {
        studio: process(pid),
        daemon: process(std::process::id()),
    };
    atomic_write_note(&root.join(STUDIO), &serde_json::to_vec(&opened)?)
}

/// The Studios of turns whose daemon ended before it could close them.
pub(crate) fn studios_left() -> Vec<u32> {
    let turns = crate::app::update::user_data_dir().map(|folder| folder.join("turns"));
    turns.map_or_else(|_| Vec::new(), |turns| studios_left_in(&turns))
}

fn studios_left_in(turns: &Path) -> Vec<u32> {
    let below = |folder: &Path| {
        let entries = fs::read_dir(folder).into_iter().flatten().flatten();
        entries.map(|entry| entry.path()).collect::<Vec<_>>()
    };
    let copies = below(turns).into_iter().flat_map(|project| below(&project));
    let left = copies.filter_map(|copy| {
        let note = copy.join(STUDIO);
        let opened = read_json_file::<Opened>(&note).ok()?;
        if is_running(&opened.daemon) {
            return None;
        }
        let _ = fs::remove_file(note);
        is_running(&opened.studio).then_some(opened.studio.0)
    });
    left.collect()
}

static HERE: Mutex<Option<Copy>> = Mutex::new(None);

/// Notes the copy that a command starts in.
pub(crate) fn enter(start: Option<&Path>) {
    let start = start.map(Path::to_path_buf);
    let start = start.or_else(|| std::env::current_dir().ok());
    *HERE.lock_recover() = start.and_then(|start| Copy::around(&start));
}

/// The copy that the command of this process works in.
pub(crate) fn here() -> Option<Copy> {
    HERE.lock_recover().clone()
}

/// Names the copy that this process works in from here on.
pub(crate) fn set_here(copy: Option<Copy>) {
    *HERE.lock_recover() = copy;
}

/// The project that `root`, in a copy, is one of.
pub(crate) fn project_of(root: &Path) -> Option<PathBuf> {
    Copy::around(root)?.in_project(root)
}

/// `below` in `folder`, whose own path stays as it is where that is empty.
fn moved(folder: &Path, below: &Path) -> PathBuf {
    match below.as_os_str().is_empty() {
        true => folder.to_path_buf(),
        false => folder.join(below),
    }
}

fn hash_of(content: &Content) -> String {
    match content {
        Content::Text(text) => sha256_hex(text.as_bytes()),
        Content::Binary(bytes) => sha256_hex(bytes),
    }
}

fn content_of(path: &Path, bytes: Vec<u8>) -> Content {
    if is_store_path(path) || bytes.contains(&0) {
        return Content::Binary(bytes);
    }
    match String::from_utf8(bytes) {
        Ok(text) => Content::Text(text),
        Err(error) => Content::Binary(error.into_bytes()),
    }
}

impl Entry {
    fn read(path: &Path, mapped: bool) -> Result<Option<Self>> {
        let left_out = |mapped| Self {
            content: None,
            hash: String::new(),
            mapped,
        };
        if !mapped && fs::metadata(path).is_ok_and(|file| file.len() > OTHER_FILE) {
            return Ok(Some(left_out(mapped)));
        }
        let bytes = read_file_if_present(path)
            .with_context(|| format!("Could not read {}", path.display()))?;
        let Some(bytes) = bytes else { return Ok(None) };
        let content = content_of(path, bytes);
        if !mapped && matches!(content, Content::Binary(_)) {
            return Ok(Some(left_out(mapped)));
        }
        Ok(Some(Self {
            hash: hash_of(&content),
            content: Some(content),
            mapped,
        }))
    }
}

/// The files of a project with those that belong to its work, such as tools
/// and notes, by their path below `root`.
fn entries(root: &Path) -> Result<Entries> {
    let (files, folders) = mirror::watch_inputs(root)?;
    if let Some(outside) = folders.iter().find(|folder| !folder.starts_with(root)) {
        bail!(
            "The project maps {}, which lies outside of its folder, so a copy of the folder is not the whole project",
            outside.display()
        );
    }
    let top = Listing::level(root)?;
    let mut listed = top.under(root).to_vec();
    for folder in top.folders_under(root) {
        let name = folder.file_name().unwrap_or_default().to_string_lossy();
        // Programs keep what is theirs in hidden folders.
        let is_open = !name.starts_with('.') && name != "node_modules";
        if folder != root && (is_open || folders.iter().any(|own| own.starts_with(folder))) {
            listed.extend_from_slice(Listing::anew(folder).under(folder));
        }
    }
    let read = listed.into_par_iter().filter_map(|path| {
        let below = path.strip_prefix(root).ok()?;
        let is_ignored = mirror::is_ignored(below) && below != Path::new("wally.lock");
        if is_ignored || MADE_ANEW.iter().any(|map| below == Path::new(map)) {
            return None;
        }
        let mapped = files.contains(&path) || folders.iter().any(|folder| path.starts_with(folder));
        let key = mirror::key_for(root, &path)?;
        let entry = Entry::read(&path, mapped).transpose()?;
        Some(entry.map(|entry| (key, entry)))
    });
    read.collect()
}

fn write(path: &Path, content: &Content, was: Option<&Entry>) -> Result<()> {
    let bytes = content.bytes();
    if was.is_none() && !path.exists() {
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder)?;
        }
        return atomic_write_note(path, &bytes);
    }
    let new = Prepared::new(path, &bytes, true)?;
    atomic_write_file_if(&new, path, &bytes, |path| stands(path, was))
}

/// Whether the file at `path` is still the one that was read.
fn stands(path: &Path, was: Option<&Entry>) -> Result<()> {
    let is = read_file_if_present(path)?.map(|bytes| sha256_hex(&bytes));
    ensure!(
        is.as_deref() == was.map(|was| was.hash.as_str()),
        "{} was saved meanwhile",
        path.display()
    );
    Ok(())
}

/// What the copy and the project hold after the copy took in the project.
struct Sides {
    mine: Entries,
    theirs: Entries,
    common: Common,
}

impl Sides {
    /// The files that the copy has otherwise than the project.
    fn own(&self) -> impl Iterator<Item = &String> {
        let all = self.mine.keys().chain(self.theirs.keys());
        let all = all.collect::<BTreeSet<_>>().into_iter();
        all.filter(|key| {
            let (mine, theirs) = (self.mine.get(*key), self.theirs.get(*key));
            let is_left_out = |side: Option<&Entry>| side.is_some_and(|it| it.content.is_none());
            !is_left_out(mine)
                && !is_left_out(theirs)
                && mine.map(|mine| &mine.hash) != theirs.map(|theirs| &theirs.hash)
        })
    }
}

impl Copy {
    fn around(start: &Path) -> Option<Self> {
        start.ancestors().find_map(|root| {
            let note = root.join(NOTE);
            let copy = note
                .is_file()
                .then(|| read_json_file::<Self>(&note).ok())??;
            let root = canonical_path(root).ok()?;
            // The files of somebody else's project may hold such a note too.
            let made = Self::folder(&copy.project).ok()?.join(&copy.name);
            (canonical_path(&made).ok()? == root).then_some(Self { root, ..copy })
        })
    }

    /// Where the copies of a project are.
    fn folder(project: &Path) -> Result<PathBuf> {
        let name = project.file_name().unwrap_or_default().to_string_lossy();
        let hash = sha256_hex(path_key(project).as_bytes());
        let folder = format!("{name}-{}", &hash[..8]);
        Ok(crate::app::update::user_data_dir()?
            .join("turns")
            .join(folder))
    }

    /// The project around `start`, with all its places.
    fn whole(start: &Path) -> Result<PathBuf> {
        let project = config::try_resolve_project_path(None, Some(start))?;
        let project = project.context("Only a project can be copied, and this folder has none")?;
        let project = canonical_path(project.parent().unwrap_or(start))?;
        let place = crate::project::experience::resolve_experience_place(&project, None)?;
        Ok(place.map_or(project, |place| place.experience_root))
    }

    /// The copy that `name` has of the project around `start`.
    pub(crate) fn known(name: &str, start: &Path) -> Option<Self> {
        let project = Self::whole(start).ok()?;
        let root = Self::folder(&project).ok()?.join(name);
        Self::around(&root).filter(|copy| copy.project == project && copy.name == name)
    }

    /// The same one, made where there is none yet.
    pub(crate) fn named(name: &str, start: &Path) -> Result<Self> {
        if let Some(copy) = Self::known(name, start) {
            return Ok(copy);
        }
        let project = Self::whole(start)?;
        let root = Self::folder(&project)?.join(name);
        ensure!(
            !name.starts_with('.') && !root.exists(),
            "{} is no copy of this project: take another name",
            root.display()
        );
        fs::create_dir_all(root.join(".renium"))?;
        let copy = Self {
            name: name.to_string(),
            project,
            works: None,
            root: canonical_path(&root)?,
        };
        copy.note()?;
        let _ = copy.clear_unused();
        Ok(copy)
    }

    fn note(&self) -> Result<()> {
        atomic_write_note(&self.root.join(NOTE), &serde_json::to_vec(self)?)
    }

    pub(crate) fn set_works(&mut self, works: Option<Works>) -> Result<()> {
        self.works = works;
        self.note()
    }

    pub(crate) fn place(&self) -> PathBuf {
        self.root.join(PLACE)
    }

    /// `path` in the project, for one in the copy.
    pub(crate) fn in_project(&self, path: &Path) -> Option<PathBuf> {
        Some(moved(&self.project, path.strip_prefix(&self.root).ok()?))
    }

    /// `path` in the copy, for one in the project.
    pub(crate) fn in_copy(&self, path: &Path) -> Option<PathBuf> {
        let path = moved(&self.root, path.strip_prefix(&self.project).ok()?);
        path.is_dir().then_some(path)
    }

    /// The copies of a project are merged one after another.
    fn lock(&self) -> Result<File> {
        let folder = self.root.parent().context("A copy lies in a folder")?;
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(folder.join(".lock"))?;
        lock.lock()?;
        Ok(lock)
    }

    fn contents(&self) -> PathBuf {
        self.root.with_file_name(CONTENTS)
    }

    fn common(&self) -> Common {
        read_json_file(&self.root.join(COMMON)).unwrap_or_default()
    }

    fn content(&self, key: &str, hash: &str) -> Result<Content> {
        let bytes = fs::read(self.contents().join(hash))?;
        Ok(content_of(Path::new(key), bytes))
    }

    /// Notes what the two have in common now.
    fn have_in_common(&self, common: &Common, theirs: &Entries) -> Result<()> {
        let contents = self.contents();
        fs::create_dir_all(&contents)?;
        theirs.par_iter().try_for_each(|(key, theirs)| {
            let is_common = common.get(key) == Some(&theirs.hash);
            let (Some(content), true) = (&theirs.content, is_common) else {
                return Ok(());
            };
            let kept = contents.join(&theirs.hash);
            match kept.exists() {
                true => Ok(()),
                false => atomic_write_note(&kept, &content.bytes()),
            }
        })?;
        atomic_write_note(&self.root.join(COMMON), &serde_json::to_vec(common)?)
    }

    fn take_in(&self) -> Result<(Update, Sides)> {
        let (mine, theirs) = rayon::join(|| entries(&self.root), || entries(&self.project));
        let (mut mine, theirs) = (mine?, theirs?);
        let before = self.common();
        let mut common = before.clone();
        let mut update = Update::default();
        let labels = MergeLabels {
            local: &self.name,
            remote: PROJECT,
            base: Base::Common,
        };
        let keys = before.keys().chain(theirs.keys()).cloned();
        let keys = keys.collect::<BTreeSet<_>>();
        let mut writes = Vec::new();
        for key in keys {
            let (own, new, old) = (mine.get(&key), theirs.get(&key), before.get(&key));
            if [own, new].iter().flatten().any(|it| it.content.is_none())
                || new.map(|new| &new.hash) == old
            {
                continue;
            }
            match new {
                Some(new) => common.insert(key.clone(), new.hash.clone()),
                None => common.remove(&key),
            };
            let content = |entry: Option<&Entry>| entry.and_then(|entry| entry.content.clone());
            let (ours, room) = (content(own), content(new));
            let base = old.map(|hash| self.content(&key, hash)).transpose();
            let base = base.ok();
            let path = Path::new(&key);
            let merged = merge::merge(path, base.as_ref(), ours.as_ref(), room.as_ref(), &labels);
            if let (Some(ours), false) = (&ours, merged.overruled.is_empty()) {
                let kept = self.root.join(OVERRULED).join(&key);
                fs::create_dir_all(kept.parent().context("A file lies in a folder")?)?;
                atomic_write_note(&kept, &ours.bytes())?;
            }
            let overruled = merged.overruled.iter().map(|what| format!("{key}: {what}"));
            update.overruled.extend(overruled);
            if merged.content == ours {
                continue;
            }
            update.taken.push(key.clone());
            let mapped = new.or(own).is_some_and(|entry| entry.mapped);
            writes.push((key, merged.content, mapped));
        }
        writes.sort_by_key(|(_, content, _)| content.is_some());
        let removed = writes
            .iter()
            .take_while(|(_, content, _)| content.is_none());
        for (key, ..) in removed {
            remove_file_if(&self.root.join(key), |path| stands(path, mine.get(key)))?;
        }
        writes.par_iter().try_for_each(|(key, content, _)| {
            let Some(content) = content else {
                return Ok(());
            };
            let path = self.root.join(key);
            write(&path, content, mine.get(key))?;
            #[cfg(unix)]
            if let Ok(file) = fs::metadata(self.project.join(key)) {
                fs::set_permissions(&path, file.permissions())?;
            }
            anyhow::Ok(())
        })?;
        for (key, content, mapped) in writes {
            match content {
                None => mine.remove(&key),
                Some(content) => mine.insert(
                    key,
                    Entry {
                        hash: hash_of(&content),
                        content: Some(content),
                        mapped,
                    },
                ),
            };
        }
        self.have_in_common(&common, &theirs)?;
        let sides = Sides {
            mine,
            theirs,
            common,
        };
        let conflicts = sides.own().filter(|key| {
            let content = sides.mine.get(*key).and_then(|mine| mine.content.as_ref());
            matches!(content, Some(Content::Text(text)) if has_conflict_marks(text, PROJECT))
        });
        update.conflicts = conflicts.cloned().collect();
        let left_out = sides
            .mine
            .iter()
            .filter(|(key, mine)| mine.content.is_none() && !sides.theirs.contains_key(*key));
        update.left_out = left_out.map(|(key, _)| key.clone()).collect();
        Ok((update, sides))
    }

    /// Brings what the project got into the copy and tells whether the two
    /// differ in scripts alone, which any Play of the project can try.
    pub(crate) fn update(&self) -> Result<(Update, bool)> {
        let _lock = self.lock()?;
        let (update, sides) = self.take_in()?;
        let is_mapped = |key: &String| {
            let entry = sides.mine.get(key).or_else(|| sides.theirs.get(key));
            entry.is_some_and(|entry| entry.mapped)
        };
        let mut own = sides.own().filter(|key| is_mapped(key));
        let only_scripts = own.all(|key| has_script_extension(Path::new(key)));
        Ok((update, only_scripts))
    }

    /// Brings the changes of the copy into the project and names their files,
    /// first those that the project maps.
    pub(crate) fn keep(&self) -> Result<(Update, Vec<String>, Vec<String>)> {
        let _lock = self.lock()?;
        let _editing = crate::system::project_access::edit_scripts(&self.project)?;
        let mut kept = BTreeSet::new();
        let mut tries = 0;
        loop {
            let (update, mut sides) = self.take_in()?;
            ensure!(
                update.conflicts.is_empty(),
                "Nothing more was kept: the project changed the same lines. Choose between the markers in {} below {}, then repeat this",
                update.conflicts.join(", "),
                self.root.display()
            );
            let mut own = sides.own().cloned().collect::<Vec<_>>();
            // On most disks a file whose name only changed its case is one file.
            own.sort_by_key(|key| sides.mine.contains_key(key));
            let mut saved = None;
            for key in own {
                let path = self.project.join(&key);
                let theirs = sides.theirs.get(&key);
                let mine = sides.mine.get(&key);
                let written = match mine.and_then(|mine| mine.content.as_ref()) {
                    Some(content) => write(&path, content, theirs),
                    None => remove_file_if(&path, |path| stands(path, theirs)),
                };
                if let Err(error) = written {
                    saved = Some(error);
                    continue;
                }
                match mine {
                    Some(mine) => sides.common.insert(key.clone(), mine.hash.clone()),
                    None => sides.common.remove(&key),
                };
                kept.insert((mine.or(theirs).is_some_and(|it| it.mapped), key));
            }
            self.have_in_common(&sides.common, &sides.mine)?;
            let Some(error) = saved else {
                let (mapped, others) = kept
                    .into_iter()
                    .partition::<Vec<_>, _>(|(mapped, _)| *mapped);
                let names =
                    |kept: Vec<(bool, String)>| kept.into_iter().map(|(_, key)| key).collect();
                return Ok((update, names(mapped), names(others)));
            };
            tries += 1;
            if tries == 3 {
                return Err(error.context("Not every change was kept; repeat this"));
            }
        }
    }

    /// Removes the copies nobody used for long that hold no work, and the
    /// contents that no copy needs.
    fn clear_unused(&self) -> Result<()> {
        let _lock = self.lock()?;
        let folder = self.root.parent().context("A copy lies in a folder")?;
        let mut needed = HashSet::new();
        for copy in Listing::level(folder)?.folders_under(folder) {
            let Some(copy) = Self::around(copy).filter(|other| other.root == *copy) else {
                continue;
            };
            let used = fs::metadata(copy.root.join(COMMON)).and_then(|file| file.modified());
            let used = used.unwrap_or_else(|_| SystemTime::now());
            let common = copy.common();
            let is_old = used.elapsed().is_ok_and(|passed| passed > UNUSED);
            if is_old && copy.is_unchanged(&common) {
                discard_directory(&copy.root);
                continue;
            }
            needed.extend(common.into_values());
        }
        let contents = self.contents();
        if contents.is_dir() {
            for file in Listing::level(&contents)?.under(&contents) {
                let name = file.file_name().unwrap_or_default().to_string_lossy();
                if !needed.contains(&*name) {
                    let _ = fs::remove_file(file);
                }
            }
        }
        Ok(())
    }

    fn is_unchanged(&self, common: &Common) -> bool {
        entries(&self.root).is_ok_and(|mine| {
            mine.len() == common.len()
                && (mine.iter()).all(|(key, mine)| common.get(key) == Some(&mine.hash))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAIN: &str = "src/ServerScriptService/Main.server.luau";

    struct Project(PathBuf);

    impl Project {
        fn new(name: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("renium-copies-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            let root = canonical_path(&root).unwrap();
            let project = Self(root.join("game"));
            project.save("renium.project.jsonc", "{\n  \"schemaVersion\": 1\n}\n");
            project.save(MAIN, "one\ntwo\nthree\nfour\nfive\n");
            project
        }

        fn save(&self, file: &str, text: &str) {
            save(&self.0, file, text);
        }

        fn text(&self, file: &str) -> Option<String> {
            fs::read_to_string(self.0.join(file)).ok()
        }

        /// A copy beside the project instead of in the folder of the user.
        fn copy(&self, name: &str) -> Copy {
            let copy = Copy {
                name: name.to_string(),
                project: self.0.clone(),
                works: None,
                root: self.0.with_file_name("turns").join(name),
            };
            fs::create_dir_all(copy.root.join(".renium")).unwrap();
            copy.note().unwrap();
            copy.update().unwrap();
            copy
        }
    }

    impl Drop for Project {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(self.0.parent().unwrap());
        }
    }

    fn save(root: &Path, file: &str, text: impl AsRef<[u8]>) {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn text(copy: &Copy, file: &str) -> Option<String> {
        fs::read_to_string(copy.root.join(file)).ok()
    }

    #[test]
    fn two_copies_keep_their_work_in_one_project() {
        let project = Project::new("two");
        project.save("tools/measure.sh", "echo 1\n");
        project.save("captures/shot.png", "\0picture");
        project.save("RENIUM/map.md", "made\n");
        project.save("wally.lock", "locked\n");
        let (lamps, doors) = (project.copy("lamps"), project.copy("doors"));
        assert_eq!(text(&lamps, "tools/measure.sh").unwrap(), "echo 1\n");
        assert!(text(&lamps, "captures/shot.png").is_none());
        assert!(text(&lamps, "RENIUM/map.md").is_none());
        assert_eq!(text(&lamps, "wally.lock").unwrap(), "locked\n");

        save(&lamps.root, MAIN, "ONE\ntwo\nthree\nfour\nfive\n");
        save(&doors.root, MAIN, "one\ntwo\nthree\nfour\nFIVE\n");
        save(
            &doors.root,
            "src/ServerScriptService/New.server.luau",
            "new\n",
        );
        save(&doors.root, "captures/door.png", "\0picture");
        fs::remove_file(doors.root.join("tools/measure.sh")).unwrap();
        assert_eq!(text(&lamps, MAIN).unwrap().lines().last(), Some("five"));

        assert_eq!(lamps.keep().unwrap().1, [MAIN]);
        let (update, kept, others) = doors.keep().unwrap();
        assert_eq!(update.taken, [MAIN]);
        assert_eq!(update.left_out, ["captures/door.png"]);
        assert_eq!(kept, [MAIN, "src/ServerScriptService/New.server.luau"]);
        assert_eq!(others, ["tools/measure.sh"]);
        assert_eq!(project.text(MAIN).unwrap(), "ONE\ntwo\nthree\nfour\nFIVE\n");
        assert!(project.text("tools/measure.sh").is_none());
        assert!(project.text("captures/door.png").is_none());
        assert_eq!(project.text("captures/shot.png").unwrap(), "\0picture");

        let (update, only_scripts) = lamps.update().unwrap();
        assert_eq!(update.taken.len(), 3);
        assert!(only_scripts && lamps.keep().unwrap().1.is_empty());
        save(
            &lamps.root,
            "renium.project.jsonc",
            "{\"schemaVersion\": 1}",
        );
        assert!(!lamps.update().unwrap().1);
    }

    #[test]
    fn what_the_project_lost_or_cannot_share_stays_so() {
        let project = Project::new("lost");
        project.save("docs/log.txt", "short\n");
        project.save("docs/old.txt", "old\n");
        let copy = project.copy("lamps");
        fs::remove_file(project.0.join("docs/old.txt")).unwrap();
        let long = "long\n".repeat(1 << 18);
        project.save("docs/log.txt", &long);
        assert_eq!(copy.update().unwrap().0.taken, ["docs/old.txt"]);
        assert!(text(&copy, "docs/old.txt").is_none());
        assert_eq!(text(&copy, "docs/log.txt").unwrap(), "short\n");
        assert!(copy.keep().unwrap().1.is_empty());
        assert_eq!(project.text("docs/log.txt").unwrap(), long);
    }

    #[test]
    fn what_both_changed_waits_for_a_choice() {
        let project = Project::new("conflict");
        let copy = project.copy("lamps");
        save(&copy.root, MAIN, "one\ntwo\nMINE\nfour\nfive\n");
        project.save(MAIN, "one\ntwo\nTHEIRS\nfour\nfive\n");
        let refused = copy.keep().err().unwrap().to_string();
        assert!(refused.contains(MAIN), "{refused}");
        assert_eq!(
            project.text(MAIN).unwrap(),
            "one\ntwo\nTHEIRS\nfour\nfive\n"
        );
        let both = text(&copy, MAIN).unwrap();
        assert!(both.contains("MINE") && both.contains("THEIRS"));
        assert_eq!(copy.update().unwrap().0.conflicts, [MAIN]);
        save(&copy.root, MAIN, "one\ntwo\nMINE\nfour\nfive\n");
        assert_eq!(copy.keep().unwrap().1, [MAIN]);
        assert_eq!(project.text(MAIN).unwrap(), "one\ntwo\nMINE\nfour\nfive\n");
    }

    #[test]
    fn what_a_turn_tried_in_the_project_leaves_the_copy_with_it() {
        let project = Project::new("tried");
        let before = project.text(MAIN).unwrap();
        project.save(MAIN, &before.replace("two", "tried"));
        let copy = project.copy("lamps");
        save(
            &copy.root,
            MAIN,
            text(&copy, MAIN).unwrap().replace("five", "FIVE"),
        );
        project.save(MAIN, &before);
        copy.keep().unwrap();
        assert_eq!(project.text(MAIN).unwrap(), before.replace("five", "FIVE"));
    }

    #[test]
    fn a_copy_whose_making_was_cut_off_is_finished() {
        let project = Project::new("cut");
        let copy = project.copy("lamps");
        fs::remove_file(copy.root.join(COMMON)).unwrap();
        fs::remove_file(copy.root.join("renium.project.jsonc")).unwrap();
        project.save(MAIN, "other\n");
        fs::write(copy.root.join(MAIN), "other\n").unwrap();
        copy.update().unwrap();
        assert_eq!(text(&copy, MAIN).unwrap(), "other\n");
        assert!(copy.keep().unwrap().1.is_empty());
        assert!(copy.is_unchanged(&copy.common()));
        save(&copy.root, "captures/door.png", "\0picture");
        assert!(!copy.is_unchanged(&copy.common()));
    }

    #[test]
    fn the_version_that_gave_way_is_kept() {
        let project = Project::new("overruled");
        let model = "src/ServerStorage/Door.rbxm";
        project.save(model, "\0one");
        let copy = project.copy("lamps");
        save(&copy.root, model, "\0mine");
        project.save(model, "\0theirs");
        let (update, _) = copy.update().unwrap();
        assert_eq!(update.overruled.len(), 1);
        assert_eq!(text(&copy, model).unwrap(), "\0theirs");
        let kept = copy.root.join(OVERRULED).join(model);
        assert_eq!(fs::read_to_string(kept).unwrap(), "\0mine");
    }

    #[test]
    fn a_copy_lies_where_its_project_has_them() {
        if !crate::tests::support::runs_in_its_own_process(
            "project::copies::tests::a_copy_lies_where_its_project_has_them",
        ) {
            return;
        }
        let project = Project::new("foreign");
        for name in ["LOCALAPPDATA", "HOME", "XDG_DATA_HOME"] {
            // SAFETY: this test is alone in its process.
            unsafe { std::env::set_var(name, project.0.with_file_name("user")) };
        }
        let foreign = project.copy("lamps");
        assert!(project_of(&foreign.root).is_none(), "anybody can write one");
        let copy = Copy::named("lamps", &project.0).unwrap();
        let back = project_of(&copy.root).unwrap();
        assert_eq!(back.display().to_string(), project.0.display().to_string());
        crate::project::workflows::refresh_agent_instructions(&copy.root).unwrap();
        assert!(!copy.root.join("RENIUM.md").exists());

        let place = copy.place();
        fs::write(&place, "").unwrap();
        fs::write(copy.root.join("other.rbxl"), "").unwrap();
        assert!(is_place(&copy.root, &place));
        assert!(!is_place(&copy.root, &copy.root.join("other.rbxl")));
    }

    #[test]
    fn a_studio_is_left_once_its_daemon_is_gone() {
        let project = Project::new("left");
        let copy = project.copy("lamps");
        let turns = project.0.with_file_name("all");
        let folder = turns.join("game");
        fs::create_dir_all(&folder).unwrap();
        fs::rename(copy.root.parent().unwrap(), folder.join("..").join("other")).unwrap();
        let root = turns.join("other").join("lamps");
        let own = std::process::id();
        note_studio(&root, own).unwrap();
        assert!(studios_left_in(&turns).is_empty(), "its daemon runs");
        let note = |studio: (u32, Option<String>)| {
            let daemon = (own, Some("another".to_string()));
            let opened = serde_json::to_vec(&Opened { studio, daemon }).unwrap();
            fs::write(root.join(STUDIO), opened).unwrap();
        };
        note((own, Some("another".to_string())));
        assert!(
            studios_left_in(&turns).is_empty(),
            "its number is another's"
        );
        note((own, crate::studio::fps::identity(own)));
        assert_eq!(studios_left_in(&turns), [own]);
        assert!(studios_left_in(&turns).is_empty(), "it is told once");
    }

    #[test]
    fn a_file_that_outgrew_the_copy_stays_in_the_project() {
        let project = Project::new("outgrown");
        project.save("docs/log.txt", "short\n");
        let copy = project.copy("lamps");
        save(&copy.root, "docs/log.txt", "long\n".repeat(1 << 18));
        assert!(copy.keep().unwrap().1.is_empty());
        assert_eq!(project.text("docs/log.txt").unwrap(), "short\n");
    }
}
