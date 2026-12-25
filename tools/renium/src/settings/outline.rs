//! The names, classes and parents of a store's instances, read without
//! building an instance, for a reader that shows a few of them.

use std::ops::Range;

use super::*;

struct Row {
    name: usize,
    class: usize,
    parent: Option<usize>,
}

pub(crate) struct Outline {
    content: Vec<u8>,
    texts: Vec<Range<usize>>,
    rows: Vec<Row>,
}

/// The values read of some rows.
pub(crate) type RowValues = HashMap<usize, Map<String, Value>>;

impl Outline {
    /// The outline of the store file at `path`, with the values of the
    /// properties `names` takes of the rows `of` picks, and the digest of the
    /// file.
    pub(crate) fn read(
        path: &Path,
        of: impl Fn(&Self) -> Vec<usize> + Sync,
        names: impl Fn(&str) -> bool + Sync,
    ) -> Result<((Self, RowValues), String)> {
        read_settings_file(path, |bytes| {
            let digest = || crate::system::files::sha256_hex(bytes);
            let (read, digest) = rayon::join(|| Self::of_store(bytes, &of, &names), digest);
            Ok((read?, digest))
        })
    }

    fn of_store(
        bytes: &[u8],
        of: impl Fn(&Self) -> Vec<usize>,
        names: impl Fn(&str) -> bool + Sync,
    ) -> Result<(Self, RowValues)> {
        let mut values = HashMap::new();
        if !blocks::is_block_store(bytes) {
            let outline = Self::of(decode_settings_bytecode_container(bytes)?.1)?;
            let rows = of(&outline);
            if !rows.is_empty() {
                let mut whole = decode_settings_bytecode(bytes)?.instances;
                let held = |row: usize| (row, std::mem::take(&mut whole[row].properties));
                values.extend(rows.into_iter().map(held));
            }
            return Ok((outline, values));
        }
        let store = blocks::BlockStore::open(bytes)?;
        let outline = Self::of(store.structure_frame()?)?;
        store.read(&of(&outline), 1, &names, |row, held| {
            values.insert(row, held.properties);
            Ok(true)
        })?;
        Ok((outline, values))
    }

    /// The outline of the payload of a store.
    fn of(content: Vec<u8>) -> Result<Self> {
        let mut reader = BytecodeReader::new(&content);
        let count = reader.read_collection_len("string count")?;
        let mut texts = Vec::with_capacity(reader.capacity(count, 1));
        for _ in 0..count {
            let len = reader.read_len("string byte length")?;
            let from = reader.position();
            reader.read_bytes(len)?;
            texts.push(from..from + len);
        }
        let count = reader.read_collection_len("class count")?;
        let mut classes = Vec::with_capacity(reader.capacity(count, 1));
        for _ in 0..count {
            classes.push(reader.read_len("class string id")?);
        }
        for _ in 0..reader.read_collection_len("property count")? {
            reader.read_len("property string id")?;
        }
        let count = reader.read_collection_len("instance count")?;
        let mut rows = Vec::with_capacity(reader.capacity(count, 4));
        for row in 0..count {
            reader.read_var_u64()?;
            let name = reader.read_len("instance name")?;
            let class = reader.read_len("instance class id")?;
            let parent = reader.read_len("parent index")?;
            anyhow::ensure!(name < texts.len(), "Invalid instance name {name}");
            rows.push(Row {
                name,
                class: *(classes.get(class))
                    .with_context(|| format!("Invalid class id {class}"))?,
                parent: decode_parent_index(parent, row, count)?,
            });
        }
        Ok(Self {
            content,
            texts,
            rows,
        })
    }

    fn text(&self, text: usize) -> &str {
        let bytes = (self.texts.get(text)).map(|range| &self.content[range.clone()]);
        std::str::from_utf8(bytes.unwrap_or_default()).unwrap_or_default()
    }

    pub(crate) fn len(&self) -> usize {
        self.rows.len()
    }

    pub(crate) fn name(&self, row: usize) -> &str {
        self.text(self.rows[row].name)
    }

    pub(crate) fn class(&self, row: usize) -> &str {
        self.text(self.rows[row].class)
    }

    pub(crate) fn parent(&self, row: usize) -> Option<usize> {
        self.rows[row].parent
    }

    /// The root of the store of `service`, or its first root.
    pub(crate) fn root(&self, service: &str) -> Option<usize> {
        let roots = || (0..self.len()).filter(|row| self.parent(*row).is_none());
        let named = roots().find(|row| self.name(*row) == service);
        named.or_else(|| roots().next())
    }

    /// The rows whose name or class is `text`, as `is` says of one.
    pub(crate) fn rows_of(&self, text: &str, is: impl Fn(&Self, usize) -> bool) -> Vec<usize> {
        let held = |range: &Range<usize>| &self.content[range.clone()] == text.as_bytes();
        let Some(text) = self.texts.iter().position(held) else {
            return Vec::new();
        };
        let rows = self.rows.iter().enumerate();
        rows.filter(|(row, held)| (held.name == text || held.class == text) && is(self, *row))
            .map(|(row, _)| row)
            .collect()
    }

    /// The children of `root` and of what is `depth` levels below it, each
    /// row's in the order of the store.
    pub(crate) fn children(&self, root: usize, depth: usize) -> AHashMap<usize, Vec<usize>> {
        let mut children = AHashMap::<usize, Vec<usize>>::new();
        let mut level = vec![false; self.len()];
        level[root] = true;
        for _ in 0..=depth {
            let mut below = vec![false; self.len()];
            for (row, held) in self.rows.iter().enumerate() {
                if let Some(parent) = held.parent.filter(|parent| level[*parent]) {
                    children.entry(parent).or_default().push(row);
                    below[row] = true;
                }
            }
            level = below;
        }
        children
    }
}
