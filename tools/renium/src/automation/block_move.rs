//! `rbx se SCRIPT:LINES --to MODULE`: moves statements of a script into a module
//! with what they need. What the script or others still call stays there as an
//! alias of what the module has now.
use std::collections::BTreeSet;
use std::ops::Range;

use super::luau_names::{Definition, Names, Use, names, undefined};
use super::luau_words::words;
use super::requires::{edits_for_place, required_at, way_to};
use crate::app::mcp::checks::quoted;

/// What a value may call for the module to make it anew: it gives the same
/// each time.
const SAME_EACH_TIME: [&str; 16] = [
    "require",
    "Vector3",
    "Vector2",
    "Color3",
    "UDim2",
    "UDim",
    "CFrame",
    "TweenInfo",
    "NumberRange",
    "NumberSequence",
    "ColorSequence",
    "BrickColor",
    "Rect",
    "math",
    "string",
    "table",
];

pub(super) struct Side<'a> {
    pub(super) name: &'a str,
    pub(super) path: &'a [String],
    pub(super) source: &'a str,
}

#[derive(Debug)]
pub(super) struct Moved {
    pub(super) from: String,
    pub(super) to: String,
    /// The lines that went, and what the answer says of the names.
    pub(super) lines: Vec<(usize, usize)>,
    pub(super) told: Vec<String>,
}

/// Statements by their place among those of the script.
type Statements = BTreeSet<usize>;

struct Script<'a> {
    source: &'a str,
    names: Names,
    /// The local the script returns.
    table: Option<usize>,
}

fn is_name(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|ch| ch.is_alphanumeric() || ch == '_')
}

/// The name at the start of `text`.
fn first_name(text: &str) -> &str {
    let end = text.find(|ch: char| !ch.is_alphanumeric() && ch != '_');
    &text[..end.unwrap_or(text.len())]
}

/// Where `word` stands by itself.
pub(super) fn word_at<'a>(text: &'a str, word: &'a str) -> impl Iterator<Item = usize> + 'a {
    let is_part = |ch: char| ch.is_alphanumeric() || ch == '_';
    let found = text.match_indices(word).map(|(at, _)| at);
    found.filter(move |at| {
        !text[..*at].ends_with(is_part) && !text[at + word.len()..].starts_with(is_part)
    })
}

impl<'a> Script<'a> {
    fn read(source: &'a str) -> Option<Self> {
        let mut names = names(source)?;
        // A statement ends with its last word: the parser leaves out what
        // closes a table type.
        let words = words(source);
        let starts = names.statements.iter().skip(1).map(|next| next.start);
        let ends = starts.chain([source.len()]).collect::<Vec<_>>();
        for (statement, next) in names.statements.iter_mut().zip(ends) {
            let after = words.partition_point(|(_, _, bytes)| bytes.start < next);
            statement.end = after.checked_sub(1).map_or(next, |last| words[last].2.end);
        }
        let last = names.statements.last().map(|last| &source[last.clone()]);
        let returned = last.and_then(|last| last.strip_prefix("return"));
        let returned = returned.map(str::trim).filter(|name| is_name(name));
        let table = returned.and_then(|name| {
            let mut definitions = names.definitions.iter();
            definitions.rposition(|known| known.top && known.name == name)
        });
        Some(Self {
            source,
            names,
            table,
        })
    }

    fn line(&self, at: usize) -> usize {
        self.source[..at].matches('\n').count() + 1
    }

    fn text(&self, statement: usize) -> &str {
        &self.source[self.names.statements[statement].clone()]
    }

    /// The first and the last line of a statement.
    fn lines(&self, statement: usize) -> (usize, usize) {
        let bytes = &self.names.statements[statement];
        (self.line(bytes.start), self.line(bytes.end))
    }

    /// The statement a byte is in.
    fn home(&self, at: usize) -> usize {
        let before = self
            .names
            .statements
            .partition_point(|held| held.start <= at);
        before.saturating_sub(1)
    }

    /// A statement with the comments right above it and its line's end.
    fn whole(&self, statement: usize) -> Range<usize> {
        let statements = &self.names.statements;
        let bytes = &statements[statement];
        let floor = match statement {
            0 => 0,
            _ => statements[statement - 1].end,
        };
        let mut start = self.source[..bytes.start]
            .rfind('\n')
            .map_or(0, |at| at + 1);
        while start > floor {
            let above = self.source[..start - 1].rfind('\n').map_or(0, |at| at + 1);
            let line = self.source[above..start].trim();
            if above < floor || !line.starts_with("--") || line.starts_with("--!") {
                break;
            }
            start = above;
        }
        let next = statements.get(statement + 1).map(|next| next.start);
        let ceiling = next.unwrap_or(self.source.len());
        let end = self.source[bytes.end..]
            .find('\n')
            .map(|at| bytes.end + at + 1);
        start.max(floor)..end.unwrap_or(ceiling).min(ceiling)
    }

    /// The locals of the whole script that a statement defines.
    fn defined(&self, statement: usize) -> impl Iterator<Item = (usize, &Definition)> {
        let definitions = self.names.definitions.iter().enumerate();
        definitions.filter(move |(_, known)| known.top && self.home(known.start) == statement)
    }

    /// The local and the names below it that `function T.f()` or `T.f = value`
    /// gives a value to.
    fn given(&self, statement: usize) -> Option<(Option<usize>, Vec<&str>)> {
        let bytes = &self.names.statements[statement];
        let text = self.text(statement);
        let target = match text.strip_prefix("function ") {
            Some(function) => function.split('(').next()?,
            None => {
                let mut given = self.names.given.iter();
                let given = given.find(|given| given.target.start == bytes.start)?;
                &self.source[given.target.clone()]
            }
        };
        let mut uses = self.names.uses.iter();
        let root = uses.find(|found| bytes.contains(&found.start))?.definition;
        let below = target.trim().split(['.', ':']).skip(1);
        Some((root, below.map(first_name).collect()))
    }

    /// The statements that fill the local `of`, its own left out.
    fn filling(&self, of: usize) -> impl Iterator<Item = usize> {
        let fills = move |statement: &usize| {
            let given = self.given(*statement);
            given.is_some_and(|(root, _)| root == Some(of))
        };
        (0..self.names.statements.len()).filter(fills)
    }

    /// The statements that give the returned table its `member`.
    fn member(&self, member: &str) -> impl Iterator<Item = usize> {
        let gives = move |statement: &usize| {
            let given = self.given(*statement);
            given.is_some_and(|(root, below)| {
                root.is_some() && root == self.table && below.first() == Some(&member)
            })
        };
        (0..self.names.statements.len()).filter(gives)
    }

    fn is_type(&self, statement: usize) -> Option<&str> {
        let text = self.text(statement);
        let text = text.strip_prefix("export ").unwrap_or(text);
        let name = text.strip_prefix("type ")?;
        Some(first_name(name.strip_prefix("function ").unwrap_or(name)))
    }

    /// The head `type Name<T>` and what follows its `=`, of a type this script
    /// is where it is made, and not another name for one of a module.
    fn own_type(&self, statement: usize) -> Option<&str> {
        let text = self.text(statement);
        let text = text.strip_prefix("export ").unwrap_or(text);
        if !text.starts_with("type ") || text.starts_with("type function ") {
            return None;
        }
        let mut depth = 0;
        let equals = text.find(|ch: char| {
            depth += i32::from(ch == '<') - i32::from(ch == '>');
            depth == 0 && ch == '='
        })?;
        let made = text[equals + 1..].trim();
        let is_named = made.split_once('.').is_some_and(|(module, name)| {
            is_name(module) && is_name(name.split('<').next().unwrap_or_default().trim())
        });
        (!is_named).then(|| text[..equals].trim())
    }

    /// The types made in `block` that the rest of the script, or one that
    /// requires it, uses.
    fn shared_types(&self, block: &Statements) -> Statements {
        let is_shared = |statement: &usize| {
            let name = self.is_type(*statement).unwrap_or_default();
            let others = 0..self.names.statements.len();
            let mut others = others.filter(|held| !block.contains(held));
            self.own_type(*statement).is_some()
                && (self.text(*statement).starts_with("export ")
                    || others.any(|held| self.has_type(held, name)))
        };
        block.iter().copied().filter(is_shared).collect()
    }

    /// A type's name, and the line that goes on giving it that name once it
    /// stands in the module `local`.
    fn type_alias(&self, statement: usize, local: &str) -> Option<(String, String)> {
        let (name, head) = (self.is_type(statement)?, self.own_type(statement)?);
        let takes = head.split_once('<').map_or("", |(_, takes)| takes);
        let takes = takes.trim_end_matches('>').split(',');
        let takes = takes.map(|one| one.split('=').next().unwrap_or_default().trim());
        let given = match takes.collect::<Vec<_>>().join(", ") {
            given if given.is_empty() => given,
            given => format!("<{given}>"),
        };
        let exported = self.text(statement).starts_with("export ");
        let export = if exported { "export " } else { "" };
        let line = format!("{export}{head} = {local}.{name}{given}\n");
        Some((name.to_string(), line))
    }

    /// Whether a statement has the word `name` where it is neither a value nor
    /// a field.
    fn has_type(&self, statement: usize, name: &str) -> bool {
        let (text, start) = (self.text(statement), self.names.statements[statement].start);
        word_at(text, name).any(|at| {
            let mut uses = self.names.uses.iter();
            !text[..at].ends_with('.') && !uses.any(|used| used.start == start + at)
        })
    }

    /// Whether a statement gets a module or a service.
    fn reaches(&self, statement: usize) -> bool {
        let text = self.text(statement);
        text.contains("require(") || text.contains(":GetService(")
    }

    /// Whether the module can make what a statement defines itself: a service,
    /// a module, an instance by its path or a plain value.
    fn is_same_each_time(&self, statement: usize) -> bool {
        if self.is_type(statement).is_some() {
            return true;
        }
        let mut defined = self.defined(statement).peekable();
        let is_plain = |(index, known): (usize, &Definition)| {
            let Some(value) = &known.value else {
                return false;
            };
            let text = &self.source[value.clone()];
            let mut functions = self.names.functions.iter();
            let mut calls = self.names.calls.iter();
            let mut uses = self.names.uses.iter();
            let is_same = |callee: &str| {
                let method = callee.rsplit(':').next().unwrap_or_default();
                SAME_EACH_TIME.contains(&first_name(callee))
                    || ["GetService", "WaitForChild", "FindFirstChild"].contains(&method)
            };
            let is_text = text.starts_with(['"', '\'']);
            (is_text || !text.contains('{'))
                && !functions.any(|function| value.contains(&function.bytes.start))
                && (calls.by_ref())
                    .filter(|call| value.contains(&call.bytes.start))
                    .all(|call| is_same(&self.source[call.callee.clone()]))
                && uses.all(|found| match found.definition {
                    Some(own) if own == index => !found.writes,
                    Some(other) if value.contains(&found.start) => {
                        self.is_same_each_time(self.home(self.names.definitions[other].start))
                    }
                    _ => true,
                })
                && self.filling(index).next().is_none()
        };
        defined.peek().is_some() && defined.all(is_plain)
    }

    /// The statements the lines and the names ask for.
    fn asked(
        &self,
        script: &str,
        ranges: &[(usize, usize)],
        asked: &[&str],
    ) -> Result<Statements, String> {
        let mut block = Statements::new();
        let table = self.table.map(|table| &self.names.definitions[table]);
        for &(first, last) in ranges {
            for statement in 0..self.names.statements.len() {
                let (starts, ends) = self.lines(statement);
                if ends < first || starts > last {
                    continue;
                }
                if starts < first || ends > last {
                    let (first, last) = (first.min(starts), last.max(ends));
                    return Err(format!(
                        "Lines {starts}-{ends} of {script} are one statement; {script}:{first}-{last} takes it whole"
                    ));
                }
                let is_table = table.is_some_and(|table| self.home(table.start) == statement);
                if is_table || self.text(statement).starts_with("return") {
                    return Err(format!(
                        "Line {starts} of {script} is the module's own table or return, which stays; leave it out of the lines"
                    ));
                }
                block.insert(statement);
            }
        }
        for name in asked {
            let member = match table {
                Some(table) => name.strip_prefix(&table.name).unwrap_or(name),
                None => name,
            };
            let member = member.trim_start_matches(['.', ':']);
            let mut found = self.member(member).collect::<Statements>();
            let named = (0..self.names.statements.len()).filter(|statement| {
                let given = self.given(*statement);
                given.is_some_and(|(root, below)| {
                    let root = root.map(|root| self.names.definitions[root].name.as_str());
                    let names = root.into_iter().chain(below).collect::<Vec<_>>();
                    names.len() > 1 && names.join(".") == name.replace(':', ".")
                })
            });
            found.extend(named);
            let types = 0..self.names.statements.len();
            found.extend(types.filter(|statement| self.is_type(*statement) == Some(name)));
            let definitions = self.names.definitions.iter().enumerate();
            let locals = definitions.filter(|(_, known)| known.top && known.name == **name);
            for (index, known) in locals {
                found.insert(self.home(known.start));
                found.extend(self.filling(index));
            }
            if found.is_empty() {
                return Err(self.global(script, name).unwrap_or_else(|| {
                    format!(
                        "{script} has no {name} outside its functions; `rbx sr {} --outline` lists what it has",
                        quoted(script)
                    )
                }));
            }
            block.extend(found);
        }
        match block.is_empty() {
            true => Err(format!("{script} has nothing on these lines")),
            false => Ok(block),
        }
    }

    /// Why a global of the script cannot be moved or used from elsewhere.
    fn global(&self, script: &str, name: &str) -> Option<String> {
        let mut uses = self.names.uses.iter();
        let is_it = |used: &&Use| used.writes && used.definition.is_none() && used.name == name;
        let line = uses.find(is_it)?.line;
        Some(format!(
            "{name} (line {line} of {script}) is a global, which only {script} sees; write `local` before it there first"
        ))
    }

    /// What `block` uses of the locals and of the table's members, by the
    /// statements that define them: those outside it.
    fn used(&self, block: &Statements) -> Statements {
        let mut used = Statements::new();
        let uses = self.names.uses.iter();
        for found in uses.filter(|found| block.contains(&self.home(found.start))) {
            match found.definition {
                Some(table) if Some(table) == self.table => {
                    used.extend(self.member(self.member_at(found.start).unwrap_or_default()));
                }
                Some(index) if self.names.definitions[index].top => {
                    used.insert(self.home(self.names.definitions[index].start));
                    if !self.is_same_each_time(self.home(self.names.definitions[index].start)) {
                        used.extend(self.filling(index));
                    }
                }
                _ => {}
            }
        }
        let types = (0..self.names.statements.len()).filter(|statement| {
            let name = self.is_type(*statement);
            name.is_some_and(|name| block.iter().any(|held| self.has_type(*held, name)))
        });
        used.extend(types);
        &used - block
    }

    /// `f` where the table's use at a byte is `T.f` or `T:f`.
    fn member_at(&self, at: usize) -> Option<&str> {
        let after = &self.source[at + first_name(&self.source[at..]).len()..];
        let member = first_name(after.strip_prefix(['.', ':'])?);
        Some(member).filter(|member| !member.is_empty())
    }

    /// The uses of what a statement defines that lie outside `block`.
    fn used_outside(&self, statement: usize, block: &Statements) -> bool {
        let is_outside = |index: usize| {
            let mut uses = self.names.uses.iter();
            uses.any(|found| {
                found.definition == Some(index) && !block.contains(&self.home(found.start))
            })
        };
        let filled = self.given(statement).and_then(|(root, _)| root);
        let is_member = filled.is_some() && filled == self.table;
        is_member
            || filled.is_some_and(is_outside)
            || self.defined(statement).any(|(index, _)| is_outside(index))
    }

    /// `block` with what only it uses, and what it uses beside that: what the
    /// module makes itself, and what the rest of the script uses too.
    fn with_its_own(&self, block: &Statements) -> (Statements, Statements, Statements) {
        let mut shared = Statements::new();
        loop {
            let (mut all, mut copied) = (block.clone(), Statements::new());
            loop {
                let used = &self.used(&(&all | &copied)) - &shared;
                let (same, own) = used.into_iter().partition::<Statements, _>(|statement| {
                    self.own_type(*statement).is_none() && self.is_same_each_time(*statement)
                });
                let grown = own.iter().any(|own| !all.contains(own))
                    || same.iter().any(|same| !copied.contains(same));
                all.extend(own);
                copied.extend(same);
                if !grown {
                    break;
                }
            }
            let taken = &all - block;
            let outside = taken
                .into_iter()
                .filter(|own| self.used_outside(*own, &all));
            let outside = outside.collect::<Statements>();
            if outside.is_empty() {
                let used = self.used(&(&all | &copied));
                return (all, copied, &shared & &used);
            }
            shared.extend(outside);
        }
    }

    /// The names of what statements define, each with its line.
    fn named(&self, statements: &Statements) -> Vec<(String, usize)> {
        let mut named = Vec::<(String, usize)>::new();
        for &statement in statements {
            let line = self.lines(statement).0;
            let defined = self.defined(statement).map(|(_, known)| known.name.clone());
            let mut names = defined.collect::<Vec<_>>();
            names.extend(self.is_type(statement).map(str::to_string));
            if let Some((root, below)) = self.given(statement) {
                let root = root.map(|root| self.names.definitions[root].name.clone());
                let is_table = self.table.is_some_and(|table| {
                    root.as_ref() == Some(&self.names.definitions[table].name)
                });
                names.extend(match (is_table, below.first()) {
                    (true, Some(member)) => Some(member.to_string()),
                    _ => root,
                });
            }
            for name in names {
                if named.iter().all(|(known, _)| *known != name) {
                    named.push((name, line));
                }
            }
        }
        named
    }

    /// The locals of `block` that get new values while the rest of the script
    /// uses them too: an alias would not see these, a field of the module's
    /// table does.
    fn fields(&self, block: &Statements) -> Vec<usize> {
        let in_block = |at: usize| block.contains(&self.home(at));
        let changes = |index: &usize| {
            let known = &self.names.definitions[*index];
            let uses = || (self.names.uses.iter()).filter(|used| used.definition == Some(*index));
            let written = uses().filter(|used| used.writes).count();
            let given_once = usize::from(known.value.is_none());
            known.top
                && in_block(known.start)
                && written > given_once
                && uses().any(|used| !in_block(used.start))
        };
        let homes = (0..self.names.definitions.len()).filter(changes);
        let homes = homes.map(|index| self.home(self.names.definitions[index].start));
        let homes = homes.collect::<Statements>();
        let all = homes.iter().flat_map(|home| self.defined(*home));
        all.map(|(index, _)| index).collect()
    }

    /// The edits that make the locals `fields` ones of the table `table`: of
    /// their statement and of their uses that `searched` accepts.
    fn as_fields(
        &self,
        fields: &[usize],
        table: &str,
        searched: impl Fn(usize) -> bool,
    ) -> Vec<(Range<usize>, String)> {
        let field = |index: usize| format!("{table}.{}", self.names.definitions[index].name);
        let homes = fields
            .iter()
            .map(|index| self.home(self.names.definitions[*index].start));
        let mut edits = Vec::new();
        for home in homes
            .collect::<Statements>()
            .into_iter()
            .filter(|home| searched(*home))
        {
            let bytes = self.names.statements[home].clone();
            let defined = self.defined(home).collect::<Vec<_>>();
            let names = defined
                .iter()
                .map(|(index, _)| field(*index))
                .collect::<Vec<_>>();
            let value = defined[0].1.value.as_ref().map(|value| value.start);
            let head = &self.source[bytes.start..value.unwrap_or(bytes.end)];
            let kind = head.split_once(':').filter(|_| defined.len() == 1);
            let kind = kind.map(|(_, kind)| kind.trim().trim_end_matches('=').trim());
            let nil = if value.is_none() { "nil" } else { "" };
            edits.push((
                bytes.start..bytes.start + head.len(),
                format!("{} = {nil}", names.join(", ")),
            ));
            edits.extend(kind.map(|kind| (bytes.end..bytes.end, format!(" :: {kind}"))));
        }
        let uses = self.names.uses.iter();
        let uses = uses.filter(|found| searched(self.home(found.start)));
        edits.extend(uses.filter_map(|found| {
            let index = found.definition.filter(|index| fields.contains(index))?;
            Some((found.start..found.start + found.name.len(), field(index)))
        }));
        edits
    }

    /// Why an alias could not stand for something in `block`.
    fn changes(&self, script: &str, block: &Statements) -> Option<String> {
        if let Some(table) = self.table {
            let name = &self.names.definitions[table].name;
            for found in &self.names.uses {
                let is_held = block.contains(&self.home(found.start));
                if found.definition == Some(table)
                    && self.member_at(found.start).is_none()
                    && is_held
                {
                    return Some(format!(
                        "line {} uses {name} as a whole, so it has to stay in {script}",
                        found.line
                    ));
                }
            }
        }
        for index in self.fields(block) {
            let known = &self.names.definitions[index];
            let is_function = self
                .text(self.home(known.start))
                .starts_with("local function");
            if is_function || self.member(&known.name).next().is_some() {
                return Some(format!(
                    "{} (line {}) gets new values and both sides use it",
                    known.name,
                    self.line(known.start)
                ));
            }
        }
        for &statement in block {
            let Some((root, below)) = self.given(statement) else {
                continue;
            };
            let ([member], true) = (&*below, root.is_some() && root == self.table) else {
                continue;
            };
            let table = &self.names.definitions[self.table?].name;
            let target = format!("{table}.{member}");
            let own = &self.names.statements[statement];
            let mut given = self.names.given.iter();
            let given = given.find(|given| {
                self.source[given.target.clone()] == target && !own.contains(&given.target.start)
            });
            if let Some(given) = given {
                return Some(format!(
                    "{target} gets a new value on line {}, which an alias in {script} would not see",
                    given.line
                ));
            }
        }
        None
    }

    /// The statements with `edits`, which are in the order of the script, made.
    fn pieces(&self, statements: &Statements, edits: &[(Range<usize>, String)]) -> String {
        let mut text = String::new();
        for &statement in statements {
            let whole = self.whole(statement);
            if !text.is_empty() && self.source[..whole.start].ends_with("\n\n") {
                text.push('\n');
            }
            let mut at = whole.start;
            for (range, with) in edits
                .iter()
                .filter(|(range, _)| whole.contains(&range.start))
            {
                if range.start >= at {
                    text.push_str(&self.source[at..range.start]);
                    text.push_str(with);
                    at = range.end;
                }
            }
            text.push_str(&self.source[at..whole.end]);
            if !text.ends_with('\n') {
                text.push('\n');
            }
        }
        text
    }
}

fn listed(named: &[(String, usize)]) -> String {
    let named = named
        .iter()
        .map(|(name, line)| format!("{name} (line {line})"));
    named.collect::<Vec<_>>().join(", ")
}

/// A name for the module's table that nothing else has.
fn free_name(module: &str, taken: impl Fn(&str) -> bool) -> String {
    let name = module
        .chars()
        .filter(|ch| ch.is_alphanumeric() || *ch == '_');
    let name = name.collect::<String>();
    match name.is_empty() || name.starts_with(|first: char| first.is_ascii_digit()) || taken(&name)
    {
        true => format!("{name}Module")
            .trim_start_matches(char::is_numeric)
            .to_string(),
        false => name,
    }
}

/// Moves the lines `ranges` and the parts `asked` of one script into another,
/// a new one where that has no source. `stands` tells whether there is an
/// instance at a path.
pub(super) fn move_block(
    from: &Side,
    (ranges, asked): (&[(usize, usize)], &[&str]),
    to: &Side,
    stands: &dyn Fn(&[String]) -> bool,
) -> Result<Moved, String> {
    let name = from.name;
    let module_name = to.path.last().map_or(to.name, String::as_str);
    let read = |side: &Side| {
        crate::cli::syntax::syntax_failure(side.source)
            .map(|error| format!("{}: {}", side.name, error.message))
    };
    let (Some(script), Some(module)) = (Script::read(from.source), Script::read(to.source)) else {
        let error = read(from).or_else(|| read(to));
        return Err(error.unwrap_or_else(|| format!("{name} could not be read")));
    };
    let is_new = to.source.is_empty();
    if !is_new && module.table.is_none() {
        return Err(format!(
            "{} does not end in `return` with a table of its own, so nothing can be added to what it returns",
            to.name
        ));
    }
    if !required_at(to.source, to.path, from.path).is_empty() {
        return Err(format!(
            "{} requires {name}, which would have to require it back; move the lines into a module that does not",
            to.name
        ));
    }
    let chosen = script.asked(name, ranges, asked)?;
    let (mut block, copied, shared) = script.with_its_own(&chosen);
    let mut asked_too = shared.clone();
    let mut wider = block.clone();
    while !asked_too.is_empty() {
        wider.extend(&asked_too);
        asked_too = script.with_its_own(&wider).2;
    }
    if let Some(change) = script.changes(name, &wider) {
        return Err(format!("Nothing was moved: {change}"));
    }
    if !shared.is_empty() {
        let ranges = ranges.iter().map(|(first, last)| format!("{first}-{last}"));
        let mut parts = ranges.collect::<Vec<_>>();
        parts.extend(asked.iter().map(|name| name.to_string()));
        let more = (&wider - &block).into_iter();
        let more = more.filter(|statement| script.is_type(*statement).is_none());
        let more = script.named(&more.collect()).into_iter();
        let more = more.map(|(name, _)| name);
        parts.extend(more.filter(|name| !asked.contains(&name.as_str())));
        let changing = script.fields(&wider).into_iter();
        let changing = changing.map(|index| script.names.definitions[index].name.as_str());
        let first = match changing.collect::<Vec<_>>().join(",") {
            changing if changing.is_empty() => String::new(),
            changing => format!(
                "; to give what both change a module of its own first: `rbx se {} --to {}`",
                quoted(&format!("{name}:{changing}")),
                quoted(&format!(
                    "{}State",
                    from.path.last().map_or(name, String::as_str)
                ))
            ),
        };
        return Err(format!(
            "The rest of {name} uses {} too; `rbx se {} --to {}` moves that along, and {name} uses it from there{first}",
            listed(&script.named(&shared)),
            quoted(&format!("{name}:{}", parts.join(","))),
            quoted(to.name)
        ));
    }

    let definitions = &script.names.definitions;
    let known = |name: &str| definitions.iter().any(|known| known.name == name);
    let table = match module.table {
        Some(table) => module.names.definitions[table].name.clone(),
        None => free_name(module_name, known),
    };
    let taken = |name: &str| {
        let mut definitions = module.names.definitions.iter();
        definitions.any(|known| known.top && known.name == name)
    };
    let has_type = |name: &str| word_at(to.source, &format!("type {name}")).next().is_some();
    block.retain(|statement| {
        let name = script.is_type(*statement);
        chosen.contains(statement) || !name.is_some_and(has_type)
    });
    let clashes = script
        .named(&block)
        .into_iter()
        .find(|(name, _)| taken(name) || has_type(name) || module.member(name).next().is_some());
    if let Some((clash, _)) = clashes {
        return Err(format!(
            "{} has a {clash} already; nothing was moved",
            to.name
        ));
    }

    let mut edits = edits_for_place(from.source, from.path, to.path, stands);
    if let Some(own) = script.table {
        let uses = script.names.uses.iter();
        let uses = uses.filter(|found| {
            found.definition == Some(own) && block.contains(&script.home(found.start))
        });
        edits
            .extend(uses.map(|found| (found.start..found.start + found.name.len(), table.clone())));
    }
    let fields = script.fields(&block);
    edits.extend(script.as_fields(&fields, &table, |home| block.contains(&home)));
    let start = |statement: &usize| script.names.statements[*statement].start;
    let shared_types = script.shared_types(&block);
    let hidden = shared_types
        .iter()
        .filter(|statement| !script.text(**statement).starts_with("export "));
    edits.extend(hidden.map(|statement| (start(statement)..start(statement), "export ".into())));
    edits.sort_by_key(|(range, _)| (range.start, range.end));
    let kept = |statement: &usize| {
        let names = script.named(&Statements::from([*statement]));
        is_new || !names.iter().all(|(name, _)| taken(name) || has_type(name))
    };
    let added = copied.iter().copied().filter(kept).collect::<Statements>();
    let head = script
        .pieces(&added, &edits)
        .replace("export type ", "type ");
    let mut body = script.pieces(&block, &edits);

    let first = *block.first().unwrap_or(&0);
    let own = required_at(from.source, from.path, to.path)
        .into_iter()
        .find_map(|at| {
            let holds = |known: &&Definition| {
                let mut value = known.value.iter();
                known.top && value.any(|value| value.contains(&at)) && script.home(at) < first
            };
            definitions.iter().find(holds)
        });
    let local = own.map_or_else(|| free_name(module_name, known), |known| known.name.clone());
    let exported = block
        .iter()
        .flat_map(|statement| script.defined(*statement));
    let exported = exported.filter(|(index, _)| {
        let mut uses = script.names.uses.iter();
        !fields.contains(index)
            && uses.any(|found| {
                found.definition == Some(*index) && !block.contains(&script.home(found.start))
            })
    });
    let exported = exported
        .map(|(_, known)| known.name.as_str())
        .collect::<Vec<_>>();
    if !exported.is_empty() {
        let exports = exported
            .iter()
            .filter(|name| script.member(name).all(|at| !block.contains(&at)));
        let exports = exports.map(|name| format!("{table}.{name} = {name}\n"));
        body = format!("{body}\n{}", exports.collect::<String>());
    }

    let mut aliases = Vec::new();
    let mut left = Vec::<(Range<usize>, String)>::new();
    for &statement in &block {
        let mut lines = script
            .defined(statement)
            .filter(|(_, known)| exported.contains(&known.name.as_str()))
            .map(|(_, known)| {
                (
                    known.name.clone(),
                    format!("local {0} = {local}.{0}\n", known.name),
                )
            })
            .collect::<Vec<_>>();
        if let Some((root, below)) = script.given(statement)
            && let ([member], Some(own)) = (&*below, root.filter(|_| root == script.table))
        {
            let own = &definitions[own].name;
            lines.push((
                format!("{own}.{member}"),
                format!("{own}.{member} = {local}.{member}\n"),
            ));
        }
        if shared_types.contains(&statement) {
            lines.extend(script.type_alias(statement, &local));
        }
        let (names, lines): (Vec<_>, Vec<_>) = lines.into_iter().unzip();
        aliases.extend(names);
        left.push((script.whole(statement), lines.concat()));
    }
    left.extend(script.as_fields(&fields, &local, |home| !block.contains(&home)));
    let mut unused = Statements::new();
    for &statement in copied.iter().rev() {
        let gone = &block | &unused;
        if script.is_type(statement).is_none() && !script.used_outside(statement, &gone) {
            unused.insert(statement);
            left.push((script.whole(statement), String::new()));
        }
    }
    let runs = block.iter().any(|statement| {
        let defines = script.defined(*statement).next().is_some();
        !defines && script.given(*statement).is_none() && script.is_type(*statement).is_none()
    });
    if own.is_none() {
        let same = |statement: &usize| {
            !runs && script.is_type(*statement).is_none() && script.is_same_each_time(*statement)
        };
        let above = (0..first).rev().filter(same);
        let above = above
            .clone()
            .find(|above| script.reaches(*above))
            .or_else(|| above.max());
        let at = above.map_or(script.whole(first).start, |above| script.whole(above).end);
        let way = way_to(from.source, at, from.path, to.path);
        let require = match aliases.is_empty() && fields.is_empty() {
            true => format!("require({way})\n"),
            false => format!("local {local} = require({way})\n"),
        };
        left.push((at..at, require));
    }
    // The require goes before what stands where it was put.
    left.sort_by_key(|(range, _)| (range.start, range.end));
    left.push((from.source.len()..from.source.len(), String::new()));
    let mut rest = String::new();
    let (mut at, mut before) = (0, None);
    for (range, with) in left {
        let mut between = &from.source[at.min(range.start)..range.start];
        // Aliases stand together, and where a statement went one blank line does.
        let is_line = with.ends_with('\n') && !range.is_empty();
        if is_line && before == Some(true) && between.trim().is_empty() {
            between = "";
        }
        while before == Some(false) && (rest.is_empty() || rest.ends_with("\n\n")) {
            let Some(less) = between.strip_prefix('\n') else {
                break;
            };
            between = less;
        }
        rest.push_str(between);
        rest.push_str(&with);
        before = (is_line || with.is_empty()).then_some(is_line);
        at = at.max(range.end);
    }

    let to_text = match module.names.statements.last() {
        Some(end) => {
            let last = module
                .whole(module.names.statements.len() - 1)
                .start
                .min(end.start);
            let leading = (0..module.names.statements.len())
                .take_while(|statement| module.is_same_each_time(*statement))
                .last();
            let hot = to.source.lines().take_while(|line| line.starts_with("--!"));
            let hot = hot.map(|line| line.len() + 1).sum::<usize>();
            let top = leading.map_or(hot, |leading| module.whole(leading).end);
            let (above, below) = (&to.source[top..last], &to.source[last..]);
            format!("{}{head}{above}{body}\n{below}", &to.source[..top])
        }
        None => {
            let hot = from
                .source
                .lines()
                .take_while(|line| line.starts_with("--!"));
            let hot = hot.map(|line| format!("{line}\n")).collect::<String>();
            let gap = if head.is_empty() { "" } else { "\n" };
            format!("{hot}{head}{gap}local {table} = {{}}\n\n{body}\nreturn {table}\n")
        }
    };
    for (side, text, before) in [(from, &rest, from.source), (to, &to_text, from.source)] {
        if let Some(error) = crate::cli::syntax::syntax_failure(text) {
            return Err(format!(
                "{} would not parse: {}; nothing was moved",
                side.name, error.message
            ));
        }
        let was = [
            undefined(side.name, before),
            undefined(side.name, to.source),
        ]
        .concat();
        let lacks = undefined(side.name, text).into_iter().map(|(name, _)| name);
        let lacks = lacks.filter(|name| was.iter().all(|(known, _)| known != name));
        let lacks = lacks.collect::<Vec<_>>();
        if let Some(global) = lacks.iter().find_map(|name| script.global(from.name, name)) {
            return Err(global);
        }
        if !lacks.is_empty() {
            return Err(format!(
                "{} would lack {}; nothing was moved",
                side.name,
                lacks.join(", ")
            ));
        }
    }

    let constants = (added.iter().copied())
        .filter(|added| !script.reaches(*added) && script.is_type(*added).is_none())
        .collect::<Statements>();
    let along = &(&(&block - &chosen) - &shared_types) | &(&constants & &unused);
    let told = [
        ("went along, used by nothing else", along),
        ("now in both, each with its own", &constants - &unused),
    ];
    let told = told.map(|(words, statements)| (words, script.named(&statements)));
    let mut told = (told.iter())
        .filter(|(_, named)| !named.is_empty())
        .map(|(words, named)| format!("{words}: {}", listed(named)))
        .collect::<Vec<_>>();
    if !aliases.is_empty() {
        told.push(format!(
            "still in {name}, as aliases: {}",
            aliases.join(", ")
        ));
    }
    if !fields.is_empty() {
        let fields = fields
            .iter()
            .map(|field| format!("{local}.{}", definitions[*field].name));
        let fields = fields.collect::<Vec<_>>().join(", ");
        told.push(format!("get new values, so {name} uses them as {fields}"));
    }
    let mut lines = Vec::<(usize, usize)>::new();
    for statement in &block {
        let (first, last) = script.lines(*statement);
        match lines.last_mut() {
            Some((_, before))
                if script
                    .source
                    .lines()
                    .skip(*before)
                    .take(first.saturating_sub(*before + 1))
                    .all(|line| line.trim().is_empty() || line.trim().starts_with("--")) =>
            {
                *before = last
            }
            _ => lines.push((first, last)),
        }
    }
    Ok(Moved {
        from: rest,
        to: to_text,
        lines,
        told,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(path: &str) -> Vec<String> {
        path.split('.').map(String::from).collect()
    }

    fn moved(source: &str, what: &str, module: &str) -> Result<Moved, String> {
        let (mut ranges, mut asked) = (Vec::new(), Vec::new());
        for part in what.split(',') {
            match part.split_once('-') {
                Some((first, last)) => ranges.push((first.parse().unwrap(), last.parse().unwrap())),
                None => asked.push(part),
            }
        }
        let (big, new) = (
            path("ServerScriptService.Big"),
            path("ServerScriptService.Lib.New"),
        );
        let from = Side {
            name: "Big",
            path: &big,
            source,
        };
        let to = Side {
            name: "New",
            path: &new,
            source: module,
        };
        let game = [
            "ServerScriptService.Big",
            "ServerScriptService.Prices",
            "ServerScriptService.Lib",
        ]
        .map(path);
        let stands = |path: &[String]| game.iter().any(|place| place.starts_with(path));
        move_block(&from, (&ranges, &asked), &to, &stands)
    }

    const BIG: &str = "\
--!strict
local Players = game:GetService(\"Players\")
local Prices = require(script.Parent.Prices)
local LIMIT = 5

local Big = {}
local carts = {}
local sold = 0

local function count(cart)
	return #cart
end

-- Adds one item.
function Big.Add(player, id)
	local cart = carts[player]
	if count(cart) < LIMIT then
		table.insert(cart, Prices[id])
	end
end

function Big.Total(player)
	return count(carts[player])
end

function Big.Sell()
	sold += 1
	return Players
end

return Big
";

    #[test]
    fn a_block_goes_with_what_only_it_uses_and_leaves_aliases() {
        let ran = moved(BIG, "14-24", "").unwrap();
        assert_eq!(
            ran.to,
            "\
--!strict
local Prices = require(script.Parent.Parent.Prices)
local LIMIT = 5

local New = {}

local carts = {}

local function count(cart)
	return #cart
end

-- Adds one item.
function New.Add(player, id)
	local cart = carts[player]
	if count(cart) < LIMIT then
		table.insert(cart, Prices[id])
	end
end

function New.Total(player)
	return count(carts[player])
end

return New
"
        );
        assert_eq!(
            ran.from,
            "\
--!strict
local Players = game:GetService(\"Players\")
local New = require(script.Parent.Lib.New)

local Big = {}
local sold = 0

Big.Add = New.Add
Big.Total = New.Total

function Big.Sell()
	sold += 1
	return Players
end

return Big
"
        );
        assert_eq!(
            ran.told,
            [
                "went along, used by nothing else: LIMIT (line 4), carts (line 7), count (line 10)",
                "still in Big, as aliases: Big.Add, Big.Total"
            ]
        );
        let limited = BIG.replace("sold += 1", "sold += LIMIT");
        let told = moved(&limited, "Big.Add,Big.Total", "").unwrap().told;
        assert_eq!(told[1], "now in both, each with its own: LIMIT (line 4)");
    }

    #[test]
    fn a_type_goes_with_the_first_block_that_needs_it() {
        let source = "local Types = require(script.Parent.Prices)\nlocal Kit = require(script.Parent.Lib)\n\ntype Id = Types.Id\ntype List<T, K = Id> = { [K]: T }\nexport type Cart = { items: List<Id>, by: Kit.Buyer }\ntype Own = number\n\nlocal function add(cart: Cart, id: Id): Own\n\treturn #cart.items\nend\n\nlocal function clear(cart: Cart, all: List<number>, kit: Kit.Buyer) end\n\nreturn { add, clear }\n";
        let ran = moved(source, "add", "").unwrap();
        assert_eq!(
            ran.to,
            "local Types = require(script.Parent.Parent.Prices)\nlocal Kit = require(script.Parent)\n\ntype Id = Types.Id\n\nlocal New = {}\n\nexport type List<T, K = Id> = { [K]: T }\nexport type Cart = { items: List<Id>, by: Kit.Buyer }\ntype Own = number\n\nlocal function add(cart: Cart, id: Id): Own\n\treturn #cart.items\nend\n\nNew.add = add\n\nreturn New\n"
        );
        assert_eq!(
            ran.from,
            "local Types = require(script.Parent.Prices)\nlocal Kit = require(script.Parent.Lib)\nlocal New = require(script.Parent.Lib.New)\n\ntype Id = Types.Id\ntype List<T, K = Id> = New.List<T, K>\nexport type Cart = New.Cart\n\nlocal add = New.add\n\nlocal function clear(cart: Cart, all: List<number>, kit: Kit.Buyer) end\n\nreturn { add, clear }\n"
        );
        assert_eq!(
            ran.told,
            [
                "went along, used by nothing else: Own (line 7)",
                "still in Big, as aliases: List, Cart, add"
            ]
        );
        let ran = moved(source, "Own,List", "").unwrap();
        assert!(
            ran.to.contains("local New = {}\n\nexport type List"),
            "{}",
            ran.to
        );
    }

    #[test]
    fn a_block_goes_into_a_module_that_is_there() {
        let new = "local Prices = require(script.Parent.Parent.Prices)\n\nlocal Kit = {}\n\nfunction Kit.Old()\n\treturn Prices\nend\n\nreturn Kit\n";
        let ran = moved(BIG, "Add,Total", new).unwrap();
        let kept = "local Prices = require(script.Parent.Parent.Prices)\nlocal LIMIT = 5\n\nlocal Kit = {}\n\nfunction Kit.Old()\n\treturn Prices\nend\n\nlocal carts = {}\n";
        assert!(ran.to.starts_with(kept), "{}", ran.to);
        assert!(
            ran.to.ends_with(
                "function Kit.Total(player)\n\treturn count(carts[player])\nend\n\nreturn Kit\n"
            ),
            "{}",
            ran.to
        );
        assert!(ran.from.contains("Big.Total = New.Total\n"));
    }

    #[test]
    fn a_block_that_cannot_go_is_refused_with_what_would() {
        for (source, what, told) in [
            (
                BIG,
                "Add",
                "The rest of Big uses carts (line 7), count (line 10) too; `rbx se Big:Add,carts,count --to New` moves that along, and Big uses it from there",
            ),
            (
                BIG,
                "16-24",
                "Lines 15-20 of Big are one statement; Big:15-24 takes it whole",
            ),
            (
                BIG,
                "1-31",
                "Line 6 of Big is the module's own table or return, which stays; leave it out of the lines",
            ),
            (
                BIG,
                "Ad",
                "Big has no Ad outside its functions; `rbx sr Big --outline` lists what it has",
            ),
            (
                "local n = 0\nlocal function up()\n\tn += 1\nend\nup()\nprint(n)\n",
                "up",
                "The rest of Big uses n (line 1) too; `rbx se Big:up,n --to New` moves that along, and Big uses it from there; to give what both change a module of its own first: `rbx se Big:n --to BigState`",
            ),
            (
                "local M = {}\nfunction M.new()\n\treturn setmetatable({}, M)\nend\nreturn M\n",
                "new",
                "Nothing was moved: line 3 uses M as a whole, so it has to stay in Big",
            ),
            (
                "function go()\nend\nlocal function run()\n\tgo()\nend\nrun()\n",
                "run",
                "go (line 1 of Big) is a global, which only Big sees; write `local` before it there first",
            ),
        ] {
            assert_eq!(moved(source, what, "").unwrap_err(), told);
        }
        // What gets new values is a field that both sides use.
        let source = "local n: number, m = 0, 1\nlocal last: string? = nil\nlocal function up()\n\tn += 1\n\tlast = `up {n}`\nend\nup()\nprint(n, m, last)\n";
        let ran = moved(source, "up,n,m,last", "").unwrap();
        assert_eq!(
            ran.from,
            "local New = require(script.Parent.Lib.New)\nlocal up = New.up\nup()\nprint(New.n, New.m, New.last)\n"
        );
        assert_eq!(
            ran.to,
            "local New = {}\n\nNew.n, New.m = 0, 1\nNew.last = nil :: string?\nlocal function up()\n\tNew.n += 1\n\tNew.last = `up {New.n}`\nend\n\nNew.up = up\n\nreturn New\n"
        );
        // With the names the refusal gives it goes, and the script keeps aliases.
        let ran = moved(BIG, "Add,carts,count", "").unwrap();
        assert!(
            ran.from.contains("local carts = New.carts\n"),
            "{}",
            ran.from
        );
        assert!(
            ran.to.contains("New.carts = carts\nNew.count = count\n"),
            "{}",
            ran.to
        );
    }
}
