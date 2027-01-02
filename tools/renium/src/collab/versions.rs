//! What this folder and the room had in common, kept over the end of a
//! session: for each file the versions its present one was made from, and what
//! they held. With it, two versions made apart are merged from the one both
//! come from, whether they met after a second or after a restart.
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::document::{Base, Content};
use crate::system::files::fnv1a;

const FOLDER: &str = "collab";
const LOCK_WAIT: Duration = Duration::from_secs(3);
/// How many versions of a file are remembered. Who was away for longer than
/// this finds nothing in common with the others any more.
const MOST_STEPS: usize = 512;
/// A log is written anew once it holds this much beside twice what counts.
const SLACK: u64 = 48 << 20;

/// One version of a file: what it holds, and how often the file had held the
/// same before.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct VersionId {
    hash: u64,
    again: u32,
}

const GONE: u64 = 0;

pub(crate) fn hash_of(content: Option<&Content>) -> u64 {
    content.map_or(GONE, |content| match content {
        Content::Text(text) => fnv1a(text.as_bytes()),
        Content::Binary(bytes) => fnv1a(bytes),
    })
}

impl VersionId {
    pub(crate) fn first(hash: u64) -> Self {
        Self { hash, again: 0 }
    }

    pub(crate) fn hash(self) -> u64 {
        self.hash
    }

    pub(crate) fn is_gone(self) -> bool {
        self.hash == GONE
    }

    fn read(text: &str) -> Option<Self> {
        let (hash, again) = text.split_once('.').unwrap_or((text, "0"));
        Some(Self {
            hash: u64::from_str_radix(hash, 16).ok()?,
            again: again.parse().ok()?,
        })
    }
}

impl std::fmt::Display for VersionId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.again {
            0 => write!(formatter, "{:x}", self.hash),
            again => write!(formatter, "{:x}.{again}", self.hash),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Step {
    id: VersionId,
    /// Made in this folder.
    mine: bool,
    /// What it was made from; two where it merged them.
    from: [Option<VersionId>; 2],
    /// Higher than that of every version it was made from, so that everybody
    /// has them in the same order and forgets the same ones first.
    age: u32,
}

/// The versions a file went through up to the one it is at, which is last.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Lineage {
    steps: Vec<Step>,
    /// The version that the next one merges with the last.
    also: Option<VersionId>,
}

impl Lineage {
    pub(crate) fn of(id: VersionId) -> Self {
        let step = Step {
            id,
            mine: false,
            from: [None; 2],
            age: 0,
        };
        Self {
            steps: vec![step],
            also: None,
        }
    }

    pub(crate) fn tip(&self) -> Option<VersionId> {
        self.steps.last().map(|step| step.id)
    }

    pub(crate) fn knows(&self, id: VersionId) -> bool {
        self.steps.iter().any(|step| step.id == id)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    pub(crate) fn len(&self) -> usize {
        self.steps.len()
    }

    /// Goes on to a version that holds `hash`.
    pub(crate) fn go_on(&mut self, hash: u64, mine: bool) -> VersionId {
        let same = self.steps.iter().filter(|step| step.id.hash == hash);
        let again = same.map(|step| step.id.again + 1).max().unwrap_or(0);
        let id = VersionId { hash, again };
        let from = [self.tip(), self.also.take()];
        let ages = self.steps.iter().map(|step| step.age.saturating_add(1));
        let age = ages.max().unwrap_or(0);
        self.steps.push(Step {
            id,
            mine,
            from,
            age,
        });
        self.shorten();
        id
    }

    fn shorten(&mut self) {
        let excess = self.steps.len().saturating_sub(MOST_STEPS);
        self.steps.drain(..excess);
    }

    /// The versions of both in one line, which is at the version of `other`.
    pub(crate) fn joined(&self, other: &Lineage) -> Self {
        let Some((tip, before)) = other.steps.split_last() else {
            return self.clone();
        };
        let both = |step: &Step| {
            let Some(own) = self.steps.iter().find(|own| own.id == step.id) else {
                return Step {
                    mine: false,
                    ..*step
                };
            };
            // Who only sees a content does not know where it is from. Of one
            // that two made alike the lower age is below all made from it.
            let known = [own, step]
                .into_iter()
                .min_by_key(|step| (step.from == [None; 2], step.age));
            Step {
                mine: own.mine,
                ..*known.unwrap_or(own)
            }
        };
        let own = self.steps.iter().filter(|step| !other.knows(step.id));
        let mut steps = own
            .copied()
            .chain(before.iter().map(both))
            .collect::<Vec<_>>();
        steps.sort_by_key(|step| (step.age, step.id.hash, step.id.again));
        steps.push(both(tip));
        let mut joined = Self {
            steps,
            also: self.tip().filter(|tip| !other.knows(*tip)),
        };
        joined.shorten();
        joined
    }

    /// The versions both know, the latest of this line first.
    pub(crate) fn common(&self, other: &Lineage) -> Vec<VersionId> {
        let ids = self.steps.iter().rev().map(|step| step.id);
        ids.filter(|id| other.knows(*id)).collect()
    }

    /// Whether this folder made a version that holds `hash`.
    pub(crate) fn has_made(&self, hash: u64) -> bool {
        (self.steps.iter()).any(|step| step.mine && step.id.hash == hash)
    }

    /// Whether this folder made a version that `other` knows nothing of.
    pub(crate) fn has_own_beyond(&self, other: &Lineage) -> bool {
        (self.steps.iter()).any(|step| step.mine && !other.knows(step.id))
    }

    pub(crate) fn text(&self) -> String {
        self.written(false)
    }

    /// One word for each version, with what it was made from where that is not
    /// just the one before it.
    fn written(&self, with_mine: bool) -> String {
        let mut text = String::with_capacity(self.steps.len() * 17);
        let (mut before, mut age) = (None, 0);
        for step in &self.steps {
            if !text.is_empty() {
                text.push(' ');
            }
            if with_mine && step.mine {
                text.push('!');
            }
            text.push_str(&step.id.to_string());
            if step.age != age {
                text.push_str(&format!("~{}", step.age));
            }
            age = step.age.saturating_add(1);
            if step.from != [before, None] {
                text.push(':');
                let from = step.from.iter().flatten().map(VersionId::to_string);
                text.push_str(&from.collect::<Vec<_>>().join(","));
            }
            before = Some(step.id);
        }
        text
    }

    pub(crate) fn read(text: &str) -> Option<Self> {
        let mut line = Self::default();
        for word in text.split(' ').filter(|word| !word.is_empty()) {
            let (mine, word) = match word.strip_prefix('!') {
                Some(word) => (true, word),
                None => (false, word),
            };
            let (id, from) = match word.split_once(':') {
                Some((id, from)) => {
                    let mut from = from.split(',').filter(|id| !id.is_empty());
                    let from = [from.next(), from.next()];
                    (id, from.map(|id| id.and_then(VersionId::read)))
                }
                None => (word, [line.tip(), None]),
            };
            let next = line
                .steps
                .last()
                .map_or(0, |step| step.age.saturating_add(1));
            let (id, age) = match id.split_once('~') {
                Some((id, age)) => (id, age.parse().ok()?),
                None => (id, next),
            };
            let id = VersionId::read(id)?;
            line.steps.push(Step {
                id,
                mine,
                from,
                age,
            });
        }
        line.shorten();
        Some(line)
    }
}

/// Merges two contents from the one before both.
type MergeOf<'a> =
    &'a dyn Fn(Option<&Option<Content>>, Option<&Content>, Option<&Content>) -> Option<Content>;

/// All that `ids` were made from.
fn origins(ids: &[VersionId], lines: [&Lineage; 2]) -> HashSet<VersionId> {
    let mut from = HashMap::<VersionId, Vec<VersionId>>::new();
    for step in lines.iter().flat_map(|line| &line.steps) {
        let known = from.entry(step.id).or_default();
        known.extend(step.from.iter().flatten());
    }
    let mut found = HashSet::new();
    let mut open = ids.to_vec();
    while let Some(id) = open.pop() {
        for origin in from.get(&id).into_iter().flatten() {
            if found.insert(*origin) {
                open.push(*origin);
            }
        }
    }
    found
}

/// Those of `ids` that none of the others was made from.
fn newest(ids: &[VersionId], lines: [&Lineage; 2]) -> Vec<VersionId> {
    let older = origins(ids, lines);
    let newest = ids.iter().copied().filter(|id| !older.contains(id));
    newest.collect()
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct Shared {
    /// Names the shared project over all the rooms it was in.
    pub(crate) room: String,
    pub(crate) invite: String,
    /// When the computer started, while the disk may not hold all files of the
    /// room that came to this folder: a power cut leaves them torn, and torn
    /// files are no work of anybody.
    pub(crate) arriving: Option<SystemTime>,
}

#[derive(Clone, Copy)]
struct Place {
    offset: u64,
    length: u64,
    is_text: bool,
}

pub(crate) struct Versions {
    path: PathBuf,
    file: File,
    end: u64,
    /// What the newest version of each file takes in the log.
    counts: u64,
    shared: Shared,
    lines: HashMap<String, Lineage>,
    held: HashMap<String, Vec<(VersionId, Place)>>,
    // Held as long as the session: one Renium at a time works in a folder.
    _lock: File,
}

fn open_log(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    let file = options.open(path);
    file.with_context(|| format!("Could not open {}", path.display()))
}

impl Versions {
    /// Opens what the folder at `root` kept of the session it was in.
    pub(crate) fn open(root: &Path) -> Result<Self> {
        crate::project::version_control::ensure_renium_local_state_ignored(root)?;
        let folder = root.join(".renium").join(FOLDER);
        std::fs::create_dir_all(&folder)
            .with_context(|| format!("Could not create {}", folder.display()))?;
        let lock = open_log(&folder.join("session.lock"))?;
        // A background process that takes over from another waits for its end.
        let started = Instant::now();
        let mut taken = lock.try_lock();
        while matches!(taken, Err(TryLockError::WouldBlock)) && started.elapsed() < LOCK_WAIT {
            std::thread::sleep(Duration::from_millis(50));
            taken = lock.try_lock();
        }
        match taken {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => bail!(
                "Another Renium already collaborates in {}; end its session there first",
                root.display()
            ),
            // A disk without locks, such as some network drives.
            Err(TryLockError::Error(_)) => {}
        }
        let path = folder.join("versions.bin");
        let mut versions = Self {
            file: open_log(&path)?,
            path,
            end: 0,
            counts: 0,
            shared: Shared::default(),
            lines: HashMap::new(),
            held: HashMap::new(),
            _lock: lock,
        };
        if versions.read_log().is_err() {
            versions.begin(Shared::default())?;
        }
        Ok(versions)
    }

    pub(crate) fn shared(&self) -> &Shared {
        &self.shared
    }

    /// Forgets everything for another room.
    pub(crate) fn begin(&mut self, shared: Shared) -> Result<()> {
        self.lines.clear();
        self.held.clear();
        self.counts = 0;
        self.end = 0;
        self.file.set_len(0)?;
        self.rename(shared)
    }

    /// Notes another address, or name, of the room.
    pub(crate) fn rename(&mut self, shared: Shared) -> Result<()> {
        self.shared = shared;
        let bytes = serde_json::to_vec(&self.shared)?;
        self.append(&[record(HEAD, "", &Lineage::default(), &bytes)])
    }

    /// Notes that the disk holds every file that came with the room.
    pub(crate) fn settled(&mut self) -> Result<()> {
        let arriving = None;
        let shared = self.shared.clone();
        self.rename(Shared { arriving, ..shared })
    }

    pub(crate) fn line(&self, key: &str) -> Option<&Lineage> {
        self.lines.get(key)
    }

    pub(crate) fn keys(&self) -> impl Iterator<Item = &String> {
        self.lines.keys()
    }

    /// What `key` held at `id`: `None` where that is not known any more.
    pub(crate) fn content(&mut self, key: &str, id: VersionId) -> Option<Option<Content>> {
        if id.is_gone() {
            return Some(None);
        }
        let held = self.held.get(key)?;
        // The same bytes are the same content, whichever time the file held it.
        let same = held.iter().find(|(held, _)| held.hash == id.hash);
        let place = same?.1;
        let mut bytes = vec![0; usize::try_from(place.length).ok()?];
        self.file.seek(SeekFrom::Start(place.offset)).ok()?;
        self.file.read_exact(&mut bytes).ok()?;
        if fnv1a(&bytes) != id.hash {
            return None;
        }
        Some(Some(match place.is_text {
            true => Content::Text(String::from_utf8(bytes).ok()?),
            false => Content::Binary(bytes),
        }))
    }

    /// What `key` held last, before it was deleted.
    pub(crate) fn latest_content(&mut self, key: &str) -> Option<Content> {
        let ids = self.lines.get(key)?.steps.iter().rev().map(|step| step.id);
        let ids = ids.filter(|id| !id.is_gone()).collect::<Vec<_>>();
        ids.into_iter()
            .find_map(|id| self.content(key, id).flatten())
    }

    pub(crate) fn holds(&self, key: &str, id: VersionId) -> bool {
        id.is_gone()
            || (self.held.get(key))
                .is_some_and(|held| held.iter().any(|(at, _)| at.hash == id.hash))
    }

    /// What two versions of `key` were both made from. Where that is several
    /// versions, because each side merged the same ones by itself, it is what
    /// `merge` makes of them. Also tells which of them it is.
    pub(crate) fn origin(
        &mut self,
        key: &str,
        lines: [&Lineage; 2],
        merge: MergeOf<'_>,
    ) -> (Option<Option<Content>>, Base) {
        let common = lines[0].common(lines[1]);
        let latest = newest(&common, lines);
        let base = match latest.iter().all(|id| self.holds(key, *id)) {
            false => Base::Older,
            true if latest.len() > 1 => Base::Merged,
            true => Base::Common,
        };
        (self.origin_among(key, common, lines, merge), base)
    }

    fn origin_among(
        &mut self,
        key: &str,
        mut common: Vec<VersionId>,
        lines: [&Lineage; 2],
        merge: MergeOf<'_>,
    ) -> Option<Option<Content>> {
        common.retain(|id| self.holds(key, *id));
        let mut heads = newest(&common, lines);
        if heads.is_empty() {
            heads.extend(common.first());
        }
        let mut heads = heads.into_iter();
        let first = heads.next()?;
        let mut origin = self.content(key, first)?;
        let mut within = origins(&[first], lines);
        within.insert(first);
        for head in heads {
            let mut other = origins(&[head], lines);
            other.insert(head);
            let shared = common.iter().copied();
            let shared = shared.filter(|id| within.contains(id) && other.contains(id));
            let Some(base) = self.origin_among(key, shared.collect(), lines, merge) else {
                continue;
            };
            let content = self.content(key, head)?;
            origin = merge(Some(&base), origin.as_ref(), content.as_ref());
            within.extend(other);
        }
        Some(origin)
    }

    /// Notes that `key` is at the end of `line`, which holds `content`.
    pub(crate) fn note(
        &mut self,
        key: &str,
        line: Lineage,
        content: Option<&Content>,
    ) -> Result<()> {
        self.note_all(vec![(key, line, content)])
    }

    /// `note` of many files in one write.
    pub(crate) fn note_all(&mut self, notes: Vec<(&str, Lineage, Option<&Content>)>) -> Result<()> {
        let records = (notes.into_iter())
            .filter_map(|(key, line, content)| self.new_record(key, &line, content))
            .collect::<Vec<_>>();
        self.append(&records)?;
        if self.end > 2 * self.counts + SLACK {
            self.shorten()?;
        }
        Ok(())
    }

    /// What the log lacks of a file.
    fn new_record(&self, key: &str, line: &Lineage, content: Option<&Content>) -> Option<Vec<u8>> {
        let (tip, held) = (line.tip(), self.held.get(key));
        let is_held = tip.is_some_and(|tip| {
            held.is_some_and(|held| held.iter().any(|(id, _)| id.hash == tip.hash))
        });
        if is_held && self.lines.get(key) == Some(line) {
            return None;
        }
        let (kind, bytes) = match content {
            Some(_) if is_held => (LINE, &[][..]),
            None => (LINE, &[][..]),
            Some(Content::Text(text)) => (TEXT, text.as_bytes()),
            Some(Content::Binary(bytes)) => (BINARY, bytes.as_slice()),
        };
        Some(record(kind, key, line, bytes))
    }

    /// Keeps what somebody else's version held that is merged here: they may go
    /// on from it before they see the merge.
    pub(crate) fn keep_other(&mut self, key: &str, id: VersionId, content: &Content) -> Result<()> {
        let held = self.held.get(key);
        if held.is_some_and(|held| held.iter().any(|(held, _)| held.hash == id.hash)) {
            return Ok(());
        }
        let (kind, bytes) = match content {
            Content::Text(text) => (OTHER_TEXT, text.as_bytes()),
            Content::Binary(bytes) => (OTHER_BINARY, bytes.as_slice()),
        };
        self.append(&[record(kind, key, &Lineage::of(id), bytes)])
    }

    fn append(&mut self, records: &[Vec<u8>]) -> Result<()> {
        let mut out = BufWriter::new(&self.file);
        let written = (out.seek(SeekFrom::Start(self.end)))
            .and_then(|_| records.iter().try_for_each(|record| out.write_all(record)))
            .and_then(|()| out.flush())
            .with_context(|| format!("Could not write {}", self.path.display()));
        drop(out);
        if let Err(error) = written {
            let _ = self.file.set_len(self.end);
            return Err(error);
        }
        for record in records {
            let at = self.end;
            self.end += record.len() as u64;
            self.take_in(&record[PREFIX..], at + PREFIX as u64)
                .context("A version could not be noted")?;
        }
        Ok(())
    }

    /// Takes in one record, whose body lies at `at`.
    fn take_in(&mut self, body: &[u8], at: u64) -> Option<()> {
        let kind = *body.first()?;
        let mut rest = &body[1..];
        let key = std::str::from_utf8(part(&mut rest)?).ok()?;
        let line = part(&mut rest)?;
        if kind == HEAD {
            self.shared = serde_json::from_slice(rest).ok()?;
            return Some(());
        }
        let line = Lineage::read(std::str::from_utf8(line).ok()?)?;
        let tip = line.tip()?;
        if kind > OTHER_BINARY {
            return None;
        }
        if kind != LINE {
            let place = Place {
                offset: at + (body.len() - rest.len()) as u64,
                length: rest.len() as u64,
                is_text: matches!(kind, TEXT | OTHER_TEXT),
            };
            let held = self.held.entry(key.to_string()).or_default();
            if matches!(kind, OTHER_TEXT | OTHER_BINARY) {
                if held.is_empty() {
                    self.counts += place.length;
                }
                held.insert(0, (tip, place));
                return Some(());
            }
            self.counts += place.length;
            if let Some((_, before)) = held.last() {
                self.counts -= before.length;
            }
            held.push((tip, place));
        }
        self.lines.insert(key.to_string(), line);
        Some(())
    }

    /// Reads the log up to a record that was cut off.
    fn read_log(&mut self) -> Result<()> {
        let mut bytes = Vec::new();
        self.file.seek(SeekFrom::Start(0))?;
        self.file.read_to_end(&mut bytes)?;
        let mut at = 0;
        while let Some(prefix) = bytes.get(at..at + PREFIX) {
            let length = u64::from_le_bytes(prefix[..8].try_into()?);
            let checked = u64::from_le_bytes(prefix[8..].try_into()?);
            let from = at + PREFIX;
            let to = usize::try_from(length)
                .ok()
                .and_then(|n| from.checked_add(n));
            let Some(body) = to.and_then(|to| bytes.get(from..to)) else {
                break;
            };
            if fnv1a(body) != checked || self.take_in(body, from as u64).is_none() {
                break;
            }
            at = from + body.len();
        }
        self.end = at as u64;
        self.file.set_len(self.end)?;
        if at == 0 {
            bail!("Nothing was kept");
        }
        Ok(())
    }

    /// Writes the log anew with the newest version of each file and, of those
    /// before, ever fewer the older they are: a merge from an older version
    /// than the last common one ends the same but for rare conflicts.
    fn shorten(&mut self) -> Result<()> {
        let next = self.path.with_extension("next");
        let mut out = File::create(&next)?;
        let mut write = |record: &[u8]| out.write_all(record);
        let shared = serde_json::to_vec(&self.shared)?;
        write(&record(HEAD, "", &Lineage::default(), &shared))?;
        let lines = std::mem::take(&mut self.lines);
        for (key, line) in &lines {
            let theirs = line.steps.iter().rev().position(|step| !step.mine);
            let ids = line.steps.iter().rev().map(|step| step.id);
            let mut kept = Vec::new();
            for (back, id) in ids.enumerate() {
                if back == 0 || back.is_power_of_two() || Some(back) == theirs {
                    kept.extend(self.content(key, id).flatten().map(|held| (id, held)));
                }
            }
            for (id, content) in kept.iter().rev() {
                let (kind, bytes) = match content {
                    Content::Text(text) => (TEXT, text.as_bytes()),
                    Content::Binary(bytes) => (BINARY, bytes.as_slice()),
                };
                write(&record(kind, key, &Lineage::of(*id), bytes))?;
            }
            write(&record(LINE, key, line, &[]))?;
        }
        out.sync_all()?;
        drop(out);
        // Windows replaces no file that is open.
        self.file = File::open(&next)?;
        let replaced = std::fs::rename(&next, &self.path);
        self.file = open_log(&self.path)?;
        self.held.clear();
        self.counts = 0;
        self.read_log()?;
        replaced.context("Could not shorten the log of the session")
    }
}

/// Another form of the log takes other numbers: what is not known ends it.
const HEAD: u8 = 0;
const LINE: u8 = 1;
const TEXT: u8 = 2;
const BINARY: u8 = 3;
const OTHER_TEXT: u8 = 4;
const OTHER_BINARY: u8 = 5;
/// The length of a record and its checksum.
const PREFIX: usize = 16;

fn part<'a>(rest: &mut &'a [u8]) -> Option<&'a [u8]> {
    let (length, after) = rest.split_at_checked(4)?;
    let length = u32::from_le_bytes(length.try_into().ok()?) as usize;
    let (part, after) = after.split_at_checked(length)?;
    *rest = after;
    Some(part)
}

fn record(kind: u8, key: &str, line: &Lineage, content: &[u8]) -> Vec<u8> {
    let steps = line.written(true);
    let mut record = vec![0; PREFIX];
    record.reserve(9 + key.len() + steps.len() + content.len());
    record.push(kind);
    for part in [key, &steps].map(str::as_bytes) {
        record.extend((part.len() as u32).to_le_bytes());
        record.extend(part);
    }
    record.extend(content);
    let (length, checked) = ((record.len() - PREFIX) as u64, fnv1a(&record[PREFIX..]));
    record[..8].copy_from_slice(&length.to_le_bytes());
    record[8..16].copy_from_slice(&checked.to_le_bytes());
    record
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_log_that_is_cut_off_or_shortened_keeps_what_was_noted_before() {
        let root = crate::system::files::create_unique_directory(&std::env::temp_dir(), "versions")
            .unwrap();
        let text = |turn: usize| Content::Text(format!("text {turn}\n"));
        let mut line = Lineage::default();
        {
            let mut versions = Versions::open(&root).unwrap();
            let shared = Shared {
                room: "r".into(),
                ..Shared::default()
            };
            versions.begin(shared).unwrap();
            for turn in 0..20 {
                line.go_on(hash_of(Some(&text(turn))), turn != 10);
                versions
                    .note("a.luau", line.clone(), Some(&text(turn)))
                    .unwrap();
            }
            assert!(Versions::open(&root).is_err(), "one session has it");
            versions.shorten().unwrap();
            assert_eq!(versions.line("a.luau"), Some(&line));
            let tip = line.tip().unwrap();
            assert_eq!(versions.content("a.luau", tip), Some(Some(text(19))));
            // The older the fewer, and the last that somebody else made.
            for (turn, stays) in [(17, true), (14, false), (10, true), (9, false)] {
                let older = versions.content("a.luau", line.steps[turn].id);
                assert_eq!(older, stays.then(|| Some(text(turn))), "{turn}");
            }
            line.go_on(GONE, true);
            versions.note("a.luau", line.clone(), None).unwrap();
        }
        let log = root.join(".renium/collab/versions.bin");
        let bytes = std::fs::read(&log).unwrap();
        std::fs::write(&log, [&bytes[..], &bytes[..40]].concat()).unwrap();
        let mut versions = Versions::open(&root).unwrap();
        assert_eq!(versions.shared().room, "r");
        assert_eq!(versions.line("a.luau"), Some(&line));
        assert_eq!(versions.content("a.luau", line.tip().unwrap()), Some(None));
        drop(versions);
        std::fs::write(&log, &bytes[..bytes.len() - 1]).unwrap();
        let versions = Versions::open(&root).unwrap();
        assert_eq!(versions.line("a.luau").map(Lineage::len), Some(20));
        drop(versions);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_log_has_each_content_once() {
        let root = crate::tests::support::temp_dir("versions-once");
        let mut versions = Versions::open(&root).unwrap();
        let ignored = std::fs::read_to_string(root.join(".renium/.gitignore")).unwrap();
        assert!(!ignored.is_empty(), "Git leaves the log alone");
        let [one, two] = ["a", "b"].map(|letter| Content::Text(letter.repeat(1_000)));
        let mut line = Lineage::default();
        let mut sizes = Vec::new();
        for content in [&one, &two, &one] {
            line.go_on(hash_of(Some(content)), true);
            (versions.note("a.luau", line.clone(), Some(content))).unwrap();
            sizes.push(versions.end);
        }
        assert!(sizes[1] - sizes[0] > 1_000);
        assert!(sizes[2] - sizes[1] < 500, "{sizes:?}");
        let theirs = Content::Text("c".repeat(1_000));
        let id = VersionId::first(hash_of(Some(&theirs)));
        versions.keep_other("a.luau", id, &theirs).unwrap();
        let end = versions.end;
        versions.keep_other("a.luau", id, &theirs).unwrap();
        assert_eq!(versions.end, end);
        assert_eq!(versions.content("a.luau", id), Some(Some(theirs)));
    }

    #[test]
    fn a_merge_starts_from_an_older_version_where_the_last_common_one_is_lost() {
        let root = crate::tests::support::temp_dir("versions-older");
        let mut versions = Versions::open(&root).unwrap();
        let first = Content::Text("first\n".into());
        let mut line = Lineage::default();
        line.go_on(hash_of(Some(&first)), true);
        (versions.note("a.luau", line.clone(), Some(&first))).unwrap();
        line.go_on(7, true);
        let (mut ours, mut theirs) = (line.clone(), line);
        ours.go_on(8, true);
        theirs.go_on(9, true);
        let merge = |_: Option<&Option<Content>>, ours: Option<&Content>, _: Option<&Content>| {
            ours.cloned()
        };
        let (origin, base) = versions.origin("a.luau", [&ours, &theirs], &merge);
        assert_eq!(origin, Some(Some(first)));
        assert!(matches!(base, Base::Older));
    }

    #[test]
    fn what_goes_to_others_does_not_say_what_was_made_here_and_has_an_end() {
        let (mut mine, mut theirs) = (Lineage::default(), Lineage::default());
        for hash in 1..=MOST_STEPS as u64 {
            mine.go_on(hash, true);
            theirs.go_on(hash + 10_000, false);
        }
        assert!(!mine.text().contains('!'));
        let joined = mine.joined(&theirs);
        assert_eq!(joined.len(), MOST_STEPS);
        assert_eq!(joined.tip(), theirs.tip());
    }

    #[test]
    fn a_line_tells_what_two_versions_come_from() {
        let mut mine = Lineage::of(VersionId::first(1));
        let mut theirs = mine.clone();
        mine.go_on(2, true);
        let again = mine.go_on(1, true);
        assert_eq!(again, VersionId { hash: 1, again: 1 });
        theirs.go_on(3, true);
        assert!(!theirs.knows(again), "a change taken back is a version too");
        assert_eq!(mine.common(&theirs), [VersionId::first(1)]);
        assert!(mine.has_own_beyond(&theirs));
        let joined = mine.joined(&theirs);
        assert_eq!(joined.tip(), theirs.tip());
        assert!(joined.knows(again));
        for line in [&mine, &joined] {
            assert_eq!(Lineage::read(&line.text()).unwrap().text(), line.text());
        }
        let mut seen = mine.clone();
        seen = seen.joined(&Lineage::of(again));
        assert_eq!(seen, mine, "looking at it again changes nothing");
        // Each side merges both by itself and goes on.
        let mut ours = mine.joined(&theirs);
        ours.go_on(4, true);
        let mut others = theirs.joined(&mine);
        others.go_on(5, true);
        let lines = [&ours, &others];
        assert_eq!(
            newest(&ours.common(&others), lines),
            [theirs.tip().unwrap(), again]
        );
    }

    #[test]
    fn a_line_keeps_its_newest_steps_alone() {
        let mut line = Lineage::of(VersionId::first(0));
        for hash in 1..=MOST_STEPS as u64 + 8 {
            line.go_on(hash, false);
        }
        assert_eq!(line.len(), MOST_STEPS);
        let newest = VersionId::first(MOST_STEPS as u64 + 8);
        assert_eq!(line.tip(), Some(newest));
        assert!(!line.knows(VersionId::first(8)) && line.knows(VersionId::first(9)));
    }
}
