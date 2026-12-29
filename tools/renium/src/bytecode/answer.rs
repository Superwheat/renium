//! What a command that edits many instances answers: every refusal at once,
//! and its instances in short.

use std::borrow::Cow;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::hash::Hash;

use anyhow::{Error, Result, bail};
use serde_json::{Value, json};

use crate::bytecode::target::{follows_in_run, run_name, split_number};
use crate::editor::types::EditorInstancePath;

/// The most lines an answer lists.
pub(crate) const LISTED: usize = 50;

/// How many lines an answer shows of what it counts.
pub(crate) const EXAMPLES: usize = 5;

/// How many runs of numbers (`1-40,52`) one line names.
const RUNS: usize = 10;

/// What a command refuses, gathered so that one answer names all of it.
#[derive(Default)]
pub(crate) struct Refusals(Vec<Refusal>);

struct Refusal {
    op: usize,
    who: String,
    why: String,
    more: usize,
}

impl Refusals {
    /// Notes why `who`, the op at `op`, is refused. The ops refused for one
    /// reason share a line.
    pub(crate) fn add(&mut self, op: usize, who: &str, error: &Error) {
        let why = format!("{error:#}");
        match self.0.iter_mut().find(|refusal| refusal.why == why) {
            Some(refusal) => refusal.more += usize::from(refusal.op != op),
            None => self.0.push(Refusal {
                op,
                who: who.to_string(),
                why,
                more: 0,
            }),
        }
    }

    /// Tells for each reason whom it is the first of: `who` of its ops.
    pub(crate) fn name(&mut self, who: impl FnOnce(Vec<usize>) -> Vec<String>) {
        if self.0.is_empty() {
            return;
        }
        let names = who(self.0.iter().map(|refusal| refusal.op).collect());
        for (refusal, name) in self.0.iter_mut().zip(names) {
            refusal.who = name;
        }
    }

    /// Whether `check` names no more reasons than are held.
    pub(crate) fn is_full(&self) -> bool {
        self.0.len() >= LISTED
    }

    pub(crate) fn check(self) -> Result<()> {
        self.check_first(LISTED)
    }

    /// `check` that names no more reasons than `shown`.
    pub(crate) fn check_first(mut self, shown: usize) -> Result<()> {
        if self.0.is_empty() {
            return Ok(());
        }
        self.0.sort_by_key(|refusal| refusal.op);
        let mut lines = (self.0.iter().take(shown))
            .map(
                |Refusal { who, why, more, .. }| match (who.as_str(), more) {
                    ("", 0) => why.clone(),
                    ("", more) => format!("{why} (and {more} more instances)"),
                    (who, 0) => format!("{who}: {why}"),
                    (who, more) => format!("{who} and {more} more: {why}"),
                },
            )
            .collect::<Vec<_>>();
        if self.0.len() > shown {
            let more = self.0[shown..].iter().map(|refusal| refusal.more + 1);
            lines.push(format!("and {} more", more.sum::<usize>()));
        }
        bail!("{}", lines.join("\n"))
    }
}

/// One line of a listing and the positions of the items it stands for.
pub(crate) struct Listed<'p> {
    names: Cow<'p, [String]>,
    numbers: Vec<Vec<usize>>,
    pub(crate) items: Vec<usize>,
}

impl Listed<'_> {
    /// The line as one path. `shared` says of an item and a level of its path
    /// whether a sibling has the name there too, so that a first one is told
    /// from the others.
    pub(crate) fn path(&self, shared: impl Fn(usize, usize) -> bool) -> Value {
        let numbered = (self.names.iter().zip(&self.numbers).enumerate())
            .map(|(level, (name, numbers))| match numbers[..] {
                [1] if !name.is_empty() && !shared(self.items[0], level) => name.clone(),
                _ => format!("{name}[{}]", ranges(numbers)),
            })
            .collect::<Vec<_>>();
        match self.names.iter().any(|name| split_number(name).is_some()) {
            true => json!(numbered),
            false => json!(numbered.join(".")),
        }
    }
}

/// For `Listed::path` of paths that are gone, which nobody goes back to.
pub(crate) fn unshared(_: usize, _: usize) -> bool {
    false
}

struct Alike<'p, K> {
    key: K,
    names: &'p [String],
    numbers: Vec<Vec<usize>>,
    items: Vec<usize>,
}

/// The listing of `items`, each a path beside what else its line says: those
/// of one key whose paths differ in the number at one level alone are one
/// line, as `rbx tr` prints alike siblings (`Map.Tree[1-40,52].Leaves`,
/// `Map.Wall1-8`).
pub(crate) fn listed<'p, K: Clone + Eq + Hash>(
    items: &[(K, &'p EditorInstancePath)],
) -> Vec<Listed<'p>> {
    let mut lines = (items.iter().enumerate())
        .map(|(item, (key, path))| Alike {
            key: key.clone(),
            names: &path.path_segments,
            numbers: path.path_ordinals.iter().map(|at| vec![*at]).collect(),
            items: vec![item],
        })
        .collect::<Vec<_>>();
    let depth = lines.iter().map(|line| line.names.len()).max().unwrap_or(0);
    for level in (0..depth).rev() {
        let mut merged = Vec::<Alike<K>>::with_capacity(lines.len());
        let mut places = HashMap::new();
        for mut line in lines {
            let numbers = line.numbers.get_mut(level).map(std::mem::take);
            let Some(numbers) = numbers else {
                merged.push(line);
                continue;
            };
            match places.entry((line.key.clone(), line.names, line.numbers.clone())) {
                Entry::Occupied(place) => {
                    let held: &mut Alike<K> = &mut merged[*place.get()];
                    held.numbers[level].extend(numbers);
                    held.items.extend(line.items);
                }
                Entry::Vacant(place) => {
                    place.insert(merged.len());
                    line.numbers[level] = numbers;
                    merged.push(line);
                }
            }
        }
        for numbers in merged
            .iter_mut()
            .filter_map(|line| line.numbers.get_mut(level))
        {
            numbers.sort_unstable();
            numbers.dedup();
        }
        lines = merged;
    }
    let run = |line: &Alike<K>, next: &Alike<K>| match (line.names, next.names) {
        ([above @ .., name], [next_above @ .., next_name]) => {
            above == next_above
                && line.key == next.key
                && line.numbers == next.numbers
                && line.numbers.last().is_some_and(|numbers| *numbers == [1])
                && follows_in_run(next_name, name)
        }
        _ => false,
    };
    (lines.chunk_by(run))
        .flat_map(|run| match run {
            [first, _, .., last] => {
                let mut names = first.names.to_vec();
                if let (Some(name), Some(last)) = (names.last_mut(), last.names.last()) {
                    *name = run_name(name, last);
                }
                vec![Listed {
                    names: names.into(),
                    numbers: first.numbers.clone(),
                    items: (run.iter()).flat_map(|line| line.items.clone()).collect(),
                }]
            }
            _ => (run.iter())
                .map(|line| Listed {
                    names: line.names.into(),
                    numbers: line.numbers.clone(),
                    items: line.items.clone(),
                })
                .collect(),
        })
        .collect()
}

/// At most `most` lines of the listing of `paths` for a field of an answer,
/// and how many of the paths they leave out.
pub(crate) fn listed_paths<'p>(
    paths: impl IntoIterator<Item = &'p EditorInstancePath>,
    most: usize,
    shared: impl Fn(usize, usize) -> bool,
) -> (Vec<Value>, usize) {
    let items = paths.into_iter().map(|path| ((), path)).collect::<Vec<_>>();
    let lines = listed(&items);
    let left_out = lines.iter().skip(most).map(|line| line.items.len()).sum();
    let shown = lines.iter().take(most).map(|line| line.path(&shared));
    (shown.collect(), left_out)
}

/// `paths` for a field of an answer: how many there are and the first few.
pub(crate) fn counted_paths(paths: &[&EditorInstancePath]) -> Value {
    let (shown, _) = listed_paths(paths.iter().copied(), EXAMPLES, unshared);
    json!({ "count": paths.len(), "paths": shown })
}

/// `1-40,52`; of many runs the first few and how many numbers follow them.
fn ranges(numbers: &[usize]) -> String {
    let runs = numbers.chunk_by(|left, right| left + 1 == *right);
    let shown = (runs.clone().take(RUNS))
        .map(|run| match run {
            [only] => only.to_string(),
            run => format!("{}-{}", run[0], run[run.len() - 1]),
        })
        .collect::<Vec<_>>()
        .join(",");
    match runs.skip(RUNS).map(<[usize]>::len).sum::<usize>() {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}
