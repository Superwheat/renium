//! `rbx how`: a function, remote, name or script with the code around it in
//! one reply, and the line a function read ends with.

use std::ops::RangeInclusive;

use serde_json::{Value, json};

use super::luau_trail::{Index, Place, Use};
use super::tools::{
    ScriptMapping, function_handle, relative, resolve_read_target, script_or_outline,
    script_read_text, split_target,
};

/// Tokens one reply holds unless `--more` says otherwise.
const TOKENS: usize = 1_500;

/// The most lines a function or value around the code asked for prints whole.
/// On the reads that followed in real sessions a longer one cost more than
/// the call it saved, and so did any caller.
const WHOLE_LINES: usize = 8;

/// The most lines a piece prints whole that holds a word asked for, after the
/// first, and the most functions of one name that do.
const MENTION_LINES: usize = 60;
const NAMESAKES: usize = 3;

const LINE_CHARS: usize = 160;

/// The lines before one asked for in a function too long to print whole.
const LINES_BEFORE: usize = 20;

/// The functions a read names after the ones it printed.
const NAMED_AFTER_READ: usize = 6;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Code,
    Reads,
    Callers,
    Ends,
    Calls,
    Others,
}

impl Part {
    fn title(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Reads => "reads",
            Self::Callers => "called by",
            Self::Ends => "other end",
            Self::Calls => "calls",
            Self::Others => "also in",
        }
    }

    fn most_entries(self) -> usize {
        match self {
            Self::Code => usize::MAX,
            Self::Reads => 8,
            Self::Callers | Self::Ends => 6,
            Self::Calls => 12,
            Self::Others => 24,
        }
    }
}

/// A named function, a whole statement at the top of a script, or a
/// definition.
#[derive(Clone)]
struct Piece {
    script: usize,
    lines: RangeInclusive<usize>,
    name: String,
    function: Option<usize>,
}

impl Piece {
    fn function(index: &Index, script: usize, function: usize) -> Self {
        let found = &index.scripts[script].functions()[function];
        Self {
            script,
            lines: found.first_line..=found.last_line,
            name: found.name.clone(),
            function: Some(function),
        }
    }

    fn around(index: &Index, place: Place) -> Self {
        let source = &index.scripts[place.script];
        if let Some(function) = source.function_at(place.line) {
            return Self::function(index, place.script, function);
        }
        let (lines, name) = source.statement(place.line);
        Self {
            script: place.script,
            lines,
            name,
            function: None,
        }
    }

    fn holds(&self, other: &Self) -> bool {
        self.script == other.script
            && self.lines.start() <= other.lines.start()
            && self.lines.end() >= other.lines.end()
    }

    fn length(&self) -> usize {
        self.lines.end() + 1 - self.lines.start()
    }

    /// The name `sr` and `how` take for it.
    fn handle(&self, index: &Index) -> String {
        let script = index.short_name(self.script);
        match self.function {
            Some(function) => {
                let functions = index.scripts[self.script].functions();
                let name = function_handle(&functions[function], functions);
                format!("{script}:{name}")
            }
            None => script.to_string(),
        }
    }
}

struct Entry {
    part: Part,
    piece: Piece,
    /// The line that calls, reads or connects.
    line: Option<usize>,
    sure: bool,
    whole: bool,
}

impl Entry {
    /// A piece named on one line.
    fn named(part: Part, piece: Piece, line: Option<usize>) -> Self {
        Self {
            part,
            piece,
            line,
            sure: true,
            whole: false,
        }
    }

    fn text(&self, index: &Index) -> String {
        let source = &index.scripts[self.piece.script];
        let (first, last) = (self.piece.lines.start(), self.piece.lines.end());
        if self.whole {
            let code = source.source(&self.piece.lines);
            let name = &self.piece.name;
            return format!("{}\n{first}-{last} {name}\n{code}\n", source.path);
        }
        let mut text = self.piece.handle(index);
        if let Some(line) = self.line {
            let mark = if self.piece.function.is_some() {
                ' '
            } else {
                ':'
            };
            let code = self.line_text(source.line(line).trim());
            let cut = code.char_indices().nth(LINE_CHARS);
            let code = cut.map_or(code.as_str(), |(at, _)| &code[..at]);
            text.push_str(&format!("{mark}{line}: {code}"));
        } else if let Some(function) = self.piece.function {
            let parameters = source.functions()[function].parameters.join(", ");
            text.push_str(&format!("({parameters}) {first}-{last}"));
        } else {
            text.push_str(&format!(":{first}-{last}"));
        }
        text.push_str(if self.sure { "\n" } else { "  (not certain)\n" });
        text
    }

    /// A line of a table, `Speed = 16`, with the name the code reads it by,
    /// `Config.Walk.Speed = 16`.
    fn line_text(&self, line: &str) -> String {
        let name = &self.piece.name;
        let field = name.rsplit_once('.').filter(|_| self.part == Part::Reads);
        match field.and_then(|(_, field)| line.strip_prefix(field)) {
            Some(rest) if !rest.starts_with(['.', ':']) => format!("{name}{rest}"),
            _ => line.to_string(),
        }
    }

    fn value(&self, index: &Index) -> Value {
        let source = &index.scripts[self.piece.script];
        let mut value = json!({
            "part": self.part.title(),
            "path": source.path,
            "name": self.piece.name,
            "startLine": self.piece.lines.start(),
            "endLine": self.piece.lines.end(),
        });
        if self.whole {
            value["source"] = json!(source.source(&self.piece.lines));
        }
        if let Some(line) = self.line {
            value["line"] = json!(line);
            value["text"] = json!(source.line(line).trim());
        }
        if !self.sure {
            value["certain"] = json!(false);
        }
        value
    }
}

/// Whether a definition says nothing its use does not: it is empty, a
/// service or a module.
fn says_nothing(line: &str) -> bool {
    let value = line.split_once('=').map_or("", |(_, value)| value.trim());
    let value = value.trim_end_matches([',', ';']);
    matches!(value, "" | "{}" | "nil" | "false" | "true" | "0")
        || value.starts_with("require(")
        || value.starts_with("game:GetService(") && value.ends_with("\")")
}

struct Reply<'a> {
    mapping: &'a ScriptMapping<'a>,
    index: &'a Index,
    /// Source characters the reply may still print.
    left: usize,
    /// How many times the default budget it has.
    scale: usize,
    /// The code whose surroundings it prints.
    subjects: Vec<Piece>,
    scripts: Vec<Value>,
    entries: Vec<Entry>,
    left_out: usize,
    /// Why a target of several is not in the reply.
    missing: Vec<String>,
}

impl Reply<'_> {
    fn is_shown(&self, piece: &Piece) -> bool {
        let mut shown = self.entries.iter().filter(|entry| entry.whole);
        shown.any(|entry| entry.piece.holds(piece))
    }

    /// Prints a piece whole where that fits; the first of a reply that is too
    /// long prints its start and names the rest by its lines, any other one
    /// is named.
    fn add_code(&mut self, piece: Piece) {
        if self.is_shown(&piece) {
            return;
        }
        self.subjects.push(piece.clone());
        let mut entry = Entry::named(Part::Code, piece, None);
        entry.whole = true;
        let length = entry.text(self.index).len();
        if length > self.left && self.entries.is_empty() {
            let source = &self.index.scripts[entry.piece.script];
            let (first, end) = entry.piece.lines.clone().into_inner();
            let mut length = 0;
            let fits = |line: &usize| {
                length += source.line(*line).len() + 1;
                length <= self.left
            };
            let last = (first..end).take_while(fits).last().unwrap_or(first);
            entry.piece.lines = first..=last;
            self.left = 0;
            let rest = Piece {
                lines: last + 1..=end,
                function: None,
                ..entry.piece.clone()
            };
            self.entries.push(entry);
            self.entries.push(Entry::named(Part::Others, rest, None));
            return;
        }
        if length > self.left {
            entry.part = Part::Others;
            entry.whole = false;
        }
        self.left = self.left.saturating_sub(entry.text(self.index).len());
        self.entries.push(entry);
    }

    fn script(&self, name: &str) -> Option<usize> {
        let file = resolve_read_target(self.mapping, name).ok()?;
        self.index.script_at(&relative(self.mapping.root, &file))
    }

    fn functions(&self, script: Option<usize>, name: &str) -> Vec<Piece> {
        let mut found = self.index.functions_named(name);
        found.retain(|(at, _)| script.is_none_or(|script| script == *at));
        found.sort_by_key(|(script, _)| self.index.scripts[*script].is_stored());
        found
            .into_iter()
            .map(|(script, function)| Piece::function(self.index, script, function))
            .collect()
    }

    /// Adds the code a target names: `SCRIPT:LINE`, `SCRIPT:FUNCTION`, a
    /// function, a script, or any word its scripts hold.
    fn add_target(&mut self, target: &str) -> anyhow::Result<()> {
        let (path, ranges, names) = split_target(target);
        let module = target.rsplit_once(['.', ':']);
        if !ranges.is_empty() {
            let file = resolve_read_target(self.mapping, path)
                .map_err(|failure| anyhow::anyhow!(failure.0.m))?;
            let script = self
                .index
                .script_at(&relative(self.mapping.root, &file))
                .ok_or_else(|| anyhow::anyhow!("{path} is not under the source folder"))?;
            let source = &self.index.scripts[script];
            for (line, _) in ranges {
                let lines = source.line_count();
                anyhow::ensure!((1..=lines).contains(&line), "{path} has {lines} lines");
                let mut piece = Piece::around(self.index, Place { script, line });
                if source.source(&piece.lines).len() > self.left {
                    let first = (*piece.lines.start()).max(line.saturating_sub(LINES_BEFORE));
                    piece.lines = first..=*piece.lines.end();
                }
                self.add_code(piece);
            }
        } else if let Some(script) = names.first().and_then(|_| self.script(path)) {
            for name in names {
                let functions = self.functions(Some(script), name);
                match functions.is_empty() {
                    true => self.add_mentions(Some(script), name)?,
                    false => functions.into_iter().for_each(|piece| self.add_code(piece)),
                }
            }
        } else if let functions = self.functions(None, target)
            && !functions.is_empty()
        {
            if functions.len() > NAMESAKES {
                let named = functions.into_iter();
                let named = named.map(|piece| Entry::named(Part::Others, piece, None));
                self.add_lines(named.collect());
            } else {
                functions.into_iter().for_each(|piece| self.add_code(piece));
            }
        } else if let Some((module, name)) = module
            && let Some(script) = self.script(module)
            && let functions = self.functions(Some(script), name)
            && !functions.is_empty()
        {
            functions.into_iter().for_each(|piece| self.add_code(piece));
        } else if let Some(script) = self.script(target) {
            let mut value = script_or_outline(self.mapping, &self.index.scripts[script].path)
                .map_err(|failure| anyhow::anyhow!(failure.0.m))?;
            let users = self.index.users(script);
            let names = users.iter().map(|user| self.index.short_name(*user));
            value["usedBy"] = json!(names.collect::<Vec<_>>());
            self.scripts.push(value);
        } else {
            self.add_mentions(None, target)?;
        }
        Ok(())
    }

    /// Adds the functions and statements that hold a word, those with the
    /// most of it first: whole while they are short, else the lines with it.
    fn add_mentions(&mut self, script: Option<usize>, word: &str) -> anyhow::Result<()> {
        let index = self.index;
        let subjects = self.subjects.len();
        let mut found: Vec<(Piece, Vec<usize>)> = Vec::new();
        for place in index.mentions(word) {
            if script.is_some_and(|script| script != place.script) {
                continue;
            }
            let line = place.line;
            let piece = Piece::around(index, place);
            match found.iter_mut().rfind(|(known, _)| known.holds(&piece)) {
                Some((_, lines)) if lines.contains(&line) => {}
                Some((_, lines)) => lines.push(line),
                None => found.push((piece, vec![line])),
            }
        }
        if found.is_empty() {
            anyhow::bail!("No script of the project holds {word}");
        }
        let scripts = found
            .iter()
            .map(|(piece, _)| piece.script)
            .collect::<Vec<_>>();
        found.retain(|(piece, _)| {
            // Where a script finds the remote says less than where it uses it.
            let line = index.scripts[piece.script].line(*piece.lines.start());
            let value = line
                .strip_prefix("local ")
                .and_then(|line| line.split_once('='));
            let finds = piece.length() == 1 && value.is_some_and(|(_, value)| value.contains(word));
            !finds
                || scripts
                    .iter()
                    .filter(|script| **script == piece.script)
                    .count()
                    == 1
        });
        found.sort_by_key(|(piece, lines)| {
            let named = usize::from(piece.name.contains(word)) * 3;
            let stored = index.scripts[piece.script].is_stored();
            (
                stored,
                piece.length() == 1,
                usize::MAX - lines.len() - named,
            )
        });
        let share = self.left * 2 / 5;
        let mut others = Vec::new();
        for (piece, lines) in found {
            let source = &index.scripts[piece.script];
            let named = piece.name.contains(word) && self.subjects.len() == subjects;
            let long = piece.length() > MENTION_LINES * self.scale
                && !(named && source.source(&piece.lines).len() < self.left - share);
            for line in lines {
                let part = Piece {
                    lines: match long {
                        true => source.definition_lines(line),
                        false => piece.lines.clone(),
                    },
                    function: piece.function.filter(|_| !long),
                    ..piece.clone()
                };
                let short = part.length() <= MENTION_LINES * self.scale || !long;
                if part.length() > 1 && short && self.left > share {
                    self.add_code(part);
                } else if !self.is_shown(&part) {
                    others.push(Entry::named(Part::Others, piece.clone(), Some(line)));
                }
            }
        }
        self.subjects.truncate(subjects + 1);
        self.add_lines(others);
        Ok(())
    }

    /// What surrounds the code printed so far.
    fn add_trail(&mut self) {
        let index = self.index;
        let mut trail: Vec<Entry> = Vec::new();
        let mut add = |part: Part, piece: Piece, line: Option<usize>, sure: bool| {
            let known = trail.iter().any(|other| {
                let same = other.part == part && other.piece.script == piece.script;
                same && other.piece.lines == piece.lines
                    && (part != Part::Callers || other.line == line)
            });
            if !known {
                let entry = Entry::named(part, piece, line);
                trail.push(Entry { sure, ..entry });
            }
        };
        for piece in &self.subjects {
            let mut uses = index.uses(piece.script, &piece.lines, true);
            let callers = piece
                .function
                .map(|function| index.callers(piece.script, function));
            for (place, sure) in callers.into_iter().flatten() {
                // The line that connects a function to a remote leads to the
                // other end of that remote.
                let connects = index.uses(place.script, &(place.line..=place.line), true);
                uses.extend(
                    connects
                        .into_iter()
                        .filter(|used| matches!(used, Use::Ends(_))),
                );
                let line = Some(place.line);
                add(Part::Callers, Piece::around(index, place), line, sure);
            }
            for used in uses {
                match used {
                    Use::Call(call) => {
                        let piece = Piece::function(index, call.script, call.function);
                        add(Part::Calls, piece, None, call.sure);
                    }
                    Use::Value(Place { script, line }, name) => {
                        let source = &index.scripts[script];
                        let lines = source.definition_lines(line);
                        if lines.end() > &line || !says_nothing(source.line(line)) {
                            let piece = Piece {
                                script,
                                lines,
                                name,
                                function: None,
                            };
                            add(Part::Reads, piece, Some(line), true);
                        }
                    }
                    Use::Ends(places) => {
                        for place in places {
                            let line = place.line;
                            let on_line = index.uses(place.script, &(line..=line), false);
                            let handed = on_line.into_iter().find_map(|used| match used {
                                Use::Call(call) if !call.called => {
                                    Some(Piece::function(index, call.script, call.function))
                                }
                                _ => None,
                            });
                            let piece = handed.unwrap_or_else(|| Piece::around(index, place));
                            add(Part::Ends, piece, Some(line), true);
                        }
                    }
                }
            }
        }
        let shows = |shown: &Entry, entry: &Entry| match shown.whole {
            true => shown.piece.holds(&entry.piece),
            false => {
                let script = shown.piece.script == entry.piece.script;
                script && entry.line.is_some() && shown.line == entry.line
            }
        };
        trail.retain(|entry| !self.entries.iter().any(|shown| shows(shown, entry)));
        trail.sort_by_key(|entry| index.scripts[entry.piece.script].is_stored());
        self.add_lines(trail);
    }

    /// Adds entries as one line each, then prints the short ones whole while
    /// the budget lasts.
    fn add_lines(&mut self, entries: Vec<Entry>) {
        let index = self.index;
        let start = self.entries.len();
        for entry in entries {
            let same = self.entries[start..].iter();
            let count = same.filter(|other| other.part == entry.part).count();
            let length = entry.text(index).len();
            if count >= entry.part.most_entries().saturating_mul(self.scale) || length > self.left {
                self.left_out += 1;
                continue;
            }
            self.left -= length;
            self.entries.push(entry);
        }
        for part in [Part::Reads, Part::Ends, Part::Calls] {
            for at in start..self.entries.len() {
                let entry = &self.entries[at];
                let length = entry.piece.length();
                if entry.part != part
                    || length == 1 && entry.line.is_some()
                    || length > WHOLE_LINES * self.scale
                    || self.is_shown(&entry.piece)
                {
                    continue;
                }
                let line = entry.text(index).len();
                self.entries[at].whole = true;
                let whole = self.entries[at].text(index).len();
                let fits = whole <= self.left + line;
                self.entries[at].whole = fits;
                if fits {
                    self.left = self.left + line - whole;
                }
            }
        }
    }

    fn text(&self) -> String {
        let mut text = String::new();
        for script in &self.scripts {
            let path = script["path"].as_str().unwrap_or_default();
            text.push_str(&format!("{path}\n{}\n", script_read_text(script)));
            let users = script["usedBy"].as_array().into_iter().flatten();
            let users = users.filter_map(Value::as_str).collect::<Vec<_>>();
            if !users.is_empty() {
                text.push_str(&format!("used by: {}\n", users.join(" ")));
            }
        }
        for part in [
            Part::Code,
            Part::Reads,
            Part::Callers,
            Part::Ends,
            Part::Calls,
            Part::Others,
        ] {
            let of_part = self.entries.iter().filter(|entry| entry.part == part);
            let lines = of_part
                .map(|entry| entry.text(self.index))
                .collect::<String>();
            if !lines.is_empty() && !text.is_empty() {
                text.push_str(&format!("{}:\n", part.title()));
            }
            text.push_str(&lines);
        }
        for missing in &self.missing {
            text.push_str(&format!("{missing}\n"));
        }
        if self.left_out > 0 {
            text.push_str(&format!("{} more with --more\n", self.left_out));
        }
        text.truncate(text.trim_end().len());
        text
    }
}

/// The code a target of `rbx how` names and what surrounds it, as a value and
/// as text, for `tokens` of source.
pub(super) fn how(
    mapping: &ScriptMapping,
    targets: &[String],
    tokens: Option<usize>,
) -> anyhow::Result<(Value, String)> {
    let tokens = tokens.unwrap_or(TOKENS).max(1);
    let budget = tokens * 7 / 2;
    let mut reply = Reply {
        mapping,
        index: mapping.index()?,
        left: budget,
        scale: tokens.div_ceil(TOKENS),
        subjects: Vec::new(),
        scripts: Vec::new(),
        entries: Vec::new(),
        left_out: 0,
        missing: Vec::new(),
    };
    for target in targets {
        if let Err(error) = reply.add_target(target) {
            reply.missing.push(error.to_string());
        }
    }
    if reply.missing.len() == targets.len() {
        anyhow::bail!(reply.missing.join("\n"));
    }
    reply.left = reply.left.max(budget / 4);
    reply.add_trail();
    let index = reply.index;
    let mut value = json!({
        "entries": reply.entries.iter().map(|entry| entry.value(index)).collect::<Vec<_>>(),
    });
    if !reply.scripts.is_empty() {
        value["scripts"] = json!(reply.scripts);
    }
    if reply.left_out > 0 {
        value["leftOut"] = json!(reply.left_out);
    }
    if !reply.missing.is_empty() {
        value["missing"] = json!(reply.missing);
    }
    Ok((value, reply.text()))
}

/// The functions of other scripts that the functions just read call, each as
/// `SCRIPT:FUNCTION`, without the ones that were read too.
pub(super) fn called_elsewhere(
    index: &Index,
    read: &[(String, RangeInclusive<usize>)],
) -> Vec<String> {
    let read = read
        .iter()
        .filter_map(|(path, lines)| Some((index.script_at(path)?, lines)))
        .collect::<Vec<_>>();
    let mut names = Vec::new();
    for (script, lines) in &read {
        for used in index.uses(*script, lines, false) {
            let Use::Call(call) = used else { continue };
            let piece = Piece::function(index, call.script, call.function);
            let shown = |(script, lines): &(usize, &RangeInclusive<usize>)| {
                *script == call.script && lines.contains(piece.lines.start())
            };
            let name = piece.handle(index);
            let name = match name.contains(' ') {
                true => format!("\"{name}\""),
                false => name,
            };
            if call.script != *script && !read.iter().any(shown) && !names.contains(&name) {
                names.push(name);
            }
        }
    }
    names.truncate(NAMED_AFTER_READ);
    names
}
