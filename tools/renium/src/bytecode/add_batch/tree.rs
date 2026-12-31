//! Instances of a batch written as the tree that `rbx tr` and `rbx ui` print:
//! a line for each, `Name Class` and its fields, below its parent by one more
//! indent. A line without an indent starts with a path.

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

use super::{BatchAddItem, BatchOp, BatchSetOp};
use crate::bytecode::assign::is_assignment;
use crate::bytecode::target::{SEPARATORS, split_number};
use crate::rbx::given::{given, with_line_breaks};
use crate::roblox::classes::newer_list;

/// Starts the `ref` of the instance a line makes, before the line's number.
pub(super) const LINE: &str = "line ";

pub(super) fn ops(text: &str) -> Vec<BatchOp> {
    let mut ops = Vec::new();
    let mut above = Vec::<(usize, String)>::new();
    for (number, line) in text.lines().enumerate() {
        let written = line.trim();
        if written.is_empty() || written.starts_with("--") {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        while above.last().is_some_and(|(outer, _)| *outer >= indent) {
            above.pop();
        }
        let parent = above.last().map(|(_, path)| path.as_str());
        let reference = format!("{LINE}{}", number + 1);
        let (op, path) = match Written::read(written, parent.is_none()) {
            Ok(written) => written.op(parent, &reference),
            Err(error) => {
                let refused = BatchOp::Refused(format!("{error:#}"), Some(reference.clone()));
                (Some(refused), format!("#{reference}"))
            }
        };
        ops.extend(op);
        above.push((indent, path));
    }
    ops
}

/// What a line says of its instance.
struct Written {
    name: String,
    class: Option<String>,
    props: Map<String, Value>,
    attrs: Map<String, Value>,
    tags: Option<Value>,
}

impl Written {
    /// `is_path` where the line starts with a path, whose names may hold spaces
    /// as they are when values of that instance follow.
    fn read(line: &str, is_path: bool) -> Result<Self> {
        let words = words(line);
        let word = |(start, end): (usize, usize)| &line[start..end];
        let starts_a_field = |at: &(usize, usize)| is_assignment(word(*at)) || is_tag(word(*at));
        let named = words.iter().position(starts_a_field);
        let (names, fields) = words.split_at(named.unwrap_or(words.len()));
        let [first, more @ ..] = names else {
            bail!("a line starts with the name of an instance");
        };
        let quoted = line.starts_with('"');
        let class = match (more, quoted) {
            ([], _) => None,
            ([class], true) | ([.., class], false) => Some(word(*class)),
            _ => bail!("a class and its fields follow a quoted name"),
        };
        let database = rbx_reflection_database::get().ok();
        let known =
            |class: &&str| database.is_none_or(|database| database.classes.contains_key(*class));
        let newer = class
            .filter(|class| !known(class))
            .and_then(|_| newer_list());
        let database = newer.or(database);
        let known =
            |class: &&str| database.is_none_or(|database| database.classes.contains_key(*class));
        let spaced = class.filter(|class| !known(class));
        if let Some(class) = spaced
            && (quoted || !is_path || fields.is_empty())
        {
            bail!("{class} is no class; put a name with spaces in quotes");
        }
        let class = class.filter(known);
        let name = match (quoted, more) {
            (true, _) => serde_json::from_str(word(*first)).context("The quoted name")?,
            (false, [.., last]) if spaced.is_some() => line[..last.1].to_string(),
            (false, [.., before, _]) => line[..before.1].to_string(),
            (false, _) => word(*first).to_string(),
        };
        let mut given_fields = Vec::<(usize, usize)>::new();
        for at in fields {
            match given_fields.last_mut() {
                Some(value) if !starts_a_field(at) => value.1 = at.1,
                _ => given_fields.push(*at),
            }
        }
        let (mut props, mut attrs, mut tags) = (Map::new(), Map::new(), Vec::new());
        for field in given_fields.into_iter().map(word) {
            let Some((name, value)) = field.split_once('=').filter(|_| !is_tag(field)) else {
                tags.push(field.trim_start_matches('#'));
                continue;
            };
            let single = value.strip_prefix('\'').and_then(|v| v.strip_suffix('\''));
            let value = match single {
                Some(text) => given(&json!(with_line_breaks(text)).to_string()),
                None => given(value),
            };
            match name.strip_prefix('@') {
                Some(name) => attrs.insert(name.to_string(), value),
                None => props.insert(name.to_string(), value),
            };
        }
        Ok(Self {
            name,
            class: class.map(str::to_string),
            props,
            attrs,
            tags: (!tags.is_empty()).then(|| json!(tags)),
        })
    }

    /// The op of this line, unless it only names what the lines below it go
    /// to, and the path of its instance for them.
    fn op(self, parent: Option<&str>, reference: &str) -> (Option<BatchOp>, String) {
        let Self {
            name,
            class,
            props,
            attrs,
            tags,
        } = self;
        let split = match parent {
            Some(parent) => Some((parent, name.as_str())),
            None => (name.rfind(SEPARATORS)).map(|at| (&name[..at], &name[at + 1..])),
        };
        if let Some(((parent, name), class)) = split.zip(class) {
            let numbered = split_number(name);
            let item = BatchAddItem {
                parent: parent.to_string(),
                name: numbered.map_or(name, |(name, _)| name).to_string(),
                number: numbered.map(|(_, number)| number),
                class,
                props,
                attrs,
                tags,
                upsert: true,
                reference: Some(reference.to_string()),
                ..BatchAddItem::default()
            };
            return (Some(BatchOp::Add(item)), format!("#{reference}"));
        }
        let path = match parent {
            Some(parent) => format!("{parent}.{name}"),
            None => name,
        };
        let sets = !props.is_empty() || !attrs.is_empty() || tags.is_some();
        let op = sets.then(|| {
            BatchOp::Set(BatchSetOp {
                path: path.clone(),
                props,
                attrs,
                tags,
                reference: Some(reference.to_string()),
                ..BatchSetOp::default()
            })
        });
        (op, path)
    }
}

/// `#Lava`, but no color such as `#ff8800,`.
fn is_tag(word: &str) -> bool {
    word.strip_prefix('#').is_some_and(|tag| {
        tag.starts_with(char::is_alphabetic)
            && (tag.chars()).all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-' | ':'))
    })
}

/// Where the words of a line stand. A text in double quotes is part of one
/// word, and so is a value in single quotes.
fn words(line: &str) -> Vec<(usize, usize)> {
    let mut words = Vec::new();
    let mut start = None;
    let mut at = 0;
    while let Some(ch) = line[at..].chars().next() {
        if ch.is_whitespace() {
            words.extend(start.take().map(|start| (start, at)));
            at += ch.len_utf8();
            continue;
        }
        start.get_or_insert(at);
        let rest = &line[at + ch.len_utf8()..];
        let quoted = match ch {
            '"' => {
                let mut escaped = false;
                rest.find(|ch| {
                    let ends = ch == '"' && !escaped;
                    escaped = ch == '\\' && !escaped;
                    ends
                })
            }
            '\'' if line[..at].ends_with('=') => {
                rest.match_indices('\'').map(|(at, _)| at).find(|end| {
                    rest[end + 1..].is_empty() || rest[end + 1..].starts_with(char::is_whitespace)
                })
            }
            _ => None,
        };
        at += ch.len_utf8() + quoted.map_or(0, |end| end + 1);
    }
    words.extend(start.map(|start| (start, line.len())));
    words
}
