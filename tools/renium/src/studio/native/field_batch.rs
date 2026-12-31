//! Fields of many instances, read or set in one engine task: the tree of their
//! targets, and what `renium_property_many.h` is asked and answers.
use anyhow::{Context, Result, bail, ensure};
use std::collections::{BTreeSet, HashMap, hash_map::Entry};
use std::time::Instant;

use serde::{Deserialize, Serialize};

/// The most fields one engine task is asked for.
pub(crate) const NATIVE_FIELDS_PER_TASK: usize = 2_000;

pub(crate) struct NativePropertyPath<'a> {
    pub(crate) segments: &'a [String],
    pub(crate) ordinals: &'a [usize],
}

/// How long a Studio or a computer that is busy may take for one native step.
pub(crate) const NATIVE_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Clone, Copy, Deserialize, Serialize)]
pub(crate) struct NativeField<'a> {
    /// The place of its instance among the paths of the batch.
    pub(crate) target: usize,
    pub(crate) class: &'a str,
    pub(crate) property: &'a str,
    /// What it is set to, unless it holds that.
    #[serde(borrow)]
    pub(crate) text: Option<&'a str>,
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
pub(crate) struct NativeFieldValue {
    /// What it held.
    pub(crate) text: String,
    /// Whether it was set to something else since.
    pub(crate) set: bool,
}

/// A class, and the descriptor, its table, the getter, the setter and the
/// places of these two in the table, for one property of it.
pub(super) type Binding = [u64; 7];

/// The fields one engine task is asked for, with their bindings, and why the
/// others cannot be read or set.
pub(super) struct BoundFields<'a> {
    pub(super) fields: Vec<NativeField<'a>>,
    pub(super) bindings: Vec<Binding>,
    unbound: Vec<(usize, anyhow::Error)>,
}

impl<'a> BoundFields<'a> {
    /// A field that is to be set in a recording and has no binding fails them
    /// all.
    pub(super) fn bind(
        fields: &[NativeField<'a>],
        recording: Option<&str>,
        mut bind: impl FnMut(&NativeField<'a>) -> Result<Binding>,
    ) -> Result<Self> {
        let mut bound = Self {
            fields: Vec::with_capacity(fields.len()),
            bindings: Vec::with_capacity(fields.len()),
            unbound: Vec::new(),
        };
        for (index, field) in fields.iter().enumerate() {
            match bind(field) {
                Ok(binding) => {
                    bound.fields.push(*field);
                    bound.bindings.push(binding);
                }
                Err(error) if field.text.is_some() && recording.is_some() => return Err(error),
                Err(error) => bound.unbound.push((index, error)),
            }
        }
        Ok(bound)
    }

    /// The answers for the first of the fields as they were asked for, where
    /// `run` gives those of the bound ones.
    pub(super) fn answered(
        self,
        run: impl FnOnce(&[NativeField<'a>], &[Binding]) -> Result<Vec<Result<NativeFieldValue>>>,
    ) -> Result<Vec<Result<NativeFieldValue>>> {
        let mut answers = match self.fields.is_empty() {
            true => Vec::new(),
            false => run(&self.fields, &self.bindings)?,
        };
        for (index, error) in self.unbound {
            if index <= answers.len() {
                answers.insert(index, Err(error));
            }
        }
        Ok(answers)
    }
}

pub(super) fn exact_ordinal_index(ordinal: Option<usize>, matches: usize) -> Option<usize> {
    match ordinal {
        Some(n) if n > 0 && n <= matches => Some(n - 1),
        None if matches == 1 => Some(0),
        _ => None,
    }
}

pub(super) fn validate_property_path(segments: &[String], ordinals: &[usize]) -> Result<()> {
    if segments.first().is_none_or(String::is_empty)
        || segments.len() > 64
        || (!ordinals.is_empty() && ordinals.len() != segments.len())
        || ordinals.contains(&0)
    {
        bail!(
            "Property target needs a service, at most 64 path segments and matching positive ordinals"
        );
    }
    Ok(())
}

/// The instances some paths lead to, with those above them.
pub(super) struct Targets<E> {
    /// Each after its parent, with that one's place plus one.
    nodes: Vec<(E, usize)>,
    /// The place plus one of the instance at the end of each path.
    ends: Vec<usize>,
}

impl<E> Default for Targets<E> {
    fn default() -> Self {
        Self {
            nodes: Vec::new(),
            ends: Vec::new(),
        }
    }
}

impl<E: Copy> Targets<E> {
    /// `children` gives those of all the parents of one level.
    pub(super) fn resolve(
        paths: &[NativePropertyPath<'_>],
        deadline: Instant,
        mut roots: impl FnMut(&str) -> Result<Vec<E>>,
        mut children: impl FnMut(&[E]) -> Result<Vec<Vec<(String, E)>>>,
    ) -> Result<Self> {
        for path in paths {
            validate_property_path(path.segments, path.ordinals)?;
        }
        let mut nodes = Vec::<(E, usize)>::new();
        let mut ends = vec![0; paths.len()];
        let depth = paths.iter().map(|path| path.segments.len()).max();
        for level in 0..depth.unwrap_or(0) {
            ensure!(
                Instant::now() < deadline,
                "Native target lookup exceeded its deadline; retry the push"
            );
            let going = (paths.iter().enumerate())
                .filter(|(_, path)| path.segments.len() > level)
                .collect::<Vec<_>>();
            let parents = (going.iter().map(|(index, _)| ends[*index])).collect::<BTreeSet<_>>();
            let listed = if level == 0 {
                Vec::new()
            } else {
                let entries = parents.iter().map(|place| nodes[place - 1].0);
                children(&entries.collect::<Vec<_>>())?
            };
            let mut named = HashMap::<(usize, &str), Vec<E>>::new();
            for (parent, children) in parents.iter().zip(&listed) {
                for (name, entry) in children {
                    named.entry((*parent, name)).or_default().push(*entry);
                }
            }
            let mut found = HashMap::new();
            for (index, path) in going {
                let (parent, name) = (ends[index], path.segments[level].as_str());
                let ordinal = path.ordinals.get(level).copied();
                ends[index] = match found.entry((parent, name, ordinal)) {
                    Entry::Occupied(place) => *place.get(),
                    Entry::Vacant(place) => {
                        let matches = match named.entry((parent, name)) {
                            Entry::Occupied(matches) => matches.into_mut(),
                            Entry::Vacant(slot) if level == 0 => slot.insert(roots(name)?),
                            Entry::Vacant(slot) => slot.insert(Vec::new()),
                        };
                        let entry = exact_ordinal_index(ordinal, matches.len())
                            .map(|index| matches[index])
                            .with_context(|| {
                                format!(
                                    "Native target segment '{name}' has {} matches; retry with the current path and ordinals",
                                    matches.len()
                                )
                            })?;
                        nodes.push((entry, parent));
                        *place.insert(nodes.len())
                    }
                };
            }
        }
        Ok(Self { nodes, ends })
    }

    /// Adds an instance below a target, or right below the DataModel, and gives
    /// its place.
    #[cfg(not(target_os = "linux"))]
    pub(super) fn add(&mut self, above: Option<usize>, entry: E) -> usize {
        let above = above.map_or(0, |target| self.ends[target]);
        self.nodes.push((entry, above));
        self.ends.push(self.nodes.len());
        self.ends.len() - 1
    }

    pub(super) fn ends(&self) -> impl Iterator<Item = E> + '_ {
        self.ends.iter().map(|place| self.nodes[place - 1].0)
    }

    /// The instance at the end of a path, and those above it, nearest first.
    pub(super) fn lineage(&self, target: usize) -> Result<Vec<E>> {
        let mut place = *(self.ends.get(target))
            .context("Native target is absent from the prepared batch; retry the push")?;
        let mut lineage = Vec::new();
        while place > 0 {
            let (entry, parent) = self.nodes[place - 1];
            lineage.push(entry);
            place = parent;
        }
        Ok(lineage)
    }

    /// What the helper is asked: the targets of `fields` with all above them,
    /// the binding of each, the recording they belong to, and the texts. `words`
    /// gives an instance and its owner.
    pub(super) fn request(
        &self,
        fields: &[NativeField<'_>],
        field_bindings: &[Binding],
        recording: Option<&str>,
        words: impl Fn(E) -> [u64; 2],
    ) -> Result<Vec<u8>> {
        let mut nodes = Vec::<[u64; 3]>::new();
        let mut sent = HashMap::from([(0, 0)]);
        let mut bindings = Vec::new();
        let mut bound = HashMap::new();
        let mut rows = Vec::with_capacity(fields.len());
        for (field, binding) in fields.iter().zip(field_bindings) {
            let mut place = *(self.ends.get(field.target))
                .context("Native target is absent from the prepared batch; retry the push")?;
            let end = place;
            let mut above = Vec::new();
            while !sent.contains_key(&place) {
                above.push(place);
                place = self.nodes[place - 1].1;
            }
            for place in above.into_iter().rev() {
                let (entry, parent) = self.nodes[place - 1];
                let [instance, owner] = words(entry);
                nodes.push([instance, owner, sent[&parent]]);
                sent.insert(place, nodes.len() as u64);
            }
            let binding = *bound.entry(binding).or_insert_with(|| {
                bindings.push(*binding);
                bindings.len() as u32 - 1
            });
            rows.push([
                sent[&end] as u32 - 1,
                binding,
                u32::from(field.text.is_some()),
                field.text.map_or(0, str::len) as u32,
            ]);
        }
        let mut request = Vec::new();
        let recording = recording.unwrap_or_default();
        for count in [nodes.len(), bindings.len(), rows.len(), recording.len()] {
            request.extend_from_slice(&(count as u32).to_le_bytes());
        }
        let words = nodes.iter().flatten().chain(bindings.iter().flatten());
        request.extend(words.flat_map(|word| word.to_le_bytes()));
        request.extend(rows.iter().flatten().flat_map(|word| word.to_le_bytes()));
        request.extend(recording.bytes());
        let texts = fields.iter().filter_map(|field| field.text);
        request.extend(texts.flat_map(str::bytes));
        Ok(request)
    }
}

/// What the helper answers, for the first of the fields it was asked.
pub(super) fn answers(mut bytes: &[u8]) -> Result<Vec<Result<NativeFieldValue>>> {
    let mut answers = Vec::new();
    while !bytes.is_empty() {
        let mut take = |count: usize| {
            let (taken, rest) =
                (bytes.split_at_checked(count)).context("Cut-off property batch")?;
            bytes = rest;
            anyhow::Ok(taken)
        };
        let head = take(12)?.as_chunks::<4>().0;
        let [failed, set, size] = std::array::from_fn(|at| u32::from_le_bytes(head[at]));
        let text = std::str::from_utf8(take(size as usize)?)
            .context("Property is not UTF-8 text; it requires a binary value codec");
        answers.push(text.and_then(|text| {
            ensure!(failed == 0, "{text}");
            Ok(NativeFieldValue {
                text: text.into(),
                set: set != 0,
            })
        }));
    }
    ensure!(
        !answers.is_empty(),
        "Studio answered no property of a batch"
    );
    Ok(answers)
}

/// Runs all of `fields`, in as many engine tasks as they take.
pub(crate) fn run_native_fields(
    batch: &mut super::serializer::NativePropertyBatch,
    fields: &[NativeField<'_>],
    timeout: std::time::Duration,
) -> Result<Vec<Result<NativeFieldValue>>> {
    let mut values = Vec::with_capacity(fields.len());
    while let Some(rest) = fields.get(values.len()..).filter(|rest| !rest.is_empty()) {
        let next = &rest[..rest.len().min(NATIVE_FIELDS_PER_TASK)];
        values.extend(batch.run_fields(next, None, timeout)?);
    }
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn later() -> Instant {
        Instant::now() + Duration::from_secs(1)
    }

    #[test]
    fn a_field_that_cannot_be_read_leaves_the_others_their_answers() -> Result<()> {
        let field = |property, text| NativeField {
            target: 0,
            class: "Workspace",
            property,
            text,
        };
        let bind = |field: &NativeField<'_>| {
            ensure!(!field.property.starts_with("No"), "no member");
            Ok([0; 7])
        };
        let run = |fits: usize| {
            move |fields: &[NativeField<'_>], bindings: &[Binding]| {
                assert_eq!(fields.len(), bindings.len());
                let answers = fields.iter().take(fits).map(|field| {
                    Ok(NativeFieldValue {
                        text: field.property.into(),
                        set: false,
                    })
                });
                Ok(answers.collect::<Vec<_>>())
            }
        };
        for (fits, text, expected) in [
            (9, None, &["-", "A", "-", "B", "C", "-"][..]),
            (1, None, &["-", "A", "-"]),
            (9, Some("1"), &["-", "A", "-", "B", "C", "-"]),
        ] {
            let fields = ["No0", "A", "No2", "B", "C", "No5"].map(|name| field(name, text));
            let answers = BoundFields::bind(&fields, None, bind)?.answered(run(fits))?;
            let texts = answers.iter().map(|answer| match answer {
                Ok(value) => value.text.as_str(),
                Err(_) => "-",
            });
            assert_eq!(texts.collect::<Vec<_>>(), expected);
        }
        let none = BoundFields::bind(&[field("No", None)], Some("recording"), bind)?;
        assert_eq!(none.answered(|_, _| panic!("nothing is asked"))?.len(), 1);
        let set = [field("No", Some("1"))];
        assert!(BoundFields::bind(&set, Some("recording"), bind).is_err());
        Ok(())
    }

    #[test]
    fn batch_paths_scan_each_level_once_and_require_exact_ordinals() -> Result<()> {
        let names = ["Workspace", "same", "leaf"].map(String::from);
        let path = |ordinals| NativePropertyPath {
            segments: &names,
            ordinals,
        };
        let paths = [path(&[1, 1, 1]), path(&[1, 2, 1]), path(&[1, 1, 1])];
        let mut scans = Vec::new();
        let children = |parent: &u64| -> Vec<(String, u64)> {
            match parent {
                1 => vec![("same".into(), 2), ("other".into(), 9), ("same".into(), 3)],
                2 => vec![("leaf".into(), 4)],
                3 => vec![("leaf".into(), 5)],
                _ => unreachable!(),
            }
        };
        let targets = Targets::resolve(
            &paths,
            later(),
            |name| {
                assert_eq!(name, "Workspace");
                Ok(vec![1])
            },
            |parents| {
                scans.push(parents.to_vec());
                Ok(parents.iter().map(children).collect())
            },
        )?;
        assert_eq!(targets.ends().collect::<Vec<_>>(), [4, 5, 4]);
        assert_eq!(targets.lineage(1)?, [5, 3, 1]);
        assert!(targets.lineage(3).is_err());
        assert_eq!(scans, [vec![1], vec![2, 3]]);

        let refused = |ordinals: &[usize], deadline| {
            let children = |parents: &[u64]| Ok(parents.iter().map(children).collect());
            let segments = &names;
            let path = NativePropertyPath { segments, ordinals };
            Targets::resolve(&[path], deadline, |_| Ok(vec![1]), children).is_err()
        };
        assert!(!refused(&[1, 1, 1], later()));
        for ordinals in [&[][..], &[1, 3, 1], &[1, 0, 1], &[1, 1]] {
            assert!(refused(ordinals, later()));
        }
        assert!(refused(&[1, 1, 1], Instant::now() - Duration::from_secs(1)));
        let changed = |_: &[u64]| bail!("hierarchy changed");
        assert!(Targets::resolve(&[path(&[1, 1, 1])], later(), |_| Ok(vec![1]), changed).is_err());
        Ok(())
    }

    #[test]
    fn a_request_holds_each_target_and_binding_once() -> Result<()> {
        let targets = Targets {
            nodes: vec![(10, 0), (20, 1), (30, 1), (40, 0)],
            ends: vec![2, 3, 4],
        };
        let field = |target, text| NativeField {
            target,
            class: "Model",
            property: "SourceAssetId",
            text,
        };
        let fields = [field(1, Some("77")), field(0, None), field(1, Some(""))];
        let bindings = [[1; 7], [2; 7], [1; 7]];
        let request =
            targets.request(&fields, &bindings, Some("push"), |entry| [entry, entry + 1])?;
        let (words, rest) = request.split_at(16);
        assert_eq!(words, [3u32, 2, 3, 4].map(u32::to_le_bytes).concat());
        let (words, rest) = rest.split_at((3 * 3 + 2 * 7) * 8);
        let nodes = [[10u64, 11, 0], [30, 31, 1], [20, 21, 1]].concat();
        let expected = [nodes, vec![1; 7], vec![2; 7]].concat();
        let expected = expected.iter().flat_map(|word| word.to_le_bytes());
        assert_eq!(words, expected.collect::<Vec<_>>());
        let (words, texts) = rest.split_at(3 * 16);
        let expected = [[1u32, 0, 1, 2], [2, 1, 0, 0], [1, 0, 1, 0]].concat();
        let expected = expected.iter().flat_map(|word| word.to_le_bytes());
        assert_eq!(words, expected.collect::<Vec<_>>());
        assert_eq!(texts, b"push77");
        assert!(
            targets
                .request(&[field(3, None)], &bindings, None, |entry| [entry; 2])
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn answers_keep_the_error_of_a_field_apart_from_the_others() -> Result<()> {
        let row = |failed: u32, set: u32, text: &[u8]| {
            let head = [failed, set, text.len() as u32];
            [&head.map(u32::to_le_bytes).concat(), text].concat()
        };
        let rows = [
            row(0, 0, b"7"),
            row(1, 0, b"rejected"),
            row(0, 1, b"9"),
            row(0, 0, &[0xff]),
        ];
        let answered = answers(&rows.concat())?;
        let texts = answered.iter().map(|answer| match answer {
            Ok(value) => format!("{:?} {}", value.text, value.set),
            Err(error) => error.to_string(),
        });
        assert_eq!(
            texts.collect::<Vec<_>>(),
            [
                r#""7" false"#,
                "rejected",
                r#""9" true"#,
                "Property is not UTF-8 text; it requires a binary value codec",
            ]
        );
        for size in [0, 11, 12] {
            assert!(answers(&rows[0][..size]).is_err());
        }
        Ok(())
    }
}
