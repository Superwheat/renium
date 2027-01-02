//! What the type checker told of each script, kept in the project by all it
//! depends on: the texts of the script and of every module it can reach, and
//! the instances they name. A check then reads only what changed since any
//! agent's last one, also in a copy of some scripts laid over the project.
use std::collections::{BTreeSet, HashMap};
use std::fs::{self, File};
use std::path::Path;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::luau_words::{Word, words};
use super::tools::has_script_extension;
use crate::project::sourcemap::SourcemapNode;
use crate::system::files::{atomic_write_note, path_key};

/// What one run of the type checker may take, in bytes.
const ROOM: usize = 1 << 30;
/// So many runs at once, whatever the memory.
const RUNS: usize = 8;
/// The results kept, as many times the scripts of the game.
const KEPT: usize = 8;
/// Seconds after which a use is noted again where nothing new is kept.
const NOTED: u64 = 60 * 60;

type Sum = u128;

fn digest<'a>(parts: impl IntoIterator<Item = &'a [u8]>) -> Sum {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part);
    }
    let digest = hasher.finalize();
    Sum::from_le_bytes(digest[..16].try_into().expect("a digest has 32 bytes"))
}

/// What the files hold of one name: the instances of it, and which of them
/// are scripts.
#[derive(Default)]
struct Named {
    sum: Sum,
    scripts: Vec<usize>,
}

struct Script<'a> {
    text: &'a str,
    /// Its places in the game.
    places: Sum,
    /// The scripts it is in.
    around: Vec<usize>,
}

/// What a text says that decides what the type checker reads for it.
struct Mentions {
    sum: Sum,
    scripts: BTreeSet<usize>,
    /// It names a module by an alias, which can be any.
    any: bool,
    /// It names something it is in.
    around: bool,
}

/// The scripts of a game by what the type checker finds for each.
pub(super) struct Keys<'a> {
    common: Sum,
    named: HashMap<&'a str, Named>,
    scripts: Vec<Script<'a>>,
    files: HashMap<String, usize>,
    /// The sum of each script and the scripts it can reach in one step.
    known: Vec<(Sum, Vec<usize>)>,
}

impl<'a> Keys<'a> {
    /// `text` gives the text of a file by its path in `map`, and `common` is
    /// what else decides what is told of any script.
    pub(super) fn new(
        map: &'a SourcemapNode,
        common: &[&[u8]],
        text: impl Fn(&str) -> Option<&'a str>,
    ) -> Self {
        let mut keys = Self {
            common: digest(common.iter().copied()),
            named: HashMap::new(),
            scripts: Vec::new(),
            files: HashMap::new(),
            known: Vec::new(),
        };
        keys.add(map, &mut String::new(), &mut Vec::new(), &text);
        let known = keys.scripts.par_iter().map(|script| {
            let said = keys.mentions(script.text);
            let mut leads = Vec::from_iter(said.scripts);
            if said.any {
                leads = (0..keys.scripts.len()).collect();
            }
            if said.around {
                leads.extend(&script.around);
            }
            let sums = [script.places, said.sum].map(Sum::to_le_bytes);
            let sum = digest([script.text.as_bytes(), &sums[0], &sums[1]]);
            (sum, leads)
        });
        keys.known = known.collect();
        keys
    }

    fn add(
        &mut self,
        node: &'a SourcemapNode,
        path: &mut String,
        around: &mut Vec<usize>,
        text: &impl Fn(&str) -> Option<&'a str>,
    ) {
        for child in &node.children {
            let above = path.len();
            path.push('/');
            path.push_str(&child.name);
            let place = digest([path.as_bytes(), child.class_name.as_bytes()]);
            let mut files = child.file_paths.iter();
            let file = files.find(|file| has_script_extension(Path::new(file)));
            let script = file.or(child.file_paths.first()).and_then(|file| {
                let (key, text) = (path_key(Path::new(file)), text(file)?);
                let at = *self.files.entry(key).or_insert_with(|| {
                    self.scripts.push(Script {
                        text,
                        places: 0,
                        around: Vec::new(),
                    });
                    self.scripts.len() - 1
                });
                let script = &mut self.scripts[at];
                script.places = script.places.wrapping_add(place);
                script.around.extend(&*around);
                Some(at)
            });
            let named = self.named.entry(&child.name).or_default();
            named.sum = named.sum.wrapping_add(place);
            named.scripts.extend(script);
            around.extend(script);
            self.add(child, path, around, text);
            if script.is_some() {
                around.pop();
            }
            path.truncate(above);
        }
    }

    /// An instance is reached by its name alone, as a word or in a text, or as
    /// what a script is in.
    fn mentions(&self, text: &str) -> Mentions {
        let mut said = Mentions {
            sum: 0,
            scripts: BTreeSet::new(),
            any: false,
            around: false,
        };
        let mut seen = BTreeSet::new();
        for (word, ..) in words(text) {
            let (whole, parts) = match word {
                Word::Name(name) => (name, ""),
                Word::Text(text) => (text, text),
                Word::Sign(_) => continue,
            };
            said.any |= whole.starts_with('@')
                && !["@self", "@game"].contains(&whole.split('/').next().unwrap_or_default());
            for name in parts.split('/').chain([whole]) {
                said.around |=
                    matches!(name, "Parent" | "..") || name.starts_with("FindFirstAncestor");
                if let Some((name, named)) = self.named.get_key_value(name)
                    && seen.insert(*name)
                {
                    said.sum = said.sum.wrapping_add(named.sum);
                    said.scripts.extend(&named.scripts);
                }
            }
        }
        said
    }

    fn key(&self, own: Sum, mut open: Vec<usize>) -> String {
        let mut reached = vec![false; self.known.len()];
        let mut all: Sum = 0;
        while let Some(at) = open.pop() {
            if !std::mem::replace(&mut reached[at], true) {
                let (sum, leads) = &self.known[at];
                all = all.wrapping_add(*sum);
                open.extend(leads.iter().filter(|at| !reached[**at]));
            }
        }
        let sums = [self.common, own, all].map(Sum::to_le_bytes);
        format!("{:032x}", digest(sums.iter().map(|sum| &sum[..])))
    }

    /// The key of the script in `file`, a path as `map` has it; None for one
    /// that is not in the game.
    pub(super) fn of_script(&self, file: &str) -> Option<String> {
        let at = *self.files.get(&path_key(Path::new(file)))?;
        Some(self.key(self.known[at].0, vec![at]))
    }

    /// The key of Luau that is no script of the game but runs in it.
    pub(super) fn of_chunk(&self, text: &str) -> String {
        let said = self.mentions(text);
        let open = match said.any {
            true => (0..self.known.len()).collect(),
            false => Vec::from_iter(said.scripts),
        };
        let own = digest([text.as_bytes(), &said.sum.to_le_bytes()[..]]);
        self.key(own, open)
    }
}

/// Something the type checker told of a script: line, column, kind and text.
pub(super) type Said = (usize, usize, String, String);

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Kept {
    /// When it was last of use, in seconds.
    #[serde(default)]
    seen: u64,
    /// None where the type checker did not read the script.
    pub(super) told: Option<Vec<Said>>,
}

impl Kept {
    pub(super) fn new(told: Option<Vec<Said>>) -> Self {
        Self { seen: now(), told }
    }

    /// Its last use was noted too long ago.
    pub(super) fn is_stale(&self) -> bool {
        self.seen + NOTED < now()
    }
}

fn now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.unwrap_or_default().as_secs()
}

pub(super) type Results = HashMap<String, Kept>;

fn read(file: &Path) -> Results {
    let kept = fs::read(file).ok();
    let kept = kept.and_then(|kept| serde_json::from_slice(&kept).ok());
    kept.unwrap_or_default()
}

/// The results kept in the project at `root`.
pub(super) fn results(root: &Path) -> Results {
    read(&root.join(".renium").join("types.json"))
}

/// Keeps `new` results beside those other agents kept meanwhile, the last
/// `used` ones for a game of so many `scripts`.
pub(super) fn keep<'a>(
    root: &Path,
    new: Results,
    used: impl IntoIterator<Item = &'a String>,
    scripts: usize,
) -> Result<()> {
    crate::project::version_control::ensure_renium_local_state_ignored(root)?;
    let folder = root.join(".renium");
    let lock = File::create(folder.join("types.lock"))?;
    lock.lock()?;
    let file = folder.join("types.json");
    let mut kept = read(&file);
    kept.extend(new);
    let now = now();
    for key in used {
        if let Some(kept) = kept.get_mut(key) {
            kept.seen = now;
        }
    }
    let most = KEPT * scripts.max(100);
    if kept.len() > most {
        let mut seen = kept.values().map(|kept| kept.seen).collect::<Vec<_>>();
        seen.sort_unstable_by(|one, other| other.cmp(one));
        let oldest = seen[most / 2];
        kept.retain(|_, kept| kept.seen >= oldest);
    }
    atomic_write_note(&file, &serde_json::to_vec(&kept)?)
}

/// Holds a place among the runs of the type checker on this computer until it
/// is dropped. With little memory free they come one after the other.
pub(super) struct Place(#[allow(dead_code)] Option<File>);

impl Place {
    /// The place, and whether another run ended before there was one, which
    /// may have told what is asked here.
    pub(super) fn wait(folder: &Path) -> (Self, bool) {
        let mut waited = false;
        loop {
            let fits = crate::system::free_memory() / ROOM;
            for number in 0..fits.clamp(1, RUNS) {
                let Ok(file) = File::create(folder.join(format!("run-{number}.lock"))) else {
                    return (Self(None), waited);
                };
                match file.try_lock() {
                    Ok(()) => return (Self(Some(file)), waited),
                    Err(fs::TryLockError::WouldBlock) => {}
                    Err(fs::TryLockError::Error(_)) => return (Self(None), waited),
                }
            }
            if fits >= RUNS {
                return (Self(None), waited);
            }
            waited = true;
            thread::sleep(Duration::from_millis(50));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The keys of scripts that stand in a module `Kit`, with a part beside
    /// them.
    fn keys_of(texts: &[(&str, &str)], part: &str) -> Vec<String> {
        let file = |name: &str| format!("src/{name}.luau");
        let children = texts.iter().map(|(name, _)| {
            json!({ "name": name, "className": "ModuleScript", "filePaths": [file(name)] })
        });
        let part = json!({ "name": part, "className": "Part" });
        let children = children.chain([part]).collect::<Vec<_>>();
        let kit = json!({ "name": "Kit", "className": "Folder", "children": children });
        let map = json!({ "name": "game", "className": "DataModel", "children": [kit] });
        let map = serde_json::from_value::<SourcemapNode>(map).unwrap();
        let text = |asked: &str| {
            let mut texts = texts.iter();
            texts.find_map(|(name, text)| (file(name) == asked).then_some(*text))
        };
        let keys = Keys::new(&map, &[b"1"], text);
        let keys = texts.iter().map(|(name, _)| keys.of_script(&file(name)));
        keys.map(Option::unwrap).collect()
    }

    #[test]
    fn a_script_is_checked_again_once_something_it_can_reach_changes() {
        let texts = [
            (
                "Main",
                "local Shop = require(script.Parent.Shop) print(workspace.Door)",
            ),
            (
                "Shop",
                "return require(script.Parent:WaitForChild(\"Price\"))",
            ),
            ("Price", "return 5 -- not for Main"),
            ("Rain", "return require(\"./Cloud\")"),
            ("Cloud", "return {}"),
        ];
        let first = keys_of(&texts, "Wall");
        let differ = |keys: Vec<String>| {
            let names = texts.iter().map(|(name, _)| *name);
            let both = names.zip(first.iter().zip(&keys));
            let names = both.filter(|(_, (one, other))| one != other);
            names.map(|(name, _)| name).collect::<Vec<_>>().join(" ")
        };
        let with = |name: &str, text: &'static str| {
            let texts = texts.map(|(known, old)| (known, if known == name { text } else { old }));
            differ(keys_of(&texts, "Wall"))
        };
        assert_eq!(with("Price", "return 6"), "Main Shop Price");
        assert_eq!(with("Cloud", "return 6"), "Rain Cloud");
        assert_eq!(with("Main", "print()"), "Main");
        // An instance of a name the script says makes it another too.
        assert_eq!(differ(keys_of(&texts, "Door")), "Main");
        assert_eq!(differ(keys_of(&texts, "Window")), "");
    }

    /// Luau run in the game is checked again with the scripts it names.
    #[test]
    fn a_chunk_is_checked_again_once_a_script_it_names_changes() {
        let key = |shop: &str, rain: &str, chunk: &str| {
            let module = |name: &str| json!({ "name": name, "className": "ModuleScript", "filePaths": [name] });
            let map = json!({ "name": "game", "className": "DataModel", "children": [module("Shop"), module("Rain")] });
            let map = serde_json::from_value::<SourcemapNode>(map).unwrap();
            let text = |asked: &str| Some(if asked == "Shop" { shop } else { rain });
            Keys::new(&map, &[b"1"], text).of_chunk(chunk)
        };
        let chunk = "return require(game.Shop).Price";
        let first = key("return {}", "return {}", chunk);
        assert_eq!(first, key("return {}", "return 1", chunk));
        assert_ne!(first, key("return 1", "return {}", chunk));
        assert_ne!(
            first,
            key("return {}", "return {}", "return require(game.Shop).Cost")
        );

        let mut kept = Kept::new(None);
        assert!(!kept.is_stale());
        kept.seen -= NOTED + 1;
        assert!(kept.is_stale());
    }

    #[test]
    fn results_of_two_agents_are_both_kept() {
        let root = crate::tests::support::temp_dir("kept-types");
        let one = |key: &str, told| Results::from([(key.to_string(), Kept::new(told))]);
        let said = vec![(3, 9, "TypeError".to_string(), "no".to_string())];
        keep(&root, one("a", Some(said.clone())), [], 1).unwrap();
        keep(&root, one("b", None), [], 1).unwrap();
        let kept = results(&root);
        assert_eq!(kept["a"].told, Some(said));
        assert_eq!(kept["b"].told, None);
    }

    #[test]
    fn a_full_store_loses_what_was_not_used_for_longest() {
        let root = crate::tests::support::temp_dir("full-types");
        let old = (0..KEPT * 100).map(|at| {
            let (seen, told) = (at as u64, None);
            (at.to_string(), Kept { seen, told })
        });
        keep(&root, old.collect(), [], 1).unwrap();
        let new = Results::from([("new".to_string(), Kept::new(None))]);
        keep(&root, new, [&"0".to_string()], 1).unwrap();
        let kept = results(&root);
        let has = |key: &str| kept.contains_key(key);
        assert_eq!(
            [has("0"), has("1"), has("799"), has("new")],
            [true, false, true, true]
        );
    }
}
