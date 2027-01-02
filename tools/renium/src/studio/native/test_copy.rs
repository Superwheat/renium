//! Puts the scripts a test tries into the copy that Studio writes of the place
//! for it. The copy is a place file, also where Studio keeps it in memory; only the parts that name instances and
//! hold scripts are read, the others stay as Studio wrote them.
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::automation::luau_random as random;
use crate::system::LockRecover;

/// What a test does with one script.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub(crate) struct Swap {
    pub(crate) path: Vec<String>,
    pub(crate) class: String,
    pub(crate) run_context: Option<String>,
    /// Its file is the `init` of a folder, which a new one takes the place of.
    #[serde(default)]
    pub(crate) holds: bool,
    /// The bytes of the project's version; a new script has none.
    pub(crate) length: Option<usize>,
    /// Neither this nor `patches` takes the script out.
    pub(crate) source: Option<String>,
    pub(crate) patches: Vec<random::Patch>,
}

impl Swap {
    pub(crate) fn goes(&self) -> bool {
        self.source.is_none() && self.patches.is_empty()
    }
}

/// Waits for a test, whose server names the copy of the place it is about to
/// open in `folder` and goes on once that folder is gone. An ordinary Play and
/// an engine without a window leave the copy itself there and wait until it is
/// ready.
struct Waiting {
    folder: PathBuf,
    work: JoinHandle<Result<()>>,
}

static WAITING: Mutex<BTreeMap<u32, Waiting>> = Mutex::new(BTreeMap::new());

/// Has the next test that this Studio starts run `swaps`.
pub(crate) fn try_scripts(pid: u32, swaps: &[Swap]) -> Result<()> {
    wait_in(format!("test-copy-{pid}"), pid, swaps).map(drop)
}

/// As `try_scripts`, for an engine that is told the folder this returns.
pub(crate) fn try_in_engine(pid: u32, swaps: &[Swap]) -> Result<PathBuf> {
    let now = std::time::UNIX_EPOCH.elapsed()?.as_millis();
    wait_in(format!("test-copy-{pid}-{now}"), pid, swaps)
}

fn wait_in(name: String, pid: u32, swaps: &[Swap]) -> Result<PathBuf> {
    let _ = scripts_tried(pid);
    let folder = crate::app::update::user_data_dir()?.join(name);
    if folder.exists() {
        fs::remove_dir_all(&folder)?;
    }
    fs::create_dir_all(&folder)?;
    let (at, swaps) = (folder.clone(), swaps.to_vec());
    let work = thread::spawn(move || {
        let put = put_into_copy(&at, &swaps);
        if put.is_err() {
            let _ = fs::remove_dir_all(&at);
        }
        put
    });
    let waiting = Waiting {
        folder: folder.clone(),
        work,
    };
    WAITING.lock_recover().insert(pid, waiting);
    Ok(folder)
}

/// How it is told that no test asked for its copy.
pub(crate) const NOT_ASKED: &str =
    "the server of the test opened its place without waiting for them";

/// Ends what `try_scripts` began, and tells whether the test has the scripts.
pub(crate) fn scripts_tried(pid: u32) -> Result<()> {
    let waiting = WAITING.lock_recover().remove(&pid);
    let Waiting { folder, work } = waiting.context("no scripts were to be tried")?;
    let _ = fs::remove_dir_all(&folder);
    let put = work.join();
    put.unwrap_or_else(|_| bail!("Renium stopped while it put them into the test"))
}

fn put_into_copy(folder: &Path, swaps: &[Swap]) -> Result<()> {
    let (named, left) = (folder.join("place"), folder.join("place.rbxl"));
    while !named.exists() {
        if left.exists() {
            let taken = folder.join("taken.rbxl");
            fs::rename(&left, &taken)?;
            fs::write(&taken, with_swaps(&fs::read(&taken)?, swaps)?)?;
            return Ok(fs::rename(taken, folder.join("ready.rbxl"))?);
        }
        ensure!(
            folder.exists(),
            "{NOT_ASKED}. Its Studio runs without the current helper of Renium; `rbx ro` opens it again with that"
        );
        thread::sleep(Duration::from_millis(3));
    }
    let copy = fs::read_to_string(&named)?;
    ensure!(
        !copy.is_empty(),
        "the copy that Studio made of the place was not found"
    );
    fs::rename(named, folder.join("taken"))?;
    fs::write(&copy, with_swaps(&fs::read(&copy)?, swaps)?)?;
    let _ = fs::remove_dir_all(folder);
    Ok(())
}

const MAGIC: &[u8] = b"<roblox!\x89\xff\r\n\x1a\n\0\0";
const HEADER: usize = 32;
const STRING: u8 = 1;
const ENUM: u8 = 0x12;
const ZSTD: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];

struct Chunk<'a> {
    whole: &'a [u8],
    data: &'a [u8],
    packed: bool,
    length: usize,
}

impl<'a> Chunk<'a> {
    fn all(mut rest: &'a [u8]) -> Result<Vec<Self>> {
        let mut chunks = Vec::new();
        while !rest.is_empty() {
            let mut head = Reader(rest);
            head.bytes(4)?;
            let (packed, length) = (head.number()?, head.number()?);
            head.number()?;
            let data = head.bytes(if packed == 0 { length } else { packed })?;
            chunks.push(Self {
                whole: &rest[..16 + data.len()],
                data,
                packed: packed > 0,
                length,
            });
            rest = head.0;
        }
        Ok(chunks)
    }

    fn kind(&self) -> &[u8] {
        &self.whole[..4]
    }

    fn read(&self) -> Result<Cow<'a, [u8]>> {
        Ok(if !self.packed {
            Cow::Borrowed(self.data)
        } else if self.data.starts_with(&ZSTD) {
            Cow::Owned(zstd::bulk::decompress(self.data, self.length)?)
        } else {
            Cow::Owned(lz4_flex::block::decompress(self.data, self.length)?)
        })
    }

    /// The type and the name of the property this holds.
    fn property(&self) -> Result<(usize, Vec<u8>)> {
        let start = if self.packed && self.data.starts_with(&ZSTD) {
            let mut start = Vec::new();
            let data = zstd::stream::read::Decoder::with_buffer(self.data)?;
            data.take(128).read_to_end(&mut start)?;
            Cow::Owned(start)
        } else {
            self.read()?
        };
        let mut start = Reader(&start);
        Ok((start.number()?, start.string()?.to_vec()))
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn bytes(&mut self, count: usize) -> Result<&'a [u8]> {
        let (bytes, rest) = (self.0.split_at_checked(count)).context("Studio's copy ends early")?;
        self.0 = rest;
        Ok(bytes)
    }

    fn number(&mut self) -> Result<usize> {
        Ok(u32::from_le_bytes(self.bytes(4)?.try_into()?) as usize)
    }

    fn string(&mut self) -> Result<&'a [u8]> {
        let length = self.number()?;
        self.bytes(length)
    }

    fn referents(&mut self, count: usize) -> Result<Vec<i32>> {
        let bytes = self.bytes(count * 4)?;
        let mut last = 0i32;
        let referents = (0..count).map(|at| {
            let part = |row: usize| u32::from(bytes[row * count + at]);
            let value = part(0) << 24 | part(1) << 16 | part(2) << 8 | part(3);
            last = last.wrapping_add((value >> 1) as i32 ^ -((value & 1) as i32));
            last
        });
        Ok(referents.collect())
    }
}

fn put_string(out: &mut Vec<u8>, text: &[u8]) {
    out.extend((text.len() as u32).to_le_bytes());
    out.extend(text);
}

/// Numbers with their first bytes together, then their second ones and so on.
fn put_numbers(out: &mut Vec<u8>, values: &[u32]) {
    for row in 0..4 {
        out.extend(values.iter().map(|value| value.to_be_bytes()[row]));
    }
}

fn put_referents(out: &mut Vec<u8>, referents: &[i32]) {
    let mut last = 0i32;
    let values = referents.iter().map(|&referent| {
        let step = referent.wrapping_sub(last);
        last = referent;
        (step << 1 ^ step >> 31) as u32
    });
    put_numbers(out, &values.collect::<Vec<_>>());
}

fn put_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend(kind);
    out.extend(0u32.to_le_bytes());
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(0u32.to_le_bytes());
    out.extend(data);
}

fn property(kind: usize, name: &str, form: u8) -> Vec<u8> {
    let mut data = (kind as u32).to_le_bytes().to_vec();
    put_string(&mut data, name.as_bytes());
    data.push(form);
    data
}

/// The values of a property that holds texts.
fn texts<'a>(data: &'a [u8], what: &str, count: usize) -> Result<Vec<&'a [u8]>> {
    let mut data = Reader(data);
    data.number()?;
    data.string()?;
    let form = data.bytes(1)?[0];
    ensure!(
        form == STRING,
        "this Studio writes the {what} of instances in a form (0x{form:02x}) that this Renium does not know"
    );
    (0..count).map(|_| data.string()).collect()
}

/// An instance by its number in the copy, or a new one by its place in `added`.
#[derive(Clone, Copy, PartialEq)]
struct Of {
    kind: usize,
    at: usize,
}

struct Added {
    class: String,
    name: String,
    source: Option<String>,
    run_context: Option<String>,
    parent: i32,
}

struct Place<'a> {
    kinds: Vec<(String, Vec<i32>)>,
    of: Vec<Of>,
    names: Vec<&'a [u8]>,
    /// The children of an instance are `children[starts[n]..starts[n + 1]]`,
    /// those of none under the last number.
    children: Vec<i32>,
    starts: Vec<usize>,
    sources: BTreeMap<usize, Vec<Cow<'a, [u8]>>>,
    changed: HashSet<usize>,
    gone: HashSet<i32>,
    taken: HashSet<i32>,
    added: Vec<Added>,
    /// The folders whose children new scripts take over, by these.
    folders: HashMap<i32, i32>,
}

impl Place<'_> {
    fn class(&self, instance: i32) -> &str {
        match self.of.get(instance as usize) {
            Some(of) => &self.kinds[of.kind].0,
            None => &self.added[instance as usize - self.of.len()].class,
        }
    }

    fn named(&self, parents: &[i32], name: &str) -> Vec<i32> {
        let mut found = Vec::new();
        for &parent in parents {
            let holder = *self.folders.get(&parent).unwrap_or(&parent) as usize;
            if holder < self.of.len() {
                let children = &self.children[self.starts[holder]..self.starts[holder + 1]];
                let named = |child: &&i32| self.names[**child as usize] == name.as_bytes();
                found.extend(children.iter().filter(named));
            }
        }
        let added = self.added.iter().enumerate();
        let added = added.filter(|(_, it)| it.name == name && parents.contains(&it.parent));
        found.extend(added.map(|(at, _)| (self.of.len() + at) as i32));
        found.retain(|instance| !self.gone.contains(instance));
        found
    }

    fn service(&self, name: &str) -> Vec<i32> {
        let roots = &self.children[self.starts[self.of.len()]..];
        let service = roots.iter().filter(|root| self.class(**root) == name);
        service.copied().collect()
    }

    fn source(&self, instance: i32) -> Option<&[u8]> {
        let of = self.of.get(instance as usize)?;
        Some(&self.sources.get(&of.kind)?[of.at])
    }

    fn set(&mut self, instance: i32, source: Vec<u8>) {
        let Of { kind, at } = self.of[instance as usize];
        if let Some(sources) = self.sources.get_mut(&kind) {
            sources[at] = Cow::Owned(source);
            self.changed.insert(kind);
        }
    }

    /// The script a swap means: of several with one path the one as long as the
    /// project's, each of them once.
    fn script(&self, swap: &Swap) -> Option<i32> {
        let (service, path) = swap.path.split_first()?;
        let mut found = self.service(service);
        for name in path {
            found = self.named(&found, name);
        }
        found.retain(|it| {
            (*it as usize) < self.of.len()
                && self.class(*it) == swap.class
                && !self.taken.contains(it)
        });
        let same = |it: &&i32| self.source(**it).map(<[u8]>::len) == swap.length;
        (found.iter().find(same)).or(found.first()).copied()
    }

    fn put(&mut self, swap: &Swap) -> Result<()> {
        if swap.length.is_none() {
            return self.add(swap);
        }
        let script = self.script(swap);
        let script = script.context("it is not in the place. Push the project first")?;
        self.taken.insert(script);
        if let Some(source) = &swap.source {
            self.set(script, source.clone().into_bytes());
        } else if swap.goes() {
            let children = self.starts[script as usize]..self.starts[script as usize + 1];
            if (self.children[children].iter()).all(|it| self.gone.contains(it))
                && self.added.iter().all(|it| it.parent != script)
            {
                self.gone.insert(script);
            } else {
                // What stands below a script stays there.
                self.set(script, b"return nil".to_vec());
            }
        } else {
            let source = std::str::from_utf8(self.source(script).unwrap_or_default());
            let fits = source.ok().filter(|text| {
                (swap.patches.iter())
                    .all(|it| text.get(it.0..).is_some_and(|at| at.starts_with(&it.1)))
            });
            let source =
                fits.context("its text in Studio is not the project's. Push the project first")?;
            let source = random::patched(source, &swap.patches);
            self.set(script, source.into_bytes());
        }
        Ok(())
    }

    fn add(&mut self, swap: &Swap) -> Result<()> {
        let [service, folders @ .., name] = &swap.path[..] else {
            bail!("it has no place");
        };
        let mut parents = self.service(service);
        let mut under = *parents.first().context("the place has no such service")?;
        for folder in folders {
            parents = self.named(&parents, folder);
            under = match parents.first() {
                Some(parent) => *parent,
                None => self.new_instance("Folder", folder, under),
            };
            if parents.is_empty() {
                parents.push(under);
            }
        }
        let folder = self
            .named(&parents, name)
            .into_iter()
            .find(|it| swap.holds && self.class(*it) == "Folder" && (*it as usize) < self.of.len());
        let added = self.new_instance(&swap.class, name, under);
        if let Some(folder) = folder {
            self.gone.insert(folder);
            self.folders.insert(added, folder);
        }
        let added = &mut self.added[added as usize - self.of.len()];
        added.source.clone_from(&swap.source);
        added.run_context.clone_from(&swap.run_context);
        Ok(())
    }

    fn new_instance(&mut self, class: &str, name: &str, parent: i32) -> i32 {
        self.added.push(Added {
            class: class.to_string(),
            name: name.to_string(),
            source: None,
            run_context: None,
            parent,
        });
        (self.of.len() + self.added.len() - 1) as i32
    }

    /// The chunks of the new instances: what they are and what they hold.
    fn new_chunks(&self) -> (usize, Vec<u8>, Vec<u8>) {
        let mut classes = BTreeMap::<_, Vec<_>>::new();
        for (at, added) in self.added.iter().enumerate() {
            let kind = (added.class.as_str(), added.run_context.as_deref());
            let referent = (self.of.len() + at) as i32;
            classes.entry(kind).or_default().push((referent, added));
        }
        let (mut instances, mut properties) = (Vec::new(), Vec::new());
        for (at, ((class, context), added)) in classes.iter().enumerate() {
            let kind = self.kinds.len() + at;
            let mut data = (kind as u32).to_le_bytes().to_vec();
            put_string(&mut data, class.as_bytes());
            data.push(0);
            data.extend((added.len() as u32).to_le_bytes());
            let referents = added.iter().map(|it| it.0).collect::<Vec<_>>();
            put_referents(&mut data, &referents);
            put_chunk(&mut instances, b"INST", &data);
            let mut names = property(kind, "Name", STRING);
            for (_, it) in added {
                put_string(&mut names, it.name.as_bytes());
            }
            put_chunk(&mut properties, b"PROP", &names);
            if added.iter().any(|it| it.1.source.is_some()) {
                let mut sources = property(kind, "Source", STRING);
                for (_, it) in added {
                    put_string(
                        &mut sources,
                        it.source.as_deref().unwrap_or_default().as_bytes(),
                    );
                }
                put_chunk(&mut properties, b"PROP", &sources);
            }
            if let Some(context) = context {
                let context = match *context {
                    "Server" => 1,
                    "Client" => 2,
                    "Plugin" => 3,
                    _ => 0,
                };
                let mut contexts = property(kind, "RunContext", ENUM);
                put_numbers(&mut contexts, &vec![context; added.len()]);
                put_chunk(&mut properties, b"PROP", &contexts);
            }
        }
        (classes.len(), instances, properties)
    }
}

/// `copy` with the scripts of `swaps`.
fn with_swaps(copy: &[u8], swaps: &[Swap]) -> Result<Vec<u8>> {
    ensure!(
        copy.starts_with(MAGIC) && copy.len() > HEADER,
        "this Studio writes the place for a test in a form that this Renium does not know"
    );
    let chunks = Chunk::all(&copy[HEADER..])?;
    let mut kinds = Vec::<(String, Vec<i32>)>::new();
    let mut last_kind = 0;
    for (at, chunk) in chunks
        .iter()
        .enumerate()
        .filter(|(_, it)| it.kind() == b"INST")
    {
        let data = chunk.read()?;
        let mut data = Reader(&data);
        let kind = data.number()?;
        let class = String::from_utf8_lossy(data.string()?).into_owned();
        data.bytes(1)?;
        let count = data.number()?;
        ensure!(kind < chunks.len(), "a kind of Studio's copy has no number");
        if kinds.len() <= kind {
            kinds.resize(kind + 1, Default::default());
        }
        kinds[kind] = (class, data.referents(count)?);
        last_kind = at;
    }
    let count = kinds.iter().map(|(_, referents)| referents.len()).sum();
    let mut of = vec![Of { kind: 0, at: 0 }; count];
    for (kind, (_, referents)) in kinds.iter().enumerate() {
        for (at, &referent) in referents.iter().enumerate() {
            *of.get_mut(referent as usize)
                .context("an instance of Studio's copy has no number")? = Of { kind, at };
        }
    }
    let properties = chunks
        .par_iter()
        .enumerate()
        .filter(|(_, it)| it.kind() == b"PROP");
    let properties = properties.map(|(at, chunk)| Ok((at, chunk.property()?)));
    let properties = properties.collect::<Result<Vec<_>>>()?;
    let of_name = |name: &str| {
        let found = properties
            .par_iter()
            .filter(|(_, (_, it))| it == name.as_bytes());
        let read = found.map(|(at, (kind, _))| Ok((*at, *kind, chunks[*at].read()?)));
        read.collect::<Result<Vec<_>>>()
    };
    let (names_read, sources_read) = (of_name("Name")?, of_name("Source")?);
    let instances = |kind: usize| {
        kinds
            .get(kind)
            .context("a property of Studio's copy has no kind")
    };
    let mut names = vec![&b""[..]; count];
    for (_, kind, data) in &names_read {
        let (_, referents) = instances(*kind)?;
        for (referent, name) in referents.iter().zip(texts(data, "names", referents.len())?) {
            names[*referent as usize] = name;
        }
    }
    let mut sources = BTreeMap::new();
    for (_, kind, data) in &sources_read {
        let texts = texts(data, "scripts", instances(*kind)?.1.len())?;
        sources.insert(*kind, texts.into_iter().map(Cow::Borrowed).collect());
    }
    let parents = chunks.iter().position(|it| it.kind() == b"PRNT");
    let parents_at = parents.context("Studio's copy has no tree")?;
    let data = chunks[parents_at].read()?;
    let mut data = Reader(&data);
    data.bytes(1)?;
    let entries = data.number()?;
    let (mut child, mut parent) = (data.referents(entries)?, data.referents(entries)?);
    let slot = |parent: i32| usize::try_from(parent).map_or(count, |it| it.min(count));
    let mut starts = vec![0; count + 2];
    parent.iter().for_each(|&it| starts[slot(it) + 1] += 1);
    (1..starts.len()).for_each(|at| starts[at] += starts[at - 1]);
    let (mut next, mut children) = (starts.clone(), vec![0; entries]);
    for (&child, &parent) in child.iter().zip(&parent) {
        ensure!(
            (child as usize) < count,
            "the tree of Studio's copy has an unknown instance"
        );
        children[next[slot(parent)]] = child;
        next[slot(parent)] += 1;
    }
    let mut place = Place {
        kinds,
        of,
        names,
        children,
        starts,
        sources,
        changed: HashSet::new(),
        gone: HashSet::new(),
        taken: HashSet::new(),
        added: Vec::new(),
        folders: HashMap::new(),
    };
    let failed = swaps.iter().filter_map(|swap| {
        let error = place.put(swap).err()?;
        Some(format!("{}: {error:#}", swap.path.join(".")))
    });
    let failed = failed.collect::<Vec<_>>();
    ensure!(failed.is_empty(), "{}", failed.join("; "));

    let mut written = HashMap::new();
    for (at, kind, _) in &sources_read {
        if place.changed.contains(kind) {
            let mut data = property(*kind, "Source", STRING);
            place.sources[kind]
                .iter()
                .for_each(|text| put_string(&mut data, text));
            written.insert(*at, (b"PROP", data));
        }
    }
    if !place.gone.is_empty() || !place.added.is_empty() {
        let kept = child
            .iter()
            .zip(&parent)
            .filter(|(it, _)| !place.gone.contains(it));
        let taken = place.folders.iter().map(|(new, folder)| (*folder, *new));
        let taken = taken.collect::<HashMap<_, _>>();
        let under = |parent: &i32| *taken.get(parent).unwrap_or(parent);
        (child, parent) = kept.map(|(child, parent)| (*child, under(parent))).unzip();
        child.extend((0..place.added.len()).map(|at| (count + at) as i32));
        parent.extend(place.added.iter().map(|it| it.parent));
        let mut data = vec![0];
        data.extend((child.len() as u32).to_le_bytes());
        put_referents(&mut data, &child);
        put_referents(&mut data, &parent);
        written.insert(parents_at, (b"PRNT", data));
    }
    let (new_kinds, new_instances, new_properties) = place.new_chunks();
    let mut made = Vec::with_capacity(copy.len() + copy.len() / 8);
    made.extend(MAGIC);
    made.extend(((place.kinds.len() + new_kinds) as u32).to_le_bytes());
    made.extend(((count + place.added.len()) as u32).to_le_bytes());
    made.extend(&copy[24..HEADER]);
    for (at, chunk) in chunks.iter().enumerate() {
        if at == parents_at {
            made.extend(&new_properties);
        }
        match written.get(&at) {
            Some((kind, data)) => put_chunk(&mut made, kind, data),
            None => made.extend(chunk.whole),
        }
        if at == last_kind {
            made.extend(&new_instances);
        }
    }
    Ok(made)
}

#[cfg(test)]
mod tests {
    use rbx_dom_weak::types::{Enum, Variant};
    use rbx_dom_weak::{InstanceBuilder, WeakDom};

    use super::*;

    fn script(class: &str, name: &str, source: &str) -> InstanceBuilder {
        InstanceBuilder::new(class)
            .with_name(name)
            .with_property("Source", source.to_string())
    }

    fn copy() -> Vec<u8> {
        let service = |class: &str| InstanceBuilder::new(class).with_name(class);
        let folder = InstanceBuilder::new("Folder").with_name("Shop");
        let root = InstanceBuilder::new("DataModel").with_children([
            service("Workspace").with_child(InstanceBuilder::new("Part").with_name("Floor")),
            // A place names its services as it likes.
            InstanceBuilder::new("ServerScriptService")
                .with_name("Server")
                .with_child(script("Script", "Main", "print('main')"))
                .with_child(script("Script", "Twice", "print('one')"))
                .with_child(script("Script", "Twice", "print('the other')"))
                .with_child(folder.with_child(script("Script", "Sell", "print('sell')"))),
            service("ReplicatedStorage")
                .with_child(
                    script("ModuleScript", "Kit", "return {}").with_child(script(
                        "ModuleScript",
                        "Part",
                        "return 1",
                    )),
                )
                .with_child(script("ModuleScript", "Old", "return 2")),
        ]);
        let dom = WeakDom::new(root);
        let mut out = Vec::new();
        rbx_binary::to_writer(&mut out, &dom, dom.root().children()).unwrap();
        out
    }

    fn told(copy: &[u8]) -> Vec<String> {
        fn tell(dom: &WeakDom, at: rbx_dom_weak::types::Ref, path: &str, out: &mut Vec<String>) {
            for child in dom.get_by_ref(at).unwrap().children() {
                let it = dom.get_by_ref(*child).unwrap();
                let path = format!("{path}/{}", it.name);
                let source = it.properties.get(&"Source".into());
                let source = match source {
                    Some(Variant::String(text)) => format!(": {text}"),
                    _ => String::new(),
                };
                let context = match it.properties.get(&"RunContext".into()) {
                    Some(Variant::Enum(context)) if *context != Enum::from_u32(0) => {
                        format!(" runs as {}", context.to_u32())
                    }
                    _ => String::new(),
                };
                out.push(format!("{} {path}{context}{source}", it.class));
                tell(dom, *child, &path, out);
            }
        }
        let dom = rbx_binary::from_reader(copy).unwrap();
        let mut out = Vec::new();
        tell(&dom, dom.root_ref(), "", &mut out);
        out.sort();
        out
    }

    fn swap(path: &str, class: &str, was: Option<&str>, source: Option<&str>) -> Swap {
        Swap {
            path: path.split('/').map(str::to_string).collect(),
            class: class.to_string(),
            length: was.map(str::len),
            source: source.map(str::to_string),
            ..Swap::default()
        }
    }

    /// What is in `after` and not in `before`, and the other way round.
    fn differs(before: &[String], after: &[String]) -> Vec<String> {
        let lacks = |sign: &str, all: &[String], other: &[String]| {
            let own = all.iter().filter(|line| !other.contains(line));
            own.map(|line| format!("{sign} {line}")).collect::<Vec<_>>()
        };
        [lacks("-", before, after), lacks("+", after, before)].concat()
    }

    #[test]
    fn the_copy_of_a_test_gets_other_scripts_and_keeps_the_rest() {
        let copy = copy();
        let was = told(&copy);
        assert_eq!(told(&with_swaps(&copy, &[]).unwrap()), was);
        let mut patch = swap(
            "ReplicatedStorage/Old",
            "ModuleScript",
            Some("return 2"),
            None,
        );
        patch.patches = vec![random::Patch(7, "2".into(), "3".into())];
        let made = with_swaps(
            &copy,
            &[
                swap(
                    "ServerScriptService/Main",
                    "Script",
                    Some("print('main')"),
                    Some("print('tried')"),
                ),
                swap(
                    "ServerScriptService/Twice",
                    "Script",
                    Some("print('the other')"),
                    Some("return"),
                ),
                patch,
            ],
        );
        assert_eq!(
            differs(&was, &told(&made.unwrap())),
            [
                "- ModuleScript /ReplicatedStorage/Old: return 2",
                "- Script /Server/Main: print('main')",
                "- Script /Server/Twice: print('the other')",
                "+ ModuleScript /ReplicatedStorage/Old: return 3",
                "+ Script /Server/Main: print('tried')",
                "+ Script /Server/Twice: return",
            ]
        );
    }

    #[test]
    fn a_test_gains_and_loses_scripts() {
        let copy = copy();
        let mut client = swap(
            "ReplicatedStorage/New/Deep/Hud",
            "Script",
            None,
            Some("return 9"),
        );
        client.run_context = Some("Client".into());
        let made = with_swaps(
            &copy,
            &[
                client,
                swap(
                    "ReplicatedStorage/New/Deep/Rules",
                    "ModuleScript",
                    None,
                    Some("return 8"),
                ),
                swap(
                    "ServerScriptService/Shop/Buy",
                    "Script",
                    None,
                    Some("return 7"),
                ),
                swap(
                    "ReplicatedStorage/Kit",
                    "ModuleScript",
                    Some("return {}"),
                    None,
                ),
                swap(
                    "ServerScriptService/Shop/Sell",
                    "Script",
                    Some("print('sell')"),
                    None,
                ),
            ],
        );
        assert_eq!(
            differs(&told(&copy), &told(&made.unwrap())),
            [
                "- ModuleScript /ReplicatedStorage/Kit: return {}",
                "- Script /Server/Shop/Sell: print('sell')",
                "+ Folder /ReplicatedStorage/New",
                "+ Folder /ReplicatedStorage/New/Deep",
                // Something stands below it, so it stays and does nothing.
                "+ ModuleScript /ReplicatedStorage/Kit: return nil",
                "+ ModuleScript /ReplicatedStorage/New/Deep/Rules: return 8",
                "+ Script /ReplicatedStorage/New/Deep/Hud runs as 2: return 9",
                "+ Script /Server/Shop/Buy: return 7",
            ]
        );
    }

    #[test]
    fn a_new_module_takes_the_place_of_a_folder_of_its_name() {
        let copy = copy();
        let new = |path: &str, source: &str| swap(path, "ModuleScript", None, Some(source));
        let holder = |path: &str, source: &str| Swap {
            holds: true,
            ..new(path, source)
        };
        let swaps = [
            holder("ServerScriptService/Shop", "return 1"),
            holder("ReplicatedStorage/Kits", "return 2"),
            new("ServerScriptService/Shop/Tax", "return 3"),
            new("ReplicatedStorage/Kits/Packed", "return 4"),
            new("ReplicatedStorage/Old/Part", "return 5"),
            swap(
                "ServerScriptService/Shop/Sell",
                "Script",
                Some("print('sell')"),
                Some("print('sold')"),
            ),
            swap(
                "ReplicatedStorage/Old",
                "ModuleScript",
                Some("return 2"),
                None,
            ),
        ];
        let made = with_swaps(&copy, &swaps).unwrap();
        assert_eq!(
            differs(&told(&copy), &told(&made)),
            [
                "- Folder /Server/Shop",
                "- ModuleScript /ReplicatedStorage/Old: return 2",
                "- Script /Server/Shop/Sell: print('sell')",
                "+ ModuleScript /ReplicatedStorage/Kits/Packed: return 4",
                "+ ModuleScript /ReplicatedStorage/Kits: return 2",
                "+ ModuleScript /ReplicatedStorage/Old/Part: return 5",
                "+ ModuleScript /ReplicatedStorage/Old: return nil",
                "+ ModuleScript /Server/Shop/Tax: return 3",
                "+ ModuleScript /Server/Shop: return 1",
                "+ Script /Server/Shop/Sell: print('sold')",
            ]
        );
    }

    #[test]
    fn a_script_that_is_not_in_the_copy_is_named() {
        let mut patch = swap(
            "ServerScriptService/Main",
            "Script",
            Some("print('main')"),
            None,
        );
        patch.patches = vec![random::Patch(0, "other".into(), String::new())];
        let gone = swap("ServerScriptService/Gone", "Script", Some("1"), Some("2"));
        let error = with_swaps(&copy(), &[patch, gone]).unwrap_err();
        assert_eq!(
            error.to_string(),
            "ServerScriptService.Main: its text in Studio is not the project's. Push the project first; ServerScriptService.Gone: it is not in the place. Push the project first"
        );
        assert!(with_swaps(b"<roblox xmlns", &[]).is_err());
    }

    #[test]
    fn only_the_test_that_asks_for_its_copy_has_the_scripts() {
        const NAME: &str = "studio::native::test_copy::tests::only_the_test_that_asks_for_its_copy_has_the_scripts";
        if !crate::tests::support::runs_for_a_new_user(NAME) {
            return;
        }
        let swaps = [swap(
            "ServerScriptService/Main",
            "Script",
            Some("print('main')"),
            Some("tried"),
        )];
        let has_them = |place: &Path| {
            told(&fs::read(place).unwrap()).contains(&"Script /Server/Main: tried".to_string())
        };
        let until = |done: &dyn Fn() -> bool| {
            let begun = std::time::Instant::now();
            while !done() {
                assert!(begun.elapsed() < Duration::from_secs(20));
                thread::sleep(Duration::from_millis(3));
            }
        };
        let pid = 4_000_000_001;
        // An ordinary Play names its copy, and goes on once the folder is gone.
        try_scripts(pid, &swaps).unwrap();
        let waits = crate::app::update::user_data_dir().unwrap();
        let waits = waits.join(format!("test-copy-{pid}"));
        let place = crate::tests::support::temp_dir("tried").join("server.rbxl");
        fs::write(&place, copy()).unwrap();
        let named = waits.join("naming");
        fs::write(&named, place.to_str().unwrap()).unwrap();
        fs::rename(named, waits.join("place")).unwrap();
        until(&|| !waits.exists());
        assert!(has_them(&place));
        scripts_tried(pid).unwrap();
        assert!(scripts_tried(pid).is_err());

        // An engine without a window leaves the copy where it was told to.
        let waits = try_in_engine(pid, &swaps).unwrap();
        fs::write(waits.join("writing"), copy()).unwrap();
        fs::rename(waits.join("writing"), waits.join("place.rbxl")).unwrap();
        let ready = waits.join("ready.rbxl");
        until(&|| ready.exists());
        assert!(has_them(&ready));
        scripts_tried(pid).unwrap();
        assert!(!waits.exists());

        // A test that did not ask runs without them, and the next ends its wait.
        let unasked = try_in_engine(pid, &swaps).unwrap();
        try_scripts(pid, &swaps).unwrap();
        assert!(!unasked.exists());
        let error = scripts_tried(pid).unwrap_err().to_string();
        assert!(error.contains(NOT_ASKED), "{error}");
    }

    #[test]
    fn the_server_of_a_test_finds_the_scripts_in_its_copy() {
        let root = crate::tests::support::temp_dir("test-copy");
        let folder = root.join("waits");
        fs::create_dir_all(&folder).unwrap();
        let place = root.join("server.rbxl");
        fs::write(&place, copy()).unwrap();
        fs::write(folder.join("place"), place.to_str().unwrap()).unwrap();
        let swaps = [swap(
            "ServerScriptService/Main",
            "Script",
            Some("print('main')"),
            Some("tried"),
        )];
        put_into_copy(&folder, &swaps).unwrap();
        let used = told(&fs::read(&place).unwrap());
        assert!(used.contains(&"Script /Server/Main: tried".to_string()));
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("place.rbxl"), copy()).unwrap();
        put_into_copy(&folder, &swaps).unwrap();
        assert_eq!(told(&fs::read(folder.join("ready.rbxl")).unwrap()), used);
        fs::remove_dir_all(&folder).unwrap();
        let error = put_into_copy(&folder, &swaps).unwrap_err();
        assert!(error.to_string().contains("without waiting"), "{error}");
    }
}
