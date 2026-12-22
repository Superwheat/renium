//! Names followed through a project's scripts: what a stretch of code uses,
//! who calls a function, and the other end of a remote or signal.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::sync::OnceLock;

use rayon::prelude::*;

use super::luau_outline::{LuauFunction, luau_functions};
use super::tools::read_script;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Name,
    Keyword,
    Text,
    Number,
    Mark,
}

struct Token {
    kind: Kind,
    line: usize,
    start: usize,
    end: usize,
}

/// A name's `local`, assignment, parameter or loop variable: the token of the
/// name and the first of its value, where it has one that can be read.
struct Definition {
    at: usize,
    value: Option<usize>,
    introduces: bool,
}

struct Read {
    tokens: Vec<Token>,
    lines: Vec<usize>,
    functions: Vec<LuauFunction>,
    definitions: HashMap<String, Vec<Definition>>,
}

pub(crate) struct Script {
    pub(crate) path: String,
    pub(crate) name: String,
    file: PathBuf,
    place: Vec<String>,
    code: OnceLock<String>,
    read: OnceLock<Read>,
}

/// `base.step:step(...)` as it stands in a script.
struct Chain<'a> {
    base: &'a str,
    at: usize,
    steps: Vec<Step<'a>>,
}

/// One step of a chain. A step that finds a child by its name
/// (`:WaitForChild("Shop")`) goes by that name; an index that is not text is
/// `[]`, a call of the base itself is empty.
struct Step<'a> {
    name: &'a str,
    at: usize,
    colon: bool,
    argument: Option<usize>,
}

#[derive(Clone)]
enum What {
    Module,
    Function(usize),
    Table { open: usize, path: String },
    Value,
}

/// What a name stands for and the token that defines it. `sure` is false
/// where only its name led there.
#[derive(Clone)]
struct Target {
    script: usize,
    at: usize,
    what: What,
    sure: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Place {
    pub(crate) script: usize,
    pub(crate) line: usize,
}

/// A function that code calls or, where `called` is false, hands on.
#[derive(Clone, Copy)]
pub(crate) struct Call {
    pub(crate) script: usize,
    pub(crate) function: usize,
    pub(crate) called: bool,
    pub(crate) sure: bool,
}

pub(crate) enum Use {
    Call(Call),
    /// A value and the name the code has for it.
    Value(Place, String),
    /// Where the other end of a remote, bindable, signal or networking
    /// module name is.
    Ends(Vec<Place>),
}

const FINDS_CHILD: [&str; 3] = ["WaitForChild", "FindFirstChild", "GetService"];

/// The methods at the other end of a remote, bindable or signal.
fn other_end(method: &str) -> &'static [&'static str] {
    match method {
        "FireServer" => &["OnServerEvent"],
        "FireClient" | "FireAllClients" => &["OnClientEvent"],
        "InvokeServer" => &["OnServerInvoke"],
        "InvokeClient" => &["OnClientInvoke"],
        "OnServerEvent" => &["FireServer"],
        "OnClientEvent" => &["FireClient", "FireAllClients"],
        "OnServerInvoke" => &["InvokeServer"],
        "OnClientInvoke" => &["InvokeClient"],
        "Fire" => &["Event", "Connect", "Once", "Wait"],
        "Event" | "Connect" | "Once" => &["Fire"],
        "Invoke" => &["OnInvoke"],
        "OnInvoke" => &["Invoke"],
        _ => &[],
    }
}

fn read_tokens(code: &str) -> Vec<Token> {
    use full_moon::tokenizer::{Lexer, LexerResult, StringLiteralQuoteType, TokenType};
    let tokens = match Lexer::new(code, full_moon::LuaVersion::luau()).collect() {
        LexerResult::Ok(tokens) | LexerResult::Recovered(tokens, _) => tokens,
        LexerResult::Fatal(_) => return Vec::new(),
    };
    let read = |token: &full_moon::tokenizer::Token| {
        let mut start = token.start_position().bytes();
        let mut end = token.end_position().bytes();
        let kind = match token.token_type() {
            TokenType::Identifier { .. } => Kind::Name,
            TokenType::Number { .. } => Kind::Number,
            TokenType::InterpolatedString { .. } => Kind::Text,
            TokenType::StringLiteral {
                literal,
                multi_line_depth,
                quote_type,
            } => {
                start += match quote_type {
                    StringLiteralQuoteType::Brackets => multi_line_depth + 2,
                    _ => 1,
                };
                end = start + literal.len();
                Kind::Text
            }
            TokenType::Symbol { .. } if code.as_bytes()[start].is_ascii_alphabetic() => {
                Kind::Keyword
            }
            TokenType::Symbol { .. } => Kind::Mark,
            _ => return None,
        };
        Some(Token {
            kind,
            line: token.start_position().line(),
            start,
            end,
        })
    };
    tokens.iter().filter_map(read).collect()
}

impl Script {
    pub(crate) fn new(file: PathBuf, path: String, name: String, place: Vec<String>) -> Self {
        Self {
            path,
            name,
            file,
            place,
            code: OnceLock::new(),
            read: OnceLock::new(),
        }
    }

    fn code(&self) -> &str {
        self.code
            .get_or_init(|| read_script(&self.file, "script-read").unwrap_or_default())
    }

    fn read(&self) -> &Read {
        self.read.get_or_init(|| {
            let code = self.code();
            let starts = std::iter::once(0).chain(code.match_indices('\n').map(|(at, _)| at + 1));
            let mut read = Read {
                tokens: read_tokens(code),
                lines: starts.collect(),
                functions: luau_functions(code).unwrap_or_default(),
                definitions: HashMap::new(),
            };
            read.definitions = definitions(code, &read.tokens);
            read
        })
    }

    pub(crate) fn functions(&self) -> &[LuauFunction] {
        &self.read().functions
    }

    /// Whether the script lies in ServerStorage, where nothing runs until
    /// something moves it.
    pub(crate) fn is_stored(&self) -> bool {
        self.place
            .first()
            .is_some_and(|service| service == "ServerStorage")
    }

    pub(crate) fn line_count(&self) -> usize {
        self.code().lines().count()
    }

    pub(crate) fn line(&self, line: usize) -> &str {
        let start = self.read().lines.get(line - 1).copied().unwrap_or(0);
        self.code()[start..].lines().next().unwrap_or_default()
    }

    pub(crate) fn source(&self, lines: &RangeInclusive<usize>) -> String {
        let (first, last) = (*lines.start(), *lines.end());
        self.code()
            .lines()
            .skip(first - 1)
            .take(last + 1 - first)
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn indent(&self, line: usize) -> usize {
        let text = self.line(line);
        text.len() - text.trim_start().len()
    }

    fn text(&self, at: usize) -> &str {
        let token = self.read().tokens.get(at);
        token.map_or("", |token| &self.code()[token.start..token.end])
    }

    fn is(&self, at: usize, kind: Kind) -> bool {
        self.read()
            .tokens
            .get(at)
            .is_some_and(|token| token.kind == kind)
    }

    fn is_mark(&self, at: usize, mark: &str) -> bool {
        self.is(at, Kind::Mark) && self.text(at) == mark
    }

    fn token_line(&self, at: usize) -> usize {
        self.read().tokens.get(at).map_or(1, |token| token.line)
    }

    /// The tokens that start on these lines.
    fn tokens_in(&self, lines: &RangeInclusive<usize>) -> std::ops::Range<usize> {
        let tokens = &self.read().tokens;
        tokens.partition_point(|token| token.line < *lines.start())
            ..tokens.partition_point(|token| token.line <= *lines.end())
    }

    /// The tokens that read `text`, as a name or as a string.
    fn places_of<'a>(&'a self, text: &'a str) -> impl Iterator<Item = usize> + 'a {
        let found = self.code().contains(text);
        let tokens = found.then(|| self.read().tokens.iter().enumerate());
        tokens
            .into_iter()
            .flatten()
            .filter(move |(_, token)| {
                matches!(token.kind, Kind::Name | Kind::Text)
                    && &self.code()[token.start..token.end] == text
            })
            .map(|(at, _)| at)
    }

    /// The innermost named function around a line.
    pub(crate) fn function_at(&self, line: usize) -> Option<usize> {
        self.functions()
            .iter()
            .rposition(|function| function.holds(line))
    }

    /// The token after the bracket that closes the one at `open`.
    fn after(&self, open: usize) -> usize {
        let mut depth = 0;
        for at in open..self.read().tokens.len() {
            if !self.is(at, Kind::Mark) {
                continue;
            }
            match self.text(at) {
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                return at + 1;
            }
        }
        self.read().tokens.len()
    }

    /// The bracket that opens the one `close` closes.
    fn before(&self, close: usize) -> usize {
        let mut depth = 0;
        for at in (0..=close).rev().filter(|at| self.is(*at, Kind::Mark)) {
            match self.text(at) {
                ")" | "]" | "}" => depth += 1,
                "(" | "[" | "{" => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                return at;
            }
        }
        0
    }

    fn chain(&self, at: usize) -> Chain<'_> {
        let mut steps = Vec::new();
        let mut next = at + 1;
        let opens = |next: usize| {
            self.token_line(next) == self.token_line(next - 1)
                && (self.is_mark(next, "(") || self.is_mark(next, "{") || self.is(next, Kind::Text))
        };
        let argument = |next: usize| next + usize::from(self.is_mark(next, "("));
        let after = |next: usize| match self.is(next, Kind::Text) {
            true => next + 1,
            false => self.after(next),
        };
        if opens(next) {
            steps.push(Step {
                name: "",
                at: next,
                colon: false,
                argument: Some(argument(next)),
            });
            next = after(next);
        }
        loop {
            let colon = self.is_mark(next, ":");
            if (colon || self.is_mark(next, ".")) && self.is(next + 1, Kind::Name) {
                let mut step = Step {
                    name: self.text(next + 1),
                    at: next + 1,
                    colon,
                    argument: None,
                };
                next += 2;
                if opens(next) {
                    let first = argument(next);
                    next = after(next);
                    if FINDS_CHILD.contains(&step.name) && self.is(first, Kind::Text) {
                        step.name = self.text(first);
                    } else {
                        step.argument = Some(first);
                    }
                }
                steps.push(step);
            } else if self.is_mark(next, "[") {
                let end = self.after(next);
                let text = end == next + 3 && self.is(next + 1, Kind::Text);
                steps.push(Step {
                    name: if text { self.text(next + 1) } else { "[]" },
                    at: next + 1,
                    colon: false,
                    argument: None,
                });
                next = end;
            } else {
                return Chain {
                    base: self.text(at),
                    at,
                    steps,
                };
            }
        }
    }

    /// The first token of the chain the token at `at` is a step of.
    fn chain_start(&self, mut at: usize) -> usize {
        while at >= 2 && (self.is_mark(at - 1, ".") || self.is_mark(at - 1, ":")) {
            at -= 2;
            while at > 0 && (self.is_mark(at, ")") || self.is_mark(at, "]")) {
                at = self.before(at).saturating_sub(1);
            }
        }
        at
    }

    /// The lines of the whole statement at the top of the script that holds
    /// `line`, and what it starts with.
    pub(crate) fn statement(&self, line: usize) -> (RangeInclusive<usize>, String) {
        let tokens = &self.read().tokens;
        let starts = |at: usize| {
            let line = tokens[at].line;
            (at == 0 || tokens[at - 1].line < line)
                && self.indent(line) == 0
                && !matches!(
                    self.text(at),
                    "end" | ")" | "}" | "]" | "else" | "elseif" | "until" | "then" | "do"
                )
        };
        let held = tokens.partition_point(|token| token.line <= line);
        let Some(first) = (0..held).rev().find(|at| starts(*at)) else {
            return (line..=line, String::new());
        };
        let next = (first + 1..tokens.len()).find(|at| starts(*at));
        let last = next.unwrap_or(tokens.len()) - 1;
        let named = first + usize::from(self.is(first, Kind::Keyword));
        let steps = self.chain(named).steps;
        let called = steps.iter().position(|step| step.argument.is_some());
        let end = match called.map_or(steps.last(), |called| steps.get(called)) {
            Some(step) => step.at,
            None => named,
        };
        let name = match self.is(named, Kind::Name) {
            true => self.code()[tokens[named].start..tokens[end].end].to_string(),
            false => String::new(),
        };
        let last = self.token_line(last).max(line);
        (self.token_line(first)..=last, name)
    }

    /// The lines of a definition: its own and those its brackets stay open
    /// for.
    pub(crate) fn definition_lines(&self, line: usize) -> RangeInclusive<usize> {
        let tokens = self.tokens_in(&(line..=line));
        let mut last = line;
        let mut at = tokens.start;
        while at < tokens.end {
            if self.is(at, Kind::Mark) && matches!(self.text(at), "(" | "[" | "{") {
                at = self.after(at);
                last = last.max(self.token_line(at - 1));
            } else {
                at += 1;
            }
        }
        line..=last
    }
}

/// Every name a script gives a value, in order: locals, assignments,
/// functions, parameters and loop variables.
fn definitions(code: &str, tokens: &[Token]) -> HashMap<String, Vec<Definition>> {
    let mut found: HashMap<String, Vec<Definition>> = HashMap::new();
    let text = |at: usize| {
        tokens
            .get(at)
            .map_or("", |token: &Token| &code[token.start..token.end])
    };
    let is_name = |at: usize| tokens.get(at).is_some_and(|token| token.kind == Kind::Name);
    let mut add = |at: usize, value: Option<usize>, introduces: bool| {
        found
            .entry(text(at).to_string())
            .or_default()
            .push(Definition {
                at,
                value,
                introduces,
            });
    };
    for at in 0..tokens.len() {
        let previous = if at > 0 { text(at - 1) } else { "" };
        match text(at) {
            "function" if is_name(at + 1) && !matches!(text(at + 2), "." | ":") => {
                add(at + 1, Some(at), true);
            }
            "for" => {
                let end = (at..tokens.len()).find(|next| matches!(text(*next), "in" | "="));
                (at + 1..end.unwrap_or(at))
                    .filter(|next| is_name(*next))
                    .for_each(|next| add(next, None, true));
            }
            "local" | "const" if is_name(at + 1) => {
                let mut names = vec![at + 1];
                let mut next = at + 2;
                let mut depth = 0;
                let mut line = tokens[at + 1].line;
                while let Some(token) = tokens.get(next) {
                    let new_line = token.line > line;
                    match text(next) {
                        "=" if depth == 0 => break,
                        "," if depth == 0 && is_name(next + 1) => names.push(next + 1),
                        "(" | "[" | "{" | "<" => depth += 1,
                        ")" | "]" | "}" | ">" => depth -= 1,
                        _ if depth == 0 && new_line && token.kind != Kind::Mark => break,
                        _ => {}
                    }
                    line = token.line;
                    next += 1;
                }
                let mut value = (text(next) == "=").then_some(next + 1);
                for name in names {
                    add(name, value, true);
                    let line = value.map(|value| tokens.get(value).map_or(0, |token| token.line));
                    let mut depth = 0;
                    value = value.and_then(|value| {
                        (value..tokens.len())
                            .take_while(|next| Some(tokens[*next].line) == line)
                            .find(|next| {
                                match text(*next) {
                                    "(" | "[" | "{" => depth += 1,
                                    ")" | "]" | "}" => depth -= 1,
                                    _ => {}
                                }
                                depth == 0 && text(*next) == ","
                            })
                            .map(|comma| comma + 1)
                    });
                }
            }
            "(" if previous == "function" || names_function(tokens, code, at) => {
                let mut depth = 0;
                for next in at..tokens.len() {
                    match text(next) {
                        "(" | "[" | "{" => depth += 1,
                        ")" | "]" | "}" => depth -= 1,
                        _ if depth == 1 && is_name(next) && matches!(text(next - 1), "(" | ",") => {
                            add(next, None, true);
                        }
                        _ => {}
                    }
                    if depth == 0 {
                        break;
                    }
                }
            }
            "=" if at > 0
                && is_name(at - 1)
                && !matches!(
                    if at > 1 { text(at - 2) } else { "" },
                    "." | ":" | "," | "{" | ";" | "local" | "const" | "type" | "for"
                ) =>
            {
                add(at - 1, Some(at + 1), false);
            }
            _ => {}
        }
    }
    found
}

/// Whether the parenthesis at `open` follows `function name.name:name`.
fn names_function(tokens: &[Token], code: &str, open: usize) -> bool {
    let mut name = open;
    while name >= 2 && tokens[name - 1].kind == Kind::Name {
        let before = &tokens[name - 2];
        match &code[before.start..before.end] {
            "function" => return true,
            "." | ":" => name -= 2,
            _ => return false,
        }
    }
    false
}

pub(crate) struct Index {
    pub(crate) scripts: Vec<Script>,
    named: HashMap<String, Vec<usize>>,
    placed: HashMap<Vec<String>, usize>,
    known: RefCell<HashMap<(usize, usize, String), Option<Target>>>,
}

impl Index {
    pub(crate) fn new(scripts: Vec<Script>) -> Self {
        let mut named: HashMap<String, Vec<usize>> = HashMap::new();
        let mut placed = HashMap::new();
        for (at, script) in scripts.iter().enumerate() {
            named.entry(script.name.clone()).or_default().push(at);
            placed.entry(script.place.clone()).or_insert(at);
        }
        Self {
            scripts,
            named,
            placed,
            known: RefCell::new(HashMap::new()),
        }
    }

    pub(crate) fn script_at(&self, path: &str) -> Option<usize> {
        self.scripts.iter().position(|script| script.path == path)
    }

    /// The scripts whose text is `wanted`, read and parsed side by side.
    fn reading(&self, wanted: impl Fn(&str) -> bool + Sync) -> Vec<usize> {
        let scripts = &self.scripts;
        let read = |at: &usize| {
            let wanted = wanted(scripts[*at].code());
            if wanted {
                scripts[*at].read();
            }
            wanted
        };
        (0..scripts.len()).into_par_iter().filter(read).collect()
    }

    fn holding(&self, text: &str) -> Vec<usize> {
        self.reading(|code| code.contains(text))
    }

    /// The scripts that require a script.
    pub(crate) fn users(&self, of: usize) -> Vec<usize> {
        let name = &self.scripts[of].name;
        let requires = |script: &usize| {
            let source = &self.scripts[*script];
            source.places_of("require").any(|at| {
                let loaded = source
                    .is_mark(at + 1, "(")
                    .then(|| self.required(*script, at + 2));
                loaded.flatten().is_some_and(|loaded| loaded.script == of)
            })
        };
        let mut users =
            self.reading(|code| code.contains(name.as_str()) && code.contains("require"));
        users.retain(requires);
        users
    }

    fn only_named(&self, name: &str) -> Option<usize> {
        match self.named.get(name)?.as_slice() {
            [script] => Some(*script),
            _ => None,
        }
    }

    /// The shortest name `sr` takes for a script: its own, or the end of its
    /// path where several scripts share that.
    pub(crate) fn short_name(&self, script: usize) -> &str {
        let script = &self.scripts[script];
        let namesakes = &self.named[&script.name];
        if namesakes.len() == 1 {
            return &script.name;
        }
        let ends = script.path.rmatch_indices('/').map(|(at, _)| at + 1);
        ends.map(|at| &script.path[at..])
            .find(|end| {
                let same = |other: &&usize| self.scripts[**other].path.ends_with(*end);
                namesakes.iter().filter(same).count() == 1
            })
            .unwrap_or(&script.path)
    }

    /// The functions called `name` across the project, by their printed name
    /// or its last segment.
    pub(crate) fn functions_named(&self, name: &str) -> Vec<(usize, usize)> {
        let last = name.rsplit(['.', ':']).next().unwrap_or(name);
        let defined = |code: &str| {
            let mut lines = code.lines();
            lines.any(|line| line.contains("function") && line.contains(last))
        };
        let mut found = Vec::new();
        for script in self.reading(defined) {
            let functions = self.scripts[script].functions().iter().enumerate();
            found.extend(
                functions
                    .filter(|(_, function)| function.is_named(name))
                    .map(|(function, _)| (script, function)),
            );
        }
        found
    }

    /// What a name in the code at token `at` was last given: nothing inside
    /// a function that does not hold `at`, nor deeper in a block than it.
    fn visible(&self, script: usize, name: &str, at: usize) -> Option<&Definition> {
        let script = &self.scripts[script];
        let read = script.read();
        let line = script.token_line(at);
        let indent = script.indent(line);
        let mut seen = read.definitions.get(name)?.iter().rev().filter(|found| {
            let own = script.token_line(found.at);
            let function = found
                .value
                .is_some_and(|value| script.text(value) == "function");
            let around = read
                .functions
                .iter()
                .rfind(|other| other.holds(own) && !(function && other.first_line == own));
            found.at < at
                && script.indent(own) <= indent
                && around.is_none_or(|around| around.holds(line))
        });
        let last = seen.next()?;
        if last.introduces {
            return Some(last);
        }
        // `count += 1` changes a value; the line that introduced it says what
        // it is, unless that gave it none.
        let introduced = seen.find(|found| found.introduces);
        introduced
            .filter(|found| match found.value {
                Some(value) => script.text(value) != "nil",
                None => script.text(found.at - 1) != "local",
            })
            .or(Some(last))
    }

    /// What `find` returns for the name `path` at a token, looked for once. A
    /// name that leads back to itself stands for nothing.
    fn once(
        &self,
        script: usize,
        token: usize,
        path: String,
        find: impl FnOnce() -> Option<Target>,
    ) -> Option<Target> {
        let key = (script, token, path);
        if let Some(known) = self.known.borrow().get(&key) {
            return known.clone();
        }
        self.known.borrow_mut().insert(key.clone(), None);
        let found = find();
        self.known.borrow_mut().insert(key, found.clone());
        found
    }

    /// What the expression from token `value` on stands for, given to the
    /// name `path` at token `at`.
    fn value(&self, script: usize, at: usize, value: usize, path: &str) -> Option<Target> {
        self.once(script, value, path.to_string(), || {
            self.find_value(script, at, value, path)
        })
    }

    fn find_value(&self, script: usize, at: usize, value: usize, path: &str) -> Option<Target> {
        let source = &self.scripts[script];
        let target = |what| Target {
            script,
            at,
            what,
            sure: true,
        };
        if source.is_mark(value, "{") {
            return Some(target(What::Table {
                open: value,
                path: path.to_string(),
            }));
        }
        if source.text(value) == "function" && source.is(value, Kind::Keyword) {
            let line = source.token_line(at);
            let name = path.rsplit('.').next().unwrap_or(path);
            let functions = source.functions();
            return functions
                .iter()
                .position(|function| {
                    function.first_line == line
                        && (function.is_named(name) || function.name == format!("[\"{name}\"]"))
                })
                .map(|function| target(What::Function(function)));
        }
        if !source.is(value, Kind::Name) {
            return None;
        }
        let mut chain = source.chain(value);
        chain.at = at;
        let wraps = match chain.base {
            "setmetatable" => chain.steps.first(),
            "table" => chain.steps.first().filter(|step| step.name == "freeze"),
            _ => None,
        };
        if let Some(argument) = wraps.and_then(|step| step.argument) {
            return self.value(script, at, argument, path);
        }
        // An object has the methods of the class that made it.
        chain
            .steps
            .pop_if(|made| made.name == "new" && made.argument.is_some());
        let loads = usize::from(chain.base == "require");
        let called = |step: &Step| step.argument.is_some();
        if chain.steps.iter().skip(loads).any(called) {
            return None;
        }
        let (target, used) = self.refer(script, &chain)?;
        (used == chain.steps.len()).then_some(target)
    }

    /// What a chain stands for and how many of its steps lead there; the
    /// first call ends it.
    fn refer(&self, script: usize, chain: &Chain) -> Option<(Target, usize)> {
        let source = &self.scripts[script];
        let first = chain.steps.first();
        let function = |function| {
            let function = Target {
                script,
                at: chain.at,
                what: What::Function(function),
                sure: true,
            };
            Some((function, 1))
        };
        let (mut target, mut used) = match chain.base {
            "shared" | "_G" => (self.shared(first?.name)?, 1),
            "require" => (self.required(script, first?.argument?)?, 1),
            "self" => {
                // A method of the class around it, or in a function outside
                // any class the only method of that name the script has.
                let around = source.function_at(source.token_line(chain.at))?;
                let class = source.functions()[around].name.split(['.', ':']).next();
                let name = first?.name;
                let methods = source.functions().iter().enumerate().filter(|(_, other)| {
                    other.last_segment() == name && other.name.len() > name.len()
                });
                let methods = methods.collect::<Vec<_>>();
                let own = methods
                    .iter()
                    .find(|(_, other)| other.name.split(['.', ':']).next() == class);
                let only = methods.first().filter(|_| methods.len() == 1);
                return function(own.or(only)?.0);
            }
            base => {
                if let Some(name) = first.map(|step| step.name)
                    && let Some(found) = source.functions().iter().position(|other| {
                        let rest = other.name.strip_prefix(base);
                        rest.is_some_and(|rest| rest.starts_with(['.', ':']) && rest[1..] == *name)
                    })
                {
                    return function(found);
                }
                let found = self.visible(script, base, chain.at)?;
                let value = found
                    .value
                    .and_then(|value| self.value(script, found.at, value, base));
                let unread = || {
                    found.value.map(|_| Target {
                        script,
                        at: found.at,
                        what: What::Value,
                        sure: true,
                    })
                };
                (value.or_else(unread)?, 0)
            }
        };
        let loads = usize::from(chain.base == "require");
        while let Some(step) = chain.steps.get(used)
            && (used == loads || chain.steps[used - 1].argument.is_none())
            && let Some(next) = self.member(&target, step.name)
        {
            target = next;
            used += 1;
        }
        Some((target, used))
    }

    /// What the field or method `name` of a table or module stands for.
    fn member(&self, of: &Target, name: &str) -> Option<Target> {
        let (token, path) = match &of.what {
            _ if matches!(name, "" | "[]") => return None,
            What::Module => (0, ""),
            What::Table { open, path } => (*open, path.as_str()),
            _ => return None,
        };
        let found = self.once(of.script, token, format!("{path}.{name}"), || {
            self.find_member(of, name)
        });
        found.map(|found| Target {
            sure: found.sure && of.sure,
            ..found
        })
    }

    fn find_member(&self, of: &Target, name: &str) -> Option<Target> {
        let source = &self.scripts[of.script];
        let found = |at, what| Target {
            script: of.script,
            at,
            what,
            sure: true,
        };
        let given = |at: usize, value: usize, path: &str| {
            self.value(of.script, at, value, path)
                .unwrap_or_else(|| found(at, What::Value))
        };
        match &of.what {
            What::Module => self
                .export(of.script)
                .and_then(|export| self.member(&export, name))
                .or_else(|| {
                    // A loader fills its table with the scripts it requires.
                    let loaded = self.only_named(name)?;
                    source.code().contains("require(").then_some(Target {
                        script: loaded,
                        at: 0,
                        what: What::Module,
                        sure: false,
                    })
                }),
            What::Table { open, path } => {
                let named = format!("{path}.{name}");
                let mut functions = source.functions().iter();
                if let Some(function) = functions.position(|function| {
                    !path.is_empty() && function.name.replace(':', ".") == named
                }) {
                    return Some(found(*open, What::Function(function)));
                }
                let end = source.after(*open);
                let mut at = open + 1;
                while at < end {
                    let keyed = usize::from(source.is_mark(at, "["));
                    let key = at + keyed;
                    let value = key + 2 + keyed;
                    if source.text(key) == name
                        && (source.is(key, Kind::Name) || keyed == 1 && source.is(key, Kind::Text))
                        && source.is_mark(value - 1, "=")
                    {
                        return Some(given(key, value, &named));
                    }
                    let opens = matches!(source.text(at), "(" | "[" | "{");
                    let skips = opens && source.is(at, Kind::Mark);
                    at = if skips { source.after(at) } else { at + 1 };
                }
                let assigned = source.places_of(name).find(|at| {
                    source.is_mark(at + 1, "=")
                        && *at >= 2
                        && source.is_mark(at - 1, ".")
                        && !path.is_empty()
                        && {
                            let start = source.chain_start(*at);
                            let tokens = &source.read().tokens;
                            source.code()[tokens[start].start..tokens[*at].end] == named
                        }
                })?;
                Some(given(assigned, assigned + 2, &named))
            }
            _ => None,
        }
    }

    /// What a module returns.
    fn export(&self, script: usize) -> Option<Target> {
        let source = &self.scripts[script];
        let mut tokens = (0..source.read().tokens.len()).rev();
        let returned = tokens.find(|at| {
            source.is(*at, Kind::Keyword)
                && source.text(*at) == "return"
                && source.indent(source.token_line(*at)) == 0
        })?;
        self.value(script, returned, returned + 1, "")
    }

    /// What the project assigns to `shared.NAME` or `_G.NAME`.
    fn shared(&self, name: &str) -> Option<Target> {
        let field = format!(".{name}");
        let assigns = |code: &str| {
            let mut fields = code.match_indices(&field);
            fields.any(|(at, _)| code[at + field.len()..].trim_start().starts_with('='))
        };
        let assigned = |script: usize| {
            let source = &self.scripts[script];
            source.places_of(name).find_map(|at| {
                let assigned = at >= 2
                    && source.is_mark(at - 1, ".")
                    && matches!(source.text(at - 2), "shared" | "_G")
                    && source.is_mark(at + 1, "=")
                    && source.text(at + 2) != "nil";
                assigned.then(|| {
                    let path = format!("{}.{name}", source.text(at - 2));
                    self.value(script, at, at + 2, &path).unwrap_or(Target {
                        script,
                        at,
                        what: What::Value,
                        sure: true,
                    })
                })
            })
        };
        self.once(usize::MAX, 0, name.to_string(), || {
            self.reading(assigns).into_iter().find_map(assigned)
        })
    }

    /// The script a `require` loads: by the instance path its argument
    /// spells, else by a name only one script has.
    fn required(&self, script: usize, argument: usize) -> Option<Target> {
        let source = &self.scripts[script];
        let (path, name) = if source.is(argument, Kind::Text) {
            let text = source.text(argument);
            let mut path = source.place.clone();
            for step in text.split('/') {
                match step {
                    "." | ".." => {
                        path.pop();
                    }
                    "@self" => {}
                    "@game" => path.clear(),
                    step => path.push(step.to_string()),
                }
            }
            (Some(path), text.rsplit('/').next())
        } else {
            let chain = source.chain(argument);
            let name = chain.steps.last().map_or(chain.base, |step| step.name);
            (self.place(script, &chain), Some(name))
        };
        let placed = path.and_then(|path| self.placed.get(&path).copied());
        Some(Target {
            script: placed.or_else(|| self.only_named(name?))?,
            at: 0,
            what: What::Module,
            sure: placed.is_some(),
        })
    }

    /// The instance path a chain spells.
    fn place(&self, script: usize, chain: &Chain) -> Option<Vec<String>> {
        let source = &self.scripts[script];
        let mut path = match chain.base {
            "game" => Vec::new(),
            "script" => source.place.clone(),
            "workspace" => vec!["Workspace".to_string()],
            base => {
                let found = self.visible(script, base, chain.at)?;
                let value = found.value.filter(|value| source.is(*value, Kind::Name))?;
                let mut chain = source.chain(value);
                chain.at = found.at;
                self.place(script, &chain)?
            }
        };
        for step in &chain.steps {
            match step.name {
                _ if step.argument.is_some() => return None,
                "[]" => return None,
                "Parent" => {
                    path.pop();
                }
                name => path.push(name.to_string()),
            }
        }
        Some(path)
    }

    /// The name of the remote or signal a chain's step is a method of.
    fn end_name(&self, script: usize, chain: &Chain, step: usize) -> Option<String> {
        if let Some(before) = step.checked_sub(1).map(|before| &chain.steps[before]) {
            let named = before.argument.is_none() && before.name != "[]";
            return named.then(|| before.name.to_string());
        }
        let source = &self.scripts[script];
        let value = self
            .visible(script, chain.base, chain.at)
            .and_then(|found| {
                let value = found.value.filter(|value| source.is(*value, Kind::Name))?;
                let chain = source.chain(value);
                let last = chain.steps.last()?;
                let named = last.argument.is_none() && last.name != "[]";
                named.then(|| last.name.to_string())
            });
        Some(value.unwrap_or_else(|| chain.base.to_string()))
    }

    /// Where the project uses the other end of a remote or signal.
    fn other_ends(&self, name: &str, method: &str) -> Vec<Place> {
        let wanted = other_end(method);
        let mut found = Vec::new();
        let either =
            |code: &str| code.contains(name) && wanted.iter().any(|end| code.contains(end));
        for script in self.reading(either) {
            let source = &self.scripts[script];
            for at in 1..source.read().tokens.len() {
                if !source.is(at, Kind::Name)
                    || !wanted.contains(&source.text(at))
                    || !(source.is_mark(at - 1, ".") || source.is_mark(at - 1, ":"))
                {
                    continue;
                }
                let start = source.chain_start(at);
                if !source.is(start, Kind::Name) {
                    continue;
                }
                let chain = source.chain(start);
                let step = chain.steps.iter().position(|step| step.at == at);
                if step
                    .and_then(|step| self.end_name(script, &chain, step))
                    .as_deref()
                    == Some(name)
                {
                    found.push(Place {
                        script,
                        line: source.token_line(at),
                    });
                }
            }
        }
        found
    }

    /// Where the project gives another function of the module `of` the same
    /// first text: `Network.On("Buy", ...)` for `Network.Fire("Buy", ...)`.
    fn same_text(&self, of: usize, function: usize, text: &str) -> Vec<Place> {
        let mut found = Vec::new();
        for script in self.holding(text) {
            let source = &self.scripts[script];
            for at in source.places_of(text).filter(|at| *at >= 4) {
                if !source.is(at, Kind::Text) || !source.is_mark(at - 1, "(") {
                    continue;
                }
                let start = source.chain_start(at - 2);
                if !source.is(start, Kind::Name) || start == at - 2 {
                    continue;
                }
                if let Some((target, _)) = self.refer(script, &source.chain(start))
                    && let What::Function(other) = target.what
                    && target.script == of
                    && other != function
                {
                    found.push(Place {
                        script,
                        line: source.token_line(at),
                    });
                }
            }
        }
        found
    }

    /// What the code on these lines uses from outside them, each once and in
    /// order. With `ends`, the whole project is searched for the other ends
    /// of its remotes and for methods of objects it does not say the class
    /// of.
    pub(crate) fn uses(
        &self,
        script: usize,
        lines: &RangeInclusive<usize>,
        ends: bool,
    ) -> Vec<Use> {
        let source = &self.scripts[script];
        let tokens = source.tokens_in(lines);
        let mut found: Vec<Use> = Vec::new();
        let mut asked: Vec<String> = Vec::new();
        let add_call = |found: &mut Vec<Use>, call: Call| {
            let known = found.iter().any(|other| {
                matches!(other, Use::Call(other)
                    if (other.script, other.function) == (call.script, call.function))
            });
            if !known {
                found.push(Use::Call(call));
            }
        };
        for at in tokens.clone() {
            let after_mark = at > 0 && (source.is_mark(at - 1, ".") || source.is_mark(at - 1, ":"));
            let key = source.is_mark(at + 1, "=")
                && at > 0
                && matches!(source.text(at - 1), "{" | "," | ";" | "local" | "const");
            if !source.is(at, Kind::Name) || after_mark || key {
                continue;
            }
            let chain = source.chain(at);
            if ends {
                for (step, method) in chain.steps.iter().enumerate() {
                    let bare = method.name == "Fire" && !method.colon;
                    if other_end(method.name).is_empty() || bare {
                        continue;
                    }
                    if let Some(name) = self.end_name(script, &chain, step)
                        && !asked.contains(&format!("{name} {}", method.name))
                    {
                        asked.push(format!("{name} {}", method.name));
                        let places = self.other_ends(&name, method.name);
                        if !places.is_empty() {
                            found.push(Use::Ends(places));
                        }
                    }
                }
            }
            let reached = self.refer(script, &chain);
            let unknown = match &reached {
                Some((target, used)) if matches!(target.what, What::Module) => *used..,
                Some(_) => chain.steps.len()..,
                None => 0..,
            };
            for step in chain.steps[unknown].iter().filter(|step| {
                ends && step.colon && step.argument.is_some() && other_end(step.name).is_empty()
            }) {
                if let [(script, function)] = self.functions_named(step.name)[..] {
                    let call = Call {
                        script,
                        function,
                        called: true,
                        sure: false,
                    };
                    add_call(&mut found, call);
                }
            }
            let Some((target, used)) = reached else {
                continue;
            };
            let own = target.script == script && tokens.contains(&target.at);
            match target.what {
                What::Function(function) => {
                    let first = self.scripts[target.script].functions()[function].first_line;
                    let step = match used {
                        0 => chain.steps.first().filter(|step| step.name.is_empty()),
                        used => chain.steps.get(used - 1),
                    };
                    let signals =
                        step.is_some_and(|step| step.colon && !other_end(step.name).is_empty());
                    if !signals && (target.script != script || !lines.contains(&first)) {
                        let call = Call {
                            script: target.script,
                            function,
                            called: step.is_some_and(|step| step.argument.is_some()),
                            sure: target.sure,
                        };
                        add_call(&mut found, call);
                    }
                    let argument = used
                        .checked_sub(1)
                        .and_then(|step| chain.steps[step].argument)
                        .filter(|argument| ends && source.is(*argument, Kind::Text));
                    if let Some(name) = argument.map(|argument| source.text(argument))
                        && target.script != script
                        && !asked.contains(&name.to_string())
                    {
                        asked.push(name.to_string());
                        let places = self.same_text(target.script, function, name);
                        if !places.is_empty() {
                            found.push(Use::Ends(places));
                        }
                    }
                }
                What::Table { .. } | What::Value if !own => {
                    let place = Place {
                        script: target.script,
                        line: self.scripts[target.script].token_line(target.at),
                    };
                    let known = found
                        .iter()
                        .any(|other| matches!(other, Use::Value(other, _) if *other == place));
                    if !known {
                        let steps = chain.steps[..used].iter().map(|step| step.name);
                        let name = std::iter::once(chain.base).chain(steps);
                        found.push(Use::Value(place, name.collect::<Vec<_>>().join(".")));
                    }
                }
                _ => {}
            }
        }
        found
    }

    /// Where the project uses a function, and whether that is sure. A place
    /// that only the name leads to comes last: a method of an object whose class
    /// the code does not say, or a function taken out of a table by an index.
    pub(crate) fn callers(&self, of: usize, function: usize) -> Vec<(Place, bool)> {
        let own = &self.scripts[of].functions()[function];
        let name = own.last_segment();
        let mut found: Vec<(Place, bool)> = Vec::new();
        let mut add = |script: usize, line: usize, sure: bool| {
            let place = Place { script, line };
            if !found.iter().any(|(known, _)| *known == place) {
                found.push((place, sure));
            }
        };
        let holding = self.holding(name);
        let shared_by = holding
            .iter()
            .flat_map(|script| self.scripts[*script].functions())
            .filter(|other| other.last_segment() == name)
            .count();
        for script in holding {
            let source = &self.scripts[script];
            for at in source.places_of(name) {
                let line = source.token_line(at);
                let named = at > 0 && source.text(at - 1) == "function"
                    || script == of && line == own.first_line
                    || source.is_mark(at + 1, "=");
                if named || !source.is(at, Kind::Name) {
                    continue;
                }
                let start = source.chain_start(at);
                let chain = source.chain(start);
                let step = chain.steps.iter().position(|step| step.at == at);
                let target = match source.is(start, Kind::Name) {
                    true => self.refer(script, &chain),
                    false => None,
                };
                match target {
                    Some((
                        Target {
                            script: target,
                            what: What::Function(target_function),
                            sure,
                            ..
                        },
                        used,
                    )) if step.is_none_or(|step| used == step + 1) => {
                        if (target, target_function) == (of, function) {
                            add(script, line, sure);
                        }
                    }
                    Some((
                        Target {
                            what: What::Module, ..
                        },
                        _,
                    )) if step.is_some_and(|step| !chain.steps[step].colon) => {}
                    _ if shared_by == 1 && step.is_some() => add(script, line, false),
                    _ => {}
                }
            }
        }
        for line in self.indexed(of, own) {
            add(of, line, false);
        }
        found.sort_by_key(|(_, sure)| !sure);
        found
    }

    /// The lines that take an entry out of the table a function is stored in,
    /// by an index that is no text.
    fn indexed(&self, script: usize, function: &LuauFunction) -> Vec<usize> {
        let source = &self.scripts[script];
        let tokens = source.tokens_in(&(function.first_line..=function.first_line));
        let start = tokens.start;
        let table = if source.is_mark(start + 1, "[") {
            source.text(start)
        } else if let Some((table, _)) = function.name.rsplit_once('.') {
            table.rsplit('.').next().unwrap_or(table)
        } else {
            let mut depth = 0;
            let open = (0..start).rev().find(|at| {
                if source.is(*at, Kind::Mark) {
                    match source.text(*at) {
                        "}" => depth += 1,
                        "{" if depth == 0 => return true,
                        "{" => depth -= 1,
                        _ => {}
                    }
                }
                false
            });
            match open.filter(|open| *open >= 2 && source.is_mark(open - 1, "=")) {
                Some(open) => source.text(open - 2),
                None => return Vec::new(),
            }
        };
        source
            .places_of(table)
            .filter(|at| source.is_mark(at + 1, "[") && !source.is(at + 2, Kind::Text))
            .filter(|at| !source.is_mark(source.after(at + 1), "="))
            .map(|at| source.token_line(at))
            .collect()
    }

    /// The lines of the project's scripts that hold a word, as a whole name
    /// or string where any does, with those of the name a script keeps it
    /// under (`local buy = Net:WaitForChild("Buy")`), else anywhere and in
    /// any case.
    pub(crate) fn mentions(&self, word: &str) -> Vec<Place> {
        let exact = self
            .holding(word)
            .into_iter()
            .flat_map(|script| {
                let source = &self.scripts[script];
                let holds = |found: &Definition| {
                    let value = found.value.filter(|value| source.is(*value, Kind::Name));
                    let chain = value.map(|value| source.chain(value));
                    let last = chain.as_ref().and_then(|chain| chain.steps.last());
                    last.is_some_and(|last| last.name == word)
                        && source.indent(source.token_line(found.at)) == 0
                };
                let definitions = source.read().definitions.iter();
                let kept_as = definitions
                    .filter(|(name, found)| *name != word && found.iter().any(holds))
                    .map(|(name, _)| name.as_str());
                let mut places = std::iter::once(word)
                    .chain(kept_as)
                    .flat_map(|name| source.places_of(name))
                    .collect::<Vec<_>>();
                places.sort_unstable();
                let lines = places.into_iter().map(|at| source.token_line(at));
                lines.map(move |line| Place { script, line })
            })
            .collect::<Vec<_>>();
        if !exact.is_empty() {
            return exact;
        }
        let word = word.to_ascii_lowercase();
        let scripts = &self.scripts;
        let lines = |script: usize| {
            let lines = scripts[script].code().lines().enumerate();
            lines
                .filter(|(_, line)| line.to_ascii_lowercase().contains(&word))
                .map(|(at, _)| Place {
                    script,
                    line: at + 1,
                })
                .collect::<Vec<_>>()
        };
        (0..scripts.len())
            .into_par_iter()
            .flat_map_iter(lines)
            .collect()
    }
}
