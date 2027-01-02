use rayon::prelude::*;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

use full_moon::ast;
use full_moon::ast::punctuated::Punctuated;
use full_moon::node::Node;
use full_moon::tokenizer::TokenReference;
use full_moon::visitors::Visitor;

use super::luau_statements::{Statement, statements};

/// What a listed part of a script is, in the order a name is looked up in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Part {
    Function,
    /// A function given to a call outside every function.
    Callback,
    /// A value held by a statement outside every function, a key of a table in
    /// one, or a type.
    Key,
    /// A value without a key in such a table.
    Item,
}

/// A part of a script: its name, lines, and as `depth` the number of listed
/// functions, or for a key of tables, around it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LuauPart {
    pub(crate) name: String,
    pub(crate) part: Part,
    pub(crate) parameters: Vec<String>,
    pub(crate) first_line: usize,
    pub(crate) last_line: usize,
    pub(crate) depth: usize,
}

impl LuauPart {
    /// Whether `wanted` is the printed name or the end of it from one of its
    /// keys on, in the same letter case or in `any_case`. A `.` stands for a
    /// `:` too, quotes may be left out, and a callback goes by the text of its
    /// call as well.
    pub(crate) fn is_named(&self, wanted: &str, any_case: bool) -> bool {
        let plain = |name: &str| {
            let name = name.replace(['"', '\''], "").replace(':', ".");
            let name = name.trim_end_matches([')', ']']);
            match any_case {
                true => name.to_lowercase(),
                false => name.to_owned(),
            }
        };
        let wanted = plain(wanted);
        let ends = |name: &str| {
            plain(name).strip_suffix(&wanted).is_some_and(|before| {
                before.is_empty()
                    || before.ends_with(['.', '[', '(', '=', ' '])
                    || wanted.starts_with('[')
            })
        };
        !wanted.is_empty()
            && (ends(&self.name)
                || self.part == Part::Function
                    && ends(&format!("{}({})", self.name, self.parameters.join(", "))))
    }

    /// The printed name from its last key on: `b` of `a.b` and `a:b`,
    /// `["b"]` of `a["b"]`.
    pub(crate) fn last_segment(&self) -> &str {
        let (mut start, mut open) = (0, 0usize);
        for (at, ch) in self.name.char_indices() {
            match ch {
                '[' | '(' => {
                    if open == 0 && ch == '[' {
                        start = at;
                    }
                    open += 1;
                }
                ']' | ')' => open = open.saturating_sub(1),
                '.' | ':' if open == 0 => start = at + 1,
                _ => {}
            }
        }
        &self.name[start..]
    }

    /// Whether the part's lines include `line`.
    pub(crate) fn holds(&self, line: usize) -> bool {
        (self.first_line..=self.last_line).contains(&line)
    }

    /// The number of lines from the part's first through its last.
    pub(crate) fn line_count(&self) -> usize {
        self.last_line - self.first_line + 1
    }
}

/// The name a statement, a table key or a call gives a function or a table,
/// and the first and last line of what gives it.
struct Named {
    name: String,
    part: Part,
    lines: (usize, usize),
}

struct Outline<'a> {
    source: &'a str,
    /// The named functions and tables not visited yet, by their first byte.
    named: HashMap<usize, Named>,
    /// The names of the tables around the visited node, each with the number
    /// of its values without a key so far.
    tables: Vec<(String, usize)>,
    /// The number of functions and types around the visited node.
    around: usize,
    found: Vec<(usize, usize, LuauPart)>,
}

fn text(token: &TokenReference) -> String {
    token.token().to_string()
}

fn line(token: &TokenReference) -> usize {
    token.token().start_position().line()
}

fn start(token: &TokenReference) -> usize {
    token.token().start_position().bytes()
}

fn last_line(node: &impl Node) -> usize {
    let lines = node
        .tokens()
        .map(|token| token.token().end_position().line());
    lines.max().unwrap_or(0)
}

/// An expression without the parentheses and type assertions around it.
fn bare(mut value: &ast::Expression) -> &ast::Expression {
    while let ast::Expression::Parentheses { expression, .. }
    | ast::Expression::TypeAssertion { expression, .. } = value
    {
        value = expression;
    }
    value
}

fn call_arguments(suffix: &ast::Suffix) -> Option<&ast::FunctionArgs> {
    match suffix {
        ast::Suffix::Call(ast::Call::AnonymousCall(arguments)) => Some(arguments),
        ast::Suffix::Call(ast::Call::MethodCall(call)) => Some(call.args()),
        _ => None,
    }
}

/// The first key of a table that holds a text, which tells the table from its
/// neighbors: `Name="Sword"`.
fn first_text_key(value: &ast::Expression) -> Option<String> {
    let ast::Expression::TableConstructor(table) = bare(value) else {
        return None;
    };
    table.fields().iter().find_map(|field| match field {
        ast::Field::NameKey {
            key,
            value: ast::Expression::String(value),
            ..
        } => Some(format!("{}={}", text(key), text(value))),
        _ => None,
    })
}

/// The opening braces of the tables given to a call.
fn table_arguments(arguments: &ast::FunctionArgs) -> Vec<&TokenReference> {
    let tables = match arguments {
        ast::FunctionArgs::TableConstructor(table) => vec![table],
        ast::FunctionArgs::Parentheses { arguments, .. } => arguments
            .iter()
            .filter_map(|argument| match bare(argument) {
                ast::Expression::TableConstructor(table) => Some(table),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    let braces = tables.into_iter().map(|table| table.braces().tokens().0);
    braces.collect()
}

impl Outline<'_> {
    /// A node as it is written in the source, from its first token through
    /// its last, each run of whitespace as one space.
    fn written(&self, node: &impl Node) -> String {
        let (start, end) = node.tokens().fold((usize::MAX, 0), |(start, end), token| {
            (
                start.min(token.token().start_position().bytes()),
                end.max(token.token().end_position().bytes()),
            )
        });
        self.source
            .get(start..end)
            .unwrap_or_default()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Lists one function: its first line is where its statement starts, and
    /// the bytes from its `function` keyword through its `end` nest it among
    /// the others.
    fn add(&mut self, named: Named, function_token: &TokenReference, body: &ast::FunctionBody) {
        let parameters = body
            .parameters()
            .iter()
            .filter_map(|parameter| match parameter {
                ast::Parameter::Name(name) => Some(text(name)),
                ast::Parameter::Ellipsis(_) => Some("...".to_string()),
                _ => None,
            })
            .collect();
        let end = body.end_token().token().end_position();
        self.found.push((
            start(function_token),
            end.bytes(),
            LuauPart {
                name: named.name,
                part: named.part,
                parameters,
                first_line: named.lines.0,
                last_line: named.lines.1.max(end.line()),
                depth: 0,
            },
        ));
    }

    fn add_declared(
        &mut self,
        name: String,
        first: &TokenReference,
        function_token: &TokenReference,
        body: &ast::FunctionBody,
    ) {
        let named = Named {
            name,
            part: Part::Function,
            lines: (line(first), 0),
        };
        self.add(named, function_token, body);
    }

    /// Lists a table or a key outside every function, from its first byte.
    fn add_key(&mut self, first_byte: usize, named: Named) {
        if self.around == 0 {
            self.found.push((
                first_byte,
                first_byte,
                LuauPart {
                    name: named.name,
                    part: named.part,
                    parameters: Vec::new(),
                    first_line: named.lines.0,
                    last_line: named.lines.1,
                    depth: self.tables.len(),
                },
            ));
        }
    }

    /// Names what a statement or a table key holds. The visit of a function
    /// lists it under that name, and the keys of a table, also of one given
    /// to a call, continue the name.
    fn name_value(&mut self, value: &ast::Expression, part: Part, name: String, first_line: usize) {
        let lines = (first_line, last_line(value));
        let mut name_at = |token: &TokenReference, name: &str, part: Part| {
            let name = name.to_owned();
            self.named.insert(start(token), Named { name, part, lines });
        };
        let mut holds_table = false;
        let path = if name == "return" { "" } else { &name };
        match bare(value) {
            ast::Expression::Function(function) => {
                return name_at(function.function_token(), &name, Part::Function);
            }
            ast::Expression::TableConstructor(table) => {
                name_at(table.braces().tokens().0, path, part);
                holds_table = true;
            }
            ast::Expression::FunctionCall(call) => {
                for brace in call
                    .suffixes()
                    .filter_map(call_arguments)
                    .flat_map(table_arguments)
                {
                    name_at(brace, path, part);
                    holds_table = true;
                }
            }
            _ => {}
        }
        if holds_table || name != "return" {
            let first_byte = value.start_position().map_or(0, |at| at.bytes());
            self.add_key(first_byte, Named { name, part, lines });
        }
    }

    /// Names the values of a statement after the target at the same position.
    /// The first starts on the statement's first line, a later one on its own.
    fn name_values(
        &mut self,
        names: impl Iterator<Item = String>,
        values: &Punctuated<ast::Expression>,
        first_line: usize,
    ) {
        for (index, (name, value)) in names.zip(values.iter()).enumerate() {
            let own_line = value.start_position().map_or(first_line, |at| at.line());
            let first_line = if index == 0 { first_line } else { own_line };
            self.name_value(value, Part::Key, name, first_line);
        }
    }

    /// The argument that tells one call of a function from the others: its
    /// first text, else a name that comes first.
    fn telling_argument(&self, arguments: &ast::FunctionArgs) -> Option<String> {
        let arguments = match arguments {
            ast::FunctionArgs::String(text) => return Some(self.written(text)),
            ast::FunctionArgs::Parentheses { arguments, .. } => arguments,
            _ => return None,
        };
        let is_text = |argument: &&ast::Expression| {
            matches!(
                argument,
                ast::Expression::String(_) | ast::Expression::InterpolatedString(_)
            )
        };
        let first = arguments.iter().next();
        let name = first.filter(|first| matches!(first, ast::Expression::Var(_)));
        let telling = arguments.iter().find(is_text).or(name)?;
        Some(self.written(telling))
    }

    /// Names the functions and the tables without a name that one call takes
    /// after the call. The last function runs to the end of the call.
    fn name_arguments(
        &mut self,
        call: &str,
        arguments: &ast::FunctionArgs,
        first_line: usize,
    ) -> bool {
        let last = last_line(arguments);
        for brace in table_arguments(arguments) {
            let named = || Named {
                name: call.to_owned(),
                part: Part::Key,
                lines: (first_line, last),
            };
            if let Entry::Vacant(unnamed) = self.named.entry(start(brace)) {
                unnamed.insert(named());
                self.add_key(start(brace), named());
            }
        }
        let ast::FunctionArgs::Parentheses { arguments, .. } = arguments else {
            return false;
        };
        let callbacks = arguments
            .iter()
            .filter_map(|argument| match bare(argument) {
                ast::Expression::Function(function) => Some(function.function_token()),
                _ => None,
            });
        let callbacks = callbacks.collect::<Vec<_>>();
        for (index, token) in callbacks.iter().enumerate() {
            let first = if index == 0 { first_line } else { line(token) };
            let is_last = index + 1 == callbacks.len();
            let named = Named {
                name: call.to_owned(),
                part: Part::Callback,
                lines: (first, if is_last { last } else { 0 }),
            };
            self.named.insert(start(token), named);
        }
        !callbacks.is_empty()
    }
}

impl Visitor for Outline<'_> {
    fn visit_function_declaration(&mut self, node: &ast::FunctionDeclaration) {
        let mut name = node
            .name()
            .names()
            .iter()
            .map(text)
            .collect::<Vec<_>>()
            .join(".");
        if let Some(method) = node.name().method_name() {
            name.push(':');
            name.push_str(&text(method));
        }
        let first = node
            .attributes()
            .next()
            .map_or(node.function_token(), |attribute| attribute.at_sign());
        self.add_declared(name, first, node.function_token(), node.body());
    }

    fn visit_local_function(&mut self, node: &ast::LocalFunction) {
        let first = node
            .attributes()
            .next()
            .map_or(node.local_token(), |attribute| attribute.at_sign());
        self.add_declared(text(node.name()), first, node.function_token(), node.body());
    }

    fn visit_const_function(&mut self, node: &ast::luau::ConstFunction) {
        let first = node
            .attributes()
            .next()
            .map_or(node.const_token(), |attribute| attribute.at_sign());
        self.add_declared(text(node.name()), first, node.function_token(), node.body());
    }

    fn visit_local_assignment(&mut self, node: &ast::LocalAssignment) {
        self.name_values(
            node.names().iter().map(text),
            node.expressions(),
            line(node.local_token()),
        );
    }

    fn visit_const_assignment(&mut self, node: &ast::luau::ConstAssignment) {
        self.name_values(
            node.names().iter().map(text),
            node.expressions(),
            line(node.const_token()),
        );
    }

    fn visit_assignment(&mut self, node: &ast::Assignment) {
        let Some(start) = node.start_position() else {
            return;
        };
        let names = node
            .variables()
            .iter()
            .map(|variable| self.written(variable))
            .collect::<Vec<_>>();
        self.name_values(names.into_iter(), node.expressions(), start.line());
    }

    fn visit_return(&mut self, node: &ast::Return) {
        if self.around == 0 {
            let names = std::iter::repeat_with(|| text(node.token()));
            self.name_values(names, node.returns(), line(node.token()));
        }
    }

    fn visit_table_constructor(&mut self, node: &ast::TableConstructor) {
        let named = self.named.remove(&start(node.braces().tokens().0));
        let path = named.map(|named| named.name).unwrap_or_default();
        self.tables.push((path, 0));
    }

    fn visit_table_constructor_end(&mut self, _: &ast::TableConstructor) {
        self.tables.pop();
    }

    fn visit_field(&mut self, node: &ast::Field) {
        let Some((path, items)) = self.tables.last_mut() else {
            return;
        };
        *items += usize::from(matches!(node, ast::Field::NoKey(_)));
        let (path, item) = (path.clone(), *items);
        let (value, part, name, first_line) = match node {
            ast::Field::NameKey { key, value, .. } => {
                let dot = if path.is_empty() { "" } else { "." };
                let name = format!("{path}{dot}{}", text(key));
                (value, Part::Key, name, line(key))
            }
            ast::Field::ExpressionKey {
                brackets,
                key,
                value,
                ..
            } => {
                let name = format!("{path}[{}]", self.written(key));
                (value, Part::Key, name, line(brackets.tokens().0))
            }
            ast::Field::NoKey(value) => {
                let first_line = value.start_position().map_or(0, |at| at.line());
                let item = first_text_key(value).unwrap_or_else(|| item.to_string());
                (value, Part::Item, format!("{path}[{item}]"), first_line)
            }
            _ => return,
        };
        self.name_value(value, part, name, first_line);
    }

    fn visit_type_declaration(&mut self, node: &ast::luau::TypeDeclaration) {
        let first = node.type_token();
        let named = Named {
            name: format!("type {}", text(node.type_name())),
            part: Part::Key,
            lines: (line(first), last_line(node)),
        };
        self.add_key(start(first), named);
        self.around += 1;
    }

    fn visit_type_declaration_end(&mut self, _: &ast::luau::TypeDeclaration) {
        self.around -= 1;
    }

    fn visit_function_call(&mut self, node: &ast::FunctionCall) {
        if self.around > 0 {
            return;
        }
        let mut name = match node.prefix() {
            ast::Prefix::Name(name) => text(name),
            _ => "(\u{2026})".to_owned(),
        };
        let mut first_line = node.start_position().map_or(0, |at| at.line());
        let mut follows_callback = false;
        let mut called = false;
        for suffix in node.suffixes() {
            if follows_callback {
                first_line = suffix.start_position().map_or(first_line, |at| at.line());
            }
            let Some(arguments) = call_arguments(suffix) else {
                name.push_str(&self.written(suffix));
                continue;
            };
            let mut call = name.clone();
            if let ast::Suffix::Call(ast::Call::MethodCall(method)) = suffix {
                call.push(':');
                call.push_str(&text(method.name()));
            }
            let telling = self.telling_argument(arguments);
            if let Some(argument) = &telling {
                call.push_str(&format!("({argument})"));
            }
            follows_callback = self.name_arguments(&call, arguments, first_line);
            // `Tween.new(part):Play():Wait()`: a later call in the chain is
            // named without those between it and the first.
            if !called {
                name = call + if telling.is_none() { "()" } else { "" };
                called = true;
            }
        }
    }

    fn visit_function_body(&mut self, _: &ast::FunctionBody) {
        self.around += 1;
    }

    fn visit_function_body_end(&mut self, _: &ast::FunctionBody) {
        self.around -= 1;
    }

    fn visit_anonymous_function(&mut self, node: &ast::AnonymousFunction) {
        let named = self.named.remove(&start(node.function_token()));
        if let Some(named) = named {
            self.add(named, node.function_token(), node.body());
        }
    }
}

/// A compile error as `line N: message`; a syntax error's own text starts at
/// `N:`.
fn compiler_error(error: mlua::Error) -> String {
    match error {
        mlua::Error::SyntaxError { message, .. } => format!("line {message}"),
        other => other.to_string(),
    }
}

/// Parses a script and lists its parts in source order, a function with the
/// number of listed functions around it as its depth.
fn parse_parts(source: &str) -> Result<Vec<LuauPart>, String> {
    let parsed = crate::studio::automation::parse_compiled_luau(source);
    if let Some(error) = parsed.errors().first() {
        return Err(format!(
            "line {}: {}",
            error.range().0.line(),
            error.error_message()
        ));
    }
    let mut outline = Outline {
        source,
        named: HashMap::new(),
        tables: Vec::new(),
        around: 0,
        found: Vec::new(),
    };
    outline.visit_ast(parsed.ast());
    outline.found.sort_by_key(|(start, _, _)| *start);
    let mut open: Vec<usize> = Vec::new();
    Ok(outline
        .found
        .into_iter()
        .map(|(start, end, mut part)| {
            if part.part <= Part::Callback {
                while open.last().is_some_and(|outer| *outer < start) {
                    open.pop();
                }
                part.depth = open.len();
                open.push(end);
            }
            part
        })
        .collect())
}

/// The parts of a Luau script in source order: every `function` declaration
/// (`function a.b.c()`, `function a:b()`, `local function f()`), every
/// anonymous function assigned to a name or a table key (`local f =
/// function()`, `t.f = function()`, `t = { f = function() }` as `t.f`), and
/// outside every function the callbacks given to calls, named by the call and
/// its first text (`Remote.On("Buy")`), the values and tables with their keys,
/// and the types. Lines are 1-based. A script that does not parse gives the first
/// error as `line N: message`. The compiler reads the script first: its
/// recursion limit turns excessive nesting away before the recursive parser,
/// which runs on its own deep stack, meets it.
pub(crate) fn luau_parts(source: &str) -> Result<Vec<LuauPart>, String> {
    compiles(source)?;
    crate::studio::automation::on_luau_parser_stack(|| parse_parts(source))
        .map_err(|error| error.to_string())?
}

fn compiles(source: &str) -> Result<(), String> {
    let compiler = mlua::chunk::Compiler::new()
        .set_optimization_level(0)
        .set_debug_level(0);
    compiler.compile(source).map(drop).map_err(compiler_error)
}

/// The functions and callbacks among the parts of a script.
pub(crate) fn luau_functions(source: &str) -> Result<Vec<LuauPart>, String> {
    let mut parts = luau_parts(source)?;
    parts.retain(|part| part.part <= Part::Callback);
    Ok(parts)
}

/// Of the functions `luau_functions` lists, those in the statements around
/// `lines`, and after them those elsewhere whose last name one of them has
/// too. Only these statements are parsed.
pub(crate) fn luau_functions_around(
    source: &str,
    lines: &[usize],
) -> Result<Vec<LuauPart>, String> {
    let Some(statements) = statements(source) else {
        return luau_functions(source);
    };
    let holds = |statement: &Statement| {
        let first = lines.partition_point(|line| *line < statement.first_line);
        lines
            .get(first)
            .is_some_and(|line| *line <= statement.last_line)
    };
    let (around, elsewhere) = statements
        .iter()
        .filter(|statement| statement.function)
        .partition::<Vec<_>, _>(|statement| holds(statement));
    let Ok(mut functions) = functions_in(source, &around) else {
        return luau_functions(source);
    };
    let named = functions.iter().filter(|part| part.part == Part::Function);
    let names = named.map(LuauPart::last_segment).collect::<HashSet<_>>();
    let alike = elsewhere.into_iter().filter(|statement| {
        let text = &source[statement.from..statement.to];
        names.iter().any(|name| can_name(text, name))
    });
    let alike = functions_in(source, &alike.collect::<Vec<_>>());
    let Ok(alike) = alike else {
        return luau_functions(source);
    };
    functions.extend(alike);
    Ok(functions)
}

/// How many bytes of a script one thread parses.
const CODE_AT_ONCE: usize = 16 * 1024;

/// The functions of these statements of a script, with their lines in it.
fn functions_in(source: &str, statements: &[&Statement]) -> Result<Vec<LuauPart>, String> {
    let text = |statement: &Statement| &source[statement.from..statement.to];
    let parse = |statement: &&Statement| {
        let mut parts = parse_parts(text(statement))?;
        parts.retain(|part| part.part <= Part::Callback);
        for part in &mut parts {
            part.first_line += statement.first_line - 1;
            part.last_line += statement.first_line - 1;
        }
        Ok(parts)
    };
    let parse_some = |some: &[&Statement]| {
        for statement in some {
            compiles(text(statement))?;
        }
        let parsed = crate::studio::automation::on_luau_parser_stack(|| {
            let parts = some.iter().map(parse);
            parts.collect::<Result<Vec<_>, String>>()
        });
        Ok(parsed.map_err(|error| error.to_string())??.concat())
    };
    let near =
        |one: &&Statement, next: &&Statement| one.from / CODE_AT_ONCE == next.from / CODE_AT_ONCE;
    let parsed = statements
        .chunk_by(near)
        .collect::<Vec<_>>()
        .into_par_iter()
        .map(parse_some)
        .collect::<Result<Vec<_>, String>>()?;
    Ok(parsed.concat())
}

/// Whether code can give a function a name that ends in `segment`, as
/// `LuauPart::last_segment` gives it. An index that is no text can be written
/// in many ways, and code with a function always passes for it.
fn can_name(code: &str, segment: &str) -> bool {
    let quotes = ['"', '\''];
    let word = match segment.strip_prefix('[') {
        Some(index) => {
            let index = index.trim_end_matches(']');
            let text = index
                .strip_prefix(quotes)
                .and_then(|text| text.strip_suffix(quotes));
            match text {
                Some(text) => text,
                None => return true,
            }
        }
        None => segment,
    };
    let part = |ch: char| ch.is_alphanumeric() || ch == '_';
    code.match_indices(word).any(|(at, _)| {
        let (before, after) = (&code[..at], &code[at + word.len()..]);
        if before.ends_with(part) || after.starts_with(part) {
            return false;
        }
        let after = after.trim_start_matches(['"', '\'', ']']).trim_start();
        let declared = || {
            let start = before.trim_end_matches(|ch| part(ch) || ch == '.' || ch == ':');
            start.trim_end().ends_with("function")
        };
        after.starts_with(['=', ':', ',']) && !after.starts_with("==")
            || after.starts_with(['(', '<']) && declared()
    })
}

#[cfg(test)]
mod tests {
    use super::{LuauPart, Part, luau_functions, luau_functions_around, luau_parts};

    fn outline(source: &str) -> Vec<String> {
        luau_functions(source)
            .unwrap()
            .into_iter()
            .map(|function| {
                format!(
                    "{}{}-{} {}({})",
                    " ".repeat(function.depth),
                    function.first_line,
                    function.last_line,
                    function.name,
                    function.parameters.join(", ")
                )
            })
            .collect()
    }

    #[test]
    fn a_script_that_does_not_compile_has_no_functions_around_a_line() {
        let source = "local function buy() end
local function sell() continue end
";
        assert!(luau_functions(source).is_err());
        assert!(luau_functions_around(source, &[2]).is_err());
        let one = luau_functions_around(
            "local function buy() end
",
            &[1],
        )
        .unwrap();
        assert_eq!(one[0].name, "buy");
    }

    #[test]
    fn every_way_to_name_a_function_is_listed_with_its_lines() {
        let source = "\
local Shop = {}
function Shop.Items.buy(player: Player, id: string): boolean
\treturn true
end
function Shop:Refund(player, ...)
end
local function round(value: number)
\treturn math.floor(value + 0.5)
end
local clamp = function(value, low, high)
\treturn math.clamp(value, low, high)
end
Shop.Sell = function(player)
end
Shop.handlers[\"open\"] = function() end
local wrapped = (
\tfunction(value)
\t\treturn value
\tend
)
local asserted = function()
\treturn \"\"
end :: (
\t() -> string
)
const function total(list)
end
const pick = function(list) end
return Shop
";
        assert_eq!(
            outline(source),
            [
                "2-4 Shop.Items.buy(player, id)",
                "5-6 Shop:Refund(player, ...)",
                "7-9 round(value)",
                "10-12 clamp(value, low, high)",
                "13-14 Shop.Sell(player)",
                "15-15 Shop.handlers[\"open\"]()",
                "16-20 wrapped(value)",
                "21-25 asserted()",
                "26-27 total(list)",
                "28-28 pick(list)",
            ]
        );
    }

    #[test]
    fn nested_functions_and_top_level_callbacks_are_listed_and_inner_callbacks_are_not() {
        let source = "\
local function outer(player)
\tlocal function inner()
\t\tlocal deepest = function() end
\tend
\ttask.spawn(function()
\t\tlocal function spawned() end
\tend)
end
local Handlers = {
\tOpen = function(player)
\tend,
\t[\"Close\"] = function() end,
\tKeys = { [Enum.KeyCode.E] = function() end },
\t{ Order = 1, Name = \"Buy\", Run = function() end },
}
Players.PlayerAdded:Connect(function(player)
\tlocal function greet() end
end)
Remotes.On(
\t\"Shop:Buy\",
\tfunction(player)
\tend
)
Remotes.On(Names.Sell, function(player)
end)
Promise.new(function(resolve)
end):andThen(print):catch(function(problem)
end)
xpcall(function()
end, function(problem)
end)
return function(props) end
";
        assert_eq!(
            outline(source),
            [
                "1-8 outer(player)",
                " 2-4 inner()",
                "  3-3 deepest()",
                " 6-6 spawned()",
                "10-11 Handlers.Open(player)",
                "12-12 Handlers[\"Close\"]()",
                "13-13 Handlers.Keys[Enum.KeyCode.E]()",
                "14-14 Handlers[Name=\"Buy\"].Run()",
                "16-18 Players.PlayerAdded:Connect(player)",
                " 17-17 greet()",
                "19-23 Remotes.On(\"Shop:Buy\")(player)",
                "24-25 Remotes.On(Names.Sell)(player)",
                "26-27 Promise.new(resolve)",
                "27-28 Promise.new():catch(problem)",
                "29-30 xpcall()",
                "30-31 xpcall(problem)",
                "32-32 return(props)",
            ]
        );
        let parts = luau_parts(source).unwrap();
        for (wanted, name) in [
            ("Open", "Handlers.Open"),
            ("Handlers:Open", "Handlers.Open"),
            ("Handlers.Open(player)", "Handlers.Open"),
            ("Close", "Handlers[\"Close\"]"),
            ("[Close]", "Handlers[\"Close\"]"),
            ("Buy", "Handlers[Name=\"Buy\"]"),
            ("On(\"Shop:Buy\")", "Remotes.On(\"Shop:Buy\")"),
            ("Shop:Buy", "Remotes.On(\"Shop:Buy\")"),
            ("Connect", "Players.PlayerAdded:Connect"),
        ] {
            let named = parts.iter().filter(|part| part.is_named(wanted, false));
            assert!(named.clone().any(|part| part.name == name), "{wanted}");
        }
        assert!(!parts.iter().any(|part| part.is_named("pen", true)));
        assert!(
            parts
                .iter()
                .any(|part| part.is_named("handlers.open", true))
        );
        assert!(
            !parts
                .iter()
                .any(|part| part.is_named("handlers.open", false))
        );
        assert_eq!(parts[5].last_segment(), "Open");
        assert_eq!(parts[6].last_segment(), "[\"Close\"]");
    }

    #[test]
    fn the_values_outside_the_functions_are_listed_with_their_keys() {
        let source = "\
type Item = typeof(setmetatable({ Name = \"\" }, {}))
local Speed = 16
local Shop = table.freeze({
\tCash = 5,
\tItems = { { Name = \"Sword\" }, 2 } :: { any },
\tBuy = function() end,
})
local function build()
\tlocal inner = { Cash = 1 }
end
return {
\tShop = Shop,
}
";
        let parts = luau_parts(source).unwrap().into_iter();
        let keys = parts.filter(|part| part.part >= Part::Key).map(|part| {
            let depth = " ".repeat(part.depth);
            format!(
                "{depth}{}-{} {}",
                part.first_line, part.last_line, part.name
            )
        });
        assert_eq!(
            keys.collect::<Vec<_>>(),
            [
                "1-1 type Item",
                "2-2 Speed",
                "3-7 Shop",
                " 4-4 Shop.Cash",
                " 5-5 Shop.Items",
                "  5-5 Shop.Items[Name=\"Sword\"]",
                "   5-5 Shop.Items[Name=\"Sword\"].Name",
                "  5-5 Shop.Items[2]",
                "11-13 return",
                " 12-12 Shop",
            ]
        );
    }

    /// Every line of a script gets the functions around it from the statements
    /// alone as from the whole script, and as many others that share a name.
    fn assert_same_around(source: &str) {
        let whole = luau_functions(source).unwrap();
        for line in 1..=source.lines().count() {
            let part = luau_functions_around(source, &[line]).unwrap();
            let around = |functions: &[LuauPart]| {
                let around = functions.iter().filter(|function| function.holds(line));
                let around = around.map(|function| {
                    let alike = |other: &&LuauPart| {
                        other.part == Part::Function
                            && other.last_segment() == function.last_segment()
                    };
                    let alike = match function.part {
                        Part::Function => functions.iter().filter(alike).count(),
                        _ => 0,
                    };
                    (function.clone(), alike)
                });
                around.collect::<Vec<_>>()
            };
            assert_eq!(around(&part), around(&whole), "line {line}");
        }
    }

    #[test]
    fn the_functions_around_a_line_come_from_its_statement_alone() {
        let source = "\
local Shop, first = {}, `{if #\"}\" > 0 then \"`\" else `{1}`}` -- function
function Shop.buy(player: Player): Array<string>
\tlocal price = if player then if first then 1 else 2 elseif Shop then 3 else 4
\tif price then return end repeat price -= 1e-3 until price < 0 or 0x1e-1 == 0
\twhile price do for _ = 1, 2 do price = nil end end
end
Shop.sell = function() end Shop.buy = function() end
local text = [==[
function never() end ]] ]==]
type Item = typeof(Shop.type) & (...any) -> ...any
@native function Shop:refund() end
const limit: number = 5 const function most(): number return limit end
export type function Kind() return types.any end
local x: Array<number> local function sell<T>(...: T): (T?)
\treturn (function() end :: any)
end
if first then
\tShop.Kind = function() return \"\\z
\t\t\\\"\" end
end
local Handlers = { sell = function() end; if x then 1 else 2, [\"buy\"] = function() end }
return function(props) return Handlers.sell(props) end
";
        assert_same_around(source);
        let parsed = luau_functions_around(source, &[22]).unwrap();
        assert_eq!(parsed.len(), 1);
        assert!(luau_functions_around("local f = function(", &[1]).is_err());
    }

    #[test]
    fn a_table_after_a_callback_is_listed_after_it() {
        let source = "\
Hook(function()
end, {
\tSpeed = { 1 },
})
";
        let parts = luau_parts(source).unwrap();
        let listed = (parts.iter()).map(|part| (part.name.as_str(), part.part));
        assert_eq!(
            listed.collect::<Vec<_>>(),
            [
                ("Hook", Part::Callback),
                ("Hook", Part::Key),
                ("Hook.Speed", Part::Key),
                ("Hook.Speed[1]", Part::Item)
            ]
        );
    }
}
