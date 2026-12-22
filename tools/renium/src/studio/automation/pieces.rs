//! A chunk sent so that what it has read outlives its failure. Every value it
//! returns is read on its own, so one that cannot be read costs no other, and
//! the locals its answer names stay readable for the runner that stops it.
use std::collections::HashSet;

use full_moon::ast::punctuated::Punctuated;
use full_moon::ast::{Expression, Field, LastStmt, Stmt, Var};
use full_moon::node::Node;
use full_moon::tokenizer::{Symbol, TokenType};

use crate::automation::luau_outline::span;

/// `$` stands for a name the chunk does not use. One line, so that errors
/// keep the chunk's line numbers.
const PREAMBLE: &str = concat!(
    "local $Failed;local $Keep=__reniumKeep or function()end;",
    "local function $Read(read)local ok,value=pcall(read)if ok then return value end;",
    "$Failed=$Failed or value;",
    r#"return "error: "..string.gsub(tostring(value),"^[^\n]-:%d+: ","")end;"#,
    "local function $Answer(...)if $Failed==nil then return ... end;",
    r##"local read={...}local count=select("#",...)"##,
    "$Keep(function()return if count==1 then read[1]else read end)error($Failed,0)end;",
);

#[derive(Default)]
struct Pieces {
    inserts: Vec<(usize, String)>,
    values: usize,
}

impl Pieces {
    fn list(&mut self, values: &Punctuated<Expression>) {
        for (index, value) in values.iter().enumerate() {
            self.value(value, index + 1 == values.len());
        }
    }

    /// `last` for the last value of a list, where a call may give several.
    fn value(&mut self, value: &Expression, last: bool) {
        if let Expression::TableConstructor(table) = value {
            let fields = table.fields();
            for (index, field) in fields.iter().enumerate() {
                match field {
                    Field::ExpressionKey { value, .. } | Field::NameKey { value, .. } => {
                        self.value(value, false);
                    }
                    Field::NoKey(value) => self.value(value, index + 1 == fields.len()),
                    _ => {}
                }
            }
            return;
        }
        self.values += 1;
        let cannot_fail = matches!(
            value,
            Expression::Function(_)
                | Expression::Number(_)
                | Expression::String(_)
                | Expression::Symbol(_)
                | Expression::Var(Var::Name(_))
        );
        let ellipsis = TokenType::Symbol {
            symbol: Symbol::Ellipsis,
        };
        if cannot_fail
            || last && matches!(value, Expression::FunctionCall(_))
            || value.tokens().any(|token| *token.token_type() == ellipsis)
        {
            return;
        }
        let (start, end) = span(value);
        self.inserts
            .push((start, "$Read(function()return ".to_string()));
        self.inserts.push((end, " end)".to_string()));
    }
}

/// `code` in pieces, or as it is where it returns nothing that could be lost.
pub(crate) fn sent_in_pieces(code: &str) -> String {
    super::on_luau_parser_stack(|| in_pieces(code))
        .ok()
        .flatten()
        .filter(|sent| super::validate_luau_syntax(sent).is_ok())
        .unwrap_or_else(|| code.to_string())
}

fn in_pieces(code: &str) -> Option<String> {
    let parsed = super::parse_compiled_luau(code);
    if !parsed.errors().is_empty() {
        return None;
    }
    let ast = parsed.into_ast();
    let block = ast.nodes();
    let Some(LastStmt::Return(answer)) = block.last_stmt() else {
        return None;
    };
    let returns = answer.returns();
    let mut pieces = Pieces::default();
    let (start, end) = span(returns);
    pieces.inserts.push((start, "$Answer(".to_string()));
    pieces.list(returns);
    pieces.inserts.push((end, ")".to_string()));
    if pieces.values < 2 || pieces.inserts.len() == 2 {
        pieces.inserts.clear();
    }

    let named = returns
        .tokens()
        .map(|token| token.token().to_string())
        .collect::<HashSet<_>>();
    let statements = block.stmts().collect::<Vec<_>>();
    let mut kept = Vec::new();
    for (index, statement) in statements.iter().enumerate() {
        let Stmt::LocalAssignment(local) = statement else {
            continue;
        };
        let known = kept.len();
        if !holds_a_module(local.expressions()) {
            for name in local.names().iter().map(|name| name.token().to_string()) {
                if named.contains(&name) && !kept.contains(&name) {
                    kept.push(name);
                }
            }
        }
        if kept.len() > known {
            let next = match statements.get(index + 1) {
                Some(statement) => span(*statement).0,
                None => span(answer).0,
            };
            let fields = kept.iter().map(|name| format!("{name}={name}"));
            let fields = fields.collect::<Vec<_>>().join(",");
            pieces
                .inserts
                .push((next, format!("$Keep(function()return {{{fields}}}end);")));
        }
    }
    if pieces.inserts.is_empty() {
        return None;
    }

    pieces.inserts.sort_by_key(|(at, _)| *at);
    let mut name = "__reniumPiece".to_string();
    while code.contains(&name) {
        name.push('_');
    }
    let first = ast.tokens().next()?.token().start_position().bytes();
    let mut sent = format!("{}{}", &code[..first], PREAMBLE.replace('$', &name));
    let mut from = first;
    for (at, text) in &pieces.inserts {
        sent.push_str(&code[from..*at]);
        sent.push_str(&text.replace('$', &name));
        from = *at;
    }
    sent.push_str(&code[from..]);
    Some(sent)
}

/// Whether a local stands for game code rather than for something read.
fn holds_a_module(values: &Punctuated<Expression>) -> bool {
    values.iter().any(|value| {
        matches!(value, Expression::Function(_))
            || value.tokens().any(|token| {
                matches!(
                    token.token().to_string().as_str(),
                    "require" | "GetService" | "shared" | "_G"
                )
            })
    })
}

#[test]
fn every_value_of_an_answer_is_read_on_its_own() {
    let sent = |code: &str| {
        let sent = sent_in_pieces(code);
        let body = match sent.split_once("error(__reniumPieceFailed,0)end;") {
            Some((_, body)) => body.replace("__reniumPiece", "$"),
            None => sent.clone(),
        };
        assert_eq!(sent.lines().count(), code.lines().count(), "{code}");
        body
    };
    assert_eq!(
        sent("return {a = X.Y, 2, n = {b = f(), c = name}, g()} -- last"),
        "return $Answer({a = $Read(function()return X.Y end), 2, n = {b = $Read(function()return f() end), c = name}, g()}) -- last"
    );
    assert_eq!(
        sent("return a.X, b()"),
        "return $Answer($Read(function()return a.X end), b())"
    );
    for whole in [
        "return X.Y",
        "return {X.Y}",
        "return 1, 2",
        "return {a = select(1, ...), b = 2}",
        "X.Y = 1",
        "return function() return {X.Y, 1} end",
        "return (",
    ] {
        assert_eq!(sent(whole), whole);
    }
}

#[test]
fn the_locals_an_answer_names_are_kept_from_where_they_are_declared() {
    let code = "--!strict\nlocal Net, out = require(X), {}\nlocal log, t0 = {}, os.clock()\nlocal other = 1\nfor i = 1, 9 do task.wait(1) end\nlocal last = log[1]\nreturn {log = log, Net.Value, last = last, waited = os.clock() - t0}";
    let sent = sent_in_pieces(code).replace("__reniumPiece", "$");
    let lines = sent.lines().collect::<Vec<_>>();
    assert_eq!(lines[0], "--!strict");
    assert!(lines[1].ends_with("error($Failed,0)end;local Net, out = require(X), {}"));
    assert_eq!(
        lines[3],
        "$Keep(function()return {log=log,t0=t0}end);local other = 1"
    );
    assert_eq!(lines[4], "for i = 1, 9 do task.wait(1) end");
    assert_eq!(
        lines[6],
        "$Keep(function()return {log=log,t0=t0,last=last}end);return $Answer({log = log, $Read(function()return Net.Value end), last = last, waited = $Read(function()return os.clock() - t0 end)})"
    );
}

#[test]
fn a_failed_answer_keeps_the_values_that_could_be_read() {
    let run = |code: &str| {
        let lua = mlua::Lua::new();
        lua.load("function __reniumKeep(read) kept = read end")
            .exec()
            .unwrap();
        let answer = lua
            .load(sent_in_pieces(code))
            .set_name("Runner")
            .eval::<mlua::Value>();
        let kept = lua.load("return kept and kept()").eval::<mlua::Value>();
        (
            answer.map(|answer| serde_json::to_value(answer).unwrap()),
            serde_json::to_value(kept.unwrap()).unwrap(),
        )
    };
    let part = "local part = setmetatable({}, {__index = function(_, name) error(name .. \" is reserved\", 0) end})\n";
    let (answer, kept) = run(&format!(
        "{part}return {{size = math.abs(-3), joints = part.Joints, n = {{name = part.Name}}}}"
    ));
    assert!(
        answer
            .unwrap_err()
            .to_string()
            .contains("Joints is reserved")
    );
    assert_eq!(
        kept,
        serde_json::json!({"size": 3, "joints": "error: Joints is reserved", "n": {"name": "error: Name is reserved"}})
    );
    let (answer, kept) = run("return math.abs(-3), (nil).x");
    let error = answer.unwrap_err().to_string();
    assert!(error.contains(":1: attempt to index nil"), "{error}");
    assert_eq!(
        kept,
        serde_json::json!([3, "error: attempt to index nil with 'x'"])
    );
    let (answer, _) = run("return {a = math.abs(-1), b = select('#', 1, 2)}");
    assert_eq!(answer.unwrap(), serde_json::json!({"a": 1, "b": 2}));

    let (answer, kept) = run(
        "local log, before = {}, 5\nfor i = 1, 9 do table.insert(log, i) if i == 3 then error('stuck') end end\nreturn {log = log, before = before}",
    );
    let error = answer.unwrap_err().to_string();
    assert!(error.contains(":2: stuck"), "{error}");
    assert_eq!(kept, serde_json::json!({"log": [1, 2, 3], "before": 5}));
}
