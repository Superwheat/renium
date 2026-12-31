//! What went wrong in a caller's chunk, told by the lines the caller wrote:
//! where it failed, which expression there was nil and which call it still
//! waited in.
use std::sync::LazyLock;

use full_moon::ast::{
    BinOp, Call, CompoundAssignment, Expression, FunctionArgs, FunctionCall, GenericFor, Index,
    MethodCall, Prefix, Suffix, UnOp, Var, VarExpression,
};
use full_moon::node::Node;
use full_moon::tokenizer::TokenType;
use full_moon::visitors::Visitor;
use regex::{Captures, Regex};
use serde_json::Value;

use super::play_names::is_given;
use super::{on_luau_parser_stack, parse_compiled_luau};

/// A place in a script Renium made for a chunk: the file the chunk came from,
/// if any, and the line, which is the caller's own.
static PLACE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?:Script ')?(?:(?:[\w.]+\.)?__Renium(?:Client|Server)Runner_\d+(?: ([^:'\n]+))?|\[string "Renium(?:Task)?(?: ([^"\n]+))?"\])(?:'?, Line |:)(\d+)"#,
    )
    .expect("valid runner place pattern")
});

fn told(place: &Captures, inline: &str) -> String {
    match place.get(1).or_else(|| place.get(2)) {
        Some(file) => format!("{}:{}", file.as_str(), &place[3]),
        None => format!("{inline} {}", &place[3]),
    }
}

/// `text` with every such place as `line N`, or `FILE:N` for a chunk from a
/// file; a line of a trace that only repeats the place of the error goes.
pub(super) fn own_lines(text: &str) -> String {
    let mut lines = Vec::<String>::new();
    for line in text.lines() {
        let line = PLACE.replace_all(line, |place: &Captures| told(place, "line"));
        let repeats = lines
            .last()
            .is_some_and(|last| last.starts_with(&format!("{line}:")));
        if !repeats {
            lines.push(line.into_owned());
        }
    }
    lines.join("\n")
}

fn each_told(value: &mut Value, change: &impl Fn(&str) -> String) {
    match value {
        Value::String(text) if text.contains("Renium") => *text = change(text),
        Value::Array(items) => items.iter_mut().for_each(|item| each_told(item, change)),
        Value::Object(fields) => fields.values_mut().for_each(|item| each_told(item, change)),
        _ => {}
    }
}

/// The same for all texts of an answer.
pub(super) fn name_own_lines(answer: &mut Value) {
    each_told(answer, &|text| match PLACE.is_match(text) {
        true => own_lines(text),
        false => text.to_string(),
    });
}

/// Takes the places out of all texts of an answer to code the caller did not
/// write.
pub(super) fn drop_places(answer: &mut Value) {
    static ERROR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!("(?:{}): ", PLACE.as_str())).expect("valid error place pattern")
    });
    each_told(answer, &|text| ERROR.replace_all(text, "").into_owned());
}

/// A console line, which may come from any chunk that ran before.
pub(super) fn console_line(line: &str) -> String {
    PLACE
        .replace_all(line, |place: &Captures| told(place, "Luau chunk, line"))
        .into_owned()
}

/// An error without the place in Renium's script it starts with, and the
/// caller's line that place names.
pub(super) fn without_place(error: &str) -> (Option<usize>, String) {
    let Some(place) = PLACE.captures(error).filter(|place| {
        place
            .get(0)
            .is_some_and(|all| all.start() == 0 && error[all.end()..].starts_with(": "))
    }) else {
        return (None, error.to_string());
    };
    (
        place[3].parse().ok(),
        error[place[0].len() + 2..].to_string(),
    )
}

/// Whether an error starts with a script and a line, as `error` puts there.
pub(super) fn names_a_place(error: &str) -> bool {
    error
        .split_once(": ")
        .and_then(|(place, _)| place.rsplit_once(':'))
        .is_some_and(|(_, line)| line.parse::<u32>().is_ok())
}

/// The file of the chunk a text first names, None inside for one without.
pub(super) fn chunk_file(text: &str) -> Option<Option<String>> {
    let place = PLACE.captures(text)?;
    let file = place.get(1).or_else(|| place.get(2));
    Some(file.map(|file| file.as_str().to_string()))
}

/// The first of the caller's lines a trace goes through.
pub(super) fn first_own_line(text: &str) -> Option<usize> {
    PLACE.captures(text)?[3].parse().ok()
}

/// An expression a chunk reads, and its names when it is only a path from a
/// global: `Wallet.getCoins`, `game:GetService("Players").LocalPlayer`.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Read {
    pub(super) text: String,
    pub(super) path: Option<Vec<String>>,
}

impl Read {
    fn member(&self, name: &str, mark: char) -> Self {
        let path = self.path.clone().map(|mut path| {
            path.push(name.to_string());
            path
        });
        Self {
            text: format!("{}{mark}{name}", self.text),
            path,
        }
    }
}

enum Use {
    /// The read is called, as `text`.
    Called(String),
    /// A member of the read is taken, by this name when it is written out.
    Member(Option<String>),
    /// A method of the read is called, as `text`.
    Method(String, String),
    Operand(&'static str),
}

/// Every read of a chunk with what is done to it and on which line.
#[derive(Default)]
pub(super) struct Reads(Vec<(Read, Use, usize)>);

fn text_of(node: &impl ToString) -> String {
    node.to_string().trim().to_string()
}

fn literal(expression: &Expression) -> Option<String> {
    let Expression::String(token) = expression else {
        return None;
    };
    match token.token_type() {
        TokenType::StringLiteral { literal, .. } => Some(literal.to_string()),
        _ => None,
    }
}

fn only_argument(call: &MethodCall) -> Option<String> {
    match call.args() {
        FunctionArgs::Parentheses { arguments, .. } if arguments.len() == 1 => {
            literal(arguments.iter().next()?)
        }
        _ => None,
    }
}

fn line_of(node: &impl Node) -> usize {
    node.start_position().map_or(0, |position| position.line())
}

fn path_of(expression: &Expression) -> Option<Vec<String>> {
    match expression {
        Expression::Var(Var::Name(name)) => Some(vec![name.token().to_string()]),
        Expression::Var(Var::Expression(read)) => {
            let mut reads = Reads::default();
            reads.chain(read.prefix(), read.suffixes())
        }
        _ => None,
    }
}

/// What was nil, as an answer tells it.
pub(super) fn told_nil(nil: &[Read]) -> Option<String> {
    match nil {
        [] => None,
        [only] => Some(format!("`{}` is nil", only.text)),
        several => {
            let texts = several.iter().map(|read| format!("`{}`", read.text));
            Some(format!("nil is {}", texts.collect::<Vec<_>>().join(" or ")))
        }
    }
}

/// What `error` says was nil on `line` of a script. Of several, those of the
/// engine and of Luau itself are not it.
pub(crate) fn nil_at(code: &str, error: &str, line: usize) -> Option<String> {
    let mut nil = Reads::of(code).nil_in(error, Some(line));
    let is_given = |read: &Read| {
        let root = read.path.as_deref().and_then(|path| path.first());
        root.is_some_and(|root| is_given(root))
    };
    if !nil.iter().all(is_given) {
        nil.retain(|read| !is_given(read));
    }
    told_nil(&nil)
}

impl Reads {
    pub(super) fn of(code: &str) -> Self {
        let reads = on_luau_parser_stack(|| {
            let parsed = parse_compiled_luau(code);
            let mut reads = Self::default();
            if parsed.errors().is_empty() {
                reads.visit_ast(parsed.ast());
            }
            reads
        });
        reads.unwrap_or_default()
    }

    /// Notes what each step of a chain does to what stands before it, and
    /// returns the path the whole chain is, if it is one.
    fn chain<'a>(
        &mut self,
        prefix: &Prefix,
        suffixes: impl Iterator<Item = &'a Suffix>,
    ) -> Option<Vec<String>> {
        let mut text = text_of(prefix);
        let mut path = match prefix {
            Prefix::Name(name) => Some(vec![name.token().to_string()]),
            _ => None,
        };
        let mut end = prefix.end_position().map_or(0, |position| position.line());
        for suffix in suffixes {
            let read = Read {
                text: text.trim().to_string(),
                path: path.clone(),
            };
            let written = suffix.to_string();
            text.push_str(&written);
            let whole = text.trim().to_string();
            let (used, name, line) = match suffix {
                Suffix::Call(Call::AnonymousCall(_)) => (Use::Called(whole), None, end),
                Suffix::Call(Call::MethodCall(call)) => {
                    let method = call.name().token().to_string();
                    let service = only_argument(call).filter(|_| {
                        method == "GetService" && path.as_deref() == Some(&["game".to_string()])
                    });
                    (Use::Method(method, whole), service, line_of(call.name()))
                }
                Suffix::Index(Index::Dot { name, .. }) => {
                    let member = name.token().to_string();
                    (
                        Use::Member(Some(member.clone())),
                        Some(member),
                        line_of(name),
                    )
                }
                Suffix::Index(Index::Brackets { expression, .. }) => {
                    let member = literal(expression);
                    (Use::Member(member.clone()), member, line_of(expression))
                }
                _ => (Use::Member(None), None, end),
            };
            self.0.push((read, used, line));
            path = path.zip(name).map(|(mut path, name)| {
                path.push(name);
                path
            });
            end = suffix
                .end_position()
                .map_or(end, |position| position.line());
        }
        path
    }

    fn operand(&mut self, side: &'static str, expression: &Expression, line: usize) {
        let expression = super::wait_parts::unwrapped(expression);
        let may_be_nil = match expression {
            Expression::Var(_) | Expression::FunctionCall(_) | Expression::IfExpression(_) => true,
            Expression::BinaryOperator { binop, .. } => {
                matches!(binop, BinOp::And(_) | BinOp::Or(_))
            }
            _ => false,
        };
        if may_be_nil {
            let read = Read {
                text: text_of(expression),
                path: path_of(expression),
            };
            self.0.push((read, Use::Operand(side), line));
        }
    }

    /// What `error` says was nil on `line`, or anywhere when that is not known.
    pub(super) fn nil_in(&self, error: &str, line: Option<usize>) -> Vec<Read> {
        static INDEX: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"attempt to index nil(?: with '([^']*)')?").expect("valid index pattern")
        });
        static SIDES: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"attempt to (perform arithmetic|compare|concatenate|get length of|iterate over)(?: \(\w+\) on)?(?: a)? (\w+)(?: (?:and|with|<=?) (\w+))?")
                .expect("valid operand pattern")
        });
        let index = INDEX.captures(error);
        let sides = SIDES.captures(error).map(|found| {
            let kind = match &found[1] {
                "perform arithmetic" => ["arithmetic left", "arithmetic right"],
                "compare" => ["smaller", "greater"],
                "concatenate" => ["concat left", "concat right"],
                "get length of" => ["length", ""],
                _ => ["iterate", ""],
            };
            let is_nil = |at: usize| found.get(at).is_some_and(|side| side.as_str() == "nil");
            kind.into_iter()
                .zip([is_nil(2), is_nil(3)])
                .filter_map(|(side, is_nil)| is_nil.then_some(side))
                .collect::<Vec<_>>()
        });
        let index = index.map(|index| index.get(1).map(|key| key.as_str()));
        let no_method = error
            .split_once("attempt to call missing method '")
            .and_then(|(_, rest)| rest.split('\'').next());
        let mut found = Vec::<Read>::new();
        for (read, used, at) in &self.0 {
            let nil = match used {
                Use::Method(name, _) if no_method == Some(name) => Some(read.member(name, ':')),
                Use::Method(name, _) => (index == Some(Some(name))).then(|| read.clone()),
                Use::Member(name) => (index == Some(name.as_deref())).then(|| read.clone()),
                Use::Called(_) => error
                    .contains("attempt to call a nil value")
                    .then(|| read.clone()),
                Use::Operand(side) => sides
                    .as_ref()
                    .is_some_and(|sides| sides.contains(side))
                    .then(|| read.clone()),
            };
            if let Some(nil) = nil
                && line.is_none_or(|line| line == *at)
                && !found.contains(&nil)
            {
                found.push(nil);
            }
        }
        found
    }

    /// The call on `line` a chunk waits in, when the engine function it is in
    /// tells which one: with what it is called on, when that is a method.
    pub(super) fn waits_in(&self, call: &str, line: usize) -> Option<(String, Option<&Read>)> {
        let mut found = self.0.iter().filter_map(|(read, used, at)| {
            let (name, text, owner) = match used {
                Use::Called(text) => (read.text.rsplit('.').next()?, text, None),
                Use::Method(name, text) => (name.as_str(), text, Some(read)),
                _ => return None,
            };
            let is_it = if call.is_empty() {
                owner.is_some()
                    && (name.ends_with("Async")
                        || matches!(
                            name,
                            "WaitForChild" | "InvokeServer" | "InvokeClient" | "Invoke"
                        ))
            } else {
                name == call
            };
            (is_it && *at == line).then(|| (text.clone(), owner))
        });
        let first = found.next()?;
        found.all(|other| other.0 == first.0).then_some(first)
    }

    /// The paths of two names or more: the members a chunk takes of a global.
    pub(super) fn members(&self) -> impl Iterator<Item = Vec<String>> {
        self.0.iter().filter_map(|(read, used, _)| match used {
            Use::Member(Some(name)) | Use::Method(name, _) => read.member(name, '.').path,
            _ => None,
        })
    }
}

impl Visitor for Reads {
    fn visit_var_expression(&mut self, node: &VarExpression) {
        self.chain(node.prefix(), node.suffixes());
    }

    fn visit_function_call(&mut self, node: &FunctionCall) {
        self.chain(node.prefix(), node.suffixes());
    }

    fn visit_generic_for(&mut self, node: &GenericFor) {
        if let Some(first) = node.expressions().iter().next() {
            self.operand("iterate", first, line_of(first));
        }
    }

    fn visit_compound_assignment(&mut self, node: &CompoundAssignment) {
        let line = line_of(node.lhs());
        let is_text = node.compound_operator().to_string().trim() == "..=";
        let [left, right] = if is_text {
            ["concat left", "concat right"]
        } else {
            ["arithmetic left", "arithmetic right"]
        };
        self.operand(left, &Expression::Var(node.lhs().clone()), line);
        self.operand(right, node.rhs(), line);
    }

    fn visit_expression(&mut self, node: &Expression) {
        match node {
            Expression::BinaryOperator { lhs, binop, rhs } => {
                let sides = match binop {
                    BinOp::TwoDots(_) => ["concat left", "concat right"],
                    BinOp::LessThan(_) | BinOp::LessThanEqual(_) => ["smaller", "greater"],
                    // Luau compares these the other way round.
                    BinOp::GreaterThan(_) | BinOp::GreaterThanEqual(_) => ["greater", "smaller"],
                    BinOp::And(_) | BinOp::Or(_) | BinOp::TwoEqual(_) | BinOp::TildeEqual(_) => {
                        return;
                    }
                    _ => ["arithmetic left", "arithmetic right"],
                };
                self.operand(sides[0], lhs, line_of(lhs));
                self.operand(sides[1], rhs, line_of(lhs));
            }
            Expression::UnaryOperator { unop, expression } => match unop {
                UnOp::Hash(_) => self.operand("length", expression, line_of(expression)),
                UnOp::Minus(_) => {
                    self.operand("arithmetic left", expression, line_of(expression));
                }
                _ => {}
            },
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_answer_names_the_lines_the_caller_wrote() {
        let mut answer = json!({
            "error": "ServerScriptService.__ReniumServerRunner_12:3: here\nServerScriptService.__ReniumServerRunner_12:3\nServerScriptService.Shop:9 function buy\nServerScriptService.__ReniumServerRunner_12:7 function go",
            "results": [false, "Players.Ann.PlayerScripts.__ReniumClientRunner_3 probe.luau:2: bad", "a\nb"],
            "consoleErrors": ["[string \"Renium late.luau\"]:4: late", "[string \"Renium\"]:1: now"],
        });
        name_own_lines(&mut answer);
        assert_eq!(
            answer,
            json!({
                "error": "line 3: here\nServerScriptService.Shop:9 function buy\nline 7 function go",
                "results": [false, "probe.luau:2: bad", "a\nb"],
                "consoleErrors": ["late.luau:4: late", "line 1: now"],
            })
        );
        for (raw, shown) in [
            (
                "[error] ServerScriptService.__ReniumServerRunner_9:4: late",
                "[error] Luau chunk, line 4: late",
            ),
            (
                "[info] Script 'ServerScriptService.__ReniumServerRunner_9 late.luau', Line 4",
                "[info] late.luau:4",
            ),
        ] {
            assert_eq!(console_line(raw), shown);
        }
        assert_eq!(
            without_place("A.__ReniumServerRunner_1:2: no pet"),
            (Some(2), "no pet".to_string())
        );
        assert_eq!(without_place("ServerScriptService.Shop:9: no pet").0, None);
    }

    #[test]
    fn an_error_tells_which_expression_was_nil() {
        let code = "local pet = Pets.find(me, 1)\nlocal name = pet.Owner.Name .. ' has ' .. pet.Title\nif pet.Level + 1 > pet:cap() then Pets.grow(pet) end\nfor _, food in pet.Food do print(#food.Tags) end\npet.Coins += pet.Gain";
        let reads = Reads::of(code);
        for (line, error, nil) in [
            (1, "attempt to call a nil value", "Pets.find"),
            (1, "attempt to index nil with 'find'", "Pets"),
            (2, "attempt to index nil with 'Name'", "pet.Owner"),
            (2, "attempt to concatenate string with nil", "pet.Title"),
            (
                2,
                "attempt to concatenate nil with string",
                "pet.Owner.Name",
            ),
            (
                3,
                "attempt to perform arithmetic (add) on nil and number",
                "pet.Level",
            ),
            (3, "attempt to compare nil < number", "pet:cap()"),
            (3, "attempt to index nil with 'cap'", "pet"),
            (3, "attempt to call a nil value", "Pets.grow"),
            (4, "attempt to iterate over a nil value", "pet.Food"),
            (4, "attempt to get length of a nil value", "food.Tags"),
            (
                5,
                "attempt to perform arithmetic (add) on nil and nil",
                "pet.Coins|pet.Gain",
            ),
            (5, "no pet", ""),
            (
                3,
                "attempt to call missing method 'cap' of table",
                "pet:cap",
            ),
        ] {
            let found = reads.nil_in(error, Some(line));
            let texts = found.iter().map(|read| read.text.as_str());
            let texts = texts.collect::<Vec<_>>().join("|");
            assert_eq!(texts, nil, "{line}: {error}");
        }
        let path = |code: &str| Reads::of(code).members().last().map(|path| path.join("/"));
        assert_eq!(
            path("return game:GetService('Players')['Ann'].Name").as_deref(),
            Some("game/Players/Ann/Name")
        );
        assert_eq!(path("return find().Name"), None);
    }

    #[test]
    fn a_stopped_chunk_tells_what_it_waited_in() {
        let code = "local map = workspace.Map\nlocal shop = workspace:WaitForChild('Shopp') print(shop:GetChildren())\nmap.Opened:Wait() task.wait(1)\ntask.wait(5) task.wait(9)";
        let reads = Reads::of(code);
        for (line, call, waits) in [
            (2, "", Some("workspace:WaitForChild('Shopp')")),
            (3, "Wait", Some("map.Opened:Wait()")),
            (3, "wait", Some("task.wait(1)")),
            (4, "wait", None),
            (1, "", None),
        ] {
            let found = reads.waits_in(call, line).map(|found| found.0);
            assert_eq!(found.as_deref(), waits, "{line}");
        }
    }
}
